//! # zenproxy
//!
//! WASM plugin that serves OpenCode Zen's free models as a `model` provider
//! for the rust-ai-shop host. It is the WASM rewrite of the zero-dependency
//! `zen-proxy` gateway: instead of listening on `127.0.0.1:8888` as a
//! standalone process, it exposes its surface as plugin tools that the host
//! (or another plugin, through the service bridge) calls.
//!
//! ## What it does
//!
//! - [`ZenProxyPlugin::chat`] (`model.chat`): POSTs an OpenAI-shaped chat
//!   completion to `https://opencode.ai/inference/openai/v1/chat/completions`
//!   and returns the assistant reply. The requested model is tried first;
//!   `429`/`5xx`/transport failures retry the same model once after a short
//!   backoff, then fall back through every free-model candidate (up to
//!   [`MAX_CHAT_MODELS`] models), mirroring upstream's auto-fallback.
//!   Per-model health is cached in KV so later calls prefer recently healthy
//!   models and deprioritize cooling ones.
//! - [`ZenProxyPlugin::models`] (`proxy.models`): GETs the live free-model
//!   catalog from `https://opencode.ai/inference/v1/models` and falls back to
//!   the baked catalog when upstream is unreachable or the body does not parse.
//!   Once the user saves a chat-picker selection, only the chosen models (plus
//!   any manually added custom ids) are offered here.
//! - [`ZenProxyPlugin::health`] (`proxy.health`): the `/health` contract —
//!   `{"ok": true, "upstream": "...", "models": N, "source": "live"|"baked"}`
//!   — answered from inside the app instead of a listener.
//! - [`ZenProxyPlugin::catalog`] (`proxy.catalog`): the complete live/baked
//!   catalog, ignoring the saved chat-picker selection.
//! - [`ZenProxyPlugin::selection_get`] / [`ZenProxyPlugin::selection_set`]
//!   (`proxy.selection.get` / `proxy.selection.set`): the saved chat-picker
//!   selection and manually added custom model ids, persisted in KV.
//!
//! ## Authentication
//!
//! Upstream accepts an anonymous bearer (`public`) or the caller's own Zen
//! key. This plugin reads the secret [`API_KEY_SECRET`] when the `secrets`
//! capability is granted and falls back to [`DEFAULT_API_KEY`] otherwise.
//!
//! ## Layout
//!
//! The plugin logic ([`ZenProxyPlugin`]) is ordinary Rust, so it runs natively
//! in unit tests with a recording [`Context`]; every network call goes through
//! [`Context::http`], never through a network crate. The Extism entry points
//! (`plugin_manifest`, `plugin_load`, `plugin_start`, `plugin_stop`,
//! `plugin_call`) live in the private `abi` module and are compiled only for
//! wasm targets; the ABI they implement is documented in `plugin_sdk::wasm`.
//!
//! Build the artifact with:
//!
//! ```text
//! cd plugins/zenproxy
//! cargo build --target wasm32-wasip1 --release
//! ```
//!
//! which writes `plugins/zenproxy/target/wasm32-wasip1/release/zenproxy.wasm`
//! (the plugin's `.cargo/config.toml` keeps the target directory local; from
//! the workspace root the artifact lands in the workspace `target/`).

#![deny(missing_docs)]

use std::collections::{BTreeMap, BTreeSet};

use kernel::{Capability, Manifest, PluginId};
use plugin_sdk::{
    Context, HttpMethod, HttpRequest, HttpResponse, LogLevel, Plugin, PluginError, Tool,
    unsupported,
};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[cfg(target_family = "wasm")]
mod abi;

/// The chat completions endpoint every completion goes to (OpenCode 2's
/// inference base).
pub const CHAT_COMPLETIONS_URL: &str = "https://opencode.ai/inference/openai/v1/chat/completions";

/// The live free-model catalog endpoint. `/models` is served on the document
/// base, not the inference base.
pub const MODELS_URL: &str = "https://opencode.ai/inference/v1/models";

/// The inference upstream reported by [`proxy.health`](ZenProxyPlugin::health).
pub const UPSTREAM_BASE: &str = "https://opencode.ai/inference/openai/v1";

/// The TCP port this plugin's local zen-proxy gateway listens on. It is
/// deliberately 8888 — not the 8787 the dsh-zenproxy bundle's gateway uses —
/// so testing this plugin never collides with that gateway on the same host.
pub const GATEWAY_PORT: u16 = 8888;

/// The local zen-proxy gateway (a separate bun-run process), a fallback
/// route to the free tier when the direct route cannot be reached. It
/// listens on [`GATEWAY_PORT`].
///
/// The direct route does not need it: HTTPS rides the host's in-process
/// TLS client (`host::tls_http`), which reproduces the exact BoringSSL
/// ClientHello the free tier accepts, and a request only passes when it
/// also wears a fresh opencode session identity (see [`ZenIdentity`]) and
/// carries the agent tool manifest (see [`AGENT_TOOLS`]). The gateway
/// remains useful as a fallback when the direct route is unreachable.
pub const GATEWAY_BASE: &str = "http://127.0.0.1:8888/v1";

/// Chat completions on the local gateway ([`GATEWAY_PORT`]).
pub const GATEWAY_CHAT_URL: &str = "http://127.0.0.1:8888/v1/chat/completions";

/// The live free-model catalog on the local gateway ([`GATEWAY_PORT`]).
pub const GATEWAY_MODELS_URL: &str = "http://127.0.0.1:8888/v1/models";

/// Which upstream a request goes to. The direct route is primary — the
/// host speaks it with bun's exact TLS fingerprint (`host::tls_http`),
/// which the free tier accepts — and the local gateway is the fallback
/// when the direct route cannot be reached at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Upstream {
    /// The bun-run gateway on [`GATEWAY_BASE`], probed once per call when
    /// the direct route fails.
    Gateway,
    /// OpenCode's own inference API, spoken through the host's in-process
    /// TLS client with a full opencode-shaped request (see [`AGENT_TOOLS`]).
    Direct,
}

impl Upstream {
    /// The chat completions URL for this upstream.
    pub const fn chat_url(self) -> &'static str {
        match self {
            Self::Gateway => GATEWAY_CHAT_URL,
            Self::Direct => CHAT_COMPLETIONS_URL,
        }
    }

    /// The free-model catalog URL for this upstream.
    pub const fn models_url(self) -> &'static str {
        match self {
            Self::Gateway => GATEWAY_MODELS_URL,
            Self::Direct => MODELS_URL,
        }
    }

    /// The inference base, as reported by [`proxy.health`].
    pub const fn base(self) -> &'static str {
        match self {
            Self::Gateway => GATEWAY_BASE,
            Self::Direct => UPSTREAM_BASE,
        }
    }
}

/// Bearer used when no BYOK secret is granted or present: upstream's
/// anonymous public key.
pub const DEFAULT_API_KEY: &str = "public";

/// The opencode session identity a direct request wears.
///
/// The free allowance is tied to this pair, not to the caller: upstream
/// reads the session id's embedded timestamp (refusing a stale one with
/// `403 FreeTierError`) and spends the allowance per identity, so a spent
/// identity is rotated exactly the way the gateway rotates it — mint a
/// fresh pair and repeat the same attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZenIdentity {
    /// The `ses_…` value shared by the four session headers, in
    /// opencode's own generator shape: `ses_` + 12 hex digits of
    /// `~(ms * 0x1000 + counter)` + 14 random base62 characters. A naive
    /// `ses_<random>` is refused.
    pub session: String,
    /// The `x-opencode-project` value: 40 hex characters, shaped like the
    /// CLI's `sha1("directory:<path>")` of the workspace.
    pub project: String,
    /// When the pair was minted (unix ms), for [`SESSION_MAX_AGE_MS`].
    pub minted_ms: u64,
}

/// The base62 alphabet opencode's session tails draw from.
const SESSION_ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// A per-process counter so two identities minted in the same millisecond
/// still differ; it stays under 4096 so the session's timestamp field
/// never bleeds into the millisecond field.
static SESSION_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Unix time in milliseconds; `0` when the clock cannot be read.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// splitmix64: a tiny self-contained PRNG, used for the random halves of
/// the identity and the trace ids (the plugin has no randomness crate and
/// WASI offers none through this ABI).
fn mix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl ZenIdentity {
    /// Mint a fresh pair for `now_ms`, in opencode's own shapes.
    pub fn mint(now_ms: u64) -> Self {
        use std::sync::atomic::Ordering;
        let counter = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed) & 0x0FFF;
        // The session's leading 12 hex digits are the low 48 bits of
        // `~(ms * 0x1000 + counter)` — the same complement the CLI and the
        // gateway compute, which is what upstream's staleness check reads.
        let stamp = now_ms.wrapping_mul(0x1000).wrapping_add(counter);
        let masked = !stamp & 0x0000_FFFF_FFFF_FFFF;
        let mut rng = now_ms
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(counter.wrapping_mul(0xC2B2_AE3D_27D4_EB4F))
            | 1;
        let tail: String = (0..14)
            .map(|_| {
                let byte = (mix64(&mut rng) % 62) as usize;
                SESSION_ALPHABET[byte] as char
            })
            .collect();
        // 40 hex characters: five 32-bit draws, shaped like the CLI's
        // sha1 of the workspace directory (the gate can only check the
        // shape — the value hashes a path it never sees).
        let project: String = (0..5)
            .map(|_| format!("{:08x}", mix64(&mut rng) as u32))
            .collect();
        Self {
            session: format!("ses_{masked:012x}{tail}"),
            project,
            minted_ms: now_ms,
        }
    }

    /// Whether the embedded timestamp has gone stale and the pair must be
    /// re-minted before the next request.
    pub fn stale(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.minted_ms) >= SESSION_MAX_AGE_MS
    }
}

