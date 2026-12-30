//! Host bridge used by the core brain.
//!
//! The core is pure policy: it never touches sockets, files, the network or the
//! clock directly. Every outside-world access goes through [`CoreHost`], whose
//! methods mirror the `host_*` imports described in `docs/CORE-ABI-fa.md`.
//! The native engine implements the trait; tests use an in-memory fake.

/// A `Result` whose error maps to a core ABI status code and a message.
pub type HostResult<T> = Result<T, HostError>;

/// A host operation failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError {
    /// Generic failure (`-1`).
    Error(String),
    /// The capability was not granted (`-2`).
    PermissionDenied(String),
    /// The tool is unknown (`-3`).
    UnsupportedTool(String),
    /// The request was malformed or unsafe (`-4`).
    InvalidInput(String),
    /// The user refused an approval (`-5`).
    ApprovalDenied(String),
    /// The host produced a reply the core could not understand.
    Protocol(String),
}

impl HostError {
    /// Build an error from a negative ABI status and an optional message.
    pub fn from_status(status: i32, message: Option<&str>) -> Self {
        match status {
            1 => Self::Error(message.unwrap_or("host error").to_string()),
            2 => Self::PermissionDenied(message.unwrap_or("permission denied").to_string()),
            3 => Self::UnsupportedTool(message.unwrap_or("unsupported tool").to_string()),
            4 => Self::InvalidInput(message.unwrap_or("invalid input").to_string()),
            5 => Self::ApprovalDenied(message.unwrap_or("approval denied").to_string()),
            other => Self::Protocol(format!(
                "unexpected host status {other}: {}",
                message.unwrap_or("")
            )),
        }
    }

    /// The positive ABI status this error maps to.
    pub fn status_code(&self) -> i32 {
        match self {
            Self::Error(_) | Self::Protocol(_) => 1,
            Self::PermissionDenied(_) => 2,
            Self::UnsupportedTool(_) => 3,
            Self::InvalidInput(_) => 4,
            Self::ApprovalDenied(_) => 5,
        }
    }

    /// The human-readable message.
    pub fn message(&self) -> &str {
        match self {
            Self::Error(text)
            | Self::PermissionDenied(text)
            | Self::UnsupportedTool(text)
            | Self::InvalidInput(text)
            | Self::ApprovalDenied(text)
            | Self::Protocol(text) => text,
        }
    }
}

impl std::fmt::Display for HostError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for HostError {}

/// Everything the core needs from the native engine.
///
/// Every method takes/returns bytes except [`CoreHost::log`], matching the
/// buffer convention in the ABI document. Implementations should return
/// [`HostError::InvalidInput`] for malformed requests and never panic.
pub trait CoreHost: Send + Sync {
    /// Append a log line; `level` follows the ABI (0 error .. 4 trace).
    fn log(&self, _level: i32, _message: &str) {}

    /// Perform one HTTP request (`{"url","method","headers","body_b64"?}`).
    fn http(&self, _request: &[u8]) -> HostResult<Vec<u8>> {
        Err(HostError::Error("host http is not available".to_string()))
    }

    /// Read one raw value from the KV store.
    fn kv_get(&self, _key: &[u8]) -> HostResult<Vec<u8>> {
        Err(HostError::Error("host kv_get is not available".to_string()))
    }

    /// Write one value (`{"key","value_b64"}`) into the KV store.
    fn kv_set(&self, _request: &[u8]) -> HostResult<Vec<u8>> {
        Err(HostError::Error("host kv_set is not available".to_string()))
    }

    /// Execute one scoped filesystem operation.
    fn fs(&self, _request: &[u8]) -> HostResult<Vec<u8>> {
        Err(HostError::Error("host fs is not available".to_string()))
    }

    /// Read one named secret from the native keystore.
    fn secret(&self, _name: &[u8]) -> HostResult<Vec<u8>> {
        Err(HostError::Error("host secret is not available".to_string()))
    }

    /// Read the native clock (`{"now_ms","monotonic_ms"}`).
    fn clock(&self, _request: &[u8]) -> HostResult<Vec<u8>> {
        Err(HostError::Error("host clock is not available".to_string()))
    }

    /// Execute one editable-UI operation (`status`, `reload`, `read`, ...).
    fn ui(&self, _request: &[u8]) -> HostResult<Vec<u8>> {
        Err(HostError::Error("host ui is not available".to_string()))
    }

    /// Execute one plugin-management JSON operation.
    fn plugin(&self, _request: &[u8]) -> HostResult<Vec<u8>> {
        Err(HostError::Error("host plugin is not available".to_string()))
    }

    /// Read host-wide information.
    fn info(&self, _request: &[u8]) -> HostResult<Vec<u8>> {
        Err(HostError::Error("host info is not available".to_string()))
    }

    /// Execute one core-control operation (`install`, `restart`).
    fn core_control(&self, _request: &[u8]) -> HostResult<Vec<u8>> {
        Err(HostError::Error(
            "host core control is not available".to_string(),
        ))
    }
}
