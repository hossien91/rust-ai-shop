//! The storage sidecar: a tiny process that speaks the JSON-line protocol
//! documented in [`host::sidecar`] and provides `kv.set`, `kv.get`, `log`
//! tools backed by SQLite.
//!
//! It implements the sidecar protocol version 1: announce `ready`, answer
//! `load` / `start` / `call` / `ping` / `stop` by request id, refuse
//! capabilities it was not granted with status code 2, and emit `log` events
//! on stdout.
//!
//! The granted capabilities arrive in `RUST_AI_SHOP_CAPABILITIES`, exactly
//! as the host computed them from the sandbox.

use std::{
    io::{self, Write},
    path::Path,
    process::ExitCode,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

/// Same variable the host's sidecar runtime sets at spawn
/// (`host::sidecar::ENV_CAPABILITIES`); spelled out here so this fixture
/// stays a plain process that does not link the host.
const ENV_CAPABILITIES: &str = "RUST_AI_SHOP_CAPABILITIES";

/// Path to the SQLite database file relative to the working directory.
const DB_PATH: &str = "storage.sqlite";

/// Errors that the sidecar can produce.
#[derive(Debug)]
#[allow(dead_code)] // Document possible error states even if not all are used yet.
enum SidecarError {
    Sqlite(String),
    CapabilityMissing,
    InvalidInput(String),
}

impl std::fmt::Display for SidecarError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SidecarError::Sqlite(msg) => write!(f, "SQLite error: {msg}"),
            SidecarError::CapabilityMissing => write!(f, "capability `kv` was not granted"),
            SidecarError::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
        }
    }
}

/// State remembered between requests.
struct State {
    loaded: bool,
    started: bool,
    kv: SqliteKv,
    granted: Vec<String>,
}

struct SqliteKv {
    connection: Connection,
}

impl SqliteKv {
    fn open(path: &Path) -> Result<Self, SidecarError> {
        let conn = Connection::open(path).map_err(|e| SidecarError::Sqlite(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;\n\
             PRAGMA synchronous=FULL;\n\
             CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )
        .map_err(|e| SidecarError::Sqlite(e.to_string()))?;
        Ok(Self { connection: conn })
    }

    fn set(&mut self, key: &str, value: &str) -> Result<(), SidecarError> {
        self.connection
            .execute(
                "INSERT INTO kv (key, value) VALUES (?1, ?2) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(|e| SidecarError::Sqlite(e.to_string()))?;
        Ok(())
    }

    fn get(&self, key: &str) -> Result<Option<String>, SidecarError> {
        let value: Option<String> = self
            .connection
            .query_row("SELECT value FROM kv WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()
            .map_err(|e| SidecarError::Sqlite(e.to_string()))?;
        Ok(value)
    }

    /// Delete the key; deleting a missing key is `Ok(())`, at parity with
    /// the JSONL store.
    fn remove(&mut self, key: &str) -> Result<(), SidecarError> {
        self.connection
            .execute("DELETE FROM kv WHERE key = ?1", [key])
            .map_err(|e| SidecarError::Sqlite(e.to_string()))?;
        Ok(())
    }
}

impl State {
    fn has(&self, capability: &str) -> bool {
        self.granted.iter().any(|held| held == capability)
    }

    fn handle_call(&mut self, request: &Value, id: u64) -> Value {
        if !self.started {
            return reply_error(id, 1, "plugin is not started", None);
        }
        let tool = request.get("tool").and_then(Value::as_str).unwrap_or("");
        let input = request.get("input").and_then(Value::as_str).unwrap_or("");
        // `input` is base64 of opaque bytes; decode first.
        let decoded = STANDARD.decode(input).unwrap_or_default();
        match tool {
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
                match self.kv.set(key, value) {
                    Ok(()) => reply_ok(id),
                    Err(e) => reply_error(id, 5, &e.to_string(), Some("kv")),
                }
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
                match self.kv.get(key) {
                    Ok(Some(value)) => {
                        json!({ "id": id, "ok": true, "output": STANDARD.encode(&value) })
                    }
                    Ok(None) => json!({ "id": id, "ok": true, "output": "" }),
                    Err(e) => reply_error(id, 5, &e.to_string(), Some("kv")),
                }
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
                match self.kv.remove(key) {
                    Ok(()) => reply_ok(id),
                    Err(e) => reply_error(id, 5, &e.to_string(), Some("kv")),
                }
            }
            "log" => {
                if !self.has("log") {
                    return reply_error(id, 2, "capability `log` was not granted", Some("log"));
                }
                let message = String::from_utf8_lossy(&STANDARD.decode(input).unwrap_or_default())
                    .into_owned();
                print_event(&json!({"event": "log", "level": "info", "message": message}));
                reply_ok(id)
            }
            "echo" => {
                // Opaque bytes pass through as base64, exactly like the
                // reference `sidecar-echo` fixture.
                json!({ "id": id, "ok": true, "output": input })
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
            eprintln!("storage-sidecar: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    // stderr belongs to the host's log file, so say hello there.
    eprintln!("storage-sidecar: started (pid {})", std::process::id());

    let capabilities = std::env::var(ENV_CAPABILITIES).unwrap_or_default();
    let granted = capabilities
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect();

    // Open (or create) the SQLite database in the plugin directory.
    let db_path = std::path::Path::new(DB_PATH);
    let kv = match SqliteKv::open(db_path) {
        Ok(kv) => kv,
        Err(e) => return Err(format!("failed to open SQLite database: {e}")),
    };

    print_event(&json!({"event": "ready", "version": 1}));

    let mut state = State {
        loaded: false,
        started: false,
        kv,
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
            "call" => state.handle_call(&request, id),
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
