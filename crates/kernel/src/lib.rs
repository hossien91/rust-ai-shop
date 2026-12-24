//! # kernel
//!
//! The kernel is a registry and nothing else. It knows how to register
//! plugins, hand out capabilities, resolve dependencies and look services up
//! by name. It performs no I/O, owns no domain logic and depends on no
//! runtime: everything with behaviour is a plugin loaded through the host.
//!
//! ```text
//! kernel
//!   ├─ services   provide / require by name and version
//!   ├─ plugins    manifest, state machine, dependency order
//!   ├─ grants     capabilities a plugin asked for
//!   └─ events     loaded / started / stopped / failed
//! ```

#![forbid(unsafe_code)]

mod capability;
mod error;
mod event;
mod id;
mod manifest;
mod registry;
mod service;

pub use capability::Capability;
pub use error::KernelError;
pub use event::LifecycleEvent;
pub use id::PluginId;
pub use manifest::{Manifest, Sidecar, Signature};
pub use registry::{PluginState, PluginSummary, Registry, ServiceInfo};
pub use service::Service;
