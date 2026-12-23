use std::collections::{BTreeMap, BTreeSet};

use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};

use crate::{Capability, KernelError, PluginId};

/// Static description of a plugin: who it is, what it provides, what it needs
/// and what it is allowed to touch.
///
/// `provides` maps a service name to the concrete version this plugin will
/// register. `requires` maps a service name to the accepted version range. The
/// host parses this from TOML; the kernel itself never reads a file.
///
/// The last two fields are optional, so manifests written before they existed
/// still parse (they default to "nothing"):
///
/// * `host_min` is the oldest kernel/host version that may run the plugin.
/// * `signature` is a detached signature over [`Manifest::canonical_bytes`].
///   The kernel only carries it; verifying it (ed25519, base64) is the host's
///   job, so the kernel stays free of crypto dependencies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub id: PluginId,
    pub name: String,
    pub version: Version,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub provides: BTreeMap<String, Version>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub requires: BTreeMap<String, VersionReq>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub capabilities: BTreeSet<Capability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<Signature>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_min: Option<Version>,
}

/// A detached signature over [`Manifest::canonical_bytes`].
///
/// `public_key` and `signature` are standard, padded base64 strings: a 32-byte
/// ed25519 public key and a 64-byte ed25519 signature. The kernel only stores
/// and serialises them; decoding and verification happen in the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    /// Signature scheme; `"ed25519"` is the only one understood today.
    pub algorithm: String,
    /// Base64 ed25519 public key (32 bytes).
    pub public_key: String,
    /// Base64 ed25519 signature (64 bytes).
    pub signature: String,
}

impl Manifest {
    /// Check that `host_version` is at least [`Manifest::host_min`], if the
    /// manifest declares one. A manifest without `host_min` always passes.
    pub fn check_host(&self, host_version: &Version) -> Result<(), KernelError> {
        let Some(required) = &self.host_min else {
            return Ok(());
        };
        if host_version < required {
            return Err(KernelError::HostTooOld {
                host: host_version.to_string(),
                required: required.to_string(),
            });
        }
        Ok(())
    }

    /// Deterministic bytes covered by [`Manifest::signature`]: the exact input
    /// a signer signs and a verifier checks.
    ///
    /// The format is one compact UTF-8 JSON object (`serde_json`, no
    /// whitespace) with a fixed key set, every key always present and keys in
    /// lexicographic order:
    ///
    /// ```json
    /// {"capabilities":["log","http:shop.test"],"host_min":null,"id":"store-woo","name":"WooCommerce store","provides":{"store":"1.0.0"},"requires":{"storage":"^1"},"version":"0.1.0"}
    /// ```
    ///
    /// * `capabilities` is the capability set in its natural (sorted) order,
    ///   each capability as its manifest string (`log`, `kv`,
    ///   `http:a.test,b.test`, `fs:/data`, `secrets`, `process`). The order is
    ///   the `Capability` enum order: `log`, `kv`, `http:*`, `fs:*`, `secrets`,
    ///   `process`.
    /// * `host_min` is the minimum host version as a string, or `null` when the
    ///   manifest does not declare one.
    /// * `id`, `name` and `version` are strings; `provides` maps a service name
    ///   to the exact version the plugin registers; `requires` maps a service
    ///   name to a version requirement (`^1`, `>=1.2, <2`, ...).
    /// * Empty maps and sets serialise as `{}` and `[]`.
    /// * `signature` is deliberately **not** part of the bytes: a manifest and
    ///   the same manifest with any signature produce identical bytes.
    ///
    /// `BTreeMap`/`BTreeSet` fields are already ordered, and the object is
    /// built with its keys inserted in sorted order, so the output does not
    /// depend on TOML field order or on `serde_json`'s map implementation.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut object = serde_json::Map::new();
        object.insert(
            "capabilities".to_owned(),
            serde_json::Value::Array(
                self.capabilities
                    .iter()
                    .map(|capability| serde_json::Value::String(capability.to_string()))
                    .collect(),
            ),
        );
        object.insert(
            "host_min".to_owned(),
            match &self.host_min {
                Some(version) => serde_json::Value::String(version.to_string()),
                None => serde_json::Value::Null,
            },
        );
        object.insert(
            "id".to_owned(),
            serde_json::Value::String(self.id.to_string()),
        );
        object.insert(
            "name".to_owned(),
            serde_json::Value::String(self.name.clone()),
        );
        object.insert(
            "provides".to_owned(),
            serde_json::to_value(&self.provides)
                .expect("BTreeMap<String, Version> always serialises to JSON"),
        );
        object.insert(
            "requires".to_owned(),
            serde_json::to_value(&self.requires)
                .expect("BTreeMap<String, VersionReq> always serialises to JSON"),
        );
        object.insert(
            "version".to_owned(),
            serde_json::Value::String(self.version.to_string()),
        );
        serde_json::to_vec(&serde_json::Value::Object(object))
            .expect("a JSON object always serialises")
    }
}
