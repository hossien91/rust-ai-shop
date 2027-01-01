//! # tool-shell
//!
//! WASM plugin that provides shell command execution tools.
//! It provides the `shell` service (version `1.0.0`) that other plugins reach
//! through the host's service bridge, and asks for `log` and `process`. It
//! exposes `shell.run`, which executes a shell command and returns JSON
//! `{status, stdout, stderr}`, together with `shell.tools.list` so the host's
//! bridge and the agent's tool catalog can see it.
//!
//! The plugin logic is ordinary Rust, so it runs natively in unit tests with
//! a recording [`Context`]; the shell execution goes through
//! [`Context::exec`], never through `std::process::Command` directly. The Extism
//! entry points (`plugin_manifest`, `plugin_load`, `plugin_start`, `plugin_stop`,
//! `plugin_call`) live in the private `abi` module and are compiled only
//! for wasm targets; the ABI they implement is documented in
//! `plugin_sdk::wasm`.
//!
//! Build the artifact with:
//!
//! ```text
//! cd plugins/tool-shell
//! cargo build --target wasm32-wasip1 --release
//!
//! which writes `plugins/tool-shell/target/wasm32-wasip1/release/tool_shell.wasm`
//! (the plugin's `.cargo/config.toml` keeps the target directory local; from
//! the workspace root the artifact lands in the workspace `target/`).

#![deny(missing_docs)]

use kernel::{Capability, Manifest, PluginId};
use plugin_sdk::{Context, Plugin, PluginError, Tool, unsupported};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[cfg(target_family = "wasm")]
mod abi;

/// Tools this plugin exposes.
pub const TOOLS: &[Tool] = &[
    Tool::with_schema(
        "shell.run",
        "Execute a shell command and return JSON with status, stdout, and stderr.",
        r#"{"type":"object","properties":{"command":{"type":"string","description":"Shell command to execute"},"args":{"type":"array","items":{"type":"string"},"description":"Arguments for the command"},"cwd":{"type":"string","description":"Working directory for the command"}},"required":["command","args"]}"#,
    ),
    Tool::new("shell.tools.list", "List this plugin's tools."),
];

/// The shell service plugin: dispatches `shell.run` through the
/// host's [`Context::exec`].
pub struct ToolShellPlugin<C: Context> {
    context: C,
}

impl<C: Context> Plugin for ToolShellPlugin<C> {
    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        match tool {
            "shell.run" => self.run(input),
            "shell.tools.list" => self.tools_list(),
            _ => Err(unsupported(tool)),
        }
    }

    fn manifest() -> Manifest {
        Manifest {
            id: PluginId::new("tool-shell").expect("static id is valid"),
            name: "Shell tools".to_string(),
            version: "0.1.1".parse().expect("static version is valid"),
            provides: [(
                "shell".to_owned(),
                "1.0.0".parse().expect("static version is valid"),
            )]
            .into(),
            requires: BTreeMap::new(),
            capabilities: BTreeSet::from([Capability::Log, Capability::Process]),
            signature: None,
            host_min: None,
            sidecar: None,
        }
    }
}

impl<C: Context> ToolShellPlugin<C> {
    /// Create a new instance with the given context.
    pub fn new(context: C) -> Self {
        Self { context }
    }

    fn run(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let value = serde_json::from_str::<Value>(std::str::from_utf8(input).unwrap_or(""))
            .map_err(|error| {
                PluginError::invalid_input("shell.run", format!("expected JSON: {error}"))
            })?;
        let command = value
            .get("command")
            .and_then(|v| v.as_str())
            .ok_or_else(|| PluginError::invalid_input("shell.run", "missing `command` field"))?
            .to_string();
        let args: Vec<&str> = value
            .get("args")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
            .unwrap_or_default();
        let cwd = value.get("cwd").and_then(|v| v.as_str()).map(|s| s as &str);
        let result = self.context.exec(&command, &args, cwd)?;
        // Convert ExecResult to JSON
        let json_value = serde_json::json!({
            "status": result.status,
            "stdout": String::from_utf8_lossy(&result.stdout),
            "stderr": String::from_utf8_lossy(&result.stderr),
        });
        Ok(serde_json::to_vec(&json_value).unwrap_or_default())
    }

    /// List this plugin's tools (`shell.tools.list`).
    ///
    /// The host's bridge discovers a plugin's tools by calling
    /// `<role>.tools.list` — `shell` here — so without this entry `shell.run`
    /// is absent from `POST /call`'s index and from the agent's catalog.
    fn tools_list(&mut self) -> Result<Vec<u8>, PluginError> {
        // The list is platform-independent: whether a shell can actually run
        // is the host's decision. A host with no execution manager withholds
        // the `process` grant and omits the `shell` role from its catalog, so
        // advertising it here never promises a capability the host refuses.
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
        exec_calls: Vec<(String, Vec<String>, Option<String>)>,
        android: bool,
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

        fn log_read(&mut self, _limit: usize) -> Result<Vec<plugin_sdk::LogEntry>, PluginError> {
            Err(PluginError::Host {
                operation: "log_read",
                message: "not available".to_string(),
            })
        }

        fn system_info(&mut self) -> Result<plugin_sdk::SystemInfo, PluginError> {
            Ok(plugin_sdk::SystemInfo {
                os: if self.android { "android" } else { "linux" }.to_string(),
                arch: "aarch64".to_string(),
                hostname: "test".to_string(),
                path_separator: "/".to_string(),
            })
        }

        fn exec(
            &mut self,
            command: &str,
            args: &[&str],
            cwd: Option<&str>,
        ) -> Result<plugin_sdk::ExecResult, PluginError> {
            self.exec_calls.push((
                command.to_string(),
                args.iter().map(|s| s.to_string()).collect(),
                cwd.map(|s| s.to_string()),
            ));
            if command == "echo" && args == ["hello"] {
                Ok(plugin_sdk::ExecResult {
                    status: 0,
                    stdout: b"hello".to_vec(),
                    stderr: Vec::new(),
                })
            } else {
                Err(PluginError::Host {
                    operation: "exec",
                    message: format!("command `{command}` not found"),
                })
            }
        }
    }

