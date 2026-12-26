//! # plugin-sdk
//!
//! A small plugin-author SDK for the `kernel`. The kernel is a registry and
//! every capability is a plugin; this crate is the contract a plugin author
//! implements once, and the host drives it in either world:
//!
//! - **native / in-process**: the host owns the value and calls
//!   [`Plugin`] methods directly;
//! - **WASM**: the host instantiates the module and calls the exported entry
//!   points (see the `wasm` module), forwarding host functions to a
//!   [`Context`] on the host side.
//!
//! The author writes a manifest, a few tools, lifecycle hooks and `call`; the
//! host decides how to instantiate it.
//!
//! ## Contract
//!
//! - **Allocation-light.** The SDK uses `alloc` (`String`, `Vec`) instead of
//!   `std`, so the same code builds for a `wasm32` guest and for a native
//!   host. `Secret` redacts itself and zeroes on drop; `HttpRequest` borrows
//!   its headers and body. The [`secrets`] module is the deliberate
//!   exception: secret sources need `std` (environment variables, a mutex).
//! - **No ambient authority.** A plugin reaches the outside world only
//!   through [`Context`], whose methods mirror [`kernel::Capability`] one to
//!   one. Nothing is granted implicitly: the host builds the context from the
//!   grants the user approved, and every operation calls
//!   [`Context::require`] first.
//! - **One error type.** [`PluginError`] carries a refusal variant,
//!   [`PluginError::PermissionDenied`], so a missing capability is always
//!   distinguishable from a bug, a bad argument or a host failure.
//! - **Symmetric worlds.** The WASM ABI is the same trait, one host import per
//!   `Context` method, so a plugin that works natively works in the sandbox.
//!
//! ## Example
//!
//! ```
//! use kernel::{Manifest, PluginId};
//! use plugin_sdk::{Context, LogLevel, Plugin, PluginError, Tool};
//!
//! struct Greeter;
//!
//! impl Plugin for Greeter {
//!     fn manifest() -> Manifest {
//!         Manifest {
//!             id: PluginId::new("greeter").unwrap(),
//!             name: "Greeter".into(),
//!             version: "0.1.0".parse().unwrap(),
//!             provides: Default::default(),
//!             requires: Default::default(),
//!             capabilities: Default::default(),
//!             signature: None,
//!             host_min: None,
//!             sidecar: None,
//!         }
//!     }
//!
//!     fn tools(&self) -> &'static [Tool] {
//!         const TOOLS: &[Tool] = &[Tool::new("greet", "Say hello to a name.")];
//!         TOOLS
//!     }
//!
//!     fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
//!         match tool {
//!             "greet" => Ok([b"hello ".as_slice(), input].concat()),
//!             other => Err(plugin_sdk::unsupported(other)),
//!         }
//!     }
//! }
//! ```
//!
//! Driving it is the host's job; [`tests`] shows a [`Context`] test double.

#![forbid(unsafe_code)]
#![no_std]
#![deny(missing_docs)]

extern crate alloc;

#[cfg(test)]
extern crate std;

mod capability;
mod context;
mod error;
mod plugin;
mod runtime;

/// Host-side secret sources (the `std` part of this crate).
pub mod secrets;

#[cfg(feature = "wasm")]
pub mod wasm;

pub use capability::{allows, allows_fs, allows_http, allows_service, is_under};
pub use context::{
    Context, ExecResult, HttpMethod, HttpRequest, HttpResponse, LogEntry, LogLevel, Secret,
    SpawnRequest, SpawnResult, SystemInfo,
};
pub use error::PluginError;
pub use plugin::{Plugin, Route, Tool, unsupported};
pub use runtime::{
    Module, PluginInstance, PluginRuntime, RuntimeServices, Sandbox, SidecarModule, ToolService,
};
pub use secrets::{EnvSecrets, MemorySecrets, SecretError, Secrets, UnavailableSecrets};

#[cfg(test)]
mod tests;
