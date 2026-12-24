//! Extism entry points: the exported ABI and the host imports it calls.
//!
//! The ABI is documented in `plugin_sdk::wasm`. The host calls the five
//! `plugin_*` exports; the plugin calls the `host_*` imports. Extism already
//! supplies input/output memory and the standard host functions, so only the
//! import this plugin actually uses, `host_log`, is declared here.
//!
//! # Framing of `plugin_call`
//!
//! The host sends one JSON object as the Extism input:
//!
//! ```json
//! {"tool":"model.chat","input":{"messages":[{"role":"user","content":"hi"}]}}
//! ```
//!
//! `input` may be omitted or `null` for a tool without arguments. The plugin
//! writes the tool's raw output bytes as the Extism output. A failed call sets
//! the Extism error and returns the matching [`Status`] code, so the host can
//! tell a bad argument from a missing capability.
//!
//! # Host imports
//!
//! `host_log` is declared in the `extism:host/user` namespace with the exact
//! name from `plugin_sdk::wasm::IMPORTS`, so the host registers it as an Extism
//! [`HostFunction`](https://docs.rs/extism) of that namespace and name. Its
//! arguments are a pointer/length pair in the module's linear memory, so the
//! import is a raw `extern "C"` declaration rather than `extism_pdk::host_fn`
//! (which converts Rust values, not raw ABI arguments). The log level is the
//! same number Extism uses: trace 0, debug 1, info 2, warn 3, error 4.

use std::cell::RefCell;
use std::sync::OnceLock;

use extism_pdk::{FnResult, Memory, WithReturnCode, plugin_fn};
use kernel::Capability;
use plugin_sdk::{
    Context, HttpRequest, HttpResponse, LogLevel, Plugin, PluginError, Secret, SpawnRequest,
    SpawnResult, wasm::Status,
};
use serde_json::Value;

use crate::ModelPlugin;

#[link(wasm_import_module = "extism:host/user")]
unsafe extern "C" {
    /// Host log sink; returns `0` on success.
    fn host_log(level: u32, ptr: u32, len: u32) -> u32;
}

thread_local! {
    /// The instance the lifecycle exports share; `plugin_load` creates it.
    static PLUGIN: RefCell<Option<ModelPlugin<ExtismContext>>> = const { RefCell::new(None) };
}

/// The capabilities [`ModelPlugin`] declares, as the guest sees them.
///
/// The host performs the authoritative check; the guest keeps the same list so
/// [`Context::require`] fails early and with the same error.
fn capabilities() -> &'static [Capability] {
    static CAPABILITIES: OnceLock<Vec<Capability>> = OnceLock::new();
    CAPABILITIES
        .get_or_init(|| {
            vec![
                Capability::Log,
                Capability::Secrets,
                Capability::Http(vec!["api.openai.com".to_string()]),
            ]
        })
        .as_slice()
}

/// [`Context`] backed by the Extism host imports.
///
/// Only `log` is imported because it is the only host function this ABI
/// declares. The other methods still enforce the capability guard first and
/// then report that the import is absent, so a host that granted more than the
/// manifest asked for gets a clear error instead of silent success.
struct ExtismContext;

impl Context for ExtismContext {
    fn capabilities(&self) -> &[Capability] {
        capabilities()
    }

    fn log(&mut self, level: LogLevel, message: &str) -> Result<(), PluginError> {
        self.require(&Capability::Log)?;
        let memory = Memory::from_bytes(message.as_bytes()).map_err(|error| PluginError::Host {
            operation: "log",
            message: error.to_string(),
        })?;
        let status = unsafe {
            host_log(
                level_code(level),
                memory.offset() as u32,
                memory.len() as u32,
            )
        };
        if status == 0 {
            Ok(())
        } else {
            Err(PluginError::Host {
                operation: "log",
                message: format!("host_log returned {status}"),
            })
        }
    }

    fn kv_get(&mut self, _key: &str) -> Result<Option<Vec<u8>>, PluginError> {
        self.require(&Capability::Kv)?;
        Err(unavailable("kv_get"))
    }

    fn kv_set(&mut self, _key: &str, _value: &[u8]) -> Result<(), PluginError> {
        self.require(&Capability::Kv)?;
        Err(unavailable("kv_set"))
    }

