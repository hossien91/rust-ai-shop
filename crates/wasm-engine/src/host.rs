//! The fifteen `extism:host/user` host functions.
//!
//! These port the host side of the plugin ABI that used to live in
//! `crates/host/src/runtime.rs` on top of extism's `CurrentPlugin`. The
//! behaviour, capability gates and error messages are kept identical: every
//! host function checks the sandbox grants before touching the outside world
//! and reports refusal through the kernel error slot as `-Status` (see
//! [`crate::abi`]).
//!
//! Memory conventions:
//!
//! * Request inputs are read from the **kernel** memory of the `(ptr, len)`
//!   pair the guest passes, after validating that the range is a live
//!   allocation reported by the kernel's `length` function.
//! * Results are written into a fresh kernel allocation and described to the
//!   guest through a 16-byte `(offset: u64 LE, length: u64 LE)` out pair.
//! * When the guest's output buffer is too small the out pair is set to
//!   `(0, needed)` and the return value is `-needed`; lengths above 5 are
//!   capacities, never status codes.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use kernel::Capability;
use plugin_sdk::{HttpMethod, HttpRequest, LogLevel, PluginError};
use sha2::{Digest, Sha256};
use wasmtime::{Caller, Engine, FuncType, Linker, Val, ValType};

use crate::abi::{
    HOST_NAMESPACE, STATUS_APPROVAL_DENIED, STATUS_ERROR, STATUS_INVALID_INPUT, STATUS_OK,
    STATUS_PERMISSION_DENIED, STATUS_UNSUPPORTED_TOOL,
};
use crate::engine::HostState;
use crate::kernel::Kernel;

/// Register every `extism:host/user` function on `linker`.
pub(crate) fn register(linker: &mut Linker<HostState>, engine: &Engine) -> wasmtime::Result<()> {
    let log_params = [ValType::I32, ValType::I32, ValType::I32];
    let log_ty = FuncType::new(engine, log_params, [ValType::I32]);
    linker.func_new(
        HOST_NAMESPACE,
        "host_log",
        log_ty,
        move |mut caller, args, results| {
            results[0] = Val::I32(host_log_impl(&mut caller, args));
            Ok(())
        },
    )?;

    let call_params = [ValType::I64, ValType::I64, ValType::I64, ValType::I64];
    let result = [ValType::I64];

    add(
        linker,
        engine,
        "host_kv_get",
        &call_params,
        &result,
        host_kv_get_impl,
    )?;
    add(
        linker,
        engine,
        "host_kv_set",
        &call_params,
        &result,
        host_kv_set_impl,
    )?;
    add(
        linker,
        engine,
        "host_storage",
        &call_params,
        &result,
        host_storage_impl,
    )?;
    add(
        linker,
        engine,
        "host_http",
        &call_params,
        &result,
        host_http_impl,
    )?;
    add(
        linker,
        engine,
        "host_fs",
        &call_params,
        &result,
        host_fs_impl,
    )?;
    add(
        linker,
        engine,
        "host_exec",
        &call_params,
        &result,
        host_exec_impl,
    )?;
    add(
        linker,
        engine,
        "host_log_read",
        &call_params,
        &result,
        host_log_read_impl,
    )?;
    add(
        linker,
        engine,
        "host_ui",
        &call_params,
        &result,
        host_ui_impl,
    )?;
    add(
        linker,
        engine,
        "host_system",
        &call_params,
        &result,
        host_system_impl,
    )?;
    add(
        linker,
        engine,
        "host_secret",
        &call_params,
        &result,
        host_secret_impl,
    )?;
    add(
        linker,
        engine,
        "host_spawn",
        &call_params,
        &result,
        host_spawn_impl,
    )?;
    add(
        linker,
        engine,
        "host_list_services",
        &call_params,
        &result,
        host_list_services_impl,
    )?;
    add(
        linker,
        engine,
        "host_call_service",
        &call_params,
        &result,
        host_call_service_impl,
    )?;

    let require_params = [ValType::I64, ValType::I64];
    add(
        linker,
        engine,
        "host_require",
        &require_params,
        &result,
        host_require_impl,
    )?;
    Ok(())
}

