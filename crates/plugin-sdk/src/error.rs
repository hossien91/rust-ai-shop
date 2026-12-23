//! The one error type a plugin returns to the host.

use alloc::string::{String, ToString};
use core::fmt;

use kernel::{Capability, KernelError};

/// Everything a plugin can refuse or fail with.
///
/// The host maps this to a log line, a lifecycle event and a user-facing
/// message. Variants are deliberately small and `Clone` so the same error can
/// be reported through several channels (log, tool result, registry event).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PluginError {
    /// A capability was not granted. `capability` is its manifest spelling,
    /// such as `log`, `http:api.example.com` or `fs:/data/workspace`.
    PermissionDenied {
        /// The capability that was asked for and not granted.
        capability: String,
    },
    /// The plugin does not know the requested tool.
    UnsupportedTool {
        /// The tool name the host dispatched.
        tool: String,
    },
    /// The tool was called with arguments it cannot parse or accept.
    InvalidInput {
        /// The tool whose input was rejected.
        tool: String,
        /// Why the input was rejected, for the model and the log.
        reason: String,
    },
    /// The user refused an approval the plugin asked for (process spawn,
    /// destructive store write...). Distinct from
    /// [`Self::PermissionDenied`]: the capability exists, the human said no.
    ApprovalDenied {
        /// What the plugin wanted to do, such as `rm -rf build`.
        action: String,
    },
    /// A granted host function failed (network, storage, missing secret...).
    Host {
        /// The context method that failed, such as `http` or `secret`.
        operation: &'static str,
        /// What the host reported.
        message: String,
    },
    /// A kernel error surfaced while the plugin talked to the registry.
    Kernel {
        /// The rendered [`KernelError`].
        message: String,
    },
    /// Anything the plugin itself considers a bug.
    Internal {
        /// Free-form diagnostic.
        message: String,
    },
}

impl PluginError {
    /// Build a [`PluginError::PermissionDenied`] for `capability`.
    pub fn permission_denied(capability: &Capability) -> Self {
        Self::PermissionDenied {
            capability: capability.to_string(),
        }
    }

    /// Build a [`PluginError::InvalidInput`].
    pub fn invalid_input(tool: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::InvalidInput {
            tool: tool.into(),
            reason: reason.into(),
        }
    }

    /// Whether this error is a capability refusal.
    pub fn is_permission_denied(&self) -> bool {
        matches!(self, Self::PermissionDenied { .. })
    }
}

impl fmt::Display for PluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PermissionDenied { capability } => {
                write!(f, "capability `{capability}` was not granted")
            }
            Self::UnsupportedTool { tool } => write!(f, "unknown tool `{tool}`"),
            Self::InvalidInput { tool, reason } => {
                write!(f, "invalid input for `{tool}`: {reason}")
            }
            Self::ApprovalDenied { action } => write!(f, "approval denied for `{action}`"),
            Self::Host { operation, message } => {
                write!(f, "host function `{operation}` failed: {message}")
            }
            Self::Kernel { message } => write!(f, "kernel error: {message}"),
            Self::Internal { message } => write!(f, "plugin error: {message}"),
        }
    }
}

impl core::error::Error for PluginError {}

impl From<KernelError> for PluginError {
    fn from(error: KernelError) -> Self {
        Self::Kernel {
            message: error.to_string(),
        }
    }
}
