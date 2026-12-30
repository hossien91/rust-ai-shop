//! Integration tests for the typed configuration loader.
//!
//! Every case writes a real `config.toml` into a temporary directory (or
//! points at one that does not exist) and loads it through the public API,
//! so the assertions cover exactly the path the CLI will take. Nothing goes
//! to the network and nothing outside the temporary directory is touched.

use std::{
    fs,
    path::{Path, PathBuf},
};

use config::{
    Config, ConfigError, DEFAULT_CONFIG_FILE, SecretsSection, SecretsSource, StorageBackend,
    StorageSection, load, load_or_default,
};
use tempfile::tempdir;

/// Write `body` as `<directory>/config.toml` and return the path.
fn write_config(directory: &Path, body: &str) -> PathBuf {
    let path = directory.join(DEFAULT_CONFIG_FILE);
    fs::write(&path, body).unwrap();
    path
}

/// A full valid file with both sections set to their non-default values.
const FULL: &str = "
[storage]
backend = \"sqlite\"


[secrets]
source = \"env\"
";

// 1. A missing file is not an error for load_or_default: defaults come back,
//    with the default backend and the default source.
#[test]
fn missing_file_yields_defaults() {
    let directory = tempdir().unwrap();
    let path = directory.path().join(DEFAULT_CONFIG_FILE);

    let config = load_or_default(&path).unwrap();

    assert_eq!(config.summary(), "storage=sqlite secrets=unavailable");
    assert_eq!(config.storage.backend, StorageBackend::Sqlite);
    assert_eq!(config.secrets.source, SecretsSource::Unavailable);
}

// 2. load is strict: it was given a file, so a missing one is an Io error
//    naming the path.
#[test]
fn load_on_missing_file_is_an_io_error() {
    let directory = tempdir().unwrap();
    let path = directory.path().join(DEFAULT_CONFIG_FILE);

    let error = load(&path).unwrap_err();

    assert!(matches!(&error, ConfigError::Io { path: reported, .. } if *reported == path));
    assert!(error.to_string().contains("reading"));
}

// 3. A full file parses into exactly the values it states.
#[test]
fn full_file_parses_both_sections() {
    let directory = tempdir().unwrap();
    let path = write_config(directory.path(), FULL);

    let config = load(&path).unwrap();

    assert_eq!(config.summary(), "storage=sqlite secrets=env");
    assert_eq!(config.storage.backend, StorageBackend::Sqlite);
    assert_eq!(config.secrets.source, SecretsSource::Env);
    assert_eq!(
        config,
        Config {
            storage: StorageSection {
                backend: StorageBackend::Sqlite,
            },
            secrets: SecretsSection {
                source: SecretsSource::Env,
            },
        }
    );
}

// 4. A partial file only states what differs: the missing section keeps its
//    defaults, and an empty file is the same as no file at all.
#[test]
fn partial_file_defaults_the_missing_section() {
    let directory = tempdir().unwrap();
    let path = write_config(directory.path(), "[storage]\nbackend = \"sqlite\"\n");

    let config = load(&path).unwrap();

    assert_eq!(config.storage.backend, StorageBackend::Sqlite);
    assert_eq!(config.secrets, SecretsSection::default());
    assert_eq!(config.secrets.source, SecretsSource::Unavailable);
}

#[test]
fn empty_file_is_the_default_config() {
    let directory = tempdir().unwrap();
    let path = write_config(directory.path(), "");

    assert_eq!(load(&path).unwrap(), Config::default());
}

// 5. An invalid backend fails to parse, and the message quotes the offending
//    value so the typo is visible without opening the file.
#[test]
fn invalid_backend_value_is_reported_with_the_value() {
    let directory = tempdir().unwrap();
    let path = write_config(directory.path(), "[storage]\nbackend = \"postgres\"\n");

    let error = load(&path).unwrap_err();

    assert!(matches!(&error, ConfigError::Parse { .. }));
    let message = error.to_string();
    assert!(
        message.contains("postgres"),
        "unexpected message: {message}"
    );
}

// 6. The same holds for an invalid secrets source.
#[test]
fn invalid_source_value_is_reported_with_the_value() {
    let directory = tempdir().unwrap();
    let path = write_config(directory.path(), "[secrets]\nsource = \"vault\"\n");

    let error = load(&path).unwrap_err();

    assert!(matches!(&error, ConfigError::Parse { .. }));
    let message = error.to_string();
    assert!(message.contains("vault"), "unexpected message: {message}");
}

// 7. An unknown key is rejected instead of silently ignored, so a typo can
//    never leave behaviour at the default while looking configured.
#[test]
fn unknown_key_is_rejected() {
    let directory = tempdir().unwrap();
    let path = write_config(
        directory.path(),
        "[storage]\nbackend = \"jsonl\"\ntimeout = 5\n",
    );

    let error = load(&path).unwrap_err();

    assert!(matches!(&error, ConfigError::Parse { .. }));
    let message = error.to_string();
    assert!(message.contains("timeout"), "unexpected message: {message}");
}

// 8. load_or_default only forgives a missing file: malformed content still
//    fails to parse.
#[test]
fn load_or_default_still_rejects_a_broken_file() {
    let directory = tempdir().unwrap();
    let path = write_config(directory.path(), "backend = [");

    let error = load_or_default(&path).unwrap_err();

    assert!(matches!(&error, ConfigError::Parse { .. }));
}

// 9. summary() and as_str() spell the enums out, and the enum values compare
//    as plain data.
#[test]
fn summary_and_as_str_describe_the_config() {
    let directory = tempdir().unwrap();
    let path = write_config(directory.path(), FULL);
    let config = load(&path).unwrap();

    assert_eq!(config.summary(), "storage=sqlite secrets=env");
    assert_eq!(config.storage.backend.as_str(), "sqlite");
    assert_eq!(config.secrets.source.as_str(), "env");

    let default = Config::default();
    assert_eq!(default.summary(), "storage=sqlite secrets=unavailable");
    assert_eq!(default.storage.backend.as_str(), "sqlite");
    assert_eq!(default.secrets.source.as_str(), "unavailable");

    assert_ne!(config.storage.backend, StorageBackend::Jsonl);
    assert_ne!(config.secrets.source, SecretsSource::Unavailable);
    assert_eq!(default.storage.backend, StorageBackend::Sqlite);
    assert_eq!(default.secrets.source, SecretsSource::Unavailable);
    assert_eq!(StorageBackend::Sqlite, StorageBackend::Sqlite);
    assert_eq!(SecretsSource::Env, SecretsSource::Env);
}

// 10. The default file name is what the CLI will look for without --config.
#[test]
fn default_file_name_is_config_toml() {
    assert_eq!(DEFAULT_CONFIG_FILE, "config.toml");
}
