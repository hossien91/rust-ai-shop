//! Request, result and error types shared by every execution backend.
//!
//! Requests are plain data: a program, an argument vector, an optional
//! working directory, environment overrides and two resource limits. A
//! request is never assembled into a shell string; callers that want shell
//! syntax ask for a shell explicitly (`command: "/bin/sh", args: ["-c", ...]`).

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Wall-clock budget used when a request does not set `timeout_ms` (30 s).
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
/// Largest wall-clock budget a request may ask for (1 h).
pub const MAX_TIMEOUT_MS: u64 = 60 * 60 * 1000;
/// Bytes kept per stream when a request does not set `max_output_bytes` (64 KiB).
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// Largest per-stream capture a request may ask for (4 MiB).
pub const MAX_OUTPUT_BYTES_LIMIT: usize = 4 * 1024 * 1024;

/// One process execution request.
///
/// `cwd` is interpreted by the selected backend: the native backend treats
/// it as a host directory (the configured guest workspace prefix, usually
/// `/workspace`, is translated to the host workspace root), while the PRoot
/// backend treats it as an absolute path inside the guest rootfs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecRequest {
    /// Program to run. A bare name is resolved through `PATH`; no shell
    /// expansion is performed.
    pub command: String,
    /// Arguments passed verbatim, one array element per `argv` entry.
    #[serde(default)]
    pub args: Vec<String>,
    /// Working directory (see the type docs for guest/host interpretation).
    #[serde(default)]
    pub cwd: Option<String>,
    /// Environment variables layered over the backend's defaults.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Start from an empty environment instead of the backend defaults.
    #[serde(default)]
    pub clear_env: bool,
    /// Wall-clock limit in milliseconds (`1..=MAX_TIMEOUT_MS`).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Per-stream captured-byte limit (`1..=MAX_OUTPUT_BYTES_LIMIT`).
    #[serde(default)]
    pub max_output_bytes: Option<usize>,
    /// `native`, `proot`, `remote` or `auto` (the manager default).
    #[serde(default)]
    pub backend: Option<String>,
    /// Logical session whose defaults and process group this request joins.
    #[serde(default)]
    pub session_id: Option<String>,
}

/// Limits resolved and validated for one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedLimits {
    /// Wall-clock budget for the process.
    pub timeout: Duration,
    /// Maximum bytes kept per output stream; the rest is drained and dropped.
    pub max_output: usize,
}

/// A successful wait, before the manager adds routing metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecOutcome {
    /// Exit code when the process exited normally.
    pub exit_code: Option<i32>,
    /// Terminating signal when it did not.
    pub signal: Option<i32>,
    /// Captured stdout, at most the requested limit.
    pub stdout: Vec<u8>,
    /// Captured stderr, at most the requested limit.
    pub stderr: Vec<u8>,
    /// Whether stdout exceeded its capture limit.
    pub stdout_truncated: bool,
    /// Whether stderr exceeded its capture limit.
    pub stderr_truncated: bool,
    /// True when the manager's timeout killed the process.
    pub timed_out: bool,
    /// Wall-clock duration of the child process.
    pub duration_ms: u64,
}

/// Full result of one execution, including routing metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecResult {
    /// Backend that ran (or refused) the request.
    pub backend: String,
    /// Original program name.
    pub command: String,
    /// Exit code when the process exited normally.
    pub exit_code: Option<i32>,
    /// Terminating signal when it did not.
    pub signal: Option<i32>,
    /// Captured stdout bytes.
    pub stdout: Vec<u8>,
    /// Captured stderr bytes.
    pub stderr: Vec<u8>,
    /// Whether stdout hit the capture limit.
    pub stdout_truncated: bool,
    /// Whether stderr hit the capture limit.
    pub stderr_truncated: bool,
    /// True when the timeout killed the process.
    pub timed_out: bool,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: u64,
    /// Session the request belonged to, when one was given.
    pub session_id: Option<String>,
}

impl ExecResult {
    /// Combine a backend outcome with the manager's routing metadata.
    pub fn from_outcome(
        backend: &str,
        command: &str,
        session_id: Option<&str>,
        outcome: ExecOutcome,
    ) -> Self {
        Self {
            backend: backend.to_owned(),
            command: command.to_owned(),
            exit_code: outcome.exit_code,
            signal: outcome.signal,
            stdout: outcome.stdout,
            stderr: outcome.stderr,
            stdout_truncated: outcome.stdout_truncated,
            stderr_truncated: outcome.stderr_truncated,
            timed_out: outcome.timed_out,
            duration_ms: outcome.duration_ms,
            session_id: session_id.map(str::to_owned),
        }
    }
}

