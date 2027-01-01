//! Extism entry points: the exported ABI and the host imports it uses.
//!
//! The ABI is documented in `plugin_sdk::wasm`. The host calls the five
//! `plugin_*` exports; the plugin calls `host_log` for lifecycle log lines
//! and `host_exec` for the network operations (`clone/fetch/pull/push`) that
//! still run the `git` executable through the host's execution manager. Local
//! repository operations run in-process through `gix`. The other import of
//! the ABI (`error_get`) reads back error messages from Extism's error slot.
//!
//! # Framing of `plugin_call`
//!
//! The host sends one JSON object as the Extism input:
//!
//! ```json
//! {"tool":"git.commit","input":{"message":"initial commit"}}
//! ```
//!
//! `input` may be omitted or `null` for a tool without arguments. The plugin
//! writes the tool's JSON result `{status, stdout, stderr}` as the Extism
//! output. A failed call sets the Extism error and returns the matching
//! [`Status`] code, so the host can tell a bad argument from a missing
//! capability.
//!
//! # Host imports
//!
//! The `host_*` functions are declared in the `extism:host/user` namespace
//! with the exact names from `plugin_sdk::wasm::IMPORTS`, so the host
//! registers them as Extism `HostFunction`s of that namespace and name.
//! `host_exec` is a pair-style call: the plugin passes a `(ptr, len)` for the
//! JSON request and an `(out, cap)` pair, and the host fills the pair with the
//! `(offset, length)` of a fresh allocation holding the result — or returns a
//! negative status, whose magnitude above 5 means "buffer too small, retry
//! with that capacity". When a host function fails it also writes its message
//! into Extism's error slot; `error_get` (from `extism:host/env`) reads it back
//! so the plugin can surface *why* it failed, such as "capability `process`
//! was not granted" or "command `git` was not found".
//!
//! # Exec defaults
//!
//! Every `host_exec` request (only `clone/fetch/pull/push`) names `git` as the
//! program, passes the already validated argument vector verbatim (no shell),
//! uses `/workspace` as `cwd` and sets `GIT_TERMINAL_PROMPT=0`,
//! `GIT_PAGER=cat`, `PAGER=cat` and `GIT_EDITOR=true` so git never waits for
//! an interactive terminal or pager. Network commands time out after ten
//! minutes; each output stream is capped at 256 KiB by the host.

use std::cell::RefCell;
use std::sync::OnceLock;

use extism_pdk::memory::internal::{memory_alloc, memory_bytes, memory_free, memory_length};
use extism_pdk::{FnResult, Memory, MemoryHandle, WithReturnCode, plugin_fn};
use kernel::Capability;
use plugin_sdk::{
    Context, ExecResult, HttpRequest, HttpResponse, LogLevel, Plugin, PluginError, wasm::Status,
};
use serde_json::{Value, json};

use crate::ToolGitPlugin;

#[link(wasm_import_module = "extism:host/user")]
unsafe extern "C" {
    /// Host log sink; returns `0` on success.
    fn host_log(level: u32, ptr: u32, len: u32) -> u32;
    /// Run one command from a JSON `ExecRequest`; pair-style.
    fn host_exec(req_ptr: i64, req_len: i64, out: i64, cap: i64) -> i64;
    /// Run one filesystem operation from a JSON object; pair-style.
    fn host_fs(req_ptr: i64, req_len: i64, out: i64, cap: i64) -> i64;
}

#[link(wasm_import_module = "extism:host/env")]
unsafe extern "C" {
    /// Offset of the message in Extism's error slot, `0` when empty.
    fn error_get() -> i64;
}

thread_local! {
    /// The instance the lifecycle exports share; `plugin_load` creates it.
    static PLUGIN: RefCell<Option<ToolGitPlugin<ExtismContext>>> = const { RefCell::new(None) };
}

/// The capabilities [`ToolGitPlugin`] declares, as the guest sees them.
///
/// The host performs the authoritative check; the guest keeps the same list
/// so [`Context::require`] fails early and with the same error.
fn capabilities() -> &'static [Capability] {
    static CAPABILITIES: OnceLock<Vec<Capability>> = OnceLock::new();
    CAPABILITIES
        .get_or_init(|| {
            vec![
                Capability::Log,
                Capability::Process,
                Capability::Fs(vec!["workspace".to_string()]),
            ]
        })
        .as_slice()
}

/// [`Context`] backed by the Extism host imports.
///
/// `log`, `exec` and `fs_request` are real imports; `kv_*`, `http`, `secret`
/// and `spawn` still enforce the capability guard first and then report that
/// the import is absent, so a host that granted more than the manifest asked
/// for gets a clear error instead of silent success.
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

    fn fs_request(&mut self, request: &[u8]) -> Result<Vec<u8>, PluginError> {
        self.require_fs("workspace")?;
        let payload = std::str::from_utf8(request).map_err(|error| {
            PluginError::invalid_input("fs", format!("fs request is not valid UTF-8: {error}"))
        })?;
        self.host_call("fs", host_fs, payload)
    }

    fn exec(
        &mut self,
        command: &str,
        args: &[&str],
        cwd: Option<&str>,
    ) -> Result<ExecResult, PluginError> {
        self.require(&Capability::Process)?;
        // Network operations can legitimately take longer than local ones.
        let subcommand = args.first().copied().unwrap_or_default();
        let network = matches!(subcommand, "clone" | "fetch" | "pull" | "push");
        let timeout_ms: u64 = if network { 600_000 } else { 120_000 };
        let request = json!({
            "command": command,
            "args": args,
            "cwd": cwd,
            "env": {
                "GIT_TERMINAL_PROMPT": "0",
                "GIT_PAGER": "cat",
                "PAGER": "cat",
                "GIT_EDITOR": "true",
            },
            "timeout_ms": timeout_ms,
            "max_output_bytes": 262_144u64,
        });
        let payload = request.to_string();
        let response = self.host_call("exec", host_exec, &payload)?;
        let value: Value =
            serde_json::from_slice(&response).map_err(|error| PluginError::Host {
                operation: "exec",
                message: format!("the host returned a malformed exec response: {error}"),
            })?;
        let status = value
            .get("status")
            .and_then(Value::as_i64)
            .and_then(|code| i32::try_from(code).ok())
            .ok_or_else(|| PluginError::Host {
                operation: "exec",
                message: "the host response has no `status` number".to_string(),
            })?;
        let stdout = value
            .get("stdout")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .as_bytes()
            .to_vec();
        let stderr = value
            .get("stderr")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .as_bytes()
            .to_vec();
        Ok(ExecResult {
            status,
            stdout,
            stderr,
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
        message: "tool-git does not import this host function".to_string(),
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
    /// The input lives in an Extism allocation for the duration of the call;
    /// the result comes back through the `(out, cap)` pair, with a negative
    /// magnitude above [`MAX_HOST_STATUS`] meaning "grow the buffer to this
    /// capacity and retry".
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
/// plugin can surface *why* it failed instead of a bare status code.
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
    f: impl FnOnce(&mut ToolGitPlugin<ExtismContext>) -> Result<T, PluginError>,
) -> Result<T, PluginError> {
    PLUGIN.with(|cell| {
        let mut slot = cell.borrow_mut();
        let plugin = slot.as_mut().ok_or_else(|| PluginError::Internal {
            message: "tool-git was called before plugin_load".to_string(),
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
        &ToolGitPlugin::<ExtismContext>::manifest(),
    )?)
}

/// Create the instance and run its load hook.
#[plugin_fn]
pub fn plugin_load() -> FnResult<()> {
    let mut plugin = ToolGitPlugin::new(ExtismContext);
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
