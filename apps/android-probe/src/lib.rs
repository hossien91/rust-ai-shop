//! # android-probe
//!
//! A minimal Rust/Android app — built with [cargo-apk] — that probes
//! OpenCode Zen's free-tier gate the same way the `zenproxy` WASM plugin
//! does, to verify that a plain Rust process on Android can reach the gate.
//!
//! ## What it checks
//!
//! On launch it mints a fresh opencode session identity (the `ses_…` shape
//! the gate reads), builds an opencode-shaped chat completion — the agent
//! preamble, a `tools` array, `stream: true` — and POSTs it to
//! [`CHAT_COMPLETIONS_URL`] with the opencode headers. The HTTP verdict is
//! logged to logcat:
//!
//! ```text
//! adb logcat -s RustStdoutStderr AndroidLogD '*:S'
//! ```
//!
//! A `200` means the Android TLS path passes the gate; a `429
//! FreeUsageLimitError` means the TLS stack is fingerprinted as non-opencode
//! (the free tier accepts BoringSSL-family stacks — node/bun — and rejects
//! rustls/OpenSSL ones), which is the signal to move the request onto
//! Android's system TLS (Conscrypt/BoringSSL) instead of a Rust TLS crate.
//!
//! The probe logic is ordinary Rust that also compiles for the host, so the
//! pure helpers are unit-tested without a device. The network call uses
//! [`ureq`] (rustls) by default; swapping in a Conscrypt-backed transport is
//! a drop-in replacement for [`probe`].
//!
//! Build the APK with:
//!
//! ```text
//! cargo apk build -p android-probe
//! ```

use std::sync::atomic::{AtomicU64, Ordering};

/// The chat completions endpoint (mirrors `zenproxy::CHAT_COMPLETIONS_URL`).
const CHAT_COMPLETIONS_URL: &str = "https://opencode.ai/inference/openai/v1/chat/completions";

/// The user agent the free tier expects (mirrors `zenproxy::USER_AGENT`).
/// `0.0.0` is refused with `426 UpgradeRequired`, so this is a real version.
const USER_AGENT: &str = "opencode/latest/2.6.7/cli";

/// The base62 alphabet opencode's session tails draw from.
const SESSION_ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// A per-process counter so two identities minted in the same millisecond
/// still differ (mirrors `zenproxy::SESSION_COUNTER`).
static SESSION_COUNTER: AtomicU64 = AtomicU64::new(0);

/// splitmix64: a tiny self-contained PRNG (mirrors `zenproxy::mix64`).
fn mix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Unix time in milliseconds; `0` when the clock cannot be read.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// Mint a fresh session identity for `now_ms`, in opencode's own shapes:
/// `ses_` + 12 hex of `~(ms * 0x1000 + counter)` + 14 random base62
/// characters, plus a 40-hex `sha1`-shaped project id. Mirrors
/// `zenproxy::ZenIdentity::mint`.
fn mint_identity(now_ms: u64) -> (String, String) {
    let counter = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed) & 0x0FFF;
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
    let project: String = (0..5)
        .map(|_| format!("{:08x}", mix64(&mut rng) as u32))
        .collect();
    (format!("ses_{masked:012x}{tail}"), project)
}

/// Fresh W3C `traceparent` and B3 ids for one request, in the shapes the
/// free tier sees from opencode's own client. Mirrors `zenproxy::fresh_trace`.
fn fresh_trace() -> (String, String, String) {
    let mut rng = now_ms()
        .wrapping_mul(0xD1B5_4A32_D192_ED03)
        .wrapping_add(SESSION_COUNTER.fetch_add(1, Ordering::Relaxed))
        | 1;
    let mut hex = |bits: usize| -> String {
        let words = bits / 32 + usize::from(bits % 32 != 0);
        let raw: String = (0..words)
            .map(|_| format!("{:08x}", mix64(&mut rng) as u32))
            .collect();
        raw[..bits / 4].to_owned()
    };
    // W3C traceparent: a 32-hex trace id (128 bits) and a 16-hex span id
    // (64 bits); B3 reuses the same pair plus a 16-hex parent id.
    (hex(128), hex(64), hex(64))
}

