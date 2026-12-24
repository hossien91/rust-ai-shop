//! Integration test for the built-in HTTP client (phase 6 groundwork).
//!
//! A one-shot loopback listener stands in for an API endpoint: no internet
//! access, the test only ever talks to `127.0.0.1` on an ephemeral port.
//! It checks the full round trip (method, headers, body out; status,
//! headers, body back), that a 4xx reaches the caller as data rather than
//! as an error — OpenAI-style APIs report failures as JSON bodies — and
//! that an unreachable endpoint is a typed error.

use std::{
    collections::HashMap,
    io::{Read, Write},
    net::TcpListener,
    sync::mpsc,
    thread,
};

use host::{builtin, runtime::BuiltinsServices};
use kernel::Registry;
use plugin_sdk::{HttpMethod, HttpRequest, PluginError, RuntimeServices};
use tempfile::tempdir;

/// Spawn a one-shot HTTP server that records the raw request it received
/// and replies with the given status line, extra headers and body.
///
/// Returns the base URL and a channel yielding `"REQUEST_HEAD\nBODY:..."`.
fn one_shot_server(
    status_line: &str,
    extra_headers: &str,
    body: &str,
) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("loopback listener");
    let address = listener.local_addr().expect("bound address");
    let (sender, receiver) = mpsc::channel();
    let status_line = status_line.to_owned();
    let extra_headers = extra_headers.to_owned();
    let body = body.to_owned();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if stream.read(&mut byte).unwrap_or(0) == 0 {
                break;
            }
            head.push(byte[0]);
        }
        let head_text = String::from_utf8_lossy(&head).into_owned();
        let length = head_text
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .map(|value| value.trim().parse::<usize>().unwrap_or(0))
            })
            .unwrap_or(0);
        let mut rest = vec![0u8; length];
        stream.read_exact(&mut rest).ok();
        let response = format!(
            "HTTP/1.1 {status_line}\r\n{extra_headers}content-length: {}\r\n\
             connection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
        let _ = sender.send(format!(
            "{head_text}\nBODY:{}",
            String::from_utf8_lossy(&rest)
        ));
    });
    (format!("http://{address}"), receiver)
}

/// The builtins under test, installed into a throw-away data directory.
/// The directory is returned alongside so it outlives the services.
fn services() -> (BuiltinsServices, tempfile::TempDir) {
    let data = tempdir().expect("temp dir");
    let registry = Registry::new();
    let builtins = builtin::install(&registry, data.path()).expect("install");
    (BuiltinsServices::new(builtins), data)
}

#[test]
fn http_posts_and_returns_status_headers_and_body() {
    let (url, received) = one_shot_server(
        "200 OK",
        "content-type: application/json\r\nx-req: abc\r\n",
        "{\"ok\":true}",
    );
    let (services, _data) = services();

    let response = services
        .http(HttpRequest {
            method: HttpMethod::Post,
            url: &format!("{url}/v1/chat/completions"),
            headers: &[
                ("content-type", "application/json"),
                ("authorization", "Bearer test-key"),
            ],
            body: br#"{"messages":[]}"#,
        })
        .expect("round trip");

    assert_eq!(response.status, 200);
    assert!(response.is_success());
    assert_eq!(response.text().expect("utf-8"), "{\"ok\":true}");
    let headers: HashMap<String, String> = response.headers.into_iter().collect();
    assert_eq!(
        headers.get("content-type").map(String::as_str),
        Some("application/json")
    );
    assert_eq!(headers.get("x-req").map(String::as_str), Some("abc"));

    let request = received.recv().expect("recorded request");
    let lower = request.to_ascii_lowercase();
    assert!(
        lower.starts_with("post /v1/chat/completions http/1.1"),
        "{request}"
    );
    assert!(
        lower.contains("content-type: application/json"),
        "{request}"
    );
    assert!(
        lower.contains("authorization: bearer test-key"),
        "{request}"
    );
    assert!(request.contains(r#"{"messages":[]}"#), "{request}");
}

#[test]
fn http_surfaces_a_4xx_body_as_data_not_as_an_error() {
    let (url, _received) = one_shot_server(
        "429 Too Many Requests",
        "content-type: application/json\r\n",
        "{\"error\":\"slow down\"}",
    );
    let (services, _data) = services();

    let response = services
        .http(HttpRequest::get(&url))
        .expect("a 4xx is a response, not a failure");
    assert_eq!(response.status, 429);
    assert!(!response.is_success());
    assert_eq!(response.text().expect("utf-8"), "{\"error\":\"slow down\"}");
}

#[test]
fn http_reports_an_unreachable_endpoint_as_a_typed_error() {
    // Bind and immediately drop to learn a port nothing listens on.
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").expect("loopback");
        listener.local_addr().expect("bound").port()
    };
    let (services, _data) = services();

    match services
        .http(HttpRequest::get(&format!(
            "http://127.0.0.1:{port}/v1/models"
        )))
        .expect_err("connection refused")
    {
        PluginError::Host { operation, message } => {
            assert_eq!(operation, "http");
            assert!(message.contains(&port.to_string()), "{message}");
        }
        other => panic!("expected a Host error, got {other:?}"),
    }
}