fn add(
    linker: &mut Linker<HostState>,
    engine: &Engine,
    name: &'static str,
    params: &[ValType],
    results: &[ValType],
    handler: fn(&mut Caller<'_, HostState>, &[Val]) -> i64,
) -> wasmtime::Result<()> {
    let ty = FuncType::new(engine, params.iter().copied(), results.iter().copied());
    linker.func_new(HOST_NAMESPACE, name, ty, move |mut caller, args, out| {
        out[0] = Val::I64(handler(&mut caller, args));
        Ok(())
    })?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn arg_i64(args: &[Val], index: usize) -> i64 {
    args.get(index).map(val_i64).unwrap_or(0)
}

fn arg_i32(args: &[Val], index: usize) -> i32 {
    args.get(index).map(val_i32).unwrap_or(0)
}

fn val_i64(value: &Val) -> i64 {
    value
        .i64()
        .or_else(|| value.i32().map(i64::from))
        .unwrap_or(0)
}

fn val_i32(value: &Val) -> i32 {
    value
        .i32()
        .or_else(|| value.i64().map(|value| value as i32))
        .unwrap_or(0)
}

fn level_from_code(code: i32) -> Option<LogLevel> {
    match code {
        0 => Some(LogLevel::Trace),
        1 => Some(LogLevel::Debug),
        2 => Some(LogLevel::Info),
        3 => Some(LogLevel::Warn),
        4 => Some(LogLevel::Error),
        _ => None,
    }
}

fn status_code(error: &PluginError) -> i32 {
    match error {
        PluginError::PermissionDenied { .. } => STATUS_PERMISSION_DENIED,
        PluginError::UnsupportedTool { .. } => STATUS_UNSUPPORTED_TOOL,
        PluginError::InvalidInput { .. } => STATUS_INVALID_INPUT,
        PluginError::ApprovalDenied { .. } => STATUS_APPROVAL_DENIED,
        _ => STATUS_ERROR,
    }
}

/// What a failure puts into the guest's error slot.
///
/// A [`PluginError::Host`] already reads "host function `op` failed: …",
/// and the guest wraps whatever it reads back into its own typed error
/// under the operation it called — carrying the inner message keeps the
/// prefix from appearing twice on the way out to the CLI.
fn error_slot_message(error: &PluginError) -> String {
    match error {
        PluginError::Host { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

fn granted(capabilities: &[Capability], needed: &Capability) -> bool {
    // Android has no sidecar/process escape hatch: even a manifest that asks
    // for `process` must be refused by the exec, spawn and require imports.
    if cfg!(target_os = "android") && matches!(needed, Capability::Process) {
        return false;
    }
    capabilities
        .iter()
        .any(|held| plugin_sdk::allows(held, needed))
}

fn kernel_of(caller: &Caller<'_, HostState>) -> Option<Kernel> {
    caller.data().kernel.clone()
}

/// Set the guest-visible error message and return the positive status code.
fn fail(caller: &mut Caller<'_, HostState>, kernel: &Kernel, code: i32, message: &str) -> i32 {
    // The error slot is best-effort; the status code still reaches the
    // guest through the return value.
    let _ = set_error(caller, kernel, message);
    code
}

/// Like [`fail`] for the negative-return imports: `-Status`.
fn fail_neg(caller: &mut Caller<'_, HostState>, kernel: &Kernel, code: i32, message: &str) -> i64 {
    -(fail(caller, kernel, code, message) as i64)
}

fn fail_plugin_error(
    caller: &mut Caller<'_, HostState>,
    kernel: &Kernel,
    error: &PluginError,
) -> i64 {
    fail_neg(
        caller,
        kernel,
        status_code(error),
        &error_slot_message(error),
    )
}

/// Read a guest `(ptr, len)` buffer, verifying that it describes an extism
/// allocation (the PDK `Memory` contract) so a rogue guest cannot make the
/// host read arbitrary offsets of kernel memory.
fn read_guest_bytes(
    caller: &mut Caller<'_, HostState>,
    kernel: &Kernel,
    ptr: u64,
    len: u64,
) -> Result<Vec<u8>, String> {
    if len == 0 {
        return Ok(Vec::new());
    }
    if ptr == 0 {
        return Err("null guest pointer with a non-zero length".to_string());
    }
    let block_len = kernel
        .length
        .call(&mut *caller, ptr as i64)
        .map_err(|error| error.to_string())?;
    let block_len = u64::try_from(block_len).unwrap_or(0);
    if block_len == 0 {
        return Err(format!("invalid guest memory pointer {ptr}"));
    }
    if len > block_len {
        return Err(format!(
            "guest buffer length {len} exceeds the allocation of {block_len} bytes at {ptr}"
        ));
    }
    read_kernel_memory(caller, kernel, ptr, len)
}

fn read_guest_text(
    caller: &mut Caller<'_, HostState>,
    kernel: &Kernel,
    ptr: u64,
    len: u64,
) -> Result<String, String> {
    let bytes = read_guest_bytes(caller, kernel, ptr, len)?;
    String::from_utf8(bytes).map_err(|error| format!("guest text is not valid UTF-8: {error}"))
}

fn read_kernel_memory(
    caller: &Caller<'_, HostState>,
    kernel: &Kernel,
    offset: u64,
    len: u64,
) -> Result<Vec<u8>, String> {
    let start =
        usize::try_from(offset).map_err(|_| format!("invalid guest memory pointer {offset}"))?;
    let length =
        usize::try_from(len).map_err(|_| format!("guest buffer length {len} is too large"))?;
    let data = kernel.memory.data(&*caller);
    let end = start
        .checked_add(length)
        .ok_or_else(|| "guest buffer overflows memory".to_string())?;
    if end > data.len() {
        return Err(format!(
            "guest buffer at {offset} of {len} bytes is outside memory"
        ));
    }
    Ok(data[start..end].to_vec())
}

fn write_kernel_memory(
    caller: &mut Caller<'_, HostState>,
    kernel: &Kernel,
    offset: u64,
    bytes: &[u8],
) -> Result<(), String> {
    let start =
        usize::try_from(offset).map_err(|_| format!("invalid guest memory pointer {offset}"))?;
    let data = kernel.memory.data_mut(&mut *caller);
    let end = start
        .checked_add(bytes.len())
        .ok_or_else(|| "guest buffer overflows memory".to_string())?;
    let slot = data.get_mut(start..end).ok_or_else(|| {
        format!(
            "guest buffer at {offset} of {} bytes is outside memory",
            bytes.len()
        )
    })?;
    slot.copy_from_slice(bytes);
    Ok(())
}

fn set_error(
    caller: &mut Caller<'_, HostState>,
    kernel: &Kernel,
    message: &str,
) -> Result<(), String> {
    if message.is_empty() {
        kernel
            .error_set
            .call(&mut *caller, 0)
            .map_err(|error| error.to_string())?;
        return Ok(());
    }
    let length =
        i64::try_from(message.len()).map_err(|_| "error message is too long".to_string())?;
    let offset = kernel
        .alloc
        .call(&mut *caller, length)
        .map_err(|error| error.to_string())?;
    if offset == 0 {
        return Err("guest is out of memory".to_string());
    }
    write_kernel_memory(caller, kernel, offset as u64, message.as_bytes())?;
    kernel
        .error_set
        .call(&mut *caller, offset)
        .map_err(|error| error.to_string())?;
    Ok(())
}

/// Write the 16-byte `(offset: u64 LE, length: u64 LE)` pair at `out_ptr`.
fn write_out_pair(
    caller: &mut Caller<'_, HostState>,
    kernel: &Kernel,
    out_ptr: u64,
    offset: u64,
    length: u64,
) -> Result<(), String> {
    if out_ptr == 0 {
        return Err("null guest out pointer".to_string());
    }
    let mut pair = [0u8; 16];
    pair[..8].copy_from_slice(&offset.to_le_bytes());
    pair[8..].copy_from_slice(&length.to_le_bytes());
    write_kernel_memory(caller, kernel, out_ptr, &pair)
        .map_err(|error| format!("invalid guest out pointer {out_ptr}: {error}"))
}

/// Write `payload` into a fresh kernel allocation and describe it through
/// the out pair at `out_ptr`.
///
/// Returns the number of bytes written (`>= 0`). When `cap` is too small,
/// writes `(0, needed)` and returns `-needed` so the guest can grow its
/// buffer and retry; magnitudes above 5 are therefore capacities, not
/// status codes.
fn write_guest_result(
    caller: &mut Caller<'_, HostState>,
    kernel: &Kernel,
    out_ptr: u64,
    cap: u64,
    payload: &[u8],
) -> Result<i64, String> {
    let needed = payload.len() as u64;
    if needed > cap {
        write_out_pair(caller, kernel, out_ptr, 0, needed)?;
        return Ok(-(needed as i64));
    }
    if payload.is_empty() {
        write_out_pair(caller, kernel, out_ptr, 0, 0)?;
        return Ok(0);
    }
    let length = i64::try_from(needed).map_err(|_| "guest result is too large".to_string())?;
    let offset = kernel
        .alloc
        .call(&mut *caller, length)
        .map_err(|error| error.to_string())?;
    if offset == 0 {
        return Err("guest is out of memory".to_string());
    }
    write_kernel_memory(caller, kernel, offset as u64, payload)?;
    write_out_pair(caller, kernel, out_ptr, offset as u64, needed)?;
    Ok(needed as i64)
}

/// Host extracted from an absolute URL (`scheme://host[:port]/...`).
fn url_host(url: &str) -> Option<String> {
    let authority = url.split("://").nth(1)?;
    let authority = authority
        .split(['/', '?', '#'])
        .next()
        .filter(|authority| !authority.is_empty())?;
    let host = authority
        .rsplit('@')
        .next()?
        .split(':')
        .next()
        .filter(|host| !host.is_empty())?;
    Some(host.to_ascii_lowercase())
}

fn http_method(text: &str) -> Option<HttpMethod> {
    match text.to_ascii_uppercase().as_str() {
        "GET" => Some(HttpMethod::Get),
        "POST" => Some(HttpMethod::Post),
        "PUT" => Some(HttpMethod::Put),
        "PATCH" => Some(HttpMethod::Patch),
        "DELETE" => Some(HttpMethod::Delete),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// host_log
// ---------------------------------------------------------------------------

fn host_log_impl(caller: &mut Caller<'_, HostState>, args: &[Val]) -> i32 {
    let level_code = arg_i32(args, 0);
    let ptr = arg_i64(args, 1) as u64;
    let len = arg_i64(args, 2) as u64;
    let Some(kernel) = kernel_of(caller) else {
        return STATUS_ERROR;
    };
    let capabilities = caller.data().capabilities.clone();
    let services = caller.data().services.clone();
    if !granted(&capabilities, &Capability::Log) {
        return fail(
            caller,
            &kernel,
            STATUS_PERMISSION_DENIED,
            "capability `log` was not granted",
        );
    }
    let Some(level) = level_from_code(level_code) else {
        return fail(caller, &kernel, STATUS_INVALID_INPUT, "invalid log level");
    };
    let message = match read_guest_text(caller, &kernel, ptr, len) {
        Ok(message) => message,
        Err(error) => return fail(caller, &kernel, STATUS_ERROR, &error),
    };
    match services.log(level, &message) {
        Ok(()) => STATUS_OK,
        Err(error) => fail(
            caller,
            &kernel,
            status_code(&error),
            &error_slot_message(&error),
        ),
    }
}

// ---------------------------------------------------------------------------
// host_kv_get / host_kv_set
// ---------------------------------------------------------------------------

fn host_kv_get_impl(caller: &mut Caller<'_, HostState>, args: &[Val]) -> i64 {
    let key_ptr = arg_i64(args, 0) as u64;
    let key_len = arg_i64(args, 1) as u64;
    let out_ptr = arg_i64(args, 2) as u64;
    let cap = arg_i64(args, 3) as u64;
    let Some(kernel) = kernel_of(caller) else {
        return -1;
    };
    let services = caller.data().services.clone();
    let capabilities = caller.data().capabilities.clone();
    if !granted(&capabilities, &Capability::Kv) {
        return fail_neg(
            caller,
            &kernel,
            STATUS_PERMISSION_DENIED,
            "capability `kv` was not granted",
        );
    }
    let key = match read_guest_text(caller, &kernel, key_ptr, key_len) {
        Ok(key) => key,
        Err(error) => return fail_neg(caller, &kernel, STATUS_INVALID_INPUT, &error),
    };
    match services.kv_get(&key) {
        Ok(Some(value)) => match write_guest_result(caller, &kernel, out_ptr, cap, &value) {
            Ok(written) => written,
            Err(error) => fail_neg(caller, &kernel, STATUS_ERROR, &error),
        },
        Ok(None) => match write_guest_result(caller, &kernel, out_ptr, cap, &[]) {
            Ok(_) => 0,
            Err(error) => fail_neg(caller, &kernel, STATUS_ERROR, &error),
        },
        Err(error) => fail_plugin_error(caller, &kernel, &error),
    }
}

fn host_kv_set_impl(caller: &mut Caller<'_, HostState>, args: &[Val]) -> i64 {
    let key_ptr = arg_i64(args, 0) as u64;
    let key_len = arg_i64(args, 1) as u64;
    let val_ptr = arg_i64(args, 2) as u64;
    let val_len = arg_i64(args, 3) as u64;
    let Some(kernel) = kernel_of(caller) else {
        return -1;
    };
    let services = caller.data().services.clone();
    let capabilities = caller.data().capabilities.clone();
    if !granted(&capabilities, &Capability::Kv) {
        return fail_neg(
            caller,
            &kernel,
            STATUS_PERMISSION_DENIED,
            "capability `kv` was not granted",
        );
    }
    let key = match read_guest_text(caller, &kernel, key_ptr, key_len) {
        Ok(key) => key,
        Err(error) => return fail_neg(caller, &kernel, STATUS_INVALID_INPUT, &error),
    };
    let value = match read_guest_bytes(caller, &kernel, val_ptr, val_len) {
        Ok(value) => value,
        Err(error) => return fail_neg(caller, &kernel, STATUS_INVALID_INPUT, &error),
    };
    match services.kv_set(&key, &value) {
        Ok(()) => 0,
        Err(error) => fail_plugin_error(caller, &kernel, &error),
    }
}

// ---------------------------------------------------------------------------
// host_storage
// ---------------------------------------------------------------------------

/// Parameterised durable-storage import for plugins:
/// `{"op":"get"|"put"|"list"|"delete", "key"?, "value"?, "prefix"?}`.
///
/// Accepts either the `storage` or the legacy `kv` grant (see
/// [`plugin_sdk::allows`]). `op` aliases `set` → `put` and `del`/`remove` →
/// `delete`; the JSON reply mirrors the native `storage.*` tools.
fn host_storage_impl(caller: &mut Caller<'_, HostState>, args: &[Val]) -> i64 {
    let req_ptr = arg_i64(args, 0) as u64;
    let req_len = arg_i64(args, 1) as u64;
    let out_ptr = arg_i64(args, 2) as u64;
    let cap = arg_i64(args, 3) as u64;
    let Some(kernel) = kernel_of(caller) else {
        return -1;
    };
    let services = caller.data().services.clone();
    let capabilities = caller.data().capabilities.clone();
    if !granted(&capabilities, &Capability::Storage) {
        return fail_neg(
            caller,
            &kernel,
            STATUS_PERMISSION_DENIED,
            "capability `storage` was not granted",
        );
    }
    let bytes = match read_guest_bytes(caller, &kernel, req_ptr, req_len) {
        Ok(bytes) => bytes,
        Err(error) => return fail_neg(caller, &kernel, STATUS_INVALID_INPUT, &error),
    };
    let request: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return fail_neg(
                caller,
                &kernel,
                STATUS_INVALID_INPUT,
                &format!("expected a JSON storage request: {error}"),
            );
        }
    };
    let Some(op) = request
        .get("op")
        .or_else(|| request.get("action"))
        .and_then(serde_json::Value::as_str)
    else {
        return fail_neg(
            caller,
            &kernel,
            STATUS_INVALID_INPUT,
            "storage request needs an `op` string",
        );
    };
    let string_field = |name: &str| -> Result<String, String> {
        request
            .get(name)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("storage `{op}` request needs a string `{name}`"))
    };
    let reply: Result<serde_json::Value, PluginError> = match op {
        "get" => {
            let key = match string_field("key") {
                Ok(key) => key,
                Err(error) => return fail_neg(caller, &kernel, STATUS_INVALID_INPUT, &error),
            };
            services.kv_get(&key).map(|value| match value {
                Some(bytes) => {
                    let value = String::from_utf8(bytes).unwrap_or_else(|error| {
                        String::from_utf8_lossy(error.as_bytes()).into_owned()
                    });
                    serde_json::json!({ "found": true, "key": key, "value": value })
                }
                None => serde_json::json!({ "found": false, "key": key, "value": null }),
            })
        }
        "put" | "set" => {
            let key = match string_field("key") {
                Ok(key) => key,
                Err(error) => return fail_neg(caller, &kernel, STATUS_INVALID_INPUT, &error),
            };
            let value = match string_field("value") {
                Ok(value) => value,
                Err(error) => return fail_neg(caller, &kernel, STATUS_INVALID_INPUT, &error),
            };
            services
                .kv_set(&key, value.as_bytes())
                .map(|()| serde_json::json!({ "ok": true, "key": key }))
        }
        "delete" | "del" | "remove" => {
            let key = match string_field("key") {
                Ok(key) => key,
                Err(error) => return fail_neg(caller, &kernel, STATUS_INVALID_INPUT, &error),
            };
            match services.kv_get(&key) {
                Ok(existed) => services
                    .kv_delete(&key)
                    .map(|()| serde_json::json!({ "key": key, "deleted": existed.is_some() })),
                Err(error) => Err(error),
            }
        }
        "list" => {
            let prefix = request
                .get("prefix")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            services.kv_list(&prefix).and_then(|entries| {
                let mut values = Vec::with_capacity(entries.len());
                for (key, value) in entries {
                    let value = String::from_utf8(value).map_err(|error| PluginError::Host {
                        operation: "storage",
                        message: format!("stored value for `{key}` is not UTF-8: {error}"),
                    })?;
                    values.push(serde_json::json!({ "key": key, "value": value }));
                }
                Ok(serde_json::json!({
                    "prefix": prefix,
                    "count": values.len(),
                    "entries": values,
                }))
            })
        }
        other => {
            return fail_neg(
                caller,
                &kernel,
                STATUS_INVALID_INPUT,
                &format!("unknown storage operation `{other}`"),
            );
        }
    };
    let reply = match reply {
        Ok(reply) => reply,
        Err(error) => return fail_plugin_error(caller, &kernel, &error),
    };
    let payload = match serde_json::to_vec(&reply) {
        Ok(payload) => payload,
        Err(error) => {
            return fail_neg(
                caller,
                &kernel,
                STATUS_ERROR,
                &format!("encoding storage reply: {error}"),
            );
        }
    };
    match write_guest_result(caller, &kernel, out_ptr, cap, &payload) {
        Ok(written) => written,
        Err(error) => fail_neg(caller, &kernel, STATUS_ERROR, &error),
    }
}

// ---------------------------------------------------------------------------
// host_http
// ---------------------------------------------------------------------------

fn host_http_impl(caller: &mut Caller<'_, HostState>, args: &[Val]) -> i64 {
    let req_ptr = arg_i64(args, 0) as u64;
    let req_len = arg_i64(args, 1) as u64;
    let out_ptr = arg_i64(args, 2) as u64;
    let cap = arg_i64(args, 3) as u64;
    let Some(kernel) = kernel_of(caller) else {
        return -1;
    };
    let services = caller.data().services.clone();
    let capabilities = caller.data().capabilities.clone();
    let bytes = match read_guest_bytes(caller, &kernel, req_ptr, req_len) {
        Ok(bytes) => bytes,
        Err(error) => return fail_neg(caller, &kernel, STATUS_INVALID_INPUT, &error),
    };
    let request_json: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return fail_neg(
                caller,
                &kernel,
                STATUS_INVALID_INPUT,
                &format!("expected a JSON http request: {error}"),
            );
        }
    };
    let Some(url) = request_json.get("url").and_then(serde_json::Value::as_str) else {
        return fail_neg(
            caller,
            &kernel,
            STATUS_INVALID_INPUT,
            "http request needs a `url` string",
        );
    };
    let url = url.to_string();
    let method_text = request_json
        .get("method")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("GET");
    let Some(method) = http_method(method_text) else {
        return fail_neg(
            caller,
            &kernel,
            STATUS_INVALID_INPUT,
            &format!("unknown http method `{method_text}`"),
        );
    };
    let mut headers_owned: Vec<(String, String)> = Vec::new();
    if let Some(headers) = request_json.get("headers") {
        let Some(object) = headers.as_object() else {
            return fail_neg(
                caller,
                &kernel,
                STATUS_INVALID_INPUT,
                "`headers` must be a JSON object",
            );
        };
        for (name, value) in object {
            let Some(value) = value.as_str() else {
                return fail_neg(
                    caller,
                    &kernel,
                    STATUS_INVALID_INPUT,
                    &format!("header `{name}` must be a string"),
                );
            };
            headers_owned.push((name.clone(), value.to_string()));
        }
    }
    // `body_base64` wins over the UTF-8 `body` when both are present.
    let body: Vec<u8> = if let Some(encoded) = request_json
        .get("body_base64")
        .and_then(serde_json::Value::as_str)
    {
        match STANDARD.decode(encoded) {
            Ok(body) => body,
            Err(error) => {
                return fail_neg(
                    caller,
                    &kernel,
                    STATUS_INVALID_INPUT,
                    &format!("`body_base64` is not valid base64: {error}"),
                );
            }
        }
    } else {
        request_json
            .get("body")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .as_bytes()
            .to_vec()
    };
    let Some(host) = url_host(&url) else {
        return fail_neg(
            caller,
            &kernel,
            STATUS_INVALID_INPUT,
            &format!("`url` is not an absolute URL: {url}"),
        );
    };
    if !capabilities
        .iter()
        .any(|held| plugin_sdk::allows_http(held, &host))
    {
        return fail_neg(
            caller,
            &kernel,
            STATUS_PERMISSION_DENIED,
            &format!("capability `http:{host}` was not granted"),
        );
    }
    let header_refs: Vec<(&str, &str)> = headers_owned
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let request = HttpRequest {
        method,
        url: &url,
        headers: &header_refs,
        body: &body,
    };
    match services.http(request) {
        Ok(response) => {
            let headers: serde_json::Map<String, serde_json::Value> = response
                .headers
                .iter()
                .map(|(name, value)| (name.clone(), serde_json::Value::String(value.clone())))
                .collect();
            let payload = serde_json::json!({
                "status": response.status,
                "headers": headers,
                "body_base64": STANDARD.encode(&response.body),
            })
            .to_string();
            match write_guest_result(caller, &kernel, out_ptr, cap, payload.as_bytes()) {
                Ok(written) => written,
                Err(error) => fail_neg(caller, &kernel, STATUS_ERROR, &error),
            }
        }
        Err(error) => fail_plugin_error(caller, &kernel, &error),
    }
}

// ---------------------------------------------------------------------------
// host_fs
// ---------------------------------------------------------------------------

fn host_fs_impl(caller: &mut Caller<'_, HostState>, args: &[Val]) -> i64 {
    let req_ptr = arg_i64(args, 0) as u64;
    let req_len = arg_i64(args, 1) as u64;
    let out_ptr = arg_i64(args, 2) as u64;
    let cap = arg_i64(args, 3) as u64;
    let Some(kernel) = kernel_of(caller) else {
        return -1;
    };
    let bytes = match read_guest_bytes(caller, &kernel, req_ptr, req_len) {
        Ok(bytes) => bytes,
        Err(error) => return fail_neg(caller, &kernel, STATUS_INVALID_INPUT, &error),
    };
    let capabilities = caller.data().capabilities.clone();
    let services = caller.data().services.clone();
    match services.fs_request(&bytes, capabilities.as_slice()) {
        Ok(payload) => match write_guest_result(caller, &kernel, out_ptr, cap, &payload) {
            Ok(written) => written,
            Err(error) => fail_neg(caller, &kernel, STATUS_ERROR, &error),
        },
        Err(error) => fail_plugin_error(caller, &kernel, &error),
    }
}

// ---------------------------------------------------------------------------
// host_exec
// ---------------------------------------------------------------------------

fn host_exec_impl(caller: &mut Caller<'_, HostState>, args: &[Val]) -> i64 {
    let req_ptr = arg_i64(args, 0) as u64;
    let req_len = arg_i64(args, 1) as u64;
    let out_ptr = arg_i64(args, 2) as u64;
    let cap = arg_i64(args, 3) as u64;
    let Some(kernel) = kernel_of(caller) else {
        return -1;
    };
    let capabilities = caller.data().capabilities.clone();
    let bytes = match read_guest_bytes(caller, &kernel, req_ptr, req_len) {
        Ok(bytes) => bytes,
        Err(error) => return fail_neg(caller, &kernel, STATUS_INVALID_INPUT, &error),
    };
    let request_json: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return fail_neg(
                caller,
                &kernel,
                STATUS_INVALID_INPUT,
                &format!("expected a JSON exec request: {error}"),
            );
        }
    };
    let Some(command) = request_json
        .get("command")
        .and_then(serde_json::Value::as_str)
    else {
        return fail_neg(
            caller,
            &kernel,
            STATUS_INVALID_INPUT,
            "exec request needs a `command` string",
        );
    };
    let command = command.to_string();
    let args_vec: Vec<String> = request_json
        .get("args")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let cwd = request_json
        .get("cwd")
        .and_then(serde_json::Value::as_str)
        .map(String::from);
    // `Process` capability check: exec needs `process` capability.
    if !granted(&capabilities, &Capability::Process) {
        return fail_neg(
            caller,
            &kernel,
            STATUS_PERMISSION_DENIED,
            "capability `process` was not granted",
        );
    }
    // Execute the command.
    let mut cmd = std::process::Command::new(&command);
    cmd.args(&args_vec);
    if let Some(ref work_dir) = cwd {
        cmd.current_dir(work_dir);
    }
    let output = match cmd.output() {
        Ok(out) => out,
        Err(error) => {
            return fail_neg(
                caller,
                &kernel,
                STATUS_ERROR,
                &format!("exec failed: {error}"),
            );
        }
    };
    let result = serde_json::json!({
        "status": output.status.code().unwrap_or(-1),
        "stdout": String::from_utf8_lossy(&output.stdout),
        "stderr": String::from_utf8_lossy(&output.stderr),
    })
    .to_string();
    match write_guest_result(caller, &kernel, out_ptr, cap, result.as_bytes()) {
        Ok(_written) => result.len() as i64,
        Err(error) => fail_neg(caller, &kernel, STATUS_ERROR, &error),
    }
}

