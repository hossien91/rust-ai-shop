//! # raishop-core — the updatable brain
//!
//! Core owns policy: HTTP routing, bearer auth, the approval/access gate, the
//! plugin-admin routes and the static UI routes. It never touches sockets,
//! files, the network or the clock directly; every outside-world operation
//! goes through [`CoreHost`], whose methods mirror the `host_*` imports frozen
//! in `docs/CORE-ABI-fa.md`.
//!
//! The same code runs in two places:
//!
//! - compiled to `wasm32-wasip1` as `core.wasm`, linked against the native
//!   engine through [`abi`];
//! - compiled natively for `cargo test -p raishop-core`, with an in-memory
//!   [`CoreHost`] fake.

#[cfg(target_arch = "wasm32")]
pub mod abi;
pub mod approvals;
pub mod host;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

use approvals::{APPROVAL_TTL_SECS, AccessMode, Approvals};
use host::{CoreHost, HostError};

/// Default location of the rolling `catalog-v2.json` release asset.
pub const DEFAULT_CATALOG_URL: &str =
    "https://github.com/hossien91/rust-ai-shop/releases/download/plugins/catalog-v2.json";

/// Maximum redirect hops followed while fetching the catalog. Release assets
/// on GitHub answer with a 302 to `release-assets.githubusercontent.com`;
/// every hop still goes back through `host_http`, so the host allowlist
/// checks each destination.
const MAX_CATALOG_REDIRECTS: usize = 6;

/// Strict Content-Security-Policy for the editable UI.
pub const UI_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data: https:; connect-src 'self' http://127.0.0.1:8080 http://localhost:8080; font-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'; worker-src 'none'";

fn default_platform() -> String {
    "desktop".to_string()
}

fn default_host_version() -> String {
    "0.1.0".to_string()
}

fn default_catalog_url() -> String {
    DEFAULT_CATALOG_URL.to_string()
}

/// Configuration parsed from the `core_init` JSON object.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CoreConfig {
    /// Loopback bearer token. Empty disables authentication.
    #[serde(default)]
    pub token: String,
    /// Platform identifier: `android`, `desktop` or `server`.
    #[serde(default = "default_platform")]
    pub platform: String,
    /// Version string of the native host.
    #[serde(default = "default_host_version")]
    pub host_version: String,
    /// Default v2 catalog URL.
    #[serde(default = "default_catalog_url")]
    pub catalog_url: String,
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            token: String::new(),
            platform: default_platform(),
            host_version: default_host_version(),
            catalog_url: default_catalog_url(),
        }
    }
}

/// One HTTP response produced by the core.
///
/// The native engine adds `Content-Length`, `Connection: close` and a default
/// `Content-Type: application/json` when the headers here do not carry one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbiResponse {
    /// HTTP status code.
    pub status: u16,
    /// Route-specific headers as `(name, value)` pairs.
    pub headers: Vec<(String, String)>,
    /// Response body bytes.
    pub body: Vec<u8>,
}

impl AbiResponse {
    /// A JSON response with `content-type: application/json`.
    pub fn json(status: u16, value: &Value) -> Self {
        Self {
            status,
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: serde_json::to_vec(value).unwrap_or_default(),
        }
    }

    /// A response with an explicit content type and raw body.
    pub fn text(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: vec![("content-type".to_string(), content_type.to_string())],
            body: body.into(),
        }
    }

    /// A redirect response with an empty body.
    pub fn redirect(status: u16, location: &str) -> Self {
        Self {
            status,
            headers: vec![
                ("location".to_string(), location.to_string()),
                ("cache-control".to_string(), "no-store".to_string()),
            ],
            body: Vec::new(),
        }
    }

    /// A response from raw parts.
    pub fn raw(status: u16, headers: Vec<(String, String)>, body: Vec<u8>) -> Self {
        Self {
            status,
            headers,
            body,
        }
    }
}

/// A route registered by a plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginRoute {
    /// HTTP method.
    pub method: String,
    /// Path pattern, with `{name}` placeholders.
    pub path: String,
    /// Tool invoked when the route matches.
    pub tool: String,
}

/// The core router and policy engine.
pub struct Core {
    config: CoreConfig,
    host: Box<dyn CoreHost>,
    approvals: Approvals,
    channel: std::sync::RwLock<String>,
    catalog_url: std::sync::RwLock<String>,
    /// `model id -> owning plugin` from the last catalog merge, so a chat
    /// turn can route by model without re-listing every provider. Filled by
    /// `GET /v1/models` and cleared whenever a provider's configuration may
    /// have changed.
    model_cache: std::sync::RwLock<Option<Vec<(String, String)>>>,
}

/// One model offered by one `model`-role provider, as merged across plugins.
#[derive(Debug, Clone)]
struct ModelOffer {
    id: String,
    name: String,
    provider: String,
    plugin: String,
}

impl Core {
    /// Build a core from its config and host bridge.
    ///
    /// The persisted access mode (`data/access.json`) is read through the
    /// host; a missing or corrupt file falls back to `ask`. The package
    /// channel (`data/channel.json`) falls back to `stable`, and the catalog
    /// URL override (`data/catalog.json`) falls back to the configured URL.
    pub fn new(config: CoreConfig, host: Box<dyn CoreHost>) -> Self {
        let mode = load_access_mode(host.as_ref());
        let channel = load_channel(host.as_ref());
        let catalog_url = load_catalog_url(host.as_ref(), &config.catalog_url);
        if !catalog_url.is_empty()
            && let Ok(request) =
                serde_json::to_vec(&json!({ "op": "set_catalog_url", "url": catalog_url.clone() }))
        {
            let _ = host.core_control(&request);
        }
        Self {
            config,
            host,
            approvals: Approvals::with_mode(mode),
            channel: std::sync::RwLock::new(channel),
            catalog_url: std::sync::RwLock::new(catalog_url),
            model_cache: std::sync::RwLock::new(None),
        }
    }

    /// The configuration this core was built with.
    pub fn config(&self) -> &CoreConfig {
        &self.config
    }

    /// The current write-gate policy.
    pub fn access_mode(&self) -> AccessMode {
        self.approvals.mode()
    }

    /// Route one parsed HTTP request and produce the response.
    pub fn handle(
        &self,
        method: &str,
        raw_path: &str,
        headers: &[(String, String)],
        body: &[u8],
    ) -> AbiResponse {
        let path = raw_path.split('?').next().unwrap_or("/");

        // Static UI files and the `/` redirect bypass auth so the WebView can
        // boot and then ask for the bearer token.
        if let Some(response) = self.static_ui(method, path) {
            return response;
        }

        // Every API route except `/health` and `/live` needs the bearer token.
        if !self.config.token.is_empty() && path != "/health" && path != "/live" {
            let expected = format!("Bearer {}", self.config.token);
            let authorized = headers.iter().any(|(name, value)| {
                name.eq_ignore_ascii_case("authorization") && value.trim() == expected
            });
            if !authorized {
                return AbiResponse::json(401, &json!({ "error": "unauthorized" }));
            }
        }

        if let Some((status, value)) = self.ui_debug_route(method, path) {
            return AbiResponse::json(status, &value);
        }

        let (status, value) = self.dispatch(method, raw_path, body);
        AbiResponse::json(status, &value)
    }