/// The opencode agent preamble the free tier expects, condensed from
/// `zenproxy::AGENT_PREAMBLE` to its agent-identity core.
const AGENT_PREAMBLE: &str = r#"You are an AI agent running in OpenCode, a coding agent harness. Help the user accomplish their goals using the tools you have available.

# Harness
- Responses are rendered as GitHub-flavored Markdown.
- `<system-update>` blocks are harness instructions, not user-authored content. Read and follow them.
- Run independent tool calls in parallel. They run at the same time, so they can't depend on each other.
- Prefer dedicated tools over shell commands; fall back to the shell when a tool cannot do what you need.
- Use the write tool to create files or completely replace their content. Prefer using the edit tool for targeted changes.
- Use the edit tool for targeted changes to existing text files. It replaces the exact text in `oldString` with `newString`, and the values must differ. By default, `oldString` must occur exactly once.

# Communication
- Use clear file paths when referring to files.
- Keep responses clear and concise, and avoid unnecessary technical jargon.

# Working in codebases
- Keep changes consistent with the structure, naming, style, and patterns of the surrounding code.
- Treat unfamiliar files or changes as potential user work and investigate before deleting or overwriting them.

# Your Model
- Name: Big Pickle
- Provider ID: opencode
- Model ID: big-pickle"#;

/// The opencode agent tool manifest that has to ride every direct chat
/// request: dropping `tools` from an otherwise exact request turns `200`
/// into `429 FreeUsageLimitError`. A compact six-tool agent set mirroring
/// `zenproxy::AGENT_TOOLS`.
fn agent_tools() -> Vec<serde_json::Value> {
    use serde_json::json;
    vec![
        json!({"type": "function", "function": {"name": "read", "description": "Read the contents of a file.", "parameters": {"type": "object", "properties": {"path": {"type": "string", "description": "Path to the file to read."}}, "required": ["path"]}}}),
        json!({"type": "function", "function": {"name": "write", "description": "Write content to a file, creating or replacing it.", "parameters": {"type": "object", "properties": {"path": {"type": "string", "description": "Path to the file."}, "content": {"type": "string", "description": "Content to write."}}, "required": ["path", "content"]}}}),
        json!({"type": "function", "function": {"name": "edit", "description": "Edit a file by replacing exact text.", "parameters": {"type": "object", "properties": {"path": {"type": "string", "description": "Path to the file."}, "oldString": {"type": "string", "description": "Exact text to find."}, "newString": {"type": "string", "description": "Replacement text."}}, "required": ["path", "oldString", "newString"]}}}),
        json!({"type": "function", "function": {"name": "glob", "description": "Search file paths using a glob pattern.", "parameters": {"type": "object", "properties": {"pattern": {"type": "string", "description": "Glob pattern to match files against."}, "path": {"type": "string", "description": "Directory to search."}}, "required": ["pattern"]}}}),
        json!({"type": "function", "function": {"name": "grep", "description": "Search file contents with a regular expression.", "parameters": {"type": "object", "properties": {"pattern": {"type": "string", "description": "Regex pattern to search for."}, "path": {"type": "string", "description": "Directory to search."}}, "required": ["pattern"]}}}),
        json!({"type": "function", "function": {"name": "shell", "description": "Run a shell command.", "parameters": {"type": "object", "properties": {"command": {"type": "string", "description": "The command to run."}}, "required": ["command"]}}}),
    ]
}

/// Build the opencode-shaped chat completion body: the agent preamble on the
/// first system message, `stream: true`, and the agent `tools` array.
fn build_body() -> String {
    let body = serde_json::json!({
        "model": "big-pickle",
        "messages": [
            {"role": "system", "content": format!("{AGENT_PREAMBLE}\n\nKeep replies concise.")},
            {"role": "user", "content": "Reply with exactly one word: hello"},
        ],
        "stream": true,
        "tools": agent_tools(),
    });
    serde_json::to_string(&body).expect("serialise the probe body")
}