// ---------------------------------------------------------------------------
// host_log_read
// ---------------------------------------------------------------------------

fn host_log_read_impl(caller: &mut Caller<'_, HostState>, args: &[Val]) -> i64 {
    let req_ptr = arg_i64(args, 0) as u64;
    let req_len = arg_i64(args, 1) as u64;
    let out_ptr = arg_i64(args, 2) as u64;
    let cap = arg_i64(args, 3) as u64;
    let Some(kernel) = kernel_of(caller) else {
        return -1;
    };
    let services = caller.data().services.clone();
    let capabilities = caller.data().capabilities.clone();
    let bytes = match read_guest_bytes(caller, &kernel, req_ptr, req_len) {
        Ok(bytes) => bytes,
        Err(error) => return fail_neg(caller, &kernel, STATUS_INVALID_INPUT, &error),
    };
    let request_json: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return fail_neg(
                caller,
                &kernel,
                STATUS_INVALID_INPUT,
                &format!("expected a JSON log_read request: {error}"),
            );
        }
    };
    let limit = request_json
        .get("limit")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(100) as usize;
    // `Log` capability check: reading logs needs `log` capability.
    if !capabilities
        .iter()
        .any(|held| plugin_sdk::allows(held, &Capability::Log))
    {
        return fail_neg(
            caller,
            &kernel,
            STATUS_PERMISSION_DENIED,
            "capability `log` was not granted",
        );
    }
    // Read logs from the host's log store.
    let entries = services.log_read(limit);
    let result = serde_json::json!({
        "entries": entries.iter().map(|e| serde_json::json!({
            "level": e.level.as_str(),
            "message": e.message,
            "timestamp": e.timestamp,
        })).collect::<Vec<_>>(),
    })
    .to_string();
    match write_guest_result(caller, &kernel, out_ptr, cap, result.as_bytes()) {
        Ok(_written) => result.len() as i64,
        Err(error) => fail_neg(caller, &kernel, STATUS_ERROR, &error),
    }
}