    fn now_ms(&self) -> u64 {
        let request = serde_json::to_vec(&json!({})).unwrap_or_default();
        let Ok(bytes) = self.host.clock(&request) else {
            return 0;
        };
        serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|value| value.get("now_ms").and_then(Value::as_u64))
            .unwrap_or(0)
    }

    /// Read a file from the editable UI through `host_ui`.
    fn ui_read(&self, relative: &str) -> Result<Vec<u8>, HostError> {
        let request = serde_json::to_vec(&json!({ "op": "read", "path": relative }))
            .map_err(|error| HostError::InvalidInput(error.to_string()))?;
        self.host.ui(&request)
    }

    fn ui_op(&self, op: &str) -> Result<Value, HostError> {
        let request = serde_json::to_vec(&json!({ "op": op }))
            .map_err(|error| HostError::InvalidInput(error.to_string()))?;
        let bytes = self.host.ui(&request)?;
        serde_json::from_slice(&bytes)
            .map_err(|error| HostError::Protocol(format!("ui host reply is not JSON: {error}")))
    }

    fn static_ui(&self, method: &str, path: &str) -> Option<AbiResponse> {
        if path == "/ui/status" || path == "/ui/reload" {
            return None;
        }
        let is_root = path == "/";
        let is_ui = path == "/ui" || path.starts_with("/ui/");
        if !is_root && !is_ui {
            return None;
        }
        if method != "GET" && method != "HEAD" {
            return Some(ui_text_error(405, "method not allowed"));
        }
        if is_root {
            return Some(AbiResponse::redirect(302, "/ui/index.html"));
        }
        let relative = if path == "/ui" || path == "/ui/" {
            "index.html"
        } else {
            &path["/ui/".len()..]
        };
        let body = match self.ui_read(relative) {
            Ok(bytes) => bytes,
            Err(HostError::InvalidInput(_)) => {
                return Some(ui_text_error(400, "invalid ui path"));
            }
            Err(_) => return Some(ui_text_error(404, "ui file not found")),
        };
        let mut response = AbiResponse::text(200, ui_content_type(relative), body);
        response.headers.extend([
            ("cache-control".to_string(), "no-store".to_string()),
            ("x-content-type-options".to_string(), "nosniff".to_string()),
            ("referrer-policy".to_string(), "no-referrer".to_string()),
            (
                "cross-origin-resource-policy".to_string(),
                "same-origin".to_string(),
            ),
            ("content-security-policy".to_string(), UI_CSP.to_string()),
        ]);
        if method == "HEAD" {
            response.body = Vec::new();
        }
        Some(response)
    }

    fn ui_debug_route(&self, method: &str, path: &str) -> Option<(u16, Value)> {
        match (method, path) {
            ("GET", "/ui/status") => Some(match self.ui_op("status") {
                Ok(status) => (200, json!({ "result": status })),
                Err(error) => (500, json!({ "error": error.to_string() })),
            }),
            ("POST", "/ui/reload") => Some(match self.ui_op("reload") {
                Ok(reload) => (200, json!({ "result": reload })),
                Err(error) => (500, json!({ "error": error.to_string() })),
            }),
            _ => None,
        }
    }

    fn plugin_op(&self, request: Value) -> Result<Value, String> {
        let bytes = serde_json::to_vec(&request)
            .map_err(|error| format!("encoding plugin request: {error}"))?;
        let reply = self
            .host
            .plugin(&bytes)
            .map_err(|error| error.to_string())?;
        serde_json::from_slice::<Value>(&reply)
            .map_err(|error| format!("plugin host reply is not JSON: {error}"))
    }

    fn plugin_tools(&self) -> Result<Vec<Value>, String> {
        let reply = self.plugin_op(json!({ "op": "tools" }))?;
        reply
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| "tools array missing".to_string())
    }

    fn plugin_is_write(&self, tool: &str) -> bool {
        self.plugin_op(json!({ "op": "is_write", "tool": tool }))
            .ok()
            .and_then(|reply| reply.get("write").and_then(Value::as_bool))
            .unwrap_or(false)
    }

    fn plugin_routes(&self) -> Vec<PluginRoute> {
        let Ok(reply) = self.plugin_op(json!({ "op": "routes" })) else {
            return Vec::new();
        };
        let Some(routes) = reply.get("routes").and_then(Value::as_array) else {
            return Vec::new();
        };
        routes
            .iter()
            .filter_map(|route| {
                Some(PluginRoute {
                    method: route.get("method")?.as_str()?.to_string(),
                    path: route.get("path")?.as_str()?.to_string(),
                    tool: route.get("tool")?.as_str()?.to_string(),
                })
            })
            .collect()
    }

    fn plugin_call(&self, tool: &str, input: &[u8]) -> Result<Vec<u8>, String> {
        let reply = self.plugin_op(json!({
            "op": "call",
            "tool": tool,
            "input_b64": STANDARD.encode(input),
        }))?;
        decode_output(&reply)
    }

    fn plugin_call_from(&self, plugin: &str, tool: &str, input: &[u8]) -> Result<Vec<u8>, String> {
        let reply = self.plugin_op(json!({
            "op": "call_from",
            "plugin": plugin,
            "tool": tool,
            "input_b64": STANDARD.encode(input),
        }))?;
        decode_output(&reply)
    }

    fn persist_access_mode(&self, mode: AccessMode) -> Result<(), String> {
        let text = serde_json::to_string(&json!({ "mode": mode.as_str() }))
            .map_err(|error| format!("encoding access.json: {error}"))?;
        let request = serde_json::to_vec(&json!({
            "root": "data",
            "op": "write",
            "path": "access.json",
            "content_b64": STANDARD.encode(text.as_bytes()),
        }))
        .map_err(|error| format!("encoding fs request: {error}"))?;
        self.host
            .fs(&request)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn plugin_admin_route(&self, method: &str, path: &str, body: &[u8]) -> Option<(u16, Value)> {
        let result: Result<Value, String> = match (method, path) {
            ("POST", "/plugins/install") => {
                let request: Value = match serde_json::from_slice(body) {
                    Ok(value) => value,
                    Err(error) => {
                        return Some((
                            400,
                            json!({ "error": format!("invalid JSON body: {error}") }),
                        ));
                    }
                };
                if let Some(response) = self.approval_gate("package.plugin.install", &request) {
                    return Some(response);
                }
                let request = without_approval(&request);
                self.plugin_op(json!({ "op": "install", "request": request }))
            }
            ("POST", "/plugins/reload") => {
                let request = match parse_package_body(body) {
                    Ok(value) => value,
                    Err(response) => return Some(response),
                };
                if let Some(response) = self.approval_gate("package.plugin.reload", &request) {
                    return Some(response);
                }
                self.plugin_op(json!({ "op": "reload" }))
            }
            ("DELETE", path) if path.starts_with("/plugins/") => {
                let id = &path["/plugins/".len()..];
                if id.is_empty() || id.contains('/') {
                    return None;
                }
                let mut request = if body.iter().all(u8::is_ascii_whitespace) {
                    json!({})
                } else {
                    match serde_json::from_slice::<Value>(body) {
                        Ok(Value::Object(map)) => Value::Object(map),
                        Ok(_) => {
                            return Some((400, json!({ "error": "JSON body must be an object" })));
                        }
                        Err(error) => {
                            return Some((
                                400,
                                json!({ "error": format!("invalid JSON body: {error}") }),
                            ));
                        }
                    }
                };
                if let Some(object) = request.as_object_mut() {
                    object.insert("id".to_string(), json!(id));
                }
                if let Some(response) = self.approval_gate("package.plugin.uninstall", &request) {
                    return Some(response);
                }
                self.plugin_op(json!({ "op": "uninstall", "id": id }))
            }
            ("POST", path) if path.starts_with("/plugins/") => {
                let rest = &path["/plugins/".len()..];
                if let Some(id) = rest.strip_suffix("/enable")
                    && !id.is_empty()
                    && !id.contains('/')
                {
                    let mut request = match parse_package_body(body) {
                        Ok(value) => value,
                        Err(response) => return Some(response),
                    };
                    if let Some(object) = request.as_object_mut() {
                        object.insert("id".to_string(), json!(id));
                    }
                    if let Some(response) = self.approval_gate("package.plugin.enable", &request) {
                        return Some(response);
                    }
                    self.plugin_op(json!({ "op": "enable", "id": id }))
                } else if let Some(id) = rest.strip_suffix("/disable")
                    && !id.is_empty()
                    && !id.contains('/')
                {
                    let mut request = match parse_package_body(body) {
                        Ok(value) => value,
                        Err(response) => return Some(response),
                    };
                    if let Some(object) = request.as_object_mut() {
                        object.insert("id".to_string(), json!(id));
                    }
                    if let Some(response) = self.approval_gate("package.plugin.disable", &request) {
                        return Some(response);
                    }
                    self.plugin_op(json!({ "op": "disable", "id": id }))
                } else {
                    return None;
                }
            }
            _ => return None,
        };
        Some(match result {
            Ok(value) => (200, json!({ "result": value })),
            Err(error) => {
                let status = if error.contains("is not installed") {
                    404
                } else {
                    400
                };
                (status, json!({ "error": error }))
            }
        })
    }

    fn try_plugin_route(&self, method: &str, raw_path: &str, body: &[u8]) -> Option<(u16, Value)> {
        let routes = self.plugin_routes();
        if routes.is_empty() {
            return None;
        }
        let path = raw_path.split('?').next().unwrap_or("/");
        for route in &routes {
            if route.method != method {
                continue;
            }
            let Some(params) = match_path(&route.path, path) else {
                continue;
            };
            let mut input = json!({});
            if let Value::Object(map) = &mut input {
                for (key, value) in params {
                    map.insert(key, param_value(&value));
                }
                if let Some((_, query)) = raw_path.split_once('?') {
                    for pair in query.split('&') {
                        if let Some((key, value)) = pair.split_once('=') {
                            map.insert(key.to_string(), param_value(value));
                        }
                    }
                }
            }
            if !body.is_empty()
                && let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(body)
                && let Value::Object(target) = &mut input
            {
                for (key, value) in map {
                    target.insert(key, value);
                }
            }

            let tool = route.tool.clone();
            let input_no_approval = without_approval(&input);
            let bytes_no_approval = serde_json::to_vec(&input_no_approval).unwrap_or_default();
            if self.plugin_is_write(&tool) {
                match self.approvals.mode() {
                    AccessMode::ReadOnly => {
                        return Some((
                            403,
                            json!({ "error": format!("read-only mode: `{tool}` was not run") }),
                        ));
                    }
                    AccessMode::Full => {}
                    AccessMode::Ask => match input.get("approval").and_then(Value::as_str) {
                        None => {
                            let token =
                                self.approvals
                                    .mint(&tool, &bytes_no_approval, self.now_ms());
                            return Some((
                                200,
                                json!({
                                    "requires_approval": true,
                                    "approval": token,
                                    "tool": tool,
                                    "input": input,
                                    "expires_in": APPROVAL_TTL_SECS,
                                }),
                            ));
                        }
                        Some(token) => {
                            if let Err(error) = self.approvals.consume(
                                token,
                                &tool,
                                &bytes_no_approval,
                                self.now_ms(),
                            ) {
                                return Some((403, json!({ "error": error })));
                            }
                        }
                    },
                }
            }

            let input_bytes = serde_json::to_vec(&input).unwrap_or_default();
            return Some(match self.plugin_call(&tool, &input_bytes) {
                Ok(output) => (200, json!({ "result": parse_tool_output(&output) })),
                Err(error) => (502, json!({ "error": error })),
            });
        }
        None
    }

    fn dispatch(&self, method: &str, raw_path: &str, body: &[u8]) -> (u16, Value) {
        let path = raw_path.split('?').next().unwrap_or("/");
        if let Some(result) = self.plugin_admin_route(method, path, body) {
            // Installing, enabling or removing a plugin can add or drop a
            // `model` provider, so the merged catalog cache is stale.
            if method != "GET" {
                self.invalidate_model_cache();
            }
            return result;
        }
        if let Some(result) = self.try_plugin_route(method, raw_path, body) {
            return result;
        }
        match (method, path) {
            ("GET", "/live") => (200, json!({ "status": "ok" })),
            ("GET", "/health") => self.health_route(),
            ("GET", "/tools") => {
                let tools: Vec<Value> = self
                    .plugin_tools()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|mut tool| {
                        let name = tool.get("name").and_then(Value::as_str).map(str::to_string);
                        if let Some(name) = name
                            && self.plugin_is_write(&name)
                        {
                            tool["writes"] = json!(true);
                        }
                        tool
                    })
                    .collect();
                (200, json!({ "tools": tools }))
            }
            ("GET", "/usage") => self.usage_route(),
            ("GET", "/providers") => match self.plugin_op(json!({ "op": "providers" })) {
                Ok(providers) => (200, json!({ "result": providers })),
                Err(error) => (500, json!({ "error": error })),
            },
            ("GET", "/access") => (
                200,
                json!({ "result": { "mode": self.approvals.mode().as_str() } }),
            ),
            ("GET", "/plugins") => match self.plugin_op(json!({ "op": "plugins" })) {
                Ok(plugins) => (200, json!({ "result": plugins })),
                Err(error) => (500, json!({ "error": error })),
            },
            ("GET", "/catalog") => self.catalog_route(raw_path),
            ("PUT", "/access") => self.put_access(body),
            ("PUT", "/providers") => self.put_providers(body),
            ("POST", "/call") => self.call_route(body),
            ("GET", "/v1/models") => self.models_route(),
            ("POST", "/v1/chat/completions") => self.chat_route(body),
            ("GET", "/packages") => self.packages(),
            ("POST", "/packages") => self.install_package(body),
            ("POST", "/packages/rollback") => {
                // body expected: {"id": "core"} or plugin id (plus optional approval)
                let request: Value = match serde_json::from_slice(body) {
                    Ok(value) => value,
                    Err(_) => {
                        return (400, json!({ "error": "invalid JSON body" }));
                    }
                };
                let id = request.get("id").and_then(|v| v.as_str()).unwrap_or("core");
                let approval = request.get("approval").and_then(Value::as_str);
                self.rollback_package(id, approval)
            }
            ("POST", "/packages/channel") => self.set_channel_package(body),
            ("POST", "/packages/catalog") => self.set_catalog_package(body),
            ("POST", path) if path.starts_with("/packages/") => {
                let rest = &path["/packages/".len()..];
                match rest.split_once('/') {
                    Some((id, action)) if !id.is_empty() => {
                        self.packages_action_route(id, action, body)
                    }
                    _ => (
                        404,
                        json!({ "error": format!("no route for {method} {path}") }),
                    ),
                }
            }
            _ => (
                404,
                json!({ "error": format!("no route for {method} {path}") }),
            ),
        }
    }

    fn health_route(&self) -> (u16, Value) {
        match self.plugin_call("proxy.health", b"{}") {
            Ok(output) => {
                let value = serde_json::from_slice::<Value>(&output)
                    .unwrap_or_else(|_| json!({ "status": "ok" }));
                let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(true);
                (if ok { 200 } else { 503 }, value)
            }
            Err(_) => (200, json!({ "status": "ok" })),
        }
    }

    fn usage_route(&self) -> (u16, Value) {
        match self.plugin_call("model.usage", b"{}") {
            Ok(output) => {
                let value = serde_json::from_slice::<Value>(&output).unwrap_or_else(|_| {
                    json!({
                        "prompt_tokens": 0,
                        "completion_tokens": 0,
                        "cached_tokens": 0,
                        "total_tokens": 0,
                        "requests": 0,
                        "last_prompt_tokens": 0,
                    })
                });
                (200, json!({ "result": value }))
            }
            Err(error) => (502, json!({ "error": error })),
        }
    }

    fn catalog_route(&self, raw_path: &str) -> (u16, Value) {
        let url = query_param(raw_path, "url")
            .map(|url| url.trim().to_owned())
            .filter(|url| !url.is_empty())
            .unwrap_or_else(|| self.resolve_catalog_url(&Value::Null, &self.current_channel()));
        if !url.starts_with("https://") {
            return (400, json!({ "error": "`url` must use https://" }));
        }
        let bytes = match self.fetch_catalog_bytes(&url) {
            Ok(bytes) => bytes,
            Err(error) => return (502, json!({ "error": error })),
        };
        let catalog: Value = match serde_json::from_slice(&bytes) {
            Ok(catalog) => catalog,
            Err(error) => {
                return (
                    502,
                    json!({ "error": format!("invalid catalog: invalid JSON: {error}") }),
                );
            }
        };
        let schema = catalog.get("schema").and_then(Value::as_u64).unwrap_or(0);
        if schema != 2 {
            return (
                502,
                json!({ "error": format!("invalid catalog: unsupported schema {schema} (expected 2)") }),
            );
        }
        (200, json!({ "result": catalog }))
    }

    fn put_access(&self, body: &[u8]) -> (u16, Value) {
        let request: Value = match serde_json::from_slice(body) {
            Ok(value) => value,
            Err(error) => {
                return (
                    400,
                    json!({ "error": format!("invalid JSON body: {error}") }),
                );
            }
        };
        let Some(mode) = request.get("mode") else {
            return (400, json!({ "error": "missing `mode`" }));
        };
        let mode: AccessMode = match serde_json::from_value(mode.clone()) {
            Ok(mode) => mode,
            Err(error) => return (400, json!({ "error": format!("invalid `mode`: {error}") })),
        };
        if let Err(error) = self.persist_access_mode(mode) {
            return (500, json!({ "error": error }));
        }
        self.approvals.set_mode(mode);
        (200, json!({ "result": { "mode": mode.as_str() } }))
    }

    fn put_providers(&self, body: &[u8]) -> (u16, Value) {
        let request: Value = match serde_json::from_slice(body) {
            Ok(value) => value,
            Err(error) => {
                return (
                    400,
                    json!({ "error": format!("invalid JSON body: {error}") }),
                );
            }
        };
        let role = request
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let plugin = request
            .get("plugin")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if role.is_empty() || plugin.is_empty() {
            return (400, json!({ "error": "missing `role` or `plugin`" }));
        }
        match self.plugin_op(json!({
            "op": "select_provider",
            "role": role,
            "plugin": plugin,
        })) {
            Ok(providers) => {
                self.invalidate_model_cache();
                (200, json!({ "result": providers }))
            }
            Err(error) => (400, json!({ "error": error })),
        }
    }

    fn call_route(&self, body: &[u8]) -> (u16, Value) {
        let request: Value = match serde_json::from_slice(body) {
            Ok(value) => value,
            Err(error) => {
                return (
                    400,
                    json!({ "error": format!("invalid JSON body: {error}") }),
                );
            }
        };
        let tool = request
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if tool.is_empty() {
            return (400, json!({ "error": "missing `tool`" }));
        }
        let input = request.get("input").cloned().unwrap_or(Value::Null);
        let input_bytes = serde_json::to_vec(&input).unwrap_or_default();
        let plugin = request.get("plugin").and_then(Value::as_str);

        if self.plugin_is_write(tool) {
            match self.approvals.mode() {
                AccessMode::ReadOnly => {
                    return (
                        403,
                        json!({ "error": format!("read-only mode: `{tool}` was not run") }),
                    );
                }
                AccessMode::Full => {}
                AccessMode::Ask => match request.get("approval") {
                    None => {
                        let token = self.approvals.mint(tool, &input_bytes, self.now_ms());
                        return (
                            200,
                            json!({
                                "requires_approval": true,
                                "approval": token,
                                "tool": tool,
                                "input": input,
                                "expires_in": APPROVAL_TTL_SECS,
                            }),
                        );
                    }
                    Some(Value::String(token)) => {
                        if let Err(error) =
                            self.approvals
                                .consume(token, tool, &input_bytes, self.now_ms())
                        {
                            return (403, json!({ "error": error }));
                        }
                    }
                    Some(_) => {
                        return (400, json!({ "error": "`approval` must be a string token" }));
                    }
                },
            }
        }

        let dispatched = match plugin {
            Some(plugin_id) => self.plugin_call_from(plugin_id, tool, &input_bytes),
            None => self.plugin_call(tool, &input_bytes),
        };
        match dispatched {
            Ok(output) => {
                // Provider settings live behind these tools; a newly added
                // profile or relay switch must show up on the next chat.
                if tool.starts_with("model.") || tool.starts_with("proxy.") {
                    self.invalidate_model_cache();
                }
                (200, json!({ "result": parse_tool_output(&output) }))
            }
            Err(error) => (502, json!({ "error": error })),
        }
    }

    /// Plugins providing the `model` role, highest priority first: the
    /// selected provider, then the rest in host order. Empty when the host
    /// reports no candidates (an older host, or a fake host in tests), which
    /// makes callers keep the single selected-provider path.
    fn model_candidates(&self) -> Vec<String> {
        let Ok(providers) = self.plugin_op(json!({ "op": "providers" })) else {
            return Vec::new();
        };
        let mut candidates: Vec<String> = Vec::new();
        if let Some(selected) = providers
            .get("selection")
            .and_then(|selection| selection.get("model"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            candidates.push(selected.to_string());
        }
        if let Some(role) = providers
            .get("roles")
            .and_then(|roles| roles.get("model"))
            .and_then(Value::as_array)
        {
            for id in role.iter().filter_map(Value::as_str) {
                if !candidates.iter().any(|existing| existing == id) {
                    candidates.push(id.to_string());
                }
            }
        }
        candidates
    }

    fn invalidate_model_cache(&self) {
        if let Ok(mut cache) = self.model_cache.write() {
            *cache = None;
        }
    }

    /// Ask every `model`-role plugin for its catalog and merge them in
    /// candidate order, first id winning. A failing provider is skipped as
    /// long as another one answered; the first error is reported when none
    /// did.
    fn collect_model_offers(&self, candidates: &[String]) -> (Vec<ModelOffer>, Option<String>) {
        let mut offers: Vec<ModelOffer> = Vec::new();
        let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut first_error: Option<String> = None;
        for plugin in candidates {
            let output = match self.plugin_call_from(plugin, "proxy.models", b"{}") {
                Ok(output) => output,
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                    continue;
                }
            };
            let value = serde_json::from_slice::<Value>(&output)
                .unwrap_or_else(|_| json!({ "models": [] }));
            let fallback = if plugin == "zenproxy" {
                "opencode"
            } else {
                plugin.as_str()
            };
            let items = value
                .get("models")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            for item in items {
                let Some(flat) = flat_model_entry(item, fallback) else {
                    continue;
                };
                let Some(id) = flat.get("id").and_then(Value::as_str) else {
                    continue;
                };
                if !seen.insert(id.to_string()) {
                    continue;
                }
                let name = flat
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(id)
                    .to_string();
                let provider = flat
                    .get("provider")
                    .and_then(Value::as_str)
                    .unwrap_or(fallback)
                    .to_string();
                offers.push(ModelOffer {
                    id: id.to_string(),
                    name,
                    provider,
                    plugin: plugin.clone(),
                });
            }
        }
        (offers, first_error)
    }

    /// Replace the `model id -> plugin` cache with `offers`.
    fn store_model_cache(&self, offers: &[ModelOffer]) {
        if let Ok(mut cache) = self.model_cache.write() {
            *cache = Some(
                offers
                    .iter()
                    .map(|offer| (offer.id.clone(), offer.plugin.clone()))
                    .collect(),
            );
        }
    }

    /// The plugin that owns `model`: consult the cache first, listing
    /// providers only when the cache has not been filled yet.
    fn model_owner(&self, model: &str, candidates: &[String]) -> Option<String> {
        if candidates.is_empty() {
            return None;
        }
        if let Ok(cache) = self.model_cache.read()
            && let Some(cache) = cache.as_ref()
        {
            return cache
                .iter()
                .find(|(id, _)| id == model)
                .map(|(_, plugin)| plugin.clone());
        }
        let (offers, _) = self.collect_model_offers(candidates);
        let owner = offers
            .iter()
            .find(|offer| offer.id == model)
            .map(|offer| offer.plugin.clone());
        self.store_model_cache(&offers);
        owner
    }

    fn models_route(&self) -> (u16, Value) {
        let candidates = self.model_candidates();
        if candidates.is_empty() {
            return match self.plugin_call("proxy.models", b"{}") {
                Ok(output) => {
                    let value = serde_json::from_slice::<Value>(&output)
                        .unwrap_or_else(|_| json!({ "models": [] }));
                    (200, models_to_openai(&value))
                }
                Err(error) => (502, json!({ "error": error })),
            };
        }
        let (offers, first_error) = self.collect_model_offers(&candidates);
        if offers.is_empty() {
            if let Some(error) = first_error {
                return (502, json!({ "error": error }));
            }
            return (200, models_to_openai(&json!({ "models": [] })));
        }
        self.store_model_cache(&offers);
        let items: Vec<Value> = offers
            .iter()
            .map(|offer| {
                json!({
                    "id": offer.id,
                    "name": offer.name,
                    "provider": offer.provider,
                })
            })
            .collect();
        (200, models_to_openai(&json!({ "models": items })))
    }

    fn chat_route(&self, body: &[u8]) -> (u16, Value) {
        let request: Value = match serde_json::from_slice(body) {
            Ok(value) => value,
            Err(error) => {
                return (
                    400,
                    json!({ "error": format!("invalid JSON body: {error}") }),
                );
            }
        };
        if request.get("messages").and_then(Value::as_array).is_none() {
            return (400, json!({ "error": "missing `messages`" }));
        }
        let model = request
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("big-pickle")
            .to_string();
        let input = serde_json::to_vec(&request).unwrap_or_default();
        let candidates = self.model_candidates();
        let owner = self.model_owner(&model, &candidates);
        let dispatched = match owner {
            Some(plugin) => self.plugin_call_from(&plugin, "model.chat", &input),
            None => self.plugin_call("model.chat", &input),
        };
        match dispatched {
            Ok(output) => {
                let value = serde_json::from_slice::<Value>(&output).unwrap_or_else(
                    |_| json!({ "content": String::from_utf8_lossy(&output).to_string() }),
                );
                (200, chat_to_openai(&value, &model, self.now_ms() / 1000))
            }
            Err(error) => (502, json!({ "error": error })),
        }
    }
}

