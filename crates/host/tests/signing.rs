//! Integration tests for signed manifests: ed25519 verification and the trust
//! store.
//!
//! Keys are generated in memory, manifests are signed in the test and written
//! to temporary directories as real TOML, then read back exactly like the host
//! reads them. No mocks, no network.

use std::collections::{BTreeMap, BTreeSet};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use host::{
    HostError,
    signing::{parse_verifying_key, verify_manifest},
    trust::TrustStore,
};
use kernel::{Capability, Manifest, PluginId, Signature};
use semver::{Version, VersionReq};
use tempfile::tempdir;

/// A deterministic signing key: byte `seed` repeated 32 times. ed25519 keys
/// are just 32-byte seeds, so this needs no RNG.
fn signing_key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn verifying_key(seed: u8) -> VerifyingKey {
    signing_key(seed).verifying_key()
}

fn manifest() -> Manifest {
    Manifest {
        id: PluginId::new("store-woo").unwrap(),
        name: "WooCommerce store".into(),
        version: Version::parse("0.1.0").unwrap(),
        provides: [("store".to_owned(), Version::parse("1.0.0").unwrap())].into(),
        requires: [("storage".to_owned(), VersionReq::parse("^1").unwrap())].into(),
        capabilities: [Capability::Log, Capability::Http(vec!["shop.test".into()])]
            .into_iter()
            .collect(),
        signature: None,
        host_min: None,
        sidecar: None,
    }
}

/// Sign the manifest's canonical bytes and store the signature in it.
fn signed(mut manifest: Manifest, key: &SigningKey) -> Manifest {
    let signature = key.sign(&manifest.canonical_bytes());
    manifest.signature = Some(Signature {
        algorithm: "ed25519".into(),
        public_key: STANDARD.encode(key.verifying_key().to_bytes()),
        signature: STANDARD.encode(signature.to_bytes()),
    });
    manifest
}

// 1. A manifest signed by a trusted key verifies.
#[test]
fn signed_manifest_with_trusted_key_verifies() {
    let key = signing_key(1);
    let manifest = signed(manifest(), &key);
    assert!(verify_manifest(&manifest, &[verifying_key(1)]).is_ok());
}

// 2. Changing any covered field after signing breaks verification.
#[test]
fn tampering_with_a_field_breaks_verification() {
    let key = signing_key(2);
    let trusted = [verifying_key(2)];

    let mut changed_version = signed(manifest(), &key);
    changed_version.version = Version::parse("0.1.1").unwrap();
    assert!(matches!(
        verify_manifest(&changed_version, &trusted),
        Err(HostError::BadSignature { .. })
    ));

    let mut added_capability = signed(manifest(), &key);
    added_capability.capabilities.insert(Capability::Kv);
    assert!(matches!(
        verify_manifest(&added_capability, &trusted),
        Err(HostError::BadSignature { .. })
    ));

    let mut changed_host_min = signed(manifest(), &key);
    changed_host_min.host_min = Some(Version::parse("9.9.9").unwrap());
    assert!(matches!(
        verify_manifest(&changed_host_min, &trusted),
        Err(HostError::BadSignature { .. })
    ));

    // Changing the signature itself also fails.
    let mut changed_signature = signed(manifest(), &key);
    let other = signing_key(3).sign(&changed_signature.canonical_bytes());
    changed_signature.signature.as_mut().unwrap().signature = STANDARD.encode(other.to_bytes());
    assert!(matches!(
        verify_manifest(&changed_signature, &trusted),
        Err(HostError::BadSignature { .. })
    ));
}

// 3. A well-formed signature from a key the caller does not trust is refused
//    even though the signature itself is valid.
#[test]
fn unknown_key_is_refused() {
    let manifest = signed(manifest(), &signing_key(4));
    match verify_manifest(&manifest, &[verifying_key(5)]) {
        Err(HostError::UnknownKey { plugin, .. }) => assert_eq!(plugin, "store-woo"),
        other => panic!("expected UnknownKey, got {other:?}"),
    }
    // With no trusted key at all, nothing verifies.
    assert!(matches!(
        verify_manifest(&manifest, &[]),
        Err(HostError::UnknownKey { .. })
    ));
}

// 4. Fail closed: an unsigned manifest is refused whenever verification is
//    requested, whatever the trusted keys are.
#[test]
fn unsigned_manifest_is_refused() {
    let manifest = manifest();
    assert!(manifest.signature.is_none());
    assert!(matches!(
        verify_manifest(&manifest, &[verifying_key(6)]),
        Err(HostError::Unsigned { .. })
    ));
    assert!(matches!(
        verify_manifest(&manifest, &[]),
        Err(HostError::Unsigned { .. })
    ));
}

// 5. Only ed25519 is understood.
#[test]
fn unsupported_algorithm_is_refused() {
    let key = signing_key(7);
    let mut manifest = signed(manifest(), &key);
    manifest.signature.as_mut().unwrap().algorithm = "rsa".into();
    assert!(matches!(
        verify_manifest(&manifest, &[verifying_key(7)]),
        Err(HostError::UnsupportedAlgorithm { algorithm, .. }) if algorithm == "rsa"
    ));
}

// 6. host_min is compared with the running host version before anything else.
#[test]
fn host_min_too_new_is_refused() {
    let mut manifest = manifest();
    manifest.host_min = Some(Version::parse("99.0.0").unwrap());
    assert!(matches!(
        manifest.check_host(&Version::parse("0.1.0").unwrap()),
        Err(kernel::KernelError::HostTooOld { .. })
    ));
    assert_eq!(
        manifest.check_host(&Version::parse("99.0.0").unwrap()),
        Ok(())
    );
}