// ---------------------------------------------------------------------------
// host_list_services
// ---------------------------------------------------------------------------

/// `host_list_services`: the service roles the bridge publishes right now.
///
/// Discovery for an orchestrator (`agent`): answers
/// `{"services":["model","store",...]}` so the guest can build its own
/// tool catalog (`<service>.tools.list` through `call_service`) instead of
/// the host pushing one in. Read-only, so no capability — the same rule
/// `host_system` follows.
fn host_list_services_impl(caller: &mut Caller<'_, HostState>, args: &[Val]) -> i64 {
    // args[0..2] are the ABI request (ptr/len, ignored: the list takes no
    // input) plus the out pair.
    let out_ptr = arg_i64(args, 2) as u64;
    let cap = arg_i64(args, 3) as u64;
    let Some(kernel) = kernel_of(caller) else {
        return -1;
    };
    let services = caller.data().services.clone();
    let result = serde_json::json!({ "services": services.list_services() }).to_string();
    match write_guest_result(caller, &kernel, out_ptr, cap, result.as_bytes()) {
        Ok(_written) => result.len() as i64,
        Err(error) => fail_neg(caller, &kernel, STATUS_ERROR, &error),
    }
}

// ---------------------------------------------------------------------------
// host_ui
// ---------------------------------------------------------------------------

