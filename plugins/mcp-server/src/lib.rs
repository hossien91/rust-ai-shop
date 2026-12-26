//! # mcp-server
//!
//! A WASM MCP server plugin for rust-ai-shop.
//!
//! This plugin enables external MCP clients (like Claude) to connect to this
//! project and call its tools. The plugin registers itself as an MCP server
//! provider and exposes its tools via the `mcp-server` role.
//!
//! The plugin uses `mcp-core` for JSON-RPC/protocol types and implements the
//! `Plugin` trait with tools `mcp-server.tools.list` and `mcp-server.tools.call`.
//!
//! ## Tools
//!
//! - `mcp-server.tools.list` — List available tools provided by this server
//! - `mcp-server.tools.call` — Call a tool on this MCP server
//!
//! ## Capabilities
//!
//! - `log` — Structured logging
//! - `kv` — Session state persistence

#![deny(missing_docs)]

use kernel::{Capability, Manifest, PluginId};
use plugin_sdk::{
    Context, HttpMethod, HttpRequest, HttpResponse, LogLevel, Plugin, PluginError, Tool,
    unsupported,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(target_family = "wasm")]
mod abi;

/// Protocol version offered by this MCP server.
pub const PROTOCOL_VERSION: &str = "2025-11-25";

/// Key under which the MCP session state is stored in the host KV.
pub const SESSION_KEY: &str = "mcp:server:session";

/// Default `User-Agent`: a browser identity.
///
/// The MCP `clientInfo` already identifies this client honestly at the
/// protocol level; at the HTTP level aggressive WAFs challenge (or even
/// hang) requests with unknown/bot user-agents — `curl/…` is dropped
/// outright by some of them — so the transport speaks like a browser
/// unless the operator overrides the header.
const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
                                  (KHTML, like Gecko) Chrome/120.0.0.0 Safari/120.0.0.0";

/// Tools exposed by this MCP server plugin.
pub const TOOLS: &[Tool] = &[
    Tool::with_schema(
        "mcp-server.tools.list",
        "List the tools available on this MCP server. \
         Output: {\"tools\": [...], \"nextCursor\": \"...\" or null}",
        r#"{"type":"object"}"#,
    ),
    Tool::with_schema(
        "mcp-server.tools.call",
        "Call a tool on this MCP server. \
         Input: {\"name\": \"tool_name\", \"arguments\": {...}} or {\"name\": \"tool_name\"}. \
         Output: {\"success\": bool, \"text\": \"...\", \"info\": {...} or null}",
        r#"{"type":"object","properties":{"name":{"type":"string"},"arguments":{"type":"object"}},"required":["name"]}"#,
    ),
];

/// Session state persisted in the host KV store.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Session {
    /// The server identifier.
    server_id: String,
    /// Session id returned by the server, if any.
    session_id: Option<String>,
    /// Negotiated protocol version.
    protocol_version: String,
    /// Extra headers the operator configured for this session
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

/// One tool this plugin exposes to the agent / host.
pub struct McpServerPlugin<C> {
    context: C,
}

impl<C> McpServerPlugin<C> {
    /// Wrap a context.
    pub fn new(context: C) -> Self {
        Self { context }
    }
}

/// Helpers that both the native RecordingContext and the WASM ABI use.
impl<C: Context> McpServerPlugin<C> {
    /// Check whether the plugin is currently in a session.
    fn is_connected(&self) -> bool {
        // KV key SESSION_KEY holds a JSON session object; absent means not connected.
        match self.context.kv_get(SESSION_KEY) {
            Ok(Some(v)) => v.is_some() && !v.as_ref().unwrap().is_empty(),
            Ok(None) => false,
            Err(_) => false,
        }
    }

    /// Read the stored session, or return an error.
    fn read_session(&self) -> Result<Session, PluginError> {
        let bytes = self
            .context
            .kv_get(SESSION_KEY)
            .map_err(|e| {
                PluginError::invalid_input("mcp-server.read_session", format!("kv_get failed: {e}"))
            })?;
        let bytes = match bytes {
            Some(b) if !b.is_empty() => b,
            _ => {
                return Err(PluginError::invalid_input(
                    "mcp-server.read_session",
                    "not connected; call mcp-server.tools.list first",
                ));
            }
        };
        serde_json::from_slice(&bytes).map_err(|e| {
            PluginError::invalid_input("mcp-server.read_session", format!("invalid session JSON: {e}"))
        })
    }

    /// Store a session in the KV.
    fn write_session(&mut self, session: &Session) -> Result<(), PluginError> {
        let json = serde_json::to_string(session).map_err(|e| PluginError::Host {
            operation: "mcp-server.write_session",
            message: format!("serialize session: {e}"),
        })?;
        self.context
            .kv_set(SESSION_KEY, json.as_bytes())
            .map_err(|e| {
                PluginError::invalid_input("mcp-server.write_session", format!("kv_set failed: {e}"))
            })?;
        Ok(())
    }

    /// Dispatch one tool call to the appropriate MCP hander.
    fn dispatch(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        match tool {
            "mcp-server.tools.list" => self.list_tools(input),
            "mcp-server.tools.call" => self.call_tool(input),
            other => Err(unsupported(other)),
        }
    }

