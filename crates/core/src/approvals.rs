//! Two-step approval gate for write tools.
//!
//! A gated call without an `approval` field never runs: it mints a single-use
//! token bound to the exact `(tool, input)` pair. The client confirms by
//! resending the same call with `"approval": "<token>"`; the token is consumed
//! on first use and expires after [`APPROVAL_TTL_SECS`] seconds on the host
//! clock. The surrounding [`AccessMode`] decides whether writes are gated at
//! all (`full`), always refused (`readonly`) or gated (`ask`).

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::sync::Mutex;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// Token TTL in seconds.
pub const APPROVAL_TTL_SECS: u64 = 600;

/// The write-gate policy the access selector picks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessMode {
    /// Writes run directly: no approval token is minted at all.
    Full,
    /// Writes are refused with `403` before anything runs.
    ReadOnly,
    /// The two-step approval gate: mint, confirm, run once.
    #[default]
    Ask,
}

impl AccessMode {
    /// The wire spelling of this mode (`full`, `readonly` or `ask`).
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::ReadOnly => "readonly",
            Self::Ask => "ask",
        }
    }
}

/// One minted, not-yet-confirmed call.
#[derive(Debug)]
struct Pending {
    tool: String,
    input: Vec<u8>,
    expires_at_ms: u64,
}

/// Two-step approval state and the write-gate policy.
#[derive(Debug)]
pub struct Approvals {
    pending: Mutex<HashMap<String, Pending>>,
    mode: RwLock<AccessMode>,
}

impl Approvals {
    /// An empty approval store in the default [`AccessMode::Ask`].
    pub fn new() -> Self {
        Self::with_mode(AccessMode::default())
    }

    /// An empty approval store in `mode`.
    pub fn with_mode(mode: AccessMode) -> Self {
        Self {
            pending: Mutex::new(HashMap::new()),
            mode: RwLock::new(mode),
        }
    }

    /// The current write-gate policy.
    pub fn mode(&self) -> AccessMode {
        *self
            .mode
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Change the in-memory policy; the caller persists it through the host.
    pub fn set_mode(&self, mode: AccessMode) {
        *self
            .mode
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = mode;
    }

    /// Mint a token for `(tool, input)`, pruning expired entries first.
    ///
    /// `now_ms` comes from the host clock so expiry is deterministic in tests.
    pub fn mint(&self, tool: &str, input: &[u8], now_ms: u64) -> String {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pending.retain(|_, entry| entry.expires_at_ms > now_ms);
        let counter = NEXT.fetch_add(1, Ordering::Relaxed);
        let token = RandomState::new().hash_one((tool, input, counter, now_ms));
        let token = format!("{token:016x}");
        pending.insert(
            token.clone(),
            Pending {
                tool: tool.to_string(),
                input: input.to_vec(),
                expires_at_ms: now_ms.saturating_add(APPROVAL_TTL_SECS * 1000),
            },
        );
        token
    }

    /// Validate and consume a token for `(tool, input)`.
    ///
    /// Only a successful confirmation consumes the token. A call that names a
    /// different tool or input is refused without burning the pending approval.
    /// The error string is the client-facing message for a `403` response.
    pub fn consume(
        &self,
        token: &str,
        tool: &str,
        input: &[u8],
        now_ms: u64,
    ) -> Result<(), String> {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(entry) = pending.get(token) else {
            return Err("approval token is unknown; request approval again".to_string());
        };
        if entry.expires_at_ms <= now_ms {
            pending.remove(token);
            return Err("approval token expired; request approval again".to_string());
        }
        if entry.tool != tool || entry.input != input {
            // A mismatch must not burn the token: a confirmation for one
            // call cannot cancel the still-pending approval for another.
            return Err("approval token does not match this call".to_string());
        }
        pending.remove(token);
        Ok(())
    }
}

impl Default for Approvals {
    fn default() -> Self {
        Self::new()
    }
}

static NEXT: AtomicU64 = AtomicU64::new(0);