/// Turn one `proxy.models` entry (a bare id or an `{id,name,provider}`
/// object) into the object shape the merge works with. `None` for an entry
/// without a usable id.
fn flat_model_entry(item: &Value, fallback_provider: &str) -> Option<Value> {
    match item {
        Value::String(id) if !id.trim().is_empty() => {
            let id = id.trim().to_string();
            Some(json!({ "id": id, "name": id, "provider": fallback_provider }))
        }
        Value::Object(_) => {
            let id = item.get("id").and_then(Value::as_str)?.trim().to_string();
            if id.is_empty() {
                return None;
            }
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(&id)
                .to_string();
            let provider = item
                .get("provider")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|provider| !provider.is_empty())
                .unwrap_or(fallback_provider)
                .to_string();
            Some(json!({ "id": id, "name": name, "provider": provider }))
        }
        _ => None,
    }
}

fn load_access_mode(host: &dyn CoreHost) -> AccessMode {
    let request =
        serde_json::to_vec(&json!({ "root": "data", "op": "read", "path": "access.json" }))
            .unwrap_or_default();
    let Ok(bytes) = host.fs(&request) else {
        return AccessMode::default();
    };
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|value| serde_json::from_value::<AccessMode>(value.get("mode")?.clone()).ok())
        .unwrap_or_default()
}

