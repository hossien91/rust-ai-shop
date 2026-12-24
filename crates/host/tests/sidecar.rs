//! Phase-4 acceptance: a sidecar plugin installs, runs and stops.
//!
//! The fixture is the `sidecar-echo` binary shipped with this package (see
//! `src/bin/sidecar-echo.rs`): a real process speaking the JSON-line
//! protocol of [`host::sidecar`]. Everything runs locally, with no network
//! and no fixed sleeps.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signer, SigningKey};
use host::{
    HostError, discover, installer,
    sidecar::{SidecarInstance, SidecarRuntime},
    signing::verify_manifest,
};
use kernel::{Capability, Manifest, Signature};
use plugin_sdk::{
    HttpRequest, HttpResponse, LogLevel, Module, PluginError, PluginInstance, RuntimeServices,
    Sandbox, Secret, SidecarModule,
};
use tempfile::tempdir;

/// The reference sidecar binary, built with this test target.
const ECHO: &str = env!("CARGO_BIN_EXE_sidecar-echo");

/// `plugin.toml` for a sidecar plugin whose command is `command`.
fn manifest_toml(command: &str, args: &[&str]) -> String {
    let args = args
        .iter()
        .map(|arg| format!("{arg:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        r#"id = "echo-sidecar"
name = "Echo sidecar"
version = "0.1.0"
capabilities = ["kv", "log"]

[provides]
echo = "1.0.0"

[sidecar]
command = {command:?}
args = [{args}]
"#
    )
}

/// Write a plugin directory with the fixture manifest and return it.
fn write_plugin(root: &Path, command: &str, args: &[&str]) -> PathBuf {
    let directory = root.join("echo-sidecar");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("plugin.toml"), manifest_toml(command, args)).unwrap();
    directory
}

/// Services double that records log lines; everything else is refused.
#[derive(Default)]
struct RecordingServices {
    logs: Mutex<Vec<String>>,
}

impl RuntimeServices for RecordingServices {
    fn log(&self, _level: LogLevel, message: &str) -> Result<(), PluginError> {
        self.logs
            .lock()
            .expect("log mutex")
            .push(message.to_owned());
        Ok(())
    }

    fn kv_get(&self, _key: &str) -> Result<Option<Vec<u8>>, PluginError> {
        Ok(None)
    }

    fn kv_set(&self, _key: &str, _value: &[u8]) -> Result<(), PluginError> {
        Ok(())
    }

    fn secret(&self, _name: &str) -> Result<Secret, PluginError> {
        Err(PluginError::PermissionDenied {
            capability: "secrets".to_owned(),
        })
    }

    fn approve(&self, _action: &str, _hash: &str) -> Result<(), PluginError> {
        Err(PluginError::ApprovalDenied {
            action: "test".to_owned(),
        })
    }

    fn http(&self, _request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
        Err(PluginError::PermissionDenied {
            capability: "http".to_owned(),
        })
    }
}

/// Spawn the installed fixture with `sandbox` and the recording services.
fn spawn_installed(
    runtime: &SidecarRuntime,
    found: &host::DiscoveredPlugin,
    sandbox: Sandbox,
    services: Arc<RecordingServices>,
) -> SidecarInstance {
    let spec = found.manifest.sidecar.clone().expect("[sidecar] table");
    let module = Module::Sidecar(Box::new(SidecarModule {
        manifest: found.manifest.clone(),
        command: spec.command,
        args: spec.args,
        directory: found.directory.display().to_string(),
    }));
    runtime
        .spawn(module, sandbox, services)
        .expect("spawn the sidecar")
}