/// `host_ui`: run one UI store operation for the `ui` plugin.
///
/// Request JSON: `{"op":"list"|"read"|"write"|"apply"|"rollback"|"status"|
/// "reload","input":{...}}`. The `ui` capability is checked before the store
/// is touched; the store itself confines every path to `<filesDir>/ui`.
fn host_ui_impl(caller: &mut Caller<'_, HostState>, args: &[Val]) -> i64 {
    let req_ptr = arg_i64(args, 0) as u64;
    let req_len = arg_i64(args, 1) as u64;
    let out_ptr = arg_i64(args, 2) as u64;
    let cap = arg_i64(args, 3) as u64;
    let Some(kernel) = kernel_of(caller) else {
        return -1;
    };
    let services = caller.data().services.clone();
    let capabilities = caller.data().capabilities.clone();
    let bytes = match read_guest_bytes(caller, &kernel, req_ptr, req_len) {
        Ok(bytes) => bytes,
        Err(error) => return fail_neg(caller, &kernel, STATUS_INVALID_INPUT, &error),
    };
    let request_json: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return fail_neg(
                caller,
                &kernel,
                STATUS_INVALID_INPUT,
                &format!("expected a JSON ui request: {error}"),
            );
        }
    };
    if !capabilities
        .iter()
        .any(|held| plugin_sdk::allows(held, &Capability::Ui))
    {
        return fail_neg(
            caller,
            &kernel,
            STATUS_PERMISSION_DENIED,
            "capability `ui` was not granted",
        );
    }
    let Some(operation) = request_json.get("op").and_then(serde_json::Value::as_str) else {
        return fail_neg(
            caller,
            &kernel,
            STATUS_INVALID_INPUT,
            "ui request needs an `op` string",
        );
    };
    let input = request_json
        .get("input")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let input_bytes = serde_json::to_vec(&input).unwrap_or_else(|_| b"{}".to_vec());
    let result = match services.ui_op(operation, &input_bytes) {
        Ok(result) => result,
        Err(error) => {
            let status = match &error {
                PluginError::InvalidInput { .. } | PluginError::UnsupportedTool { .. } => {
                    STATUS_INVALID_INPUT
                }
                _ => STATUS_ERROR,
            };
            return fail_neg(caller, &kernel, status, &error.to_string());
        }
    };
    match write_guest_result(caller, &kernel, out_ptr, cap, &result) {
        Ok(_written) => result.len() as i64,
        Err(error) => fail_neg(caller, &kernel, STATUS_ERROR, &error),
    }
}

