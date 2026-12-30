//! Native store for the updatable brain (`core.wasm`), with A/B slots.
//!
//! Layout under `<filesDir>/core/`:
//!
//! ```text
//! core/
//!   current/     core.toml + core.wasm   active, last known-good
//!   previous/    core.toml + core.wasm   rollback target
//!   candidate/   core.toml + core.wasm   verified, staged, not yet booted
//!   failed/      <version>-<sha>/…       quarantined broken slots, never booted
//!   version      monotonic activation counter
//!   prev_ver     counter of `previous/`
//!   state.json   last activation/failure diagnostics
//! ```
//!
//! The store only moves verified files around: [`stage_candidate`] extracts
//! and validates a `core.zip` into `candidate/`, [`activate_candidate`] swaps
//! it into `current/`, and [`rollback`] /
//! [`promote_previous_after_failure`] restore `previous/` after a failed boot.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::HOST_VERSION;

/// The package id every core manifest must carry.
pub const CORE_PACKAGE_ID: &str = "core";
/// The core ABI implemented by this host.
pub const CORE_ABI_VERSION: u32 = 1;

/// Subdirectory holding the live core (`core.toml` + `core.wasm`).
pub const CURRENT: &str = "current";
/// Subdirectory holding a verified core waiting to be activated.
pub const CANDIDATE: &str = "candidate";
/// Subdirectory holding the rollback target.
pub const PREVIOUS: &str = "previous";
/// Subdirectory holding quarantined broken cores.
pub const FAILED: &str = "failed";

/// Files a valid core slot must carry.
pub const REQUIRED_FILES: &[&str] = &["core.toml", "core.wasm"];

const VERSION_FILE: &str = "version";
const PREVIOUS_VERSION_FILE: &str = "prev_ver";
const STATE_FILE: &str = "state.json";
const REASON_FILE: &str = "reason.txt";
const MAX_CORE_BYTES: usize = 64 * 1024 * 1024;

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A refused or failed core-store operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreError {
    /// The request, archive or manifest was invalid.
    Invalid(String),
    /// The referenced core slot or file does not exist.
    NotFound(String),
    /// The filesystem operation failed.
    Io(String),
}

impl CoreError {
    fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound(message.into())
    }

    fn io(message: impl Into<String>) -> Self {
        Self::Io(message.into())
    }
}

impl std::fmt::Display for CoreError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) | Self::NotFound(message) | Self::Io(message) => {
                formatter.write_str(message)
            }
        }
    }
}

impl std::error::Error for CoreError {}

/// The parsed and validated `core.toml` of one core package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreManifest {
    /// Package id; always [`CORE_PACKAGE_ID`].
    pub id: String,
    /// Human-readable name.
    pub name: String,
    /// Semver package version.
    pub version: String,
    /// Core ABI version; must be [`CORE_ABI_VERSION`].
    pub abi: u32,
    /// Minimum host semver.
    pub host_min: String,
}

#[derive(Deserialize)]
struct RawManifest {
    id: String,
    name: String,
    version: String,
    abi: u32,
    host_min: String,
}

impl CoreManifest {
    /// Parse and validate a `core.toml` document.
    pub fn parse(text: &str) -> Result<Self, CoreError> {
        let raw: RawManifest = toml::from_str(text)
            .map_err(|error| CoreError::invalid(format!("core.toml: {error}")))?;
        if raw.id != CORE_PACKAGE_ID {
            return Err(CoreError::invalid(format!(
                "core.toml: id must be `{CORE_PACKAGE_ID}` (got `{}`)",
                raw.id
            )));
        }
        if raw.name.trim().is_empty() {
            return Err(CoreError::invalid("core.toml: name must not be empty"));
        }
        semver::Version::parse(&raw.version).map_err(|error| {
            CoreError::invalid(format!(
                "core.toml: invalid version `{}`: {error}",
                raw.version
            ))
        })?;
        if raw.abi != CORE_ABI_VERSION {
            return Err(CoreError::invalid(format!(
                "core.toml: unsupported ABI {} (expected {CORE_ABI_VERSION})",
                raw.abi
            )));
        }
        semver::Version::parse(&raw.host_min).map_err(|error| {
            CoreError::invalid(format!(
                "core.toml: invalid host_min `{}`: {error}",
                raw.host_min
            ))
        })?;
        Ok(Self {
            id: raw.id,
            name: raw.name,
            version: raw.version,
            abi: raw.abi,
            host_min: raw.host_min,
        })
    }

