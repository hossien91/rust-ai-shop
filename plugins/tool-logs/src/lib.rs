//! # tool-logs
//!
//! WASM plugin that provides structured log reading tools.
//! It provides the `logs` service (version `1.0.0`) that other plugins reach
//! through the host's service bridge, and asks for `log` capability. It
//! exposes one tool, `logs.read`, which reads structured log entries and
//! returns JSON `{entries: [{level, message, timestamp}]}`.
//!
//! The plugin logic is ordinary Rust, so it runs natively in unit tests with
//! a recording [`Context`]; the log reading goes through
//! [`Context::log_read`], never through a live log store directly. The Extism
//! entry points (`plugin_manifest`, `plugin_load`, `plugin_start`, `plugin_stop`,
//! `plugin_call`) live in the private `abi` module and are compiled only
//! for wasm targets; the ABI they implement is documented in
//! `plugin_sdk::wasm`.
//!
//! Build the artifact with:
//!
//! ```text
//! cd plugins/tool-logs
//! cargo build --target wasm32-wasip1 --release
//!
//! which writes `plugins/tool-logs/target/wasm32-wasip1/release/tool_logs.wasm`
//! (the plugin's `.cargo/config.toml` keeps the target directory local; from
//! the workspace root the artifact lands in the workspace `target/`).

#![deny(missing_docs)]

use kernel::{Capability, Manifest, PluginId};
use plugin_sdk::{Context, Plugin, PluginError, Tool, unsupported};
use serde_json::Value;
use std::collections::BTreeSet;

#[cfg(target_family = "wasm")]
mod abi;

/// Tools this plugin exposes.
pub const TOOLS: &[Tool] = &[
    Tool::with_schema(
        "logs.read",
        "Read structured log entries and return them as JSON.",
        r#"{"type":"object","properties":{"limit":{"type":"integer","description":"Maximum number of entries to return"}},"required":[]}"#,
    ),
    Tool::new("logs.tools.list", "List this plugin's tools."),
];

/// The logs service plugin: dispatches `logs.read` through the
/// host's [`Context::log_read`].
pub struct ToolLogsPlugin<C: Context> {
    context: C,
}

impl<C: Context> Plugin for ToolLogsPlugin<C> {
    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        match tool {
            "logs.read" => self.read(input),
            "logs.tools.list" => self.tools_list(),
            _ => Err(unsupported(tool)),
        }
    }

    fn manifest() -> Manifest {
        Manifest {
            id: PluginId::new("tool-logs").expect("static id is valid"),
            name: "Log tools".to_string(),
            version: "0.1.1".parse().expect("static version is valid"),
            provides: [(
                "logs".to_owned(),
                "1.0.0".parse().expect("static version is valid"),
            )]
            .into(),
            requires: std::collections::BTreeMap::new(),
            capabilities: BTreeSet::from([Capability::Log]),
            signature: None,
            host_min: None,
            sidecar: None,
        }
    }
}

impl<C: Context> ToolLogsPlugin<C> {
    /// Create a new instance with the given context.
    pub fn new(context: C) -> Self {
        Self { context }
    }

    fn read(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let value = serde_json::from_str::<Value>(std::str::from_utf8(input).unwrap_or(""))
            .map_err(|error| {
                PluginError::invalid_input("logs.read", format!("expected JSON: {error}"))
            })?;
        let limit: usize = value.get("limit").and_then(|v| v.as_u64()).unwrap_or(100) as usize;
        let entries = self.context.log_read(limit)?;
        let result = serde_json::json!({
            "entries": entries.iter().map(|e| serde_json::json!({
                "level": e.level.as_str(),
                "message": e.message,
                "timestamp": e.timestamp,
            })).collect::<Vec<_>>(),
        });
        Ok(serde_json::to_vec(&result).unwrap_or_default())
    }

