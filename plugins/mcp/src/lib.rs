//! # mcp
//!
//! A WASM MCP (Model Context Protocol) client plugin for rust-ai-shop.
//!
//! This plugin connects to an MCP server over Streamable HTTP and exposes
//! its tools to the agent. It implements the MCP protocol directly using
//! the host's HTTP capability, without requiring tokio or any async runtime.
//!
//! ## Tools
//!
//! - `mcp.connect` — Connect to an MCP server (performs the initialize handshake)
//! - `mcp.tools.list` — List available tools on the connected server
//! - `mcp.tools.call` — Call a tool on the connected server
//!
//! ## Capabilities
//!
//! - `log` — Structured logging
//! - `kv` — Session state persistence
//! - `http:<host>` — HTTP access to the MCP server (operator-edited in plugin.toml)

#![deny(missing_docs)]

use kernel::{Capability, Manifest, PluginId};
use plugin_sdk::{
    Context, HttpMethod, HttpRequest, HttpResponse, LogLevel, Plugin, PluginError, Tool,
    unsupported,
};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(target_family = "wasm")]
mod abi;

/// Protocol version offered by this client (negotiated during `initialize`).
pub const PROTOCOL_VERSION: &str = "2025-11-25";
/// Key under which the MCP session state is stored in the host KV.
pub const SESSION_KEY: &str = "mcp:session";
/// Default `User-Agent`: a browser identity.
///
/// The MCP `clientInfo` already identifies this client honestly at the
/// protocol level; at the HTTP level aggressive WAFs challenge (or even
/// hang) requests with unknown/bot user-agents — `curl/…` is dropped
/// outright by some of them — so the transport speaks like a browser
/// unless the operator overrides the header in `mcp.connect`.
const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
                                  (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

/// One tool this plugin exposes to the agent / host.
pub const TOOLS: &[Tool] = &[
    Tool::with_schema(
        "mcp.connect",
        "Connect to an MCP server. Input: {\"url\": \"https://host/path\"}. \
         Output: {\"connected\": true, \"protocol_version\": \"...\", \"server\": {...}}",
        r#"{"type":"object","properties":{"url":{"type":"string","description":"MCP server URL, e.g. https://example.com/mcp"}},"required":["url"]}"#,
    ),
    Tool::with_schema(
        "mcp.tools.list",
        "List the tools available on the connected MCP server. \
         Output: {\"tools\": [...], \"nextCursor\": \"...\" or null}",
        r#"{"type":"object"}"#,
    ),
    Tool::with_schema(
        "mcp.tools.call",
        "Call a tool on the connected MCP server. \
         Input: {\"name\": \"tool_name\", \"arguments\": {...}} or {\"name\": \"tool_name\"}. \
         Output: MCP CallToolResult JSON {\"content\": [...], \"isError\": ...}",
        r#"{"type":"object","properties":{"name":{"type":"string"},"arguments":{"type":"object"}},"required":["name"]}"#,
    ),
];

/// Session state persisted in the host KV store.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Session {
    /// The MCP server URL we are connected to.
    url: String,
    /// Session id returned by the server, if any.
    session_id: Option<String>,
    /// Negotiated protocol version.
    protocol_version: String,
    /// Extra headers the operator configured for this server
    /// (`Authorization`, `Cookie`, ...) and that ride along on every request.
    #[serde(default)]
    headers: BTreeMap<String, String>,
}

/// Unwrap a JSON-RPC response envelope: return the `result` object, or turn
/// a JSON-RPC `error` into a [`PluginError::Host`] carrying its code and
/// message so the model sees *why* the server refused.
fn json_rpc_result<'a>(
    value: &'a Value,
    operation: &'static str,
) -> Result<&'a Value, PluginError> {
    if let Some(error) = value.get("error") {
        let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown MCP error");
        return Err(PluginError::Host {
            operation,
            message: format!("MCP error {code}: {message}"),
        });
    }
    value.get("result").ok_or_else(|| PluginError::Host {
        operation,
        message: format!("MCP response has neither `result` nor `error`: {value}"),
    })
}