// ---------------------------------------------------------------------------
// host_system
// ---------------------------------------------------------------------------

fn host_system_impl(caller: &mut Caller<'_, HostState>, args: &[Val]) -> i64 {
    // args[0..2] are the ABI request (ptr/len) plus the out pair; system
    // info takes no request payload, so only the out pair is consumed.
    let out_ptr = arg_i64(args, 2) as u64;
    let cap = arg_i64(args, 3) as u64;
    let Some(kernel) = kernel_of(caller) else {
        return -1;
    };
    let services = caller.data().services.clone();
    // System info is read-only; no capability needed.
    let info = services.system_info();
    let result = serde_json::json!({
        "os": info.os,
        "arch": info.arch,
        "hostname": info.hostname,
        "path_separator": info.path_separator,
    })
    .to_string();
    match write_guest_result(caller, &kernel, out_ptr, cap, result.as_bytes()) {
        Ok(_written) => result.len() as i64,
        Err(error) => fail_neg(caller, &kernel, STATUS_ERROR, &error),
    }
}

// ---------------------------------------------------------------------------
// host_secret
// ---------------------------------------------------------------------------

fn host_secret_impl(caller: &mut Caller<'_, HostState>, args: &[Val]) -> i64 {
    let name_ptr = arg_i64(args, 0) as u64;
    let name_len = arg_i64(args, 1) as u64;
    let out_ptr = arg_i64(args, 2) as u64;
    let cap = arg_i64(args, 3) as u64;
    let Some(kernel) = kernel_of(caller) else {
        return -1;
    };
    let services = caller.data().services.clone();
    let capabilities = caller.data().capabilities.clone();
    if !granted(&capabilities, &Capability::Secrets) {
        return fail_neg(
            caller,
            &kernel,
            STATUS_PERMISSION_DENIED,
            "capability `secrets` was not granted",
        );
    }
    let name = match read_guest_text(caller, &kernel, name_ptr, name_len) {
        Ok(name) => name,
        Err(error) => return fail_neg(caller, &kernel, STATUS_INVALID_INPUT, &error),
    };
    match services.secret(&name) {
        // The secret bytes go straight into guest memory; they are never
        // logged or included in an error message on this path.
        Ok(secret) => match write_guest_result(caller, &kernel, out_ptr, cap, secret.expose()) {
            Ok(written) => written,
            Err(error) => fail_neg(caller, &kernel, STATUS_ERROR, &error),
        },
        Err(error) => fail_plugin_error(caller, &kernel, &error),
    }
}

