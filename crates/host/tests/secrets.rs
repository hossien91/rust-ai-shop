//! Integration tests for the `Secrets` seam (phase 5).
//!
//! Everything is real: the built-ins are installed into a temporary data
//! directory and the source under test is handed to `install_with`, so the
//! path a plugin request takes (services → builtins → source) is exercised
//! end to end. No network, no sleeping. The environment tests touch their
//! own uniquely named variables and clean them up again.

use std::sync::Arc;

use host::{
    builtin::{self, InstallOptions},
    runtime::BuiltinsServices,
    secrets::{EnvSecrets, MemorySecrets, SecretError, Secrets, UnavailableSecrets},
};
use kernel::Registry;
use plugin_sdk::{PluginError, RuntimeServices};
use tempfile::tempdir;

#[test]
fn memory_source_roundtrips_a_value() {
    let mut source = MemorySecrets::new();
    source.insert("api-key", "s3cr3t-value-42");

    let secret = source.get("api-key").unwrap().expect("present");
    assert_eq!(secret.expose(), b"s3cr3t-value-42");
    assert_eq!(secret.len(), 15);
    assert!(!secret.is_empty());
}

#[test]
fn memory_source_reports_a_missing_name_as_none() {
    let source = MemorySecrets::new();
    assert!(source.get("no-such-secret").unwrap().is_none());
}

#[test]
fn every_source_reports_a_static_label() {
    assert_eq!(MemorySecrets::new().source(), "memory");
    assert_eq!(EnvSecrets::with_default_prefix().source(), "env");
    assert_eq!(UnavailableSecrets.source(), "unavailable");
}

#[test]
fn default_install_fails_closed_and_names_the_phase_6_bridge() {
    let data = tempdir().unwrap();
    let registry = Registry::new();
    let builtins = builtin::install(&registry, data.path()).unwrap();
    let services = BuiltinsServices::new(builtins);

    match services.secret("api-key").expect_err("must fail closed") {
        PluginError::Host { operation, message } => {
            assert_eq!(operation, "secret");
            assert_eq!(
                message,
                "secrets source `unavailable`: no secrets source is configured; the \
                 Android Keystore bridge arrives with host-android (phase 6)"
            );
        }
        other => panic!("expected a Host error, got {other:?}"),
    }
}

#[test]
fn install_with_wires_the_configured_source_into_the_services() {
    let data = tempdir().unwrap();
    let registry = Registry::new();
    let mut memory = MemorySecrets::new();
    memory.insert("stripe-key", "sk-test-42");
    let builtins = builtin::install_with(
        &registry,
        data.path(),
        InstallOptions {
            secrets: Arc::new(memory),
            ..Default::default()
        },
    )
    .unwrap();
    let services = BuiltinsServices::new(builtins);

    let secret = services.secret("stripe-key").expect("present");
    assert_eq!(secret.expose(), b"sk-test-42");

    match services.secret("missing-key").expect_err("absent") {
        PluginError::Host { operation, message } => {
            assert_eq!(operation, "secret");
            assert!(message.contains("missing-key"), "{message}");
        }
        other => panic!("expected a Host error, got {other:?}"),
    }
}

#[test]
fn env_source_reads_maps_and_reports_unset_names() {
    let source = EnvSecrets::with_default_prefix();

    // Safety: test-only variables with names no other test reads; this is
    // the single place in the binary that writes them, and they are removed
    // before the test returns.
    unsafe {
        std::env::set_var("AISHOP_SECRET_API_KEY", "env-value-7");
        std::env::remove_var("AISHOP_SECRET_NO_SUCH_SECRET");
    }

    // `api-key` maps to `AISHOP_SECRET_API_KEY` under the default prefix.
    let secret = source.get("api-key").unwrap().expect("set");
    assert_eq!(secret.expose(), b"env-value-7");

    assert!(source.get("no-such-secret").unwrap().is_none());

    // Safety: same uniquely named variables, cleaned up as promised above.
    unsafe { std::env::remove_var("AISHOP_SECRET_API_KEY") };
}

#[cfg(unix)]
#[test]
fn env_source_rejects_non_unicode_naming_only_the_variable() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let source = EnvSecrets::with_default_prefix();

    // Safety: test-only variable holding invalid UTF-8 on purpose; no other
    // test reads it and it is removed before this test returns.
    unsafe {
        std::env::set_var("AISHOP_SECRET_WEIRD", OsStr::from_bytes(b"\xff\xfe"));
    }

    let error = source.get("weird").expect_err("not valid UTF-8");
    let rendered = error.to_string();
    assert!(
        rendered.contains("AISHOP_SECRET_WEIRD"),
        "variable name expected: {rendered}"
    );
    assert!(!rendered.contains('\u{fffd}'), "no raw bytes: {rendered}");
    assert!(
        rendered.starts_with("secrets source `env`: "),
        "typed prefix expected: {rendered}"
    );

    // Safety: cleanup of the variable set just above.
    unsafe { std::env::remove_var("AISHOP_SECRET_WEIRD") };
}

#[test]
fn debug_and_error_renderings_never_carry_the_value() {
    let mut source = MemorySecrets::new();
    source.insert("token", "s3cr3t-value-42");
    let secret = source.get("token").unwrap().expect("present");

    let rendered = format!("{secret:?}");
    assert_eq!(rendered, "Secret(<redacted>)");
    assert!(!rendered.contains("s3cr3t-value-42"));

    // The source itself only lists names, never values.
    let source_rendered = format!("{source:?}");
    assert!(!source_rendered.contains("s3cr3t-value-42"));

    // Errors are value-free by construction: names and static text only.
    let error: SecretError = UnavailableSecrets.get("token").expect_err("unavailable");
    let error_rendered = format!("{error}");
    assert!(
        error_rendered.starts_with("secrets source `unavailable`: "),
        "{error_rendered}"
    );
    assert!(!error_rendered.contains("s3cr3t-value-42"));
}