// 7. A signed manifest survives a real TOML round trip through a file, and the
//    parsed manifest still verifies: canonical bytes do not depend on TOML
//    field order or formatting.
#[test]
fn signature_survives_toml_round_trip() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("plugin.toml");
    let original = signed(manifest(), &signing_key(8));
    std::fs::write(&path, toml::to_string(&original).unwrap()).unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    let parsed: Manifest = toml::from_str(&text).unwrap();
    assert_eq!(parsed, original);
    assert_eq!(parsed.canonical_bytes(), original.canonical_bytes());
    assert!(verify_manifest(&parsed, &[verifying_key(8)]).is_ok());

    // Reordered TOML parses to the same manifest and the same bytes.
    let reordered = format!(
        "name = \"WooCommerce store\"\nversion = \"0.1.0\"\nid = \"store-woo\"\n\n{}\n",
        text.lines()
            .filter(|line| !line.starts_with("name =")
                && !line.starts_with("version =")
                && !line.starts_with("id ="))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let reparsed: Manifest = toml::from_str(&reordered).unwrap();
    assert_eq!(reparsed.canonical_bytes(), original.canonical_bytes());
    assert!(verify_manifest(&reparsed, &[verifying_key(8)]).is_ok());
}

// 8. TrustStore reads real TOML and JSON files, de-duplicates keys and knows
//    which keys it trusts.
#[test]
fn trust_store_loads_toml_and_json() {
    let directory = tempdir().unwrap();
    let key_a = STANDARD.encode(verifying_key(9).to_bytes());
    let key_b = STANDARD.encode(verifying_key(10).to_bytes());

    let toml_path = directory.path().join("trusted-keys.toml");
    std::fs::write(
        &toml_path,
        format!("keys = [\"{key_a}\", \"{key_b}\", \"{key_a}\"]\n"),
    )
    .unwrap();
    let store = TrustStore::load(&toml_path).unwrap();
    assert_eq!(store.keys().len(), 2, "duplicates are dropped");
    assert!(store.is_trusted(&verifying_key(9)));
    assert!(store.is_trusted(&verifying_key(10)));
    assert!(!store.is_trusted(&verifying_key(11)));

    let json_path = directory.path().join("trusted-keys.json");
    std::fs::write(&json_path, format!("{{\"keys\": [\"{key_b}\"]}}")).unwrap();
    let store = TrustStore::load(&json_path).unwrap();
    assert_eq!(store.keys(), &[verifying_key(10)]);

    // add extends the store, idempotently.
    let mut store = store;
    store.add(verifying_key(11));
    store.add(verifying_key(11));
    assert_eq!(store.keys().len(), 2);
    assert!(store.is_trusted(&verifying_key(11)));

    // A store can be used directly for verification.
    let manifest = signed(manifest(), &signing_key(10));
    assert!(verify_manifest(&manifest, store.keys()).is_ok());
}

// 9. Malformed keys and trust files are errors, not silent skips.
#[test]
fn malformed_keys_are_rejected() {
    let directory = tempdir().unwrap();

    assert!(matches!(
        parse_verifying_key("not base64!"),
        Err(HostError::Base64 { .. })
    ));
    // Valid base64, wrong length.
    assert!(matches!(
        parse_verifying_key(&STANDARD.encode([0u8; 16])),
        Err(HostError::InvalidKey { .. })
    ));

    let path = directory.path().join("trusted-keys.toml");
    std::fs::write(&path, "keys = [\"not base64!\"]\n").unwrap();
    assert!(matches!(
        TrustStore::load(&path),
        Err(HostError::Base64 { .. })
    ));

    std::fs::write(&path, "not = \"a trust store\"\n").unwrap();
    assert!(matches!(
        TrustStore::load(&path),
        Err(HostError::TrustStore { .. })
    ));

    assert!(matches!(
        TrustStore::load(&directory.path().join("missing.toml")),
        Err(HostError::TrustStoreIo { .. })
    ));

    // A signature that is not 64 bytes of base64 is an error too.
    let key = signing_key(12);
    let mut manifest = signed(manifest(), &key);
    manifest.signature.as_mut().unwrap().signature = STANDARD.encode([0u8; 10]);
    assert!(matches!(
        verify_manifest(&manifest, &[verifying_key(12)]),
        Err(HostError::InvalidSignature { .. })
    ));
}

// 10. The exact documented canonical form for a full manifest, so a change to
//     the format cannot slip through unnoticed.
#[test]
fn canonical_form_is_the_documented_json() {
    let manifest = Manifest {
        id: PluginId::new("agent").unwrap(),
        name: "Agent loop".into(),
        version: Version::parse("0.1.0").unwrap(),
        provides: BTreeMap::new(),
        requires: BTreeMap::new(),
        capabilities: BTreeSet::new(),
        signature: None,
        host_min: Some(Version::parse("0.2.0").unwrap()),
        sidecar: None,
    };
    assert_eq!(
        String::from_utf8(manifest.canonical_bytes()).unwrap(),
        r#"{"capabilities":[],"host_min":"0.2.0","id":"agent","name":"Agent loop","provides":{},"requires":{},"sidecar":null,"version":"0.1.0"}"#,
    );
}