fn load_channel(host: &dyn CoreHost) -> String {
    let request =
        serde_json::to_vec(&json!({ "root": "data", "op": "read", "path": "channel.json" }))
            .unwrap_or_default();
    let Ok(bytes) = host.fs(&request) else {
        return "stable".to_string();
    };
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|value| {
            value
                .get("channel")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .filter(|channel| channel == "stable" || channel == "dev")
        .unwrap_or_else(|| "stable".to_string())
}

fn load_catalog_url(host: &dyn CoreHost, configured: &str) -> String {
    let fallback = if configured.trim().is_empty() {
        DEFAULT_CATALOG_URL.to_string()
    } else {
        configured.trim().to_string()
    };
    let request = serde_json::to_vec(&json!({
        "root": "data",
        "op": "read",
        "path": "catalog.json",
    }))
    .unwrap_or_default();
    let Ok(bytes) = host.fs(&request) else {
        return fallback;
    };
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|value| {
            value
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|url| url.starts_with("https://"))
                .map(str::to_string)
        })
        .unwrap_or(fallback)
}

fn decode_output(reply: &Value) -> Result<Vec<u8>, String> {
    let encoded = reply
        .get("output_b64")
        .and_then(Value::as_str)
        .ok_or_else(|| "plugin call reply is missing `output_b64`".to_string())?;
    STANDARD
        .decode(encoded)
        .map_err(|error| format!("plugin call output is not base64: {error}"))
}

