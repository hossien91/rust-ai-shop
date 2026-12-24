//! # hello-tool
//!
//! Sample WASM plugin for the Extism runtime. It is a *tool-only* plugin: it
//! provides no service, asks only for the `log` capability and exposes one
//! tool, `hello.greet`, which turns `{"name":"Ada"}` into
//! `{"message":"hello, Ada"}`.
//!
//! The plugin logic ([`HelloPlugin`]) is ordinary Rust, so it runs natively in
//! unit tests. The Extism entry points (`plugin_manifest`, `plugin_load`,
//! `plugin_start`, `plugin_stop`, `plugin_call`) live in the private `abi`
//! module and are compiled only for wasm targets; the ABI they implement is
//! documented in `plugin_sdk::wasm`.
//!
//! Build the artifact with:
//!
//! ```text
//! cd plugins/hello-tool
//! cargo build --target wasm32-wasip1 --release
//! ```
//!
//! which writes `plugins/hello-tool/target/wasm32-wasip1/release/hello_tool.wasm`
//! (the plugin's `.cargo/config.toml` keeps the target directory local; from
//! the workspace root the artifact lands in the workspace `target/`).

#![deny(missing_docs)]

use std::collections::{BTreeMap, BTreeSet};

use kernel::{Capability, Manifest, PluginId};
use plugin_sdk::{Context, LogLevel, Plugin, PluginError, Tool, unsupported};
use serde::{Deserialize, Serialize};

#[cfg(target_family = "wasm")]
mod abi;

/// Tools this plugin exposes.
pub const TOOLS: &[Tool] = &[Tool::with_schema(
    "hello.greet",
    "Greet a name.",
    r#"{"type":"object","properties":{"name":{"type":"string"}},"required":["name"]}"#,
)];

/// Input of `hello.greet`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GreetRequest {
    /// Who to greet.
    pub name: String,
}

/// Output of `hello.greet`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GreetResponse {
    /// The rendered greeting.
    pub message: String,
}

/// Parse `{"name":"..."}` and build `{"message":"hello, <name>"}`.
///
/// The name is trimmed and must not be empty. Malformed JSON or a missing
/// field is reported as [`PluginError::InvalidInput`], never as a panic.
pub fn greet(input: &[u8]) -> Result<Vec<u8>, PluginError> {
    let request: GreetRequest = serde_json::from_slice(input).map_err(|error| {
        PluginError::invalid_input(
            "hello.greet",
            format!("expected {{\"name\":\"...\"}}: {error}"),
        )
    })?;
    let name = request.name.trim();
    if name.is_empty() {
        return Err(PluginError::invalid_input(
            "hello.greet",
            "`name` must not be empty",
        ));
    }
    serde_json::to_vec(&GreetResponse {
        message: format!("hello, {name}"),
    })
    .map_err(|error| PluginError::Internal {
        message: format!("encoding the greeting: {error}"),
    })
}

/// The sample plugin.
///
/// `C` is the [`Context`] the plugin logs through. In WASM it is the Extism
/// host adapter; in tests it is a recording double. The lifecycle hooks use
/// the context the host passes in, while [`Plugin::call`] (which receives no
/// context) uses the one the plugin owns.
#[derive(Debug, Clone, Copy, Default)]
pub struct HelloPlugin<C> {
    context: C,
}

impl<C> HelloPlugin<C> {
    /// Wrap a context.
    pub fn new(context: C) -> Self {
        Self { context }
    }
}

impl<C: Context> Plugin for HelloPlugin<C> {
    fn manifest() -> Manifest {
        Manifest {
            id: PluginId::new("hello").expect("`hello` is a valid plugin id"),
            name: "Hello tool".to_string(),
            version: "0.1.0".parse().expect("`0.1.0` is a valid version"),
            provides: BTreeMap::new(),
            requires: BTreeMap::new(),
            capabilities: BTreeSet::from([Capability::Log]),
            signature: None,
            host_min: None,
            sidecar: None,
        }
    }