// ---------------------------------------------------------------------------
// host_spawn
// ---------------------------------------------------------------------------

fn host_spawn_impl(caller: &mut Caller<'_, HostState>, args: &[Val]) -> i64 {
    let req_ptr = arg_i64(args, 0) as u64;
    let req_len = arg_i64(args, 1) as u64;
    // The out pair is part of the ABI even though no spawn can succeed
    // today (see below); keep the arguments so the signature stays stable.
    let Some(kernel) = kernel_of(caller) else {
        return -1;
    };
    let services = caller.data().services.clone();
    let capabilities = caller.data().capabilities.clone();
    let bytes = match read_guest_bytes(caller, &kernel, req_ptr, req_len) {
        Ok(bytes) => bytes,
        Err(error) => return fail_neg(caller, &kernel, STATUS_INVALID_INPUT, &error),
    };
    let request_json: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return fail_neg(
                caller,
                &kernel,
                STATUS_INVALID_INPUT,
                &format!("expected a JSON spawn request: {error}"),
            );
        }
    };
    let Some(program) = request_json
        .get("program")
        .and_then(serde_json::Value::as_str)
    else {
        return fail_neg(
            caller,
            &kernel,
            STATUS_INVALID_INPUT,
            "spawn request needs a `program` string",
        );
    };
    let program = program.to_string();
    let mut spawn_args: Vec<String> = Vec::new();
    if let Some(args_value) = request_json.get("args") {
        let Some(array) = args_value.as_array() else {
            return fail_neg(
                caller,
                &kernel,
                STATUS_INVALID_INPUT,
                "`args` must be an array of strings",
            );
        };
        for arg in array {
            let Some(arg) = arg.as_str() else {
                return fail_neg(
                    caller,
                    &kernel,
                    STATUS_INVALID_INPUT,
                    "`args` must be an array of strings",
                );
            };
            spawn_args.push(arg.to_string());
        }
    }
    let cwd = request_json
        .get("cwd")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    if !granted(&capabilities, &Capability::Process) {
        return fail_neg(
            caller,
            &kernel,
            STATUS_PERMISSION_DENIED,
            "capability `process` was not granted",
        );
    }
    // The approval is bound to a hash of the exact spawn request, the same
    // rule the native `Context::spawn` uses.
    let canonical = serde_json::json!({
        "program": program,
        "args": spawn_args,
        "cwd": cwd,
    })
    .to_string();
    let hash = Sha256::digest(canonical.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let mut action = format!("spawn {program}");
    if !spawn_args.is_empty() {
        action.push(' ');
        action.push_str(&spawn_args.join(" "));
    }
    match services.approve(&action, &hash) {
        Ok(()) => fail_neg(
            caller,
            &kernel,
            STATUS_ERROR,
            "process spawn was approved but no executor is configured",
        ),
        Err(error) => fail_plugin_error(caller, &kernel, &error),
    }
}

