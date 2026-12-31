//! Extism entry points: the exported ABI and the host imports it calls.
//!
//! The ABI is documented in `plugin_sdk::wasm`. The host calls the five
//! `plugin_*` exports; the plugin calls the `host_*` imports. This plugin
//! uses `host_log`, `host_kv_get`, `host_kv_set`, `host_secret`, `host_http`
//! and `host_require` — KV holds the saved provider profiles, secrets hold
//! the API keys and HTTP performs the chat/list calls. `host_spawn` is not
//! imported because the manifest does not ask for `process`.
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
//! The `host_*` functions are declared in the `extism:host/user` namespace
//! with the exact names from `plugin_sdk::wasm::IMPORTS`, so the host
//! registers them as Extism
//! [`HostFunction`](https://docs.rs/extism) of that namespace and name.
//! `host_secret` and `host_http` are pair-style calls: the plugin passes a
//! `(ptr, len)` for the input and an `(out, cap)` pair, and the host fills
//! the pair with the `(offset, length)` of a fresh allocation holding the
//! result — or returns a negative status, whose magnitude above 5 means
//! "buffer too small, retry with this capacity" (see `plugin_sdk::wasm`).
//! The log level is the same number Extism uses: trace 0, debug 1, info 2,
//! warn 3, error 4.
//!
//! When a host function fails it also writes its message into Extism's error
//! slot; `error_get` (from `extism:host/env`) reads it back so the plugin
//! can surface *why* a call failed — "secret `openai_api_key` was not
//! found" instead of a bare status code.

use std::cell::RefCell;
use std::sync::OnceLock;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use extism_pdk::memory::internal::{memory_alloc, memory_bytes, memory_free, memory_length};
use extism_pdk::{FnResult, Memory, MemoryHandle, WithReturnCode, plugin_fn};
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
    /// Read one kv value into a host allocation; returns the byte count,
    /// a negative status, or a negative "needed capacity".
    fn host_kv_get(key_ptr: i64, key_len: i64, out: i64, cap: i64) -> i64;
    /// Write one kv value; returns `0` or a negative status. There is no
    /// out pair, so it can never ask for a retry.
    fn host_kv_set(key_ptr: i64, key_len: i64, val_ptr: i64, val_len: i64) -> i64;
    /// Read a named secret into a host allocation; returns the byte count,
    /// a negative status, or a negative "needed capacity".
    fn host_secret(name_ptr: i64, name_len: i64, out: i64, cap: i64) -> i64;
    /// Perform an HTTP request described by a JSON blob; same out-pair
    /// convention as `host_secret`.
    fn host_http(req_ptr: i64, req_len: i64, out: i64, cap: i64) -> i64;
    /// Ask the host whether a given capability is granted; returns `0` if
    /// granted, or a negative status (`PermissionDenied`) if not.
    fn host_require(cap_ptr: i64, cap_len: i64) -> i64;
}

#[link(wasm_import_module = "extism:host/env")]
unsafe extern "C" {
    /// Offset of the message in Extism's error slot, `0` when empty.
    fn error_get() -> i64;
    /// Reset Extism's error slot; `0` clears it.
    fn error_set(offset: i64);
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
        .get_or_init(|| vec![Capability::Log, Capability::Kv, Capability::Secrets])
        .as_slice()
}

/// [`Context`] backed by the Extism host imports.
///
/// `log`, `kv_*`, `secret`, `require` and `http` are real imports; `spawn`
/// still enforces the capability guard first and then reports that the import
/// is absent, so a host that granted more than the manifest asked for gets a
/// clear error instead of silent success.
struct ExtismContext;

impl Context for ExtismContext {
    fn capabilities(&self) -> &[Capability] {
        capabilities()
    }

