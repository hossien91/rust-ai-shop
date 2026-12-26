//! # server
//!
//! A small HTTP bridge that exposes a rust-ai-shop plugin's tools to
//! network clients (such as a mobile UI). It loads a WASM plugin through the
//! host's [`host::runtime::WasmRuntime`], dispatches tool calls, and serves
//! them over a minimal HTTP/1.1 server built on `std::net` (no async runtime,
//! matching the rest of the project).
//!
//! ## Routes
//!
//! - `GET /health` — the plugin's health (`proxy.health`) or a liveness
//!   probe, no auth.
//! - `GET /tools` — the plugin's tool list (calls its `*.tools.list` tool).
//! - `POST /call` — one tool call. Body: `{"tool":"...","input":{...}}`.
//!   Response: `{"result": ...}` or `{"error": "..."}`.
//! - `GET /v1/models` — OpenAI-compatible free-model list (`proxy.models`).
//! - `POST /v1/chat/completions` — OpenAI-compatible chat completion
//!   (`model.chat`).
//!
//! ## Auth
//!
//! Every route except `/health` requires `Authorization: Bearer <token>`.
//! The token is configured on the [`Server`] (from `--token` or an
//! environment variable by the binary).
//!
//! ## Secrets
//!
//! The loaded plugin reads its secrets (e.g. a WooCommerce consumer
//! key/secret) from environment variables through the host's built-in
//! secret source: `AISHOP_SECRET_<NAME>` (see
//! [`plugin_sdk::secrets::EnvSecrets`]).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};

use kernel::Manifest;
use plugin_sdk::{Module, PluginInstance, PluginRuntime, RuntimeServices, Sandbox};
use serde_json::{Value, json};

/// A backend that dispatches one tool call and reports the plugin's tools.
///
/// Implemented by [`WasmBridge`] (a loaded WASM plugin) and by test doubles.
pub trait ToolBackend: Send + Sync {
    /// Run `tool` with `input` (raw bytes, JSON when the tool declares a
    /// schema) and return its raw output bytes.
    fn call(&self, tool: &str, input: &[u8]) -> Result<Vec<u8>, String>;
    /// The tools the backend exposes, as JSON values (name, description,
    /// input schema).
    fn tools(&self) -> Vec<Value>;
}

/// A [`ToolBackend`] backed by one loaded WASM plugin instance.
pub struct WasmBridge {
    instance: Mutex<Box<dyn PluginInstance>>,
    /// The tool this bridge calls to list its tools (a plugin convention).
    tools_tool: String,
}

impl WasmBridge {
    /// Load a plugin from `plugin_dir` (a directory with `plugin.toml` and a
    /// `plugin.wasm`, or a cargo `target/wasm32-wasip1/release` artifact),
    /// installing the host built-ins under `data_dir`.
    ///
    /// The sandbox grants are exactly the capabilities the manifest declares
    /// (the operator installed and verified the plugin, so the manifest *is*
    /// the capability decision — the same rule the host's `call` command uses).
    pub fn load(plugin_dir: &Path, data_dir: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let manifest_text = std::fs::read_to_string(plugin_dir.join("plugin.toml"))?;
        let manifest: Manifest = toml::from_str(&manifest_text)?;

        // Built-in services (log, storage, secrets) under `data_dir`. Secrets
        // come from the environment (`AISHOP_SECRET_<NAME>`) so a real store's
        // consumer key/secret never live in the manifest or in code.
        let registry = kernel::Registry::new();
        let options = host::builtin::InstallOptions {
            secrets: Arc::new(plugin_sdk::EnvSecrets::with_default_prefix()),
            ..host::builtin::InstallOptions::default()
        };
        let builtins = host::builtin::install_with(&registry, data_dir, options)?;
        let services: Arc<dyn RuntimeServices> =
            Arc::new(host::runtime::BuiltinsServices::new(builtins));

        // The WASM module: the shipped `plugin.wasm`, or the cargo artifact.
        let artifact = format!("{}.wasm", manifest.id.as_str().replace('-', "_"));
        let candidates = [
            plugin_dir.join("plugin.wasm"),
            plugin_dir
                .join("target/wasm32-wasip1/release")
                .join(&artifact),
        ];
        let wasm_path = candidates
            .iter()
            .find(|path| path.is_file())
            .ok_or_else(|| {
                format!(
                    "plugin `{}` ships no plugin.wasm (looked in {} and its target dir)",
                    manifest.id,
                    plugin_dir.display()
                )
            })?;
        let bytes = std::fs::read(wasm_path)?;

        // Grants: exactly what the manifest declares.
        let mut sandbox = Sandbox::new(plugin_dir.display().to_string());
        for capability in &manifest.capabilities {
            sandbox = sandbox.with_capability(capability.clone());
        }

        let mut instance =
            host::runtime::WasmRuntime.instantiate(Module::Wasm(bytes), sandbox, services)?;
        instance.load()?;
        instance.start()?;
        // The tool this plugin calls to list its tools: the first role it
        // provides, so `store-woo` (role `store`) → `store.tools.list` and
        // `zenproxy` (role `model`) → `model.tools.list`; the plugin id when
        // it provides no role.
        let tools_tool = manifest
            .provides
            .keys()
            .next()
            .map(|role| format!("{role}.tools.list"))
            .unwrap_or_else(|| format!("{}.tools.list", manifest.id.as_str()));
        Ok(Self {
            instance: Mutex::new(instance),
            tools_tool,
        })
    }

