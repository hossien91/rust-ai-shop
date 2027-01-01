//! # exec-mgr — the Execution Manager
//!
//! One process-execution API decoupled from agents and plugins:
//!
//! * [`ExecutionManager`] routes validated [`ExecRequest`]s to registered
//!   backends, enforces timeouts/output caps/command policy, tracks logical
//!   sessions and background processes, and keeps an in-memory audit log.
//! * [`ExecutionBackend`] is implemented by [`NativeBackend`], which runs
//!   host processes through `std::process::Command` on desktop and Android
//!   (inside the app's UID/SELinux domain).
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
pub mod types;

pub use backend::{ExecutionBackend, ProcessKiller, RunningProcess};
pub use manager::{
    AuditEntry, BackendStatus, ExecConfig, ExecPolicy, ExecutionManager, ProcessStatus,
    SessionInfo, SessionSpec,
};
pub use native::{NativeBackend, NativeConfig};
pub use types::{
    DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_TIMEOUT_MS, ExecError, ExecOutcome, ExecRequest, ExecResult,
    MAX_OUTPUT_BYTES_LIMIT, MAX_TIMEOUT_MS, ResolvedLimits, validate_session_id,
};
