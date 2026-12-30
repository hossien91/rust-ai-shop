//! Names and constants shared by the extism-compatible plugin ABI.
//!
//! Plugins compiled with extism-pdk import from two namespaces:
//!
//! * `extism:host/env` — the extism kernel (vendored below). It owns a
//!   dedicated linear memory in which inputs, outputs and error messages live.
//! * `extism:host/user` — the host functions implemented in [`crate::host`].
//!
//! The kernel is the unmodified 1.42.0 `extism-runtime.wasm`; it has no
//! imports and exposes the `alloc`/`free`/`length`/`load_*`/`store_*`/
//! `input_*`/`output_*`/`error_*` helpers the PDK calls.

/// Namespace under which the extism kernel module is linked.
pub(crate) const KERNEL_NAMESPACE: &str = "extism:host/env";

/// Namespace for the host functions defined by this crate.
pub(crate) const HOST_NAMESPACE: &str = "extism:host/user";

/// The vendored extism 1.42.0 kernel.
///
/// Source: `extism-1.42.0/src/extism-runtime.wasm` (Apache-2.0 with LLVM
/// exception, the same license as the rest of the extism project).
pub(crate) const KERNEL_WASM: &[u8] = include_bytes!("extism-runtime.wasm");

/// `Ok` status: the call succeeded.
pub(crate) const STATUS_OK: i32 = 0;
/// Generic host failure.
pub(crate) const STATUS_ERROR: i32 = 1;
/// A capability was not granted.
pub(crate) const STATUS_PERMISSION_DENIED: i32 = 2;
/// The guest does not know the requested tool.
pub(crate) const STATUS_UNSUPPORTED_TOOL: i32 = 3;
/// The request was malformed or unsafe.
pub(crate) const STATUS_INVALID_INPUT: i32 = 4;
/// The user refused an approval.
pub(crate) const STATUS_APPROVAL_DENIED: i32 = 5;
