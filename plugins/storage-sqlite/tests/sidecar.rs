//! Protocol conformance tests for the `storage-sidecar` process.
//!
//! These spawn the real binary and speak the JSON-line protocol version 1
//! over pipes, exactly the way `host::sidecar` does: ready handshake,
//! `load` / `start` / `call` / `ping` / `stop`, base64 tool payloads and
//! fail-closed capability refusals. No network, no sleeping, no host crate
//! dependency: the sidecar must stay a plain process.

use std::{
    io::{BufRead, BufReader, Lines, Write},
    path::Path,
    process::{ChildStdin, ChildStdout, Command, Stdio},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

type Reader = Lines<BufReader<ChildStdout>>;

/// Spawn a sidecar with `capabilities` granted inside `cwd`, returning its
/// pipes. The working directory keeps the `storage.sqlite` file out of the
/// repository.
fn spawn(capabilities: &str, cwd: &Path) -> (std::process::Child, ChildStdin, Reader) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_storage-sidecar"))
        .env("RUST_AI_SHOP_CAPABILITIES", capabilities)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn storage-sidecar");
    let stdin = child.stdin.take().expect("stdin is piped");
    let stdout = child.stdout.take().expect("stdout is piped");
    (child, stdin, BufReader::new(stdout).lines())
}

/// Send one command and read the next protocol line as JSON.
fn send(stdin: &mut ChildStdin, lines: &mut Reader, id: u64, cmd: &str, extra: Value) -> Value {
    let mut request = json!({ "id": id, "cmd": cmd });
    if let Some(object) = extra.as_object() {
        request
            .as_object_mut()
            .expect("request is an object")
            .extend(object.clone());
    }
    writeln!(stdin, "{request}").expect("write request");
    stdin.flush().expect("flush request");
    let line = lines.next().expect("a reply line").expect("readable line");
    serde_json::from_str(&line).expect("reply is JSON")
}

fn call(stdin: &mut ChildStdin, lines: &mut Reader, id: u64, tool: &str, input: &str) -> Value {
    send(
        stdin,
        lines,
        id,
        "call",
        json!({ "tool": tool, "input": STANDARD.encode(input) }),
    )
}

/// ready → load → start → kv.set → kv.get round-trip → stop, and the
/// process exits 0 on `stop`.
#[test]
fn storage_sidecar_round_trips_a_value() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut child, mut stdin, mut lines) = spawn("kv,log", dir.path());

    let ready: Value = serde_json::from_str(
        &lines
            .next()
            .expect("ready line")
            .expect("readable ready line"),
    )
    .expect("ready is JSON");
    assert_eq!(ready["event"], "ready", "{ready}");
    assert_eq!(ready["version"], 1, "{ready}");

    let reply = send(&mut stdin, &mut lines, 1, "load", json!({}));
    assert_eq!(reply["ok"], true, "{reply}");
    let reply = send(&mut stdin, &mut lines, 2, "start", json!({}));
    assert_eq!(reply["ok"], true, "{reply}");

    let reply = call(
        &mut stdin,
        &mut lines,
        3,
        "kv.set",
        r#"{"key":"shop","value":"open"}"#,
    );
    assert_eq!(reply["ok"], true, "{reply}");

    let reply = call(&mut stdin, &mut lines, 4, "kv.get", r#"{"key":"shop"}"#);
    assert_eq!(reply["ok"], true, "{reply}");
    let output = reply["output"].as_str().expect("output is a string");
    let value =
        String::from_utf8(STANDARD.decode(output).expect("base64 output")).expect("UTF-8 value");
    assert_eq!(value, "open");

    // A missing key is an ok reply with empty output, not an error.
    let reply = call(&mut stdin, &mut lines, 5, "kv.get", r#"{"key":"absent"}"#);
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["output"].as_str().expect("output"), "");

    // kv.del removes the key; deleting it twice is still ok.
    let reply = call(&mut stdin, &mut lines, 6, "kv.del", r#"{"key":"shop"}"#);
    assert_eq!(reply["ok"], true, "{reply}");
    let reply = call(&mut stdin, &mut lines, 7, "kv.get", r#"{"key":"shop"}"#);
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["output"].as_str().expect("output"), "");
    let reply = call(&mut stdin, &mut lines, 8, "kv.del", r#"{"key":"shop"}"#);
    assert_eq!(reply["ok"], true, "{reply}");

    let reply = send(&mut stdin, &mut lines, 9, "ping", json!({}));
    assert_eq!(reply["ok"], true, "{reply}");

    let reply = send(&mut stdin, &mut lines, 10, "stop", json!({}));
    assert_eq!(reply["ok"], true, "{reply}");

    let status = child.wait().expect("wait for exit");
    assert!(status.success(), "sidecar must exit 0 on stop");
}

/// Without the `kv` grant the write is refused with status code 2 and the
/// `capability` field — fail closed, no database write happens.
#[test]
fn kv_is_refused_without_the_grant() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut child, mut stdin, mut lines) = spawn("log", dir.path());

    let ready = lines.next().expect("ready line").expect("readable");
    assert!(ready.contains("\"event\":\"ready\""), "{ready}");
    send(&mut stdin, &mut lines, 1, "load", json!({}));
    send(&mut stdin, &mut lines, 2, "start", json!({}));

    let reply = call(
        &mut stdin,
        &mut lines,
        3,
        "kv.set",
        r#"{"key":"shop","value":"open"}"#,
    );
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(reply["code"], 2, "{reply}");
    assert_eq!(reply["capability"], "kv", "{reply}");

    send(&mut stdin, &mut lines, 4, "stop", json!({}));
    let status = child.wait().expect("wait for exit");
    assert!(status.success());
}

/// `call` before `start` is refused with a clear reason.
#[test]
fn call_before_start_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut child, mut stdin, mut lines) = spawn("kv", dir.path());
    lines.next().expect("ready line").expect("readable");

    send(&mut stdin, &mut lines, 1, "load", json!({}));
    let reply = call(&mut stdin, &mut lines, 2, "kv.get", r#"{"key":"x"}"#);
    assert_eq!(reply["ok"], false, "{reply}");
    assert!(
        reply["error"]
            .as_str()
            .expect("error message")
            .contains("not started"),
        "{reply}"
    );

    send(&mut stdin, &mut lines, 3, "stop", json!({}));
    let status = child.wait().expect("wait for exit");
    assert!(status.success());
}
