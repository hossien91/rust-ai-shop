//! # android-probe
//!
//! A minimal Rust/Android app — built with [cargo-apk] — that probes
//! OpenCode Zen's free-tier gate and shows the HTTP verdict **inside the
//! app** as an on-screen Toast (no logcat needed).
//!
//! ## What it does
//!
//! On `android_main`, runs one opencode-shaped chat request to
//! `https://opencode.ai/inference/openai/v1/chat/completions` with
//! preamble, `tools`, and `stream: true`, plus all opencode headers.
//! The HTTP verdict (200 or 429) appears as a Toast on the device screen.
//!
//! The probe runs on a background thread while the main thread keeps
//! polling `app.poll_events()`, so the `NativeActivity` stays alive
//! instead of returning immediately and letting the activity be destroyed.
//!
//! ## Building
//!
//! ```text
//! cargo apk build -p android-probe
//! ```
//!
//! ## Checking the result
//!
//! Open the app — a Toast appears with the verdict (e.g.
//! `HTTP 200 (rustls) — ...` or `HTTP 429 ...`).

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
    (hex(128), hex(64), hex(64))
}

/// The opencode agent preamble the free tier expects, condensed from
/// `zenproxy::AGENT_PREAMBLE` to its agent-identity core.
const AGENT_PREAMBLE: &str = r#"You are an AI agent running in OpenCode, a coding agent harness. Help the user accomplish their goals using the tools you have available.

# Harness
- Responses are rendered as GitHub-flavored Markdown.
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

/// Build the opencode-shaped chat completion body: preamble on first system
/// message, `stream: true`, and a compact six-tool `tools` array.
fn build_body() -> String {
    let body = serde_json::json!({
        "model": "big-pickle",
        "messages": [
            {"role": "system", "content": AGENT_PREAMBLE},
            {"role": "user", "content": "Reply with exactly one word: hello"},
        ],
        "stream": true,
        "tools": vec![
            serde_json::json!({
                "type": "function",
                "function": {"name": "read", "description": "Read a file", "parameters": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}}
            }),
            serde_json::json!({
                "type": "function",
                "function": {"name": "write", "description": "Write a file", "parameters": {"type": "object", "properties": {"path": {"type": "string"}, "content": {"type": "string"}}, "required": ["path", "content"]}}
            }),
            serde_json::json!({
                "type": "function",
                "function": {"name": "edit", "description": "Edit a file", "parameters": {"type": "object", "properties": {"path": {"type": "string"}, "oldString": {"type": "string"}, "newString": {"type": "string"}}, "required": ["path", "oldString", "newString"]}}
            }),
            serde_json::json!({
                "type": "function",
                "function": {"name": "glob", "description": "Search files", "parameters": {"type": "object", "properties": {"pattern": {"type": "string"}, "path": {"type": "string"}}, "required": ["pattern"]}}
            }),
            serde_json::json!({
                "type": "function",
                "function": {"name": "grep", "description": "Search content", "parameters": {"type": "object", "properties": {"pattern": {"type": "string"}}, "required": ["pattern"]}}
            }),
            serde_json::json!({
                "type": "function",
                "function": {"name": "shell", "description": "Run a command", "parameters": {"type": "object", "properties": {"command": {"type": "string"}}, "required": ["command"]}}
            }),
        ],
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

#[cfg(target_os = "android")]
mod android_ui {
    use super::probe;
    use android_activity::{AndroidApp, MainEvent, PollEvent};
    use jni::{objects::JString, refs::Global};
    use std::sync::mpsc;

    jni::bind_java_type! { Context => "android.content.Context" }
    jni::bind_java_type! {
        Activity => "android.app.Activity",
        type_map {
            Context => "android.content.Context",
        },
        is_instance_of {
            context: Context
        },
    }
    jni::bind_java_type! {
        Toast => "android.widget.Toast",
        type_map {
            Context => "android.content.Context",
        },
        methods {
            // `Toast.makeText(Context, CharSequence, int)` — the text parameter
            // is a `CharSequence`, so bind it as `JCharSequence` (a `JString`
            // converts into it via the generated `AsRef` impl).
            static fn make_text(context: Context, text: JCharSequence, duration: i32) -> Toast,
            fn show(),
        }
    }

    /// Show a Toast on the Java main thread. Safe to call from any thread.
    pub fn toast(outer_app: &AndroidApp, msg: &str) {
        let app = outer_app.clone();
        let msg = msg.to_owned();
        outer_app.run_on_java_main_thread(Box::new(move || {
            let jvm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as _) };
            if let Err(err) = jvm.attach_current_thread(|env| -> jni::errors::Result<()> {
                let activity: jni::sys::jobject = app.activity_as_ptr() as _;
                let activity = unsafe { env.as_cast_raw::<Global<Activity>>(&activity)? };
                let message = JString::new(env, &msg)?;
                let t = Toast::make_text(env, activity.as_ref(), &message, 1i32)?;
                t.show(env)?;
                Ok(())
            }) {
                log::error!("android-probe: toast failed: {err:?}");
            }
        }));
    }

    /// Run the probe, show result as Toast, then keep the activity alive.
    pub fn run(app: AndroidApp) {
        android_logger::init_once(
            android_logger::Config::default().with_max_level(log::LevelFilter::Info),
        );
        log::info!("android-probe: starting gate probe (rustls TLS)");
        toast(&app, "Probing free-tier gate…");

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(probe());
        });

        // Poll events while waiting so the activity stays responsive.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let verdict = loop {
            match rx.try_recv() {
                Ok(v) => break v,
                Err(mpsc::TryRecvError::Disconnected) => break "probe thread died".to_string(),
                Err(mpsc::TryRecvError::Empty) => {
                    app.poll_events(Some(std::time::Duration::from_millis(200)), |_| {});
                    if std::time::Instant::now() >= deadline {
                        break "probe timed out after 30s".to_string();
                    }
                }
            }
        };

        log::info!("android-probe RESULT: {verdict}");
        println!("android-probe RESULT: {verdict}");
        toast(&app, &verdict);

        // Keep the activity alive until the user closes it. Re-show the
        // verdict whenever the app resumes, so a missed Toast can be seen
        // again just by switching away and back.
        loop {
            let shown = verdict.clone();
            app.poll_events(Some(std::time::Duration::from_millis(500)), |event| {
                if let PollEvent::Main(MainEvent::Resume { .. }) = event {
                    toast(&app, &shown);
                }
            });
        }
    }
}

/// NativeActivity entry point (Android only).
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    android_ui::run(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_identity_matches_opencode_shape() {
        let (session, project) = mint_identity(1_700_000_000_000);
        assert!(session.starts_with("ses_"), "{session}");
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
