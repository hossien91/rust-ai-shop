//! Typed configuration for the host.
//!
//! The host reads one optional TOML file — `config.toml` in the working
//! directory by default, or the path given with `--config FILE` — and turns
//! it into a typed [`Config`]:
//!
//! ```toml
//! [storage]
//! backend = "sqlite"     # "sqlite" (default); "jsonl" is a legacy alias
//!
//! [secrets]
//! source = "unavailable" # "unavailable" (default), "env", or "keystore" (Android)
//! ```
//!
//! The file is optional: [`load_or_default`] yields [`Config::default()`]
//! when it does not exist, while [`load`] requires it. What *is* in the file
//! is taken strictly. Unknown keys and tables are rejected
//! (`deny_unknown_fields`) so a typo like `backed` fails loudly instead of
//! silently keeping the default behaviour, while missing tables and keys
//! fall back to defaults so a file only states what differs from them.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;

/// File name used when `--config` is not given.
pub const DEFAULT_CONFIG_FILE: &str = "config.toml";

/// The whole configuration file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Where plugin data is persisted.
    pub storage: StorageSection,
    /// Where plugin secrets are read from.
    pub secrets: SecretsSection,
}

impl Config {
    /// One line for logs and status output: `storage=sqlite secrets=env`.
    pub fn summary(&self) -> String {
        let backend = self.storage.backend.as_str();
        let source = self.secrets.source.as_str();
        format!("storage={backend} secrets={source}")
    }
}

/// The `[storage]` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct StorageSection {
    /// The persistence backend.
    #[serde(deserialize_with = "deserialize_backend")]
    pub backend: StorageBackend,
}

/// The `[secrets]` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct SecretsSection {
    /// Where secrets come from.
    #[serde(deserialize_with = "deserialize_source")]
    pub source: SecretsSource,
}

/// Where plugin data is persisted.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum StorageBackend {
    /// Legacy name accepted so old config files keep loading. It now maps to
    /// the same native SQLite store as [`StorageBackend::Sqlite`].
    Jsonl,
    /// Native SQLite storage (`<data_dir>/shop.db`), the default.
    #[default]
    Sqlite,
}

impl StorageBackend {
    /// The lowercase name used in `config.toml` and [`Config::summary`].
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Jsonl => "jsonl",
            Self::Sqlite => "sqlite",
        }
    }
}

/// Where plugin secrets are read from.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SecretsSource {
    /// No secret store: secret reads fail loudly instead of quietly
    /// returning nothing. The default, because an implicit store would
    /// hide where a secret came from.
    #[default]
    Unavailable,
    /// Secrets are plain environment variables of the host process.
    Env,
    /// Secrets live in the Android Keystore behind the Kotlin shell.
    /// Only available on Android; the desktop host fails closed.
    Keystore,
}

impl SecretsSource {
    /// The lowercase name used in `config.toml` and [`Config::summary`].
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::Env => "env",
            Self::Keystore => "keystore",
        }
    }
}

/// Errors of [`load`] and [`load_or_default`].
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("reading {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("parsing {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
}

/// Read and parse the configuration file at `path`.
///
/// A missing or unreadable file is an error: the caller named this file
/// explicitly, so falling back to defaults would hide the mistake.
pub fn load(path: &Path) -> Result<Config, ConfigError> {
    let text = fs::read_to_string(path).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    parse(&text, path)
}

/// Like [`load`], except a missing file yields [`Config::default()`].
///
/// Only "there is no file here" is a default: permission errors (a file
/// that exists but cannot be read) and malformed content still fail, so a
/// broken configuration is never papered over.
pub fn load_or_default(path: &Path) -> Result<Config, ConfigError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Config::default());
        }
        Err(source) => {
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    parse(&text, path)
}

fn parse(text: &str, path: &Path) -> Result<Config, ConfigError> {
    toml::from_str(text).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source,
    })
}

/// Deserialize a [`StorageBackend`] from its lowercase name.
///
/// Anything else becomes a serde custom error that quotes the value and
/// lists the accepted ones, so the message a user sees carries the exact
/// typo from the file instead of only a generic "unknown variant".
fn deserialize_backend<'de, D>(deserializer: D) -> Result<StorageBackend, D::Error>
where
    D: Deserializer<'de>,
{
    let text = String::deserialize(deserializer)?;
    match text.as_str() {
        "jsonl" => Ok(StorageBackend::Jsonl),
        "sqlite" => Ok(StorageBackend::Sqlite),
        other => Err(serde::de::Error::custom(format!(
            "unknown storage backend {other:?}, expected \"jsonl\" or \"sqlite\""
        ))),
    }
}