/// Why a request could not be carried out.
#[derive(Debug, thiserror::Error)]
pub enum ExecError {
    /// The request itself is malformed (bad field, out-of-range limit, ...).
    #[error("invalid execution request: {0}")]
    InvalidRequest(String),
    /// The caller named a backend the manager does not know.
    #[error("unknown execution backend `{0}`")]
    UnknownBackend(String),
    /// The backend exists but cannot run here (missing binary, rootfs, OS support).
    #[error("execution backend `{backend}` is unavailable: {reason}")]
    Unavailable {
        /// Backend name.
        backend: String,
        /// Human-readable reason.
        reason: String,
    },
    /// A policy (command allowlist, ...) rejected the request.
    #[error("command `{0}` is not allowed by the execution policy")]
    Denied(String),
    /// The concurrency limit is reached.
    #[error("execution manager is at its concurrency limit")]
    Busy,
    /// The named background process is gone.
    #[error("process {0} was not found")]
    ProcessNotFound(u64),
    /// A session-specific failure.
    #[error("session `{0}` was not found")]
    SessionNotFound(String),
    /// Spawning the backend program failed.
    #[error("failed to start `{command}`: {source}")]
    Spawn {
        /// Program that could not be started.
        command: String,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// A backend-level failure after a process was started.
    #[error("execution backend failed: {0}")]
    Backend(String),
}

impl ExecError {
    /// Stable machine-readable kind for structured replies.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "invalid_request",
            Self::UnknownBackend(_) => "unknown_backend",
            Self::Unavailable { .. } => "unavailable",
            Self::Denied(_) => "denied",
            Self::Busy => "busy",
            Self::ProcessNotFound(_) => "process_not_found",
            Self::SessionNotFound(_) => "session_not_found",
            Self::Spawn { .. } => "spawn_failed",
            Self::Backend(_) => "backend_error",
        }
    }
}

impl ExecRequest {
    /// Validate every field against the manager's policy and resolve the
    /// effective limits. Nothing is executed here.
    pub fn resolve_limits(
        &self,
        default_timeout_ms: u64,
        max_timeout_ms: u64,
        default_max_output: usize,
        max_output_limit: usize,
    ) -> Result<ResolvedLimits, ExecError> {
        if self.command.trim().is_empty() {
            return Err(ExecError::InvalidRequest(
                "`command` must not be empty".to_string(),
            ));
        }
        check_text("command", &self.command)?;
        for (index, arg) in self.args.iter().enumerate() {
            check_text(&format!("args[{index}]"), arg)?;
        }
        if let Some(cwd) = &self.cwd {
            check_text("cwd", cwd)?;
            if cwd.is_empty() {
                return Err(ExecError::InvalidRequest(
                    "`cwd` must not be empty when present".to_string(),
                ));
            }
        }
        for (key, value) in &self.env {
            if key.is_empty() || key.contains('=') {
                return Err(ExecError::InvalidRequest(format!(
                    "invalid environment variable name `{key}`"
                )));
            }
            check_text(&format!("env[{key}]"), key)?;
            check_text(&format!("env[{key}]"), value)?;
        }
        if let Some(backend) = &self.backend {
            check_text("backend", backend)?;
            if !matches!(backend.as_str(), "native" | "proot" | "remote" | "auto") {
                return Err(ExecError::UnknownBackend(backend.clone()));
            }
        }
        if let Some(session) = &self.session_id {
            validate_session_id(session)?;
        }
        let timeout_ms = self.timeout_ms.unwrap_or(default_timeout_ms);
        if timeout_ms == 0 || timeout_ms > max_timeout_ms.min(MAX_TIMEOUT_MS) {
            return Err(ExecError::InvalidRequest(format!(
                "`timeout_ms` must be between 1 and {}",
                max_timeout_ms.min(MAX_TIMEOUT_MS)
            )));
        }
        let max_output = self.max_output_bytes.unwrap_or(default_max_output);
        if max_output == 0 || max_output > max_output_limit.min(MAX_OUTPUT_BYTES_LIMIT) {
            return Err(ExecError::InvalidRequest(format!(
                "`max_output_bytes` must be between 1 and {}",
                max_output_limit.min(MAX_OUTPUT_BYTES_LIMIT)
            )));
        }
        Ok(ResolvedLimits {
            timeout: Duration::from_millis(timeout_ms),
            max_output,
        })
    }
}

/// A command-line argument or path the OS could never carry.
fn check_text(field: &str, value: &str) -> Result<(), ExecError> {
    if value.contains('\0') {
        return Err(ExecError::InvalidRequest(format!(
            "`{field}` contains a NUL byte"
        )));
    }
    Ok(())
}

