//! The `wasm32-wasip1` ABI layer: raw exports and host imports.
//!
//! The contract is frozen in `docs/CORE-ABI-fa.md`. The module only compiles
//! for the wasm target; native builds and tests use the safe [`crate::Core`]
//! and [`crate::host::CoreHost`] types directly.
//!
//! Input pointers passed by the native engine always come from
//! [`core_alloc`], so requests are read by locating the range inside the
//! request arena instead of dereferencing arbitrary addresses. This keeps the
//! module free of raw-memory reads: the only `unsafe` blocks are the calls to
//! the `raishop` host imports, which is unavoidable for `extern "C"`.

use std::cell::RefCell;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

use crate::host::{CoreHost, HostError, HostResult};
use crate::{AbiResponse, Core, CoreConfig};

const MAX_HOST_BUFFER: usize = 64 * 1024 * 1024;

thread_local! {
    static ARENA: RefCell<Vec<Vec<u8>>> = const { RefCell::new(Vec::new()) };
    static RESPONSE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static CORE: RefCell<Option<Core>> = const { RefCell::new(None) };
}

#[link(wasm_import_module = "raishop")]
unsafe extern "C" {
    fn host_log(level: i32, ptr: i32, len: i32) -> i32;
    fn host_http(ptr: i32, len: i32, out: i32, out_cap: i32) -> i64;
    fn host_kv_get(ptr: i32, len: i32, out: i32, out_cap: i32) -> i64;
    fn host_kv_set(ptr: i32, len: i32, out: i32, out_cap: i32) -> i64;
    fn host_fs(ptr: i32, len: i32, out: i32, out_cap: i32) -> i64;
    fn host_secret(ptr: i32, len: i32, out: i32, out_cap: i32) -> i64;
    fn host_clock(ptr: i32, len: i32, out: i32, out_cap: i32) -> i64;
    fn host_ui(ptr: i32, len: i32, out: i32, out_cap: i32) -> i64;
    fn host_plugin(ptr: i32, len: i32, out: i32, out_cap: i32) -> i64;
    fn host_info(ptr: i32, len: i32, out: i32, out_cap: i32) -> i64;
    fn host_core(ptr: i32, len: i32, out: i32, out_cap: i32) -> i64;
}

/// Pointer of a buffer as the `i32` offset the ABI uses on wasm32.
fn ptr_arg(bytes: &[u8]) -> i32 {
    if bytes.is_empty() {
        0
    } else {
        bytes.as_ptr() as usize as u32 as i32
    }
}

/// Run one `(ptr, len) -> buffer` import using the grow-on-`-needed` loop.
fn host_call(
    import: unsafe extern "C" fn(i32, i32, i32, i32) -> i64,
    input: &[u8],
) -> HostResult<Vec<u8>> {
    let input_ptr = ptr_arg(input);
    let input_len = i32::try_from(input.len()).unwrap_or(i32::MAX);
    let mut capacity = 4096usize;
    loop {
        let mut out = vec![0u8; capacity];
        let out_ptr = ptr_arg(&out);
        let out_cap = i32::try_from(capacity).unwrap_or(i32::MAX);
        // SAFETY: `import` is one of the `raishop` imports declared above; the
        // pointers and capacities describe live buffers in this module.
        let rc = unsafe { import(input_ptr, input_len, out_ptr, out_cap) };
        if rc >= 0 {
            let written = usize::try_from(rc).unwrap_or(0).min(out.len());
            out.truncate(written);
            return Ok(out);
        }
        let needed = rc.unsigned_abs();
        if needed > 5 {
            // A capacity request (`-needed`), never an error message.
            let needed = usize::try_from(needed)
                .map_err(|_| HostError::Protocol(format!("host asked for {needed} bytes")))?;
            if needed > MAX_HOST_BUFFER {
                return Err(HostError::Protocol(format!(
                    "host asked for {needed} bytes (cap {MAX_HOST_BUFFER})"
                )));
            }
            capacity = capacity.max(needed);
            continue;
        }
        let status = needed as i32;
        // Error messages are NUL-terminated and may be truncated to `out_cap`.
        let end = out.iter().position(|&byte| byte == 0).unwrap_or(out.len());
        let message = String::from_utf8_lossy(&out[..end]);
        let message = if message.is_empty() {
            None
        } else {
            Some(message.into_owned())
        };
        return Err(HostError::from_status(status, message.as_deref()));
    }
}

/// Read `[ptr, ptr + len)` from an allocation made by [`core_alloc`].
fn read_input(ptr: i32, len: i32) -> Option<Vec<u8>> {
    if len < 0 {
        return None;
    }
    let len = len as usize;
    if len == 0 {
        return Some(Vec::new());
    }
    let start = ptr as u32 as usize;
    let end = start.checked_add(len)?;
    ARENA.with(|arena| {
        for buffer in arena.borrow().iter() {
            let base = buffer.as_ptr() as usize;
            if start >= base {
                let offset = start - base;
                if offset.checked_add(len)? <= buffer.len() {
                    return Some(buffer[offset..offset + len].to_vec());
                }
            }
        }
        None
    })
}

/// The native host, reached through the `raishop` imports.
struct WasmHost;

impl CoreHost for WasmHost {
    fn log(&self, level: i32, message: &str) {
        let ptr = ptr_arg(message.as_bytes());
        let len = i32::try_from(message.len()).unwrap_or(i32::MAX);
        // SAFETY: import declared in the `raishop` module; the pointer/length
        // describe `message`'s bytes.
        let _ = unsafe { host_log(level, ptr, len) };
    }

