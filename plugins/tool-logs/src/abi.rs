//! Extism entry points: the exported ABI and the host imports it calls.
//!
//! The ABI is documented in `plugin_sdk::wasm`. The host calls the five
//! `plugin_*` exports; the plugin calls two `host_*` imports from the
//! `extism:host/user` namespace: `host_log` for the lifecycle log lines and
//! `host_log_read` for the structured log read operation. The other import of
//! the ABI (`error_get`) reads back error messages from Extism's error slot.
//!
//! # Framing of `plugin_call`
//!
//! The host sends one JSON object as the Extism input:
//!
//! ```json
//! {"tool":"logs.read","input":{"limit":100}}
//!```
//!
//! `input` may be omitted or `null` for a tool without arguments. The
//! plugin writes the tool's raw output bytes — for `logs.read` the JSON result
//! of `Context::log_read` — as the Extism output. A failed call sets
//! the Extism error and returns the matching [`Status`] code, so the host
//! can tell a bad argument from a missing capability.
//!
//! # Host imports
//!
//! The `host_*` functions are declared in the `extism:host/user` namespace
//! with the exact names from `plugin_sdk::wasm::IMPORTS`, so the host
//! registers them as Extism [`HostFunction`](https://docs.rs/extism) of that
//! namespace and name.
//!
//! `host_log` and `host_log_read` are pair-style calls: the plugin passes a
//! `(ptr, len)` for the JSON request and an `(out, cap)` pair, and the host
//! fills the pair with the `(offset, length)` of a fresh allocation holding
//! the result — or returns a negative status, whose magnitude above 5 means
//! "buffer too small, retry with this capacity" (see `plugin_sdk::wasm`).
//! The log level is the same number Extism uses: trace 0, debug 1, info 2,
//! warn 3, error 4.
//!
//! When a host function fails it also writes its message into Extism's error
//! slot; `error_get` (from `extism:host/env`) reads it back so the plugin
//! can surface *why* it failed — instead of a bare status code.

use std::cell::RefCell;
use std::sync::OnceLock;

use extism_pdk::memory::internal::{memory_alloc, memory_bytes, memory_free, memory_length};
use extism_pdk::{FnResult, Memory, MemoryHandle, WithReturnCode, plugin_fn};
use kernel::Capability;
use plugin_sdk::{
    Context, HttpRequest, HttpResponse, LogEntry, LogLevel, Plugin, PluginError, wasm::Status,
};
use serde_json::Value;

use crate::ToolLogsPlugin;

#[link(wasm_import_module = "extism:host/user")]
unsafe extern "C" {
    /// Host log sink; returns `0` on success.
    fn host_log(level: u32, ptr: u32, len: u32) -> u32;
    /// Read structured log entries; same out-pair convention as `host_call_service`.
    fn host_log_read(req_ptr: i64, req_len: i64, out: i64, cap: i64) -> i64;
}

#[link(wasm_import_module = "extism:host/env")]
unsafe extern "C" {
    /// Offset of the message in Extism's error slot, `0` when empty.
    fn error_get() -> i64;
}

thread_local! {
    /// The instance the lifecycle exports share; `plugin_load` creates it.
    static PLUGIN: RefCell<Option<ToolLogsPlugin<ExtismContext>>> = const { RefCell::new(None) };
}

/// The capabilities [`ToolLogsPlugin`] declares, as the guest sees them.
///
/// The host performs the authoritative check; the guest keeps the same list
/// so [`Context::require`] fails early and with the same error.
fn capabilities() -> &'static [Capability] {
    static CAPABILITIES: OnceLock<Vec<Capability>> = OnceLock::new();
    CAPABILITIES
        .get_or_init(|| vec![Capability::Log])
        .as_slice()
}

/// [`Context`] backed by the Extism host imports.
///
/// `log` and `log_read` are real imports; `kv_*`, `http`, `secret` and `spawn`
/// still enforce the capability guard first and then report that the import
/// is absent, so a host that granted more than the manifest asked for gets
/// a clear error instead of silent success.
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

    fn secret(&mut self, _name: &str) -> Result<plugin_sdk::Secret, PluginError> {
        self.require(&Capability::Secrets)?;
        Err(unavailable("secret"))
    }

    fn spawn(
        &mut self,
        _request: plugin_sdk::SpawnRequest<'_>,
    ) -> Result<plugin_sdk::SpawnResult, PluginError> {
        self.require(&Capability::Process)?;
        Err(unavailable("spawn"))
    }

    fn log_read(&mut self, limit: usize) -> Result<Vec<LogEntry>, PluginError> {
        // Build the JSON request for host_log_read.
        let request = serde_json::json!({
            "limit": limit,
        });
        let payload = request.to_string();
        let response = self.host_call("log_read", host_log_read, &payload)?;
        // The host answers `{"entries": [...]}` — one wrapper object, so the
        // shape can grow without breaking callers. A bare array is accepted
        // too: this plugin must keep reading whatever the host puts on the
        // other side of the ABI, and refusing a shape it merely *expected*
        // differently is what made every log read fail with a 502.
        let entries_json: Value = serde_json::from_str(
            std::str::from_utf8(&response).unwrap_or(""),
        )
        .map_err(|error| PluginError::Host {
            operation: "log_read",
            message: format!("failed to parse log_read response: {error}"),
        })?;
        let entries_array: &[Value] = match &entries_json {
            Value::Array(array) => array,
            Value::Object(object) => match object.get("entries") {
                Some(Value::Array(array)) => array,
                _ => {
                    return Err(PluginError::Host {
                        operation: "log_read",
                        message: "log_read response object has no `entries` array".to_string(),
                    });
                }
            },
            _ => {
                return Err(PluginError::Host {
                    operation: "log_read",
                    message: "log_read response is not an array".to_string(),
                });
            }
        };
        let mut entries = Vec::new();
        for entry_json in entries_array {
            let level_str = entry_json
                .get("level")
                .and_then(|v| v.as_str())
                .unwrap_or("info");
            let level = match level_str {
                "trace" => LogLevel::Trace,
                "debug" => LogLevel::Debug,
                "info" => LogLevel::Info,
                "warn" => LogLevel::Warn,
                "error" => LogLevel::Error,
                _ => LogLevel::Info,
            };
            let message = entry_json
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let timestamp = entry_json
                .get("timestamp")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            entries.push(LogEntry {
                level,
                message,
                timestamp,
            });
        }
        Ok(entries)
    }

    fn system_info(&mut self) -> Result<plugin_sdk::SystemInfo, PluginError> {
        Err(PluginError::Host {
            operation: "system_info",
            message: String::from("no system info access is wired into this context"),
        })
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
        message: "tool-logs does not import this host function".to_string(),
    }
}