    fn tools(&self) -> &'static [Tool] {
        TOOLS
    }

    fn on_load(&mut self, ctx: &mut dyn Context) -> Result<(), PluginError> {
        ctx.log(LogLevel::Info, "hello tool loaded")
    }

    fn on_start(&mut self, ctx: &mut dyn Context) -> Result<(), PluginError> {
        ctx.log(LogLevel::Info, "hello tool started")
    }

    fn on_stop(&mut self, ctx: &mut dyn Context) -> Result<(), PluginError> {
        ctx.log(LogLevel::Info, "hello tool stopped")
    }

    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        match tool {
            "hello.greet" => {
                let output = greet(input)?;
                self.context
                    .log(LogLevel::Info, "hello.greet produced a greeting")?;
                Ok(output)
            }
            other => Err(unsupported(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use kernel::{Capability, Manifest};
    use plugin_sdk::{
        Context, HttpRequest, HttpResponse, LogLevel, Plugin, PluginError, Secret, SpawnRequest,
        SpawnResult,
    };
    use serde_json::{Value, json};

    use super::{HelloPlugin, TOOLS, greet};

    /// A context that records log lines and enforces its capability set.
    #[derive(Default)]
    struct RecordingContext {
        capabilities: Vec<Capability>,
        logs: Vec<(LogLevel, String)>,
    }

    impl RecordingContext {
        fn with(capabilities: Vec<Capability>) -> Self {
            Self {
                capabilities,
                logs: Vec::new(),
            }
        }
    }

    impl Context for RecordingContext {
        fn capabilities(&self) -> &[Capability] {
            &self.capabilities
        }

        fn log(&mut self, level: LogLevel, message: &str) -> Result<(), PluginError> {
            self.require(&Capability::Log)?;
            self.logs.push((level, message.to_string()));
            Ok(())
        }

        fn kv_get(&mut self, _key: &str) -> Result<Option<Vec<u8>>, PluginError> {
            self.require(&Capability::Kv)?;
            Ok(None)
        }

        fn kv_set(&mut self, _key: &str, _value: &[u8]) -> Result<(), PluginError> {
            self.require(&Capability::Kv)
        }

        fn http(&mut self, _request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
            Err(PluginError::Host {
                operation: "http",
                message: "the test context has no network".to_string(),
            })
        }

        fn secret(&mut self, _name: &str) -> Result<Secret, PluginError> {
            Err(PluginError::Host {
                operation: "secret",
                message: "the test context has no secrets".to_string(),
            })
        }

        fn spawn(&mut self, request: SpawnRequest<'_>) -> Result<SpawnResult, PluginError> {
            Err(PluginError::ApprovalDenied {
                action: request.program.to_string(),
            })
        }
    }

    fn plugin() -> HelloPlugin<RecordingContext> {
        HelloPlugin::new(RecordingContext::with(vec![Capability::Log]))
    }

    #[test]
    fn greet_parses_the_name_and_builds_the_message() {
        let output = greet(br#"{"name":"Ada"}"#).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&output).unwrap(),
            json!({ "message": "hello, Ada" })
        );
    }

    #[test]
    fn greet_trims_the_name() {
        let output = greet(br#"{"name":"  Ada  "}"#).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&output).unwrap(),
            json!({ "message": "hello, Ada" })
        );
    }

    #[test]
    fn greet_rejects_malformed_json() {
        let error = greet(b"not json").unwrap_err();
        assert!(matches!(
            error,
            PluginError::InvalidInput { ref tool, .. } if tool == "hello.greet"
        ));
    }

    #[test]
    fn greet_rejects_a_missing_or_empty_name() {
        assert!(matches!(
            greet(b"{}").unwrap_err(),
            PluginError::InvalidInput { .. }
        ));
        assert!(matches!(
            greet(br#"{"name":"   "}"#).unwrap_err(),
            PluginError::InvalidInput { .. }
        ));
    }

    #[test]
    fn the_tool_greets_and_logs_one_info_line() {
        let mut plugin = plugin();
        let output = plugin.call("hello.greet", br#"{"name":"Ada"}"#).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&output).unwrap(),
            json!({ "message": "hello, Ada" })
        );
        assert_eq!(plugin.context.logs.len(), 1);
        assert_eq!(plugin.context.logs[0].0, LogLevel::Info);
    }

    #[test]
    fn an_unknown_tool_is_refused() {
        let error = plugin().call("hello.nope", b"{}").unwrap_err();
        assert_eq!(
            error,
            PluginError::UnsupportedTool {
                tool: "hello.nope".to_string()
            }
        );
    }

    #[test]
    fn logging_without_the_log_capability_is_refused() {
        let mut plugin = HelloPlugin::new(RecordingContext::with(Vec::new()));
        let error = plugin
            .call("hello.greet", br#"{"name":"Ada"}"#)
            .unwrap_err();
        assert_eq!(
            error,
            PluginError::PermissionDenied {
                capability: "log".to_string()
            }
        );
        assert!(plugin.context.logs.is_empty());
    }

    #[test]
    fn the_manifest_declares_the_sample_identity() {
        let manifest = HelloPlugin::<RecordingContext>::manifest();
        assert_eq!(manifest.id.as_str(), "hello");
        assert_eq!(manifest.name, "Hello tool");
        assert_eq!(manifest.version.to_string(), "0.1.0");
        assert!(
            manifest.provides.is_empty(),
            "a tool-only plugin provides nothing"
        );
        assert!(manifest.requires.is_empty());
        assert_eq!(
            manifest.capabilities,
            [Capability::Log].into_iter().collect()
        );
        assert!(manifest.signature.is_none());
        assert!(manifest.host_min.is_none());
    }

    #[test]
    fn the_tools_are_namespaced_and_schema_typed() {
        let names: Vec<&str> = TOOLS.iter().map(|tool| tool.name).collect();
        assert_eq!(names, ["hello.greet"]);
        let schema: Value = serde_json::from_str(TOOLS[0].input_schema.unwrap()).unwrap();
        assert_eq!(schema["required"], json!(["name"]));
    }

    #[test]
    fn plugin_toml_matches_the_manifest() {
        #[derive(serde::Deserialize)]
        struct PluginToml {
            id: String,
            name: String,
            version: String,
            capabilities: Vec<String>,
        }

        let text =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml")).unwrap();
        let file: PluginToml = toml::from_str(&text).unwrap();
        let manifest: Manifest = HelloPlugin::<RecordingContext>::manifest();

        assert_eq!(file.id, manifest.id.as_str());
        assert_eq!(file.name, manifest.name);
        assert_eq!(file.version, manifest.version.to_string());
        let capabilities: Vec<String> = manifest
            .capabilities
            .iter()
            .map(|capability| capability.to_string())
            .collect();
        assert_eq!(file.capabilities, capabilities);
    }
}
