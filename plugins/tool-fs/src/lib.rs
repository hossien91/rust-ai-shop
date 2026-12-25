//! # tool-fs
//!
//! WASM plugin that provides file read/write tools under the project root.
//! It provides the `fs` service (version `1.0.0`) that other plugins reach
//! through the host's service bridge, and asks for `log` and `fs`. It
//! exposes two tools, `fs.read` and `fs.write`, which take a path (relative
//! to the project root or absolute) and return the file's bytes or report
//! success.
//!
//! The plugin logic is ordinary Rust, so it runs natively in unit tests with
//! a recording [`Context`]; the file I/O goes through
//! [`Context::fs`], never through `std::fs` directly. The Extism entry
//! points (`plugin_manifest`, `plugin_load`, `plugin_start`, `plugin_stop`,
//! `plugin_call`) live in the private `abi` module and are compiled only
//! for wasm targets; the ABI they implement is documented in
//! `plugin_sdk::wasm`.
//!
//! Build the artifact with:
//!
//! ```text
//! cd plugins/tool-fs
//! cargo build --target wasm32-wasip1 --release
//! ```
//!
//! which writes `plugins/tool-fs/target/wasm32-wasip1/release/tool_fs.wasm`
//! (the plugin's `.cargo/config.toml` keeps the target directory local; from
//! the workspace root the artifact lands in the workspace `target/`).

#![deny(missing_docs)]

use kernel::{Capability, Manifest, PluginId};
use plugin_sdk::{Context, Plugin, PluginError, Tool, unsupported};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[cfg(target_family = "wasm")]
mod abi;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

/// Tools this plugin exposes.
pub const TOOLS: &[Tool] = &[
    Tool::with_schema(
        "fs.read",
        "Read a file under the project root and return its bytes.",
        r#"{"type":"object","properties":{"path":{"type":"string","description":"File path, relative to the project root or absolute."}},"required":["path"]}"#,
    ),
    Tool::with_schema(
        "fs.write",
        "Write bytes to a file under the project root, creating parent directories as needed.",
        r#"{"type":"object","properties":{"path":{"type":"string","description":"File path, relative to the project root or absolute."},"content":{"type":"string","description":"File content as base64."}},"required":["path","content"]}"#,
    ),
];

/// The fs service plugin: dispatches `fs.read` and `fs.write` through the
/// host's [`Context::fs`].
pub struct ToolFsPlugin<C: Context> {
    context: C,
}

impl<C: Context> Plugin for ToolFsPlugin<C> {
    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        match tool {
            "fs.read" => self.read(input),
            "fs.write" => self.write(input),
            _ => Err(unsupported(tool)),
        }
    }

    fn manifest() -> Manifest {
        Manifest {
            id: PluginId::new("tool-fs").expect("static id is valid"),
            name: "Filesystem tools".to_string(),
            version: "0.1.0".parse().expect("static version is valid"),
            provides: [(
                "fs".to_owned(),
                "1.0.0".parse().expect("static version is valid"),
            )]
            .into(),
            requires: BTreeMap::new(),
            capabilities: BTreeSet::from([Capability::Log, Capability::Fs(vec![])]),
            signature: None,
            host_min: None,
            sidecar: None,
        }
    }
}

impl<C: Context> ToolFsPlugin<C> {
    /// Create a new instance with the given context.
    pub fn new(context: C) -> Self {
        Self { context }
    }

    fn read(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let path = ToolFsPlugin::<C>::read_path(input)?;
        let bytes = self.context.fs("read", &path, None)?;
        Ok(bytes)
    }

    fn write(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let (path, content_b64) = self.read_path_and_content(input)?;
        let content = STANDARD.decode(&content_b64).map_err(|error| {
            PluginError::invalid_input("fs.write", format!("content is not valid base64: {error}"))
        })?;
        self.context.fs("write", &path, Some(&content))?;
        Ok(br#"{"ok":true}"#.to_vec())
    }

    fn read_path(input: &[u8]) -> Result<String, PluginError> {
        let value = serde_json::from_str::<Value>(std::str::from_utf8(input).unwrap_or(""))
            .map_err(|error| {
                PluginError::invalid_input("fs.read", format!("expected JSON: {error}"))
            })?;
        let path = value
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| PluginError::invalid_input("fs.read", "missing `path` field"))?
            .to_string();
        Ok(path)
    }