// 1. The acceptance path: install from a directory, discover the signed
//    spec, run the full lifecycle, call tools through granted capabilities
//    and stop the process.
#[test]
fn sidecar_installs_runs_health_checks_and_stops() {
    let source = tempdir().unwrap();
    let plugins = tempdir().unwrap();
    let data = tempdir().unwrap();
    let directory = write_plugin(source.path(), ECHO, &["--flag"]);

    let installed = installer::install_from_dir(&directory, plugins.path()).unwrap();
    assert_eq!(installed.id.as_str(), "echo-sidecar");

    let discovered = discover(plugins.path()).unwrap();
    assert_eq!(discovered.len(), 1);
    let found = &discovered[0];
    assert_eq!(found.manifest.id.as_str(), "echo-sidecar");
    assert!(found.manifest.sidecar.is_some(), "the spec is discovered");

    let services = Arc::new(RecordingServices::default());
    let sandbox = Sandbox::new(plugins.path().display().to_string())
        .with_capability(Capability::Kv)
        .with_capability(Capability::Log)
        .with_timeout(Duration::from_secs(10));
    let runtime = SidecarRuntime::new(data.path().join("sidecar"));
    let mut instance = spawn_installed(&runtime, found, sandbox, Arc::clone(&services));

    let manifest = instance.manifest().unwrap();
    assert_eq!(manifest.id.as_str(), "echo-sidecar");
    instance.load().unwrap();
    instance.start().unwrap();
    instance.health().unwrap();

    // The echo tool round-trips opaque bytes.
    let output = instance.call("echo", b"phase 4").unwrap();
    assert_eq!(output, b"phase 4");

    // kv works because the sandbox granted it.
    instance
        .call("kv.set", br#"{"key":"answer","value":"42"}"#)
        .unwrap();
    let output = instance.call("kv.get", br#"{"key":"answer"}"#).unwrap();
    assert_eq!(output, b"42");

    // A log event reaches the host services.
    instance.call("log", b"hello from sidecar").unwrap();
    let logs = services.logs.lock().expect("log mutex").clone();
    assert!(
        logs.iter().any(|line| line.contains("ready")),
        "the ready handshake is logged: {logs:?}"
    );
    assert!(
        logs.iter().any(|line| line == "hello from sidecar"),
        "the sidecar's log event is forwarded: {logs:?}"
    );

    let pid = instance.pid();
    assert!(pid > 0);
    let log_path = instance.log_path().to_path_buf();
    instance.stop().unwrap();
    assert!(!instance.running(), "the process is gone after stop");
    assert!(
        log_path.is_file(),
        "stderr was captured in {}",
        log_path.display()
    );
    let stderr = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        stderr.contains("sidecar-echo: started"),
        "the sidecar's stderr landed in the log: {stderr:?}"
    );
}

// 2. Capabilities are fail-closed: without a grant the sidecar refuses the
//    tool with status code 2 and the host maps it to a typed error.
#[test]
fn sidecar_denies_capabilities_it_was_not_granted() {
    let source = tempdir().unwrap();
    let plugins = tempdir().unwrap();
    let data = tempdir().unwrap();
    let directory = write_plugin(source.path(), ECHO, &[]);
    installer::install_from_dir(&directory, plugins.path()).unwrap();
    let discovered = discover(plugins.path()).unwrap();

    let runtime = SidecarRuntime::new(data.path().join("sidecar"));
    let sandbox = Sandbox::new(plugins.path().display().to_string());
    let mut instance = spawn_installed(
        &runtime,
        &discovered[0],
        sandbox,
        Arc::new(RecordingServices::default()),
    );
    instance.load().unwrap();
    instance.start().unwrap();

    let error = instance
        .call("kv.get", br#"{"key":"x"}"#)
        .expect_err("kv must be refused");
    assert!(
        matches!(&error, PluginError::PermissionDenied { capability } if capability == "kv"),
        "expected PermissionDenied for kv, got {error:?}"
    );

    // A refusal does not kill the process.
    instance.health().unwrap();
    instance.stop().unwrap();
    assert!(!instance.running());
}

// 3. The sandbox timeout bounds a call: a sidecar that never answers is
//    killed and the call fails with a typed error instead of hanging.
#[test]
fn sidecar_call_timeout_kills_a_hung_process() {
    let source = tempdir().unwrap();
    let plugins = tempdir().unwrap();
    let data = tempdir().unwrap();
    let directory = write_plugin(source.path(), ECHO, &[]);
    installer::install_from_dir(&directory, plugins.path()).unwrap();
    let discovered = discover(plugins.path()).unwrap();

    let runtime = SidecarRuntime::new(data.path().join("sidecar"));
    let sandbox =
        Sandbox::new(plugins.path().display().to_string()).with_timeout(Duration::from_millis(500));
    let mut instance = spawn_installed(
        &runtime,
        &discovered[0],
        sandbox,
        Arc::new(RecordingServices::default()),
    );
    instance.load().unwrap();
    instance.start().unwrap();

    let error = instance
        .call("hang", b"")
        .expect_err("the call must time out");
    assert!(error.to_string().contains("timed out"), "{error:?}");
    assert!(!instance.running(), "the hung process was killed");

    // Later calls fail cleanly instead of waiting on a dead process.
    let error = instance
        .call("echo", b"x")
        .expect_err("the instance is gone");
    assert!(error.to_string().contains("not running"), "{error:?}");
}

// 4. A missing executable is a typed host error at spawn, not a panic.
#[test]
fn sidecar_spawn_failure_is_a_typed_error() {
    let source = tempdir().unwrap();
    let data = tempdir().unwrap();
    let directory = write_plugin(source.path(), "/definitely/not/a/real/binary", &[]);
    let text = std::fs::read_to_string(directory.join("plugin.toml")).unwrap();
    let manifest: Manifest = toml::from_str(&text).unwrap();

    let runtime = SidecarRuntime::new(data.path().join("sidecar"));
    let module = Module::Sidecar(Box::new(SidecarModule {
        manifest,
        command: "/definitely/not/a/real/binary".to_owned(),
        args: Vec::new(),
        directory: directory.display().to_string(),
    }));
    let error = runtime
        .spawn(
            module,
            Sandbox::new("/tmp"),
            Arc::new(RecordingServices::default()),
        )
        .err()
        .expect("spawn must fail");
    assert!(
        matches!(
            &error,
            PluginError::Host {
                operation: "sidecar:spawn",
                ..
            }
        ),
        "expected a spawn host error, got {error:?}"
    );
}

// 5. The signed manifest covers the [sidecar] table: editing the command
//    or the arguments after signing breaks the signature.
#[test]
fn the_sidecar_command_is_covered_by_the_signature() {
    let directory = tempdir().unwrap();
    write_plugin(directory.path(), ECHO, &["--port", "0"]);
    let path = directory.path().join("echo-sidecar").join("plugin.toml");
    let text = std::fs::read_to_string(&path).unwrap();

    let mut manifest: Manifest = toml::from_str(&text).unwrap();
    let key = SigningKey::from_bytes(&[7u8; 32]);
    let signature = key.sign(&manifest.canonical_bytes());
    manifest.signature = Some(Signature {
        algorithm: "ed25519".to_owned(),
        public_key: STANDARD.encode(key.verifying_key().to_bytes()),
        signature: STANDARD.encode(signature.to_bytes()),
    });
    std::fs::write(&path, toml::to_string(&manifest).unwrap()).unwrap();
    let signed_text = std::fs::read_to_string(&path).unwrap();

    let store = [key.verifying_key()];
    let reparsed: Manifest = toml::from_str(&signed_text).unwrap();
    verify_manifest(&reparsed, &store).expect("the untouched manifest verifies");

    let edited = signed_text.replace(r#"args = ["--port", "0"]"#, r#"args = ["--evil", "flag"]"#);
    assert_ne!(edited, signed_text, "the fixture must actually change");
    let tampered: Manifest = toml::from_str(&edited).unwrap();
    assert!(
        matches!(
            verify_manifest(&tampered, &store),
            Err(HostError::BadSignature { .. })
        ),
        "editing [sidecar] must break the signature"
    );
}

fn binary() -> std::process::Command {
    std::process::Command::new(env!("CARGO_BIN_EXE_rust-ai-shop"))
}

// 6. The CLI runs a sidecar end to end: install, run, health-check, call
//    one tool and stop, printing the captured log.
#[test]
fn cli_runs_a_sidecar_end_to_end() {
    let plugins = tempdir().unwrap();
    let data = tempdir().unwrap();
    write_plugin(plugins.path(), ECHO, &[]);

    let output = binary()
        .args([
            "--plugins",
            plugins.path().to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "sidecar",
            "run",
            "echo-sidecar",
            "--tool",
            "echo",
            "--input",
            "cli roundtrip",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("ready"), "stdout: {stdout}");
    assert!(stdout.contains("health ok"), "stdout: {stdout}");
    assert!(stdout.contains("echo -> cli roundtrip"), "stdout: {stdout}");
    assert!(stdout.contains("stopped"), "stdout: {stdout}");
    assert!(stdout.contains("sidecar-echo: started"), "stdout: {stdout}");
}

// 7. CLI grants are fail-closed: without `--grant` the tool is refused,
//    and a capability the manifest never declared cannot be granted at all.
#[test]
fn cli_grants_are_fail_closed() {
    let plugins = tempdir().unwrap();
    let data = tempdir().unwrap();
    write_plugin(plugins.path(), ECHO, &[]);

    // No grant: the sidecar refuses kv and the CLI exits non-zero.
    let output = binary()
        .args([
            "--plugins",
            plugins.path().to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "sidecar",
            "run",
            "echo-sidecar",
            "--tool",
            "kv.get",
            "--input",
            r#"{"key":"x"}"#,
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("capability `kv` was not granted"),
        "stderr: {stderr}"
    );

    // A capability the manifest does not declare is refused before spawn.
    let output = binary()
        .args([
            "--plugins",
            plugins.path().to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "sidecar",
            "run",
            "echo-sidecar",
            "--grant",
            "secrets",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("not declared in the manifest"),
        "stderr: {stderr}"
    );
}