/// Fresh W3C `traceparent` and B3 ids for one request, in the shapes the
/// free tier sees from opencode's own client: `(trace, span, b3 parent)`.
fn fresh_trace() -> (String, String, String) {
    let mut rng = now_ms()
        .wrapping_mul(0xD1B5_4A32_D192_ED03)
        .wrapping_add(SESSION_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
        | 1;
    let mut hex = |bits: usize| -> String {
        let words = bits / 32 + usize::from(bits % 32 != 0);
        let raw: String = (0..words)
            .map(|_| format!("{:08x}", mix64(&mut rng) as u32))
            .collect();
        raw[..bits / 4].to_owned()
    };
    (hex(32), hex(16), hex(16))
}

/// Name of the host secret holding the caller's own Zen key (BYOK). Optional:
/// anonymous access works without it.
pub const API_KEY_SECRET: &str = "zen_api_key";

/// Whether a secret lookup failed only because the optional secret is not
/// stored, rather than because the secrets source itself is unavailable.
fn secret_is_missing(error: &PluginError) -> bool {
    matches!(
        error,
        PluginError::Host { operation, message }
            if *operation == "secret"
                && (message.contains("was not found") || message.contains("no secret named"))
    )
}

/// User-Agent the free tier expects: managed opencode-shaped UA. The version
/// has to be a real one — `0.0.0` is refused with `426 UpgradeRequired`.
pub const USER_AGENT: &str = "opencode/latest/2.6.7/cli";

/// The opencode agent tool manifest that has to ride every direct chat
/// request: the free tier answers opencode-shaped agent traffic only, and
/// measured, dropping `tools` from an otherwise exact request turns `200`
/// into `429 FreeUsageLimitError`. Extracted verbatim from live traffic
/// (the six tools opencode's own client sends); the direct route merges
/// the caller's tools into it by name.
pub const AGENT_TOOLS: &str = r#"[{"type": "function", "function": {"name": "edit", "description": "Edit the contents of a file by finding and replacing exact text. When editing text from Read output, preserve the exact indentation (tabs or spaces) and omit the line-number prefix, such as `1: `. Never include the prefix in oldString or newString. Write line breaks as \\n; the file's existing CRLF or LF line endings are matched and preserved. To change line endings themselves, make oldString and newString differ only in \\r; that edit applies to the exact bytes. If there is no exact match, the edit retries while ignoring typographic quote, dash, and space variants, then trailing whitespace on each line. The edit fails if oldString is not found. By default, oldString must identify a UNIQUE location. Multiple matches FAIL unless replaceAll is true. Add more surrounding context to disambiguate, or set replaceAll to true to replace every occurrence. Use replaceAll when the change should apply to every occurrence, such as renaming a variable.", "parameters": {"type": "object", "properties": {"path": {"type": "string", "description": "File to edit"}, "oldString": {"type": "string", "description": "Exact text to find and replace"}, "newString": {"type": "string", "description": "Text to replace oldString with (must differ from oldString)"}, "replaceAll": {"type": "boolean", "description": "Whether to replace every occurrence of oldString. When false, oldString must match exactly once. Defaults to false."}}, "required": ["path", "oldString", "newString"], "additionalProperties": false}, "strict": false}}, {"type": "function", "function": {"name": "glob", "description": "Search file paths using a glob pattern (examples: \"**/*.ts\", \"src/**/*.tsx\").", "parameters": {"type": "object", "properties": {"pattern": {"type": "string", "description": "Glob pattern to match files against"}, "path": {"type": "string", "description": "Directory to search. Defaults to the current working directory."}, "hidden": {"type": "boolean", "description": "Include hidden files and directories (default: false)."}, "limit": {"type": "integer", "exclusiveMinimum": 0, "description": "Maximum number of matching files to return (default: 100)"}}, "required": ["pattern"], "additionalProperties": false}, "strict": false}}, {"type": "function", "function": {"name": "grep", "description": "Search file contents using ripgrep's regular expression syntax or literal text matching. Use it to locate specific code, symbols, or text patterns, and narrow searches with `path` or `include`. Returns matching file paths, line numbers, and line previews.", "parameters": {"type": "object", "properties": {"pattern": {"type": "string", "minLength": 1, "description": "Regular expression or literal text to match in file contents."}, "path": {"type": "string", "description": "File or directory to search. Defaults to the current working directory."}, "include": {"type": "string", "description": "Glob pattern to filter files (for example, \"*.js\" or \"*.{ts,tsx}\")"}, "literal": {"type": "boolean", "description": "Treat `pattern` as exact text instead of a regular expression (default: false)."}, "caseSensitive": {"type": "boolean", "description": "Use case-sensitive matching (default: true)."}, "limit": {"type": "integer", "exclusiveMinimum": 0, "description": "Maximum number of matching lines to return (default: 100)"}}, "required": ["pattern"], "additionalProperties": false}, "strict": false}}, {"type": "function", "function": {"name": "read", "description": "Read the contents of a file or directory. Supports text files, images, and PDFs. Images and PDFs are presented directly to the model. Each text line is prefixed by its 1-based line number as <line>: <content>. The prefix is for reference and is not part of the file content. Directory entries are returned one per line. Use offset and limit to read large files or directories in sections. Prefer one larger read over many small slices, and use grep to find specific content in large files.", "parameters": {"type": "object", "properties": {"path": {"type": "string", "description": "File or directory to read"}, "offset": {"type": "integer", "minimum": 0, "description": "The line or directory entry to start reading from (1-based)"}, "limit": {"type": "integer", "minimum": 0, "description": "The maximum number of lines or directory entries to read (defaults to and capped at 2000)"}}, "required": ["path"], "additionalProperties": false}, "strict": false}}, {"type": "function", "function": {"name": "shell", "description": "Execute a shell command and return its output. Commands run on Linux using zsh. Quote file paths containing spaces or special characters. Prefer dedicated tools over shell commands when possible. When output is large, the full result is saved to a file and a truncated preview is returned. Rely on automatic truncation unless filtering the output is more useful. Commands accept an optional timeout, background commands have no timeout by default. Background commands return immediately, and you will be notified when they complete.", "parameters": {"type": "object", "properties": {"command": {"type": "string", "description": "Shell command string to execute"}, "workdir": {"type": "string", "description": "Working directory to execute the command in. Defaults to the current working directory. When possible, avoid changing directories in the command and set the working directory here instead."}, "timeout": {"type": "integer", "minimum": 0, "description": "Timeout in milliseconds. Set to 0 to disable the timeout. Defaults to 120000 for foreground commands. Background commands have no timeout by default."}, "background": {"type": "boolean", "description": "Run the command in the background and return immediately (useful for dev servers and long-running builds). You do not need to use '&' at the end of the command when using this parameter. You will be notified when it completes. DO NOT poll for completion."}}, "required": ["command"], "additionalProperties": false}, "strict": false}}, {"type": "function", "function": {"name": "write", "description": "Writes a file to the local filesystem, overwriting if one exists.\n\nMissing parent directories are created automatically.\n\nUse this tool to create new files or overwrite existing files. For partial changes, use the edit tool instead.", "parameters": {"type": "object", "properties": {"path": {"type": "string", "description": "Path to the file to write to"}, "content": {"type": "string", "description": "Content to write to the file"}}, "required": ["path", "content"], "additionalProperties": false}, "strict": false}}]"#;

/// How long one session identity stays good: upstream reads the embedded
/// timestamp out of the `ses_…` id and refuses a stale one with
/// `403 FreeTierError`, so the plugin re-mints on the same half-hour
/// schedule the gateway uses.
pub const SESSION_MAX_AGE_MS: u64 = 30 * 60_000;

/// The spent-allowance verdict's body marker (`FreeUsageLimitError`): the
/// one `429` that means "rotate the session identity, same attempt"
/// instead of "rotate the model".
pub const FREE_LIMIT_HINT: &str = "freeusagelimit";

/// Seconds upstream asks the caller to wait before repeating the attempt,
/// from the response `Retry-After` header (seconds form only); `None` when
/// the header is absent or not a plain number. The spent-allowance verdict
/// carries a long window (an hour-scale refill), and naming it in the error
/// is the difference between "try again in an hour" and a second guessing
/// game through the chat UI.
fn retry_after_secs(response: &HttpResponse) -> Option<u64> {
    response
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("retry-after"))
        .and_then(|(_, value)| value.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
}

/// One failed chat attempt, for the exhausted chain to report. Carries the
/// answered status and body snippet when the upstream answered (plus its
/// `Retry-After`), or the host error string for a transport failure. `chat`
/// only ever talks to the direct route, so this is always the direct
/// route's verdict — never a local gateway error.
#[derive(Debug, Clone)]
struct AttemptFailure {
    /// The host error rendered as the plugin reported it, or the upstream's
    /// status rendered `status NNN`.
    pub label: String,
    /// The upstream status when it answered; none for a transport failure.
    pub status: Option<u16>,
    /// A one-line snippet of the answered body, empty for a transport
    /// failure.
    pub snippet: String,
    /// Seconds from the answered response's `Retry-After`, when present.
    pub retry_after_secs: Option<u64>,
}

impl AttemptFailure {
    fn from_error(error: &PluginError) -> Self {
        Self {
            label: error.to_string(),
            status: None,
            snippet: String::new(),
            retry_after_secs: None,
        }
    }

    fn from_response(response: &HttpResponse) -> Self {
        Self {
            label: format!("status {}", response.status),
            status: Some(response.status),
            snippet: String::from_utf8_lossy(&response.body)
                .chars()
                .take(200)
                .collect(),
            retry_after_secs: retry_after_secs(response),
        }
    }
}

/// Build the surfaced error for an answered retryable attempt: the upstream
/// status, its snippet and its `Retry-After` when it sent one.
fn attempt_error(status: u16, failure: &AttemptFailure) -> PluginError {
    let mut message = format!(
        "chat completions failed with status {}: {}",
        failure.status.unwrap_or(status),
        failure.snippet,
    );
    if let Some(secs) = failure.retry_after_secs {
        message.push_str(&format!(" (retry after {secs}s)"));
    }
    PluginError::Host {
        operation: "http",
        message,
    }
}

/// How long to wait before retry number `attempt` (1 for the first retry):
/// exponential from [`RETRY_BACKOFF_BASE_MS`], raised to an upstream
/// `Retry-After` and clamped to [`RETRY_BACKOFF_MAX_MS`].
fn retry_delay_ms(attempt: usize, retry_after_secs: Option<u64>) -> u64 {
    let shift = (attempt.saturating_sub(1)).min(6) as u32;
    let backoff = RETRY_BACKOFF_BASE_MS
        .saturating_mul(1u64 << shift)
        .min(RETRY_BACKOFF_MAX_MS);
    let hinted = retry_after_secs
        .map(|secs| secs.saturating_mul(1000))
        .unwrap_or(0);
    backoff.max(hinted).min(RETRY_BACKOFF_MAX_MS)
}

/// Record a retryable failure for `model`: grow its consecutive-failure
/// count and put it in cooldown for an exponentially longer window, or for
/// the upstream's `Retry-After` when that is longer (both capped at
/// [`MODEL_COOLDOWN_MAX_MS`]).
fn record_model_failure(
    health: &mut BTreeMap<String, ModelHealth>,
    model: &str,
    retry_after: Option<u64>,
) {
    let entry = health.entry(model.to_owned()).or_default();
    entry.failures = entry.failures.saturating_add(1);
    let shift = entry.failures.saturating_sub(1).min(6) as u32;
    let backoff = MODEL_COOLDOWN_BASE_MS
        .saturating_mul(1u64 << shift)
        .min(MODEL_COOLDOWN_MAX_MS);
    let hinted = retry_after
        .map(|secs| secs.saturating_mul(1000))
        .unwrap_or(0)
        .min(MODEL_COOLDOWN_MAX_MS);
    entry.fail_until_ms = now_ms().saturating_add(backoff.max(hinted));
}

/// Record a successful reply for `model`: clear its cooldown and failure
/// count and remember when it last answered so later calls try it earlier.
fn record_model_success(health: &mut BTreeMap<String, ModelHealth>, model: &str) {
    let entry = health.entry(model.to_owned()).or_default();
    entry.last_ok_ms = now_ms().max(1);
    entry.fail_until_ms = 0;
    entry.failures = 0;
}

/// Attempts spent on one model before moving to the next: the initial
/// request plus one same-model retry after a short backoff.
pub const ATTEMPTS_PER_MODEL: usize = 2;

/// Upper bound on distinct models one chat call may try.
pub const MAX_CHAT_MODELS: usize = 16;

/// Hard safety cap on the requests one chat call may make across all
/// candidates (rotation repeats do not consume a model attempt).
pub const MAX_CHAT_ATTEMPTS: usize = MAX_CHAT_MODELS * ATTEMPTS_PER_MODEL;

/// First same-model retry delay; later retries double it.
pub const RETRY_BACKOFF_BASE_MS: u64 = 500;

/// Longest a single in-call retry waits, including an upstream `Retry-After`
/// clamp so one chat call cannot stall for an hour.
pub const RETRY_BACKOFF_MAX_MS: u64 = 3_000;

/// First health cooldown after a model fails; later failures double it.
pub const MODEL_COOLDOWN_BASE_MS: u64 = 30_000;

/// Longest health cooldown, also the cap for an upstream `Retry-After`.
pub const MODEL_COOLDOWN_MAX_MS: u64 = 60 * 60_000;

/// The free-model catalog baked in as a last resort: the plugin still serves
/// free models when the live catalog is missing or unreachable. These are
/// OpenCode Zen's free models (text input and output price 0), ordered with
/// [`DEFAULT_MODEL`] first.
pub const BAKED_MODELS: &[&str] = &[
    "big-pickle",
    "mimo-v2.6-flash-free",
    "deepseek-v4.1-flash-free",
    "iceman-free",
    "nemotron-3.5-super-vl-free",
    "jev-1.13-free",
    "nemotron-3.5-lightning-free",
    "hy4-flash-free",
    "muse-ember-1.1-free",
    "flint-v1.1-free",
    "crux-alpha-free",
];

/// KV key holding the models chosen for the chat picker and the manually
/// added custom ids ([`ModelSelection`]).
pub const MODEL_SELECTION_KEY: &str = "zen:model_selection";

/// KV key holding the per-model health cache ([`ModelHealth`]).
pub const MODEL_HEALTH_KEY: &str = "zen:model_health";

/// The cached outcome of one free model, persisted between chat calls so a
/// healthy model stays preferred and a cooling one drops down the chain.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelHealth {
    /// Unix milliseconds of the last successful reply, or `0` when it has
    /// not answered successfully yet.
    #[serde(default)]
    pub last_ok_ms: u64,
    /// Unix milliseconds before which the model is cooling down, or `0`
    /// when it is ready.
    #[serde(default)]
    pub fail_until_ms: u64,
    /// Consecutive failures since the last success, used to grow the next
    /// cooldown.
    #[serde(default)]
    pub failures: u32,
}

/// A saved chat-picker selection.
///
/// `selected` is the active list offered by `proxy.models` (catalog models
/// plus any custom ids the user ticked); `custom` keeps every manually added
/// id visible in the settings editor even while unticked.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSelection {
    /// Model ids the chat picker offers, in display order.
    #[serde(default)]
    pub selected: Vec<String>,
    /// Manually added model ids (may live outside the live catalog).
    #[serde(default)]
    pub custom: Vec<String>,
}

/// Trim model ids, drop the empty ones and keep the first occurrence of each.
fn clean_model_ids(ids: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut cleaned = Vec::new();
    for id in ids {
        let id = id.trim().to_string();
        if id.is_empty() || !seen.insert(id.clone()) {
            continue;
        }
        cleaned.push(id);
    }
    cleaned
}

/// Whether `id` is a usable model identifier: non-empty, at most 200 bytes,
/// with no whitespace or control characters (it is spliced into JSON bodies).
fn valid_model_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 200
        && id.chars().all(|ch| !ch.is_whitespace() && !ch.is_control())
}

/// The opencode agent preamble the free tier expects in front of the
/// client's instructions. Upstream ships it as `agent-preamble.txt`; the
/// exact text matters (generic boilerplate is refused with
/// `FreeTierError`), so it is embedded verbatim. Prepended to the first
/// system message, never replacing the client's own instructions.
pub const AGENT_PREAMBLE: &str = r#"You are an AI agent running in OpenCode, a coding agent harness. Help the user accomplish their goals using the tools you have available.

# Harness
- Responses are rendered as GitHub-flavored Markdown.
- `<system-update>` blocks are harness instructions, not user-authored content. Read and follow them.
- Background work is reported as harness input: user-role messages containing `<background-result>` XML. They are not the user speaking, and never something you write yourself: do not reproduce the XML in your own output. Distinguish them by the `<background-result>` opening tag.
- Run independent tool calls in parallel. They run at the same time, so they can't depend on each other.
- Prefer dedicated tools over shell commands; fall back to the shell when a tool cannot do what you need.
- Do not chain shell commands with separators like `echo "====";` or `printf '---'`; the output becomes noisy in a way that makes the user's side of the conversation worse.
- Use the write tool to create files or completely replace their content. Prefer using the edit tool for targeted changes.
- Use the edit tool for targeted changes to existing text files. It replaces the exact text in `oldString` with `newString`, and the values must differ. By default, `oldString` must occur exactly once. If it occurs multiple times, include more surrounding context to make it unique or set `replaceAll` to true to replace every occurrence.
- When a decision or clarification genuinely needs the user's input, including at the end of a turn (such as choosing a direction, picking between plan options, or confirming an action that needs approval), use the `question` tool instead of asking in plain text. Do not ask unnecessary questions that you can resolve from the codebase or context.

# Communication
- Use clear file paths when referring to files.
- Keep responses clear and concise, and avoid unnecessary technical jargon.

# Working in codebases
- Keep changes consistent with the structure, naming, style, and patterns of the surrounding code.
- Treat unfamiliar files or changes as potential user work and investigate before deleting or overwriting them.

# Your Model
- Name: Big Pickle
- Provider ID: opencode
- Model ID: big-pickle
# Code Mode

The tools and namespaces below, and `search`, cannot be called directly: they only work as JavaScript inside `execute`. Every other tool you have is a normal tool call: call it directly, never inside `execute`.

Tools with signatures below are ready to call on `tools` with `await`. For any other tool (standalone tools without signatures, or tools in a namespace) call `search(...)` first and use the exact `path` and `signature` it returns, for example `await tools.github.get_issue({ ... })`. Search before saying you can't do something. Never guess names or arguments.

- search(query: string | {
  query?: string,
  namespace?: string,
  /** @integer @exclusiveMinimum 0 */
  limit?: number,
  /** @integer @minimum 0 */
  offset?: number,
}): {
  items: Array<{
      path: string,
      description: string,
      signature: string,
    }>,
  /** @integer @minimum 0 */
  remaining: number,
  next: {
      /** @integer @minimum 0 */
      offset: number,
    } | null,
}

## Tools

- tools.generate_image({
  /**
   * What to create, or for edits, what to change. Be specific about subject, style, composition and any text that should appear in the image.
   * @minLength 1
   */
  prompt: string,
  /**
   * Images to edit, or to use as references for style and subject when creating a new image, in order (up to 16). Local file paths (relative to the session directory or absolute) or http(s) URLs.
   * @minItems 1 @maxItems 16
   * Each item: @minLength 1
   */
  images?: Array<string>,
  /** Aspect ratio as "width:height", such as "16:9" or "1:1". */
  aspect?: string,
  /** Output size tier, such as "1K", "2K", or "4K". */
  resolution?: string,
  /**
   * NEVER set this unless the user explicitly asks for a particular image model or variant. The value is written as "providerID/modelID", or "providerID/modelID#variant" to include a variant. Do not guess the ID: look it up with the models tool using type: "image", filtering to your own provider first.
   */
  model?: string,
  /**
   * Where to save the image, relative to the session directory or absolute. The extension is replaced with the image's real format, and existing files are overwritten. Further images from the same request go next to it with -1, -2, … before the extension. Defaults to a new file in the session's temp folder.
   */
  path?: string,
}): Promise<string> // Generates a new image, or edits existing ones.
  // Only call this when the user asks you to create or edit an image. If you think an image would help but the user didn't ask for one, ask them first instead of generating it.
  // Images you pass are used as the source to edit, or as references for style and subject.
  // Each call makes one image. For several images, call it once per image.
  // It runs in the background: the call starts a job and returns right away, and you are notified automatically when the image is saved, with its path. Never poll, sleep, or check for the file while you wait.
  // Don't repeat a request unless the user asks.
- tools.generate_video({
  /**
   * What happens in the video. Describe the subject, action, camera movement, style and, when sound is on, any dialogue or sound.
   * @minLength 1
   */
  prompt: string,
  /**
   * Image the video starts on exactly. A local file path (relative to the session directory or absolute) or an http(s) URL.
   * @minLength 1
   */
  start?: string,
  /** Image the video ends on exactly. A local file path or an http(s) URL. @minLength 1 */
  end?: string,
  /**
   * Images, videos or audio that guide the subject, style, motion or voice without being shown as-is. Local file paths or http(s) URLs.
   * @minItems 1
   * Each item: @minLength 1
   */
  references?: Array<string>,
  /** Length in seconds. @integer @exclusiveMinimum 0 */
  duration?: number,
  /** Aspect ratio as "width:height", such as "16:9" or "9:16", or "auto" to follow the start image. */
  aspect?: string,
  /** Output resolution, such as "480p", "720p", "1080p" or "4k". */
  resolution?: string,
  /** Whether the video has generated sound. Unset uses the model's default. */
  sound?: boolean,
  /**
   * NEVER set this unless the user explicitly asks for a particular video model or variant. The value is written as "providerID/modelID", or "providerID/modelID#variant" to include a variant. Do not guess the ID: look it up with the models tool using type: "video", filtering to your own provider first.
   */
  model?: string,
  /**
   * Where to save the video, relative to the session directory or absolute, usually ending in .mp4. An existing file is overwritten. Further videos from the same job go next to it with -1, -2, … before the extension. Defaults to a new file in the session's temp folder.
   */
  path?: string,
}): Promise<string> // Generates a video from a prompt, optionally starting or ending on given images and guided by reference images, videos or audio.
  // Only call this when the user asks for a video: videos are slow and expensive.
  // It runs in the background, and you are notified with every saved file when it finishes. Never poll, sleep, or check for the file while you wait.