    /// Read a manifest from `dir/core.toml`.
    pub fn read_from(dir: &Path) -> Result<Self, CoreError> {
        let path = dir.join("core.toml");
        let text = fs::read_to_string(&path)
            .map_err(|_| CoreError::not_found(format!("`{}` not found", path.display())))?;
        Self::parse(&text)
    }

    /// Refuse a core that requires a newer host than `host_version`.
    pub fn check_host(&self, host_version: &str) -> Result<(), CoreError> {
        let host = semver::Version::parse(host_version).map_err(|error| {
            CoreError::invalid(format!("host version `{host_version}`: {error}"))
        })?;
        let min = semver::Version::parse(&self.host_min).map_err(|error| {
            CoreError::invalid(format!(
                "core.toml: invalid host_min `{}`: {error}",
                self.host_min
            ))
        })?;
        if host < min {
            return Err(CoreError::invalid(format!(
                "core {} requires host >= {} (host is {host_version})",
                self.version, self.host_min
            )));
        }
        Ok(())
    }

    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "version": self.version,
            "abi": self.abi,
            "host_min": self.host_min,
        })
    }
}

/// The state of the core store, as reported by `GET /core/status`.
pub fn status(root: &Path) -> Value {
    let version = read_counter(root, VERSION_FILE).unwrap_or(0);
    let previous_version = read_counter(root, PREVIOUS_VERSION_FILE).ok();
    let current = root.join(CURRENT);
    let previous = root.join(PREVIOUS);
    let candidate = root.join(CANDIDATE);
    let failed = root.join(FAILED);
    let current_manifest = manifest_of(&current);
    let candidate_manifest = manifest_of(&candidate);
    let failed_slots = list_dir_names(&failed);
    json!({
        "state": if required_present(&current) { "ready" } else { "missing" },
        "version": version,
        "previous_version": previous_version,
        "has_current": required_present(&current),
        "has_previous": required_present(&previous),
        "has_candidate": required_present(&candidate),
        "has_failed": !failed_slots.is_empty(),
        "current": current_manifest,
        "candidate": candidate_manifest,
        "failed": failed_slots,
        "files": list_dir_relative(&current),
    })
}

