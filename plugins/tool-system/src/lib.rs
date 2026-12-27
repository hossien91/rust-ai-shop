//! # tool-system
//!
//! WASM plugin that provides system information tools.
//! It provides the `system` service (version `1.0.0`) that other plugins reach
//! through the host's service bridge, and asks for `log` capability. It
//! exposes one tool, `system.info`, which returns JSON `{os, arch, hostname, path_separator}`.
//!
//! The plugin logic is ordinary Rust, so it runs natively in unit tests with
//! a recording [`Context`]; the system info goes through
//! [`Context::system_info`], never through `std` directly. The Extism entry
//! points (`plugin_manifest`, `plugin_load`, `plugin_start`, `plugin_stop`,
//! `plugin_call`) live in the private `abi` module and are compiled only
//! for wasm targets; the ABI they implement is documented in
//! `plugin_sdk::wasm`.
//!
//! Build the artifact with:
//!
//! ```text
//! cd plugins/tool-system
//! cargo build --target wasm32-wasip1 --release
//!
//! which writes `plugins/tool-system/target/wasm32-wasip1/release/tool_system.wasm`
//! (the plugin's `.cargo/config.toml` keeps the target directory local; from
//! the workspace root the artifact lands in the workspace `target/`).

#![deny(missing_docs)]

use kernel::{Capability, Manifest, PluginId};
use plugin_sdk::{Context, Plugin, PluginError, Tool, unsupported};
use std::collections::BTreeSet;

#[cfg(target_family = "wasm")]
mod abi;

/// Tools this plugin exposes.
pub const TOOLS: &[Tool] = &[
    Tool::with_schema(
        "system.info",
        "Get system information: OS, architecture, hostname, and path separator.",
        r#"{"type":"object","properties":{},"required":[]}"#,
    ),
    Tool::new("system.tools.list", "List this plugin's tools."),
];

/// The system service plugin: dispatches `system.info` through the
/// host's [`Context::system_info`].
pub struct ToolSystemPlugin<C: Context> {
    context: C,
}

impl<C: Context> Plugin for ToolSystemPlugin<C> {
    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        match tool {
            "system.info" => self.info(input),
            "system.tools.list" => self.tools_list(),
            _ => Err(unsupported(tool)),
        }
    }

    fn manifest() -> Manifest {
        Manifest {
            id: PluginId::new("tool-system").expect("static id is valid"),
            name: "System tools".to_string(),
            version: "0.1.0".parse().expect("static version is valid"),
            provides: [(
                "system".to_owned(),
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

impl<C: Context> ToolSystemPlugin<C> {
    /// Create a new instance with the given context.
    pub fn new(context: C) -> Self {
        Self { context }
    }

    fn info(&mut self, _input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let info = self.context.system_info()?;
        Ok(serde_json::to_vec(&serde_json::json!({
            "os": info.os,
            "arch": info.arch,
            "hostname": info.hostname,
            "path_separator": info.path_separator,
        }))
        .unwrap_or_default())
    }

    /// List this plugin's tools (`system.tools.list`).
    ///
    /// The host's bridge discovers a plugin's tools by calling
    /// `<role>.tools.list` — `system` here — so without this entry the
    /// plugin loads but contributes no tools and `system.info` is
    /// unreachable over `POST /call`.
    fn tools_list(&mut self) -> Result<Vec<u8>, PluginError> {
        let tools: Vec<serde_json::Value> = TOOLS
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
        system_info_calls: Vec<()>,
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
            self.system_info_calls.push(());
            Ok(plugin_sdk::SystemInfo {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                hostname: "test-host".to_string(),
                path_separator: "/".to_string(),
            })
        }
    }

    #[test]
    fn info_returns_system_info() {
        let ctx = RecordingContext {
            system_info_calls: vec![],
        };
        let mut plugin = ToolSystemPlugin::new(ctx);
        let input = br#"{}"#;
        let output = plugin.call("system.info", input).unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(parsed["os"].as_str().unwrap(), "linux");
        assert_eq!(parsed["arch"].as_str().unwrap(), "x86_64");
        assert_eq!(parsed["hostname"].as_str().unwrap(), "test-host");
        assert_eq!(parsed["path_separator"].as_str().unwrap(), "/");
        assert_eq!(plugin.context.system_info_calls.len(), 1);
    }

    #[test]
    fn info_rejects_unknown_tool() {
        let ctx = RecordingContext {
            system_info_calls: vec![],
        };
        let mut plugin = ToolSystemPlugin::new(ctx);
        let error = plugin.call("system.unknown", br#"{}"#).unwrap_err();
        assert!(matches!(error, PluginError::UnsupportedTool { .. }));
    }

    #[test]
    fn manifest_declares_system_service_and_capabilities() {
        let manifest = ToolSystemPlugin::<RecordingContext>::manifest();
        assert_eq!(manifest.id.as_str(), "tool-system");
        assert_eq!(manifest.provides.len(), 1);
        assert_eq!(
            manifest
                .provides
                .get("system")
                .map(ToString::to_string)
                .as_deref(),
            Some("1.0.0")
        );
        assert!(manifest.capabilities.contains(&Capability::Log));
    }

    #[test]
    fn plugin_toml_matches_the_manifest() {
        let manifest = ToolSystemPlugin::<RecordingContext>::manifest();
        let toml_text = include_str!("../plugin.toml");
        let parsed: toml::Value = toml::from_str(toml_text).expect("plugin.toml parses");
        assert_eq!(parsed["id"].as_str().unwrap(), manifest.id.as_str());
        assert_eq!(
            parsed["version"].as_str().unwrap(),
            manifest.version.to_string()
        );
        let provides = parsed["provides"].as_table().unwrap();
        assert_eq!(provides["system"].as_str().unwrap(), "1.0.0");
        let caps = parsed["capabilities"].as_array().unwrap();
        let cap_strs: Vec<&str> = caps.iter().filter_map(|v| v.as_str()).collect();
        assert!(cap_strs.contains(&"log"));
    }
}