/// Session ids are short opaque labels: letters, digits, `.`, `_`, `-`.
pub fn validate_session_id(id: &str) -> Result<(), ExecError> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(ExecError::InvalidRequest(format!(
            "invalid session id `{id}` (use 1-64 of A-Z, a-z, 0-9, '.', '_', '-')"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> ExecRequest {
        ExecRequest {
            command: "echo".to_string(),
            args: vec!["hello".to_string()],
            ..ExecRequest::default()
        }
    }

    #[test]
    fn resolve_limits_uses_defaults() {
        let limits = request()
            .resolve_limits(
                DEFAULT_TIMEOUT_MS,
                MAX_TIMEOUT_MS,
                DEFAULT_MAX_OUTPUT_BYTES,
                MAX_OUTPUT_BYTES_LIMIT,
            )
            .unwrap();
        assert_eq!(limits.timeout, Duration::from_millis(DEFAULT_TIMEOUT_MS));
        assert_eq!(limits.max_output, DEFAULT_MAX_OUTPUT_BYTES);
    }

    #[test]
    fn resolve_limits_rejects_zero_and_oversized_values() {
        let mut req = request();
        req.timeout_ms = Some(0);
        assert!(matches!(
            req.resolve_limits(
                DEFAULT_TIMEOUT_MS,
                MAX_TIMEOUT_MS,
                DEFAULT_MAX_OUTPUT_BYTES,
                MAX_OUTPUT_BYTES_LIMIT
            ),
            Err(ExecError::InvalidRequest(_))
        ));
        req.timeout_ms = Some(MAX_TIMEOUT_MS + 1);
        assert!(matches!(
            req.resolve_limits(
                DEFAULT_TIMEOUT_MS,
                MAX_TIMEOUT_MS,
                DEFAULT_MAX_OUTPUT_BYTES,
                MAX_OUTPUT_BYTES_LIMIT
            ),
            Err(ExecError::InvalidRequest(_))
        ));
        req.timeout_ms = None;
        req.max_output_bytes = Some(MAX_OUTPUT_BYTES_LIMIT + 1);
        assert!(matches!(
            req.resolve_limits(
                DEFAULT_TIMEOUT_MS,
                MAX_TIMEOUT_MS,
                DEFAULT_MAX_OUTPUT_BYTES,
                MAX_OUTPUT_BYTES_LIMIT
            ),
            Err(ExecError::InvalidRequest(_))
        ));
    }

    #[test]
    fn resolve_limits_rejects_bad_fields() {
        let mut req = request();
        req.command = String::new();
        assert!(matches!(
            req.resolve_limits(
                DEFAULT_TIMEOUT_MS,
                MAX_TIMEOUT_MS,
                DEFAULT_MAX_OUTPUT_BYTES,
                MAX_OUTPUT_BYTES_LIMIT
            ),
            Err(ExecError::InvalidRequest(_))
        ));

        let mut req = request();
        req.args.push("a\0b".to_string());
        assert!(matches!(
            req.resolve_limits(
                DEFAULT_TIMEOUT_MS,
                MAX_TIMEOUT_MS,
                DEFAULT_MAX_OUTPUT_BYTES,
                MAX_OUTPUT_BYTES_LIMIT
            ),
            Err(ExecError::InvalidRequest(_))
        ));

        let mut req = request();
        req.env.insert("A=B".to_string(), "1".to_string());
        assert!(matches!(
            req.resolve_limits(
                DEFAULT_TIMEOUT_MS,
                MAX_TIMEOUT_MS,
                DEFAULT_MAX_OUTPUT_BYTES,
                MAX_OUTPUT_BYTES_LIMIT
            ),
            Err(ExecError::InvalidRequest(_))
        ));

        let mut req = request();
        req.backend = Some("qemu".to_string());
        assert!(matches!(
            req.resolve_limits(
                DEFAULT_TIMEOUT_MS,
                MAX_TIMEOUT_MS,
                DEFAULT_MAX_OUTPUT_BYTES,
                MAX_OUTPUT_BYTES_LIMIT
            ),
            Err(ExecError::UnknownBackend(_))
        ));

        let mut req = request();
        req.session_id = Some("bad session".to_string());
        assert!(matches!(
            req.resolve_limits(
                DEFAULT_TIMEOUT_MS,
                MAX_TIMEOUT_MS,
                DEFAULT_MAX_OUTPUT_BYTES,
                MAX_OUTPUT_BYTES_LIMIT
            ),
            Err(ExecError::InvalidRequest(_))
        ));
    }

    #[test]
    fn session_ids_accept_expected_shape() {
        assert!(validate_session_id("agent-1").is_ok());
        assert!(validate_session_id("a.b_c-D9").is_ok());
        assert!(validate_session_id("").is_err());
        assert!(validate_session_id("a/b").is_err());
        assert!(validate_session_id(&"x".repeat(65)).is_err());
    }

    #[test]
    fn request_json_accepts_legacy_shape() {
        let req: ExecRequest =
            serde_json::from_str(r#"{"command":"echo","args":["hello"],"cwd":"/tmp"}"#).unwrap();
        assert_eq!(req.command, "echo");
        assert_eq!(req.args, vec!["hello"]);
        assert_eq!(req.cwd.as_deref(), Some("/tmp"));
        assert_eq!(req.timeout_ms, None);
        assert!(req.env.is_empty());
    }
}