    /// Build a bridge from an already-constructed instance (for tests).
    pub fn from_instance(instance: Box<dyn PluginInstance>, tools_tool: impl Into<String>) -> Self {
        Self {
            instance: Mutex::new(instance),
            tools_tool: tools_tool.into(),
        }
    }
}

impl ToolBackend for WasmBridge {
    fn call(&self, tool: &str, input: &[u8]) -> Result<Vec<u8>, String> {
        let mut instance = self.instance.lock().map_err(|e| e.to_string())?;
        instance.call(tool, input).map_err(|e| e.to_string())
    }

    fn tools(&self) -> Vec<Value> {
        // Ask the plugin for its own tool list through its `*.tools.list`
        // tool; an empty list when the plugin does not expose one.
        let mut instance = match self.instance.lock() {
            Ok(instance) => instance,
            Err(_) => return Vec::new(),
        };
        let Ok(output) = instance.call(&self.tools_tool, b"{}") else {
            return Vec::new();
        };
        let Ok(value) = serde_json::from_slice::<Value>(&output) else {
            return Vec::new();
        };
        value
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }
}

/// Route one request: `(method, path, body)` → `(status, json body)`.
///
/// Pure and backend-injected so it is testable without a socket or a plugin.
pub fn route(backend: &dyn ToolBackend, method: &str, path: &str, body: &[u8]) -> (u16, Value) {
    match (method, path) {
        ("GET", "/health") => health_route(backend),
        ("GET", "/tools") => (200, json!({ "tools": backend.tools() })),
        ("POST", "/call") => {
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
            match backend.call(tool, &input_bytes) {
                Ok(output) => {
                    // Surface the tool's JSON output when it is JSON, else the
                    // raw text, so the client never sees a bare byte blob.
                    let result = serde_json::from_slice::<Value>(&output)
                        .unwrap_or_else(|_| json!(String::from_utf8_lossy(&output).to_string()));
                    (200, json!({ "result": result }))
                }
                Err(error) => (502, json!({ "error": error })),
            }
        }
        ("GET", "/v1/models") => models_route(backend),
        ("POST", "/v1/chat/completions") => chat_route(backend, body),
        _ => (
            404,
            json!({ "error": format!("no route for {method} {path}") }),
        ),
    }
}

/// `GET /health`: the loaded plugin's health when it exposes one
/// (`proxy.health`), otherwise a plain liveness probe. `200` when healthy,
/// `503` when the plugin reports itself unhealthy.
fn health_route(backend: &dyn ToolBackend) -> (u16, Value) {
    match backend.call("proxy.health", b"{}") {
        Ok(output) => {
            let value = serde_json::from_slice::<Value>(&output)
                .unwrap_or_else(|_| json!({ "status": "ok" }));
            let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(true);
            (if ok { 200 } else { 503 }, value)
        }
        // A plugin without a health tool still answers the liveness probe.
        Err(_) => (200, json!({ "status": "ok" })),
    }
}

/// `GET /v1/models`: the plugin's free-model catalog in OpenAI's list shape.
fn models_route(backend: &dyn ToolBackend) -> (u16, Value) {
    match backend.call("proxy.models", b"{}") {
        Ok(output) => {
            let value = serde_json::from_slice::<Value>(&output)
                .unwrap_or_else(|_| json!({ "models": [] }));
            (200, models_to_openai(&value))
        }
        Err(error) => (502, json!({ "error": error })),
    }
}