    fn read_path_and_content(&self, input: &[u8]) -> Result<(String, String), PluginError> {
        let value = serde_json::from_str::<Value>(std::str::from_utf8(input).unwrap_or(""))
            .map_err(|error| {
                PluginError::invalid_input("fs.write", format!("expected JSON: {error}"))
            })?;
        let path = value
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| PluginError::invalid_input("fs.write", "missing `path` field"))?
            .to_string();
        let content_b64 = value
            .get("content")
            .and_then(|v| v.as_str())
            .ok_or_else(|| PluginError::invalid_input("fs.write", "missing `content` field"))?
            .to_string();
        Ok((path, content_b64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plugin_sdk::{Context, LogLevel, PluginError};

    struct RecordingContext {
        fs_calls: Vec<(String, String, Option<Vec<u8>>)>,
        read_response: Vec<u8>,
        write_ok: bool,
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

        fn fs(
            &mut self,
            mode: &str,
            path: &str,
            content: Option<&[u8]>,
        ) -> Result<Vec<u8>, PluginError> {
            self.fs_calls.push((
                mode.to_string(),
                path.to_string(),
                content.map(|c| c.to_vec()),
            ));
            if mode == "read" {
                Ok(self.read_response.clone())
            } else if self.write_ok {
                Ok(b"{}".to_vec())
            } else {
                Err(PluginError::Host {
                    operation: "fs",
                    message: "write failed".to_string(),
                })
            }
        }
    }

    #[test]
    fn read_returns_file_bytes() {
        let ctx = RecordingContext {
            fs_calls: vec![],
            read_response: b"hello world".to_vec(),
            write_ok: true,
        };
        let mut plugin = ToolFsPlugin::new(ctx);
        let input = br#"{"path":"test.txt"}"#;
        let output = plugin.call("fs.read", input).unwrap();
        assert_eq!(output, b"hello world");
        assert_eq!(plugin.context.fs_calls.len(), 1);
        assert_eq!(plugin.context.fs_calls[0].0, "read");
        assert_eq!(plugin.context.fs_calls[0].1, "test.txt");
        assert_eq!(plugin.context.fs_calls[0].2, None);
    }

    #[test]
    fn write_decodes_base64_and_calls_fs() {
        let ctx = RecordingContext {
            fs_calls: vec![],
            read_response: vec![],
            write_ok: true,
        };
        let mut plugin = ToolFsPlugin::new(ctx);
        let input = br#"{"path":"out.txt","content":"aGVsbG8gd29ybGQ="}"#;
        let output = plugin.call("fs.write", input).unwrap();
        assert_eq!(output, br#"{"ok":true}"#);
        assert_eq!(plugin.context.fs_calls.len(), 1);
        assert_eq!(plugin.context.fs_calls[0].0, "write");
        assert_eq!(plugin.context.fs_calls[0].1, "out.txt");
        assert_eq!(plugin.context.fs_calls[0].2, Some(b"hello world".to_vec()));
    }

    #[test]
    fn unknown_tool_is_rejected() {
        let ctx = RecordingContext {
            fs_calls: vec![],
            read_response: vec![],
            write_ok: true,
        };
        let mut plugin = ToolFsPlugin::new(ctx);
        let error = plugin.call("fs.delete", br#"{}"#).unwrap_err();
        assert!(matches!(error, PluginError::UnsupportedTool { .. }));
    }

    #[test]
    fn read_rejects_invalid_json() {
        let ctx = RecordingContext {
            fs_calls: vec![],
            read_response: vec![],
            write_ok: true,
        };
        let mut plugin = ToolFsPlugin::new(ctx);
        let error = plugin.call("fs.read", b"not json").unwrap_err();
        assert!(matches!(error, PluginError::InvalidInput { .. }));
    }

    #[test]
    fn write_rejects_missing_fields() {
        let ctx = RecordingContext {
            fs_calls: vec![],
            read_response: vec![],
            write_ok: true,
        };
        let mut plugin = ToolFsPlugin::new(ctx);
        let error = plugin
            .call("fs.write", br#"{"path":"out.txt"}"#)
            .unwrap_err();
        assert!(matches!(error, PluginError::InvalidInput { .. }));
    }

    #[test]
    fn manifest_declares_fs_service_and_capabilities() {
        let manifest = ToolFsPlugin::<RecordingContext>::manifest();
        assert_eq!(manifest.id.as_str(), "tool-fs");
        assert_eq!(manifest.provides.len(), 1);
        assert_eq!(
            manifest
                .provides
                .get("fs")
                .map(ToString::to_string)
                .as_deref(),
            Some("1.0.0")
        );
        assert!(manifest.capabilities.contains(&Capability::Log));
        assert!(
            manifest
                .capabilities
                .iter()
                .any(|c| matches!(c, Capability::Fs(_)))
        );
    }

    #[test]
    fn plugin_toml_matches_the_manifest() {
        let manifest = ToolFsPlugin::<RecordingContext>::manifest();
        let toml_text = include_str!("../plugin.toml");
        let parsed: toml::Value = toml::from_str(toml_text).expect("plugin.toml parses");
        assert_eq!(parsed["id"].as_str().unwrap(), manifest.id.as_str());
        assert_eq!(
            parsed["version"].as_str().unwrap(),
            manifest.version.to_string()
        );
        let provides = parsed["provides"].as_table().unwrap();
        assert_eq!(provides["fs"].as_str().unwrap(), "1.0.0");
        let caps = parsed["capabilities"].as_array().unwrap();
        let cap_strs: Vec<&str> = caps.iter().filter_map(|v| v.as_str()).collect();
        assert!(cap_strs.contains(&"log"));
        assert!(cap_strs.contains(&"fs"));
    }
}