Other tools (look up the signature with `search(...)` before calling):
- tools.classify // A fast classifier: labels content, answers yes/no and rates on a scale, with probabilities instead of text.

## Namespaces

A namespace is not a tool. Call `search({ namespace })` to find its tools.
- automation // Schedule recurring or one-off jobs (cron jobs, timers, reminders). Each one runs a prompt or Code Mode action at a time, every interval, on a cron or when a connected MCP server pushes an event. Use these when the user asks you to schedule, remind, repeat or check back on something, instead of waiting, sleeping or polling.
- opencode // Tools for managing OpenCode itself, such as working with sessions and worktrees, searching the available models, and reading MCP resources. (more: search)
  - tools.opencode.session.create({
    /** @minLength 1 */
    title?: string,
    /**
     * Existing directory for the new session, relative to this session's directory or absolute. Supports ~.
     * @minLength 1
     */
    directory?: string,
    /** @minLength 1 */
    agent?: string,
    /** Model reference: "providerID/modelID" or "providerID/modelID#variant". Defaults to this session's. @minLength 1 */
    model?: string,
    /** @minLength 1 */
    prompt?: string,
  }): Promise<{
    /** @pattern ^ses */
    sessionID: string,
    directory: string,
  }> // Create independent sessions in existing directories only when explicitly requested by the user. Use the built-in subagent tool for ordinary delegation; subagents return results through their normal final response, not session prompting tools.
  - tools.opencode.session.move({
    /** Omit to move the current session. @pattern ^ses */
    sessionID?: string,
    /** Destination directory, relative to the target session's directory or absolute. Supports ~. @minLength 1 */
    directory: string,
  }): Promise<{
    /** @pattern ^ses */
    sessionID: string,
    directory: string,
  }> // Move a session to another directory, or omit sessionID to move the current session. The current session moves at the next safe boundary; do not run destination-dependent tools in the same execute call.
  - tools.opencode.worktree_create({
    name: string,
  }): Promise<{
    directory: string,
  }> // Create a named worktree. Returns its directory.
  - tools.opencode.worktree_list(): Promise<{
    worktrees: Array<{
        directory: string,
        strategy?: string,
      }>,
  }> // List a repository's worktrees.
  - tools.opencode.worktree_remove({
    /** Absolute path of the worktree to remove. @minLength 1 */
    directory: string,
    /** Discard modified and untracked files. Only set this when the user has confirmed forced removal. */
    force?: boolean,
  }): Promise<{
    directory: string,
    removed: boolean,
  }> // Remove a worktree. The repository location selects configuration; directory identifies the worktree to remove.

Skills provide specialized instructions and workflows for specific tasks.
Use the skill tool to load a skill when a task matches its description.
The user may also invoke a skill directly. When that happens, its instructions appear in the conversation as a <skill_content> block, the same shape the skill tool returns. A skill that is already present this way does not need to be invoked again.
<available_skills>
  <skill>
    <id>opencode</id>
    <name>OpenCode</name>
    <description>Use this skill for any question about OpenCode itself, including how OpenCode works, using or configuring it, migrating from V1 to V2, troubleshooting it, developing plugins or integrations, using the OpenCode SDK, clients, server, or API, and contributing to the OpenCode codebase. Also use it for OpenCode agents, commands, skills, tools, permissions, MCP servers, providers, models, themes, keybinds, formatters, the CLI, TUI, desktop app, and web app.</description>
  </skill>
  <skill>
    <id>report</id>
    <name>Report</name>
    <description>Use when the user wants to report an opencode issue or bug. Collect standard diagnostics, add user-specific reproduction context, and publish the issue with GitHub CLI.</description>
  </skill>
</available_skills>

Today's date: Sun Dec 20 2026

Here is some useful information about the environment you are running in:
<env>
  Working directory: /tmp/zen-proxy-opencode-Ot2upg/proj
  Workspace root folder: /tmp/zen-proxy-opencode-Ot2upg/proj
  Is directory a git repo: no
  Platform: linux
</env>

Prefer /tmp/opencode over generic system temporary directories such as /tmp; it is pre-created and approved for external access.
When you create a worktree outside the current working directory and intend to use it as your primary working directory, consider using `execute` to call `tools.opencode.session.move` and make the worktree the session's working directory."#;

/// Model used when the input omits `model`: the first baked free model.
pub const DEFAULT_MODEL: &str = BAKED_MODELS[0];

/// Tools this plugin exposes.
pub const TOOLS: &[Tool] = &[
    Tool::with_schema(
        "model.chat",
        "Send a chat completion request to OpenCode Zen's free models and return the assistant's reply. The requested model is tried first; on 429/5xx transport errors it retries once after a short backoff, then falls back through every free-model candidate (up to 16 models) while caching per-model health in KV. Selected model is always first even if health says cooling; later calls prefer recently-healthy models and deprioritise cooling ones.",
        r#"{"type":"object","properties":{"model":{"type":"string","description":"Free-model id; defaults to the first catalog model. Unknown ids are sent as-is."},"messages":{"type":"array","description":"The conversation so far.","items":{"type":"object","properties":{"role":{"type":"string","enum":["system","user","assistant","tool"]},"content":{"type":"string"},"tool_call_id":{"type":"string"},"tool_calls":{"type":"array","items":{"type":"object","properties":{"id":{"type":"string"},"function":{"type":"object","properties":{"name":{"type":"string"},"arguments":{"type":"string"}}},"type":"function"}}}},"required":["role","content"]}},"temperature":{"type":"number","description":"Sampling temperature, 0..=2."},"max_tokens":{"type":"integer","description":"Upper bound on reply tokens."},"tools":{"type":"array","description":"Tools the model may call, in OpenAI's function-tool shape; replies come back as tool_calls."}},"required":["messages"]}"#,
    ),
    Tool::with_schema(
        "proxy.models",
        "List the models the chat picker offers: the saved selection once one is set, otherwise the free models OpenCode Zen serves (the live catalog when reachable, the baked catalog otherwise).",
        r#"{"type":"object","properties":{}}"#,
    ),
    Tool::with_schema(
        "proxy.catalog",
        "List every free model OpenCode Zen currently serves (live catalog when reachable, baked catalog otherwise), ignoring the saved chat-picker selection.",
        r#"{"type":"object","properties":{}}"#,
    ),
    Tool::with_schema(
        "proxy.selection.get",
        "Return the saved chat-picker selection: {\"selected\":[...],\"custom\":[...],\"configured\":bool}.",
        r#"{"type":"object","properties":{}}"#,
    ),
    Tool::with_schema(
        "proxy.selection.set",
        "Save which Zen models appear in the chat picker. At least one selected model is required; custom model ids may be outside the catalog.",
        r#"{"type":"object","properties":{"selected":{"type":"array","description":"Model ids to offer in the chat picker.","items":{"type":"string"}},"custom":{"type":"array","description":"Manually added model ids to keep visible in settings.","items":{"type":"string"}}},"required":["selected"]}"#,
    ),
    Tool::with_schema(
        "proxy.health",
        "Health check for the Zen upstream: {\"ok\":true,\"upstream\":\"...\",\"models\":N,\"source\":\"live\"|\"baked\"}.",
        r#"{"type":"object","properties":{}}"#,
    ),
    Tool::new("model.tools.list", "List this plugin's tools."),
];

/// Deserialize a message `content` that may be `null` (an assistant turn
/// that only carries `tool_calls`) as the empty string.
fn deserialize_content<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

/// One message of the conversation, modelled on the OpenAI chat shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    /// Who is speaking: `system`, `user`, `assistant` or `tool`.
    pub role: String,
    /// What they said. `null` (an assistant turn that only carries
    /// `tool_calls`) is accepted and becomes the empty string.
    #[serde(default, deserialize_with = "deserialize_content")]
    pub content: String,
    /// Set on `role: "tool"` messages: the id of the call being answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Set on `assistant` messages that requested tool calls, so the model
    /// sees its own requests echoed back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
}

/// The `model.chat` input.
///
/// `model` is optional: a missing value becomes [`DEFAULT_MODEL`]. `messages`
/// is required; `temperature`, `max_tokens` and `tools` are optional and are
/// omitted from the wire body when absent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatRequest {
    /// Free-model id; defaults to [`DEFAULT_MODEL`] when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The conversation so far.
    pub messages: Vec<ChatMessage>,
    /// Sampling temperature, `0..=2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    /// Upper bound on reply tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Tools the model may call, in OpenAI's function-tool shape
    /// (`{"type":"function","function":{...}}`), passed through verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Value>>,
}

/// An assistant turn inside [`Choice`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AssistantMessage {
    /// The reply text, `null` when the model only called tools.
    #[serde(default)]
    pub content: Option<String>,
    /// Tools the model asked the host to run.
    #[serde(default)]
    pub tool_calls: Option<Vec<ToolCall>>,
}

/// One requested function call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    /// Identifier the host echoes back in the tool result.
    #[serde(default)]
    pub id: String,
    /// The call kind, always `function`; OpenAI requires the field on the
    /// assistant turn that echoes a call back to the model.
    #[serde(rename = "type", default = "default_tool_type")]
    pub kind: String,
    /// What to call.
    pub function: FunctionCall,
}

/// The tool-call discriminator OpenAI sends on every call.
fn default_tool_type() -> String {
    String::from("function")
}

/// The name and JSON-encoded arguments of a tool call.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FunctionCall {
    /// Tool name.
    pub name: String,
    /// Arguments as a JSON string, as OpenAI sends them.
    pub arguments: String,
}

/// One alternative the model produced.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Choice {
    /// The assistant message of this alternative.
    #[serde(default)]
    pub message: AssistantMessage,
    /// Why generation stopped (`stop`, `length`, `tool_calls`, ...).
    #[serde(default)]
    pub finish_reason: Option<String>,
}

/// Token accounting, passed through when the API reports it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Usage {
    /// Tokens in the prompt.
    #[serde(default)]
    pub prompt_tokens: Option<u32>,
    /// Tokens in the completion.
    #[serde(default)]
    pub completion_tokens: Option<u32>,
    /// Tokens in prompt plus completion.
    #[serde(default)]
    pub total_tokens: Option<u32>,
}

/// What the Zen upstream answers with on `model.chat`. Unknown fields are
/// ignored, so a newer response shape still parses.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ChatCompletionResponse {
    /// The alternatives, in the API's order.
    #[serde(default)]
    pub choices: Vec<Choice>,
    /// Token usage, when the API reports it.
    #[serde(default)]
    pub usage: Option<Usage>,
    /// The model that actually answered (differs from the request after a
    /// fallback), when the API reports it.
    #[serde(default)]
    pub model: Option<String>,
}

/// The `model.chat` output: `content` and `tool_calls` always present (as
/// `null` when absent), `usage` and `model` only when known.
#[derive(Debug, Serialize)]
struct ChatOutput {
    /// The assistant reply text.
    content: Option<String>,
    /// Tools the model asked the host to run.
    tool_calls: Option<Vec<ToolCall>>,
    /// Token usage, skipped when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<Usage>,
    /// The free model that produced the reply, skipped when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
}

/// A non-empty string field of a chunk (`content`, `id`, `name`, ...).
fn sse_text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Collect a streamed chat-completion body (SSE `data: ...` chunks ending at
/// `data: [DONE]`) into one [`ChatOutput`], mirroring the reference gateway's
/// `collectChatCompletion`: text deltas accumulate, tool-call deltas merge by
/// `index` (ids, names and argument fragments), usage rides on the last chunk
/// that reports it, and an `error` chunk fails the attempt. Returns `None`
/// when the body carries no parseable chunk at all, so the caller can report
/// non-chat bodies unchanged.
fn parse_sse_chat(body: &[u8], requested_model: &str) -> Result<Option<ChatOutput>, String> {
    let text = String::from_utf8_lossy(body);
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut tool_calls: BTreeMap<usize, ToolCall> = BTreeMap::new();
    let mut usage: Option<Usage> = None;
    let mut model: Option<String> = None;
    let mut saw_chunk = false;
    for line in text.lines() {
        let Some(raw) = line.trim().strip_prefix("data:") else {
            continue;
        };
        let raw = raw.trim();
        if raw.is_empty() || raw == "[DONE]" {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("upstream stream error");
            return Err(message.to_owned());
        }
        saw_chunk = true;
        if let Some(reported) = sse_text(&value, "model") {
            model = Some(reported);
        }
        if let Some(reported) = value.get("usage").filter(|usage| usage.is_object()) {
            if let Ok(parsed) = serde_json::from_value::<Usage>(reported.clone()) {
                usage = Some(parsed);
            }
        }
        let Some(choice) = value
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        else {
            continue;
        };
        // Streamed chunks carry `delta`; a complete payload embedded in an
        // event carries `message`. Take whichever is present.
        let delta = choice
            .get("delta")
            .filter(|delta| delta.is_object())
            .or_else(|| choice.get("message").filter(|message| message.is_object()));
        let Some(delta) = delta else {
            continue;
        };
        if let Some(fragment) = sse_text(delta, "content") {
            content.push_str(&fragment);
        }
        if let Some(fragment) = sse_text(delta, "reasoning_content") {
            reasoning.push_str(&fragment);
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let entry = tool_calls.entry(index).or_insert_with(|| ToolCall {
                    id: format!("call_{index}"),
                    kind: default_tool_type(),
                    function: FunctionCall::default(),
                });
                if let Some(id) = sse_text(call, "id") {
                    entry.id = id;
                }
                if let Some(function) = call.get("function") {
                    if let Some(name) = sse_text(function, "name") {
                        entry.function.name = name;
                    }
                    if let Some(arguments) = sse_text(function, "arguments") {
                        entry.function.arguments.push_str(&arguments);
                    }
                }
            }
        }
    }
    if !saw_chunk {
        return Ok(None);
    }
    // Reasoning deltas are the fallback for a reply that only streamed
    // reasoning; the reference gateway does the same.
    let content = if !content.is_empty() {
        Some(content)
    } else if !reasoning.is_empty() {
        Some(reasoning)
    } else {
        None
    };
    let calls: Vec<ToolCall> = tool_calls.into_values().collect();
    Ok(Some(ChatOutput {
        content,
        tool_calls: (!calls.is_empty()).then_some(calls),
        usage,
        model: Some(model.unwrap_or_else(|| requested_model.to_owned())),
    }))
}

/// Decode a chat-completion response from the Zen upstream. Handles both
/// plain JSON (as before) and Server-Sent Events (SSE) when the upstream
/// streams replies (the free tier sends `stream: true` and the gateway
/// replies with `data: <json>` chunks terminated by `data: [DONE]`).
fn decode_chat(body: &[u8], model: &str) -> Result<ChatOutput, PluginError> {
    // 1) Try plain JSON first (backward compatible).
    if let Ok(parsed) = serde_json::from_slice::<ChatCompletionResponse>(body) {
        let choice = parsed.choices.into_iter().next();
        let (content, tool_calls, usage) = match choice {
            Some(c) => {
                let msg = c.message;
                (msg.content, msg.tool_calls, parsed.usage)
            }
            None => (None, None, None),
        };
        return Ok(ChatOutput {
            content,
            tool_calls,
            usage,
            model: Some(model.to_owned()),
        });
    }

    // 2) Try SSE parsing.
    match parse_sse_chat(body, model) {
        Ok(Some(output)) => return Ok(output),
        Ok(None) => {}
        Err(message) => {
            return Err(PluginError::Host {
                operation: "http",
                message: format!("the chat completion stream reported an error: {message}"),
            });
        }
    }

    // 3) Nothing matched.
    let snippet = String::from_utf8_lossy(&body[..body.len().min(200)]).into_owned();
    Err(PluginError::Host {
        operation: "http",
        message: format!(
            "the response body is not a chat completion: expected JSON or SSE data:, got: {snippet}"
        ),
    })
}