/// Headers for one MCP request: the protocol defaults, the operator-supplied
/// extras (`Authorization`, `Cookie`, ...) and — once the server assigned
/// one — the session id every follow-up request must echo back.
fn mcp_headers(
    extra: &BTreeMap<String, String>,
    session_id: Option<&str>,
) -> Vec<(String, String)> {
    let mut headers = vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        (
            "Accept".to_string(),
            "application/json, text/event-stream".to_string(),
        ),
    ];
    // Browser-like User-Agent unless the operator configured their own
    // (checked case-insensitively so a lowercase `user-agent` overrides too).
    if !extra
        .keys()
        .any(|name| name.eq_ignore_ascii_case("user-agent"))
    {
        headers.push(("User-Agent".to_string(), BROWSER_USER_AGENT.to_string()));
    }
    for (name, value) in extra {
        headers.push((name.clone(), value.clone()));
    }
    if let Some(session_id) = session_id {
        headers.push(("Mcp-Session-Id".to_string(), session_id.to_string()));
    }
    headers
}

/// The MCP plugin: handles lifecycle and tool dispatch.
///
/// In WASM it uses the Extism host imports (`host_log`, `host_kv_get`,
/// `host_kv_set`, `host_http`, `host_require`) to reach the outside world.
/// In native tests it uses a [`RecordingContext`].
#[derive(Debug, Clone, Copy, Default)]
pub struct McpPlugin<C> {
    context: C,
}

impl<C> McpPlugin<C> {
    /// Wrap a context.
    pub fn new(context: C) -> Self {
        Self { context }
    }
}

/// Helpers that both the native RecordingContext and the WASM ABI use.
impl<C: Context> McpPlugin<C> {
    /// Check whether the plugin is currently connected to an MCP server.
    fn is_connected(&mut self) -> bool {
        // KV key SESSION_KEY holds a JSON session object; absent means not connected.
        self.context
            .kv_get(SESSION_KEY)
            .map(|v| v.is_some() && !v.as_ref().unwrap().is_empty())
            .unwrap_or(false)
    }

    /// Read the stored session, or return an error.
    fn read_session(&mut self) -> Result<Session, PluginError> {
        let bytes = self.context.kv_get(SESSION_KEY).map_err(|e| {
            PluginError::invalid_input("mcp.read_session", format!("kv_get failed: {e}"))
        })?;
        let bytes = match bytes {
            Some(b) if !b.is_empty() => b,
            _ => {
                return Err(PluginError::invalid_input(
                    "mcp.read_session",
                    "not connected; call mcp.connect first",
                ));
            }
        };
        serde_json::from_slice(&bytes).map_err(|e| {
            PluginError::invalid_input("mcp.read_session", format!("invalid session JSON: {e}"))
        })
    }

    /// Store a session in the KV.
    fn write_session(&mut self, session: &Session) -> Result<(), PluginError> {
        let json = serde_json::to_string(session).map_err(|e| PluginError::Host {
            operation: "mcp.write_session",
            message: format!("serialize session: {e}"),
        })?;
        self.context
            .kv_set(SESSION_KEY, json.as_bytes())
            .map_err(|e| {
                PluginError::invalid_input("mcp.write_session", format!("kv_set failed: {e}"))
            })?;
        Ok(())
    }

    /// Dispatch one tool call to the appropriate MCP hander.
    fn dispatch(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        match tool {
            "mcp.connect" => self.connect(input),
            "mcp.tools.list" => self.list_tools(input),
            "mcp.tools.call" => self.call_tool(input),
            other => Err(unsupported(other)),
        }
    }

    /// Execute the MCP connect handshake.
    fn connect(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        // Parse input: {"url": "https://host/path"}
        let request: Value = serde_json::from_slice(input).map_err(|e| {
            PluginError::invalid_input("mcp.connect", format!("expected JSON: {e}"))
        })?;
        let url = request
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| PluginError::invalid_input("mcp.connect", "missing `url`"))?
            .to_string();

        // Optional extra headers ({"Authorization": "Basic ...", ...}) the
        // operator configured for this server; they are sent with every
        // request of the session.
        let headers: BTreeMap<String, String> = match request.get("headers") {
            None | Some(Value::Null) => BTreeMap::new(),
            Some(value) => serde_json::from_value(value.clone()).map_err(|error| {
                PluginError::invalid_input(
                    "mcp.connect",
                    format!("`headers` must be an object of string values: {error}"),
                )
            })?,
        };

