//! # exec-mgr — the Execution Manager
//!
//! One process-execution API decoupled from agents and plugins:
//!
//! * [`ExecutionManager`] routes validated [`ExecRequest`]s to registered
//!   backends, enforces timeouts/output caps/command policy, tracks logical
//!   sessions and background processes, and keeps an in-memory audit log.
//! * [`ExecutionBackend`] implementors are [`NativeBackend`] (host process,
//!   desktop only), [`ProotBackend`] (`proot-rs` sidecar for Linux/Android)
//!   and the [`RemoteBackend`] placeholder for a future remote host.
//! * [`RootfsManager`] verifies, extracts, versions, activates and
//!   health-checks root filesystems for the PRoot backend.
//!
//! No agent, plugin or WASM type is referenced here. Hosts construct the
//! manager (`ExecutionManager::from_env` / [`ExecConfig`]) and call
//! [`ExecutionManager::execute`]; plugins reach it through their host's
//! process service, never by linking this crate.
//!
//! ```no_run
//! use exec_mgr::{ExecConfig, ExecRequest, ExecutionManager};
//!
//! let manager = ExecutionManager::new(ExecConfig::native_only(None))?;
//! let result = manager.execute(ExecRequest {
//!     command: "echo".to_string(),
//!     args: vec!["hello".to_string()],
//!     ..ExecRequest::default()
//! })?;
//! assert_eq!(result.exit_code, Some(0));
//! # Ok::<(), exec_mgr::ExecError>(())
//! ```

#![warn(missing_docs)]

pub mod backend;
pub mod manager;
pub mod native;
pub mod process;
pub mod proot;
pub mod remote;
pub mod rootfs;
pub mod types;

pub use backend::{ExecutionBackend, ProcessKiller, RunningProcess};
pub use manager::{
    AuditEntry, BackendStatus, ExecConfig, ExecPolicy, ExecutionManager, ProcessStatus,
    SessionInfo, SessionSpec,
};
pub use native::{NativeBackend, NativeConfig};
pub use proot::{
    Bind, ProotBackend, ProotConfig, ProotInvocation, default_guest_env, normalize_guest_path,
    standard_binds,
};
pub use remote::RemoteBackend;
pub use rootfs::{
    Fetcher, HealthCheck, LAYOUT, RootfsError, RootfsHealth, RootfsManager, RootfsManifest,
    RootfsSpec, health_of, resolve_rootfs, sha256_file, validate_id,
};
pub use types::{
    DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_TIMEOUT_MS, ExecError, ExecOutcome, ExecRequest, ExecResult,
    MAX_OUTPUT_BYTES_LIMIT, MAX_TIMEOUT_MS, ResolvedLimits, validate_session_id,
};