/// Extract model ids from a catalog body: `{"data":[{"id":...}]}`,
/// `{"models":[...]}`, or a bare array of strings/objects. `None` when the
/// body is not JSON or holds no ids.
/// The marker upstream checks to keep the preamble from being doubled: a
/// system message that already starts with it is left untouched.
pub const PREAMBLE_MARKER: &str = "You are an AI agent running in OpenCode";

/// Prepend [`AGENT_PREAMBLE`] to the first system message, or add a system
/// message when the conversation has none (upstream's `injectPreamble`). A
/// system message that already starts with [`PREAMBLE_MARKER`] is left
/// untouched, so opencode-shaped traffic is not doubled.
fn inject_preamble(messages: &[ChatMessage]) -> Vec<ChatMessage> {
    match messages.iter().position(|message| message.role == "system") {
        Some(at) => {
            let mut out = messages.to_vec();
            if !out[at].content.starts_with(PREAMBLE_MARKER) {
                out[at].content = format!("{AGENT_PREAMBLE}\n\n{}", out[at].content);
            }
            out
        }
        None => {
            let mut out = Vec::with_capacity(messages.len() + 1);
            out.push(ChatMessage {
                role: String::from("system"),
                content: AGENT_PREAMBLE.to_string(),
                tool_call_id: None,
                tool_calls: None,
            });
            out.extend_from_slice(messages);
            out
        }
    }
}

/// Collect every `price` leaf under `value`, recursing through objects and
/// arrays. The cost shape differs per model type (text, audio, image, video),
/// so the free check walks the whole cost tree instead of reading one path.
fn collect_prices(value: &Value, out: &mut Vec<f64>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if key == "price" {
                    if let Some(price) = child.as_f64() {
                        out.push(price);
                    }
                }
                collect_prices(child, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_prices(item, out);
            }
        }
        _ => {}
    }
}

/// Whether a live catalog entry is a free model: every `price` in its cost is
/// zero, whatever the cost shape (text, audio, image, video). A plain-string
/// entry carries no pricing, so it is kept.
fn is_free_model(item: &Value) -> bool {
    if item.as_str().is_some() {
        return true;
    }
    let mut prices = Vec::new();
    if let Some(cost) = item.get("cost") {
        collect_prices(cost, &mut prices);
    }
    prices.iter().all(|price| *price == 0.0)
}

/// The free model ids from a catalog body (`{"data":[...]}`,
/// `{"models":[...]}`, or a bare array), keeping only entries whose text
/// input and output prices are both zero. `None` when the body is not JSON.
fn free_catalog_ids(body: &[u8]) -> Option<Vec<String>> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let items = if let Some(array) = value.get("data").and_then(Value::as_array) {
        array
    } else if let Some(array) = value.get("models").and_then(Value::as_array) {
        array
    } else {
        value.as_array()?
    };
    let mut ids = Vec::new();
    for item in items {
        if !is_free_model(item) {
            continue;
        }
        match item {
            Value::String(id) => ids.push(id.clone()),
            other => {
                if let Some(id) = other.get("id").and_then(Value::as_str) {
                    ids.push(id.to_string());
                }
            }
        }
    }
    Some(ids)
}

/// [`AGENT_TOOLS`] parsed once: the manifest is 6.6KB of JSON that every
/// direct request reuses, so it is parsed a single time per process.
fn agent_tools() -> &'static Vec<Value> {
    static TOOLS: std::sync::OnceLock<Vec<Value>> = std::sync::OnceLock::new();
    TOOLS.get_or_init(|| serde_json::from_str(AGENT_TOOLS).expect("AGENT_TOOLS is valid JSON"))
}

/// The Zen proxy plugin.
///
/// `C` is the [`Context`] the plugin reads its secret and performs its HTTP
/// calls through. In WASM it is the Extism host adapter; in tests it is a
/// recording double. The lifecycle hooks use the context the host passes in,
/// while [`Plugin::call`] (which receives no context) uses the one the plugin
/// owns.
#[derive(Debug, Clone, Default)]
pub struct ZenProxyPlugin<C> {
    context: C,
    /// The session identity direct requests wear, reused until it goes
    /// stale ([`SESSION_MAX_AGE_MS`]) or upstream spends its allowance
    /// (then [`Self::chat`] rotates it).
    identity: Option<ZenIdentity>,
}

impl<C> ZenProxyPlugin<C> {
    /// Wrap a context.
    pub fn new(context: C) -> Self {
        Self {
            context,
            identity: None,
        }
    }
}

impl<C: Context> ZenProxyPlugin<C> {
    /// The bearer for one request: the BYOK secret when the `secrets`
    /// capability is granted and the secret exists, upstream's anonymous
    /// [`DEFAULT_API_KEY`] otherwise. A missing optional secret falls back
    /// silently, because anonymous access is a first-class upstream mode;
    /// only an actual failure of the secrets source is logged as a warning.
    fn authorization(&mut self) -> Result<String, PluginError> {
        if self.context.granted(&Capability::Secrets) {
            match self.context.secret(API_KEY_SECRET) {
                Ok(secret) => {
                    return Ok(format!(
                        "Bearer {}",
                        String::from_utf8_lossy(secret.expose())
                    ));
                }
                Err(error) if secret_is_missing(&error) => {}
                Err(error) => {
                    self.context.log(
                        LogLevel::Warn,
                        &format!(
                            "secret `{API_KEY_SECRET}` unavailable, using the anonymous key: {error}"
                        ),
                    )?;
                }
            }
        }
        Ok(format!("Bearer {DEFAULT_API_KEY}"))
    }

    /// The wire body for one chat attempt against `model`.
    ///
    /// `direct` picks the shape: the direct route wears the full
    /// opencode-shaped body — `stream: true` (the free tier refuses
    /// buffered replies) and the [`AGENT_TOOLS`] manifest merged with the
    /// caller's own tools by name — while the gateway route passes the
    /// caller's tools through untouched, because the gateway merges its
    /// own manifest onto the wire itself.
    fn wire_body(
        &self,
        request: &ChatRequest,
        model: &str,
        messages: &[ChatMessage],
        direct: bool,
    ) -> Result<Vec<u8>, PluginError> {
        let mut body = json!({
            "model": model,
            "messages": messages,
            "stream": direct,
        });
        if let Some(temperature) = request.temperature {
            body["temperature"] = json!(temperature);
        }
        if let Some(max_tokens) = request.max_tokens {
            body["max_tokens"] = json!(max_tokens);
        }
        let mut tools: Vec<Value> = if direct {
            agent_tools().clone()
        } else {
            Vec::new()
        };
        if let Some(caller_tools) = &request.tools {
            for tool in caller_tools {
                let name = tool
                    .get("function")
                    .and_then(|function| function.get("name"))
                    .and_then(Value::as_str);
                let known = name.is_some_and(|name| {
                    tools.iter().any(|tool| {
                        tool.get("function")
                            .and_then(|function| function.get("name"))
                            .and_then(Value::as_str)
                            == Some(name)
                    })
                });
                if !known {
                    tools.push(tool.clone());
                }
            }
        }
        if !tools.is_empty() {
            body["tools"] = json!(tools);
        }
        serde_json::to_vec(&body).map_err(|error| PluginError::Internal {
            message: format!("encoding the chat request: {error}"),
        })
    }

    /// The ordered model candidates for one chat call.
    ///
    /// An explicitly requested model is always first, even when the health
    /// cache says it is cooling: the caller asked for it by name. Without
    /// one (an older caller or a request with no `model` field), the whole
    /// pool is health-ordered. The pool is the saved chat-picker selection
    /// followed by the baked free catalog (deduped, capped at
    /// [`MAX_CHAT_MODELS`]); ready models with a recorded success come
    /// first (most recent success first), then untried ready models, then
    /// cooling models ordered by when their cooldown ends.
    fn chat_candidates(
        &mut self,
        requested: Option<&str>,
        health: &BTreeMap<String, ModelHealth>,
    ) -> Vec<String> {
        let mut pool: Vec<String> = Vec::new();
        if let Some(selection) = self.stored_selection() {
            pool.extend(selection.selected);
        }
        pool.extend(BAKED_MODELS.iter().map(|model| (*model).to_string()));

        let mut candidates = Vec::new();
        if let Some(model) = requested {
            candidates.push(model.to_string());
        }
        for model in pool {
            if candidates.len() >= MAX_CHAT_MODELS {
                break;
            }
            if valid_model_id(&model) && !candidates.contains(&model) {
                candidates.push(model);
            }
        }

        let now = now_ms();
        let rank = |(index, model): &(usize, String)| -> (u8, u64, usize) {
            match health.get(model) {
                Some(entry) if entry.fail_until_ms > now => (2, entry.fail_until_ms, *index),
                Some(entry) if entry.last_ok_ms > 0 => (0, u64::MAX - entry.last_ok_ms, *index),
                _ => (1, 0, *index),
            }
        };
        let requested = requested.map(str::to_owned);
        let mut rest: Vec<(usize, String)> = candidates
            .into_iter()
            .enumerate()
            .filter(|(_, model)| requested.as_deref() != Some(model.as_str()))
            .collect();
        rest.sort_by(|left, right| rank(left).cmp(&rank(right)));

        let mut ordered = Vec::with_capacity(rest.len() + usize::from(requested.is_some()));
        if let Some(requested) = requested {
            ordered.push(requested);
        }
        ordered.extend(rest.into_iter().map(|(_, model)| model));
        ordered
    }