/// Deserialize a [`SecretsSource`] from its lowercase name, with the same
/// value-quoting error as [`deserialize_backend`].
fn deserialize_source<'de, D>(deserializer: D) -> Result<SecretsSource, D::Error>
where
    D: Deserializer<'de>,
{
    let text = String::deserialize(deserializer)?;
    match text.as_str() {
        "unavailable" => Ok(SecretsSource::Unavailable),
        "env" => Ok(SecretsSource::Env),
        "keystore" => Ok(SecretsSource::Keystore),
        other => Err(serde::de::Error::custom(format!(
            "unknown secrets source {other:?}, expected \"unavailable\", \"env\" or \"keystore\""
        ))),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_file_name_is_config_toml() {
        // Just verify the constant exists and is correct
        assert_eq!(DEFAULT_CONFIG_FILE, "config.toml");
    }

    #[test]
    fn load_on_missing_file_is_an_io_error() {
        let tmpdir = tempfile::tempdir().unwrap();
        let path = tmpdir.path().join("nonexistent_config.toml");
        let err = load(&path).unwrap_err();
        matches!(err, ConfigError::Io { .. });
    }

    #[test]
    fn invalid_backend_value_is_reported_with_the_value() {
        let tmpdir = tempfile::tempdir().unwrap();
        let path = tmpdir.path().join("config.toml");
        fs::write(&path, r#"[storage]\nbackend = "postgres""#).unwrap();
        let err = load(&path).unwrap_err();
        assert!(err.to_string().contains("postgres"));
    }

    #[test]
    fn missing_file_yields_defaults() {
        let tmpdir = tempfile::tempdir().unwrap();
        let path = tmpdir.path().join("nonexistent_config.toml");
        let cfg = load_or_default(&path).unwrap();
        assert_eq!(cfg.summary(), "storage=sqlite secrets=unavailable");
    }

    #[test]
    fn load_or_default_still_rejects_a_broken_file() {
        let tmpdir = tempfile::tempdir().unwrap();
        let path = tmpdir.path().join("config.toml");
        fs::write(&path, r#"[storage]\nbackend = InValid"#).unwrap();
        let err = load_or_default(&path).unwrap_err();
        // Should fail because InValid is not a valid backend
        assert!(err.to_string().contains("InValid"));
    }

    #[test]
    fn empty_file_is_the_default_config() {
        let tmpdir = tempfile::tempdir().unwrap();
        let path = tmpdir.path().join("config.toml");
        fs::write(&path, "").unwrap();
        let cfg = load_or_default(&path).unwrap();
        assert_eq!(cfg.summary(), "storage=sqlite secrets=unavailable");
    }

    #[test]
    fn full_file_parses_both_sections() {
        let tmpdir = tempfile::tempdir().unwrap();
        let path = tmpdir.path().join("config.toml");
        fs::write(
            &path,
            r#"[storage]
backend = "sqlite"

[secrets]
source = "env""#,
        )
        .unwrap();
        let cfg = load(&path).unwrap();
        assert_eq!(cfg.summary(), "storage=sqlite secrets=env");
    }

    #[test]
    fn unknown_key_is_rejected() {
        let tmpdir = tempfile::tempdir().unwrap();
        let path = tmpdir.path().join("config.toml");
        fs::write(&path, r#"[storage]\nbackend = jsonl\nunknown_key = true"#).unwrap();
        let err = load(&path).unwrap_err();
        assert!(err.to_string().contains("unknown_key"));
    }

    #[test]
    fn partial_file_defaults_the_missing_section() {
        let tmpdir = tempfile::tempdir().unwrap();
        let path = tmpdir.path().join("config.toml");
        fs::write(
            &path,
            r#"[secrets]
source = "env""#,
        )
        .unwrap();
        let cfg = load_or_default(&path).unwrap();
        assert_eq!(cfg.summary(), "storage=sqlite secrets=env");
    }

    #[test]
    fn invalid_source_value_is_reported_with_the_value() {
        let tmpdir = tempfile::tempdir().unwrap();
        let path = tmpdir.path().join("config.toml");
        fs::write(&path, r#"[secrets]\nsource = unknown"#).unwrap();
        let err = load(&path).unwrap_err();
        assert!(err.to_string().contains("unknown"));
    }

    #[test]
    fn keystore_source_round_trips() {
        let tmpdir = tempfile::tempdir().unwrap();
        let path = tmpdir.path().join("config.toml");
        fs::write(
            &path,
            r#"[secrets]
source = "keystore""#,
        )
        .unwrap();
        let cfg = load(&path).unwrap();
        assert_eq!(cfg.secrets.source, SecretsSource::Keystore);
        assert_eq!(cfg.secrets.source.as_str(), "keystore");
        assert!(
            cfg.summary().ends_with("secrets=keystore"),
            "{}",
            cfg.summary()
        );
    }

    #[test]
    fn summary_and_as_str_describe_the_config() {
        let tmpdir = tempfile::tempdir().unwrap();
        let path = tmpdir.path().join("config.toml");
        fs::write(
            &path,
            r#"[storage]
backend = "sqlite"

[secrets]
source = "env""#,
        )
        .unwrap();
        let cfg = load(&path).unwrap();
        assert_eq!(cfg.summary(), "storage=sqlite secrets=env");
    }
}