fn parse_tool_output(output: &[u8]) -> Value {
    serde_json::from_slice::<Value>(output)
        .unwrap_or_else(|_| json!(String::from_utf8_lossy(output).to_string()))
}

fn without_approval(input: &Value) -> Value {
    match input {
        Value::Object(original) => {
            let mut map = serde_json::Map::new();
            for (key, value) in original {
                if key != "approval" {
                    map.insert(key.clone(), value.clone());
                }
            }
            Value::Object(map)
        }
        _ => Value::Null,
    }
}

fn response_header<'a>(response: &'a Value, name: &str) -> Option<&'a str> {
    response
        .get("headers")?
        .as_array()?
        .iter()
        .find_map(|entry| {
            let pair = entry.as_array()?;
            if pair.len() != 2 || !pair[0].as_str()?.eq_ignore_ascii_case(name) {
                return None;
            }
            pair[1].as_str()
        })
}

/// Resolve a redirect `Location` against the URL that produced the redirect.
fn resolve_redirect_url(base: &str, location: &str) -> Result<String, String> {
    let location = location.trim();
    if location.is_empty() {
        return Err("catalog redirect has an empty Location header".to_string());
    }
    if location.starts_with("https://") || location.starts_with("http://") {
        return Ok(location.to_string());
    }
    if let Some(rest) = location.strip_prefix("//") {
        return Ok(format!("https:{rest}"));
    }
    let (scheme, after_scheme) = base
        .split_once("://")
        .ok_or_else(|| "catalog URL has no scheme".to_string())?;
    let (authority, path) = match after_scheme.find('/') {
        Some(index) => (&after_scheme[..index], &after_scheme[index..]),
        None => (after_scheme, "/"),
    };
    if location.starts_with('/') {
        return Ok(format!("{scheme}://{authority}{location}"));
    }
    let directory = match path.rfind('/') {
        Some(index) => &path[..=index],
        None => "/",
    };
    Ok(format!("{scheme}://{authority}{directory}{location}"))
}

fn ui_content_type(path: &str) -> &'static str {
    let extension = path.rsplit('.').next().unwrap_or_default();
    match extension {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn ui_text_error(status: u16, message: &str) -> AbiResponse {
    let mut response = AbiResponse::text(
        status,
        "text/plain; charset=utf-8",
        format!("{message}\n").into_bytes(),
    );
    response.headers.extend([
        ("cache-control".to_string(), "no-store".to_string()),
        ("x-content-type-options".to_string(), "nosniff".to_string()),
        ("content-security-policy".to_string(), UI_CSP.to_string()),
    ]);
    response
}

fn models_to_openai(value: &Value) -> Value {
    let items = value
        .get("models")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    // A provider may list bare ids (zenproxy) or `{id,name,provider}`
    // objects (model-openai); both become the same OpenAI model entry.
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut data = Vec::new();
    for item in items {
        let Some(flat) = flat_model_entry(item, "opencode") else {
            continue;
        };
        let Some(id) = flat.get("id").and_then(Value::as_str) else {
            continue;
        };
        if !seen.insert(id.to_string()) {
            continue;
        }
        let owned_by = flat
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("opencode");
        data.push(json!({
            "id": id,
            "object": "model",
            "created": 0,
            "owned_by": owned_by,
        }));
    }
    json!({ "object": "list", "data": data })
}

fn chat_to_openai(value: &Value, requested_model: &str, created: u64) -> Value {
    let content = value.get("content").cloned().unwrap_or(Value::Null);
    let tool_calls = value.get("tool_calls").cloned().unwrap_or(Value::Null);
    let usage = value.get("usage").cloned().unwrap_or(Value::Null);
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(requested_model);
    let finish_reason = match &tool_calls {
        Value::Array(calls) if !calls.is_empty() => "tool_calls",
        _ => "stop",
    };
    json!({
        "id": format!("chatcmpl-{created}"),
        "object": "chat.completion",
        "created": created,
        "model": model,
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": content,
                "tool_calls": tool_calls,
            },
            "finish_reason": finish_reason,
        }],
        "usage": usage,
    })
}

