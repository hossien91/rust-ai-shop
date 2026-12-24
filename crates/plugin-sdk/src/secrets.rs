//! Secret sources (phase 5).
//!
//! The host never stores key material itself: it asks a [`Secrets`] source.
//! On Android the real source is the Keystore behind the Kotlin shell
//! (the bridge arrives with `host-android` in phase 6); until then the
//! default source fails closed with a clear message. Values are handed out
//! as redacting [`Secret`]s and never appear in logs, errors or debug output.
//!
//! Two rules make that hold:
//!
//! - A [`SecretError`] carries only a source label and a message. The
//!   message is written by us, never copied from a backend, so a backend
//!   that echoes a value cannot leak it through an error.
//! - Every implementation returns [`Secret`]s, which redact themselves in
//!   `Debug`, implement no `Display`/`Serialize` and zero their bytes on
//!   drop; the only way to read a value is an explicit `expose()`.
//!
//! [`MemorySecrets`] deliberately implements `Debug` by hand so its map of
//! values cannot be printed by accident.
//!
//! This module is the host-side, `std`-backed part of the SDK: reading
//! environment variables and guarding an in-memory map requires `std`, so
//! it opts into `std` explicitly while the rest of the crate stays `no_std`.

extern crate std;

use std::{
    borrow::ToOwned, collections::BTreeMap, env::VarError, fmt, format, string::String,
    sync::Mutex, vec::Vec,
};

use thiserror::Error;

use crate::Secret;

/// Where the host reads secret values from.
pub trait Secrets: Send + Sync {
    /// Look up `name`; `Ok(None)` means "no such secret", `Err` means the
    /// source itself failed. Implementations must never put a value into
    /// the error message.
    fn get(&self, name: &str) -> Result<Option<Secret>, SecretError>;
    /// Short label for logs and diagnostics (`"env"`, `"memory"`, ...).
    fn source(&self) -> &'static str;
}

/// A failure of the secret source itself, never of a lookup.
///
/// The message is assembled by the source from names and static text only;
/// no implementation may interpolate a secret value into it.
#[derive(Debug, Error)]
#[error("secrets source `{label}`: {message}")]
pub enum SecretError {
    /// The source exists but could not answer, e.g. it is not configured or
    /// the operating system refused the read.
    Backend {
        /// Label returned by [`Secrets::source`], for diagnostics.
        ///
        /// Named `label` rather than `source` because `thiserror` reserves
        /// the field name `source` for the `Error::source` chain and a
        /// `&'static str` cannot live there; the rendered text is the same
        /// ``secrets source `env`: …`` either way.
        label: &'static str,
        /// Value-free description of what went wrong.
        message: String,
    },
}

/// The default source: nothing is wired up yet, so every lookup fails closed.
///
/// This is a deliberate refusal, not a placeholder that returns empty
/// strings: a plugin must never believe it received a real credential. The
/// Android Keystore bridge lands with `host-android` in phase 6 and will
/// replace this source at install time (see the host's install options).
#[derive(Debug, Clone, Copy, Default)]
pub struct UnavailableSecrets;

impl Secrets for UnavailableSecrets {
    fn get(&self, _name: &str) -> Result<Option<Secret>, SecretError> {
        Err(SecretError::Backend {
            label: "unavailable",
            message: "no secrets source is configured; the Android Keystore bridge arrives \
                      with host-android (phase 6)"
                .to_owned(),
        })
    }

    fn source(&self) -> &'static str {
        "unavailable"
    }
}

/// An in-memory map of secrets for tests and development.
///
/// Values live only in this process and are handed out as [`Secret`]s; they
/// are never written to disk. `Debug` prints the stored names, never the
/// values, so a failing test cannot leak a fixture into CI logs.
#[derive(Default)]
pub struct MemorySecrets {
    values: Mutex<BTreeMap<String, String>>,
}

impl MemorySecrets {
    /// An empty source.
    pub fn new() -> Self {
        Self::default()
    }

    /// Store `value` under `name`, replacing any previous value.
    pub fn insert(&mut self, name: impl Into<String>, value: impl Into<String>) -> &mut Self {
        let values = self
            .values
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        values.insert(name.into(), value.into());
        self
    }
}

impl fmt::Debug for MemorySecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let values = self
            .values
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let names: Vec<&str> = values.keys().map(String::as_str).collect();
        f.debug_struct("MemorySecrets")
            .field("names", &names)
            .finish_non_exhaustive()
    }
}

impl Secrets for MemorySecrets {
    fn get(&self, name: &str) -> Result<Option<Secret>, SecretError> {
        let values = self
            .values
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        Ok(values
            .get(name)
            .map(|value| Secret::new(value.clone().into_bytes())))
    }

    fn source(&self) -> &'static str {
        "memory"
    }
}

/// Environment-variable source for dev machines and the future Ubuntu VPS.
///
/// Android does **not** use this source: secrets there live in the Keystore
/// behind the Kotlin shell, which arrives with `host-android` in phase 6.
/// On a machine where you do use it, the variable for a secret is
/// [`Self::DEFAULT_PREFIX`] (or the prefix given to [`Self::new`]) followed
/// by the secret name with ASCII lowercase letters uppercased and `-` and
/// `.` replaced by `_`. Under the default prefix, `api-key` resolves to
/// `AISHOP_SECRET_API_KEY`.
#[derive(Debug, Clone)]
pub struct EnvSecrets {
    prefix: String,
}

impl EnvSecrets {
    /// Variable prefix used by [`Self::with_default_prefix`].
    pub const DEFAULT_PREFIX: &str = "AISHOP_SECRET_";

    /// Read variables under `prefix`.
    pub fn new(prefix: impl Into<String>) -> Self {
        Self {
            prefix: prefix.into(),
        }
    }

    /// Read variables under [`Self::DEFAULT_PREFIX`].
    pub fn with_default_prefix() -> Self {
        Self::new(Self::DEFAULT_PREFIX)
    }

    /// Map a secret name to its variable name: uppercase ASCII lowercase
    /// letters, turn `-` and `.` into `_`, leave everything else alone.
    fn variable(&self, name: &str) -> String {
        let mut variable = String::with_capacity(self.prefix.len() + name.len());
        variable.push_str(&self.prefix);
        for character in name.chars() {
            match character {
                '-' | '.' => variable.push('_'),
                'a'..='z' => variable.push(character.to_ascii_uppercase()),
                other => variable.push(other),
            }
        }
        variable
    }
}

impl Secrets for EnvSecrets {
    fn get(&self, name: &str) -> Result<Option<Secret>, SecretError> {
        let variable = self.variable(name);
        match std::env::var(&variable) {
            Ok(value) => Ok(Some(Secret::new(value.into_bytes()))),
            Err(VarError::NotPresent) => Ok(None),
            // The value is dropped unread: only the variable name goes into
            // the error, so non-UTF-8 bytes can never reach a log line.
            Err(VarError::NotUnicode(_)) => Err(SecretError::Backend {
                label: "env",
                message: format!("variable `{variable}` is not valid UTF-8"),
            }),
        }
    }

    fn source(&self) -> &'static str {
        "env"
    }
}
