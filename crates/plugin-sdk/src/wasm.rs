//! Extism-compatible entry points for the WASM world (feature `wasm`).
//!
//! # What the host will call
//!
//! The module is compiled to `wasm32` with `crate-type = ["cdylib"]` and loaded
//! by the `runtime-wasm` plugin through extism/wasmtime. Extism's PDK
//! convention is small, and this module keeps exactly that shape without
//! depending on the extism crate:
//!
//! ```text
//! exports the host calls
//!   plugin_manifest() -> i32        writes UTF-8 JSON of the Manifest to memory
//!   plugin_load()     -> i32        0 = ok, 1 = error
//!   plugin_start()    -> i32
//!   plugin_stop()     -> i32
//!   plugin_call()     -> i32        reads the tool name and input, writes output
//!
//! imports the plugin may call (host functions in `extism:host/user`)
//!   host_log(level, ptr, len) -> i64
//!   host_kv_get(req_ptr, req_len, out, cap) -> i64
//!   host_kv_set(req_ptr, req_len, out, cap) -> i64
//!   host_storage(req_ptr, req_len, out, cap) -> i64
//!   host_http(req_ptr, req_len, out, cap) -> i64
//!   host_secret(req_ptr, req_len, out, cap) -> i64
//!   host_spawn(req_ptr, req_len, out, cap) -> i64
//!   host_require(cap_ptr, cap_len) -> i64
//!   host_call_service(req_ptr, req_len, out, cap) -> i64
//!   host_fs(req_ptr, req_len, out, cap) -> i64
//!   host_exec(req_ptr, req_len, out, cap) -> i64
//!   host_log_read(req_ptr, req_len, out, cap) -> i64
//!   host_system(req_ptr, req_len, out, cap) -> i64
//!   host_list_services(req_ptr, req_len, out, cap) -> i64
//!   host_ui(req_ptr, req_len, out, cap) -> i64
//! ```
//!
//! Pointers are offsets in the module's linear memory. `host_log` takes three
//! `i32`s; `host_require` takes two `i64`s; every other import takes a request
//! pair `(ptr, len)` and an output pair `(out, cap)` as `i64`s. The host writes
//! the result into linear memory and returns its offset, or a negative error
//! code (or `0`/`1` for `host_require`). The host function set is the
//! [`Context`](crate::Context) trait, one import per method, so a WASM plugin
//! and a native plugin observe the same capabilities.
//!
//! `host_call_service` carries a JSON envelope —
//! `{"service":"model","tool":"model.chat","input":{...}}` (or
//! `input_base64` for raw bytes) — and routes to another plugin through the
//! host's service bridge; the `service` must be granted as `service:<name>`
//! in the caller's sandbox.
//!
//! # What this module provides today
//!
//! The `wasm` feature is a *skeleton*: it defines the ABI constants and the
//! `Host` trait a generated entry point talks to, and documents the layout,
//! but it does not yet emit exported symbols. Exported `#[unsafe(no_mangle)]`
//! functions cannot live in a crate that is `#![forbid(unsafe_code)]`, and
//! importing host functions needs `unsafe extern` blocks, so the actual
//! `extern "C"` shims will be generated per plugin by a future
//! `plugin-sdk-macros` crate (or written by the plugin author in a crate that
//! allows `unsafe`). Everything the author writes stays in [`Plugin`].

use alloc::vec::Vec;

use crate::{Plugin, PluginError};

/// ABI version the host checks before calling a WASM plugin.
pub const ABI_VERSION: u32 = 1;

/// Export names the host calls, in lifecycle order.
pub const EXPORTS: &[&str] = &[
    "plugin_manifest",
    "plugin_load",
    "plugin_start",
    "plugin_stop",
    "plugin_call",
];

/// Import names the plugin may call; each maps to one [`Context`] method.
///
/// [`Context`]: crate::Context
pub const IMPORTS: &[&str] = &[
    "host_log",
    "host_kv_get",
    "host_kv_set",
    "host_storage",
    "host_http",
    "host_secret",
    "host_spawn",
    "host_require",
    "host_call_service",
    "host_fs",
    "host_exec",
    "host_log_read",
    "host_system",
    "host_list_services",
    "host_ui",
];

