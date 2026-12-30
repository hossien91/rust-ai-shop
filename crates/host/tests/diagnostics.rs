//! Integration tests for the doctor.
//!
//! Each test builds a real plugins directory in a temporary folder and checks
//! the report: codes, severities and the plugin an issue points at. Nothing is
//! started and nothing touches the network.

use std::{fs, path::Path};

use host::HOST_VERSION;
use host::diagnostics::{self, Severity};
use kernel::PluginId;
use tempfile::tempdir;

fn id(text: &str) -> PluginId {
    PluginId::new(text).expect("valid plugin id")
}

/// Write `<root>/<dir>/plugin.toml` containing `manifest`.
fn write_plugin(root: &Path, dir: &str, manifest: &str) {
    let directory = root.join(dir);
    fs::create_dir_all(&directory).expect("create plugin directory");
    fs::write(directory.join("plugin.toml"), manifest).expect("write plugin.toml");
}

fn simple(plugin: &str) -> String {
    format!("id = \"{plugin}\"\nname = \"{plugin}\"\nversion = \"0.1.0\"\n")
}

// 1. A healthy installation reports nothing and is ok.
#[test]
fn healthy_installation_is_ok() {
    let plugins = tempdir().unwrap();
    write_plugin(
        plugins.path(),
        "storage-native",
        r#"
id = "storage-native"
name = "Native storage"
version = "0.1.0"

[provides]
storage = "1.0.0"
"#,
    );
    write_plugin(
        plugins.path(),
        "agent",
        r#"
id = "agent"
name = "Agent"
version = "0.1.0"

[requires]
storage = "^1"
"#,
    );

    let report = diagnostics::diagnose(plugins.path());
    assert_eq!(report, diagnostics::Report::default());
    assert!(report.ok());
    assert_eq!(report.errors(), 0);
    assert_eq!(report.warnings(), 0);
}

// 2. A directory without plugin.toml is an error.
#[test]
fn directory_without_manifest_is_an_error() {
    let plugins = tempdir().unwrap();
    fs::create_dir_all(plugins.path().join("empty")).unwrap();
    write_plugin(plugins.path(), "agent", &simple("agent"));

    let report = diagnostics::diagnose(plugins.path());
    assert!(!report.ok());
    assert_eq!(report.codes(), vec!["manifest-missing"]);
    assert!(report.issues[0].message.contains("empty"));
    assert_eq!(report.issues[0].severity, Severity::Error);
}

// 3. A manifest that does not parse is an error and does not hide the others.
#[test]
fn broken_manifest_is_reported_and_others_still_checked() {
    let plugins = tempdir().unwrap();
    write_plugin(plugins.path(), "broken", "id = [not toml");
    write_plugin(plugins.path(), "agent", &simple("agent"));
    fs::create_dir_all(plugins.path().join("empty")).unwrap();

    let report = diagnostics::diagnose(plugins.path());
    let codes = report.codes();
    assert!(codes.contains(&"manifest-parse"), "codes: {codes:?}");
    assert!(codes.contains(&"manifest-missing"), "codes: {codes:?}");
    assert_eq!(codes.len(), 2);
}

// 4. The directory name must match the manifest id.
#[test]
fn directory_name_must_match_the_id() {
    let plugins = tempdir().unwrap();
    write_plugin(plugins.path(), "agent-dir", &simple("agent"));

    let report = diagnostics::diagnose(plugins.path());
    assert_eq!(report.codes(), vec!["id-mismatch"]);
    assert_eq!(report.issues[0].plugin, Some(id("agent")));
    assert!(
        report.issues[0].message.contains("agent-dir"),
        "{}",
        report.issues[0].message
    );
}

// 5. Two directories installing the same id is an error.
#[test]
fn duplicate_ids_are_reported() {
    let plugins = tempdir().unwrap();
    write_plugin(plugins.path(), "agent", &simple("agent"));
    write_plugin(plugins.path(), "agent-copy", &simple("agent"));

    let report = diagnostics::diagnose(plugins.path());
    let issues = report.for_plugin(&id("agent"));
    assert_eq!(issues.len(), 2, "{issues:?}");
    // One id-mismatch for the copy and one duplicate-id.
    assert!(issues.iter().any(|issue| issue.code == "duplicate-id"));
    assert!(issues.iter().any(|issue| issue.code == "id-mismatch"));
}