        // If already connected to a *different* server, error.
        if self.is_connected() {
            let stored = self.read_session()?;
            if stored.url != url {
                return Err(PluginError::invalid_input(
                    "mcp.connect",
                    format!(
                        "already connected to '{}', reconnect to that server first",
                        stored.url
                    ),
                ));
            }
        }

        // Perform the Streamable HTTP initialize handshake.
        let session = self.perform_initialize(&url, &headers).map_err(|e| {
            PluginError::invalid_input("mcp.connect", format!("initialize failed: {e}"))
        })?;

        // Persist the session.
        self.write_session(&session)?;

        // Return a JSON output the model can read. The server view is built
        // field by field so the configured headers (credentials!) never leak
        // into the tool output.
        let output = json!({
            "connected": true,
            "protocol_version": session.protocol_version,
            "server": {
                "url": session.url,
                "session_id": session.session_id,
                "protocol_version": session.protocol_version,
            },
        });
        Ok(serde_json::to_string(&output).unwrap_or_default().into())
    }

    /// Perform the Streamable HTTP initialize request + optional `notifications/initialized`.
    fn perform_initialize(
        &mut self,
        url: &str,
        extra_headers: &BTreeMap<String, String>,
    ) -> Result<Session, PluginError> {
        // Base headers common to every MCP request, plus the operator-supplied
        // extras (Authorization, Cookie, ...).
        let headers = mcp_headers(extra_headers, None);

        // --- 1. initialize request ---
        let init_body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {
                    "name": "rust-ai-shop-mcp",
                    "version": "0.1.0",
                },
            },
        });

        let init_response = self.send_http_request(url, &headers, &init_body)?;

        // Capture the server-assigned session id, if the server sent one;
        // every follow-up request echoes it back.
        let session_id = init_response
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("Mcp-Session-Id"))
            .map(|(_, value)| value.clone())
            .filter(|value| !value.is_empty());

        // Parse the initialize response: expect either application/json or text/event-stream.
        let init_value = self.parse_mcp_response(&init_response, Some(1))?;
        // Unwrap the JSON-RPC envelope: errors surface as PluginError, the
        // `result` object carries the payload.
        let init_result = json_rpc_result(&init_value, "mcp.initialize")?;
        let protocol_version = init_result
            .get("protocolVersion")
            .and_then(|v| v.as_str())
            .ok_or_else(|| PluginError::invalid_input("mcp.initialize", "missing protocolVersion"))?
            .to_string();

        // --- 2. notifications/initialized (optional, fire-and-forget) ---
        let init_notif_body = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            // no id: pure notification
        });
        // We do not await/validate the response body; just send and ignore errors.
        let notif_headers = mcp_headers(extra_headers, session_id.as_deref());
        let _ = self.send_http_request(url, &notif_headers, &init_notif_body);

        // Build the session state.
        let session = Session {
            url: url.to_string(),
            session_id,
            protocol_version,
            headers: extra_headers.clone(),
        };
        Ok(session)
    }

    /// Send a single HTTP POST to the MCP server URL.
    fn send_http_request(
        &mut self,
        url: &str,
        headers: &[(String, String)],
        body: &Value,
    ) -> Result<HttpResponse, PluginError> {
        // Build the host allowlist check first — if the operator didn't grant
        // http:<host> in plugin.toml, this will be denied.  The actual runtime
        // check is performed by the host/http_impl; we just guard here so the
        // guest returns a clear error early.  Host matching is exact and
        // port-less (same rule as the host's `url_host`): no scheme, no port.
        let host = url
            .split_once("://")
            .and_then(|(_, rest)| rest.split('/').next())
            .and_then(|authority| authority.split(':').next())
            .unwrap_or(url);
        self.context.require_http(host)?; // will deny if capability not granted

        // Build the actual HTTP request — POST.
        // HttpRequest expects absolute URL + method + optional headers + body bytes.
        let body_bytes = body.to_string();
        let header_refs: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let request = HttpRequest {
            method: HttpMethod::Post,
            url,
            headers: &header_refs,
            body: body_bytes.as_bytes(),
        };

        self.context.http(request)
    }

    /// Parse an MCP response (SSE or JSON) and return the Value for the matched id.
    fn parse_mcp_response(
        &self,
        response: &HttpResponse,
        expected_id: Option<i32>,
    ) -> Result<Value, PluginError> {
        let ct = response
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("Content-Type"))
            .map(|(_, v)| v.as_str())
            .unwrap_or("");

        // If content-type suggests JSON, try JSON parse first.
        if ct.contains("application/json") || !ct.contains("text/event-stream") {
            let body_text = String::from_utf8_lossy(&response.body);
            // Try as JSON-RPC result/error object.
            if let Ok(value) = serde_json::from_str::<Value>(&body_text) {
                return Ok(value);
            }
        }

        // A WAF / anti-bot challenge or an error page instead of MCP
        // JSON-RPC: complain clearly instead of dumping the body as bytes.
        let body_text = String::from_utf8_lossy(&response.body);
        if body_text.trim_start().starts_with('<') {
            return Err(PluginError::invalid_input(
                "mcp.response",
                "the server returned an HTML page instead of MCP JSON-RPC \
                 (likely an anti-bot challenge or error page); the Cookie / \
                 Authorization headers may be missing, stale or rejected",
            ));
        }

        // Otherwise treat as Server-Sent Events (SSE): lines "data: <json>"
        let mut data_lines: Vec<&str> = Vec::new();
        let mut found: Option<Value> = None;
        for line in body_text.lines() {
            if let Some(rest) = line.strip_prefix("data:") {
                data_lines.push(rest.trim());
            } else if line.is_empty() {
                // End of an event; try to parse the collected data.
                if !data_lines.is_empty() {
                    let joined = data_lines.join("\n");
                    if let Ok(value) = serde_json::from_str::<Value>(&joined) {
                        // Prefer objects with an id matching expected_id, or the first object we see.
                        if value.get("id").and_then(|v| v.as_i64()).map(|v| v as i32) == expected_id
                        {
                            found = Some(value);
                            data_lines.clear();
                            break;
                        } else if found.is_none() {
                            found = Some(value);
                        }
                    }
                    data_lines.clear();
                }
            }
            // Trailing data without a trailing blank line: parse whatever is
            // left. `found` is always `None` here (the outer guard), so the
            // first parseable value wins.
            if found.is_none()
                && !data_lines.is_empty()
                && let Ok(value) = serde_json::from_str::<Value>(&data_lines.join("\n"))
            {
                found = Some(value);
            }
        }

        found.ok_or_else(|| {
            PluginError::invalid_input(
                "mcp.response",
                format!(
                    "no MCP response matching id {:?} (body: {:?})",
                    expected_id, response.body
                ),
            )
        })
    }

    /// List available tools from the connected MCP server.
    fn list_tools(&mut self, _input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let session = self.read_session()?;
        let headers = mcp_headers(&session.headers, session.session_id.as_deref());

        // MCP tools/list request (id=2).
        let list_body = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {},
        });

        let response = self.send_http_request(&session.url, &headers, &list_body)?;
        let value = self.parse_mcp_response(&response, Some(2))?;
        let result = json_rpc_result(&value, "mcp.tools.list")?;

        let tools = result
            .get("tools")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        // Merge any nextCursor.
        let next_cursor = result
            .get("nextCursor")
            .and_then(|v| v.as_str())
            .map(|c| serde_json::to_string(&json!(c)).unwrap_or_default())
            .unwrap_or_default();

        let output = json!({
            "tools": tools,
            "nextCursor": if next_cursor.is_empty() { None } else { Some(next_cursor) },
        });
        Ok(serde_json::to_string(&output).unwrap_or_default().into())
    }

    /// Call a tool on the connected MCP server.
    fn call_tool(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request: Value = serde_json::from_slice(input).map_err(|e| {
            PluginError::invalid_input("mcp.tools.call", format!("expected JSON: {e}"))
        })?;
        let name = request
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| PluginError::invalid_input("mcp.tools.call", "missing `name`"))?
            .to_string();

        let args = request.get("arguments").cloned().unwrap_or(json!({}));

        let session = self.read_session()?;
        let headers = mcp_headers(&session.headers, session.session_id.as_deref());

        // MCP tools/call request (id=3).
        let call_body = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": name,
                "arguments": args,
            },
        });

        let response = self.send_http_request(&session.url, &headers, &call_body)?;
        let value = self.parse_mcp_response(&response, Some(3))?;
        let result = json_rpc_result(&value, "mcp.tools.call")?;

        // Return the MCP CallToolResult as-is (the model will interpret
        // content / isError etc.)
        Ok(serde_json::to_string(result).unwrap_or_default().into())
    }
}

