//! # server
//!
//! The HTTP bridge that exposes a rust-ai-shop plugin's tools to network
//! clients (such as a mobile UI). This crate is now a thin wrapper around
//! [`host::serve`], which contains the actual bridge logic: the tool
//! backend, the approval gate, the pure route function, and the minimal
//! HTTP/1.1 server.
//!
//! See [`host::serve`] for the full documentation. The bridge loads a WASM
//! plugin through the host's runtime, dispatches tool calls, and serves
//! them over HTTP. Write tools require a two-step approval: the first call
//! returns `{"requires_approval": true, "approval": "<token>"}` and runs
//! nothing; resending with `"approval": "<token>"` executes exactly once.
//!
//! Routes: `/health`, `/tools`, `/call` (tool dispatch), `/v1/models`,
//! `/v1/chat/completions` (OpenAI-compatible). Auth: `Authorization:
//! Bearer <token>` on everything except `/health`.
//!
//! Secrets come from `AISHOP_SECRET_<NAME>` environment variables via
//! [`plugin_sdk::secrets::EnvSecrets`].

pub use host::serve::{Approvals, Server, ToolBackend, WasmBridge, authorized, route};
