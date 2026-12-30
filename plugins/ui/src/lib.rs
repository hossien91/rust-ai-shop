#! /usr/bin/env rust-script
//! # UI Plugin
//!
//! WASM plugin that lets the agent inspect, edit, apply and roll back the
//! editable UI. It provides the `ui` service (version `1.0.0`) and asks for
//! the `ui` capability. The tools mirror the host UI store, plus the
//! `ui.tools.list` discovery tool the host router uses:
//!
//! - `ui.tools.list` — list this plugin's tools for the host router;
//! - `ui.list` — list files in `current`, `candidate` or `previous`;
//! - `ui.read` — read a file (defaults to `current`);
//! - `ui.write` — write a file into `candidate/` (seeded from `current/`);
//! - `ui.apply` — validate and swap `candidate` into `current` (gated);
//! - `ui.rollback` — restore `previous` (gated);
//! - `ui.status` — version, reload counter and state.
//!
//! The plugin logic is ordinary Rust generic over [`Context`], so it runs
//! natively in unit tests with a recording context. All file access goes
//! through [`Context::ui`], which the host forwards to its UI store; the
//! plugin never touches the filesystem itself. The Extism entry points live
//! in the private `abi` module and compile only for wasm targets.

#![deny(missing_docs)]

use std::collections::{BTreeMap, BTreeSet};

use kernel::{Capability, Manifest, PluginId};
use plugin_sdk::{Context, Plugin, PluginError, Tool, unsupported};
use serde_json::Value;

#[cfg(target_family = "wasm")]
mod abi;

/// Plugin for the editable UI.
pub struct UiPlugin<C: Context> {
    context: C,
}

impl<C: Context> UiPlugin<C> {
    /// Create a new instance backed by `context`.
    pub fn new(context: C) -> Self {
        Self { context }
    }

    /// Validate that `input` is an empty or JSON-object payload, then run
    /// `operation` against the host UI store through [`Context::ui`].
    fn dispatch(
        &mut self,
        tool: &str,
        operation: &str,
        input: &[u8],
    ) -> Result<Vec<u8>, PluginError> {
        self.context.require(&Capability::Ui)?;
        if !input.iter().all(u8::is_ascii_whitespace) {
            let value: Value = serde_json::from_slice(input).map_err(|error| {
                PluginError::invalid_input(tool, format!("expected a JSON object: {error}"))
            })?;
            if !value.is_object() {
                return Err(PluginError::invalid_input(tool, "expected a JSON object"));
            }
        }
        self.context.ui(operation, input)
    }

    /// List this plugin's tools for the host's routing index.
    fn tools_list(&self) -> Result<Vec<u8>, PluginError> {
        let tools: Vec<Value> = <Self as Plugin>::tools(self)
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

impl<C: Context> Plugin for UiPlugin<C> {
    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        match tool {
            "ui.tools.list" => self.tools_list(),
            "ui.list" => self.dispatch(tool, "list", input),
            "ui.read" => self.dispatch(tool, "read", input),
            "ui.write" => self.dispatch(tool, "write", input),
            "ui.apply" => {
                let output = self.dispatch(tool, "apply", input)?;
                // Tell the host to reload the WebView after a successful swap.
                let _ = self.context.ui("reload", b"{}");
                Ok(output)
            }
            "ui.rollback" => {
                let output = self.dispatch(tool, "rollback", input)?;
                let _ = self.context.ui("reload", b"{}");
                Ok(output)
            }
            "ui.status" => self.dispatch(tool, "status", input),
            other => Err(unsupported(other)),
        }
    }

    fn tools(&self) -> &'static [Tool] {
        static TOOLS: &[Tool] = &[
            Tool::with_schema(
                "ui.tools.list",
                "List the tools this plugin exposes. Output: {\"tools\": [...]} with name, description and input schema.",
                r#"{"type":"object"}"#,
            ),
            Tool::with_schema(
                "ui.list",
                "List UI files; optional `dir` is current, candidate or previous.",
                r#"{"type":"object","properties":{"dir":{"type":"string","enum":["current","candidate","previous"]}}}"#,
            ),
            Tool::with_schema(
                "ui.read",
                "Read a UI file as UTF-8 text; `path` is relative, optional `dir` defaults to current.",
                r#"{"type":"object","required":["path"],"properties":{"path":{"type":"string"},"dir":{"type":"string","enum":["current","candidate","previous"]}}}"#,
            ),
            Tool::with_schema(
                "ui.write",
                "Write a UTF-8 UI file into candidate/ (seeded from current on first write).",
                r#"{"type":"object","required":["path","content"],"properties":{"path":{"type":"string"},"content":{"type":"string"}}}"#,
            ),
            Tool::with_schema(
                "ui.apply",
                "Validate candidate (index.html and app.js required), swap it into current, bump version and reload. Requires approval.",
                r#"{"type":"object","properties":{}}"#,
            ),
            Tool::with_schema(
                "ui.rollback",
                "Restore the previous UI into current and reload. Requires approval.",
                r#"{"type":"object","properties":{}}"#,
            ),
            Tool::with_schema(
                "ui.status",
                "Report current version, previous version, reload counter and state.",
                r#"{"type":"object","properties":{}}"#,
            ),
        ];
        TOOLS
    }

