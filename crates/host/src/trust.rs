//! Trusted signing keys for plugin manifests.
//!
//! A [`TrustStore`] is a small list of ed25519 public keys the operator has
//! decided to trust. It is loaded from a file given on the command line
//! (`--trusted-keys`), so the policy lives outside the binary.
//!
//! The file is either TOML or JSON (chosen by the `.toml` extension; anything
//! else is parsed as JSON), with one field:
//!
//! ```toml
//! # trusted-keys.toml
//! keys = ["<base64 public key>", "<another base64 public key>"]
//! ```
//!
//! ```json
//! { "keys": ["<base64 public key>"] }
//! ```
//!
//! Keys are standard padded base64 of 32 bytes, the same encoding a manifest
//! uses in `[signature] public_key`.

use std::path::Path;

use ed25519_dalek::VerifyingKey;
use serde::Deserialize;

use crate::{HostError, signing::parse_verifying_key};

/// On-disk shape shared by the TOML and JSON formats.
#[derive(Debug, Deserialize)]
struct TrustFile {
    keys: Vec<String>,
}

/// The public keys the operator trusts, in file order, without duplicates.
#[derive(Debug, Clone, Default)]
pub struct TrustStore {
    keys: Vec<VerifyingKey>,
}

impl TrustStore {
    /// Read a trust store from `path`.
    ///
    /// `.toml` files are parsed as TOML, everything else as JSON. Each key is
    /// base64 decoded and validated as an ed25519 public key; one bad key
    /// fails the whole load rather than being silently skipped.
    pub fn load(path: &Path) -> Result<Self, HostError> {
        let text = std::fs::read_to_string(path).map_err(|source| HostError::TrustStoreIo {
            path: path.to_path_buf(),
            source,
        })?;
        let parsed = if path
            .extension()
            .is_some_and(|extension| extension == "toml")
        {
            toml::from_str(&text).map_err(|error| error.to_string())
        } else {
            serde_json::from_str(&text).map_err(|error| error.to_string())
        };
        let file: TrustFile = parsed.map_err(|message| HostError::TrustStore {
            path: path.to_path_buf(),
            message,
        })?;
        file.keys
            .iter()
            .map(|key| parse_verifying_key(key))
            .collect::<Result<Vec<_>, _>>()
            .map(Self::from_keys)
    }

    /// A store from already-parsed keys, keeping the first copy of each.
    pub fn from_keys(keys: impl IntoIterator<Item = VerifyingKey>) -> Self {
        let mut store = Self::default();
        for key in keys {
            store.add(key);
        }
        store
    }

    /// Whether `key` was trusted.
    pub fn is_trusted(&self, key: &VerifyingKey) -> bool {
        self.keys.contains(key)
    }

    /// Trust `key` as well. Adding an already trusted key is a no-op.
    pub fn add(&mut self, key: VerifyingKey) {
        if !self.is_trusted(&key) {
            self.keys.push(key);
        }
    }

    /// The trusted keys, ready for [`crate::signing::verify_manifest`].
    pub fn keys(&self) -> &[VerifyingKey] {
        &self.keys
    }
}
