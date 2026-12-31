//! Unit tests for the wasmtime-backed plugin engine and core driver.
//!
//! Every guest is a small WAT module assembled in-process, so the tests need
//! no prebuilt `.wasm` artifacts and run on every platform wasmtime supports.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use kernel::Capability;
use plugin_sdk::{
    HttpRequest, HttpResponse, LogLevel, Module, PluginError, PluginInstance, PluginRuntime,
    RuntimeServices, Sandbox, Secret,
};
use raishop_core::host::{CoreHost, HostError, HostResult};

use crate::{CoreEngine, PluginEngine};

/// Services that record log lines and keep KV values in memory.
#[derive(Default)]
struct RecordingServices {
    logs: Mutex<Vec<(LogLevel, String)>>,
    kv: Mutex<Vec<(String, Vec<u8>)>>,
}

impl RuntimeServices for RecordingServices {
    fn log(&self, level: LogLevel, message: &str) -> Result<(), PluginError> {
        self.logs
            .lock()
            .expect("log mutex")
            .push((level, message.to_string()));
        Ok(())
    }

    fn kv_get(&self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
        Ok(self
            .kv
            .lock()
            .expect("kv mutex")
            .iter()
            .find(|(stored, _)| stored == key)
            .map(|(_, value)| value.clone()))
    }

    fn kv_set(&self, key: &str, value: &[u8]) -> Result<(), PluginError> {
        let mut kv = self.kv.lock().expect("kv mutex");
        kv.retain(|(stored, _)| stored != key);
        kv.push((key.to_string(), value.to_vec()));
        Ok(())
    }

    fn log_read(&self, limit: usize) -> Vec<plugin_sdk::LogEntry> {
        self.logs
            .lock()
            .expect("log mutex")
            .iter()
            .take(limit)
            .map(|(level, message)| plugin_sdk::LogEntry {
                level: *level,
                message: message.clone(),
                timestamp: "2026-01-01T00:00:00Z".to_string(),
            })
            .collect()
    }

    fn secret(&self, name: &str) -> Result<Secret, PluginError> {
        Err(PluginError::Host {
            operation: "secret",
            message: format!("no secret named `{name}`"),
        })
    }

    fn approve(&self, action: &str, _hash: &str) -> Result<(), PluginError> {
        Err(PluginError::ApprovalDenied {
            action: action.to_string(),
        })
    }

    fn http(&self, _request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
        Err(PluginError::PermissionDenied {
            capability: "http".to_string(),
        })
    }
}

/// Escape `text` into a WAT string literal: quotes and backslashes escaped,
/// non-printable bytes as `\xx`.
fn wat_string(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'\\' => out.push_str("\\\\"),
            b'"' => out.push_str("\\\""),
            0x20..=0x7e => out.push(char::from(byte)),
            other => out.push_str(&format!("\\{other:02x}")),
        }
    }
    out
}

fn instantiate(
    bytes: Vec<u8>,
    sandbox: Sandbox,
    services: Arc<dyn RuntimeServices>,
) -> Result<Box<dyn PluginInstance>, PluginError> {
    PluginEngine::new().instantiate(Module::Wasm(bytes), sandbox, services)
}