/// Status codes shared by exports and imports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum Status {
    /// The call succeeded.
    Ok = 0,
    /// Any other [`PluginError`](crate::PluginError).
    Error = 1,
    /// A capability was not granted.
    PermissionDenied = 2,
    /// The tool is unknown to the plugin.
    UnsupportedTool = 3,
    /// The tool input was rejected.
    InvalidInput = 4,
    /// The user refused an approval.
    ApprovalDenied = 5,
}

impl Status {
    /// Map a plugin result to the ABI status.
    pub fn from_result(result: &Result<Vec<u8>, PluginError>) -> Self {
        match result {
            Ok(_) => Self::Ok,
            Err(PluginError::PermissionDenied { .. }) => Self::PermissionDenied,
            Err(PluginError::UnsupportedTool { .. }) => Self::UnsupportedTool,
            Err(PluginError::InvalidInput { .. }) => Self::InvalidInput,
            Err(PluginError::ApprovalDenied { .. }) => Self::ApprovalDenied,
            Err(_) => Self::Error,
        }
    }
}

/// One instantiated WASM plugin behind the exported entry points.
///
/// The generated shims keep a thread-local `Host<P>` and call these methods;
/// natively the host drives `P` directly through [`Plugin`].
pub struct Host<P: Plugin> {
    plugin: P,
}

impl<P: Plugin> Host<P> {
    /// Wrap a plugin instance.
    pub fn new(plugin: P) -> Self {
        Self { plugin }
    }

    /// The wrapped plugin.
    pub fn plugin(&self) -> &P {
        &self.plugin
    }

    /// The wrapped plugin, mutably.
    pub fn plugin_mut(&mut self) -> &mut P {
        &mut self.plugin
    }

    /// Entry point of `plugin_load`.
    pub fn load(&mut self, ctx: &mut dyn crate::Context) -> Status {
        status(self.plugin.on_load(ctx))
    }

    /// Entry point of `plugin_start`.
    pub fn start(&mut self, ctx: &mut dyn crate::Context) -> Status {
        status(self.plugin.on_start(ctx))
    }

    /// Entry point of `plugin_stop`.
    pub fn stop(&mut self, ctx: &mut dyn crate::Context) -> Status {
        status(self.plugin.on_stop(ctx))
    }

    /// Entry point of `plugin_call`; the shim decodes the tool name and input
    /// from linear memory and copies the output back.
    pub fn call(&mut self, tool: &str, input: &[u8]) -> (Status, Vec<u8>) {
        let result = self.plugin.call(tool, input);
        let status = Status::from_result(&result);
        (status, result.unwrap_or_default())
    }
}

fn status(result: Result<(), PluginError>) -> Status {
    Status::from_result(&result.map(|()| Vec::new()))
}

#[cfg(test)]
mod tests {
    use alloc::{vec, vec::Vec};

    use crate::{PluginError, wasm::Status};

    #[test]
    fn errors_map_to_stable_status_codes() {
        let ok: Result<Vec<u8>, PluginError> = Ok(vec![1]);
        assert_eq!(Status::from_result(&ok), Status::Ok);
        let denied: Result<Vec<u8>, PluginError> = Err(PluginError::PermissionDenied {
            capability: "kv".into(),
        });
        assert_eq!(Status::from_result(&denied), Status::PermissionDenied);
        let tool: Result<Vec<u8>, PluginError> =
            Err(PluginError::UnsupportedTool { tool: "x".into() });
        assert_eq!(Status::from_result(&tool), Status::UnsupportedTool);
        let internal: Result<Vec<u8>, PluginError> = Err(PluginError::Internal {
            message: "boom".into(),
        });
        assert_eq!(Status::from_result(&internal), Status::Error);
    }

    #[test]
    fn abi_names_are_stable() {
        assert_eq!(super::ABI_VERSION, 1);
        assert_eq!(super::EXPORTS.len(), 5);
        assert_eq!(super::IMPORTS.len(), 15);
        assert_eq!(Status::PermissionDenied as i32, 2);
    }
}