// ---------------------------------------------------------------------------
// host_require
// ---------------------------------------------------------------------------

fn host_require_impl(caller: &mut Caller<'_, HostState>, args: &[Val]) -> i64 {
    let cap_ptr = arg_i64(args, 0) as u64;
    let cap_len = arg_i64(args, 1) as u64;
    let Some(kernel) = kernel_of(caller) else {
        return -1;
    };
    let capabilities = caller.data().capabilities.clone();
    let text = match read_guest_text(caller, &kernel, cap_ptr, cap_len) {
        Ok(text) => text,
        Err(error) => return fail_neg(caller, &kernel, STATUS_INVALID_INPUT, &error),
    };
    // `Capability` deserialises from its manifest string spelling, which is
    // exactly what the guest sends.
    let needed: Capability = match serde_json::from_value(serde_json::Value::String(text.clone())) {
        Ok(capability) => capability,
        Err(_) => {
            return fail_neg(
                caller,
                &kernel,
                STATUS_INVALID_INPUT,
                &format!("invalid capability `{text}`"),
            );
        }
    };
    if granted(&capabilities, &needed) {
        0
    } else {
        fail_neg(
            caller,
            &kernel,
            STATUS_PERMISSION_DENIED,
            &format!("capability `{needed}` was not granted"),
        )
    }
}

// ---------------------------------------------------------------------------
// host_call_service
// ---------------------------------------------------------------------------

/// `host_call_service`: route one tool call to another plugin.
///
/// The guest sends `{"service","tool","input" | "input_base64"}`; the
/// `service:` capability gate runs before the bridge is touched, so a
/// plugin can only reach roles its sandbox granted. The output comes back
/// through the same out-pair convention as `host_kv_get`.
fn host_call_service_impl(caller: &mut Caller<'_, HostState>, args: &[Val]) -> i64 {
    let req_ptr = arg_i64(args, 0) as u64;
    let req_len = arg_i64(args, 1) as u64;
    let out_ptr = arg_i64(args, 2) as u64;
    let cap = arg_i64(args, 3) as u64;
    let Some(kernel) = kernel_of(caller) else {
        return -1;
    };
    let services = caller.data().services.clone();
    let capabilities = caller.data().capabilities.clone();
    let bytes = match read_guest_bytes(caller, &kernel, req_ptr, req_len) {
        Ok(bytes) => bytes,
        Err(error) => return fail_neg(caller, &kernel, STATUS_INVALID_INPUT, &error),
    };
    let request: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return fail_neg(
                caller,
                &kernel,
                STATUS_INVALID_INPUT,
                &format!("expected a JSON service request: {error}"),
            );
        }
    };
    let Some(service) = request.get("service").and_then(serde_json::Value::as_str) else {
        return fail_neg(
            caller,
            &kernel,
            STATUS_INVALID_INPUT,
            "service request needs a `service` string",
        );
    };
    let Some(tool) = request.get("tool").and_then(serde_json::Value::as_str) else {
        return fail_neg(
            caller,
            &kernel,
            STATUS_INVALID_INPUT,
            "service request needs a `tool` string",
        );
    };
    if !granted(&capabilities, &Capability::Service(service.to_owned())) {
        return fail_neg(
            caller,
            &kernel,
            STATUS_PERMISSION_DENIED,
            &format!("capability `service:{service}` was not granted"),
        );
    }
    // `input_base64` wins over the JSON `input`, same as `host_http`.
    let input: Vec<u8> = if let Some(encoded) = request
        .get("input_base64")
        .and_then(serde_json::Value::as_str)
    {
        match STANDARD.decode(encoded) {
            Ok(input) => input,
            Err(error) => {
                return fail_neg(
                    caller,
                    &kernel,
                    STATUS_INVALID_INPUT,
                    &format!("`input_base64` is not valid base64: {error}"),
                );
            }
        }
    } else {
        match request.get("input") {
            Some(value) if !value.is_null() => value.to_string().into_bytes(),
            _ => Vec::new(),
        }
    };
    match services.call_service(service, tool, &input) {
        Ok(output) => match write_guest_result(caller, &kernel, out_ptr, cap, &output) {
            Ok(written) => written,
            Err(error) => fail_neg(caller, &kernel, STATUS_ERROR, &error),
        },
        Err(error) => fail_plugin_error(caller, &kernel, &error),
    }
}