    fn manifest() -> Manifest {
        Manifest {
            id: PluginId::new("ui").expect("static id is valid"),
            name: "Editable UI".to_string(),
            version: "1.0.0".parse().expect("static version is valid"),
            provides: [(
                "ui".to_owned(),
                "1.0.0".parse().expect("static version is valid"),
            )]
            .into(),
            requires: BTreeMap::new(),
            capabilities: BTreeSet::from([Capability::Ui]),
            signature: None,
            host_min: None,
            sidecar: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plugin_sdk::{HttpRequest, HttpResponse, LogLevel, Secret, SpawnRequest, SpawnResult};

    struct RecordingContext {
        grants: Vec<Capability>,
        ui_calls: Vec<(String, Vec<u8>)>,
        response: Vec<u8>,
    }

    impl RecordingContext {
        fn new() -> Self {
            Self {
                grants: vec![Capability::Ui],
                ui_calls: Vec::new(),
                response: br#"{"ok":true}"#.to_vec(),
            }
        }
    }

    impl Context for RecordingContext {
        fn capabilities(&self) -> &[Capability] {
            &self.grants
        }

        fn log(&mut self, _level: LogLevel, _message: &str) -> Result<(), PluginError> {
            Ok(())
        }

        fn kv_get(&mut self, _key: &str) -> Result<Option<Vec<u8>>, PluginError> {
            Err(PluginError::Host {
                operation: "kv_get",
                message: "not available".into(),
            })
        }

        fn kv_set(&mut self, _key: &str, _value: &[u8]) -> Result<(), PluginError> {
            Err(PluginError::Host {
                operation: "kv_set",
                message: "not available".into(),
            })
        }

        fn http(&mut self, _request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
            Err(PluginError::Host {
                operation: "http",
                message: "not available".into(),
            })
        }

        fn secret(&mut self, _name: &str) -> Result<Secret, PluginError> {
            Err(PluginError::Host {
                operation: "secret",
                message: "not available".into(),
            })
        }

        fn spawn(&mut self, _request: SpawnRequest<'_>) -> Result<SpawnResult, PluginError> {
            Err(PluginError::Host {
                operation: "spawn",
                message: "not available".into(),
            })
        }

        fn ui(&mut self, operation: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
            self.require(&Capability::Ui)?;
            self.ui_calls.push((operation.to_string(), input.to_vec()));
            Ok(self.response.clone())
        }
    }

    #[test]
    fn every_tool_forwards_to_the_matching_ui_operation() {
        let mut plugin = UiPlugin::new(RecordingContext::new());
        for (tool, operation) in [
            ("ui.list", "list"),
            ("ui.read", "read"),
            ("ui.write", "write"),
            ("ui.status", "status"),
        ] {
            plugin.call(tool, br#"{"path":"index.html"}"#).unwrap();
            let calls = &plugin.context.ui_calls;
            assert_eq!(calls.last().unwrap().0, operation, "tool {tool}");
        }
    }

    #[test]
    fn apply_and_rollback_reload_after_the_operation() {
        let mut plugin = UiPlugin::new(RecordingContext::new());
        plugin.call("ui.apply", b"{}").unwrap();
        let operations: Vec<_> = plugin
            .context
            .ui_calls
            .iter()
            .map(|(operation, _)| operation.as_str())
            .collect();
        assert_eq!(operations, ["apply", "reload"]);

        plugin.context.ui_calls.clear();
        plugin.call("ui.rollback", b"{}").unwrap();
        let operations: Vec<_> = plugin
            .context
            .ui_calls
            .iter()
            .map(|(operation, _)| operation.as_str())
            .collect();
        assert_eq!(operations, ["rollback", "reload"]);
    }

    #[test]
    fn non_object_input_is_rejected_before_reaching_the_host() {
        let mut plugin = UiPlugin::new(RecordingContext::new());
        let error = plugin.call("ui.read", b"[]").unwrap_err();
        assert!(error.to_string().contains("JSON object"), "{error}");
        assert!(plugin.context.ui_calls.is_empty());
    }

    #[test]
    fn missing_capability_is_denied() {
        let mut context = RecordingContext::new();
        context.grants.clear();
        let mut plugin = UiPlugin::new(context);
        let error = plugin.call("ui.status", b"{}").unwrap_err();
        assert!(matches!(error, PluginError::PermissionDenied { .. }));
    }

    #[test]
    fn plugin_toml_matches_the_manifest() {
        let text = include_str!("../plugin.toml");
        let manifest: Manifest = toml::from_str(text).unwrap();
        let declared = UiPlugin::<RecordingContext>::manifest();
        assert_eq!(manifest, declared);
    }
}