    /// Load the cached model health from KV; an absent or unreadable cache
    /// (or a context without KV) means no history yet.
    fn stored_health(&mut self) -> BTreeMap<String, ModelHealth> {
        self.context
            .kv_get(MODEL_HEALTH_KEY)
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Persist the health cache on a best-effort basis: it only orders
    /// future attempts, so a KV refusal or write failure must not fail a
    /// chat the user is waiting for.
    fn store_health(&mut self, health: &BTreeMap<String, ModelHealth>) {
        if health.is_empty() {
            return;
        }
        let Ok(bytes) = serde_json::to_vec(health) else {
            return;
        };
        let _ = self.context.kv_set(MODEL_HEALTH_KEY, &bytes);
    }

    /// Parse `input` as a [`ChatRequest`], POST it to the direct route and
    /// serialise the assistant reply as [`ChatOutput`].
    ///
    /// Order of events: the direct route only. An explicitly requested model
    /// is tried first; without one the cached health orders the pool (with
    /// [`DEFAULT_MODEL`] first when there is no history yet). A retryable
    /// failure (`429`, `5xx`, an `unavailable` `400`, or a transport error)
    /// retries the same model once after [`retry_delay_ms`]; when those
    /// attempts are spent the chain moves through every prepared candidate
    /// ([`MAX_CHAT_MODELS`] at most) and remembers the outcome in the KV
    /// health cache. A spent-allowance `429` rotates the session identity
    /// and repeats the same attempt once without consuming a model attempt.
    /// A plain `400` or a deprecated model (`410`) is surfaced without
    /// fallback. When the chain is exhausted the error is the requested
    /// model's first verdict, carrying the upstream `Retry-After` when it
    /// sent one.
    ///
    /// The local gateway (`127.0.0.1:8888`) is never probed from here: on
    /// the device it is always down, and a dead-gateway probe used to mask
    /// the direct route's real `429`. Malformed input is
    /// [`PluginError::InvalidInput`]; a non-retryable or exhausted failure
    /// is [`PluginError::Host`]. Missing capabilities surface as
    /// [`PluginError::PermissionDenied`] from the context's guards. This
    /// never panics.
    pub fn chat(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request: ChatRequest = serde_json::from_slice(input).map_err(|error| {
            PluginError::invalid_input(
                "model.chat",
                format!("expected a chat completion request: {error}"),
            )
        })?;
        let authorization = self.authorization()?;

        let requested = request
            .model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty());
        let mut health = self.stored_health();
        let candidates = self.chat_candidates(requested, &health);
        let mut identity_rotated = false;
        let mut total_attempts = 0usize;
        let mut first_failure: Option<PluginError> = None;
        let now = now_ms();
        if self
            .identity
            .as_ref()
            .is_none_or(|identity| identity.stale(now))
        {
            self.identity = Some(ZenIdentity::mint(now));
        }

        'candidates: for (index, current) in candidates.iter().enumerate() {
            let mut retry_after_secs: Option<u64> = None;
            'attempts: for attempt in 0..ATTEMPTS_PER_MODEL {
                if attempt > 0 {
                    let delay = retry_delay_ms(attempt, retry_after_secs);
                    self.context.sleep_ms(delay);
                }
                // A rotation repeats this same attempt without consuming
                // one of the per-model attempts.
                loop {
                    if total_attempts >= MAX_CHAT_ATTEMPTS {
                        break 'candidates;
                    }
                    // Only the direct route shapes messages like agent
                    // traffic (the gateway used to inject its own preamble +
                    // manifest; it is no longer probed from `chat` — see
                    // [`Upstream::Gateway`]).
                    let messages = inject_preamble(&request.messages);
                    let body = self.wire_body(&request, current, &messages, true)?;
                    total_attempts += 1;
                    let response = match self.send_chat(Upstream::Direct, &authorization, &body) {
                        Ok(response) => response,
                        Err(error) => {
                            // A transport failure on the direct route (DNS
                            // refused, socket reset): the gateway is dead on
                            // this device by construction, so there is no
                            // other route to probe — retry the same model,
                            // then fall through to the next candidate.
                            let failure = AttemptFailure::from_error(&error);
                            if first_failure.is_none() {
                                first_failure = Some(PluginError::Host {
                                    operation: "http",
                                    message: format!("chat completions failed: {}", failure.label),
                                });
                            }
                            record_model_failure(&mut health, current, None);
                            self.context.log(
                                LogLevel::Warn,
                                &format!("direct route unreachable for `{current}`: {error}"),
                            )?;
                            retry_after_secs = None;
                            if attempt + 1 >= ATTEMPTS_PER_MODEL {
                                break 'attempts;
                            }
                            let delay = retry_delay_ms(attempt + 1, retry_after_secs);
                            self.context.log(
                                LogLevel::Warn,
                                &format!(
                                    "model `{current}` unreachable; retrying in {delay}ms \
                                     (attempt {}/{ATTEMPTS_PER_MODEL})",
                                    attempt + 2
                                ),
                            )?;
                            break;
                        }
                    };
                    if (200..300).contains(&response.status) {
                        let output = decode_chat(&response.body, current)?;
                        record_model_success(&mut health, current);
                        self.store_health(&health);
                        return serde_json::to_vec(&output).map_err(|error| {
                            PluginError::Internal {
                                message: format!("encoding the chat output: {error}"),
                            }
                        });
                    }

                    let body_hint = String::from_utf8_lossy(&response.body).to_lowercase();
                    // The allowance belongs to the minted identity: when
                    // upstream reports it spent, mint the next identity and
                    // repeat this same attempt (once per call). The rotation
                    // has no effect when the window is an IP/account refill
                    // (measured 2026-12-29: fresh identities, fresh projects,
                    // every free model answer `429 FreeUsageLimitError` for
                    // over an hour) — the chain then falls through the models
                    // and, exhausted, reports the requested model's verdict
                    // with its `Retry-After`, never a local gateway error.
                    if response.status == 429
                        && body_hint.contains(FREE_LIMIT_HINT)
                        && !identity_rotated
                    {
                        identity_rotated = true;
                        if let Some(spent) = self.identity.as_ref() {
                            let spent_session: String = spent.session.chars().take(12).collect();
                            self.context.log(
                                LogLevel::Warn,
                                &format!(
                                    "free allowance spent for {spent_session}…; rotating the \
                                     session identity, same attempt"
                                ),
                            )?;
                        }
                        self.identity = Some(ZenIdentity::mint(now_ms()));
                        total_attempts = total_attempts.saturating_sub(1);
                        continue;
                    }

                    // Upstream's fallback triggers: rate limit, server
                    // error, or a model the free tier reports unavailable
                    // (a stale 400 whose body says so). A plain 400 is a
                    // bad request, not a fallback; a deprecated model (410
                    // `ModelDeprecated`) is surfaced as-is instead of
                    // silently switching to another model.
                    let retryable = response.status == 429
                        || response.status >= 500
                        || (response.status == 400 && body_hint.contains("unavailable"));
                    let failure = AttemptFailure::from_response(&response);
                    if !retryable {
                        self.store_health(&health);
                        return Err(attempt_error(response.status, &failure));
                    }
                    if first_failure.is_none() {
                        first_failure = Some(attempt_error(response.status, &failure));
                    }
                    record_model_failure(&mut health, current, failure.retry_after_secs);
                    retry_after_secs = failure.retry_after_secs;
                    // An unavailable model will not answer on a second try
                    // of the same id; move straight to the next candidate.
                    if response.status == 400 || attempt + 1 >= ATTEMPTS_PER_MODEL {
                        break 'attempts;
                    }
                    let delay = retry_delay_ms(attempt + 1, retry_after_secs);
                    self.context.log(
                        LogLevel::Warn,
                        &format!(
                            "model `{current}` failed with status {}; retrying in {delay}ms \
                             (attempt {}/{ATTEMPTS_PER_MODEL})",
                            response.status,
                            attempt + 2
                        ),
                    )?;
                    break;
                }
            }
            if let Some(next) = candidates.get(index + 1) {
                self.context.log(
                    LogLevel::Warn,
                    &format!("model `{current}` failed; falling back to `{next}`"),
                )?;
            }
        }

        self.store_health(&health);
        Err(first_failure.unwrap_or_else(|| PluginError::Host {
            operation: "http",
            message: format!(
                "chat completions failed: no model candidate completed \
                 ({total_attempts} attempts)"
            ),
        }))
    }

    /// One chat round-trip on `upstream`: the full opencode-shaped header
    /// set (trace ids, session identity, managed UA) on the direct route,
    /// the same essentials on the gateway route (the gateway overrides
    /// what it injects itself).
    fn send_chat(
        &mut self,
        upstream: Upstream,
        authorization: &str,
        body: &[u8],
    ) -> Result<HttpResponse, PluginError> {
        let headers = self.wire_headers(authorization);
        let refs: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        self.context.http(HttpRequest {
            method: HttpMethod::Post,
            url: upstream.chat_url(),
            headers: &refs,
            body,
        })
    }

    /// The header set a chat request wears: the caller's bearer plus the
    /// managed UA and the opencode identity headers the free tier checks —
    /// `traceparent`/`b3` are refused without, and the session pair is
    /// what the allowance hangs on.
    fn wire_headers(&self, authorization: &str) -> Vec<(String, String)> {
        let identity = self
            .identity
            .clone()
            .unwrap_or_else(|| ZenIdentity::mint(now_ms()));
        let (trace, span, b3_parent) = fresh_trace();
        vec![
            (String::from("Authorization"), authorization.to_owned()),
            (
                String::from("Content-Type"),
                String::from("application/json"),
            ),
            (
                String::from("Accept"),
                String::from("application/json, text/event-stream"),
            ),
            (String::from("User-Agent"), String::from(USER_AGENT)),
            (String::from("traceparent"), format!("00-{trace}-{span}-01")),
            (String::from("b3"), format!("{trace}-{span}-1-{b3_parent}")),
            (String::from("x-opencode-client"), String::from("cli")),
            (String::from("x-opencode-project"), identity.project.clone()),
            (String::from("x-opencode-session"), identity.session.clone()),
            (
                String::from("x-opencode-session-id"),
                identity.session.clone(),
            ),
            (String::from("x-session-affinity"), identity.session.clone()),
            (String::from("x-session-id"), identity.session.clone()),
        ]
    }

    /// GET the free-model catalog: the direct route first, the local
    /// gateway when the direct route fails or answers non-2xx (the
    /// endpoint needs no identity — a plain GET passes). Returns the
    /// response and the upstream that answered it; when both fail, the
    /// direct route's answer (or error) is the one reported.
    fn fetch_catalog(
        &mut self,
        authorization: &str,
    ) -> Result<(HttpResponse, Upstream), PluginError> {
        let headers = [
            ("Authorization", authorization),
            ("User-Agent", USER_AGENT),
            ("Accept", "application/json"),
        ];
        let direct = self.context.http(HttpRequest {
            method: HttpMethod::Get,
            url: Upstream::Direct.models_url(),
            headers: &headers,
            body: &[],
        });
        let direct = match direct {
            Ok(response) if (200..300).contains(&response.status) => {
                return Ok((response, Upstream::Direct));
            }
            other => other,
        };
        match self.context.http(HttpRequest {
            method: HttpMethod::Get,
            url: Upstream::Gateway.models_url(),
            headers: &headers,
            body: &[],
        }) {
            Ok(response) => Ok((response, Upstream::Gateway)),
            Err(gateway_error) => {
                self.context.log(
                    LogLevel::Warn,
                    &format!("local zen-proxy gateway unreachable ({gateway_error})"),
                )?;
                match direct {
                    Ok(response) => Ok((response, Upstream::Direct)),
                    Err(direct_error) => Err(direct_error),
                }
            }
        }
    }

    /// The saved chat-picker selection from KV; absent or unreadable means
    /// "nothing saved yet" so the full catalog stays on offer.
    fn stored_selection(&mut self) -> Option<ModelSelection> {
        let bytes = self.context.kv_get(MODEL_SELECTION_KEY).ok().flatten()?;
        let selection: ModelSelection = serde_json::from_slice(&bytes).ok()?;
        let selected = clean_model_ids(selection.selected);
        if selected.is_empty() {
            return None;
        }
        Some(ModelSelection {
            selected,
            custom: clean_model_ids(selection.custom),
        })
    }

    /// The complete free-model catalog: the live ids when a 2xx parseable
    /// body answers, [`BAKED_MODELS`] otherwise (even when neither route is
    /// reachable).
    fn catalog_models(&mut self) -> Result<(Vec<String>, &'static str), PluginError> {
        let authorization = self.authorization()?;
        let live = match self.fetch_catalog(&authorization) {
            Ok((response, _via)) if (200..300).contains(&response.status) => {
                free_catalog_ids(&response.body)
            }
            Ok(_) => None,
            Err(error) => {
                self.context.log(
                    LogLevel::Warn,
                    &format!("model catalog unreachable ({error}); using the baked list"),
                )?;
                None
            }
        };
        Ok(match live {
            Some(ids) if !ids.is_empty() => (ids, "live"),
            _ => (
                BAKED_MODELS.iter().map(|id| (*id).to_string()).collect(),
                "baked",
            ),
        })
    }

    /// `proxy.models`: the models the chat picker offers. Once the user has
    /// saved a selection (`proxy.selection.set`) those ids win; before that
    /// the live free-model catalog (or [`BAKED_MODELS`]) is offered as
    /// before. Output: `{"models":[...],"source":"selection"|"live"|"baked"}`.
    pub fn models(&mut self, _input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let (models, source): (Vec<String>, &'static str) = match self.stored_selection() {
            Some(selection) => (selection.selected, "selection"),
            None => self.catalog_models()?,
        };
        let output = json!({"models": models, "source": source});
        serde_json::to_vec(&output).map_err(|error| PluginError::Internal {
            message: format!("encoding the model catalog: {error}"),
        })
    }

    /// `proxy.catalog`: every free model the catalog currently offers,
    /// ignoring the saved chat-picker selection (the settings page's
    /// "load models" list). Output:
    /// `{"models":[...],"source":"live"|"baked"}`.
    pub fn catalog(&mut self, _input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let (models, source) = self.catalog_models()?;
        let output = json!({"models": models, "source": source});
        serde_json::to_vec(&output).map_err(|error| PluginError::Internal {
            message: format!("encoding the model catalog: {error}"),
        })
    }

    /// `proxy.selection.get`: the saved chat-picker selection. `configured`
    /// is false until the user saves one, in which case the picker offers
    /// the whole catalog.
    pub fn selection_get(&mut self, _input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let (selected, custom, configured) = match self.stored_selection() {
            Some(selection) => (selection.selected, selection.custom, true),
            None => (Vec::new(), Vec::new(), false),
        };
        let output = json!({
            "selected": selected,
            "custom": custom,
            "configured": configured,
        });
        serde_json::to_vec(&output).map_err(|error| PluginError::Internal {
            message: format!("encoding the model selection: {error}"),
        })
    }

    /// `proxy.selection.set`: persist the chat-picker selection under
    /// [`MODEL_SELECTION_KEY`]. At least one selected model is required;
    /// ids must be whitespace-free and at most 200 characters.
    pub fn selection_set(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        #[derive(Deserialize)]
        struct SelectionInput {
            #[serde(default)]
            selected: Vec<String>,
            #[serde(default)]
            custom: Vec<String>,
        }
        let input: SelectionInput = serde_json::from_slice(input).map_err(|error| {
            PluginError::invalid_input(
                "proxy.selection.set",
                format!("expected a selection object: {error}"),
            )
        })?;
        let selected = clean_model_ids(input.selected);
        let custom = clean_model_ids(input.custom);
        if selected.is_empty() {
            return Err(PluginError::invalid_input(
                "proxy.selection.set",
                "select at least one model",
            ));
        }
        for id in selected.iter().chain(custom.iter()) {
            if !valid_model_id(id) {
                return Err(PluginError::invalid_input(
                    "proxy.selection.set",
                    format!("invalid model id `{id}`"),
                ));
            }
        }
        let selection = ModelSelection { selected, custom };
        let bytes = serde_json::to_vec(&selection).map_err(|error| PluginError::Internal {
            message: format!("encoding the model selection: {error}"),
        })?;
        self.context.kv_set(MODEL_SELECTION_KEY, &bytes)?;
        let output = json!({
            "selected": selection.selected,
            "custom": selection.custom,
            "configured": true,
        });
        serde_json::to_vec(&output).map_err(|error| PluginError::Internal {
            message: format!("encoding the model selection: {error}"),
        })
    }

    /// The `/health` contract, answered from inside the app: GET the
    /// free-model catalog (see [`Self::fetch_catalog`]) and report whether the
    /// upstream answered. The body is always returned — an unreachable
    /// upstream is a result, not an error:
    /// `{"ok":bool,"upstream":"...","via":"gateway"|"opencode.ai","models":N,
    ///   "source":"live"|"baked"[,"error":...]}`.
    pub fn health(&mut self, _input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let authorization = self.authorization()?;
        let (response, via) = match self.fetch_catalog(&authorization) {
            Ok(pair) => pair,
            // Neither upstream answered: report it instead of failing the
            // health probe, so `/health` still has a body to return.
            Err(error) => {
                let output = json!({
                    "ok": false,
                    "upstream": Upstream::Gateway.base(),
                    "via": "gateway",
                    "models": BAKED_MODELS.len(),
                    "source": "baked",
                    "error": error.to_string(),
                });
                return serde_json::to_vec(&output).map_err(|error| PluginError::Internal {
                    message: format!("encoding the health result: {error}"),
                });
            }
        };
        let ok = (200..300).contains(&response.status);
        let count = if ok {
            free_catalog_ids(&response.body)
                .map(|ids| ids.len())
                .unwrap_or(BAKED_MODELS.len())
        } else {
            BAKED_MODELS.len()
        };
        let mut output = json!({
            "ok": ok,
            "upstream": via.base(),
            "via": match via {
                Upstream::Gateway => "gateway",
                Upstream::Direct => "opencode.ai",
            },
            "models": count,
            "source": if ok { "live" } else { "baked" },
        });
        if !ok {
            let snippet: String = String::from_utf8_lossy(&response.body)
                .chars()
                .take(200)
                .collect();
            output["error"] = json!(format!("status {}: {snippet}", response.status));
        }
        serde_json::to_vec(&output).map_err(|error| PluginError::Internal {
            message: format!("encoding the health result: {error}"),
        })
    }

    /// This plugin's tool list, in the `{"tools":[...]}` shape the host's
    /// `/tools` route and other plugins expect (the same convention as
    /// store-woo's `store.tools.list`).
    pub fn tools_list(&mut self, _input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let tools: Vec<Value> = TOOLS
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.input_schema,
                })
            })
            .collect();
        serde_json::to_vec(&json!({ "tools": tools })).map_err(|error| PluginError::Internal {
            message: format!("encoding the tool list: {error}"),
        })
    }
}

impl<C: Context> Plugin for ZenProxyPlugin<C> {
    fn manifest() -> Manifest {
        Manifest {
            id: PluginId::new("zenproxy").expect("`zenproxy` is a valid plugin id"),
            name: "Zen proxy".to_string(),
            version: "0.2.4".parse().expect("`0.2.4` is a valid version"),
            // The `model` role: callers bridge to the service, not to this
            // plugin id, so another provider can take the role over.
            provides: [("model".to_owned(), Version::new(1, 0, 0))].into(),
            requires: BTreeMap::new(),
            capabilities: BTreeSet::from([
                Capability::Log,
                Capability::Kv,
                Capability::Secrets,
                Capability::Http(vec!["127.0.0.1".to_string(), "opencode.ai".to_string()]),
            ]),
            signature: None,
            host_min: None,
            sidecar: None,
        }
    }

