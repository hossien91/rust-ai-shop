//! The reference sidecar: a tiny process that speaks the JSON-line protocol
//! documented in [`host::sidecar`].
//!
//! It backs the phase-4 tests and the `sidecar run` demo, and shows what a
//! real sidecar (Node for zenproxy, an aether binary) has to implement:
//! announce `ready`, answer `load` / `start` / `call` / `ping` / `stop` by
//! request id, refuse capabilities it was not granted with status code 2,
//! and emit `log` events on stdout.
//!
//! The granted capabilities arrive in `RUST_AI_SHOP_CAPABILITIES`, exactly
//! as the host computed them from the sandbox.

use std::{
    collections::BTreeMap,
    io::{self, Write},
    process::ExitCode,
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

/// Same variable the host's sidecar runtime sets at spawn
/// (`host::sidecar::ENV_CAPABILITIES`); spelled out here so this fixture
/// stays a plain process that does not link the host.
const ENV_CAPABILITIES: &str = "RUST_AI_SHOP_CAPABILITIES";

/// What the process remembers between requests.
struct State {
    loaded: bool,
    started: bool,
    kv: BTreeMap<String, String>,
    granted: Vec<String>,
}

impl State {
    fn has(&self, capability: &str) -> bool {
        self.granted.iter().any(|held| held == capability)
    }

    /// Handle one `call` request and build the reply value.
    fn call(&mut self, request: &Value, id: u64) -> Value {
        if !self.started {
            return reply_error(id, 1, "plugin is not started", None);
        }
        let tool = request.get("tool").and_then(Value::as_str).unwrap_or("");
        let input = request.get("input").and_then(Value::as_str).unwrap_or("");
        // `input` is base64 of opaque bytes; the tools that want JSON decode
        // it first (the echo tool passes the original bytes back untouched).
        let decoded = STANDARD.decode(input).unwrap_or_default();
        match tool {
            "echo" => json!({ "id": id, "ok": true, "output": input }),
            "kv.set" => {
                if !self.has("kv") {
                    return reply_error(id, 2, "capability `kv` was not granted", Some("kv"));
                }
                let Ok(arguments) = serde_json::from_slice::<Value>(&decoded) else {
                    return reply_error(id, 4, "input is not a JSON object", None);
                };
                let (Some(key), Some(value)) = (
                    arguments.get("key").and_then(Value::as_str),
                    arguments.get("value").and_then(Value::as_str),
                ) else {
                    return reply_error(id, 4, "input needs string `key` and `value`", None);
                };
                self.kv.insert(key.to_owned(), value.to_owned());
                reply_ok(id)
            }
            "kv.get" => {
                if !self.has("kv") {
                    return reply_error(id, 2, "capability `kv` was not granted", Some("kv"));
                }
                let Ok(arguments) = serde_json::from_slice::<Value>(&decoded) else {
                    return reply_error(id, 4, "input is not a JSON object", None);
                };
                let Some(key) = arguments.get("key").and_then(Value::as_str) else {
                    return reply_error(id, 4, "input needs a string `key`", None);
                };
                let value = self.kv.get(key).map(String::as_str).unwrap_or("");
                json!({ "id": id, "ok": true, "output": STANDARD.encode(value) })
            }
            "kv.del" => {
                if !self.has("kv") {
                    return reply_error(id, 2, "capability `kv` was not granted", Some("kv"));
                }
                let Ok(arguments) = serde_json::from_slice::<Value>(&decoded) else {
                    return reply_error(id, 4, "input is not a JSON object", None);
                };
                let Some(key) = arguments.get("key").and_then(Value::as_str) else {
                    return reply_error(id, 4, "input needs a string `key`", None);
                };
                self.kv.remove(key);
                reply_ok(id)
            }
            "log" => {
                if !self.has("log") {
                    return reply_error(id, 2, "capability `log` was not granted", Some("log"));
                }
                let message = String::from_utf8_lossy(&STANDARD.decode(input).unwrap_or_default())
                    .into_owned();
                // A log event is not a reply: it goes out first, then the
                // reply for the same id follows.
                print_event(&json!({"event": "log", "level": "info", "message": message}));
                reply_ok(id)
            }
            "hang" => {
                // Never answers on purpose: the host must time out, kill
                // the process and fail the call.
                std::thread::sleep(Duration::from_secs(3600));
                reply_ok(id)
            }
            other => reply_error(id, 3, &format!("unknown tool `{other}`"), None),
        }
    }
}

/// `{"id":N,"ok":true}` as the base for a successful reply.
fn reply_ok(id: u64) -> Value {
    json!({ "id": id, "ok": true })
}

/// `{"id":N,"ok":false,"code":C,"error":"..."}` (plus `capability` for a
/// refusal), with the [`Status`] numbering of the WASM ABI.
fn reply_error(id: u64, code: u64, error: &str, capability: Option<&str>) -> Value {
    let mut reply = json!({ "id": id, "ok": false, "code": code, "error": error });
    if let Some(capability) = capability {
        reply["capability"] = json!(capability);
    }
    reply
}

/// Write one protocol line to stdout and flush it.
fn print_event(value: &Value) {
    let mut stdout = io::stdout().lock();
    let _ = writeln!(stdout, "{value}");
    let _ = stdout.flush();
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            // stderr belongs to the host's log file.
            eprintln!("sidecar-echo: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    // stderr belongs to the host's log file, so say hello there.
    eprintln!("sidecar-echo: started (pid {})", std::process::id());

    let capabilities = std::env::var(ENV_CAPABILITIES).unwrap_or_default();
    let granted = capabilities
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect();

    print_event(&json!({"event": "ready", "version": 1}));

    let mut state = State {
        loaded: false,
        started: false,
        kv: BTreeMap::new(),
        granted,
    };
    for line in io::stdin().lines() {
        let line = line.map_err(|error| format!("reading stdin: {error}"))?;
        let request: Value =
            serde_json::from_str(&line).map_err(|error| format!("bad request: {error}"))?;
        let id = request.get("id").and_then(Value::as_u64).unwrap_or(0);
        let command = request.get("cmd").and_then(Value::as_str).unwrap_or("");
        let reply = match command {
            "load" => {
                state.loaded = true;
                reply_ok(id)
            }
            "start" if !state.loaded => reply_error(id, 1, "plugin is not loaded", None),
            "start" => {
                state.started = true;
                reply_ok(id)
            }
            "ping" => reply_ok(id),
            "call" => state.call(&request, id),
            "stop" => {
                print_event(&reply_ok(id));
                return Ok(());
            }
            other => reply_error(id, 1, &format!("unknown command `{other}`"), None),
        };
        print_event(&reply);
    }
    // EOF on stdin: the host is gone; exit quietly.
    Ok(())
}