/// Extract and validate `archive_bytes` (a `core.zip`) into `candidate/`.
///
/// The archive must hold exactly `core.toml` and `core.wasm` at its root; the
/// manifest must be a valid core manifest compatible with `host_version`, and
/// the module must start with the WebAssembly magic. An older candidate is
/// replaced.
pub fn stage_candidate(
    root: &Path,
    archive_bytes: &[u8],
    host_version: &str,
) -> Result<CoreManifest, CoreError> {
    if archive_bytes.len() > MAX_CORE_BYTES {
        return Err(CoreError::invalid(format!(
            "core archive is {} bytes (limit {MAX_CORE_BYTES})",
            archive_bytes.len()
        )));
    }
    fs::create_dir_all(root)
        .map_err(|error| CoreError::io(format!("creating `{}`: {error}", root.display())))?;
    let staging = root.join(format!(
        ".core-stage-{}-{}",
        std::process::id(),
        STAGING_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&staging)
        .map_err(|error| CoreError::io(format!("creating `{}`: {error}", staging.display())))?;
    let _guard = Staging(staging.clone());

    crate::installer::extract_zip(archive_bytes, &staging)
        .map_err(|error| CoreError::invalid(format!("core archive: {error}")))?;

    let mut names = Vec::new();
    let entries = fs::read_dir(&staging)
        .map_err(|error| CoreError::io(format!("reading `{}`: {error}", staging.display())))?;
    for entry in entries {
        let entry = entry.map_err(|error| CoreError::io(error.to_string()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let meta =
            fs::symlink_metadata(entry.path()).map_err(|error| CoreError::io(error.to_string()))?;
        if !meta.file_type().is_file() {
            return Err(CoreError::invalid(format!(
                "core archive entry `{name}` is not a regular file"
            )));
        }
        names.push(name);
    }
    names.sort();
    let mut expected: Vec<String> = REQUIRED_FILES.iter().map(|name| name.to_string()).collect();
    expected.sort();
    if names != expected {
        return Err(CoreError::invalid(format!(
            "core archive must contain exactly `core.toml` and `core.wasm` at the root (got: {})",
            names.join(", ")
        )));
    }

    let manifest_text = fs::read_to_string(staging.join("core.toml"))
        .map_err(|error| CoreError::io(format!("reading staged core.toml: {error}")))?;
    let manifest = CoreManifest::parse(&manifest_text)?;
    manifest.check_host(host_version)?;
    let wasm = fs::read(staging.join("core.wasm"))
        .map_err(|error| CoreError::io(format!("reading staged core.wasm: {error}")))?;
    check_wasm(&wasm)?;

    let candidate = root.join(CANDIDATE);
    remove_path(&candidate)?;
    fs::rename(&staging, &candidate).map_err(|error| {
        CoreError::io(format!(
            "moving the staged core into `{}`: {error}",
            candidate.display()
        ))
    })?;
    write_state(
        root,
        json!({
            "event": "staged",
            "version": manifest.version,
            "sha256": crate::installer::hash_bytes(archive_bytes).to_hex(),
        }),
    )?;
    Ok(manifest)
}

/// Validate `candidate/` and activate it: `current → previous`,
/// `candidate → current`, bump `version`.
pub fn activate_candidate(root: &Path) -> Result<Value, CoreError> {
    let candidate = root.join(CANDIDATE);
    let manifest = validate_slot(&candidate, HOST_VERSION)?;
    let current = root.join(CURRENT);
    let previous = root.join(PREVIOUS);
    let old_version = read_counter(root, VERSION_FILE).unwrap_or(0);

    remove_path(&previous)?;
    let had_current = current.is_dir();
    if had_current {
        fs::rename(&current, &previous).map_err(|error| {
            CoreError::io(format!(
                "moving the current core to `{}`: {error}",
                previous.display()
            ))
        })?;
    }
    if let Err(error) = fs::rename(&candidate, &current) {
        if had_current {
            let _ = fs::rename(&previous, &current);
        }
        return Err(CoreError::io(format!(
            "installing the candidate core into `{}`: {error}",
            current.display()
        )));
    }
    if had_current {
        write_counter(root, PREVIOUS_VERSION_FILE, old_version)?;
    } else {
        remove_file_if_present(&root.join(PREVIOUS_VERSION_FILE))?;
    }
    bump_counter(root, VERSION_FILE)?;
    write_state(
        root,
        json!({
            "event": "activated",
            "version": manifest.version,
            "replaced_version": if had_current { Some(old_version) } else { None },
        }),
    )?;
    Ok(json!({
        "ok": true,
        "manifest": manifest.to_json(),
        "status": status(root),
    }))
}

/// Move a broken `current/` to `failed/<version>-<sha>/` and restore
/// `previous/` as `current/`. Fails when there is no valid `previous/`; the
/// current slot is left untouched in that case.
pub fn promote_previous_after_failure(root: &Path, reason: &str) -> Result<Value, CoreError> {
    let previous = root.join(PREVIOUS);
    let manifest = validate_slot(&previous, HOST_VERSION)
        .map_err(|_| CoreError::not_found("no previous core to restore"))?;

    let failed_slot = quarantine_slot(root, CURRENT, reason)?;
    let replaced_counter = read_counter(root, PREVIOUS_VERSION_FILE).ok();
    let current = root.join(CURRENT);
    fs::rename(&previous, &current).map_err(|error| {
        CoreError::io(format!(
            "restoring the previous core into `{}`: {error}",
            current.display()
        ))
    })?;
    remove_file_if_present(&root.join(PREVIOUS_VERSION_FILE))?;
    bump_counter(root, VERSION_FILE)?;
    write_state(
        root,
        json!({
            "event": "rolled_back",
            "version": manifest.version,
            "reason": reason,
            "failed": failed_slot,
            "previous_version": replaced_counter,
        }),
    )?;
    Ok(json!({
        "ok": true,
        "manifest": manifest.to_json(),
        "failed": failed_slot,
        "status": status(root),
    }))
}

/// Agent-requested rollback: same swap as a failed boot, with a fixed reason.
pub fn rollback(root: &Path) -> Result<Value, CoreError> {
    promote_previous_after_failure(root, "rollback requested")
}

/// Move the live `current/` into `failed/` (never auto-booted) and bump the
/// activation counter.
pub fn quarantine_current(root: &Path, reason: &str) -> Result<Value, CoreError> {
    let slot = quarantine_slot(root, CURRENT, reason)?
        .ok_or_else(|| CoreError::not_found("no current core to quarantine"))?;
    bump_counter(root, VERSION_FILE)?;
    write_state(
        root,
        json!({
            "event": "quarantined",
            "failed": slot,
            "reason": reason,
        }),
    )?;
    Ok(json!({
        "ok": true,
        "failed": slot,
        "status": status(root),
    }))
}

/// Validate that `dir` holds a bootable core for `host_version`.
pub fn validate_slot(dir: &Path, host_version: &str) -> Result<CoreManifest, CoreError> {
    for required in REQUIRED_FILES {
        if !dir.join(required).is_file() {
            return Err(CoreError::invalid(format!(
                "`{}` is missing `{required}`",
                dir.display()
            )));
        }
    }
    let manifest = CoreManifest::read_from(dir)?;
    manifest.check_host(host_version)?;
    let wasm = fs::read(dir.join("core.wasm"))
        .map_err(|error| CoreError::io(format!("reading core.wasm: {error}")))?;
    check_wasm(&wasm)?;
    Ok(manifest)
}

/// Read the live core (`current/core.wasm`) together with its manifest.
pub fn live_module(root: &Path) -> Result<(CoreManifest, Vec<u8>), CoreError> {
    let current = root.join(CURRENT);
    let manifest = validate_slot(&current, HOST_VERSION)?;
    let wasm = fs::read(current.join("core.wasm"))
        .map_err(|error| CoreError::io(format!("reading core.wasm: {error}")))?;
    Ok((manifest, wasm))
}

fn check_wasm(bytes: &[u8]) -> Result<(), CoreError> {
    if !bytes.starts_with(b"\0asm") {
        return Err(CoreError::invalid(
            "core.wasm is not a WebAssembly module (missing \\0asm magic)",
        ));
    }
    Ok(())
}

fn quarantine_slot(root: &Path, slot: &str, reason: &str) -> Result<Option<String>, CoreError> {
    let source = root.join(slot);
    if !source.exists() {
        return Ok(None);
    }
    let version = manifest_of(&source)
        .and_then(|value| value["version"].as_str().map(str::to_string))
        .unwrap_or_else(|| "unknown".to_string());
    let digest = fs::read(source.join("core.wasm"))
        .map(|bytes| crate::installer::hash_bytes(&bytes).to_hex())
        .unwrap_or_default();
    let short = &digest[..digest.len().min(12)];
    let failed = root.join(FAILED);
    fs::create_dir_all(&failed)
        .map_err(|error| CoreError::io(format!("creating `{}`: {error}", failed.display())))?;
    let base = if short.is_empty() {
        version
    } else {
        format!("{version}-{short}")
    };
    let mut target = failed.join(&base);
    let mut suffix = 1u32;
    while target.exists() {
        suffix += 1;
        target = failed.join(format!("{base}-{suffix}"));
    }
    fs::rename(&source, &target).map_err(|error| {
        CoreError::io(format!(
            "moving `{}` to `{}`: {error}",
            source.display(),
            target.display()
        ))
    })?;
    fs::write(target.join(REASON_FILE), format!("{reason}\n"))
        .map_err(|error| CoreError::io(format!("writing the failure reason: {error}")))?;
    Ok(target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned()))
}

fn manifest_of(dir: &Path) -> Option<Value> {
    CoreManifest::read_from(dir)
        .ok()
        .map(|manifest| manifest.to_json())
}

fn required_present(dir: &Path) -> bool {
    REQUIRED_FILES.iter().all(|name| dir.join(name).is_file())
}

fn list_dir_names(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn list_dir_relative(dir: &Path) -> Vec<String> {
    let mut files = Vec::new();
    if !dir.is_dir() {
        return files;
    }
    let _ = collect_files(dir, dir, &mut files);
    files.sort();
    files
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<String>) -> io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<io::Result<_>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_files(root, &path, out)?;
        } else if meta.is_file()
            && let Ok(relative) = path.strip_prefix(root)
        {
            out.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(())
}

fn read_counter(root: &Path, name: &str) -> Result<u64, CoreError> {
    let text = fs::read_to_string(root.join(name))
        .map_err(|error| CoreError::io(format!("reading `{name}`: {error}")))?;
    text.trim()
        .parse::<u64>()
        .map_err(|_| CoreError::io(format!("`{name}` is not an integer")))
}

fn write_counter(root: &Path, name: &str, value: u64) -> Result<(), CoreError> {
    fs::create_dir_all(root)
        .map_err(|error| CoreError::io(format!("creating `{}`: {error}", root.display())))?;
    let temporary = root.join(format!(".{name}.tmp"));
    fs::write(&temporary, format!("{value}\n"))
        .map_err(|error| CoreError::io(format!("writing `{name}`: {error}")))?;
    fs::rename(&temporary, root.join(name))
        .map_err(|error| CoreError::io(format!("committing `{name}`: {error}")))
}

fn bump_counter(root: &Path, name: &str) -> Result<u64, CoreError> {
    let next = read_counter(root, name).unwrap_or(0) + 1;
    write_counter(root, name, next)?;
    Ok(next)
}

fn write_state(root: &Path, mut value: Value) -> Result<(), CoreError> {
    if let Some(object) = value.as_object_mut() {
        let at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or(0);
        object.insert("at_ms".to_string(), json!(at_ms));
    }
    write_counter_like(root, STATE_FILE, &value.to_string())
}

fn write_counter_like(root: &Path, name: &str, content: &str) -> Result<(), CoreError> {
    fs::create_dir_all(root)
        .map_err(|error| CoreError::io(format!("creating `{}`: {error}", root.display())))?;
    let temporary = root.join(format!(".{name}.tmp"));
    fs::write(&temporary, format!("{content}\n"))
        .map_err(|error| CoreError::io(format!("writing `{name}`: {error}")))?;
    fs::rename(&temporary, root.join(name))
        .map_err(|error| CoreError::io(format!("committing `{name}`: {error}")))
}

fn remove_file_if_present(path: &Path) -> Result<(), CoreError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(CoreError::io(format!(
            "removing `{}`: {error}",
            path.display()
        ))),
    }
}

