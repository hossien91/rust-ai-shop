#![forbid(unsafe_code)]
#![deny(missing_docs)]

//! Native wasmtime-backed engine for two kinds of modules:
//!
//! * **Plugins** compiled against the extism-pdk 1.4.1 ABI. The vendored
//!   extism 1.42.0 kernel (`extism-runtime.wasm`) is linked as
//!   `extism:host/env`, the fifteen `extism:host/user` host functions are
//!   provided on top of [`plugin_sdk::RuntimeServices`], and WASI preview 1
//!   (plus preview 2) is linked through `wasmtime-wasi`. Plugins compiled for
//!   `wasm32-wasip1` run without modification.
//! * **The core** (`core.wasm`), spoken to over the ABI frozen in
//!   `docs/CORE-ABI-fa.md`. [`CoreEngine`] instantiates it, bridges its
//!   `raishop::host_*` imports to a [`raishop_core::CoreHost`], and exposes
//!   [`CoreEngine::init`] and [`CoreEngine::handle`] to native code.
//!
//! Fuel and epoch interruption are both enabled on every engine: each call
//! gets a fresh fuel budget and an epoch deadline watched by a timer thread.
//! A call that runs out of either is interrupted instead of hanging the host.

mod abi;
mod core_engine;
mod engine;
mod host;
mod kernel;
mod timer;

#[cfg(test)]
mod tests;

pub use core_engine::{CoreEngine, CoreError, CoreResponse};
pub use engine::PluginEngine;