fn param_value(raw: &str) -> Value {
    match raw.parse::<i64>() {
        Ok(int) => json!(int),
        Err(_) => json!(raw),
    }
}

fn match_path(pattern: &str, path: &str) -> Option<Vec<(String, String)>> {
    let pattern_segments: Vec<&str> = pattern.trim_start_matches('/').split('/').collect();
    let path_segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    if pattern_segments.len() != path_segments.len() {
        return None;
    }
    let mut params = Vec::new();
    for (pattern_seg, path_seg) in pattern_segments.iter().zip(path_segments.iter()) {
        if pattern_seg.starts_with('{') && pattern_seg.ends_with('}') {
            let name = &pattern_seg[1..pattern_seg.len() - 1];
            params.push((name.to_string(), (*path_seg).to_string()));
        } else if pattern_seg != path_seg {
            return None;
        }
    }
    Some(params)
}

fn query_param(raw_path: &str, name: &str) -> Option<String> {
    let query = raw_path.split_once('?')?.1;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        let Some(key) = percent_decode(key, true) else {
            continue;
        };
        if key == name {
            return percent_decode(value, true);
        }
    }
    None
}

fn percent_decode(input: &str, plus_as_space: bool) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                if index + 2 >= bytes.len() {
                    return None;
                }
                let high = hex_value(bytes[index + 1])?;
                let low = hex_value(bytes[index + 2])?;
                out.push((high << 4) | low);
                index += 3;
            }
            b'+' if plus_as_space => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PackageInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub abi: u32,
    pub host_min: String,
    pub size: u64,
    pub sha256: String,
    pub channel: String,
    pub kind: String,
}

fn parse_core_manifest(text: &str, default_channel: &str, kind: &str) -> Option<PackageInfo> {
    let mut fields = std::collections::HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().to_string();
        let value = value
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .to_string();
        fields.insert(key, value);
    }
    let id = fields.get("id")?.clone();
    Some(PackageInfo {
        id,
        name: fields
            .get("name")
            .cloned()
            .unwrap_or_else(|| "unknown".to_string()),
        version: fields
            .get("version")
            .cloned()
            .unwrap_or_else(|| "0.0.0".to_string()),
        abi: fields
            .get("abi")
            .and_then(|value| value.parse().ok())
            .unwrap_or(0),
        host_min: fields.get("host_min").cloned().unwrap_or_default(),
        size: fields
            .get("size")
            .and_then(|value| value.parse().ok())
            .unwrap_or(0),
        sha256: fields.get("sha256").cloned().unwrap_or_default(),
        channel: fields
            .get("channel")
            .cloned()
            .unwrap_or_else(|| default_channel.to_string()),
        kind: kind.to_string(),
    })
}

fn dev_catalog_url(stable: &str) -> String {
    if let Some(prefix) = stable.strip_suffix("/plugins/catalog-v2.json") {
        return format!("{prefix}/plugins-dev/catalog-v2.json");
    }
    if let Some(prefix) = stable.strip_suffix("catalog-v2.json") {
        format!("{prefix}catalog-v2-dev.json")
    } else {
        stable.to_string()
    }
}

fn parse_package_body(body: &[u8]) -> Result<Value, (u16, Value)> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(json!({}));
    }
    let value: Value = serde_json::from_slice(body).map_err(|error| {
        (
            400,
            json!({ "error": format!("invalid JSON body: {error}") }),
        )
    })?;
    if value.is_object() {
        Ok(value)
    } else {
        Err((400, json!({ "error": "JSON body must be an object" })))
    }
}

impl Core {
    fn current_channel(&self) -> String {
        let guard = self
            .channel
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.as_str().to_string()
    }

    fn current_catalog_url(&self) -> String {
        let guard = self
            .catalog_url
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let url = guard.trim();
        if url.is_empty() {
            self.config.catalog_url.clone()
        } else {
            url.to_string()
        }
    }

    fn resolve_catalog_url(&self, request: &Value, channel: &str) -> String {
        let explicit = request
            .get("catalog_url")
            .and_then(Value::as_str)
            .or_else(|| request.get("url").and_then(Value::as_str))
            .map(str::trim)
            .filter(|url| !url.is_empty());
        if let Some(url) = explicit {
            return url.to_string();
        }
        let current = self.current_catalog_url();
        if channel == "dev" {
            dev_catalog_url(&current)
        } else {
            current
        }
    }

    fn read_core_slot(&self, slot: &str) -> Option<PackageInfo> {
        self.read_core_manifest_at(&format!("{slot}/core.toml"))
    }

    fn read_core_manifest_at(&self, path: &str) -> Option<PackageInfo> {
        let request =
            serde_json::to_vec(&json!({ "root": "core", "op": "read", "path": path })).ok()?;
        let bytes = self.host.fs(&request).ok()?;
        let text = std::str::from_utf8(&bytes).ok()?;
        let channel = self.current_channel();
        parse_core_manifest(text, &channel, "core")
    }

    fn fetch_catalog_package(&self, catalog_url: &str, id: &str) -> Result<Value, String> {
        let bytes = self.fetch_catalog_bytes(catalog_url)?;
        let catalog: Value = serde_json::from_slice(&bytes)
            .map_err(|error| format!("invalid catalog: invalid JSON: {error}"))?;
        let schema = catalog.get("schema").and_then(Value::as_u64).unwrap_or(0);
        if schema != 2 {
            return Err(format!(
                "invalid catalog: unsupported schema {schema} (expected 2)"
            ));
        }
        let packages = catalog
            .get("packages")
            .and_then(Value::as_array)
            .ok_or_else(|| "invalid catalog: missing `packages`".to_string())?;
        packages
            .iter()
            .find(|package| {
                package.get("id").and_then(Value::as_str) == Some(id)
                    && package.get("kind").and_then(Value::as_str) == Some("plugin")
            })
            .cloned()
            .ok_or_else(|| format!("package `{id}` not found in catalog"))
    }