fn remove_path(path: &Path) -> Result<(), CoreError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path)
            .map_err(|error| CoreError::io(format!("removing `{}`: {error}", path.display()))),
        Ok(_) => fs::remove_file(path)
            .map_err(|error| CoreError::io(format!("removing `{}`: {error}", path.display()))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(CoreError::io(format!(
            "inspecting `{}`: {error}",
            path.display()
        ))),
    }
}

struct Staging(PathBuf);

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Validate an untrusted relative path: no root, no `..`, no backslash or NUL.
pub fn safe_relative(path: &str) -> Result<PathBuf, CoreError> {
    if path.is_empty() || path.len() > 1024 {
        return Err(CoreError::invalid("path is empty or too long"));
    }
    if path.contains('\\') || path.contains('\0') {
        return Err(CoreError::invalid("path contains a forbidden character"));
    }
    let mut out = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => {
                return Err(CoreError::invalid(
                    "path must be relative and must not contain `..`",
                ));
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Err(CoreError::invalid("path has no file name"));
    }
    Ok(out)
}

/// Resolve an existing file under `base`, refusing anything that escapes it
/// (including through symlinks).
pub fn resolve_read(base: &Path, relative: &Path) -> Result<PathBuf, CoreError> {
    let base_canon = fs::canonicalize(base)
        .map_err(|_| CoreError::not_found(format!("`{}` is not available", base.display())))?;
    let candidate = base_canon.join(relative);
    let file = fs::canonicalize(&candidate)
        .map_err(|_| CoreError::not_found(format!("`{}` does not exist", relative.display())))?;
    if !file.starts_with(&base_canon) || !file.is_file() {
        return Err(CoreError::not_found(format!(
            "`{}` is not a file in this directory",
            relative.display()
        )));
    }
    Ok(file)
}