/// Guest that returns `manifest` from `plugin_manifest` and echoes the
/// `plugin_call` envelope through the extism kernel.
fn echo_guest(manifest: &str) -> Vec<u8> {
    let escaped = wat_string(manifest);
    let len = manifest.len();
    let source = format!(
        r#"
        (module
            (import "extism:host/env" "alloc" (func $alloc (param i64) (result i64)))
            (import "extism:host/env" "store_u8" (func $store_u8 (param i64 i32)))
            (import "extism:host/env" "input_length" (func $input_length (result i64)))
            (import "extism:host/env" "input_load_u8" (func $input_load_u8 (param i64) (result i32)))
            (import "extism:host/env" "output_set" (func $output_set (param i64 i64)))
            (memory (export "memory") 1)
            (data (i32.const 100) "{escaped}")
            (func (export "plugin_manifest") (result i32)
                (local $out i64) (local $i i64)
                (local.set $out (call $alloc (i64.const {len})))
                (block $done
                    (loop $copy
                        (br_if $done (i64.ge_u (local.get $i) (i64.const {len})))
                        (call $store_u8
                            (i64.add (local.get $out) (local.get $i))
                            (i32.load8_u
                                (i32.add (i32.const 100) (i32.wrap_i64 (local.get $i)))))
                        (local.set $i (i64.add (local.get $i) (i64.const 1)))
                        (br $copy)))
                (call $output_set (local.get $out) (i64.const {len}))
                (i32.const 0))
            (func (export "plugin_call") (result i32)
                (local $len i64) (local $out i64) (local $i i64)
                (local.set $len (call $input_length))
                (local.set $out (call $alloc (local.get $len)))
                (block $done
                    (loop $copy
                        (br_if $done (i64.ge_u (local.get $i) (local.get $len)))
                        (call $store_u8
                            (i64.add (local.get $out) (local.get $i))
                            (call $input_load_u8 (local.get $i)))
                        (local.set $i (i64.add (local.get $i) (i64.const 1)))
                        (br $copy)))
                (call $output_set (local.get $out) (local.get $len))
                (i32.const 0))
            (func (export "plugin_load") (result i32) (i32.const 0))
            (func (export "plugin_start") (result i32) (i32.const 0))
            (func (export "plugin_stop") (result i32) (i32.const 0))
        )
        "#
    );
    wat::parse_str(&source).expect("valid echo guest WAT")
}

/// Guest whose `plugin_call` copies "hi" into kernel memory and logs it at
/// info level, returning the host status code.
fn log_wat() -> Vec<u8> {
    wat::parse_str(
        r#"
        (module
            (import "extism:host/env" "alloc" (func $alloc (param i64) (result i64)))
            (import "extism:host/env" "store_u8" (func $store_u8 (param i64 i32)))
            (import "extism:host/user" "host_log"
                (func $host_log (param i32 i32 i32) (result i32)))
            (memory (export "memory") 1)
            (func (export "plugin_manifest") (result i32) (i32.const 0))
            (func (export "plugin_load") (result i32) (i32.const 0))
            (func (export "plugin_start") (result i32) (i32.const 0))
            (func (export "plugin_stop") (result i32) (i32.const 0))
            (func (export "plugin_call") (result i32)
                (local $msg i64)
                (local.set $msg (call $alloc (i64.const 2)))
                (call $store_u8 (local.get $msg) (i32.const 104))
                (call $store_u8 (i64.add (local.get $msg) (i64.const 1)) (i32.const 105))
                (call $host_log
                    (i32.const 2)
                    (i32.wrap_i64 (local.get $msg))
                    (i32.const 2)))
        )
        "#,
    )
    .expect("valid log guest WAT")
}

/// Guest that sets the kernel error slot to "nope" and returns status 4.
fn error_slot_wat() -> Vec<u8> {
    wat::parse_str(
        r#"
        (module
            (import "extism:host/env" "alloc" (func $alloc (param i64) (result i64)))
            (import "extism:host/env" "store_u8" (func $store_u8 (param i64 i32)))
            (import "extism:host/env" "error_set" (func $error_set (param i64)))
            (memory (export "memory") 1)
            (func (export "plugin_manifest") (result i32) (i32.const 0))
            (func (export "plugin_load") (result i32) (i32.const 0))
            (func (export "plugin_start") (result i32) (i32.const 0))
            (func (export "plugin_stop") (result i32) (i32.const 0))
            (func (export "plugin_call") (result i32)
                (local $msg i64)
                (local.set $msg (call $alloc (i64.const 4)))
                (call $store_u8 (local.get $msg) (i32.const 110))
                (call $store_u8
                    (i64.add (local.get $msg) (i64.const 1)) (i32.const 111))
                (call $store_u8
                    (i64.add (local.get $msg) (i64.const 2)) (i32.const 112))
                (call $store_u8
                    (i64.add (local.get $msg) (i64.const 3)) (i32.const 101))
                (call $error_set (local.get $msg))
                (i32.const 4))
        )
        "#,
    )
    .expect("valid error-slot WAT")
}