// 6. A required service nobody provides is reported with the kernel error.
#[test]
fn missing_service_is_reported() {
    let plugins = tempdir().unwrap();
    write_plugin(
        plugins.path(),
        "agent",
        r#"
id = "agent"
name = "Agent"
version = "0.1.0"

[requires]
mystery = "^1"
"#,
    );

    let report = diagnostics::diagnose(plugins.path());
    assert!(!report.ok());
    assert_eq!(report.codes(), vec!["missing-service"]);
    let issue = &report.issues[0];
    assert_eq!(issue.plugin, Some(id("agent")));
    assert!(issue.message.contains("mystery"), "{}", issue.message);
    // The kernel's own message is included, not re-invented.
    assert!(
        issue.message.contains("no registered plugin provides it"),
        "{}",
        issue.message
    );
}

// 7. A dependency cycle comes from the kernel too.
#[test]
fn dependency_cycle_is_reported() {
    let plugins = tempdir().unwrap();
    write_plugin(
        plugins.path(),
        "a",
        r#"
id = "a"
name = "A"
version = "0.1.0"

[provides]
a-service = "1.0.0"

[requires]
b-service = "^1"
"#,
    );
    write_plugin(
        plugins.path(),
        "b",
        r#"
id = "b"
name = "B"
version = "0.1.0"

[provides]
b-service = "1.0.0"

[requires]
a-service = "^1"
"#,
    );

    let report = diagnostics::diagnose(plugins.path());
    assert_eq!(report.codes(), vec!["dependency-cycle"]);
}

// 8. Two plugins providing the same service is a version conflict for both.
#[test]
fn two_providers_of_one_service_conflict() {
    let plugins = tempdir().unwrap();
    for plugin in ["store-woo", "store-other"] {
        write_plugin(
            plugins.path(),
            plugin,
            &format!(
                "id = \"{plugin}\"\nname = \"{plugin}\"\nversion = \"0.1.0\"\n\n[provides]\nstore = \"1.0.0\"\n"
            ),
        );
    }

    let report = diagnostics::diagnose(plugins.path());
    let conflicts: Vec<&str> = report
        .issues
        .iter()
        .filter(|issue| issue.code == "version-conflict")
        .map(|issue| issue.plugin.as_ref().unwrap().as_str())
        .collect();
    assert_eq!(conflicts, vec!["store-other", "store-woo"]);
    assert!(!report.ok());
}

// 9. host_min newer than the running host is an error; an older one is fine.
#[test]
fn host_min_is_compared_with_the_running_host() {
    let plugins = tempdir().unwrap();
    let running = semver::Version::parse(HOST_VERSION).unwrap();
    let newer = format!("{}.{}.{}", running.major + 1, 0, 0);
    write_plugin(
        plugins.path(),
        "future",
        &format!(
            "id = \"future\"\nname = \"Future\"\nversion = \"0.1.0\"\nhost_min = \"{newer}\"\n"
        ),
    );
    write_plugin(
        plugins.path(),
        "old",
        "id = \"old\"\nname = \"Old\"\nversion = \"0.1.0\"\nhost_min = \"0.0.1\"\n",
    );

    let report = diagnostics::diagnose(plugins.path());
    assert_eq!(report.codes(), vec!["host-too-old"]);
    assert_eq!(report.issues[0].plugin, Some(id("future")));
    assert!(report.issues[0].message.contains(&newer));
}

// 10. A host_min that is not a version makes the manifest unparseable, which
//     is reported as a parse error rather than silently ignored.
#[test]
fn invalid_host_min_is_a_parse_error() {
    let plugins = tempdir().unwrap();
    write_plugin(
        plugins.path(),
        "odd",
        "id = \"odd\"\nname = \"Odd\"\nversion = \"0.1.0\"\nhost_min = \"next\"\n",
    );

    let report = diagnostics::diagnose(plugins.path());
    assert!(!report.ok());
    assert_eq!(report.codes(), vec!["manifest-parse"]);
}

// 11. Hidden directories (the backup and history store) are not plugins, and
//     a missing plugins directory is only a warning.
#[test]
fn dot_directories_are_skipped_and_a_missing_root_warns() {
    let plugins = tempdir().unwrap();
    fs::create_dir_all(plugins.path().join(".backup/agent-0.1.0-1")).unwrap();
    write_plugin(plugins.path(), "agent", &simple("agent"));
    assert!(diagnostics::diagnose(plugins.path()).ok());

    let missing = plugins.path().join("does-not-exist");
    let report = diagnostics::diagnose(&missing);
    assert!(report.ok());
    assert_eq!(report.codes(), vec!["plugins-dir-missing"]);
}
