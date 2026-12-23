//! Manifest signature verification.
//!
//! The kernel produces the deterministic bytes ([`Manifest::canonical_bytes`])
//! and carries the signature; this module checks them with ed25519. Keys and
//! signatures in a manifest are standard base64, exactly like
//! `[signature] public_key = "..."` in `plugin.toml`.
//!
//! Verification is fail-closed: a manifest without a signature, with an
//! unknown algorithm, with a key the caller does not trust, or with a
//! signature that does not match the bytes is an error.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature as Ed25519Signature, VerifyingKey};
use kernel::Manifest;

use crate::HostError;

/// Signature algorithm this host understands.
pub const ED25519: &str = "ed25519";

/// Decode a base64 ed25519 public key.
///
/// The input must be a standard, padded base64 string of exactly 32 bytes.
pub fn parse_verifying_key(encoded: &str) -> Result<VerifyingKey, HostError> {
    let bytes = STANDARD
        .decode(encoded.trim())
        .map_err(|source| HostError::Base64 {
            field: "public key",
            source,
        })?;
    let bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|bytes: Vec<u8>| HostError::InvalidKey {
            field: "public key",
            message: format!("expected 32 bytes, got {}", bytes.len()),
        })?;
    VerifyingKey::from_bytes(&bytes).map_err(|error| HostError::InvalidKey {
        field: "public key",
        message: error.to_string(),
    })
}

/// Check that `manifest` is signed by one of `trusted_keys` over its
/// [`Manifest::canonical_bytes`].
///
/// Errors, in the order they are checked:
/// * [`HostError::Unsigned`] - the manifest has no signature;
/// * [`HostError::UnsupportedAlgorithm`] - not `ed25519`;
/// * [`HostError::Base64`] / [`HostError::InvalidKey`] - a malformed key;
/// * [`HostError::UnknownKey`] - the signing key is not trusted;
/// * [`HostError::BadSignature`] - the signature does not match the bytes.
pub fn verify_manifest(
    manifest: &Manifest,
    trusted_keys: &[VerifyingKey],
) -> Result<(), HostError> {
    let plugin = manifest.id.to_string();
    let signature = manifest
        .signature
        .as_ref()
        .ok_or_else(|| HostError::Unsigned {
            plugin: plugin.clone(),
        })?;
    if signature.algorithm != ED25519 {
        return Err(HostError::UnsupportedAlgorithm {
            plugin,
            algorithm: signature.algorithm.clone(),
        });
    }
    let key = parse_verifying_key(&signature.public_key)?;
    if !trusted_keys.contains(&key) {
        return Err(HostError::UnknownKey {
            plugin,
            public_key: signature.public_key.clone(),
        });
    }
    let bytes = STANDARD
        .decode(signature.signature.trim())
        .map_err(|source| HostError::Base64 {
            field: "signature",
            source,
        })?;
    let signature_bytes: [u8; 64] =
        bytes
            .try_into()
            .map_err(|bytes: Vec<u8>| HostError::InvalidSignature {
                message: format!("expected 64 bytes, got {}", bytes.len()),
            })?;
    let signature = Ed25519Signature::from_bytes(&signature_bytes);
    key.verify_strict(&manifest.canonical_bytes(), &signature)
        .map_err(|_| HostError::BadSignature { plugin })
}
