//! Remote execution placeholder.
//!
//! A future backend runs commands on a remote Ubuntu host over an agent
//! protocol; this prototype only reserves the name so routing, status
//! reporting and the `remote` request value are exercised end to end. The
//! backend never reports itself available and never spawns anything.

use crate::backend::{ExecutionBackend, RunningProcess};
use crate::types::{ExecError, ExecRequest, ResolvedLimits};

/// Placeholder backend for a remote execution host.
#[derive(Debug, Clone, Default)]
pub struct RemoteBackend {
    endpoint: Option<String>,
}

impl RemoteBackend {
    /// Remember the configured endpoint for status and error messages.
    pub fn new(endpoint: Option<String>) -> Self {
        Self {
            endpoint: endpoint.filter(|value| !value.trim().is_empty()),
        }
    }

    /// Configured endpoint, if any.
    pub fn endpoint(&self) -> Option<&str> {
        self.endpoint.as_deref()
    }

    fn reason(&self) -> String {
        match &self.endpoint {
            Some(endpoint) => format!(
                "remote execution is not implemented in this prototype (configured endpoint: {endpoint})"
            ),
            None => "remote execution is not implemented in this prototype and no endpoint is configured"
                .to_string(),
        }
    }
}

impl ExecutionBackend for RemoteBackend {
    fn name(&self) -> &'static str {
        "remote"
    }

    fn available(&self) -> Result<(), String> {
        Err(self.reason())
    }

    fn spawn(
        &self,
        _request: &ExecRequest,
        _limits: &ResolvedLimits,
    ) -> Result<Box<dyn RunningProcess>, ExecError> {
        Err(ExecError::Unavailable {
            backend: self.name().to_string(),
            reason: self.reason(),
        })
    }
}