    fn http(&self, request: &[u8]) -> HostResult<Vec<u8>> {
        host_call(host_http, request)
    }

    fn kv_get(&self, key: &[u8]) -> HostResult<Vec<u8>> {
        host_call(host_kv_get, key)
    }

    fn kv_set(&self, request: &[u8]) -> HostResult<Vec<u8>> {
        host_call(host_kv_set, request)
    }

    fn fs(&self, request: &[u8]) -> HostResult<Vec<u8>> {
        host_call(host_fs, request)
    }

    fn secret(&self, name: &[u8]) -> HostResult<Vec<u8>> {
        host_call(host_secret, name)
    }

    fn clock(&self, request: &[u8]) -> HostResult<Vec<u8>> {
        host_call(host_clock, request)
    }

    fn ui(&self, request: &[u8]) -> HostResult<Vec<u8>> {
        host_call(host_ui, request)
    }

    fn plugin(&self, request: &[u8]) -> HostResult<Vec<u8>> {
        host_call(host_plugin, request)
    }

    fn info(&self, request: &[u8]) -> HostResult<Vec<u8>> {
        host_call(host_info, request)
    }

    fn core_control(&self, request: &[u8]) -> HostResult<Vec<u8>> {
        host_call(host_core, request)
    }
}

fn encode_response(response: &AbiResponse) -> Option<Vec<u8>> {
    let headers: Vec<[&str; 2]> = response
        .headers
        .iter()
        .map(|(name, value)| [name.as_str(), value.as_str()])
        .collect();
    let value = json!({
        "status": response.status,
        "headers": headers,
        "body_b64": STANDARD.encode(&response.body),
    });
    serde_json::to_vec(&value).ok()
}

/// Store `bytes` as the response and return the packed `(ptr << 32) | len`.
fn publish_response(bytes: Vec<u8>) -> i64 {
    RESPONSE.with(|slot| {
        let mut slot = slot.borrow_mut();
        *slot = bytes;
        let ptr = slot.as_ptr() as usize as u32 as u64;
        let len = slot.len() as u32 as u64;
        ((ptr << 32) | len) as i64
    })
}

fn publish_json(status: u16, value: &Value) -> i64 {
    match encode_response(&AbiResponse::json(status, value)) {
        Some(bytes) => publish_response(bytes),
        None => 0,
    }
}

/// ABI version implemented by this module.
#[unsafe(no_mangle)]
pub extern "C" fn core_abi_version() -> i32 {
    1
}

/// Allocate `size` zeroed bytes in the per-request arena.
#[unsafe(no_mangle)]
pub extern "C" fn core_alloc(size: i32) -> i32 {
    if size <= 0 {
        return 0;
    }
    let buffer = vec![0u8; size as usize];
    let ptr = buffer.as_ptr() as usize as u32 as i32;
    ARENA.with(|arena| arena.borrow_mut().push(buffer));
    ptr
}

/// Optional no-op: the arena is released by [`core_reset`].
#[unsafe(no_mangle)]
pub extern "C" fn core_free(_ptr: i32, _len: i32) {}

/// Drop every allocation made through [`core_alloc`].
#[unsafe(no_mangle)]
pub extern "C" fn core_reset() {
    ARENA.with(|arena| arena.borrow_mut().clear());
}

/// One-time configuration; returns `0` on success.
#[unsafe(no_mangle)]
pub extern "C" fn core_init(ptr: i32, len: i32) -> i32 {
    let Some(bytes) = read_input(ptr, len) else {
        return 4;
    };
    let Ok(config) = serde_json::from_slice::<CoreConfig>(&bytes) else {
        return 1;
    };
    CORE.with(|slot| {
        *slot.borrow_mut() = Some(Core::new(config, Box::new(WasmHost)));
    });
    0
}

/// Route one request; returns the packed response pointer/length or `0`.
#[unsafe(no_mangle)]
pub extern "C" fn handle_http(
    method_ptr: i32,
    method_len: i32,
    path_ptr: i32,
    path_len: i32,
    headers_ptr: i32,
    headers_len: i32,
    body_ptr: i32,
    body_len: i32,
) -> i64 {
    let (Some(method), Some(path), Some(headers), Some(body)) = (
        read_input(method_ptr, method_len),
        read_input(path_ptr, path_len),
        read_input(headers_ptr, headers_len),
        read_input(body_ptr, body_len),
    ) else {
        return 0;
    };
    let (Ok(method), Ok(path)) = (String::from_utf8(method), String::from_utf8(path)) else {
        return publish_json(
            400,
            &json!({ "error": "invalid UTF-8 in request method or path" }),
        );
    };
    let headers: Vec<(String, String)> = if headers.is_empty() {
        Vec::new()
    } else {
        match serde_json::from_slice(&headers) {
            Ok(headers) => headers,
            Err(_) => {
                return publish_json(400, &json!({ "error": "invalid headers JSON" }));
            }
        }
    };
    let response = CORE.with(|slot| {
        let slot = slot.borrow();
        slot.as_ref()
            .map(|core| core.handle(&method, &path, &headers, &body))
    });
    let Some(response) = response else {
        return 0;
    };
    let Some(bytes) = encode_response(&response) else {
        return 0;
    };
    publish_response(bytes)
}
