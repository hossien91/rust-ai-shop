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
//! The transport is `javax.net.ssl.HttpsURLConnection` over JNI, so the
//! TLS handshake rides Android's system Conscrypt (BoringSSL family) —
//! the same fingerprint family opencode's own client presents. The HTTP
//! verdict (200 or 429) appears as a Toast on the device screen.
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
//! `HTTP 200 (conscrypt) — ...` or `HTTP 429 ...`). If the Toast is
//! missed, switch away and back: it re-shows on every resume.

use std::sync::atomic::{AtomicU64, Ordering};

/// The chat completions endpoint (mirrors `zenproxy::CHAT_COMPLETIONS_URL`).
pub const CHAT_COMPLETIONS_URL: &str = "https://opencode.ai/inference/openai/v1/chat/completions";

/// The user agent the free tier expects (mirrors `zenproxy::USER_AGENT`).
/// `0.0.0` is refused with `426 UpgradeRequired`, so this is a real version.
pub const USER_AGENT: &str = "opencode/latest/2.6.7/cli";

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
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// Mint a fresh session identity for `now_ms`, in opencode's own shapes:
/// `ses_` + 12 hex of `~(ms * 0x1000 + counter)` + 14 random base62
/// characters, plus a 40-hex `sha1`-shaped project id. Mirrors
/// `zenproxy::ZenIdentity::mint`.
pub fn mint_identity(now_ms: u64) -> (String, String) {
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
pub fn fresh_trace() -> (String, String, String) {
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

/// The opencode agent preamble the free tier expects. Mirrors the structure of
/// `zenproxy`'s captured `agent-preamble.txt` (the exact body shape that the
/// free tier answered 200 for), condensed to the agent-identity core.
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
- Explain what you did and why, without padding.

# Working in codebases
- Keep changes consistent with the structure, naming, style, and patterns of the surrounding code.
- Treat unfamiliar files or changes as potential user work and investigate before deleting or overwriting them.
- Prefer small, focused changes over large rewrites.
- Verify your work when a tool makes it possible, such as reading back a file you wrote.

# Tools
- You have tools for reading, writing and editing files; searching paths and contents; running shell commands; fetching web content; asking the user; and spawning subagents.
- Use the most specific tool for the job. Reach for the shell only when no dedicated tool fits.

# Your Model
- Name: Big Pickle
- Provider ID: opencode
- Model ID: big-pickle"#;

/// Build the opencode-shaped chat completion body: preamble on first system
/// message, `stream: true`, and the twelve-tool `tools` array opencode's own
/// CLI declares (mirrors `zenproxy`'s captured `agent-tools.json`).
pub fn build_body() -> String {
    let tool = |name: &str, description: &str, properties: serde_json::Value, required: &[&str]| {
        serde_json::json!({
            "type": "function",
            "function": {
                "name": name,
                "description": description,
                "parameters": {"type": "object", "properties": properties, "required": required},
            }
        })
    };
    let str_prop = |desc: &str| serde_json::json!({"type": "string", "description": desc});
    let body = serde_json::json!({
        "model": "big-pickle",
        "messages": [
            {"role": "system", "content": AGENT_PREAMBLE},
            {"role": "user", "content": "Reply with exactly one word: hello"},
        ],
        "stream": true,
        "tools": vec![
            tool("edit", "Edit the contents of a file by finding and replacing exact text.",
                serde_json::json!({"path": str_prop("path to the file"), "oldString": str_prop("exact text to replace"), "newString": str_prop("replacement text")}),
                &["path", "oldString", "newString"]),
            tool("glob", "Search file paths using a glob pattern (examples: \"**/*.ts\", \"src/**/*\").",
                serde_json::json!({"pattern": str_prop("glob pattern"), "path": str_prop("directory to search in")}),
                &["pattern"]),
            tool("grep", "Search file contents using a regular expression.",
                serde_json::json!({"pattern": str_prop("regex pattern"), "path": str_prop("directory to search in")}),
                &["pattern"]),
            tool("question", "Ask the user a decision or clarification question.",
                serde_json::json!({"questions": serde_json::json!({"type": "array", "items": {"type": "string"}, "description": "questions to ask"})}),
                &["questions"]),
            tool("read", "Read the contents of a file or directory.",
                serde_json::json!({"path": str_prop("path to the file or directory")}),
                &["path"]),
            tool("shell", "Execute a shell command and return its output.",
                serde_json::json!({"command": str_prop("the shell command to run")}),
                &["command"]),
            tool("skill", "Load a specialized skill's instructions and resources into the current session.",
                serde_json::json!({"id": str_prop("the skill id to load")}),
                &["id"]),
            tool("subagent", "Spawns an agent in a child session to work on the specified task.",
                serde_json::json!({"agent": str_prop("agent type"), "description": str_prop("short task description"), "prompt": str_prop("full task prompt")}),
                &["agent", "description", "prompt"]),
            tool("webfetch", "Fetch content from an HTTP or HTTPS URL and return it as text.",
                serde_json::json!({"url": str_prop("the URL to fetch")}),
                &["url"]),
            tool("websearch", "Search the web using the user's selected search integration.",
                serde_json::json!({"query": str_prop("the search query")}),
                &["query"]),
            tool("write", "Writes a file to the local filesystem, overwriting if one exists.",
                serde_json::json!({"path": str_prop("path to the file"), "content": str_prop("file content")}),
                &["path", "content"]),
            tool("execute", "Run JavaScript in a confined Code Mode runtime to script tool calls.",
                serde_json::json!({"code": str_prop("the JavaScript to run")}),
                &["code"]),
        ],
    });
    serde_json::to_string(&body).expect("serialise the probe body")
}

/// Truncate `text` to at most `chars` characters for a log snippet.
pub fn snippet(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

#[cfg(target_os = "android")]
use android_activity::AndroidApp;

#[cfg(target_os = "android")]
mod android_ui {
    use super::{
        CHAT_COMPLETIONS_URL, USER_AGENT, build_body, fresh_trace, mint_identity, now_ms, snippet,
    };
    use android_activity::{AndroidApp, MainEvent, PollEvent};
    use jni::{JavaVM, objects::JString, refs::Global};
    use std::sync::{Arc, Mutex};

    // --- UI bindings -------------------------------------------------------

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

    // --- HTTP bindings (Conscrypt via javax.net.ssl.HttpsURLConnection) ----

    jni::bind_java_type! {
        Url => "java.net.URL",
        type_map {
            URLConnection => "java.net.URLConnection",
        },
        constructors {
            fn new(spec: JString),
        },
        methods {
            fn open_connection() -> URLConnection,
        }
    }
    jni::bind_java_type! {
        // Exists so `URL.openConnection()`'s return type maps to
        // java.net.URLConnection; every call is made on HttpsURLConnection.
        URLConnection => "java.net.URLConnection",
    }
    jni::bind_java_type! {
        HttpsURLConnection => "javax.net.ssl.HttpsURLConnection",
        type_map {
            InputStream => "java.io.InputStream",
            OutputStream => "java.io.OutputStream",
        },
        methods {
            fn set_request_method(method: JString),
            fn set_do_output(value: bool),
            fn set_request_property(name: JString, value: JString),
            fn set_connect_timeout(ms: i32),
            fn set_read_timeout(ms: i32),
            fn get_output_stream() -> OutputStream,
            fn get_input_stream() -> InputStream,
            fn get_error_stream() -> InputStream,
            fn disconnect(),
            // `getResponseCode()` returns a primitive int, not a boxed
            // Integer — binding it as `Integer` yields the wrong JNI
            // descriptor and a NoSuchMethodError at runtime.
            fn get_response_code() -> i32,
            fn get_header_field(name: JString) -> JString,
        }
    }
    jni::bind_java_type! {
        InputStream => "java.io.InputStream",
        methods {
            fn read() -> i32,
            fn close(),
        }
    }
    jni::bind_java_type! {
        OutputStream => "java.io.OutputStream",
        methods {
            fn write(byte: i32),
            fn close(),
        }
    }

    /// One gate probe over Conscrypt (Android's system TLS, BoringSSL family)
    /// through `javax.net.ssl.HttpsURLConnection`, so the ClientHello carries
    /// the same fingerprint family opencode's own client presents. Returns the
    /// verdict and the parsed `retry-after` seconds when the free tier answers
    /// 429. Runs on the calling thread (attaching it to the JVM first).
    fn single_probe(vm: &JavaVM) -> (String, Option<u64>) {
        let (session, project) = mint_identity(now_ms());
        let (trace, span, _b3_parent) = fresh_trace();
        let body = build_body();
        // Header shapes mirror the request the free tier answered 200 for:
        // W3C traceparent, and a single-trace-id `b3` (what opencode's own
        // client sends), not the multi-header B3 variant.
        let traceparent = format!("00-{trace}-{span}-01");
        let b3 = trace.clone();

        vm.attach_current_thread(move |env| -> jni::errors::Result<(String, Option<u64>)> {
            let url_spec = JString::new(env, CHAT_COMPLETIONS_URL)?;
            let url = Url::new(env, &url_spec)?;
            let base = url.open_connection(env)?;
            // For an https:// URL the runtime object is always an
            // HttpsURLConnection; the generated from_raw re-wraps it.
            let conn = unsafe { HttpsURLConnection::from_raw(env, base.into_raw()) };

            let post = JString::new(env, "POST")?;
            conn.set_request_method(env, &post)?;
            conn.set_do_output(env, true)?;
            conn.set_connect_timeout(env, 10_000)?;
            conn.set_read_timeout(env, 15_000)?;

            let headers = [
                ("Authorization", "Bearer public"),
                ("Content-Type", "application/json"),
                ("Accept", "*/*"),
                ("User-Agent", USER_AGENT),
                ("traceparent", traceparent.as_str()),
                ("b3", b3.as_str()),
                ("x-opencode-client", "cli"),
                ("x-opencode-project", project.as_str()),
                ("x-opencode-session", session.as_str()),
                ("x-opencode-session-id", session.as_str()),
                ("x-session-affinity", session.as_str()),
                ("x-session-id", session.as_str()),
            ];
            for (name, value) in headers {
                let jname = JString::new(env, name)?;
                let jvalue = JString::new(env, value)?;
                conn.set_request_property(env, &jname, &jvalue)?;
            }

            let out = conn.get_output_stream(env)?;
            for byte in body.as_bytes() {
                out.write(env, *byte as i32)?;
            }
            out.close(env)?;

            let code = conn.get_response_code(env)?;

            let stream = if (200..400).contains(&code) {
                conn.get_input_stream(env)?
            } else {
                conn.get_error_stream(env)?
            };
            let mut text = String::new();
            if !stream.is_null() {
                let mut bytes = Vec::new();
                // Cap the read: a streaming (SSE) 200 answer can stay open for
                // tens of seconds while the model reasons, and the probe only
                // needs a snippet to confirm the verdict — not the whole body.
                const MAX_BODY_BYTES: usize = 8192;
                while bytes.len() < MAX_BODY_BYTES {
                    let b = stream.read(env)?;
                    if b == -1 {
                        break;
                    }
                    bytes.push(b as u8);
                }
                stream.close(env)?;
                text = String::from_utf8_lossy(&bytes).into_owned();
            }
            conn.disconnect(env)?;

            // The free tier answers 429 with a `retry-after` header; parse it so
            // the retry loop can wait the cooldown window before trying again.
            let mut retry_after: Option<u64> = None;
            if code == 429 {
                let header = JString::new(env, "retry-after")?;
                let value = conn.get_header_field(env, &header)?;
                if !value.is_null() {
                    if let Ok(secs) = value.try_to_string(env) {
                        retry_after = secs.trim().parse().ok();
                    }
                }
            }
            let retry_note = retry_after
                .map(|s| format!(" retry after {s}s"))
                .unwrap_or_default();
            let verdict = format!(
                "HTTP {code} (conscrypt){retry_note} — {}",
                snippet(&text, 200)
            );
            Ok((verdict, retry_after))
        })
        .unwrap_or_else(|err| (format!("request error (conscrypt) — {err:?}"), None))
    }

    /// Probe the gate, retrying while the free tier answers 429
    /// `FreeUsageLimitError`. That verdict is the shared-bucket cooldown, not a
    /// personal allowance: the bucket lifts after a `retry-after` window, so
    /// wait it (capped so the UI never hangs) and retry with a fresh identity
    /// until it answers or the attempts run out.
    pub fn jni_probe(vm: &JavaVM) -> String {
        const MAX_ATTEMPTS: u32 = 4;
        for attempt in 1..=MAX_ATTEMPTS {
            let (verdict, retry_after) = single_probe(vm);
            if !verdict.starts_with("HTTP 429") {
                return verdict;
            }
            if attempt == MAX_ATTEMPTS {
                return format!("{verdict} [429 after {MAX_ATTEMPTS} attempts]");
            }
            let wait = retry_after.unwrap_or(8).clamp(3, 30);
            std::thread::sleep(std::time::Duration::from_secs(wait));
        }
        unreachable!()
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
        log::info!("android-probe: starting gate probe (conscrypt TLS via JNI)");
        toast(&app, "Probing free-tier gate…");

        let jvm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as _) };
        let shared = Arc::new(Mutex::new(String::new()));

        // First probe on a background thread; it stores the verdict.
        {
            let s = shared.clone();
            let j = jvm.clone();
            std::thread::spawn(move || {
                let v = jni_probe(&j);
                *s.lock().unwrap() = v;
            });
        }

        // Poll events while waiting so the activity stays responsive. The probe
        // retries on 429 (shared-bucket cooldown), so allow up to ~2 minutes.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        let verdict = loop {
            let current = shared.lock().unwrap().clone();
            if !current.is_empty() {
                break current;
            }
            app.poll_events(Some(std::time::Duration::from_millis(200)), |_| {});
            if std::time::Instant::now() >= deadline {
                break "probe timed out after 120s".to_string();
            }
        };

        log::info!("android-probe RESULT: {verdict}");
        println!("android-probe RESULT: {verdict}");
        toast(&app, &verdict);

        // Keep the activity alive. On every resume, re-show the verdict; if
        // it was a 429, kick off a fresh probe — the free quota may have
        // reset by the time the user comes back.
        loop {
            app.poll_events(Some(std::time::Duration::from_millis(500)), |event| {
                if let PollEvent::Main(MainEvent::Resume { .. }) = event {
                    let current = shared.lock().map(|g| g.clone()).unwrap_or_default();
                    if current.is_empty() {
                        return;
                    }
                    toast(&app, &current);
                    if current.contains("429") {
                        *shared.lock().unwrap() = "Re-probing free-tier gate…".to_string();
                        toast(&app, "Re-probing free-tier gate…");
                        let j2 = jvm.clone();
                        let s2 = shared.clone();
                        std::thread::spawn(move || {
                            let v = jni_probe(&j2);
                            *s2.lock().unwrap() = v;
                        });
                    }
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
