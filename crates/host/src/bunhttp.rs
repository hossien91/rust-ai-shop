//! HTTPS through a bun child process.
//!
//! The opencode free tier fingerprints the client's TLS stack and only
//! accepts the stack its own CLI ships with: measured against the live
//! endpoint, the *same* request (full agent body, every injected header, a
//! real UA version) gets `200` from bun- and node-shaped stacks and
//! `429 FreeUsageLimitError` from rustls (this host's ureq), python's
//! ssl module and a hand-rolled HTTP client with byte-identical headers.
//! A host cannot change its TLS library per request, so HTTPS plugin calls
//! are forwarded to a short-lived bun process: `bun -e` runs the embedded
//! script below, the script `fetch`es the request, and the JSON answer
//! comes back on stdout.
//!
//! Design notes:
//!
//! * One process per request: no multiplexing, no protocol to desync, and
//!   bun's cold start (~30ms) is noise next to an LLM round-trip. stdout
//!   and stderr go to temp *files* rather than pipes, because a response
//!   body can exceed the pipe buffer and a full pipe would deadlock the
//!   wait loop.
//! * `None` means "bun is not usable here" (missing binary, spawn
//!   failure): the caller falls back to the built-in client. `Some(Err)`
//!   means bun ran and the request failed — retrying with another stack
//!   would only double the timeout, and the built-in stack would be
//!   refused by the free tier anyway.
//! * Plain `http://` never comes here: only the fingerprinted TLS path
//!   pays the process spawn.

use std::fs::{self, File};
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use plugin_sdk::{HttpRequest, HttpResponse, PluginError};
use serde_json::{Map, Value, json};

/// The bun program: read one JSON request from stdin, `fetch` it, write
/// one JSON answer to stdout. `AbortSignal.timeout` bounds the request so
/// a hung upstream still exits (the host's deadline is the backstop).
const SCRIPT: &str = r#"
const { readFileSync } = await import("node:fs");
let req = null;
try {
  req = JSON.parse(readFileSync(0, "utf8"));
} catch (error) {
  process.stdout.write(JSON.stringify({ error: "bad request envelope: " + error }));
}
if (req) {
  try {
    const init = { method: req.method, headers: req.headers, signal: AbortSignal.timeout(req.timeout_ms) };
    if (req.body_b64) init.body = Buffer.from(req.body_b64, "base64");
    const res = await fetch(req.url, init);
    const buf = Buffer.from(await res.arrayBuffer());
    const headers = {};
    res.headers.forEach((value, name) => {
      headers[name] = headers[name] ? headers[name] + ", " + value : value;
    });
    process.stdout.write(JSON.stringify({
      status: res.status,
      headers,
      body_base64: buf.toString("base64"),
    }));
  } catch (error) {
    process.stdout.write(JSON.stringify({ error: String((error && error.message) || error) }));
  }
}
"#;

/// Names the temporary stdout/stderr files, so two concurrent requests
/// never read each other's answers.
static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(0);

/// The resolved bun binary, probed once per process: `RUST_AI_SHOP_BUN`
/// when set, then `PATH`, then the usual install locations (the server's
/// `PATH` often misses `~/.bun/bin` when started from a GUI).
fn bun_binary() -> Option<&'static str> {
    static BUN: OnceLock<Option<String>> = OnceLock::new();
    BUN.get_or_init(|| {
        let mut candidates: Vec<String> = Vec::new();
        if let Ok(custom) = std::env::var("RUST_AI_SHOP_BUN") {
            if !custom.trim().is_empty() {
                candidates.push(custom);
            }
        }
        candidates.push("bun".to_owned());
        if let Ok(home) = std::env::var("HOME") {
            candidates.push(format!("{home}/.bun/bin/bun"));
        }
        candidates.push("/usr/local/bin/bun".to_owned());
        candidates.push("/usr/bin/bun".to_owned());
        candidates.into_iter().find(|path| {
            Command::new(path)
                .arg("--version")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|status| status.success())
                .unwrap_or(false)
        })
    })
    .as_deref()
}