    /// The manifest grants `http:*`, but the host's plugin.toml is the
    /// authority: ask it via `host_require` so an operator-restricted install
    /// still fails fast with the host's own permission error.
    fn require_http(&self, host: &str) -> Result<(), PluginError> {
        let capability = format!("http:{host}");
        let status = host_require_capability(&capability)?;
        if status < 0 {
            Err(PluginError::PermissionDenied { capability })
        } else {
            Ok(())
        }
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

    fn kv_get(&mut self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
        self.require(&Capability::Kv)?;
        // The key itself is the input payload; the value comes back
        // through the out pair. The ABI answers "no value" and "empty
        // value" alike (a zero byte count), so an empty payload reads
        // back as `None`.
        let bytes = self.host_call("kv_get", host_kv_get, key)?;
        Ok((!bytes.is_empty()).then_some(bytes))
    }

    fn kv_set(&mut self, key: &str, value: &[u8]) -> Result<(), PluginError> {
        self.require(&Capability::Kv)?;
        // The host only accepts pointers that describe an extism PDK
        // allocation (`Memory` contract), never raw guest heap pointers.
        let key_memory = Memory::from_bytes(key.as_bytes()).map_err(|error| PluginError::Host {
            operation: "kv_set",
            message: format!("allocating the kv key: {error}"),
        })?;
        let value_memory = Memory::from_bytes(value).map_err(|error| PluginError::Host {
            operation: "kv_set",
            message: format!("allocating the kv value: {error}"),
        })?;
        let rc = unsafe {
            host_kv_set(
                key_memory.offset() as i64,
                key_memory.len() as i64,
                value_memory.offset() as i64,
                value_memory.len() as i64,
            )
        };
        key_memory.free();
        value_memory.free();
        if rc >= 0 {
            return Ok(());
        }
        // `host_kv_set` has no out pair, so a capacity hint cannot come
        // from a well-behaved host; either way the write failed and the
        // reason lives in Extism's error slot.
        let magnitude = rc.unsigned_abs();
        let message = if magnitude > MAX_HOST_STATUS as u64 {
            format!("host kv_set returned an unexpected capacity hint {magnitude}")
        } else {
            host_error_message()
                .unwrap_or_else(|| format!("host function returned status {magnitude}"))
        };
        Err(PluginError::Host {
            operation: "kv_set",
            message,
        })
    }

    fn http(&mut self, request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
        let host = request
            .url
            .split_once("://")
            .and_then(|(_, rest)| rest.split('/').next())
            .and_then(|authority| authority.split(':').next())
            .unwrap_or(request.url);
        self.require_http(host)?;
        let headers: serde_json::Map<String, Value> = request
            .headers
            .iter()
            .map(|(name, value)| (name.to_string(), Value::String(value.to_string())))
            .collect();
        // `body_base64` round-trips arbitrary bytes; `host_http_impl`
        // prefers it over the plain `body` field when both are present.
        let payload = serde_json::json!({
            "url": request.url,
            "method": request.method.as_str(),
            "headers": headers,
            "body_base64": STANDARD.encode(request.body),
        })
        .to_string();
        let response = self.host_call("http", host_http, &payload)?;
        let value: Value =
            serde_json::from_slice(&response).map_err(|error| PluginError::Host {
                operation: "http",
                message: format!("the host returned a malformed http response: {error}"),
            })?;
        let status = value
            .get("status")
            .and_then(Value::as_u64)
            .and_then(|status| u16::try_from(status).ok())
            .ok_or_else(|| PluginError::Host {
                operation: "http",
                message: "the host response has no `status` number".to_string(),
            })?;
        let headers = value
            .get("headers")
            .and_then(Value::as_object)
            .map(|object| {
                object
                    .iter()
                    .map(|(name, value)| {
                        (name.clone(), value.as_str().unwrap_or_default().to_string())
                    })
                    .collect()
            })
            .unwrap_or_default();
        let body = match value.get("body_base64").and_then(Value::as_str) {
            Some(encoded) => STANDARD
                .decode(encoded)
                .map_err(|error| PluginError::Host {
                    operation: "http",
                    message: format!("the host response body is not valid base64: {error}"),
                })?,
            None => Vec::new(),
        };
        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }

    fn secret(&mut self, name: &str) -> Result<Secret, PluginError> {
        self.require(&Capability::Secrets)?;
        let bytes = self.host_call("secret", host_secret, name)?;
        Ok(Secret::new(bytes))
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

/// First out-pair capacity the plugin asks for; when it is too small the
/// host answers with the exact size and the call retries.
const INITIAL_HOST_CAP: i64 = 4096;
/// Status codes are 1..=5; a larger negative magnitude is a capacity hint.
const MAX_HOST_STATUS: i64 = 5;

/// Ask the host whether `capability` is granted. The string must travel
/// through an extism [`Memory`] allocation because the host's
/// `read_guest_bytes` only accepts PDK allocations.
fn host_require_capability(capability: &str) -> Result<i64, PluginError> {
    let memory = Memory::from_bytes(capability.as_bytes()).map_err(|error| PluginError::Host {
        operation: "require",
        message: format!("allocating the capability string: {error}"),
    })?;
    let status = unsafe { host_require(memory.offset() as i64, memory.len() as i64) };
    memory.free();
    if status < 0 {
        clear_error_slot();
    }
    Ok(status)
}

/// Clear any stale failure message left in Extism's error slot by a host
/// call the plugin handled itself.
fn clear_error_slot() {
    unsafe { error_set(0) };
}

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
        let message = host_error_message()
            .unwrap_or_else(|| format!("host function returned status {magnitude}"));
        // The guest caught this failure and may continue; leaving the
        // message in Extism's error slot would make a later successful
        // plugin_call look like an error to the host.
        clear_error_slot();
        break Err(PluginError::Host { operation, message });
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
/// "secret `openai_api_key` was not found", not "status 1". The slot
/// belongs to Extism: read it, never free it.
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