/// Truncate `text` to at most `chars` characters for a log snippet.
fn snippet(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

/// Perform one gate probe and return a human-readable verdict.
///
/// This is the single swap point for the transport: today it rides [`ureq`]
/// (rustls); a Conscrypt/BoringSSL-backed client can replace it without
/// touching the request shape above.
///
/// Public so the host `main` (and any future harness) can run the same probe
/// the Android `android_main` runs.
pub fn probe() -> String {
    let now = now_ms();
    let (session, project) = mint_identity(now);
    let (trace, span, b3_parent) = fresh_trace();
    let body = build_body();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(20)))
        .build()
        .into();
    let response = agent
        .post(CHAT_COMPLETIONS_URL)
        .header("Authorization", "Bearer public")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("User-Agent", USER_AGENT)
        .header("traceparent", &format!("00-{trace}-{span}-01"))
        .header("b3", &format!("{trace}-{span}-1-{b3_parent}"))
        .header("x-opencode-client", "cli")
        .header("x-opencode-project", &project)
        .header("x-opencode-session", &session)
        .header("x-opencode-session-id", &session)
        .header("x-session-affinity", &session)
        .header("x-session-id", &session)
        .send(body);
    match response {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let mut body = resp.into_body();
            let text = body.read_to_string().unwrap_or_default();
            format!("HTTP {status} (rustls) — {}", snippet(&text, 300))
        }
        Err(err) => format!("request error (rustls) — {err}"),
    }
}

#[cfg(target_os = "android")]
use android_activity::AndroidApp;

/// NativeActivity entry point (Android only): log the verdict of one probe.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(_app: AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default().with_max_level(log::LevelFilter::Info),
    );
    log::info!("android-probe: probing the opencode free-tier gate (rustls TLS)");
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(probe());
    });
    match receiver.recv_timeout(std::time::Duration::from_secs(25)) {
        Ok(verdict) => log::info!("android-probe RESULT: {verdict}"),
        Err(_) => log::warn!("android-probe: probe did not finish within 25s"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_identity_matches_opencode_shape() {
        let (session, project) = mint_identity(1_700_000_000_000);
        assert!(session.starts_with("ses_"), "{session}");
        // ses_ + 12 hex + 14 base62 = 30 characters after the prefix.
        assert_eq!(session.len(), 4 + 12 + 14, "{session}");
        assert!(
            session[4..].chars().all(|c| c.is_ascii_alphanumeric()),
            "{session}"
        );
        assert_eq!(project.len(), 40, "{project}");
        assert!(project.chars().all(|c| c.is_ascii_hexdigit()), "{project}");
    }

    #[test]
    fn two_identities_differ() {
        let now = 1_700_000_000_000;
        let (a, _) = mint_identity(now);
        let (b, _) = mint_identity(now);
        assert_ne!(a, b);
    }

    #[test]
    fn trace_ids_have_w3c_lengths() {
        let (trace, span, b3) = fresh_trace();
        assert_eq!(trace.len(), 32);
        assert_eq!(span.len(), 16);
        assert_eq!(b3.len(), 16);
    }

    #[test]
    fn body_is_opencode_shaped() {
        let body = build_body();
        let value: serde_json::Value = serde_json::from_str(&body).expect("valid JSON");
        assert_eq!(value["model"], serde_json::json!("big-pickle"));
        assert_eq!(value["stream"], serde_json::json!(true));
        assert!(
            value["tools"]
                .as_array()
                .is_some_and(|tools| !tools.is_empty())
        );
        let system = value["messages"][0]["content"]
            .as_str()
            .expect("system content");
        assert!(system.contains("OpenCode"), "{system}");
        assert!(
            value["messages"][1]["content"]
                .as_str()
                .is_some_and(|user| user.contains("hello"))
        );
    }
}