    /// List this plugin's tools (`logs.tools.list`).
    ///
    /// The host's bridge discovers a plugin's tools by calling
    /// `<role>.tools.list` — `logs` here — so without this entry the plugin
    /// loads fine but contributes no tools and `logs.read` is unreachable
    /// over `POST /call`.
    fn tools_list(&mut self) -> Result<Vec<u8>, PluginError> {
        let tools: Vec<Value> = TOOLS
            .iter()
            .map(|tool| {
                serde_json::json!({
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.input_schema,
                })
            })
            .collect();
        Ok(serde_json::to_vec(&serde_json::json!({ "tools": tools })).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plugin_sdk::{Context, LogLevel, PluginError};

    struct RecordingContext {
        log_read_calls: Vec<usize>,
    }

    impl Context for RecordingContext {
        fn capabilities(&self) -> &[Capability] {
            &[]
        }

        fn log(&mut self, _level: LogLevel, _message: &str) -> Result<(), PluginError> {
            Ok(())
        }

        fn kv_get(&mut self, _key: &str) -> Result<Option<Vec<u8>>, PluginError> {
            Err(PluginError::Host {
                operation: "kv_get",
                message: "not available".to_string(),
            })
        }

        fn kv_set(&mut self, _key: &str, _value: &[u8]) -> Result<(), PluginError> {
            Err(PluginError::Host {
                operation: "kv_set",
                message: "not available".to_string(),
            })
        }

        fn http(
            &mut self,
            _request: plugin_sdk::HttpRequest<'_>,
        ) -> Result<plugin_sdk::HttpResponse, PluginError> {
            Err(PluginError::Host {
                operation: "http",
                message: "not available".to_string(),
            })
        }

        fn secret(&mut self, _name: &str) -> Result<plugin_sdk::Secret, PluginError> {
            Err(PluginError::Host {
                operation: "secret",
                message: "not available".to_string(),
            })
        }

        fn spawn(
            &mut self,
            _request: plugin_sdk::SpawnRequest<'_>,
        ) -> Result<plugin_sdk::SpawnResult, PluginError> {
            Err(PluginError::Host {
                operation: "spawn",
                message: "not available".to_string(),
            })
        }

        fn log_read(&mut self, limit: usize) -> Result<Vec<plugin_sdk::LogEntry>, PluginError> {
            self.log_read_calls.push(limit);
            // Return some default log entries
            Ok(vec![
                plugin_sdk::LogEntry {
                    level: LogLevel::Info,
                    message: "test log entry 1".to_string(),
                    timestamp: "2024-01-01T00:00:00Z".to_string(),
                },
                plugin_sdk::LogEntry {
                    level: LogLevel::Debug,
                    message: "test log entry 2".to_string(),
                    timestamp: "2024-01-01T00:00:01Z".to_string(),
                },
            ])
        }

        fn system_info(&mut self) -> Result<plugin_sdk::SystemInfo, PluginError> {
            Err(PluginError::Host {
                operation: "system_info",
                message: "not available".to_string(),
            })
        }
    }

    #[test]
    fn read_reads_log_entries() {
        let ctx = RecordingContext {
            log_read_calls: vec![],
        };
        let mut plugin = ToolLogsPlugin::new(ctx);
        let input = br#"{"limit": 50}"#;
        let output = plugin.call("logs.read", input).unwrap();
        let parsed: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(parsed["entries"].as_array().unwrap().len(), 2);
        assert_eq!(parsed["entries"][0]["level"].as_str().unwrap(), "info");
        assert_eq!(
            parsed["entries"][0]["message"].as_str().unwrap(),
            "test log entry 1"
        );
        assert_eq!(plugin.context.log_read_calls.len(), 1);
        assert_eq!(plugin.context.log_read_calls[0], 50);
    }

    #[test]
    fn read_uses_default_limit() {
        let ctx = RecordingContext {
            log_read_calls: vec![],
        };
        let mut plugin = ToolLogsPlugin::new(ctx);
        let input = br#"{}"#;
        let output = plugin.call("logs.read", input).unwrap();
        let parsed: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(parsed["entries"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn read_rejects_invalid_json() {
        let ctx = RecordingContext {
            log_read_calls: vec![],
        };
        let mut plugin = ToolLogsPlugin::new(ctx);
        let error = plugin.call("logs.read", b"not json").unwrap_err();
        assert!(matches!(error, PluginError::InvalidInput { .. }));
    }

    #[test]
    fn read_rejects_unknown_tool() {
        let ctx = RecordingContext {
            log_read_calls: vec![],
        };
        let mut plugin = ToolLogsPlugin::new(ctx);
        let error = plugin.call("logs.unknown", br#"{}"#).unwrap_err();
        assert!(matches!(error, PluginError::UnsupportedTool { .. }));
    }

    #[test]
    fn tools_list_returns_every_tool() {
        // The host's bridge builds its routing index from this list: an
        // entry missing here means the tool cannot be reached over /call.
        let ctx = RecordingContext {
            log_read_calls: vec![],
        };
        let mut plugin = ToolLogsPlugin::new(ctx);
        let output = plugin.call("logs.tools.list", b"{}").unwrap();
        let parsed: Value = serde_json::from_slice(&output).unwrap();
        let names: Vec<&str> = parsed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"logs.read"));
        assert!(names.contains(&"logs.tools.list"));
    }

    #[test]
    fn manifest_declares_logs_service_and_capabilities() {
        let manifest = ToolLogsPlugin::<RecordingContext>::manifest();
        assert_eq!(manifest.id.as_str(), "tool-logs");
        assert_eq!(manifest.provides.len(), 1);
        assert_eq!(
            manifest
                .provides
                .get("logs")
                .map(ToString::to_string)
                .as_deref(),
            Some("1.0.0")
        );
        assert!(manifest.capabilities.contains(&Capability::Log));
    }

    #[test]
    fn plugin_toml_matches_the_manifest() {
        let manifest = ToolLogsPlugin::<RecordingContext>::manifest();
        let toml_text = include_str!("../plugin.toml");
        let parsed: toml::Value = toml::from_str(toml_text).expect("plugin.toml parses");
        assert_eq!(parsed["id"].as_str().unwrap(), manifest.id.as_str());
        assert_eq!(
            parsed["version"].as_str().unwrap(),
            manifest.version.to_string()
        );
        let provides = parsed["provides"].as_table().unwrap();
        assert_eq!(provides["logs"].as_str().unwrap(), "1.0.0");
        let caps = parsed["capabilities"].as_array().unwrap();
        let cap_strs: Vec<&str> = caps.iter().filter_map(|v| v.as_str()).collect();
        assert!(cap_strs.contains(&"log"));
    }
}