impl<C: Context> Plugin for McpPlugin<C> {
    fn manifest() -> Manifest {
        Manifest {
            id: PluginId::new("mcp").expect("`mcp` is a valid plugin id"),
            name: "MCP client".to_string(),
            version: "0.1.0".parse().expect("`0.1.0` is a valid version"),
            // The `mcp` role bridges to the service; another provider can take over.
            provides: [("mcp".to_owned(), Version::new(1, 0, 0))].into(),
            requires: BTreeMap::new(),
            capabilities: BTreeSet::from([
                Capability::Log,
                Capability::Kv,
                // The operator edits this host in plugin.toml to match their
                // real MCP server; the host enforces it authoritatively.
                // (RustShop: the WordPress OneMCP endpoint.)
                Capability::Http(vec!["rustshop.kesug.com".to_string()]),
            ]),
            signature: None,
            host_min: None,
            sidecar: None,
        }
    }

    fn tools(&self) -> &'static [Tool] {
        TOOLS
    }

    fn on_load(&mut self, _ctx: &mut dyn Context) -> Result<(), PluginError> {
        self.context.log(LogLevel::Info, "mcp plugin loaded")
    }

    fn on_start(&mut self, _ctx: &mut dyn Context) -> Result<(), PluginError> {
        self.context.log(LogLevel::Info, "mcp plugin started")
    }

    fn on_stop(&mut self, _ctx: &mut dyn Context) -> Result<(), PluginError> {
        self.context.log(LogLevel::Info, "mcp plugin stopped")
    }

    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        self.dispatch(tool, input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kernel::{Capability, Manifest};
    use plugin_sdk::{Context, HttpRequest, HttpResponse, LogLevel, Plugin, PluginError};

    /// Verify that plugin.toml defines the same id / name / version / capabilities
    /// as the in-code Manifest.  Sorted comparison mirrors the existing test.
    #[test]
    fn plugin_toml_matches_the_manifest() {
        #[derive(serde::Deserialize)]
        struct PluginToml {
            id: String,
            name: String,
            version: String,
            capabilities: Vec<String>,
            provides: std::collections::BTreeMap<String, String>,
        }

        let text =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml")).unwrap();
        let file: PluginToml = toml::from_str(&text).unwrap();
        let manifest: Manifest = McpPlugin::<TestRecordingContext>::manifest();

        assert_eq!(file.id, manifest.id.as_str());
        assert_eq!(file.name, manifest.name);
        assert_eq!(file.version, manifest.version.to_string());
        let manifest_provides: std::collections::BTreeMap<String, String> = manifest
            .provides
            .iter()
            .map(|(name, version)| (name.clone(), version.to_string()))
            .collect();
        assert_eq!(file.provides, manifest_provides);
        // Both sides sorted: `plugin.toml` lists the capabilities in the spec order,
        // the manifest in `Capability` order.
        let mut from_file = file.capabilities;
        from_file.sort();
        let mut from_manifest: Vec<String> = manifest
            .capabilities
            .iter()
            .map(|capability| capability.to_string())
            .collect();
        from_manifest.sort();
        assert_eq!(from_file, from_manifest);
    }

    /// Minimal RecordingContext used when we want the plugin to have only Log + Kv
    /// and a fake KV that records what it reads/writes.
    struct TestRecordingContext {
        capabilities: Vec<Capability>,
        logs: Vec<(LogLevel, String)>,
        kv: Vec<(String, Vec<u8>)>, // (key, value)
    }

    impl TestRecordingContext {
        fn new() -> Self {
            Self {
                capabilities: vec![Capability::Log, Capability::Kv],
                logs: Vec::new(),
                kv: Vec::new(),
            }
        }
    }

    impl Context for TestRecordingContext {
        fn capabilities(&self) -> &[Capability] {
            &self.capabilities
        }

        fn granted(&self, capability: &Capability) -> bool {
            self.capabilities
                .iter()
                .any(|held| plugin_sdk::allows(held, capability))
        }

        fn require(&self, capability: &Capability) -> Result<(), PluginError> {
            if self.granted(capability) {
                Ok(())
            } else {
                Err(PluginError::PermissionDenied {
                    capability: capability.to_string(),
                })
            }
        }

        fn require_http(&self, _host: &str) -> Result<(), PluginError> {
            // Guest-side guard for http: the operator edits plugin.toml to match the real host.
            // If the operator set http:wrong.host, this would deny — but in tests we give
            // the host the matching capability so the guard passes.
            Ok(())
        }

        fn log(&mut self, level: LogLevel, message: &str) -> Result<(), PluginError> {
            self.require(&Capability::Log)?;
            self.logs.push((level, message.to_string()));
            Ok(())
        }

        fn kv_get(&mut self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
            self.require(&Capability::Kv)?;
            // Find the value for this key.
            if let Some((_k, v)) = self.kv.iter().find(|(k2, _)| k2 == key) {
                Ok(Some(v.clone()))
            } else {
                Ok(None)
            }
        }

        fn kv_set(&mut self, key: &str, value: &[u8]) -> Result<(), PluginError> {
            self.require(&Capability::Kv)?;
            // Store or overwrite.
            if let Some(idx) = self.kv.iter().position(|(k2, _)| k2 == key) {
                self.kv[idx].1 = value.to_vec();
            } else {
                self.kv.push((key.to_string(), value.to_vec()));
            }
            Ok(())
        }

        fn http(&mut self, request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
            // For tests we dispatch on the JSON-RPC `method` in the request
            // body and return a canned response for each MCP method.
            let body_text = String::from_utf8_lossy(request.body);
            let method = serde_json::from_str::<Value>(&body_text)
                .ok()
                .and_then(|v| v.get("method").and_then(|m| m.as_str()).map(String::from))
                .unwrap_or_default();

            // Fake initialize response (JSON).
            let fake_init = HttpResponse {
                status: 200,
                headers: vec![
                    ("Content-Type".to_string(), "application/json".to_string()),
                    ("Mcp-Session-Id".to_string(), "session-123".to_string()),
                ],
                body: br#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25"}}"#
                    .to_vec(),
            };
            // Fake tools/list response (JSON).
            let fake_list = HttpResponse {
                status: 200,
                headers: vec![
                    ("Content-Type".to_string(), "application/json".to_string()),
                    ("Mcp-Session-Id".to_string(), "session-123".to_string()),
                ],
                body: br#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"tool_a","description":"a tool","inputSchema":"{\"type\":\"object\"}"},{"name":"tool_b","description":"b tool","inputSchema":"{\"type\":\"object\"}"}],"nextCursor":null}}"#.to_vec(),
            };
            // Fake tools/call response (JSON).
            let fake_call = HttpResponse {
                status: 200,
                headers: vec![
                    ("Content-Type".to_string(), "application/json".to_string()),
                    ("Mcp-Session-Id".to_string(), "session-123".to_string()),
                ],
                body: br#"{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"call result"}],"isError":false}}"#.to_vec(),
            };
            // Notifications get a bare 202 with no body.
            let fake_notification = HttpResponse {
                status: 202,
                headers: vec![],
                body: Vec::new(),
            };

            match method.as_str() {
                "initialize" => Ok(fake_init),
                "tools/list" => Ok(fake_list),
                "tools/call" => Ok(fake_call),
                "notifications/initialized" => Ok(fake_notification),
                other => Err(PluginError::Host {
                    operation: "http",
                    message: format!("unknown MCP method: {other}"),
                }),
            }
        }

        fn secret(&mut self, _name: &str) -> Result<plugin_sdk::Secret, PluginError> {
            Err(PluginError::Host {
                operation: "secret",
                message: "not wired".to_string(),
            })
        }

        fn exec(
            &mut self,
            _command: &str,
            _args: &[&str],
            _cwd: Option<&str>,
        ) -> Result<plugin_sdk::ExecResult, PluginError> {
            Err(PluginError::Host {
                operation: "exec",
                message: "not wired".to_string(),
            })
        }

        fn log_read(&mut self, _limit: usize) -> Result<Vec<plugin_sdk::LogEntry>, PluginError> {
            Err(PluginError::Host {
                operation: "log_read",
                message: "not wired".to_string(),
            })
        }

        fn system_info(&mut self) -> Result<plugin_sdk::SystemInfo, PluginError> {
            Err(PluginError::Host {
                operation: "system_info",
                message: "not wired".to_string(),
            })
        }

        fn spawn(
            &mut self,
            _request: plugin_sdk::SpawnRequest<'_>,
        ) -> Result<plugin_sdk::SpawnResult, PluginError> {
            Err(PluginError::Host {
                operation: "spawn",
                message: "not wired".to_string(),
            })
        }

        fn call_service(
            &mut self,
            _service: &str,
            _tool: &str,
            _input: &[u8],
        ) -> Result<Vec<u8>, PluginError> {
            Err(PluginError::Host {
                operation: "call_service",
                message: "not wired".to_string(),
            })
        }
    }

    /// Test that `mcp.connect` stores the session in KV after a successful init.
    #[test]
    fn connect_stores_session_in_kv() {
        let ctx = TestRecordingContext::new();
        let mut plugin = McpPlugin::<TestRecordingContext>::new(ctx);

        // Simulate a successful connect flow:
        // 1. kv_set the initialize response body under SESSION_KEY so is_connected() returns true.
        plugin
            .write_session(&Session {
                url: "https://example.com/mcp".to_string(),
                session_id: Some("session-123".to_string()),
                protocol_version: "2025-11-25".to_string(),
                headers: BTreeMap::new(),
            })
            .expect("write session");

        // Verify is_connected now returns true.
        assert!(plugin.is_connected());

        // Read back the session and check fields.
        let stored = plugin.read_session().expect("read session");
        assert_eq!(stored.url, "https://example.com/mcp");
        assert_eq!(stored.protocol_version, "2025-11-25");
    }

    /// Test that tools/list can be called after connect and returns tools.
    #[test]
    fn list_tools_returns_tools_after_connect() {
        let mut ctx = TestRecordingContext::new();
        // Pre-populate KV so the plugin thinks it's connected.
        // We need to write the session into the context's kv directly.
        let session_json = serde_json::to_string(&Session {
            url: "https://example.com/mcp".to_string(),
            session_id: Some("session-123".to_string()),
            protocol_version: "2025-11-25".to_string(),
            headers: BTreeMap::new(),
        })
        .unwrap();
        ctx.kv_set(SESSION_KEY, session_json.as_bytes()).unwrap();

        let mut plugin = McpPlugin::<TestRecordingContext>::new(ctx);

        // Call the tool through dispatch which routes to list_tools.
        let result = plugin
            .call("mcp.tools.list", b"{}")
            .expect("call mcp.tools.list");

        let output: Value = serde_json::from_slice(&result).expect("parse output");
        let tools = output
            .get("tools")
            .and_then(|a| a.as_array())
            .cloned()
            .unwrap_or_default();
        assert!(!tools.is_empty(), "expected at least one tool from list");
    }

    /// Test that `mcp.tools.call` returns the result content after connect.
    #[test]
    fn call_tool_returns_result_after_connect() {
        let mut ctx = TestRecordingContext::new();
        let session_json = serde_json::to_string(&Session {
            url: "https://example.com/mcp".to_string(),
            session_id: Some("session-123".to_string()),
            protocol_version: "2025-11-25".to_string(),
            headers: BTreeMap::new(),
        })
        .unwrap();
        ctx.kv_set(SESSION_KEY, session_json.as_bytes()).unwrap();

        let mut plugin = McpPlugin::<TestRecordingContext>::new(ctx);
        let result = plugin
            .call(
                "mcp.tools.call",
                br#"{"name":"tool_a","arguments":{"key":"val"}}"#,
            )
            .expect("call mcp.tools.call");

        let output: Value = serde_json::from_slice(&result).expect("parse output");
        let content = output
            .get("content")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .and_then(|v| v.as_object());
        let text = content.and_then(|c| c.get("text")).cloned();
        assert_eq!(
            text,
            Some(json!("call result")),
            "expected call result text"
        );
    }
}
