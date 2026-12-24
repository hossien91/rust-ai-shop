//! Secret sources (phase 5).
//!
//! The implementations live in [`plugin_sdk::secrets`] — the host drives
//! them through the [`Secrets`] trait and hands [`plugin_sdk::Secret`]s to
//! plugins. This module only re-exports them so the host's
//! `crate::secrets::…` paths (and its integration tests) keep pointing at
//! one place.

pub use plugin_sdk::secrets::{
    EnvSecrets, MemorySecrets, SecretError, Secrets, UnavailableSecrets,
};