/// Guest that leaves a stale message in the kernel error slot (as a caught
/// host-call failure would) while returning success.
fn stale_error_slot_wat() -> Vec<u8> {
    wat::parse_str(
        r#"
        (module
            (import "extism:host/env" "alloc" (func $alloc (param i64) (result i64)))
            (import "extism:host/env" "store_u8" (func $store_u8 (param i64 i32)))
            (import "extism:host/env" "error_set" (func $error_set (param i64)))
            (memory (export "memory") 1)
            (func (export "plugin_manifest") (result i32) (i32.const 0))
            (func (export "plugin_load") (result i32) (i32.const 0))
            (func (export "plugin_start") (result i32) (i32.const 0))
            (func (export "plugin_stop") (result i32) (i32.const 0))
            (func (export "plugin_call") (result i32)
                (local $msg i64)
                (local.set $msg (call $alloc (i64.const 4)))
                (call $store_u8 (local.get $msg) (i32.const 110))
                (call $store_u8
                    (i64.add (local.get $msg) (i64.const 1)) (i32.const 111))
                (call $store_u8
                    (i64.add (local.get $msg) (i64.const 2)) (i32.const 112))
                (call $store_u8
                    (i64.add (local.get $msg) (i64.const 3)) (i32.const 101))
                (call $error_set (local.get $msg))
                (i32.const 0))
        )
        "#,
    )
    .expect("valid stale-error-slot WAT")
}

/// Guest whose `plugin_call` never returns.
fn loop_wat() -> Vec<u8> {
    wat::parse_str(
        r#"
        (module
            (memory (export "memory") 1)
            (func (export "plugin_manifest") (result i32) (i32.const 0))
            (func (export "plugin_load") (result i32) (i32.const 0))
            (func (export "plugin_start") (result i32) (i32.const 0))
            (func (export "plugin_stop") (result i32) (i32.const 0))
            (func (export "plugin_call") (result i32)
                (loop (result i32) (br 0 (i32.const 0))))
        )
        "#,
    )
    .expect("valid loop WAT")
}

#[test]
fn runtime_name_and_supports() {
    let runtime = PluginEngine::new();
    assert_eq!(runtime.name(), "wasm");
    assert!(runtime.supports(&Module::Wasm(vec![0, 97, 115, 109])));
    assert!(!runtime.supports(&Module::Script {
        path: "main.js".into(),
        source: "export {};".into(),
    }));
}

#[test]
fn instantiate_rejects_script_modules() {
    let result = PluginEngine::new().instantiate(
        Module::Script {
            path: "main.js".into(),
            source: "export {};".into(),
        },
        Sandbox::new(""),
        Arc::new(RecordingServices::default()),
    );
    assert!(matches!(result, Err(PluginError::Host { .. })));
}