    /// Fetch a catalog document, following HTTPS redirects. Each hop is a
    /// fresh `host_http` call, so the host's allowlist decides whether the
    /// redirect target is reachable.
    fn fetch_catalog_bytes(&self, catalog_url: &str) -> Result<Vec<u8>, String> {
        let mut url = catalog_url.trim().to_string();
        if !url.starts_with("https://") {
            return Err("catalog URL must use https://".to_string());
        }
        for _ in 0..=MAX_CATALOG_REDIRECTS {
            let request = serde_json::to_vec(&json!({
                "url": url,
                "method": "GET",
                "headers": [],
            }))
            .map_err(|error| error.to_string())?;
            let reply = self
                .host
                .http(&request)
                .map_err(|error| error.to_string())?;
            let response: Value = serde_json::from_slice(&reply)
                .map_err(|error| format!("invalid http reply: {error}"))?;
            let status = response.get("status").and_then(Value::as_u64).unwrap_or(0);
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                let location = response_header(&response, "location").ok_or_else(|| {
                    format!("catalog request returned HTTP {status} without a Location header")
                })?;
                url = resolve_redirect_url(&url, location)?;
                if !url.starts_with("https://") {
                    return Err(format!(
                        "catalog redirect to a non-https URL is not allowed: {url}"
                    ));
                }
                continue;
            }
            if !(200..300).contains(&status) {
                return Err(format!("catalog request returned HTTP {status}"));
            }
            let body_b64 = response
                .get("body_b64")
                .or_else(|| response.get("body_base64"))
                .and_then(Value::as_str)
                .unwrap_or("");
            return STANDARD
                .decode(body_b64)
                .map_err(|error| format!("catalog body is not base64: {error}"));
        }
        Err("catalog request exceeded the redirect limit".to_string())
    }

    fn approval_gate(&self, tool: &str, request: &Value) -> Option<(u16, Value)> {
        let input = without_approval(request);
        let input_bytes = serde_json::to_vec(&input).unwrap_or_default();
        match self.approvals.mode() {
            AccessMode::ReadOnly => Some((
                403,
                json!({ "error": format!("read-only mode: `{tool}` was not run") }),
            )),
            AccessMode::Full => None,
            AccessMode::Ask => match request.get("approval").and_then(Value::as_str) {
                None => {
                    let token = self.approvals.mint(tool, &input_bytes, self.now_ms());
                    Some((
                        200,
                        json!({
                            "requires_approval": true,
                            "approval": token,
                            "tool": tool,
                            "input": input,
                            "expires_in": APPROVAL_TTL_SECS,
                        }),
                    ))
                }
                Some(token) => {
                    match self
                        .approvals
                        .consume(token, tool, &input_bytes, self.now_ms())
                    {
                        Ok(()) => None,
                        Err(error) => Some((403, json!({ "error": error }))),
                    }
                }
            },
        }
    }

    fn packages_route(&self) -> (u16, Value) {
        let channel = self.current_channel();
        let mut core = Vec::new();
        for slot in ["current", "previous", "candidate"] {
            if let Some(info) = self.read_core_slot(slot) {
                let mut value = serde_json::to_value(&info).unwrap_or(Value::Null);
                if let Some(object) = value.as_object_mut() {
                    object.insert("slot".to_string(), json!(slot));
                    object.insert("state".to_string(), json!(slot));
                }
                core.push(value);
            }
        }
        if let Ok(bytes) = self.host.core_control(br#"{"op":"status"}"#)
            && let Ok(status) = serde_json::from_slice::<Value>(&bytes)
            && let Some(failed_slots) = status.get("failed").and_then(Value::as_array)
        {
            for failed in failed_slots {
                let Some(name) = failed.as_str() else {
                    continue;
                };
                if let Some(info) = self.read_core_manifest_at(&format!("failed/{name}/core.toml"))
                {
                    let mut value = serde_json::to_value(&info).unwrap_or(Value::Null);
                    if let Some(object) = value.as_object_mut() {
                        let slot = format!("failed/{name}");
                        object.insert("slot".to_string(), json!(slot));
                        object.insert("state".to_string(), json!("failed"));
                    }
                    core.push(value);
                }
            }
        }
        let mut ui = Vec::new();
        if let Ok(status) = self.ui_op("status") {
            let version = status
                .get("version")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    status
                        .get("version")
                        .and_then(Value::as_u64)
                        .map(|value| value.to_string())
                })
                .unwrap_or_default();
            ui.push(json!({
                "id": "ui",
                "name": "Default UI",
                "kind": "ui",
                "version": version,
                "channel": channel,
                "state": status.get("state").and_then(Value::as_str).unwrap_or("installed"),
            }));
        }
        let mut plugins = Vec::new();
        if let Ok(reply) = self.plugin_op(json!({ "op": "plugins" })) {
            let items = reply
                .get("plugins")
                .and_then(Value::as_array)
                .or_else(|| reply.as_array());
            if let Some(list) = items {
                for item in list {
                    let Some(id) = item.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    plugins.push(json!({
                        "id": id,
                        "kind": "plugin",
                        "name": item.get("name").cloned().unwrap_or(Value::Null),
                        "version": item.get("version").cloned().unwrap_or(Value::Null),
                        "channel": channel,
                        "state": item
                            .get("status")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| {
                                if item
                                    .get("enabled")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(true)
                                {
                                    "installed".to_string()
                                } else {
                                    "disabled".to_string()
                                }
                            }),
                    }));
                }
            }
        }
        (
            200,
            json!({
                "result": {
                    "channel": channel,
                    "catalog_url": self.current_catalog_url(),
                    "core": core,
                    "ui": ui,
                    "plugins": plugins,
                }
            }),
        )
    }

    fn install_package_route(&self, body: &[u8]) -> (u16, Value) {
        let request: Value = match serde_json::from_slice(body) {
            Ok(value) => value,
            Err(error) => {
                return (
                    400,
                    json!({ "error": format!("invalid JSON body: {error}") }),
                );
            }
        };
        let Some(id) = request.get("id").and_then(Value::as_str) else {
            return (400, json!({ "error": "missing `id`" }));
        };
        let tool = match id {
            "core" => "package.core.install",
            "ui" => "package.ui.install",
            _ => "package.plugin.install",
        };
        if let Some(response) = self.approval_gate(tool, &request) {
            return response;
        }
        let channel = request
            .get("channel")
            .and_then(Value::as_str)
            .filter(|channel| *channel == "stable" || *channel == "dev")
            .map(str::to_string)
            .unwrap_or_else(|| self.current_channel());
        match id {
            "core" => {
                let catalog_url = self.resolve_catalog_url(&request, &channel);
                let control = match serde_json::to_vec(&json!({
                    "op": "install",
                    "channel": channel,
                    "url": catalog_url,
                    "force": true,
                })) {
                    Ok(bytes) => bytes,
                    Err(error) => return (500, json!({ "error": error.to_string() })),
                };
                match self.host.core_control(&control) {
                    Ok(bytes) => {
                        let result: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                        (200, json!({ "result": result }))
                    }
                    Err(error) => {
                        let status = match &error {
                            HostError::InvalidInput(_) => 400,
                            HostError::PermissionDenied(_) | HostError::ApprovalDenied(_) => 403,
                            _ => 502,
                        };
                        (status, json!({ "error": error.to_string() }))
                    }
                }
            }
            "ui" => {
                let catalog_url = self.resolve_catalog_url(&request, &channel);
                let control = match serde_json::to_vec(&json!({
                    "op": "install_ui",
                    "channel": channel,
                    "url": catalog_url,
                })) {
                    Ok(bytes) => bytes,
                    Err(error) => return (500, json!({ "error": error.to_string() })),
                };
                match self.host.core_control(&control) {
                    Ok(bytes) => {
                        let result: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                        (200, json!({ "result": result }))
                    }
                    Err(error) => (502, json!({ "error": error.to_string() })),
                }
            }
            _ => {
                let explicit_source = ["url", "archive_base64", "dir"].iter().any(|field| {
                    request
                        .get(*field)
                        .and_then(Value::as_str)
                        .is_some_and(|value| !value.trim().is_empty())
                });
                let install_request = if explicit_source {
                    let mut value = request.clone();
                    if let Some(object) = value.as_object_mut() {
                        object.remove("approval");
                        object.remove("channel");
                    }
                    value
                } else {
                    let catalog_url = self.resolve_catalog_url(&request, &channel);
                    let package = match self.fetch_catalog_package(&catalog_url, id) {
                        Ok(package) => package,
                        Err(error) => return (502, json!({ "error": error })),
                    };
                    let runtime = package
                        .get("runtime")
                        .and_then(Value::as_str)
                        .filter(|runtime| !runtime.is_empty())
                        .unwrap_or("wasm");
                    if runtime != "wasm" {
                        return (
                            400,
                            json!({
                                "error": format!(
                                    "package `{id}` uses unsupported runtime `{runtime}`; only WASM plugins are supported"
                                )
                            }),
                        );
                    }
                    let Some(url) = package
                        .get("url")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|url| !url.is_empty())
                    else {
                        return (
                            502,
                            json!({ "error": format!("package `{id}` has no url in catalog") }),
                        );
                    };
                    if !url.starts_with("https://") {
                        return (400, json!({ "error": "package url must use https://" }));
                    }
                    let mut value = json!({
                        "url": url,
                        "overwrite": true,
                    });
                    if let Some(sha256) = package.get("sha256").and_then(Value::as_str)
                        && let Some(object) = value.as_object_mut()
                    {
                        object.insert("sha256".to_string(), json!(sha256));
                    }
                    value
                };
                match self.plugin_op(json!({ "op": "install", "request": install_request })) {
                    Ok(result) => (200, json!({ "result": result })),
                    Err(error) => (400, json!({ "error": error })),
                }
            }
        }
    }

    fn rollback_package_route(&self, id: &str, approval: Option<&str>) -> (u16, Value) {
        let tool = match id {
            "core" => "package.core.rollback",
            "ui" => "package.ui.rollback",
            _ => "package.plugin.rollback",
        };
        let input = json!({ "id": id });
        let input_bytes = serde_json::to_vec(&input).unwrap_or_default();
        match self.approvals.mode() {
            AccessMode::ReadOnly => {
                return (
                    403,
                    json!({ "error": format!("read-only mode: `{tool}` was not run") }),
                );
            }
            AccessMode::Full => {}
            AccessMode::Ask => match approval {
                None => {
                    let token = self.approvals.mint(tool, &input_bytes, self.now_ms());
                    return (
                        200,
                        json!({
                            "requires_approval": true,
                            "approval": token,
                            "tool": tool,
                            "input": input,
                            "expires_in": APPROVAL_TTL_SECS,
                        }),
                    );
                }
                Some(token) => {
                    if let Err(error) =
                        self.approvals
                            .consume(token, tool, &input_bytes, self.now_ms())
                    {
                        return (403, json!({ "error": error }));
                    }
                }
            },
        }
        if id != "core" && id != "ui" {
            return match self.plugin_op(json!({
                "op": "rollback",
                "plugin": id,
                "steps": 1,
            })) {
                Ok(result) => (200, json!({ "result": result })),
                Err(error) => (400, json!({ "error": error })),
            };
        }
        let op = if id == "ui" {
            "rollback_ui"
        } else {
            "rollback"
        };
        let control = match serde_json::to_vec(&json!({ "op": op })) {
            Ok(bytes) => bytes,
            Err(error) => return (500, json!({ "error": error.to_string() })),
        };
        match self.host.core_control(&control) {
            Ok(bytes) => (
                200,
                json!({ "result": serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null) }),
            ),
            Err(error) => (502, json!({ "error": error.to_string() })),
        }
    }

    fn set_channel_package_route(&self, body: &[u8]) -> (u16, Value) {
        let request: Value = match serde_json::from_slice(body) {
            Ok(value) => value,
            Err(error) => {
                return (
                    400,
                    json!({ "error": format!("invalid JSON body: {error}") }),
                );
            }
        };
        let Some(id) = request.get("id").and_then(Value::as_str) else {
            return (400, json!({ "error": "missing `id`" }));
        };
        let Some(channel) = request.get("channel").and_then(Value::as_str) else {
            return (400, json!({ "error": "missing `channel`" }));
        };
        if channel != "stable" && channel != "dev" {
            return (400, json!({ "error": "channel must be `stable` or `dev`" }));
        }
        if let Some(response) = self.approval_gate("package.channel", &request) {
            return response;
        }
        let text = json!({ "channel": channel }).to_string();
        let fs_request = match serde_json::to_vec(&json!({
            "root": "data",
            "op": "write",
            "path": "channel.json",
            "content_b64": STANDARD.encode(text.as_bytes()),
        })) {
            Ok(bytes) => bytes,
            Err(error) => return (500, json!({ "error": error.to_string() })),
        };
        if let Err(error) = self.host.fs(&fs_request) {
            return (500, json!({ "error": error.to_string() }));
        }
        match self.channel.write() {
            Ok(mut guard) => *guard = channel.to_string(),
            Err(poisoned) => *poisoned.into_inner() = channel.to_string(),
        }
        (200, json!({ "result": { "id": id, "channel": channel } }))
    }

    fn set_catalog_package_route(&self, body: &[u8]) -> (u16, Value) {
        let request = match parse_package_body(body) {
            Ok(value) => value,
            Err(response) => return response,
        };
        let Some(url) = request
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|url| !url.is_empty())
        else {
            return (400, json!({ "error": "missing `url`" }));
        };
        if !url.starts_with("https://") {
            return (400, json!({ "error": "`url` must use https://" }));
        }
        if let Some(response) = self.approval_gate("package.catalog", &request) {
            return response;
        }
        let control = match serde_json::to_vec(&json!({
            "op": "set_catalog_url",
            "url": url,
        })) {
            Ok(bytes) => bytes,
            Err(error) => return (500, json!({ "error": error.to_string() })),
        };
        if let Err(error) = self.host.core_control(&control) {
            let status = match error {
                HostError::InvalidInput(_) => 400,
                HostError::PermissionDenied(_) | HostError::ApprovalDenied(_) => 403,
                _ => 502,
            };
            return (status, json!({ "error": error.to_string() }));
        }
        let text = json!({ "url": url }).to_string();
        let fs_request = match serde_json::to_vec(&json!({
            "root": "data",
            "op": "write",
            "path": "catalog.json",
            "content_b64": STANDARD.encode(text.as_bytes()),
        })) {
            Ok(bytes) => bytes,
            Err(error) => return (500, json!({ "error": error.to_string() })),
        };
        if let Err(error) = self.host.fs(&fs_request) {
            return (500, json!({ "error": error.to_string() }));
        }
        match self.catalog_url.write() {
            Ok(mut guard) => *guard = url.to_string(),
            Err(poisoned) => *poisoned.into_inner() = url.to_string(),
        }
        (200, json!({ "result": { "catalog_url": url } }))
    }

    fn packages_action_route(&self, id: &str, action: &str, body: &[u8]) -> (u16, Value) {
        match action {
            "install" => {
                let mut request = match parse_package_body(body) {
                    Ok(value) => value,
                    Err(response) => return response,
                };
                if let Some(object) = request.as_object_mut() {
                    if !object.contains_key("id") {
                        object.insert("id".to_string(), json!(id));
                    }
                }
                let bytes = serde_json::to_vec(&request).unwrap_or_default();
                self.install_package(&bytes)
            }
            "rollback" => {
                let approval = if body.iter().all(u8::is_ascii_whitespace) {
                    None
                } else {
                    match serde_json::from_slice::<Value>(body) {
                        Ok(Value::Object(map)) => map
                            .get("approval")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        Ok(_) => {
                            return (400, json!({ "error": "invalid JSON body" }));
                        }
                        Err(error) => {
                            return (
                                400,
                                json!({ "error": format!("invalid JSON body: {error}") }),
                            );
                        }
                    }
                };
                self.rollback_package(id, approval.as_deref())
            }
            "channel" => {
                let mut request = match parse_package_body(body) {
                    Ok(value) => value,
                    Err(response) => return response,
                };
                if let Some(object) = request.as_object_mut() {
                    if !object.contains_key("id") {
                        object.insert("id".to_string(), json!(id));
                    }
                }
                let bytes = serde_json::to_vec(&request).unwrap_or_default();
                self.set_channel_package(&bytes)
            }
            _ => (
                404,
                json!({ "error": format!("unknown package action `{action}`") }),
            ),
        }
    }

    /// List installed core slots, UI and plugin packages with their channel.
    pub fn packages(&self) -> (u16, Value) {
        self.packages_route()
    }

    /// Install or update a package from the catalog (with approval in `ask` mode).
    pub fn install_package(&self, body: &[u8]) -> (u16, Value) {
        self.install_package_route(body)
    }

    /// Rollback a package to its previous slot (with approval in `ask` mode).
    pub fn rollback_package(&self, id: &str, approval: Option<&str>) -> (u16, Value) {
        self.rollback_package_route(id, approval)
    }

    /// Switch the package channel between `stable` and `dev`.
    pub fn set_channel_package(&self, body: &[u8]) -> (u16, Value) {
        self.set_channel_package_route(body)
    }

    /// Set the catalog URL used for package operations.
    pub fn set_catalog_package(&self, body: &[u8]) -> (u16, Value) {
        self.set_catalog_package_route(body)
    }
}

#[cfg(test)]
mod tests;