    #[test]
    fn run_executes_echo_hello() {
        let ctx = RecordingContext {
            exec_calls: vec![],
            android: false,
        };
        let mut plugin = ToolShellPlugin::new(ctx);
        let input = br#"{"command":"echo","args":["hello"],"cwd":"/tmp"}"#;
        let output = plugin.call("shell.run", input).unwrap();
        assert_eq!(
            output,
            b"{\"status\":0,\"stderr\":\"\",\"stdout\":\"hello\"}"
        );
        assert_eq!(plugin.context.exec_calls.len(), 1);
        assert_eq!(plugin.context.exec_calls[0].0, "echo");
        assert_eq!(plugin.context.exec_calls[0].1, vec!["hello"]);
        assert_eq!(plugin.context.exec_calls[0].2, Some("/tmp".to_string()));
    }

    #[test]
    fn run_rejects_invalid_json() {
        let ctx = RecordingContext {
            exec_calls: vec![],
            android: false,
        };
        let mut plugin = ToolShellPlugin::new(ctx);
        let error = plugin.call("shell.run", b"not json").unwrap_err();
        assert!(matches!(error, PluginError::InvalidInput { .. }));
    }

    #[test]
    fn run_rejects_missing_command_field() {
        let ctx = RecordingContext {
            exec_calls: vec![],
            android: false,
        };
        let mut plugin = ToolShellPlugin::new(ctx);
        let error = plugin.call("shell.run", br#"{"args":[]}"#).unwrap_err();
        assert!(matches!(error, PluginError::InvalidInput { .. }));
    }

    #[test]
    fn run_rejects_unknown_tool() {
        let ctx = RecordingContext {
            exec_calls: vec![],
            android: false,
        };
        let mut plugin = ToolShellPlugin::new(ctx);
        let error = plugin.call("shell.unknown", br#"{}"#).unwrap_err();
        assert!(matches!(error, PluginError::UnsupportedTool { .. }));
    }

    #[test]
    fn tools_list_returns_every_tool() {
        // The host's bridge builds its routing index from this list: an
        // entry missing here means the tool cannot be reached over /call.
        let ctx = RecordingContext {
            exec_calls: vec![],
            android: false,
        };
        let mut plugin = ToolShellPlugin::new(ctx);
        let output = plugin.call("shell.tools.list", b"{}").unwrap();
        let parsed: Value = serde_json::from_slice(&output).unwrap();
        let names: Vec<&str> = parsed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"shell.run"));
        assert!(names.contains(&"shell.tools.list"));
    }

    #[test]
    fn tools_list_is_platform_independent() {
        // Whether a shell can actually run is the host's decision: without an
        // execution manager it withholds the `process` grant. The plugin
        // therefore lists its tools on every platform.
        let ctx = RecordingContext {
            exec_calls: vec![],
            android: true,
        };
        let mut plugin = ToolShellPlugin::new(ctx);
        let output = plugin.call("shell.tools.list", b"{}").unwrap();
        let parsed: Value = serde_json::from_slice(&output).unwrap();
        let names: Vec<&str> = parsed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert_eq!(names, vec!["shell.run", "shell.tools.list"]);
    }

    #[test]
    fn manifest_declares_shell_service_and_capabilities() {
        let manifest = ToolShellPlugin::<RecordingContext>::manifest();
        assert_eq!(manifest.id.as_str(), "tool-shell");
        assert_eq!(manifest.provides.len(), 1);
        assert_eq!(
            manifest
                .provides
                .get("shell")
                .map(ToString::to_string)
                .as_deref(),
            Some("1.0.0")
        );
        assert!(manifest.capabilities.contains(&Capability::Log));
        assert!(
            manifest
                .capabilities
                .iter()
                .any(|c| matches!(c, Capability::Process))
        );
    }

    #[test]
    fn plugin_toml_matches_the_manifest() {
        let manifest = ToolShellPlugin::<RecordingContext>::manifest();
        let toml_text = include_str!("../plugin.toml");
        let parsed: toml::Value = toml::from_str(toml_text).expect("plugin.toml parses");
        assert_eq!(parsed["id"].as_str().unwrap(), manifest.id.as_str());
        assert_eq!(
            parsed["version"].as_str().unwrap(),
            manifest.version.to_string()
        );
        let provides = parsed["provides"].as_table().unwrap();
        assert_eq!(provides["shell"].as_str().unwrap(), "1.0.0");
        let caps = parsed["capabilities"].as_array().unwrap();
        let cap_strs: Vec<&str> = caps.iter().filter_map(|v| v.as_str()).collect();
        assert!(cap_strs.contains(&"log"));
        assert!(cap_strs.contains(&"process"));

        let tool_names: Vec<&str> = TOOLS.iter().map(|tool| tool.name).collect();
        let write_tools: Vec<&str> = parsed["write_tools"]
            .as_array()
            .expect("write_tools is an array")
            .iter()
            .map(|value| value.as_str().expect("write_tools entries are strings"))
            .collect();
        assert!(write_tools.contains(&"shell.run"));
        for tool in &write_tools {
            assert!(tool_names.contains(tool), "TOOLS misses {tool}");
        }
    }
}