/// A plugin's `{"models":[ids],"source":...}` → OpenAI's
/// `{"object":"list","data":[{"id":...,"object":"model",...}]}`.
fn models_to_openai(value: &Value) -> Value {
    let data = value
        .get("models")
        .and_then(Value::as_array)
        .map(|models| {
            models
                .iter()
                .map(|model| {
                    json!({
                        "id": model,
                        "object": "model",
                        "created": 0,
                        "owned_by": "opencode",
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    json!({ "object": "list", "data": data })
}

/// `POST /v1/chat/completions`: an OpenAI chat completion request → the
/// plugin's `model.chat` → an OpenAI chat completion response.
fn chat_route(backend: &dyn ToolBackend, body: &[u8]) -> (u16, Value) {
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
    match backend.call(
        "model.chat",
        &serde_json::to_vec(&request).unwrap_or_default(),
    ) {
        Ok(output) => {
            let value = serde_json::from_slice::<Value>(&output).unwrap_or_else(
                |_| json!({ "content": String::from_utf8_lossy(&output).to_string() }),
            );
            (200, chat_to_openai(&value, &model))
        }
        Err(error) => (502, json!({ "error": error })),
    }
}

/// A plugin's `{"content","tool_calls","usage","model"}` → OpenAI's
/// `chat.completion` object.
fn chat_to_openai(value: &Value, requested_model: &str) -> Value {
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
    let created = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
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

/// Whether an `Authorization` header value carries the expected bearer token.
pub fn authorized(header_value: &str, token: &str) -> bool {
    header_value.trim() == format!("Bearer {token}")
}

/// Encode a `(status, json)` pair as a raw HTTP/1.1 response.
fn http_response(status: u16, value: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(value).unwrap_or_default();
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        502 => "Bad Gateway",
        500 => "Internal Server Error",
        _ => "OK",
    };
    let mut out = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(&body);
    out
}

/// A minimal HTTP/1.1 server that dispatches to a [`ToolBackend`].
pub struct Server {
    backend: Arc<dyn ToolBackend>,
    token: Option<String>,
}

impl Server {
    /// A server dispatching to `backend`, requiring `token` (except `/health`).
    pub fn new(backend: Arc<dyn ToolBackend>, token: Option<String>) -> Self {
        Self { backend, token }
    }

    /// Bind `addr` (e.g. `127.0.0.1:8080`) and serve until the process ends.
    /// One thread per connection; tool calls are serialised by the backend's
    /// own lock, which is fine for a single-shop bridge.
    pub fn run(&self, addr: &str) -> std::io::Result<()> {
        let listener = TcpListener::bind(addr)?;
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let backend = self.backend.clone();
                    let token = self.token.clone();
                    std::thread::spawn(move || {
                        let _ = serve_connection(&stream, backend.as_ref(), token.as_deref());
                    });
                }
                Err(error) => eprintln!("server: accept failed: {error}"),
            }
        }
        Ok(())
    }
}

/// Handle one connection: parse the request, check auth, route, respond.
fn serve_connection(
    stream: &TcpStream,
    backend: &dyn ToolBackend,
    token: Option<&str>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);

    // Request line: METHOD PATH VERSION
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or("/").to_string();

    // Headers until the blank line.
    let mut headers: Vec<(String, String)> = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }

    // Body, when a Content-Length is declared.
    let content_length = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body)?;
    }

    // Auth: every route except /health needs the bearer token.
    if let Some(token) = token
        && path != "/health"
    {
        let ok = headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("authorization") && authorized(value, token)
        });
        if !ok {
            let response = http_response(401, &json!({ "error": "unauthorized" }));
            let mut stream = stream.try_clone()?;
            stream.write_all(&response)?;
            stream.flush()?;
            return Ok(());
        }
    }

    let (status, value) = route(backend, &method, &path, &body);
    let response = http_response(status, &value);
    let mut stream = stream.try_clone()?;
    stream.write_all(&response)?;
    stream.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test backend that records calls and returns canned output.
    struct MockBackend {
        calls: Mutex<Vec<(String, Vec<u8>)>>,
        tools: Vec<Value>,
    }

    impl MockBackend {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                tools: vec![json!({ "name": "store.products.list" })],
            }
        }
    }

    impl ToolBackend for MockBackend {
        fn call(&self, tool: &str, input: &[u8]) -> Result<Vec<u8>, String> {
            self.calls
                .lock()
                .unwrap()
                .push((tool.to_string(), input.to_vec()));
            match tool {
                "store.tools.list" | "model.tools.list" => {
                    Ok(serde_json::to_vec(&json!({ "tools": self.tools })).unwrap())
                }
                "store.products.list" => {
                    Ok(serde_json::to_vec(&json!([{"id":1,"name":"Hat"}])).unwrap())
                }
                "proxy.health" => Ok(serde_json::to_vec(&json!({
                    "ok": true,
                    "upstream": "https://opencode.ai/inference/openai/v1",
                    "models": 10,
                    "source": "live",
                }))
                .unwrap()),
                "proxy.models" => Ok(serde_json::to_vec(&json!({
                    "models": ["big-pickle", "iceman-free"],
                    "source": "live",
                }))
                .unwrap()),
                "model.chat" => {
                    let request: Value = serde_json::from_slice(input).unwrap_or_default();
                    let model = request
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or("big-pickle");
                    Ok(serde_json::to_vec(&json!({
                        "content": "Hello!",
                        "tool_calls": null,
                        "usage": { "prompt_tokens": 3, "completion_tokens": 5, "total_tokens": 8 },
                        "model": model,
                    }))
                    .unwrap())
                }
                other => Err(format!("unknown tool {other}")),
            }
        }

        fn tools(&self) -> Vec<Value> {
            self.tools.clone()
        }
    }

    #[test]
    fn health_needs_no_body() {
        let backend = MockBackend::new();
        let (status, value) = route(&backend, "GET", "/health", b"");
        assert_eq!(status, 200);
        assert_eq!(value["ok"], true);
        assert_eq!(value["upstream"], "https://opencode.ai/inference/openai/v1");
    }

    #[test]
    fn health_falls_back_to_liveness_without_a_health_tool() {
        // A backend that only knows store tools: /health finds no
        // `proxy.health`, so it answers the plain liveness probe.
        struct StoreOnlyBackend;
        impl ToolBackend for StoreOnlyBackend {
            fn call(&self, tool: &str, _input: &[u8]) -> Result<Vec<u8>, String> {
                if tool == "store.tools.list" {
                    Ok(serde_json::to_vec(&json!({ "tools": [] })).unwrap())
                } else {
                    Err(format!("unknown tool {tool}"))
                }
            }
            fn tools(&self) -> Vec<Value> {
                Vec::new()
            }
        }
        let (status, value) = route(&StoreOnlyBackend, "GET", "/health", b"");
        assert_eq!(status, 200);
        assert_eq!(value["status"], "ok");
    }

    #[test]
    fn models_route_returns_openai_list() {
        let backend = MockBackend::new();
        let (status, value) = route(&backend, "GET", "/v1/models", b"");
        assert_eq!(status, 200);
        assert_eq!(value["object"], "list");
        assert_eq!(value["data"][0]["id"], "big-pickle");
        assert_eq!(value["data"][0]["object"], "model");
        assert_eq!(value["data"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn chat_route_returns_openai_completion() {
        let backend = MockBackend::new();
        let body = br#"{"model":"big-pickle","messages":[{"role":"user","content":"hi"}]}"#;
        let (status, value) = route(&backend, "POST", "/v1/chat/completions", body);
        assert_eq!(status, 200);
        assert_eq!(value["object"], "chat.completion");
        assert_eq!(value["choices"][0]["message"]["content"], "Hello!");
        assert_eq!(value["choices"][0]["message"]["role"], "assistant");
        assert_eq!(value["model"], "big-pickle");
        assert_eq!(value["usage"]["total_tokens"], 8);
    }

    #[test]
    fn chat_route_without_messages_is_bad_request() {
        let backend = MockBackend::new();
        let (status, value) = route(
            &backend,
            "POST",
            "/v1/chat/completions",
            br#"{"model":"big-pickle"}"#,
        );
        assert_eq!(status, 400);
        assert!(value["error"].is_string());
    }

    #[test]
    fn tools_lists_backend_tools() {
        let backend = MockBackend::new();
        let (status, value) = route(&backend, "GET", "/tools", b"");
        assert_eq!(status, 200);
        assert_eq!(value["tools"][0]["name"], "store.products.list");
    }

    #[test]
    fn call_dispatches_and_wraps_result() {
        let backend = MockBackend::new();
        let body = br#"{"tool":"store.products.list","input":{"page":1}}"#;
        let (status, value) = route(&backend, "POST", "/call", body);
        assert_eq!(status, 200);
        assert_eq!(value["result"][0]["name"], "Hat");
        let calls = backend.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "store.products.list");
    }

    #[test]
    fn call_without_tool_is_bad_request() {
        let backend = MockBackend::new();
        let (status, value) = route(&backend, "POST", "/call", br#"{"input":{}}"#);
        assert_eq!(status, 400);
        assert!(value["error"].is_string());
    }

    #[test]
    fn call_with_bad_json_is_bad_request() {
        let backend = MockBackend::new();
        let (status, _) = route(&backend, "POST", "/call", b"not json");
        assert_eq!(status, 400);
    }

    #[test]
    fn unknown_route_is_not_found() {
        let backend = MockBackend::new();
        let (status, _) = route(&backend, "GET", "/nope", b"");
        assert_eq!(status, 404);
    }

    #[test]
    fn call_error_becomes_bad_gateway() {
        let backend = MockBackend::new();
        let (status, value) = route(
            &backend,
            "POST",
            "/call",
            br#"{"tool":"store.nope","input":{}}"#,
        );
        assert_eq!(status, 502);
        assert!(value["error"].is_string());
    }

    #[test]
    fn bearer_token_matches() {
        assert!(authorized("Bearer secret123", "secret123"));
        assert!(!authorized("Bearer wrong", "secret123"));
        assert!(!authorized("Basic secret123", "secret123"));
        assert!(authorized("  Bearer secret123  ", "secret123"));
    }
}