/// Resolve a write target under `base`, creating missing parent directories.
/// Existing ancestors and the leaf itself must not be symlinks.
pub fn resolve_write(base: &Path, relative: &Path) -> Result<PathBuf, CoreError> {
    fs::create_dir_all(base)
        .map_err(|error| CoreError::io(format!("creating `{}`: {error}", base.display())))?;
    let base_canon = fs::canonicalize(base)
        .map_err(|error| CoreError::io(format!("resolving `{}`: {error}", base.display())))?;
    let mut probe = base_canon.join(relative);
    let leaf = probe.clone();
    // Walk up to the nearest existing ancestor (at worst `base_canon`).
    while probe != base_canon && !probe.exists() {
        let Some(parent) = probe.parent() else {
            break;
        };
        probe = parent.to_path_buf();
    }
    if probe != base_canon {
        let canon = fs::canonicalize(&probe).map_err(|error| {
            CoreError::io(format!("resolving `{}`: {error}", relative.display()))
        })?;
        if !canon.starts_with(&base_canon) {
            return Err(CoreError::invalid("path escapes the base directory"));
        }
        if let Ok(meta) = fs::symlink_metadata(&probe)
            && meta.file_type().is_symlink()
        {
            return Err(CoreError::invalid("path traverses a symlink"));
        }
    }
    if let Ok(meta) = fs::symlink_metadata(&leaf)
        && meta.file_type().is_symlink()
    {
        return Err(CoreError::invalid("path is a symlink"));
    }
    if let Some(parent) = leaf.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| CoreError::io(format!("creating `{}`: {error}", parent.display())))?;
    }
    Ok(leaf)
}