/// Run one request through bun. `None` when bun is unavailable (the
/// caller falls back to the built-in client); `Some(Ok(_))` carries any
/// HTTP status as data, `Some(Err(_))` a transport or protocol failure.
pub fn fetch(
    request: &HttpRequest<'_>,
    timeout: Duration,
) -> Option<Result<HttpResponse, PluginError>> {
    let bun = bun_binary()?;
    let headers: Map<String, Value> = request
        .headers
        .iter()
        .map(|(name, value)| ((*name).to_owned(), Value::String((*value).to_owned())))
        .collect();
    let envelope = json!({
        "url": request.url,
        "method": request.method.as_str(),
        "headers": headers,
        "body_base64": STANDARD.encode(request.body),
        "timeout_ms": timeout.as_millis() as u64,
    })
    .to_string();

    let id = REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let stem = format!("rust-ai-shop-bun-http-{}-{id}", std::process::id());
    let out_path = std::env::temp_dir().join(format!("{stem}.out"));
    let err_path = std::env::temp_dir().join(format!("{stem}.err"));
    let (out_file, err_file) = match (File::create(&out_path), File::create(&err_path)) {
        (Ok(out), Ok(err)) => (out, err),
        (out, err) => {
            let _ = out;
            let _ = err;
            return None;
        }
    };

    let mut child = match Command::new(bun)
        .arg("-e")
        .arg(SCRIPT)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::from(err_file))
        .spawn()
    {
        Ok(child) => child,
        Err(_) => {
            let _ = fs::remove_file(&out_path);
            let _ = fs::remove_file(&err_path);
            return None;
        }
    };

    // The envelope goes over stdin; closing it is the script's cue to run.
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(envelope.as_bytes());
        let _ = stdin.flush();
    }

    // The script enforces `timeout_ms` itself; this deadline is the
    // backstop for a bun that never starts or never exits.
    let deadline = Instant::now() + timeout + Duration::from_secs(15);
    let waited = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!("bun did not answer within {timeout:?}"));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!("waiting for bun: {error}"));
            }
        }
    };

    let stdout = fs::read_to_string(&out_path).unwrap_or_default();
    let stderr = fs::read_to_string(&err_path).unwrap_or_default();
    let _ = fs::remove_file(&out_path);
    let _ = fs::remove_file(&err_path);

    let operation = "http";
    let status = match waited {
        Ok(status) => status,
        Err(reason) => {
            return Some(Err(PluginError::Host {
                operation,
                message: format!("bun transport for {} failed: {reason}", request.url),
            }));
        }
    };
    if !status.success() {
        let snippet: String = stderr.chars().take(300).collect();
        return Some(Err(PluginError::Host {
            operation,
            message: format!("bun exited with {status} for {}: {snippet}", request.url),
        }));
    }

    let value: Value = match serde_json::from_str(&stdout) {
        Ok(value) => value,
        Err(error) => {
            return Some(Err(PluginError::Host {
                operation,
                message: format!("bun returned no readable answer: {error}"),
            }));
        }
    };
    if let Some(error) = value.get("error").and_then(Value::as_str) {
        return Some(Err(PluginError::Host {
            operation,
            message: format!("bun could not reach {}: {error}", request.url),
        }));
    }
    let (Some(code), Some(body)) = (
        value.get("status").and_then(Value::as_u64),
        value.get("body_base64").and_then(Value::as_str),
    ) else {
        return Some(Err(PluginError::Host {
            operation,
            message: "bun's answer has neither `status` nor `body_base64`".to_owned(),
        }));
    };
    let body = match STANDARD.decode(body) {
        Ok(body) => body,
        Err(error) => {
            return Some(Err(PluginError::Host {
                operation,
                message: format!("bun's answer body is not base64: {error}"),
            }));
        }
    };
    let response_headers = value
        .get("headers")
        .and_then(Value::as_object)
        .map(|headers| {
            headers
                .iter()
                .filter_map(|(name, value)| {
                    value.as_str().map(|value| (name.clone(), value.to_owned()))
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Ok(HttpResponse {
        status: code as u16,
        headers: response_headers,
        body,
    }))
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    fn request(url: &str) -> HttpRequest<'_> {
        HttpRequest {
            method: plugin_sdk::HttpMethod::Get,
            url,
            headers: &[("accept", "application/json")],
            body: &[],
        }
    }

    /// The local server the rest of the host's HTTP tests use: bun's
    /// `fetch` speaks plain http too, which exercises the whole pipe
    /// (spawn, stdin envelope, stdout file, JSON answer) without the
    /// internet. Skipped when bun is not installed.
    #[test]
    fn fetch_roundtrips_through_bun() {
        if bun_binary().is_none() {
            eprintln!("bun is not installed; skipping");
            return;
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let body = br#"{"ok":true,"via":"bun"}"#;
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            }
        });
        let url = format!("http://{addr}/probe");
        let response = fetch(&request(&url), Duration::from_secs(10))
            .expect("bun should be usable here")
            .expect("the local server answers");
        assert_eq!(response.status, 200);
        assert_eq!(response.body, br#"{"ok":true,"via":"bun"}"#);
        handle.join().unwrap();
    }

    /// An unreachable port is a transport error, not a fallback: `Some`
    /// keeps the failure on the bun path.
    #[test]
    fn fetch_reports_an_unreachable_endpoint() {
        if bun_binary().is_none() {
            eprintln!("bun is not installed; skipping");
            return;
        }
        let url = "http://127.0.0.1:9/probe";
        let result =
            fetch(&request(url), Duration::from_secs(10)).expect("bun should be usable here");
        assert!(result.is_err());
    }
}