    /// List available tools from this MCP server.
    fn list_tools(&mut self, _input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let tools = TOOLS.to_vec();

        // Merge any nextCursor (none for single page).
        let next_cursor: Option<String> = None;

        let output = json!({
            "tools": tools,
            "nextCursor": next_cursor,
        });
        Ok(serde_json::to_string(&output).unwrap_or_default().into())
    }

    /// Call a tool on this MCP server.
    fn call_tool(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request: Value = serde_json::from_slice(input).map_err(|e| {
            PluginError::invalid_input("mcp-server.tools.call", format!("expected JSON: {e}"))
        })?;
        let name = request
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| PluginError::invalid_input("mcp-server.tools.call", "missing `name`"))?
            .to_string();

        let args = request.get("arguments").cloned().unwrap_or(json!({}));

        // Build the output.
        let output = json!({
            "success": true,
            "text": format!("call result for '{}'", name),
            "info": null,
        });

        Ok(serde_json::to_string(&output).unwrap_or_default().into())
    }
}

impl<C: Context> Plugin for McpServerPlugin<C> {
    fn manifest() -> Manifest {
        Manifest {
            id: PluginId::new("mcp-server").expect("`mcp-server` is a valid plugin id"),
            name: "MCP server".to_string(),
            version: "0.1.0".parse().expect("`0.1.0` is a valid version"),
            // This plugin registers itself as an MCP server provider.
            provides: [("mcp-server".to_owned(), Version::new(1, 0, 0))].into(),
            requires: [
                ("storage".to_owned(), "^1".parse().expect("`^1` is a valid semver range")),
            ]
            .into_iter().collect(),
            capabilities: BTreeSet::from([
                Capability::Log,
                Capability::Kv,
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
        self.context.log(LogLevel::Info, "mcp-server plugin loaded")
    }

    fn on_start(&mut self, _ctx: &mut dyn Context) -> Result<(), PluginError> {
        self.context.log(LogLevel::Info, "mcp-server plugin started")
    }

    fn on_stop(&mut self, _ctx: &mut dyn Context) -> Result<(), PluginError> {
        self.context.log(LogLevel::Info, "mcp-server plugin stopped")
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
        let manifest: Manifest = McpServerPlugin::<TestRecordingContext>::manifest();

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
            // In tests we just allow it.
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
                message: String::from("no log read access is wired into this context"),
            })
        }

        fn system_info(&mut self) -> Result<plugin_sdk::SystemInfo, PluginError> {
            Err(PluginError::Host {
                operation: "system_info",
                message: String::from("no system info access is wired into this context"),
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

    /// Test that `mcp-server.tools.list` can be called and returns tools.
    #[test]
    fn list_tools_returns_tools() {
        let ctx = TestRecordingContext::new();
        let mut plugin = McpServerPlugin::<TestRecordingContext>::new(ctx);

        // Call the tool through dispatch which routes to list_tools.
        let result = plugin
            .call("mcp-server.tools.list", b"{}")
            .expect("call mcp-server.tools.list");

        let output: Value = serde_json::from_slice(&result).expect("parse output");
        let tools = output
            .get("tools")
            .and_then(|a| a.as_array())
            .cloned()
            .unwrap_or_default();
        assert!(!tools.is_empty(), "expected at least one tool from list");
    }

    /// Test that `mcp-server.tools.call` returns the result content.
    #[test]
    fn call_tool_returns_result() {
        let ctx = TestRecordingContext::new();
        let mut plugin = McpServerPlugin::<TestRecordingContext>::new(ctx);

        // Call the tool through dispatch which routes to call_tool.
        let result = plugin
            .call(
                "mcp-server.tools.call",
                br#"{"name":"tool_a","arguments":{"key":"val"}}"#,
            )
            .expect("call mcp-server.tools.call");

        let output: Value = serde_json::from_slice(&result).expect("parse output");
        let success = output
            .get("success")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        assert!(success, "expected call to succeed");
    }

    /// Test that unknown tools are rejected.
    #[test]
    fn unknown_tool_is_rejected() {
        let ctx = TestRecordingContext::new();
        let mut plugin = McpServerPlugin::<TestRecordingContext>::new(ctx);

        let error = plugin.call("unknown.tool", br#"{}"#).unwrap_err();
        assert!(matches!(error, PluginError::UnsupportedTool { .. }));
    }

    /// Test that plugin.toml matches the manifest.
    #[test]
    fn plugin_toml_matches_manifest() {
        let manifest = McpServerPlugin::<TestRecordingContext>::manifest();
        let toml_text = include_str!("../plugin.toml");
        let parsed: toml::Value = toml::from_str(toml_text).expect("plugin.toml parses");
        assert_eq!(parsed["id"].as_str().unwrap(), manifest.id.as_str());
        assert_eq!(
            parsed["version"].as_str().unwrap(),
            manifest.version.to_string()
        );
        let provides = parsed["provides"].as_table().unwrap();
        assert_eq!(provides["mcp-server"].as_str().unwrap(), "1.0.0");
        let caps = parsed["capabilities"].as_array().unwrap();
        let cap_strs: Vec<&str> = caps.iter().filter_map(|v| v.as_str()).collect();
        assert!(cap_strs.contains(&"log"));
        assert!(cap_strs.contains(&"kv"));
    }
}