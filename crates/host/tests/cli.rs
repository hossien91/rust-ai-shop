//! End-to-end tests for the new CLI commands.
//!
//! They run the real `rust-ai-shop` binary against a temporary plugins
//! directory and check exit codes and output. No network, no sleeping.

use std::{fs, path::Path, process::Command};

use tempfile::tempdir;

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rust-ai-shop"))
}

fn write_plugin(root: &Path, dir: &str, manifest: &str) {
    let directory = root.join(dir);
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("plugin.toml"), manifest).unwrap();
}

const VALID: &str = "id = \"agent\"\nname = \"Agent\"\nversion = \"0.1.0\"\n";
const HELLO: &str =
    "id = \"hello\"\nname = \"Hello tool\"\nversion = \"0.1.0\"\ncapabilities = [\"log\"]\n";

// 1. doctor exits 0 for a healthy plugins directory.
#[test]
fn doctor_succeeds_on_a_healthy_directory() {
    let plugins = tempdir().unwrap();
    write_plugin(plugins.path(), "agent", VALID);
    let output = binary()
        .args(["--plugins", plugins.path().to_str().unwrap(), "doctor"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("doctor: ok"), "stderr: {stderr}");
}

// 2. doctor exits non-zero on errors and prints one line per issue.
#[test]
fn doctor_fails_on_errors() {
    let plugins = tempdir().unwrap();
    write_plugin(plugins.path(), "agent", VALID);
    fs::create_dir_all(plugins.path().join("empty")).unwrap();
    let output = binary()
        .args(["--plugins", plugins.path().to_str().unwrap(), "doctor"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("manifest-missing"), "stdout: {stdout}");
    assert!(stdout.contains("error"), "stdout: {stdout}");
}

// 3. history prints the JSONL entries newest first and honours --limit.
#[test]
fn history_lists_entries_newest_first_with_limit() {
    let plugins = tempdir().unwrap();
    write_plugin(plugins.path(), "agent", VALID);
    fs::write(
        plugins.path().join(".history.jsonl"),
        concat!(
            r#"{"at":1700000001,"op":"install","plugin":"agent","from_version":null,"to_version":"0.1.0","backup":null,"actor":"cli"}"#,
            "\n",
            r#"{"at":1700000002,"op":"disable","plugin":"agent","from_version":"0.1.0","to_version":"0.1.0","backup":null,"actor":"agent"}"#,
            "\n",
        ),
    )
    .unwrap();

    let output = binary()
        .args([
            "--plugins",
            plugins.path().to_str().unwrap(),
            "history",
            "--limit",
            "1",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 1, "stdout: {stdout}");
    assert!(lines[0].contains("disable"), "stdout: {stdout}");
    assert!(lines[0].contains("actor=agent"), "stdout: {stdout}");
}

// 4. rollback undoes the last operation and records the rollback itself.
#[test]
fn rollback_undoes_and_records() {
    let plugins = tempdir().unwrap();
    write_plugin(plugins.path(), "agent", VALID);
    fs::write(
        plugins.path().join("plugins.lock"),
        r#"{"plugins":{"agent":{"version":"0.1.0","manifest_hash":"00","enabled":false}}}"#,
    )
    .unwrap();
    fs::write(
        plugins.path().join(".history.jsonl"),
        concat!(
            r#"{"at":1700000001,"op":"disable","plugin":"agent","from_version":"0.1.0","to_version":"0.1.0","backup":null,"actor":"cli"}"#,
            "\n",
        ),
    )
    .unwrap();

    let output = binary()
        .args(["--plugins", plugins.path().to_str().unwrap(), "rollback"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let state: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(plugins.path().join("plugins.lock")).unwrap())
            .unwrap();
    assert_eq!(state["plugins"]["agent"]["enabled"], true, "{state}");

    let history = fs::read_to_string(plugins.path().join(".history.jsonl")).unwrap();
    assert_eq!(history.lines().count(), 2, "{history}");
    assert!(
        history
            .lines()
            .last()
            .unwrap()
            .contains("\"op\":\"rollback\"")
    );
}

// 5. rollback reports a failure, keeps the earlier undos and exits non-zero.
#[test]
fn rollback_reports_a_failure() {
    let plugins = tempdir().unwrap();
    fs::write(
        plugins.path().join(".history.jsonl"),
        concat!(
            r#"{"at":1700000001,"op":"uninstall","plugin":"gone","from_version":"0.1.0","to_version":null,"backup":".backup/gone-0.1.0-1","actor":"cli"}"#,
            "\n",
        ),
    )
    .unwrap();

    let output = binary()
        .args(["--plugins", plugins.path().to_str().unwrap(), "rollback"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("rollback stopped"), "stderr: {stderr}");
    assert!(stderr.contains("gone"), "stderr: {stderr}");
}

// 6. The existing commands still work.
#[test]
fn existing_commands_still_work() {
    let plugins = tempdir().unwrap();
    let data = tempdir().unwrap();
    write_plugin(plugins.path(), "agent", VALID);

    let list = binary()
        .args([
            "--plugins",
            plugins.path().to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "list",
        ])
        .output()
        .unwrap();
    assert!(list.status.success());
    assert!(String::from_utf8_lossy(&list.stdout).contains("agent"));

    let kv = binary()
        .args([
            "--plugins",
            plugins.path().to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "kv",
            "set",
            "k",
            "v",
        ])
        .output()
        .unwrap();
    assert!(kv.status.success());

    let get = binary()
        .args([
            "--plugins",
            plugins.path().to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "kv",
            "get",
            "k",
        ])
        .output()
        .unwrap();
    assert!(get.status.success());
    assert_eq!(String::from_utf8_lossy(&get.stdout).trim(), "v");
}

// 7. --config NAMES a file: a broken one fails loudly and quotes the value.
#[test]
fn broken_named_config_is_reported() {
    let plugins = tempdir().unwrap();
    let data = tempdir().unwrap();
    let config = tempdir().unwrap();
    fs::write(
        config.path().join("config.toml"),
        "[storage]\nbackend = \"postgres\"\n",
    )
    .unwrap();

    let output = binary()
        .args([
            "--plugins",
            plugins.path().to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "--config",
            config.path().join("config.toml").to_str().unwrap(),
            "status",
        ])
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("postgres"), "stderr: {stderr}");
}

// 8. --config selects the secrets source and status reports the config,
//    proving the CLI reads the file instead of hardcoding defaults.
#[test]
fn config_file_reaches_the_status_report() {
    let plugins = tempdir().unwrap();
    let data = tempdir().unwrap();
    let config = tempdir().unwrap();
    fs::write(
        config.path().join("config.toml"),
        "[storage]\nbackend = \"jsonl\"\n\n[secrets]\nsource = \"env\"\n",
    )
    .unwrap();

    let output = binary()
        .args([
            "--plugins",
            plugins.path().to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "--config",
            config.path().join("config.toml").to_str().unwrap(),
            "status",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("config: storage=jsonl secrets=env"),
        "stderr: {stderr}"
    );
}

// 9. Without --config the default ./config.toml may be absent: defaults.
#[test]
fn missing_default_config_uses_defaults() {
    let plugins = tempdir().unwrap();
    let data = tempdir().unwrap();
    // Run in a temporary working directory that has no config.toml.
    let cwd = tempdir().unwrap();

    let output = binary()
        .current_dir(cwd.path())
        .args([
            "--plugins",
            plugins.path().to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "status",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("config: storage=jsonl secrets=unavailable"),
        "stderr: {stderr}"
    );
}

// 10. sqlite backend: the discovered storage sidecar is spawned at boot,
//     publishes `storage`, and `kv set` round-trips through the process.
#[test]
fn sqlite_backend_spawns_the_storage_sidecar() {
    let plugins = tempdir().unwrap();
    let data = tempdir().unwrap();
    let config = tempdir().unwrap();
    // The provider speaks the sidecar protocol through the echo fixture;
    // its kv lives in memory, which is enough to prove the whole chain:
    // spawn → grant → load/start/ping → provide → registry start → call.
    write_plugin(
        plugins.path(),
        "storage-test",
        &format!(
            "id = \"storage-test\"\n\
             name = \"Test storage\"\n\
             version = \"0.1.0\"\n\
             capabilities = [\"kv\", \"log\"]\n\
             \n\
             [provides]\n\
             storage = \"1.0.0\"\n\
             \n\
             [sidecar]\n\
             command = \"{}\"\n\
             args = []\n",
            env!("CARGO_BIN_EXE_sidecar-echo")
        ),
    );
    fs::write(
        config.path().join("config.toml"),
        "[storage]\nbackend = \"sqlite\"\n",
    )
    .unwrap();

    let status = binary()
        .args([
            "--plugins",
            plugins.path().to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "--config",
            config.path().join("config.toml").to_str().unwrap(),
            "status",
        ])
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    let stdout = String::from_utf8_lossy(&status.stdout);
    let stderr = String::from_utf8_lossy(&status.stderr);
    assert!(
        stdout.contains("storage-test") && stdout.contains("started"),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("service storage") && stdout.contains("<- storage-test"),
        "stdout: {stdout}"
    );
    assert!(
        stderr.contains("config: storage=sqlite secrets=unavailable"),
        "stderr: {stderr}"
    );

    // `kv set` goes through the spawned sidecar (in-memory echo kv).
    let set = binary()
        .args([
            "--plugins",
            plugins.path().to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "--config",
            config.path().join("config.toml").to_str().unwrap(),
            "kv",
            "set",
            "answer",
            "42",
        ])
        .output()
        .unwrap();
    assert!(
        set.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&set.stderr)
    );
    let stdout = String::from_utf8_lossy(&set.stdout);
    assert!(stdout.contains("answer = 42"), "stdout: {stdout}");
}

// 11. sqlite backend without a provider fails closed: the configuration
//     cannot be honoured, so status exits non-zero with a clear reason.
#[test]
fn sqlite_backend_without_a_provider_fails() {
    let plugins = tempdir().unwrap();
    let data = tempdir().unwrap();
    let config = tempdir().unwrap();
    write_plugin(plugins.path(), "agent", VALID);
    fs::write(
        config.path().join("config.toml"),
        "[storage]\nbackend = \"sqlite\"\n",
    )
    .unwrap();

    let output = binary()
        .args([
            "--plugins",
            plugins.path().to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "--config",
            config.path().join("config.toml").to_str().unwrap(),
            "status",
        ])
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no plugin") && stderr.contains("provides `storage`"),
        "stderr: {stderr}"
    );
}

// 12. jsonl backend (the default): a discovered plugin that promises
//     `storage` is skipped with a note — the bootstrap owns the service —
//     and status still succeeds with the built-in provider.
#[test]
fn jsonl_backend_skips_a_conflicting_storage_provider() {
    let plugins = tempdir().unwrap();
    let data = tempdir().unwrap();
    write_plugin(
        plugins.path(),
        "storage-test",
        "id = \"storage-test\"\n\
         name = \"Test storage\"\n\
         version = \"0.1.0\"\n\
         capabilities = [\"kv\"]\n\
         \n\
         [provides]\n\
         storage = \"1.0.0\"\n\
         \n\
         [sidecar]\n\
         command = \"storage-test\"\n\
         args = []\n",
    );
    write_plugin(plugins.path(), "agent", VALID);

    let output = binary()
        .args([
            "--plugins",
            plugins.path().to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "status",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    // The built-in provider serves storage; the sidecar one is gone.
    assert!(
        stdout.contains("service storage") && stdout.contains("<- storage-jsonl"),
        "stdout: {stdout}"
    );
    assert!(!stdout.contains("storage-test"), "stdout: {stdout}");
    assert!(
        stderr.contains("note: `storage-test` provides `storage`"),
        "stderr: {stderr}"
    );
}

// N. call runs a WASM plugin's tool and prints its output.
#[test]
fn call_runs_a_tool_and_prints_the_output() {
    let wasm = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins/hello-tool/target/wasm32-wasip1/release/hello_tool.wasm");
    let Some(wasm) = wasm.exists().then_some(wasm) else {
        if std::env::var_os("CI").is_some() {
            panic!("hello_tool.wasm is missing in CI; build plugins/hello-tool for wasm32-wasip1");
        }
        eprintln!("skipping call test: build plugins/hello-tool for wasm32-wasip1 first");
        return;
    };

    let plugins = tempdir().unwrap();
    let data = tempdir().unwrap();
    let directory = plugins.path().join("hello");
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("plugin.toml"), HELLO).unwrap();
    fs::copy(wasm, directory.join("plugin.wasm")).unwrap();

    let output = binary()
        .args([
            "--plugins",
            plugins.path().to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "call",
            "hello",
            "--tool",
            "hello.greet",
            "--input",
            r#"{"name":"Ada"}"#,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(r#""message":"hello, Ada""#),
        "stdout: {stdout}"
    );
}

// N+1. call fails with a clear message when the plugin ships no module.
#[test]
fn call_reports_a_plugin_without_a_wasm_module() {
    let plugins = tempdir().unwrap();
    let data = tempdir().unwrap();
    write_plugin(plugins.path(), "agent", VALID);

    let output = binary()
        .args([
            "--plugins",
            plugins.path().to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "call",
            "agent",
            "--tool",
            "agent.run",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("ships no plugin.wasm"), "stderr: {stderr}");
}

// N+2. status starts a WASM service provider before boot, so its service
// is published instead of failing with ServiceMissing.
#[test]
fn status_publishes_a_wasm_service_provider() {
    let wasm = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins/model-openai/target/wasm32-wasip1/release/model_openai.wasm");
    let Some(wasm) = wasm.exists().then_some(wasm) else {
        if std::env::var_os("CI").is_some() {
            panic!(
                "model_openai.wasm is missing in CI; build plugins/model-openai for wasm32-wasip1"
            );
        }
        eprintln!("skipping provider test: build plugins/model-openai for wasm32-wasip1 first");
        return;
    };

    let plugins = tempdir().unwrap();
    let data = tempdir().unwrap();
    let directory = plugins.path().join("model-openai");
    fs::create_dir_all(&directory).unwrap();
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/model-openai/plugin.toml"),
        directory.join("plugin.toml"),
    )
    .unwrap();
    fs::copy(wasm, directory.join("plugin.wasm")).unwrap();

    let output = binary()
        .args([
            "--plugins",
            plugins.path().to_str().unwrap(),
            "--data",
            data.path().to_str().unwrap(),
            "status",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("service model") && stdout.contains("<- model-openai"),
        "stdout: {stdout}"
    );
    assert!(
        !stdout.contains("failed"),
        "the provider must start cleanly: {stdout}"
    );
}