/// Append one line to the host log file `logs/host.log.jsonl`, ignoring
/// failures so logging can never break a request.
pub fn append_host_log(logs_dir: &Path, line: &str) {
    use std::io::Write as _;
    let _ = fs::create_dir_all(logs_dir);
    let path = logs_dir.join("host.log.jsonl");
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "{line}");
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write as _};

    use super::*;

    const CORE_TOML: &str = "id = \"core\"\nname = \"AI Shop Core\"\nversion = \"0.2.0\"\nabi = 1\nhost_min = \"0.1.0\"\n";
    const WASM: &[u8] = b"\0asm\x01\x00\x00\x00";

    fn core_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, content) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(content).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn valid_zip() -> Vec<u8> {
        core_zip(&[("core.toml", CORE_TOML.as_bytes()), ("core.wasm", WASM)])
    }

    fn temp_root() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("core");
        (temp, root)
    }

    fn install_current(root: &Path, version: &str) {
        let toml = CORE_TOML.replace("0.2.0", version);
        let current = root.join(CURRENT);
        fs::create_dir_all(&current).unwrap();
        fs::write(current.join("core.toml"), toml).unwrap();
        fs::write(current.join("core.wasm"), WASM).unwrap();
    }

    #[test]
    fn manifest_validates_id_abi_version_and_host_min() {
        let manifest = CoreManifest::parse(CORE_TOML).unwrap();
        assert_eq!(manifest.id, "core");
        assert_eq!(manifest.version, "0.2.0");
        assert_eq!(manifest.abi, 1);
        manifest.check_host("0.1.0").unwrap();
        manifest.check_host("0.2.0").unwrap();
        assert!(manifest.check_host("0.0.9").is_err());

        let bad_id = CORE_TOML.replace("id = \"core\"", "id = \"other\"");
        assert!(
            CoreManifest::parse(&bad_id)
                .unwrap_err()
                .to_string()
                .contains("id")
        );

        let bad_abi = CORE_TOML.replace("abi = 1", "abi = 2");
        assert!(
            CoreManifest::parse(&bad_abi)
                .unwrap_err()
                .to_string()
                .contains("ABI 2")
        );

        let bad_version = CORE_TOML.replace("version = \"0.2.0\"", "version = \"nope\"");
        assert!(
            CoreManifest::parse(&bad_version)
                .unwrap_err()
                .to_string()
                .contains("invalid version")
        );

        let newer_host = CORE_TOML.replace("host_min = \"0.1.0\"", "host_min = \"9.0.0\"");
        let manifest = CoreManifest::parse(&newer_host).unwrap();
        assert!(
            manifest
                .check_host("0.1.0")
                .unwrap_err()
                .to_string()
                .contains("requires host >= 9.0.0")
        );

        assert!(CoreManifest::parse("not toml = [").is_err());
        assert!(CoreManifest::parse("id = \"core\"\n").is_err());
    }

    #[test]
    fn stage_and_activate_swap_slots() {
        let (_temp, root) = temp_root();
        install_current(&root, "0.1.0");
        fs::write(root.join(VERSION_FILE), "1\n").unwrap();

        let manifest = stage_candidate(&root, &valid_zip(), "0.1.0").unwrap();
        assert_eq!(manifest.version, "0.2.0");
        assert!(root.join(CANDIDATE).join("core.toml").is_file());
        assert!(!root.join(CANDIDATE).join("core.wasm").is_empty());

        let value = activate_candidate(&root).unwrap();
        assert_eq!(value["ok"], json!(true));
        assert_eq!(value["manifest"]["version"], json!("0.2.0"));
        assert!(root.join(CURRENT).join("core.toml").is_file());
        assert!(!root.join(CANDIDATE).exists());
        assert_eq!(
            CoreManifest::read_from(&root.join(PREVIOUS))
                .unwrap()
                .version,
            "0.1.0"
        );
        assert_eq!(read_counter(&root, VERSION_FILE).unwrap(), 2);
        assert_eq!(read_counter(&root, PREVIOUS_VERSION_FILE).unwrap(), 1);

        let status = status(&root);
        assert_eq!(status["state"], json!("ready"));
        assert_eq!(status["version"], json!(2));
        assert_eq!(status["previous_version"], json!(1));
        assert_eq!(status["has_previous"], json!(true));
        assert_eq!(status["current"]["version"], json!("0.2.0"));
        let state: Value =
            serde_json::from_str(&fs::read_to_string(root.join(STATE_FILE)).unwrap()).unwrap();
        assert_eq!(state["event"], json!("activated"));
    }

    #[test]
    fn first_activation_has_no_previous() {
        let (_temp, root) = temp_root();
        stage_candidate(&root, &valid_zip(), "0.1.0").unwrap();
        activate_candidate(&root).unwrap();
        assert!(!root.join(PREVIOUS).exists());
        assert!(read_counter(&root, PREVIOUS_VERSION_FILE).is_err());
        assert_eq!(read_counter(&root, VERSION_FILE).unwrap(), 1);
        assert!(activate_candidate(&root).is_err());
    }

    #[test]
    fn stage_rejects_extra_files_bad_manifests_and_non_wasm() {
        let (_temp, root) = temp_root();
        let extra = core_zip(&[
            ("core.toml", CORE_TOML.as_bytes()),
            ("core.wasm", WASM),
            ("evil.sh", b"echo hi"),
        ]);
        assert!(
            stage_candidate(&root, &extra, "0.1.0")
                .unwrap_err()
                .to_string()
                .contains("exactly")
        );
        assert!(!root.join(CANDIDATE).exists());

        let nested = core_zip(&[
            ("core/core.toml", CORE_TOML.as_bytes()),
            ("core/core.wasm", WASM),
        ]);
        assert!(stage_candidate(&root, &nested, "0.1.0").is_err());

        let not_wasm = core_zip(&[("core.toml", CORE_TOML.as_bytes()), ("core.wasm", b"hello")]);
        assert!(
            stage_candidate(&root, &not_wasm, "0.1.0")
                .unwrap_err()
                .to_string()
                .contains("WebAssembly")
        );

        let bad_abi = CORE_TOML.replace("abi = 1", "abi = 7");
        let bad = core_zip(&[("core.toml", bad_abi.as_bytes()), ("core.wasm", WASM)]);
        assert!(
            stage_candidate(&root, &bad, "0.1.0")
                .unwrap_err()
                .to_string()
                .contains("unsupported ABI")
        );

        let too_new = CORE_TOML.replace("host_min = \"0.1.0\"", "host_min = \"5.0.0\"");
        let newer = core_zip(&[("core.toml", too_new.as_bytes()), ("core.wasm", WASM)]);
        assert!(
            stage_candidate(&root, &newer, "0.1.0")
                .unwrap_err()
                .to_string()
                .contains("requires host")
        );

        assert!(stage_candidate(&root, b"not a zip", "0.1.0").is_err());
        assert!(!root.join(CANDIDATE).exists());
    }

    #[test]
    fn rollback_quarantines_current_and_restores_previous() {
        let (_temp, root) = temp_root();
        install_current(&root, "0.1.0");
        fs::write(root.join(VERSION_FILE), "1\n").unwrap();
        stage_candidate(&root, &valid_zip(), "0.1.0").unwrap();
        activate_candidate(&root).unwrap();

        let value = rollback(&root).unwrap();
        assert_eq!(value["ok"], json!(true));
        assert_eq!(value["manifest"]["version"], json!("0.1.0"));
        let failed = value["failed"].as_str().unwrap().to_string();
        assert!(failed.starts_with("0.2.0-"));
        assert!(root.join(FAILED).join(&failed).join("core.wasm").is_file());
        assert_eq!(
            fs::read_to_string(root.join(FAILED).join(&failed).join(REASON_FILE))
                .unwrap()
                .trim(),
            "rollback requested"
        );
        assert_eq!(
            CoreManifest::read_from(&root.join(CURRENT))
                .unwrap()
                .version,
            "0.1.0"
        );
        assert!(!root.join(PREVIOUS).exists());
        assert_eq!(read_counter(&root, VERSION_FILE).unwrap(), 3);

        // No previous left: a second rollback fails without touching current.
        assert!(rollback(&root).is_err());
        assert_eq!(
            CoreManifest::read_from(&root.join(CURRENT))
                .unwrap()
                .version,
            "0.1.0"
        );
    }

    #[test]
    fn failed_boot_promotion_restores_previous_and_keeps_failed_slot() {
        let (_temp, root) = temp_root();
        install_current(&root, "0.1.0");
        fs::write(root.join(VERSION_FILE), "1\n").unwrap();
        stage_candidate(&root, &valid_zip(), "0.1.0").unwrap();
        activate_candidate(&root).unwrap();

        // A second failure of the same version/digest gets a distinct slot.
        fs::create_dir_all(root.join(CURRENT)).unwrap();
        fs::write(root.join(CURRENT).join("core.toml"), CORE_TOML).unwrap();
        fs::write(root.join(CURRENT).join("core.wasm"), b"broken").unwrap();
        let value = promote_previous_after_failure(&root, "live probe failed").unwrap();
        let first = value["failed"].as_str().unwrap().to_string();
        assert!(root.join(FAILED).join(&first).join(REASON_FILE).is_file());
        assert_eq!(
            CoreManifest::read_from(&root.join(CURRENT))
                .unwrap()
                .version,
            "0.1.0"
        );
        // `previous/` is consumed by the promotion.
        assert!(!root.join(PREVIOUS).exists());
    }

    #[test]
    fn quarantine_moves_current_into_failed_with_reason() {
        let (_temp, root) = temp_root();
        install_current(&root, "0.1.0");
        fs::write(root.join(VERSION_FILE), "4\n").unwrap();
        let value = quarantine_current(&root, "manual").unwrap();
        let slot = value["failed"].as_str().unwrap().to_string();
        assert!(slot.starts_with("0.1.0-"));
        assert!(!root.join(CURRENT).exists());
        assert!(root.join(FAILED).join(&slot).join("core.toml").is_file());
        assert_eq!(read_counter(&root, VERSION_FILE).unwrap(), 5);
        assert!(quarantine_current(&root, "again").is_err());

        // Quarantining the same content a second time disambiguates the slot.
        install_current(&root, "0.1.0");
        let again = quarantine_current(&root, "manual").unwrap();
        let second = again["failed"].as_str().unwrap().to_string();
        assert_ne!(slot, second);
        assert!(second.ends_with("-2"));
    }

    #[test]
    fn safe_paths_reject_escapes() {
        assert!(safe_relative("").is_err());
        assert!(safe_relative("/etc/passwd").is_err());
        assert!(safe_relative("../secret").is_err());
        assert!(safe_relative("a/../../b").is_err());
        assert!(safe_relative("a\\b").is_err());
        assert_eq!(
            safe_relative("data/access.json").unwrap(),
            PathBuf::from("data/access.json")
        );
        assert_eq!(
            safe_relative("./index.html").unwrap(),
            PathBuf::from("index.html")
        );

        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("root");
        let target = resolve_write(&base, &safe_relative("nested/file.txt").unwrap()).unwrap();
        fs::write(&target, b"hello").unwrap();
        let read = resolve_read(&base, &safe_relative("nested/file.txt").unwrap()).unwrap();
        assert_eq!(fs::read(read).unwrap(), b"hello");
        assert!(resolve_read(&base, &safe_relative("missing.txt").unwrap()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn resolve_write_refuses_symlink_escape() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("root");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, base.join("link")).unwrap();
        let target = safe_relative("link/file.txt").unwrap();
        assert!(resolve_write(&base, &target).is_err());
        assert!(!outside.join("file.txt").exists());
    }

    #[test]
    fn live_module_returns_manifest_and_bytes() {
        let (_temp, root) = temp_root();
        install_current(&root, "0.1.0");
        let (manifest, wasm) = live_module(&root).unwrap();
        assert_eq!(manifest.version, "0.1.0");
        assert_eq!(wasm, WASM);

        fs::write(root.join(CURRENT).join("core.wasm"), b"junk").unwrap();
        assert!(live_module(&root).is_err());
        assert!(live_module(&temp_root().1).is_err());
    }
}
