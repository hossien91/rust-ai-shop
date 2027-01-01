//! The backend seam: anything that can start a process and wait for it.
//!
//! The manager only ever talks to [`ExecutionBackend`]; native execution,
//! PRoot and future backends (remote, containers) plug in here. Backends
//! receive an already validated request and resolved limits.

use std::time::Duration;

use crate::types::{ExecError, ExecOutcome, ExecRequest, ResolvedLimits};

/// A process launcher the manager can route requests to.
pub trait ExecutionBackend: Send + Sync {
    /// Stable name used in requests, logs and replies (`native`, `proot`, ...).
    fn name(&self) -> &'static str;

    /// Whether this backend can run here and now. `Err` carries the reason
    /// shown to callers instead of a spawned process.
    fn available(&self) -> Result<(), String>;

    /// Start one process. The child must already be placed in its own
    /// process group so that [`RunningProcess::kill`] reaches descendants;
    /// stdout and stderr are captured and capped by the implementation.
    fn spawn(
        &self,
        request: &ExecRequest,
        limits: &ResolvedLimits,
    ) -> Result<Box<dyn RunningProcess>, ExecError>;
}

/// A started process, owned by whoever is waiting for it.
pub trait RunningProcess: Send {
    /// PID of the process group leader, when the backend has one.
    fn pid(&self) -> Option<u32>;

    /// Kill the whole process group (best effort). Safe to call more than
    /// once; has no effect after the process was reaped.
    fn kill(&mut self);

    /// Wait for exit, optionally killing the process group when `timeout`
    /// elapses, and return the captured outcome. Consumes the process.
    fn wait(self: Box<Self>, timeout: Option<Duration>) -> Result<ExecOutcome, ExecError>;
}

/// A cloneable handle that can signal a process group from another thread
/// (used by the manager's background jobs and session teardown).
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessKiller {
    pid: Option<u32>,
}

impl ProcessKiller {
    /// Wrap the process-group leader PID reported by a backend.
    pub fn new(pid: Option<u32>) -> Self {
        Self { pid }
    }

    /// PID of the process group leader, if any.
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// Send SIGKILL to the process group. Returns `true` when the signal was
    /// delivered to at least one process.
    pub fn kill(&self) -> bool {
        let Some(pid) = self.pid else {
            return false;
        };
        #[cfg(unix)]
        {
            // SAFETY: `pid` is a positive PID of a child the backend started
            // in its own process group (`process_group(0)`), so `-pid` names
            // that group and never the host process's own group.
            let rc = unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
            rc == 0
        }
        #[cfg(not(unix))]
        {
            let _ = pid;
            false
        }
    }
}