#[test]
fn lifecycle_and_manifest_roundtrip() {
    let services = Arc::new(RecordingServices::default());
    let mut instance = instantiate(
        echo_guest(r#"{"id":"test","name":"Test","version":"0.1.0"}"#),
        Sandbox::new("").with_fuel(10_000_000),
        services,
    )
    .expect("instantiate");

    let manifest = instance.manifest().expect("manifest");
    assert_eq!(manifest.id.as_str(), "test");
    assert_eq!(manifest.name, "Test");
    assert_eq!(manifest.version.to_string(), "0.1.0");
    // Cached: a second call returns the same manifest without re-reading.
    assert_eq!(instance.manifest().expect("cached manifest"), manifest);

    instance.load().expect("load");
    instance.start().expect("start");
    let output = instance
        .call("echo", br#"{"x":1}"#)
        .expect("echo through the kernel");
    let value: serde_json::Value = serde_json::from_slice(&output).expect("echo output JSON");
    assert_eq!(value["tool"], "echo");
    assert_eq!(value["input"]["x"], 1);
    instance.stop().expect("stop");
}

#[test]
fn host_log_without_capability_is_denied() {
    let mut instance = instantiate(
        log_wat(),
        Sandbox::new("").with_fuel(1_000_000),
        Arc::new(RecordingServices::default()),
    )
    .expect("instantiate");
    let error = instance.call("test", b"{}").expect_err("call must fail");
    assert!(
        matches!(error, PluginError::PermissionDenied { .. }),
        "expected PermissionDenied, got {error:?}"
    );
}

#[test]
fn host_log_with_capability_reaches_services() {
    let services = Arc::new(RecordingServices::default());
    let mut instance = instantiate(
        log_wat(),
        Sandbox::new("")
            .with_capability(Capability::Log)
            .with_fuel(1_000_000),
        services.clone(),
    )
    .expect("instantiate");
    instance.call("test", b"{}").expect("host_log must succeed");
    let logs = services.logs.lock().expect("log mutex");
    assert_eq!(logs.as_slice(), &[(LogLevel::Info, "hi".to_string())]);
}

#[test]
fn error_slot_status_maps_to_invalid_input() {
    let mut instance = instantiate(
        error_slot_wat(),
        Sandbox::new("").with_fuel(1_000_000),
        Arc::new(RecordingServices::default()),
    )
    .expect("instantiate");
    let error = instance.call("test", b"{}").expect_err("call must fail");
    assert!(
        matches!(
            error,
            PluginError::InvalidInput { ref tool, ref reason }
                if tool == "test" && reason == "nope"
        ),
        "expected InvalidInput {{ tool: test, reason: nope }}, got {error:?}"
    );
}

#[test]
fn stale_error_slot_on_success_is_ignored() {
    let mut instance = instantiate(
        stale_error_slot_wat(),
        Sandbox::new("").with_fuel(1_000_000),
        Arc::new(RecordingServices::default()),
    )
    .expect("instantiate");
    instance
        .call("test", b"{}")
        .expect("a stale error slot must not fail a successful call");
}

/// Guest that asks `host_log_read` for the log with an 8-byte out buffer.
/// The host must answer `-needed` so the guest can retry with a buffer of
/// that size; if it answers `+needed` the pair at `out` still holds
/// `(0, needed)` and the guest reads zeros instead of the JSON payload.
fn log_read_capacity_wat() -> Vec<u8> {
    wat::parse_str(
        r#"
        (module
            (import "extism:host/env" "alloc" (func $alloc (param i64) (result i64)))
            (import "extism:host/env" "load_u8" (func $load_u8 (param i64) (result i32)))
            (import "extism:host/env" "output_set" (func $output_set (param i64 i64)))
            (import "extism:host/env" "store_u8" (func $store_u8 (param i64 i32)))
            (import "extism:host/user" "host_log_read"
                (func $host_log_read (param i64 i64 i64 i64) (result i64)))
            (memory (export "memory") 1)
            (func $load_u64 (param $ptr i64) (result i64)
                (local $i i64) (local $value i64)
                (block $done
                    (loop $next
                        (br_if $done (i64.ge_u (local.get $i) (i64.const 8)))
                        (local.set $value
                            (i64.or
                                (local.get $value)
                                (i64.shl
                                    (i64.extend_i32_u
                                        (call $load_u8
                                            (i64.add (local.get $ptr) (local.get $i))))
                                    (i64.mul (local.get $i) (i64.const 8)))))
                        (local.set $i (i64.add (local.get $i) (i64.const 1)))
                        (br $next)))
                (local.get $value))
            (func (export "plugin_manifest") (result i32) (i32.const 0))
            (func (export "plugin_load") (result i32) (i32.const 0))
            (func (export "plugin_start") (result i32) (i32.const 0))
            (func (export "plugin_stop") (result i32) (i32.const 0))
            (func (export "plugin_call") (result i32)
                (local $req i64) (local $out i64) (local $rc i64)
                (local $needed i64) (local $payload i64)
                ;; {"limit":5}
                (local.set $req (call $alloc (i64.const 11)))
                (call $store_u8 (i64.add (local.get $req) (i64.const 0)) (i32.const 123))
                (call $store_u8 (i64.add (local.get $req) (i64.const 1)) (i32.const 34))
                (call $store_u8 (i64.add (local.get $req) (i64.const 2)) (i32.const 108))
                (call $store_u8 (i64.add (local.get $req) (i64.const 3)) (i32.const 105))
                (call $store_u8 (i64.add (local.get $req) (i64.const 4)) (i32.const 109))
                (call $store_u8 (i64.add (local.get $req) (i64.const 5)) (i32.const 105))
                (call $store_u8 (i64.add (local.get $req) (i64.const 6)) (i32.const 116))
                (call $store_u8 (i64.add (local.get $req) (i64.const 7)) (i32.const 34))
                (call $store_u8 (i64.add (local.get $req) (i64.const 8)) (i32.const 58))
                (call $store_u8 (i64.add (local.get $req) (i64.const 9)) (i32.const 53))
                (call $store_u8 (i64.add (local.get $req) (i64.const 10)) (i32.const 125))
                (local.set $out (call $alloc (i64.const 16)))
                ;; Too-small buffer: the answer must be a negative capacity hint.
                (local.set $rc
                    (call $host_log_read
                        (local.get $req) (i64.const 11)
                        (local.get $out) (i64.const 8)))
                (if (i64.ge_s (local.get $rc) (i64.const 0))
                    (then (return (i32.const 1))))
                (local.set $needed (i64.sub (i64.const 0) (local.get $rc)))
                ;; Retry with the requested capacity: full JSON payload.
                (local.set $rc
                    (call $host_log_read
                        (local.get $req) (i64.const 11)
                        (local.get $out) (local.get $needed)))
                (if (i64.ne (local.get $rc) (local.get $needed))
                    (then (return (i32.const 2))))
                (local.set $payload (call $load_u64 (local.get $out)))
                (if (i32.ne (call $load_u8 (local.get $payload)) (i32.const 123))
                    (then (return (i32.const 3))))
                (call $output_set (local.get $payload) (local.get $rc))
                (i32.const 0))
        )
        "#,
    )
    .expect("valid log_read capacity guest WAT")
}

#[test]
fn log_read_answers_a_capacity_hint_when_the_out_buffer_is_too_small() {
    let services = Arc::new(RecordingServices::default());
    services
        .logs
        .lock()
        .expect("log mutex")
        .push((LogLevel::Info, "x".repeat(80)));
    let mut instance = instantiate(
        log_read_capacity_wat(),
        Sandbox::new("")
            .with_capability(Capability::Log)
            .with_fuel(1_000_000),
        services,
    )
    .expect("instantiate");
    let output = instance
        .call("logs.read", br#"{"limit":5}"#)
        .expect("host_log_read must return -needed first, then the payload");
    let value: serde_json::Value =
        serde_json::from_slice(&output).expect("the host log JSON must reach the guest");
    assert_eq!(value["entries"][0]["message"], "x".repeat(80));
}

#[test]
fn fuel_limit_traps_an_infinite_loop() {
    let mut instance = instantiate(
        loop_wat(),
        Sandbox::new("").with_fuel(1_000),
        Arc::new(RecordingServices::default()),
    )
    .expect("instantiate");
    let error = instance.call("test", b"{}").expect_err("call must trap");
    assert!(
        error.to_string().to_ascii_lowercase().contains("fuel"),
        "expected a fuel error, got {error:?}"
    );
}

#[test]
fn timeout_interrupts_an_infinite_loop() {
    let mut instance = instantiate(
        loop_wat(),
        Sandbox::new("").with_timeout(Duration::from_millis(80)),
        Arc::new(RecordingServices::default()),
    )
    .expect("instantiate");
    let error = instance
        .call("test", b"{}")
        .expect_err("call must time out");
    assert!(
        error.to_string().contains("timeout"),
        "expected a timeout error, got {error:?}"
    );
}

#[test]
fn missing_export_is_host_error() {
    let bytes = wat::parse_str(
        r#"
        (module
            (memory (export "memory") 1)
            (func (export "plugin_manifest") (result i32) (i32.const 0))
        )
        "#,
    )
    .expect("valid WAT");
    let mut instance = instantiate(
        bytes,
        Sandbox::new("").with_fuel(1_000_000),
        Arc::new(RecordingServices::default()),
    )
    .expect("instantiate");
    let error = instance
        .call("test", b"{}")
        .expect_err("missing export must fail");
    assert!(
        matches!(
            error,
            PluginError::Host { operation: "plugin_call", ref message }
                if message.contains("does not export `plugin_call`")
        ),
        "expected a missing-export Host error, got {error:?}"
    );
}

/// Host double for the core driver: records logs and KV lookups, answers
/// `clock` with a fixed JSON document, and refuses `kv_get` with a typed
/// permission error.
#[derive(Default)]
struct FakeCoreHost {
    logs: Mutex<Vec<(i32, String)>>,
    kv_requests: Mutex<Vec<Vec<u8>>>,
}

const CLOCK_JSON: &str = r#"{"now_ms":1,"monotonic_ms":2}"#;
const CORE_OK_RESPONSE: &str =
    r#"{"status":200,"headers":[["content-type","application/json"]],"body_b64":"aGVsbG8="}"#;
const CORE_DENIED_RESPONSE: &str = r#"{"status":403,"headers":[],"body_b64":""}"#;

impl CoreHost for FakeCoreHost {
    fn log(&self, level: i32, message: &str) {
        self.logs
            .lock()
            .expect("log mutex")
            .push((level, message.to_string()));
    }

    fn clock(&self, _request: &[u8]) -> HostResult<Vec<u8>> {
        Ok(CLOCK_JSON.as_bytes().to_vec())
    }

    fn kv_get(&self, key: &[u8]) -> HostResult<Vec<u8>> {
        self.kv_requests
            .lock()
            .expect("kv mutex")
            .push(key.to_vec());
        Err(HostError::PermissionDenied("no peeking".to_string()))
    }
}

/// A complete fake core module. `handle_http` exercises the host buffer
/// convention (capacity request, direct write, status + NUL message) and only
/// answers 200 when every check passed.
fn core_wat() -> Vec<u8> {
    let ok_len = CORE_OK_RESPONSE.len();
    let denied_len = CORE_DENIED_RESPONSE.len();
    let clock_len = CLOCK_JSON.len();
    let ok_data = wat_string(CORE_OK_RESPONSE);
    let denied_data = wat_string(CORE_DENIED_RESPONSE);
    let denied_return =
        format!("(i64.or (i64.shl (i64.const 500) (i64.const 32)) (i64.const {denied_len}))");
    let ok_return =
        format!("(i64.or (i64.shl (i64.const 300) (i64.const 32)) (i64.const {ok_len}))");
    let source = format!(
        r#"
        (module
            (import "raishop" "host_log"
                (func $host_log (param i32 i32 i32) (result i32)))
            (import "raishop" "host_clock"
                (func $host_clock (param i32 i32 i32 i32) (result i64)))
            (import "raishop" "host_kv_get"
                (func $host_kv_get (param i32 i32 i32 i32) (result i64)))
            (memory (export "memory") 1)
            (global $bump (mut i32) (i32.const 1024))
            (data (i32.const 100) "denied")
            (data (i32.const 120) "hi")
            (data (i32.const 300) "{ok_data}")
            (data (i32.const 500) "{denied_data}")
            (func (export "core_abi_version") (result i32) (i32.const 1))
            (func (export "core_alloc") (param $size i32) (result i32)
                (local $ptr i32)
                (local.set $ptr (global.get $bump))
                (global.set $bump (i32.add (local.get $ptr) (local.get $size)))
                (local.get $ptr))
            (func (export "core_reset"))
            (func (export "core_init") (param i32 i32) (result i32) (i32.const 0))
            (func (export "handle_http")
                (param i32 i32 i32 i32 i32 i32 i32 i32)
                (result i64)
                (local $rc i64)
                (drop (call $host_log (i32.const 3) (i32.const 120) (i32.const 2)))
                ;; A too-small buffer answers -needed and writes nothing.
                (local.set $rc
                    (call $host_clock
                        (i32.const 0) (i32.const 0) (i32.const 4096) (i32.const 8)))
                (if (i64.ne (local.get $rc) (i64.const -{clock_len}))
                    (then (return {denied_return})))
                (if (i32.ne (i32.load8_u (i32.const 4096)) (i32.const 0))
                    (then (return {denied_return})))
                ;; With room, clock returns its byte count and writes the JSON.
                (local.set $rc
                    (call $host_clock
                        (i32.const 0) (i32.const 0) (i32.const 4096) (i32.const 64)))
                (if (i64.ne (local.get $rc) (i64.const {clock_len}))
                    (then (return {denied_return})))
                (if (i32.ne (i32.load8_u (i32.const 4096)) (i32.const 123))
                    (then (return {denied_return})))
                ;; A host error comes back as -status plus a NUL-terminated
                ;; message ("no peeking", starting with 'n').
                (local.set $rc
                    (call $host_kv_get
                        (i32.const 100) (i32.const 6) (i32.const 4096) (i32.const 64)))
                (if (i64.ne (local.get $rc) (i64.const -2))
                    (then (return {denied_return})))
                (if (i32.ne (i32.load8_u (i32.const 4096)) (i32.const 110))
                    (then (return {denied_return})))
                (if (i32.ne (i32.load8_u (i32.const 4097)) (i32.const 111))
                    (then (return {denied_return})))
                (if (i32.ne (i32.load8_u (i32.const 4106)) (i32.const 0))
                    (then (return {denied_return})))
                {ok_return})
        )
        "#
    );
    wat::parse_str(&source).expect("valid core WAT")
}

/// Smallest core that only satisfies the ABI shape.
fn bare_core_wat(abi_version: i32, init_code: i32, handle: i64) -> Vec<u8> {
    let source = format!(
        r#"
        (module
            (memory (export "memory") 1)
            (func (export "core_abi_version") (result i32) (i32.const {abi_version}))
            (func (export "core_alloc") (param i32) (result i32) (i32.const 1024))
            (func (export "core_reset"))
            (func (export "core_init") (param i32 i32) (result i32) (i32.const {init_code}))
            (func (export "handle_http")
                (param i32 i32 i32 i32 i32 i32 i32 i32)
                (result i64)
                (i64.const {handle}))
        )
        "#
    );
    wat::parse_str(&source).expect("valid bare core WAT")
}

#[test]
fn core_engine_routes_and_bridges_host_calls() {
    let host = Arc::new(FakeCoreHost::default());
    let mut engine = CoreEngine::with_limits(
        &core_wat(),
        host.clone(),
        10_000_000,
        Duration::from_secs(5),
    )
    .expect("core engine");
    engine
        .init(br#"{"token":"t","platform":"test","host_version":"0.1.0","catalog_url":"http://localhost/catalog.json"}"#)
        .expect("core_init");

    let response = engine
        .handle(
            "GET",
            "/live",
            &[("accept".to_string(), "application/json".to_string())],
            b"",
        )
        .expect("handle_http");
    assert_eq!(response.status, 200);
    assert_eq!(
        response.headers,
        vec![("content-type".to_string(), "application/json".to_string())]
    );
    assert_eq!(response.body, b"hello");

    assert_eq!(
        host.logs.lock().expect("log mutex").as_slice(),
        &[(3, "hi".to_string())]
    );
    assert_eq!(
        host.kv_requests.lock().expect("kv mutex").as_slice(),
        &[b"denied".to_vec()]
    );
}

#[test]
fn core_engine_rejects_a_foreign_abi_version() {
    let error = CoreEngine::new(&bare_core_wat(2, 0, 0), Arc::new(FakeCoreHost::default()))
        .err()
        .expect("ABI 2 must be refused");
    assert!(
        error.to_string().contains("ABI version 2"),
        "expected an ABI version error, got {error}"
    );
}

#[test]
fn core_engine_reports_an_init_failure() {
    let mut engine = CoreEngine::new(&bare_core_wat(1, 7, 0), Arc::new(FakeCoreHost::default()))
        .expect("core engine");
    let error = engine.init(b"{}").expect_err("core_init must fail");
    assert!(
        error.to_string().contains("core_init failed with code 7"),
        "expected an init failure, got {error}"
    );
}

/// Core whose `handle_http` never returns.
fn loop_core_wat() -> Vec<u8> {
    let source = r#"
        (module
            (memory (export "memory") 1)
            (func (export "core_abi_version") (result i32) (i32.const 1))
            (func (export "core_alloc") (param i32) (result i32) (i32.const 1024))
            (func (export "core_reset"))
            (func (export "core_init") (param i32 i32) (result i32) (i32.const 0))
            (func (export "handle_http")
                (param i32 i32 i32 i32 i32 i32 i32 i32)
                (result i64)
                (loop (result i64) (br 0 (i64.const 0))))
        )
        "#;
    wat::parse_str(source).expect("valid loop core WAT")
}

#[test]
fn core_engine_stops_a_runaway_module() {
    let bytes = loop_core_wat();
    let mut engine = CoreEngine::with_limits(
        &bytes,
        Arc::new(FakeCoreHost::default()),
        100_000,
        Duration::from_secs(5),
    )
    .expect("core engine");
    let error = engine
        .handle("GET", "/spin", &[], b"")
        .expect_err("fuel must stop the loop");
    assert!(
        error.to_string().to_ascii_lowercase().contains("fuel"),
        "expected a fuel error, got {error}"
    );

    let mut engine = CoreEngine::with_limits(
        &bytes,
        Arc::new(FakeCoreHost::default()),
        u64::MAX / 2,
        Duration::from_millis(80),
    )
    .expect("core engine");
    let error = engine
        .handle("GET", "/spin", &[], b"")
        .expect_err("the epoch timer must stop the loop");
    assert!(
        error.to_string().contains("timed out"),
        "expected a timeout error, got {error}"
    );
}

#[test]
fn a_per_call_timeout_overrides_the_engine_default() {
    let bytes = loop_core_wat();
    // The engine default is long; only the override passed to this call may
    // stop the loop, which is what agent turns rely on.
    let mut engine = CoreEngine::with_limits(
        &bytes,
        Arc::new(FakeCoreHost::default()),
        u64::MAX / 2,
        Duration::from_secs(30),
    )
    .expect("core engine");
    let error = engine
        .handle_with_timeout("GET", "/spin", &[], b"", Duration::from_millis(80))
        .expect_err("the per-call deadline must stop the loop");
    assert!(
        error.to_string().contains("timed out"),
        "expected a timeout error, got {error}"
    );
}