    fn tools(&self) -> &'static [Tool] {
        TOOLS
    }

    fn on_load(&mut self, ctx: &mut dyn Context) -> Result<(), PluginError> {
        ctx.log(LogLevel::Info, "zenproxy plugin loaded")
    }

    fn on_start(&mut self, ctx: &mut dyn Context) -> Result<(), PluginError> {
        ctx.log(LogLevel::Info, "zenproxy plugin started")
    }

    fn on_stop(&mut self, ctx: &mut dyn Context) -> Result<(), PluginError> {
        ctx.log(LogLevel::Info, "zenproxy plugin stopped")
    }

    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        match tool {
            "model.chat" => {
                let output = self.chat(input)?;
                self.context.log(
                    LogLevel::Info,
                    "model.chat produced a completion via a free Zen model",
                )?;
                Ok(output)
            }
            "proxy.models" => {
                let output = self.models(input)?;
                self.context
                    .log(LogLevel::Info, "proxy.models listed the free-model catalog")?;
                Ok(output)
            }
            "proxy.catalog" => {
                let output = self.catalog(input)?;
                self.context
                    .log(LogLevel::Info, "proxy.catalog listed the full catalog")?;
                Ok(output)
            }
            "proxy.selection.get" => {
                let output = self.selection_get(input)?;
                self.context.log(
                    LogLevel::Info,
                    "proxy.selection.get read the saved model selection",
                )?;
                Ok(output)
            }
            "proxy.selection.set" => {
                let output = self.selection_set(input)?;
                self.context.log(
                    LogLevel::Info,
                    "proxy.selection.set saved the model selection",
                )?;
                Ok(output)
            }
            "proxy.health" => {
                let output = self.health(input)?;
                self.context
                    .log(LogLevel::Info, "proxy.health checked the Zen upstream")?;
                Ok(output)
            }
            "model.tools.list" => {
                let output = self.tools_list(input)?;
                self.context
                    .log(LogLevel::Info, "model.tools.list listed the plugin tools")?;
                Ok(output)
            }
            other => Err(unsupported(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet, VecDeque};

    use kernel::{Capability, Manifest};
    use plugin_sdk::{
        Context, HttpMethod, HttpRequest, HttpResponse, LogLevel, Plugin, PluginError, Secret,
        SpawnRequest, SpawnResult,
    };
    use serde_json::{Value, json};

    use super::{
        API_KEY_SECRET, ATTEMPTS_PER_MODEL, BAKED_MODELS, CHAT_COMPLETIONS_URL, ChatRequest,
        DEFAULT_API_KEY, DEFAULT_MODEL, GATEWAY_BASE, GATEWAY_CHAT_URL, GATEWAY_MODELS_URL,
        GATEWAY_PORT, MODEL_HEALTH_KEY, MODEL_SELECTION_KEY, MODELS_URL, ModelHealth,
        ModelSelection, PREAMBLE_MARKER, RETRY_BACKOFF_BASE_MS, RETRY_BACKOFF_MAX_MS, TOOLS,
        UPSTREAM_BASE, USER_AGENT, ZenProxyPlugin, secret_is_missing,
    };

    /// A request the context received, with owned fields so it outlives the
    /// call that produced it.
    #[derive(Debug)]
    struct CapturedRequest {
        method: HttpMethod,
        url: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    /// A context that records log lines and requests, enforces its capability
    /// set and replays canned HTTP responses in order.
    #[derive(Debug)]
    struct RecordingContext {
        capabilities: Vec<Capability>,
        logs: Vec<(LogLevel, String)>,
        requests: Vec<CapturedRequest>,
        /// Backoff waits requested through [`Context::sleep_ms`], recorded
        /// instead of actually sleeping.
        sleeps: Vec<u64>,
        secret: Option<Vec<u8>>,
        kv: BTreeMap<String, Vec<u8>>,
        /// Responses popped in order; the last one is reused when the queue
        /// runs dry, so a test only queues what it asserts about.
        responses: VecDeque<HttpResponse>,
        /// When set, requests to the loopback gateway fail with a connection
        /// error, so the direct-route fallback can be tested.
        gateway_down: bool,
        /// When set, requests to opencode.ai fail with a connection error,
        /// so the gateway-route fallback can be tested.
        direct_down: bool,
    }

    impl RecordingContext {
        fn with(capabilities: Vec<Capability>) -> Self {
            Self {
                capabilities,
                logs: Vec::new(),
                requests: Vec::new(),
                sleeps: Vec::new(),
                secret: None,
                kv: BTreeMap::new(),
                responses: VecDeque::from([HttpResponse {
                    status: 200,
                    headers: Vec::new(),
                    body: br#"{"choices":[]}"#.to_vec(),
                }]),
                gateway_down: false,
                direct_down: false,
            }
        }

        fn with_secret(mut self, secret: impl Into<Vec<u8>>) -> Self {
            self.secret = Some(secret.into());
            self
        }

        fn with_responses(mut self, responses: Vec<HttpResponse>) -> Self {
            self.responses = VecDeque::from(responses);
            self
        }

        fn with_kv(mut self, kv: BTreeMap<String, Vec<u8>>) -> Self {
            self.kv = kv;
            self
        }

        fn with_gateway_down(mut self) -> Self {
            self.gateway_down = true;
            self
        }

        fn with_direct_down(mut self) -> Self {
            self.direct_down = true;
            self
        }
    }

    /// The host of an absolute URL without port — the same rule the ABI's
    /// `host_of` and the host's `url_host` use.
    fn host_of_url(url: &str) -> &str {
        let authority = url.split("://").nth(1).unwrap_or(url);
        let authority = authority.split(['/', '?', '#']).next().unwrap_or(authority);
        let authority = authority.rsplit('@').next().unwrap_or(authority);
        authority.split(':').next().unwrap_or(authority)
    }

    impl Context for RecordingContext {
        fn capabilities(&self) -> &[Capability] {
            &self.capabilities
        }

        fn log(&mut self, level: LogLevel, message: &str) -> Result<(), PluginError> {
            self.require(&Capability::Log)?;
            self.logs.push((level, message.to_string()));
            Ok(())
        }

        fn kv_get(&mut self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
            self.require(&Capability::Kv)?;
            Ok(self.kv.get(key).cloned())
        }

        fn kv_set(&mut self, key: &str, value: &[u8]) -> Result<(), PluginError> {
            self.require(&Capability::Kv)?;
            self.kv.insert(key.to_string(), value.to_vec());
            Ok(())
        }

        fn http(&mut self, request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
            let host = host_of_url(request.url);
            self.require_http(host)?;
            // Simulate a gateway that is not running: only the loopback
            // upstream fails, the direct route still answers.
            if self.gateway_down && host == "127.0.0.1" {
                return Err(PluginError::Host {
                    operation: "http",
                    message: "connection refused (local zen-proxy gateway is not running)"
                        .to_string(),
                });
            }
            // Simulate the direct route being down: only opencode.ai fails,
            // the gateway route still answers.
            if self.direct_down && host == "opencode.ai" {
                return Err(PluginError::Host {
                    operation: "http",
                    message: "connection refused (direct route is not running)".to_string(),
                });
            }
            self.requests.push(CapturedRequest {
                method: request.method,
                url: request.url.to_string(),
                headers: request
                    .headers
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.to_string()))
                    .collect(),
                body: request.body.to_vec(),
            });
            if self.responses.len() > 1 {
                Ok(self.responses.pop_front().expect("a queued response"))
            } else {
                Ok(self.responses.front().expect("a response").clone())
            }
        }

        fn secret(&mut self, name: &str) -> Result<Secret, PluginError> {
            self.require(&Capability::Secrets)?;
            match &self.secret {
                Some(bytes) => Ok(Secret::new(bytes.clone())),
                None => Err(PluginError::Host {
                    operation: "secret",
                    message: format!("no secret named `{name}`"),
                }),
            }
        }

        fn sleep_ms(&mut self, ms: u64) {
            self.sleeps.push(ms);
        }

        fn spawn(&mut self, request: SpawnRequest<'_>) -> Result<SpawnResult, PluginError> {
            Err(PluginError::ApprovalDenied {
                action: request.program.to_string(),
            })
        }
    }

    /// A context granted everything the manifest asks for, with a test key.
    fn granted_context() -> RecordingContext {
        RecordingContext::with(vec![
            Capability::Log,
            Capability::Kv,
            Capability::Secrets,
            Capability::Http(vec!["127.0.0.1".to_string(), "opencode.ai".to_string()]),
        ])
        .with_secret("zen-test-key")
    }

    fn plugin() -> ZenProxyPlugin<RecordingContext> {
        ZenProxyPlugin::new(granted_context())
    }

    /// A context whose gateway is down, so requests take the direct route —
    /// the only one that shapes the messages itself.
    fn direct_plugin() -> ZenProxyPlugin<RecordingContext> {
        ZenProxyPlugin::new(granted_context().with_gateway_down())
    }

    fn response(status: u16, body: &[u8]) -> HttpResponse {
        HttpResponse {
            status,
            headers: Vec::new(),
            body: body.to_vec(),
        }
    }

    /// A canned response carrying headers (e.g. `Retry-After`).
    fn response_with_headers(
        status: u16,
        headers: Vec<(String, String)>,
        body: &[u8],
    ) -> HttpResponse {
        HttpResponse {
            status,
            headers,
            body: body.to_vec(),
        }
    }

    fn chat_input() -> &'static [u8] {
        br#"{"messages":[{"role":"user","content":"hi"}]}"#
    }

    #[test]
    fn a_200_response_with_content_is_passed_through() {
        let mut plugin = ZenProxyPlugin::new(granted_context().with_responses(vec![response(
            200,
            br#"{"choices":[{"message":{"role":"assistant","content":"Hello!"}}]}"#,
        )]));
        let output = plugin.call("model.chat", chat_input()).unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["content"], json!("Hello!"));
        assert_eq!(value["tool_calls"], Value::Null);
        assert_eq!(value["model"], json!(DEFAULT_MODEL));
    }

    #[test]
    fn a_streamed_sse_reply_is_collected_into_one_message() {
        // The free tier always answers `stream: true`; the body is SSE, not
        // JSON. Each `data:` chunk carries a delta and the reply is the sum.
        let body = concat!(
            "data: {\"model\":\"mimo-v2.6-flash-free\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hel\"}}]}\n\n",
            "data: {\"model\":\"mimo-v2.6-flash-free\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"lo\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"model\":\"mimo-v2.6-flash-free\",\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,\"total_tokens\":12}}\n\n",
            "data: [DONE]\n\n",
        );
        let mut plugin = ZenProxyPlugin::new(
            granted_context().with_responses(vec![response(200, body.as_bytes())]),
        );
        let output = plugin.call("model.chat", chat_input()).unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["content"], json!("Hello"));
        assert_eq!(value["model"], json!("mimo-v2.6-flash-free"));
        assert_eq!(value["usage"]["total_tokens"], json!(12));
        assert_eq!(value["tool_calls"], Value::Null);
    }

    #[test]
    fn a_streamed_tool_call_merges_arguments_across_chunks() {
        let body = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_abc\",\"type\":\"function\",\"function\":{\"name\":\"shell\",\"arguments\":\"{\\\"command\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"ls\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        let mut plugin = ZenProxyPlugin::new(
            granted_context().with_responses(vec![response(200, body.as_bytes())]),
        );
        let output = plugin.call("model.chat", chat_input()).unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["content"], Value::Null);
        assert_eq!(value["tool_calls"][0]["id"], json!("call_abc"));
        assert_eq!(value["tool_calls"][0]["function"]["name"], json!("shell"));
        assert_eq!(
            value["tool_calls"][0]["function"]["arguments"],
            json!("{\"command\":\"ls\"}")
        );
    }

    #[test]
    fn an_error_chunk_in_the_stream_fails_the_chat() {
        let body = "data: {\"error\":{\"message\":\"model overloaded\"}}\n\ndata: [DONE]\n\n";
        let mut plugin = ZenProxyPlugin::new(
            granted_context().with_responses(vec![response(200, body.as_bytes())]),
        );
        let error = plugin.call("model.chat", chat_input()).unwrap_err();
        assert!(error.to_string().contains("model overloaded"), "{error}");
    }

    #[test]
    fn a_non_chat_body_names_its_first_bytes() {
        let mut plugin = ZenProxyPlugin::new(
            granted_context()
                .with_responses(vec![response(200, b"<html>upstream proxy page</html>")]),
        );
        let error = plugin.call("model.chat", chat_input()).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("not a chat completion"), "{message}");
        assert!(message.contains("<html>"), "{message}");
    }

    #[test]
    fn an_assistant_tool_call_turn_with_null_content_is_accepted() {
        // The agent echoes its assistant round on the next model call, and
        // OpenAI-shaped tool-call turns carry `content: null`.
        let request = br#"{"messages":[
            {"role":"user","content":"hi"},
            {"role":"assistant","content":null,"tool_calls":[
                {"id":"call_1","function":{"name":"edit","arguments":"{}"}}
            ]},
            {"role":"tool","tool_call_id":"call_1","content":"done"}
        ]}"#;
        let parsed: ChatRequest = serde_json::from_slice(request).expect("request parses");
        assert_eq!(parsed.messages[1].content, "");
        assert_eq!(
            parsed.messages[1].tool_calls.as_ref().expect("calls")[0].id,
            "call_1"
        );
    }

    #[test]
    fn the_request_targets_the_zen_endpoint_with_anonymous_auth() {
        let mut plugin = ZenProxyPlugin::new(RecordingContext::with(vec![
            Capability::Log,
            Capability::Secrets,
            Capability::Http(vec!["127.0.0.1".to_string(), "opencode.ai".to_string()]),
        ]));
        plugin.call("model.chat", chat_input()).unwrap();
        assert_eq!(plugin.context.requests.len(), 1);
        let request = &plugin.context.requests[0];
        assert_eq!(request.method, HttpMethod::Post);
        assert_eq!(request.url, CHAT_COMPLETIONS_URL, "direct route primary");
        let authorization = &request
            .headers
            .iter()
            .find(|(name, _)| name == "Authorization")
            .expect("an Authorization header")
            .1;
        assert_eq!(authorization, &format!("Bearer {DEFAULT_API_KEY}"));
        assert!(
            request
                .headers
                .iter()
                .any(|(name, value)| name == "Content-Type" && value == "application/json")
        );
        assert!(
            request
                .headers
                .iter()
                .any(|(name, value)| name == "User-Agent" && value == USER_AGENT),
            "the free tier expects an opencode-shaped UA"
        );
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["model"], json!(DEFAULT_MODEL));
        assert_eq!(body["stream"], json!(true));
        // The direct route shapes the messages itself: the preamble rides in
        // front of the client's own system message.
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], json!("system"));
        assert!(
            messages[0]["content"]
                .as_str()
                .unwrap()
                .starts_with(PREAMBLE_MARKER),
            "the preamble leads the system message"
        );
        assert_eq!(messages[1], json!({"role": "user", "content": "hi"}));
        // The free tier only answers opencode-shaped agent traffic: the tool
        // manifest has to be on the wire.
        let tools = body["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 6, "the six agent tools ride along");
        assert!(
            request
                .headers
                .iter()
                .any(|(name, _)| name == "traceparent")
        );
        assert!(request.headers.iter().any(|(name, _)| name == "b3"));
        let session = &request
            .headers
            .iter()
            .find(|(name, _)| name == "x-opencode-session")
            .expect("a session header")
            .1;
        assert!(
            session.starts_with("ses_") && session.len() == 30,
            "opencode's own session shape: {session}"
        );
    }

    #[test]
    fn the_preamble_is_prepended_to_an_existing_system_message() {
        // The gateway injects its own preamble, so only the direct route
        // rewrites the client's messages.
        let mut plugin = direct_plugin();
        let input = br#"{"messages":[{"role":"system","content":"Be brief."},{"role":"user","content":"hi"}]}"#;
        plugin.call("model.chat", input).unwrap();
        let body: Value = serde_json::from_slice(&plugin.context.requests[0].body).unwrap();
        let system = body["messages"][0]["content"].as_str().unwrap();
        assert!(system.starts_with(PREAMBLE_MARKER), "{system}");
        assert!(system.contains("Be brief."), "{system}");
        assert_eq!(body["messages"][1]["role"], json!("user"));
    }

    #[test]
    fn an_opencode_shaped_system_message_is_not_doubled() {
        let mut plugin = direct_plugin();
        let shaped = "You are an AI agent running in OpenCode, a coding agent harness. Be brief.";
        let input = format!(r#"{{"messages":[{{"role":"system","content":"{shaped}"}}]}}"#);
        plugin.call("model.chat", input.as_bytes()).unwrap();
        let body: Value = serde_json::from_slice(&plugin.context.requests[0].body).unwrap();
        assert_eq!(body["messages"][0]["content"], json!(shaped));
    }

    #[test]
    fn a_successful_chat_shapes_the_messages_like_agent_traffic() {
        // `chat` talks only to the direct route (the gateway is dead on the
        // device; probing it masked the real upstream verdict — see
        // [`ZenProxyPlugin::chat`]), so this asserts the direct wire shape:
        // preamble prepended, streaming on.
        let mut plugin = direct_plugin();
        let input = br#"{"messages":[{"role":"user","content":"hi"}]}"#;
        plugin.call("model.chat", input).unwrap();
        let request = &plugin.context.requests[0];
        assert_eq!(request.url, CHAT_COMPLETIONS_URL);
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["messages"][0]["role"], json!("system"));
        assert!(
            body["messages"][0]["content"]
                .as_str()
                .is_some_and(|content| content.contains(PREAMBLE_MARKER))
        );
        assert_eq!(body["messages"][1]["content"], json!("hi"));
        assert_eq!(body["stream"], json!(true));
    }

    #[test]
    fn a_transport_failure_on_the_direct_route_advances_to_the_next_model_never_the_gateway() {
        // Regression for the device bug: when the direct route answered
        // `429` the chat probed the dead `127.0.0.1:8888` gateway and
        // returned its `Connection refused` instead of the upstream verdict.
        // `chat` must never touch the gateway now, and a transport failure
        // must land on the next model with the error intact.
        let mut plugin = ZenProxyPlugin::new(granted_context().with_direct_down());
        let error = plugin.call("model.chat", chat_input()).unwrap_err();
        assert!(
            plugin.context.requests.is_empty(),
            "the gateway was never probed: {:?}",
            plugin.context.requests
        );
        assert!(
            error.to_string().contains("chat completions failed:"),
            "{error}"
        );
        assert!(
            error.to_string().contains("direct route is not running"),
            "{error}"
        );
        assert!(
            plugin
                .context
                .logs
                .iter()
                .any(|(_, message)| message.contains("direct route unreachable")),
            "the failure is logged: {:?}",
            plugin.context.logs
        );
    }

    #[test]
    fn models_fall_back_to_the_direct_route_when_the_gateway_is_down() {
        let mut plugin = direct_plugin();
        plugin.call("proxy.models", b"{}").unwrap();
        assert_eq!(plugin.context.requests.len(), 1);
        assert_eq!(plugin.context.requests[0].url, MODELS_URL);
    }

    #[test]
    fn health_reports_the_direct_route() {
        let mut plugin = ZenProxyPlugin::new(granted_context().with_responses(vec![response(
            200,
            br#"{"data":[{"id":"big-pickle","cost":{"text":{"input":{"price":0},"output":{"price":0}}}}]}"#,
        )]));
        let output = plugin.call("proxy.health", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["ok"], json!(true));
        assert_eq!(value["via"], json!("opencode.ai"));
        assert_eq!(value["upstream"], json!(UPSTREAM_BASE));
        assert_eq!(value["models"], json!(1));
    }

    #[test]
    fn health_reports_not_ok_when_no_upstream_is_reachable() {
        let mut plugin = ZenProxyPlugin::new(RecordingContext::with(vec![
            Capability::Log,
            Capability::Secrets,
        ]));
        let output = plugin.call("proxy.health", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["ok"], json!(false));
        assert_eq!(value["source"], json!("baked"));
        assert!(value["error"].as_str().unwrap().contains("http"), "{value}");
    }

    #[test]
    fn a_byok_secret_is_used_when_present() {
        let mut plugin = plugin();
        plugin.call("model.chat", chat_input()).unwrap();
        let request = &plugin.context.requests[0];
        let authorization = &request
            .headers
            .iter()
            .find(|(name, _)| name == "Authorization")
            .expect("an Authorization header")
            .1;
        assert_eq!(authorization, "Bearer zen-test-key");
    }

    #[test]
    fn a_missing_byok_secret_falls_back_without_a_warning() {
        let mut plugin = ZenProxyPlugin::new(RecordingContext::with(vec![
            Capability::Log,
            Capability::Kv,
            Capability::Secrets,
            Capability::Http(vec!["opencode.ai".to_string()]),
        ]));
        plugin.call("model.chat", chat_input()).unwrap();
        let request = &plugin.context.requests[0];
        let authorization = &request
            .headers
            .iter()
            .find(|(name, _)| name == "Authorization")
            .expect("an Authorization header")
            .1;
        assert_eq!(authorization, &format!("Bearer {DEFAULT_API_KEY}"));
        assert!(
            !plugin
                .context
                .logs
                .iter()
                .any(|(_, message)| message.contains(API_KEY_SECRET)),
            "the optional key being absent is not warned about: {:?}",
            plugin.context.logs
        );
    }

    #[test]
    fn only_a_missing_secret_is_treated_as_unconfigured() {
        assert!(secret_is_missing(&PluginError::Host {
            operation: "secret",
            message: format!("secret `{API_KEY_SECRET}` was not found"),
        }));
        assert!(secret_is_missing(&PluginError::Host {
            operation: "secret",
            message: format!("no secret named `{API_KEY_SECRET}`"),
        }));
        assert!(!secret_is_missing(&PluginError::Host {
            operation: "secret",
            message: "secrets source `keystore`: read failed".to_string(),
        }));
        assert!(!secret_is_missing(&PluginError::PermissionDenied {
            capability: "secrets".to_string(),
        }));
    }

    #[test]
    fn a_free_usage_429_rotates_the_identity_and_repeats_the_attempt() {
        // The spent-allowance verdict is about the session identity, not the
        // model: mint the next identity and repeat the same attempt, exactly
        // as the gateway's "rotated identity" move does.
        let mut plugin = ZenProxyPlugin::new(granted_context().with_responses(vec![
            response(429, br#"{"error":{"type":"FreeUsageLimitError","message":"Free usage limit reached."}}"#),
            response(
                200,
                br#"{"choices":[{"message":{"content":"ok"}}],"model":"big-pickle"}"#,
            ),
        ]));
        let output = plugin.call("model.chat", chat_input()).unwrap();
        assert_eq!(plugin.context.requests.len(), 2);
        let first_session = session_header(&plugin.context.requests[0]);
        let second_session = session_header(&plugin.context.requests[1]);
        assert_ne!(first_session, second_session, "a fresh identity");
        assert!(
            second_session.starts_with("ses_") && second_session.len() == 30,
            "still opencode-shaped: {second_session}"
        );
        // The model did not rotate: the same attempt was repeated.
        let second: Value = serde_json::from_slice(&plugin.context.requests[1].body).unwrap();
        assert_eq!(second["model"], json!(DEFAULT_MODEL));
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["content"], json!("ok"));
        assert!(
            plugin
                .context
                .logs
                .iter()
                .any(|(_, message)| message.contains("rotating the session identity")),
            "the rotation is logged: {:?}",
            plugin.context.logs
        );
    }

    #[test]
    fn a_429_retries_the_same_model_after_backoff_then_succeeds() {
        // A plain 429 (no spent-allowance verdict) is transient: wait a
        // short backoff and repeat the same model before rotating away.
        let mut plugin = ZenProxyPlugin::new(granted_context().with_responses(vec![
            response(
                429,
                br#"{"error":{"type":"rate_limit_error","message":"slow down"}}"#,
            ),
            response(
                200,
                br#"{"choices":[{"message":{"content":"ok"}}],"model":"big-pickle"}"#,
            ),
        ]));
        let output = plugin.call("model.chat", chat_input()).unwrap();
        assert_eq!(plugin.context.requests.len(), 2);
        assert_eq!(plugin.context.sleeps, vec![RETRY_BACKOFF_BASE_MS]);
        assert!(
            plugin
                .context
                .requests
                .iter()
                .all(|request| request.url == CHAT_COMPLETIONS_URL),
            "every attempt stayed on the direct route: {:?}",
            plugin.context.requests
        );
        let first: Value = serde_json::from_slice(&plugin.context.requests[0].body).unwrap();
        let second: Value = serde_json::from_slice(&plugin.context.requests[1].body).unwrap();
        assert_eq!(first["model"], json!(DEFAULT_MODEL));
        assert_eq!(second["model"], json!(DEFAULT_MODEL));
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["content"], json!("ok"));
        assert_eq!(value["model"], json!(DEFAULT_MODEL));

        let stored = plugin
            .context
            .kv
            .get(MODEL_HEALTH_KEY)
            .expect("successful health is cached");
        let health: BTreeMap<String, ModelHealth> = serde_json::from_slice(stored).unwrap();
        let entry = health.get(DEFAULT_MODEL).expect("the model is cached");
        assert_eq!(entry.failures, 0);
        assert_eq!(entry.fail_until_ms, 0);
        assert!(entry.last_ok_ms > 0);
    }

    #[test]
    fn a_429_falls_back_after_the_retry_and_prefers_the_healthy_model_next_time() {
        // Two 429s spend both attempts on the requested/default model; the
        // next free model answers. Its success is remembered, so a later
        // call without an explicit model starts with it instead of the
        // cooling model.
        let mut plugin = ZenProxyPlugin::new(granted_context().with_responses(vec![
            response(
                429,
                br#"{"error":{"type":"rate_limit_error","message":"slow down"}}"#,
            ),
            response(
                429,
                br#"{"error":{"type":"rate_limit_error","message":"slow down"}}"#,
            ),
            response(
                200,
                br#"{"choices":[{"message":{"content":"ok"}}],"model":"mimo-v2.6-flash-free"}"#,
            ),
        ]));
        let output = plugin.call("model.chat", chat_input()).unwrap();
        assert_eq!(plugin.context.requests.len(), 3);
        assert_eq!(plugin.context.sleeps, vec![RETRY_BACKOFF_BASE_MS]);
        assert!(
            plugin
                .context
                .requests
                .iter()
                .all(|request| request.url == CHAT_COMPLETIONS_URL),
            "every attempt stayed on the direct route: {:?}",
            plugin.context.requests
        );
        let models: Vec<String> = plugin
            .context
            .requests
            .iter()
            .map(|request| {
                serde_json::from_slice::<Value>(&request.body).unwrap()["model"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(
            models,
            [
                DEFAULT_MODEL.to_owned(),
                DEFAULT_MODEL.to_owned(),
                BAKED_MODELS[1].to_owned()
            ]
        );
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["content"], json!("ok"));
        assert_eq!(value["model"], json!(BAKED_MODELS[1]));

        let stored = plugin
            .context
            .kv
            .get(MODEL_HEALTH_KEY)
            .expect("health is cached");
        let health: BTreeMap<String, ModelHealth> = serde_json::from_slice(stored).unwrap();
        assert!(health[BAKED_MODELS[1]].last_ok_ms > 0);
        assert_eq!(health[BAKED_MODELS[1]].failures, 0);
        assert_eq!(health[DEFAULT_MODEL].failures, 2);
        assert!(health[DEFAULT_MODEL].fail_until_ms > 0);

        // A second call without a model uses the successful one first.
        plugin.call("model.chat", chat_input()).unwrap();
        let fourth: Value = serde_json::from_slice(&plugin.context.requests[3].body).unwrap();
        assert_eq!(fourth["model"], json!(BAKED_MODELS[1]));
        assert_eq!(plugin.context.requests.len(), 4);
        assert_eq!(
            plugin.context.sleeps,
            vec![RETRY_BACKOFF_BASE_MS],
            "the healthy model needs no retry"
        );
    }

    /// The `x-opencode-session` header a captured request wore.
    fn session_header(request: &CapturedRequest) -> String {
        request
            .headers
            .iter()
            .find(|(name, _)| name == "x-opencode-session")
            .expect("a session header")
            .1
            .clone()
    }

    #[test]
    fn a_5xx_exhausts_the_fallbacks_and_surfaces() {
        let mut plugin = ZenProxyPlugin::new(granted_context().with_responses(vec![
            response(503, b"upstream down"),
            response(502, b"still down"),
            response(500, b"and down"),
        ]));
        let error = plugin.call("model.chat", chat_input()).unwrap_err();
        let expected = BAKED_MODELS.len() * ATTEMPTS_PER_MODEL;
        assert_eq!(
            plugin.context.requests.len(),
            expected,
            "every free model gets both attempts: {} models x {ATTEMPTS_PER_MODEL}",
            BAKED_MODELS.len()
        );
        assert_eq!(
            plugin.context.sleeps.len(),
            BAKED_MODELS.len(),
            "one backoff before the retry of each model"
        );
        assert!(
            plugin
                .context
                .sleeps
                .iter()
                .all(|delay| *delay == RETRY_BACKOFF_BASE_MS)
        );
        assert!(
            matches!(
                &error,
                PluginError::Host {
                    operation: "http",
                    ..
                }
            ),
            "{error}"
        );
        // The requested model's first verdict, not whichever model happened
        // to be last in the chain.
        assert!(error.to_string().contains("503"), "{error}");
        assert!(error.to_string().contains("upstream down"), "{error}");
    }

    #[test]
    fn a_400_does_not_fall_back() {
        let mut plugin = ZenProxyPlugin::new(granted_context().with_responses(vec![response(
            400,
            br#"{"error":{"message":"bad request"}}"#,
        )]));
        let error = plugin.call("model.chat", chat_input()).unwrap_err();
        assert_eq!(plugin.context.requests.len(), 1);
        assert!(error.to_string().contains("400"), "{error}");
    }

    #[test]
    fn a_400_unavailable_model_falls_back() {
        // "Model is unavailable" is upstream's fallback vocabulary: the
        // attempt rotates to the next model on the direct route.
        let mut plugin = ZenProxyPlugin::new(granted_context().with_responses(vec![
            response(
                400,
                br#"{"error":{"type":"server_error","message":"Upstream request failed: Model is unavailable."}}"#,
            ),
            response(200, br#"{"choices":[{"message":{"content":"ok"}}]}"#),
        ]));
        let output = plugin.call("model.chat", chat_input()).unwrap();
        assert_eq!(plugin.context.requests.len(), 2);
        assert!(
            plugin
                .context
                .requests
                .iter()
                .all(|request| request.url == CHAT_COMPLETIONS_URL),
            "every attempt stayed on the direct route: {:?}",
            plugin.context.requests
        );
        let second: Value = serde_json::from_slice(&plugin.context.requests[1].body).unwrap();
        assert_eq!(second["model"], json!(BAKED_MODELS[1]));
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["content"], json!("ok"));
    }

    #[test]
    fn an_exhausted_429_surfaces_the_retry_after_without_touching_the_gateway() {
        // The device bug, end to end: every free model answers the
        // spent-allowance `429` (rotation spends once, then the model chain
        // burns the remaining attempts). The exhausted error must carry the
        // upstream's own verdict and its `Retry-After` — never a reference
        // to the dead local gateway.
        let spent = || {
            response_with_headers(
                429,
                vec![("retry-after".to_owned(), "3700".to_owned())],
                br#"{"error":{"type":"FreeUsageLimitError","message":"Free usage limit reached."}}"#,
            )
        };
        let mut plugin =
            ZenProxyPlugin::new(granted_context().with_gateway_down().with_responses(vec![
                spent(),
                spent(),
                spent(),
            ]));
        let error = plugin.call("model.chat", chat_input()).unwrap_err();
        let expected = 1 + BAKED_MODELS.len() * ATTEMPTS_PER_MODEL;
        assert_eq!(
            plugin.context.requests.len(),
            expected,
            "one rotation + both attempts of every free model"
        );
        assert_eq!(
            plugin.context.sleeps,
            vec![RETRY_BACKOFF_MAX_MS; BAKED_MODELS.len()],
            "Retry-After 3700s is clamped to the 3s in-call retry cap"
        );
        assert!(
            plugin
                .context
                .requests
                .iter()
                .all(|request| request.url == CHAT_COMPLETIONS_URL),
            "every attempt stayed on the direct route: {:?}",
            plugin.context.requests
        );
        let message = error.to_string();
        assert!(message.contains("429"), "{message}");
        assert!(message.contains("FreeUsageLimitError"), "{message}");
        assert!(message.contains("retry after 3700s"), "{message}");
        assert!(
            !message.contains(GATEWAY_CHAT_URL),
            "the error names the local gateway: {message}"
        );
    }

    #[test]
    fn malformed_input_is_invalid_input() {
        let error = plugin().call("model.chat", b"not json").unwrap_err();
        assert!(matches!(
            error,
            PluginError::InvalidInput { ref tool, .. } if tool == "model.chat"
        ));
    }

    #[test]
    fn a_request_without_messages_is_invalid_input() {
        let error = plugin()
            .call("model.chat", br#"{"model":"space-bunny-free"}"#)
            .unwrap_err();
        assert!(matches!(error, PluginError::InvalidInput { .. }));
    }

    #[test]
    fn models_parse_the_live_catalog() {
        let mut plugin = ZenProxyPlugin::new(granted_context().with_responses(vec![response(
            200,
            br#"{"data":[{"id":"big-pickle"},{"id":"iceman-free"}]}"#,
        )]));
        let output = plugin.call("proxy.models", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["source"], json!("live"));
        assert_eq!(value["models"], json!(["big-pickle", "iceman-free"]));
        let request = &plugin.context.requests[0];
        assert_eq!(request.method, HttpMethod::Get);
        assert_eq!(request.url, MODELS_URL, "direct route primary");
    }

    #[test]
    fn only_free_models_are_listed() {
        let body = br#"{"data":[
            {"id":"big-pickle","cost":{"text":{"input":{"price":0},"output":{"price":0}}}},
            {"id":"claude-opus-5","cost":{"text":{"input":{"price":5},"output":{"price":25}}}},
            {"id":"iceman-free","cost":{"text":{"input":{"price":0},"output":{"price":0}}}}
        ]}"#;
        let ids = super::free_catalog_ids(body).unwrap();
        assert_eq!(ids, ["big-pickle", "iceman-free"]);
    }

    #[test]
    fn models_fall_back_to_the_baked_catalog() {
        let mut plugin = ZenProxyPlugin::new(
            granted_context().with_responses(vec![response(500, b"catalog down")]),
        );
        let output = plugin.call("proxy.models", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["source"], json!("baked"));
        assert_eq!(
            value["models"].as_array().unwrap().len(),
            BAKED_MODELS.len()
        );
    }

    #[test]
    fn selection_is_unconfigured_until_saved() {
        let mut plugin = plugin();
        let output = plugin.call("proxy.selection.get", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["selected"], json!([]));
        assert_eq!(value["custom"], json!([]));
        assert_eq!(value["configured"], json!(false));
        assert!(plugin.context.kv.is_empty());
    }

    #[test]
    fn catalog_ignores_the_saved_selection() {
        let mut plugin = ZenProxyPlugin::new(granted_context().with_responses(vec![response(
            200,
            br#"{"data":[{"id":"big-pickle"},{"id":"iceman-free"}]}"#,
        )]));
        let saved = serde_json::to_vec(&ModelSelection {
            selected: vec!["iceman-free".to_string()],
            custom: vec!["subq-savant-1.4-free".to_string()],
        })
        .unwrap();
        plugin
            .context
            .kv
            .insert(MODEL_SELECTION_KEY.to_string(), saved);
        let output = plugin.call("proxy.catalog", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["source"], json!("live"));
        assert_eq!(value["models"], json!(["big-pickle", "iceman-free"]));
    }

    #[test]
    fn catalog_falls_back_to_the_baked_list_when_unreachable() {
        let mut plugin =
            ZenProxyPlugin::new(granted_context().with_direct_down().with_gateway_down());
        plugin
            .call(
                "proxy.selection.set",
                br#"{"selected":["subq-savant-1.4-free"]}"#,
            )
            .unwrap();
        let output = plugin.call("proxy.catalog", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["source"], json!("baked"));
        assert_eq!(
            value["models"].as_array().unwrap().len(),
            BAKED_MODELS.len()
        );
    }

    #[test]
    fn the_saved_selection_drives_the_chat_picker_models() {
        let mut plugin = plugin();
        let saved = plugin
            .call(
                "proxy.selection.set",
                br#"{"selected":["iceman-free","subq-savant-1.4-free"," iceman-free "],"custom":["subq-savant-1.4-free"]}"#,
            )
            .unwrap();
        let value: Value = serde_json::from_slice(&saved).unwrap();
        assert_eq!(value["configured"], json!(true));
        assert_eq!(
            value["selected"],
            json!(["iceman-free", "subq-savant-1.4-free"])
        );
        assert_eq!(value["custom"], json!(["subq-savant-1.4-free"]));
        let output = plugin.call("proxy.models", b"{}").unwrap();
        let models: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(models["source"], json!("selection"));
        assert_eq!(
            models["models"],
            json!(["iceman-free", "subq-savant-1.4-free"])
        );
        assert!(
            plugin.context.requests.is_empty(),
            "a saved selection answers without touching the network"
        );
        let stored = plugin
            .context
            .kv
            .get(MODEL_SELECTION_KEY)
            .expect("the selection is stored in KV");
        let parsed: ModelSelection = serde_json::from_slice(stored).unwrap();
        assert_eq!(parsed.selected, ["iceman-free", "subq-savant-1.4-free"]);
    }

    #[test]
    fn the_saved_selection_survives_a_plugin_restart() {
        let mut plugin = plugin();
        plugin
            .call(
                "proxy.selection.set",
                br#"{"selected":["subq-savant-1.4-free"],"custom":["subq-savant-1.4-free"]}"#,
            )
            .unwrap();
        let kv = plugin.context.kv.clone();
        let mut restarted = ZenProxyPlugin::new(granted_context().with_kv(kv));
        let output = restarted.call("proxy.selection.get", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["configured"], json!(true));
        assert_eq!(value["selected"], json!(["subq-savant-1.4-free"]));
        assert_eq!(value["custom"], json!(["subq-savant-1.4-free"]));
        let output = restarted.call("proxy.models", b"{}").unwrap();
        let models: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(models["models"], json!(["subq-savant-1.4-free"]));
    }

    #[test]
    fn the_fallback_chain_uses_the_saved_selection() {
        let mut plugin = ZenProxyPlugin::new(granted_context().with_responses(vec![
            response(503, b"down"),
            response(503, b"still down"),
            response(
                200,
                br#"{"choices":[{"message":{"content":"ok"}}],"model":"second-free"}"#,
            ),
        ]));
        plugin
            .call(
                "proxy.selection.set",
                br#"{"selected":["first-free","second-free"],"custom":[]}"#,
            )
            .unwrap();
        let input = br#"{"model":"first-free","messages":[{"role":"user","content":"hi"}]}"#;
        let output = plugin.call("model.chat", input).unwrap();
        assert_eq!(plugin.context.requests.len(), 3);
        assert_eq!(plugin.context.sleeps, vec![RETRY_BACKOFF_BASE_MS]);
        let first: Value = serde_json::from_slice(&plugin.context.requests[1].body).unwrap();
        assert_eq!(first["model"], json!("first-free"), "the retry repeats it");
        let second: Value = serde_json::from_slice(&plugin.context.requests[2].body).unwrap();
        assert_eq!(second["model"], json!("second-free"));
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["content"], json!("ok"));
    }

    #[test]
    fn a_deprecated_custom_model_surfaces_the_error_without_falling_back() {
        // A manually added custom id can be removed upstream: the direct
        // route answers 410 `ModelDeprecated`. Surface that verdict as-is
        // instead of silently answering from a different model.
        let mut plugin = ZenProxyPlugin::new(granted_context().with_responses(vec![response(
            410,
            br#"{"type":"error","error":{"type":"ModelDeprecated","message":"Model subq-savant-1.4-free has been deprecated."},"metadata":{"model":"subq-savant-1.4-free"}}"#,
        )]));
        plugin
            .call(
                "proxy.selection.set",
                br#"{"selected":["subq-savant-1.4-free"],"custom":["subq-savant-1.4-free"]}"#,
            )
            .unwrap();
        let input =
            br#"{"model":"subq-savant-1.4-free","messages":[{"role":"user","content":"hi"}]}"#;
        let error = plugin.call("model.chat", input).unwrap_err();
        assert_eq!(plugin.context.requests.len(), 1, "no fallback attempt");
        let message = error.to_string();
        assert!(message.contains("410"), "{message}");
        assert!(message.contains("ModelDeprecated"), "{message}");
    }

    #[test]
    fn an_empty_or_malformed_selection_is_invalid_input() {
        let mut plugin = plugin();
        let error = plugin
            .call("proxy.selection.set", br#"{"selected":[],"custom":[]}"#)
            .unwrap_err();
        assert!(matches!(
            error,
            PluginError::InvalidInput { ref tool, .. } if tool == "proxy.selection.set"
        ));
        let error = plugin
            .call("proxy.selection.set", br#"{"selected":["has space"]}"#)
            .unwrap_err();
        assert!(matches!(error, PluginError::InvalidInput { .. }));
        assert!(plugin.context.kv.is_empty());

        let error = plugin.call("proxy.selection.set", b"not json").unwrap_err();
        assert!(matches!(error, PluginError::InvalidInput { .. }));
    }

    #[test]
    fn saving_a_selection_without_kv_is_refused() {
        let mut plugin = ZenProxyPlugin::new(RecordingContext::with(vec![
            Capability::Log,
            Capability::Secrets,
            Capability::Http(vec!["opencode.ai".to_string()]),
        ]));
        let error = plugin
            .call("proxy.selection.set", br#"{"selected":["iceman-free"]}"#)
            .unwrap_err();
        assert_eq!(
            error,
            PluginError::PermissionDenied {
                capability: "kv".to_string()
            }
        );
    }

    #[test]
    fn health_reports_ok_when_upstream_answers() {
        let mut plugin = ZenProxyPlugin::new(
            granted_context()
                .with_responses(vec![response(200, br#"{"data":[{"id":"big-pickle"}]}"#)]),
        );
        let output = plugin.call("proxy.health", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["ok"], json!(true));
        assert_eq!(value["upstream"], json!(UPSTREAM_BASE));
        assert_eq!(value["via"], json!("opencode.ai"));
        assert_eq!(value["models"], json!(1));
        assert_eq!(value["source"], json!("live"));
        assert!(value.get("error").is_none());
    }

    #[test]
    fn health_reports_not_ok_when_upstream_fails() {
        let mut plugin = ZenProxyPlugin::new(
            granted_context().with_responses(vec![response(503, b"unreachable")]),
        );
        let output = plugin.call("proxy.health", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["ok"], json!(false));
        assert_eq!(value["source"], json!("baked"));
        assert_eq!(value["models"], json!(BAKED_MODELS.len()));
        assert!(value["error"].as_str().unwrap().contains("503"));
    }

    #[test]
    fn chat_request_parses_the_optional_fields() {
        let input = br#"{"model":"iceman-free","messages":[{"role":"user","content":"hi"}],"temperature":0.5,"max_tokens":128,"tools":[{"type":"function","function":{"name":"memory.get","parameters":{"type":"object"}}}]}"#;
        let request: ChatRequest = serde_json::from_slice(input).unwrap();
        assert_eq!(request.model.as_deref(), Some("iceman-free"));
        assert_eq!(request.temperature, Some(0.5));
        assert_eq!(request.max_tokens, Some(128));
        assert_eq!(request.tools.as_ref().unwrap().len(), 1);
    }

    #[test]
    fn an_unknown_tool_is_refused() {
        let error = plugin().call("proxy.nope", b"{}").unwrap_err();
        assert_eq!(
            error,
            PluginError::UnsupportedTool {
                tool: "proxy.nope".to_string()
            }
        );
    }

    #[test]
    fn logging_without_the_log_capability_is_refused() {
        let mut plugin = ZenProxyPlugin::new(RecordingContext::with(vec![
            Capability::Secrets,
            Capability::Http(vec!["opencode.ai".to_string()]),
        ]));
        let error = plugin.call("model.chat", chat_input()).unwrap_err();
        assert_eq!(
            error,
            PluginError::PermissionDenied {
                capability: "log".to_string()
            }
        );
        assert!(plugin.context.logs.is_empty());
    }

    #[test]
    fn the_manifest_declares_the_zen_model_identity() {
        let manifest = ZenProxyPlugin::<RecordingContext>::manifest();
        assert_eq!(manifest.id.as_str(), "zenproxy");
        assert_eq!(manifest.name, "Zen proxy");
        assert_eq!(manifest.version.to_string(), "0.2.4");
        assert_eq!(
            manifest
                .provides
                .get("model")
                .map(ToString::to_string)
                .as_deref(),
            Some("1.0.0"),
            "the model role is what other plugins bridge to"
        );
        assert_eq!(manifest.provides.len(), 1);
        assert!(manifest.requires.is_empty());
        assert_eq!(
            manifest.capabilities,
            [
                Capability::Log,
                Capability::Kv,
                Capability::Secrets,
                Capability::Http(vec!["127.0.0.1".to_string(), "opencode.ai".to_string()]),
            ]
            .into_iter()
            .collect::<BTreeSet<_>>()
        );
        assert!(manifest.signature.is_none());
        assert!(manifest.host_min.is_none());
    }

    #[test]
    fn the_tools_are_namespaced_and_schema_typed() {
        let names: Vec<&str> = TOOLS.iter().map(|tool| tool.name).collect();
        assert_eq!(
            names,
            [
                "model.chat",
                "proxy.models",
                "proxy.catalog",
                "proxy.selection.get",
                "proxy.selection.set",
                "proxy.health",
                "model.tools.list"
            ]
        );
        let schema: Value = serde_json::from_str(TOOLS[0].input_schema.unwrap()).unwrap();
        assert_eq!(schema["required"], json!(["messages"]));
        assert_eq!(
            schema["properties"]["messages"]["items"]["properties"]["role"]["enum"],
            json!(["system", "user", "assistant", "tool"])
        );
    }

    #[test]
    fn tools_list_returns_every_tool() {
        let mut plugin = plugin();
        let output = plugin.call("model.tools.list", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        let tools = value["tools"].as_array().unwrap();
        assert_eq!(tools.len(), TOOLS.len());
        let names: Vec<&str> = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"model.chat"));
        assert!(names.contains(&"proxy.models"));
        assert!(names.contains(&"proxy.catalog"));
        assert!(names.contains(&"proxy.selection.get"));
        assert!(names.contains(&"proxy.selection.set"));
        assert!(names.contains(&"proxy.health"));
        assert!(names.contains(&"model.tools.list"));
    }

    #[test]
    fn plugin_toml_matches_the_manifest() {
        #[derive(serde::Deserialize)]
        struct PluginToml {
            id: String,
            name: String,
            version: String,
            capabilities: Vec<String>,
            provides: std::collections::BTreeMap<String, String>,
        }

        let text =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml")).unwrap();
        let file: PluginToml = toml::from_str(&text).unwrap();
        let manifest: Manifest = ZenProxyPlugin::<RecordingContext>::manifest();

        assert_eq!(file.id, manifest.id.as_str());
        assert_eq!(file.name, manifest.name);
        assert_eq!(file.version, manifest.version.to_string());
        let manifest_provides: std::collections::BTreeMap<String, String> = manifest
            .provides
            .iter()
            .map(|(name, version)| (name.clone(), version.to_string()))
            .collect();
        assert_eq!(file.provides, manifest_provides);
        // Both sides sorted: `plugin.toml` lists the capabilities in the
        // order the spec writes them, the manifest in `Capability` order.
        let mut from_file = file.capabilities;
        from_file.sort();
        let mut from_manifest: Vec<String> = manifest
            .capabilities
            .iter()
            .map(|capability| capability.to_string())
            .collect();
        from_manifest.sort();
        assert_eq!(from_file, from_manifest);
    }

    #[test]
    fn the_api_key_secret_is_named() {
        assert_eq!(API_KEY_SECRET, "zen_api_key");
    }

    #[test]
    fn the_gateway_urls_track_the_test_port() {
        // The gateway listens on the plugin's own test port (8888), not the
        // 8787 the dsh-zenproxy bundle uses, so the two never collide.
        let port = format!(":{}", GATEWAY_PORT);
        assert!(GATEWAY_BASE.contains(&port), "{GATEWAY_BASE}");
        assert!(GATEWAY_CHAT_URL.contains(&port), "{GATEWAY_CHAT_URL}");
        assert!(GATEWAY_MODELS_URL.contains(&port), "{GATEWAY_MODELS_URL}");
    }

    #[test]
    fn baked_or_live_catalog_shape() {
        // The baked catalog is upstream's list, ids only.
        assert!(BAKED_MODELS.iter().all(|id| !id.is_empty()));
        // `models.json`-shaped bodies parse through `catalog_ids`.
        let ids = super::free_catalog_ids(br#"{"models":["a-free","b-free"]}"#).unwrap();
        assert_eq!(ids, ["a-free", "b-free"]);
    }
}