    fn http(&mut self, request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
        let host = request
            .url
            .split_once("://")
            .and_then(|(_, rest)| rest.split('/').next())
            .unwrap_or(request.url);
        self.require_http(host)?;
        Err(unavailable("http"))
    }

    fn secret(&mut self, _name: &str) -> Result<Secret, PluginError> {
        self.require(&Capability::Secrets)?;
        Err(unavailable("secret"))
    }

    fn spawn(&mut self, _request: SpawnRequest<'_>) -> Result<SpawnResult, PluginError> {
        self.require(&Capability::Process)?;
        Err(unavailable("spawn"))
    }
}

/// The number Extism assigns to a log level.
fn level_code(level: LogLevel) -> u32 {
    match level {
        LogLevel::Trace => 0,
        LogLevel::Debug => 1,
        LogLevel::Info => 2,
        LogLevel::Warn => 3,
        LogLevel::Error => 4,
    }
}

/// A host function this plugin did not import.
fn unavailable(operation: &'static str) -> PluginError {
    PluginError::Host {
        operation,
        message: "model-openai does not import this host function".to_string(),
    }
}

/// A lifecycle failure as the ABI's `1 = error`.
fn lifecycle_error(error: PluginError) -> WithReturnCode<extism_pdk::Error> {
    WithReturnCode::new(error.into(), Status::Error as i32)
}

/// Borrow the loaded instance and run `f` on it.
fn with_plugin<T>(
    f: impl FnOnce(&mut ModelPlugin<ExtismContext>) -> Result<T, PluginError>,
) -> Result<T, PluginError> {
    PLUGIN.with(|cell| {
        let mut slot = cell.borrow_mut();
        let plugin = slot.as_mut().ok_or_else(|| PluginError::Internal {
            message: "model-openai was called before plugin_load".to_string(),
        })?;
        f(plugin)
    })
}

/// One JSON envelope around a tool call.
#[derive(serde::Deserialize)]
struct CallEnvelope {
    tool: String,
    #[serde(default)]
    input: Value,
}

/// Decode the envelope and dispatch the tool.
fn dispatch(input: &[u8]) -> Result<Vec<u8>, PluginError> {
    let envelope: CallEnvelope = serde_json::from_slice(input).map_err(|error| {
        PluginError::invalid_input(
            "plugin_call",
            format!("expected {{\"tool\":\"...\",\"input\":...}}: {error}"),
        )
    })?;
    let input = match envelope.input {
        Value::Null => Vec::new(),
        value => serde_json::to_vec(&value).map_err(|error| PluginError::Internal {
            message: format!("encoding the tool input: {error}"),
        })?,
    };
    with_plugin(|plugin| plugin.call(&envelope.tool, &input))
}

/// Export the manifest as JSON, the way `plugin_sdk::wasm` documents it.
#[plugin_fn]
pub fn plugin_manifest() -> FnResult<String> {
    Ok(serde_json::to_string(
        &ModelPlugin::<ExtismContext>::manifest(),
    )?)
}

/// Create the instance and run its load hook.
#[plugin_fn]
pub fn plugin_load() -> FnResult<()> {
    let mut plugin = ModelPlugin::new(ExtismContext);
    let mut context = ExtismContext;
    plugin.on_load(&mut context).map_err(lifecycle_error)?;
    PLUGIN.with(|cell| *cell.borrow_mut() = Some(plugin));
    Ok(())
}

/// Run the start hook on the loaded instance.
#[plugin_fn]
pub fn plugin_start() -> FnResult<()> {
    let mut context = ExtismContext;
    with_plugin(|plugin| plugin.on_start(&mut context)).map_err(lifecycle_error)?;
    Ok(())
}

/// Run the stop hook; the instance stays loaded and can be started again.
#[plugin_fn]
pub fn plugin_stop() -> FnResult<()> {
    let mut context = ExtismContext;
    with_plugin(|plugin| plugin.on_stop(&mut context)).map_err(lifecycle_error)?;
    Ok(())
}

/// Dispatch one tool call; see the module docs for the envelope.
#[plugin_fn]
pub fn plugin_call() -> FnResult<Vec<u8>> {
    let input = extism_pdk::input_bytes();
    match dispatch(&input) {
        Ok(output) => Ok(output),
        Err(error) => {
            let status = Status::from_result(&Err(error.clone()));
            Err(WithReturnCode::new(error.into(), status as i32))
        }
    }
}