/// First out-pair capacity the plugin asks for; when it is too small the
/// host answers with the exact size and the call retries.
const INITIAL_HOST_CAP: i64 = 4096;
/// Status codes are 1..=5; a larger negative magnitude is a capacity hint.
const MAX_HOST_STATUS: i64 = 5;

impl ExtismContext {
    /// Run one pair-style host import over `payload` and collect its bytes.
    ///
    /// The input lives in an Extism allocation for the duration of the
    /// call; the result comes back through the `(out, cap)` pair, with a
    /// negative magnitude above [`MAX_HOST_STATUS`] meaning "grow the
    /// buffer to this capacity and retry".
    fn host_call(
        &self,
        operation: &'static str,
        call: unsafe extern "C" fn(i64, i64, i64, i64) -> i64,
        payload: &str,
    ) -> Result<Vec<u8>, PluginError> {
        let input = Memory::from_bytes(payload.as_bytes()).map_err(|error| PluginError::Host {
            operation,
            message: format!("allocating the `{operation}` input: {error}"),
        })?;
        let outcome = host_pair(operation, call, &input);
        input.free();
        outcome
    }
}

/// Call a pair-style host import and read back its payload.
fn host_pair(
    operation: &'static str,
    call: unsafe extern "C" fn(i64, i64, i64, i64) -> i64,
    input: &Memory,
) -> Result<Vec<u8>, PluginError> {
    let out = memory_alloc(16);
    let mut cap = INITIAL_HOST_CAP;
    let outcome = loop {
        let rc = unsafe {
            call(
                input.offset() as i64,
                input.len() as i64,
                out.offset as i64,
                cap,
            )
        };
        if rc >= 0 {
            break Ok(read_out_pair(out, rc));
        }
        let magnitude = rc.unsigned_abs();
        if magnitude > MAX_HOST_STATUS as u64 {
            cap = magnitude as i64;
            continue;
        }
        break Err(PluginError::Host {
            operation,
            message: host_error_message()
                .unwrap_or_else(|| format!("host function returned status {magnitude}")),
        });
    };
    memory_free(out);
    outcome
}

/// Decode the `(offset, length)` pair the host wrote at `out` and copy the
/// payload out of its allocation.
fn read_out_pair(out: MemoryHandle, rc: i64) -> Vec<u8> {
    let pair = memory_bytes(out);
    let offset = u64::from_le_bytes(pair[0..8].try_into().expect("8 bytes"));
    let length = u64::from_le_bytes(pair[8..16].try_into().expect("8 bytes"));
    if rc == 0 || length == 0 {
        return Vec::new();
    }
    let handle = MemoryHandle { offset, length };
    let bytes = memory_bytes(handle);
    memory_free(handle);
    bytes
}

/// The message Extism's error slot holds after a failed host call, so the
/// plugin can surface *why* it failed instead of a bare status code —
/// the error message string. The slot belongs to Extism: read it, never free it.
fn host_error_message() -> Option<String> {
    let offset = unsafe { error_get() };
    if offset <= 0 {
        return None;
    }
    let offset = offset as u64;
    let length = memory_length(offset);
    if length == 0 {
        return None;
    }
    let bytes = memory_bytes(MemoryHandle { offset, length });
    String::from_utf8(bytes)
        .ok()
        .filter(|text| !text.is_empty())
}

/// A lifecycle failure as the ABI's `1 = error`.
fn lifecycle_error(error: PluginError) -> WithReturnCode<extism_pdk::Error> {
    WithReturnCode::new(error.into(), Status::Error as i32)
}

/// Borrow the loaded instance and run `f` on it.
fn with_plugin<T>(
    f: impl FnOnce(&mut ToolLogsPlugin<ExtismContext>) -> Result<T, PluginError>,
) -> Result<T, PluginError> {
    PLUGIN.with(|cell| {
        let mut slot = cell.borrow_mut();
        let plugin = slot.as_mut().ok_or_else(|| PluginError::Internal {
            message: "tool-logs was called before plugin_load".to_string(),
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
        &ToolLogsPlugin::<ExtismContext>::manifest(),
    )?)
}

/// Create the instance and run its load hook.
#[plugin_fn]
pub fn plugin_load() -> FnResult<()> {
    let mut plugin = ToolLogsPlugin::new(ExtismContext);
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
