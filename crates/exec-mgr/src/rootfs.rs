//! RootFS manager: verify, extract, install, version and health-check Linux
//! root filesystems for the PRoot backend.
//!
//! Layout under one base directory:
//!
//! ```text
//! <base>/
//!   current                      # id of the active rootfs (text, atomic rename)
//!   roots/
//!     alpine-3.25.1/             # extracted rootfs
//!     alpine-3.25.1.json         # manifest (sha256, sizes, source)
//!   staging/                     # in-progress extractions and downloads
//! ```
//!
//! Installation never writes into a live rootfs: the archive is unpacked in
//! `staging/`, health-checked there, renamed into `roots/<id>` and only then
//! recorded in its manifest and (optionally) activated by atomically
//! replacing `current`.

use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tar::{Archive, EntryType};

/// Marker written into every manifest; bump when the layout changes.
pub const LAYOUT: &str = "aishop-rootfs/1";
/// File under the base directory naming the active rootfs id.
pub const CURRENT_FILE: &str = "current";
/// Directory holding installed rootfs trees.
pub const ROOTS_DIR: &str = "roots";
/// Directory holding in-progress installs.
pub const STAGING_DIR: &str = "staging";
/// Upper bound on bytes a single archive may unpack to (1 GiB).
pub const MAX_UNPACKED_BYTES: u64 = 1024 * 1024 * 1024;
/// Upper bound on entries in a single archive.
pub const MAX_ARCHIVE_ENTRIES: usize = 200_000;

/// What the installer knows about an archive before unpacking it.
#[derive(Debug, Clone, Default)]
pub struct RootfsSpec {
    /// Directory name and version key, e.g. `alpine-3.25.1`. Must match
    /// `[A-Za-z0-9][A-Za-z0-9._-]{0,63}`.
    pub id: String,
    /// Optional human-readable version recorded in the manifest.
    pub version: Option<String>,
    /// Expected SHA-256 of the `.tar.gz` (hex). When set, a mismatch
    /// aborts before anything is extracted.
    pub sha256: Option<String>,
    /// Where the archive came from; recorded in the manifest, and required
    /// by [`RootfsManager::install_from_url`].
    pub url: Option<String>,
    /// Atomically make this rootfs the active one after installing.
    pub mark_current: bool,
}

/// Metadata stored at `roots/<id>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootfsManifest {
    /// Layout marker ([`LAYOUT`]).
    pub layout: String,
    /// Rootfs id (directory name).
    pub id: String,
    /// Optional version label from the spec.
    #[serde(default)]
    pub version: Option<String>,
    /// SHA-256 of the archive that produced the tree.
    pub sha256: String,
    /// Archive size in bytes.
    pub archive_bytes: u64,
    /// Sum of file sizes unpacked from the archive.
    pub unpacked_bytes: u64,
    /// Number of archive entries unpacked.
    pub entries: usize,
    /// Source URL, when known.
    #[serde(default)]
    pub source_url: Option<String>,
    /// Installation time (Unix milliseconds).
    pub installed_at_unix_ms: u64,
    /// Tools detected after unpacking (`sh`, `bash`, `git`, ...).
    #[serde(default)]
    pub tools: Vec<String>,
}

/// One health check result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthCheck {
    /// Stable check name (`os-release`, `bin`, `shell`, `lib`).
    pub name: String,
    /// Whether it passed.
    pub ok: bool,
    /// Details shown when it failed.
    pub detail: String,
}

/// Result of checking a rootfs tree for the files the backend needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootfsHealth {
    /// Checked directory.
    pub dir: PathBuf,
    /// True when every required check passed.
    pub ok: bool,
    /// Required checks in a fixed order.
    pub checks: Vec<HealthCheck>,
    /// Optional tools found in the tree (`sh`, `bash`, `git`, `curl`, `wget`, `apk`).
    pub tools: Vec<String>,
}

/// A source that can download a URL to a local file.
pub trait Fetcher {
    /// Download `url` into `dest`, replacing any existing file.
    fn fetch(&self, url: &str, dest: &Path) -> Result<(), RootfsError>;
}

/// RootFS manager failures.
#[derive(Debug, thiserror::Error)]
pub enum RootfsError {
    /// The id is not usable as a directory name.
    #[error("invalid rootfs id `{0}` (use 1-64 of A-Z, a-z, 0-9, '.', '_', '-')")]
    InvalidId(String),
    /// Filesystem failure.
    #[error("rootfs i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// The archive could not be read, unpacked or failed a safety check.
    #[error("rootfs archive error: {0}")]
    Archive(String),
    /// SHA-256 mismatch; extraction never started.
    #[error("rootfs archive sha256 mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch {
        /// Hash the caller expected.
        expected: String,
        /// Hash of the downloaded archive.
        actual: String,
    },
    /// No installation with that id exists.
    #[error("rootfs `{0}` is not installed")]
    NotInstalled(String),
    /// A different installation already owns that id.
    #[error("rootfs `{0}` already exists with different contents")]
    Conflict(String),
    /// The tree is missing required files or the active pointer is broken.
    #[error("rootfs `{0}` failed its health check: {1}")]
    Unhealthy(String, String),
    /// The fetcher failed.
    #[error("rootfs download failed: {0}")]
    Download(String),
}

/// Manages installed rootfs versions under one base directory.
#[derive(Debug, Clone)]
pub struct RootfsManager {
    base: PathBuf,
}

impl RootfsManager {
    /// Wrap `base`; nothing is created until an install runs.
    pub fn new(base: impl Into<PathBuf>) -> Self {
        Self { base: base.into() }
    }

    /// The base directory holding `current`, `roots/` and `staging/`.
    pub fn base(&self) -> &Path {
        &self.base
    }

    /// Directory of an installed rootfs id.
    pub fn root_dir(&self, id: &str) -> PathBuf {
        self.base.join(ROOTS_DIR).join(id)
    }

    fn manifest_path(&self, id: &str) -> PathBuf {
        self.base.join(ROOTS_DIR).join(format!("{id}.json"))
    }

    fn staging_root(&self) -> PathBuf {
        self.base.join(STAGING_DIR)
    }

    /// Read the manifest of one installed rootfs.
    pub fn manifest(&self, id: &str) -> Result<Option<RootfsManifest>, RootfsError> {
        validate_id(id)?;
        let path = self.manifest_path(id);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|error| {
                RootfsError::Archive(format!("manifest `{}`: {error}", path.display()))
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Id of the active rootfs, or `None` when nothing was activated yet.
    pub fn current_id(&self) -> Result<Option<String>, RootfsError> {
        let path = self.base.join(CURRENT_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => {
                let id = text.trim();
                if id.is_empty() {
                    return Ok(None);
                }
                validate_id(id)?;
                Ok(Some(id.to_string()))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Host path of the active rootfs tree, if one is active and present.
    pub fn current_path(&self) -> Result<Option<PathBuf>, RootfsError> {
        let Some(id) = self.current_id()? else {
            return Ok(None);
        };
        let dir = self.root_dir(&id);
        if dir.is_dir() {
            Ok(Some(dir))
        } else {
            Err(RootfsError::Unhealthy(
                id,
                format!("active rootfs directory `{}` is missing", dir.display()),
            ))
        }
    }

    /// All installed rootfs manifests, sorted by id. Orphan directories
    /// without a manifest are ignored.
    pub fn installed(&self) -> Result<Vec<RootfsManifest>, RootfsError> {
        let roots = self.base.join(ROOTS_DIR);
        let entries = match fs::read_dir(&roots) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut manifests = Vec::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(id) = name.strip_suffix(".json") else {
                continue;
            };
            if validate_id(id).is_err() {
                continue;
            }
            if let Some(manifest) = self.manifest(id)? {
                manifests.push(manifest);
            }
        }
        manifests.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(manifests)
    }

    /// Check `roots/<id>` for the files the PRoot backend needs.
    pub fn verify(&self, id: &str) -> Result<RootfsHealth, RootfsError> {
        validate_id(id)?;
        let dir = self.root_dir(id);
        if !dir.is_dir() {
            return Err(RootfsError::NotInstalled(id.to_string()));
        }
        Ok(health_of(&dir))
    }

    /// Make an installed, healthy rootfs the active one.
    pub fn activate(&self, id: &str) -> Result<(), RootfsError> {
        validate_id(id)?;
        if !self.root_dir(id).is_dir() {
            return Err(RootfsError::NotInstalled(id.to_string()));
        }
        let health = self.verify(id)?;
        if !health.ok {
            return Err(RootfsError::Unhealthy(
                id.to_string(),
                health.failure_summary(),
            ));
        }
        self.write_current(id)
    }

    fn write_current(&self, id: &str) -> Result<(), RootfsError> {
        fs::create_dir_all(&self.base)?;
        let temp = self
            .base
            .join(format!(".{CURRENT_FILE}.tmp.{}", std::process::id()));
        fs::write(&temp, format!("{id}\n"))?;
        fs::rename(&temp, self.base.join(CURRENT_FILE))?;
        Ok(())
    }

    /// Verify, unpack and register `archive` as `spec.id`.
    ///
    /// Idempotent: when `spec.id` is already installed with the same archive
    /// hash (or when `spec.sha256` is omitted), the existing installation is
    /// returned and only `mark_current` is applied. On any failure nothing
    /// becomes visible under `roots/`.
    pub fn install_from_archive(
        &self,
        spec: &RootfsSpec,
        archive: &Path,
    ) -> Result<RootfsManifest, RootfsError> {
        validate_id(&spec.id)?;
        let id = spec.id.as_str();
        let roots = self.base.join(ROOTS_DIR);
        fs::create_dir_all(&roots)?;
        fs::create_dir_all(self.staging_root())?;
        let final_dir = self.root_dir(id);

        if let Some(existing) = self.manifest(id)? {
            if final_dir.is_dir() {
                if let Some(expected) = &spec.sha256
                    && !expected.eq_ignore_ascii_case(&existing.sha256)
                {
                    return Err(RootfsError::Conflict(id.to_string()));
                }
                if spec.mark_current {
                    self.activate(id)?;
                }
                return Ok(existing);
            }
            // Manifest without a tree: stale record, remove it so the
            // install below can proceed cleanly.
            fs::remove_file(self.manifest_path(id))?;
        }
        if final_dir.exists() {
            return Err(RootfsError::Conflict(format!(
                "{id} (directory exists without a manifest)"
            )));
        }

        let (sha256, archive_bytes) = sha256_file(archive)?;
        if let Some(expected) = &spec.sha256
            && !expected.eq_ignore_ascii_case(&sha256)
        {
            return Err(RootfsError::ChecksumMismatch {
                expected: expected.to_ascii_lowercase(),
                actual: sha256,
            });
        }

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let staging = self
            .staging_root()
            .join(format!("{id}.{}.{stamp}", std::process::id()));
        fs::create_dir(&staging)?;
        let result =
            self.install_staged(spec, archive, &staging, &final_dir, sha256, archive_bytes);
        let _ = fs::remove_dir_all(&staging);
        result
    }

    fn install_staged(
        &self,
        spec: &RootfsSpec,
        archive: &Path,
        staging: &Path,
        final_dir: &Path,
        sha256: String,
        archive_bytes: u64,
    ) -> Result<RootfsManifest, RootfsError> {
        let id = spec.id.as_str();
        let (unpacked_bytes, entries) = extract_archive(archive, staging)?;
        let health = health_of(staging);
        if !health.ok {
            return Err(RootfsError::Unhealthy(
                id.to_string(),
                health.failure_summary(),
            ));
        }
        fs::rename(staging, final_dir)?;
        let manifest = RootfsManifest {
            layout: LAYOUT.to_string(),
            id: id.to_string(),
            version: spec.version.clone(),
            sha256,
            archive_bytes,
            unpacked_bytes,
            entries,
            source_url: spec.url.clone(),
            installed_at_unix_ms: unix_ms(),
            tools: health.tools,
        };
        let manifest_json = serde_json::to_vec_pretty(&manifest)
            .map_err(|error| RootfsError::Archive(format!("encoding manifest: {error}")))?;
        let temp_manifest = self
            .base
            .join(ROOTS_DIR)
            .join(format!(".{id}.json.tmp.{}", std::process::id()));
        if let Err(error) = fs::write(&temp_manifest, manifest_json)
            .and_then(|()| fs::rename(&temp_manifest, self.manifest_path(id)))
        {
            // Do not leave an unregistered tree behind.
            let _ = fs::remove_file(&temp_manifest);
            let _ = fs::remove_dir_all(final_dir);
            return Err(error.into());
        }
        if spec.mark_current {
            self.write_current(id)?;
        }
        Ok(manifest)
    }

    /// Download `spec.url` with `fetcher`, then install it. The archive is
    /// staged under `<base>/staging` and removed afterwards.
    pub fn install_from_url(
        &self,
        spec: &RootfsSpec,
        fetcher: &dyn Fetcher,
    ) -> Result<RootfsManifest, RootfsError> {
        validate_id(&spec.id)?;
        let url = spec
            .url
            .as_deref()
            .ok_or_else(|| RootfsError::Download("spec has no `url`".to_string()))?;
        fs::create_dir_all(self.staging_root())?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let archive =
            self.staging_root()
                .join(format!("{}.{}.{stamp}.tar.gz", spec.id, std::process::id()));
        let fetched = fetcher.fetch(url, &archive);
        let result = match fetched {
            Ok(()) => self.install_from_archive(spec, &archive),
            Err(error) => Err(error),
        };
        let _ = fs::remove_file(&archive);
        result
    }
}

impl RootfsHealth {
    /// Join the failing checks into one line for error messages.
    pub fn failure_summary(&self) -> String {
        self.checks
            .iter()
            .filter(|check| !check.ok)
            .map(|check| format!("{} ({})", check.name, check.detail))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Best-effort description of a rootfs directory; used for staging,
/// installed versions and diagnostics of plain directories.
pub fn health_of(dir: &Path) -> RootfsHealth {
    let exists = |relative: &str| fs::symlink_metadata(dir.join(relative)).is_ok();
    let is_dir = |relative: &str| fs::metadata(dir.join(relative)).is_ok_and(|meta| meta.is_dir());

    let os_release = exists("etc/os-release");
    let bin = is_dir("bin");
    let shell = exists("bin/sh") || exists("bin/busybox");
    let lib = is_dir("lib") || is_dir("usr/lib");
    let checks = vec![
        HealthCheck {
            name: "os-release".to_string(),
            ok: os_release,
            detail: "etc/os-release is missing".to_string(),
        },
        HealthCheck {
            name: "bin".to_string(),
            ok: bin,
            detail: "bin/ is missing".to_string(),
        },
        HealthCheck {
            name: "shell".to_string(),
            ok: shell,
            detail: "neither bin/sh nor bin/busybox is present".to_string(),
        },
        HealthCheck {
            name: "lib".to_string(),
            ok: lib,
            detail: "neither lib/ nor usr/lib/ is present".to_string(),
        },
    ];
    let mut tools = vec!["sh".to_string()];
    for (name, path) in [
        ("bash", "bin/bash"),
        ("git", "usr/bin/git"),
        ("curl", "usr/bin/curl"),
        ("wget", "usr/bin/wget"),
        ("apk", "sbin/apk"),
    ] {
        if exists(path) {
            tools.push(name.to_string());
        }
    }
    RootfsHealth {
        dir: dir.to_path_buf(),
        ok: checks.iter().all(|check| check.ok),
        checks,
        tools,
    }
}

/// Extract a `.tar.gz` into an empty `dest`, refusing anything that could
/// escape it, entries other than files/directories/symlinks/hardlinks,
/// decompression bombs and excessive entry counts.
fn extract_archive(archive: &Path, dest: &Path) -> Result<(u64, usize), RootfsError> {
    let file = File::open(archive)?;
    let decoder = GzDecoder::new(BufReader::new(file));
    let mut tar = Archive::new(decoder);
    let mut unpacked_bytes = 0u64;
    let mut entries = 0usize;
    let reader = tar
        .entries()
        .map_err(|error| RootfsError::Archive(error.to_string()))?;
    for entry in reader {
        let mut entry = entry.map_err(|error| RootfsError::Archive(error.to_string()))?;
        entries += 1;
        if entries > MAX_ARCHIVE_ENTRIES {
            return Err(RootfsError::Archive(format!(
                "more than {MAX_ARCHIVE_ENTRIES} entries"
            )));
        }
        let entry_type = entry.header().entry_type();
        if !matches!(
            entry_type,
            EntryType::Regular | EntryType::Directory | EntryType::Symlink | EntryType::Link
        ) {
            return Err(RootfsError::Archive(format!(
                "unsupported entry type {:?}",
                entry_type
            )));
        }
        let size = entry
            .header()
            .size()
            .map_err(|error| RootfsError::Archive(error.to_string()))?;
        unpacked_bytes = unpacked_bytes.saturating_add(size);
        if unpacked_bytes > MAX_UNPACKED_BYTES {
            return Err(RootfsError::Archive(format!(
                "unpacked size exceeds {MAX_UNPACKED_BYTES} bytes"
            )));
        }
        {
            let path = entry
                .path()
                .map_err(|error| RootfsError::Archive(error.to_string()))?;
            for component in path.components() {
                match component {
                    Component::Normal(_) | Component::CurDir => {}
                    Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                        return Err(RootfsError::Archive(format!(
                            "archive path `{}` escapes the destination",
                            path.display()
                        )));
                    }
                }
            }
        }
        if matches!(entry_type, EntryType::Symlink | EntryType::Link) {
            let target = entry
                .link_name()
                .map_err(|error| RootfsError::Archive(error.to_string()))?;
            let Some(target) = target else {
                return Err(RootfsError::Archive(
                    "link entry without a target".to_string(),
                ));
            };
            if matches!(entry_type, EntryType::Link) {
                for component in target.components() {
                    if matches!(
                        component,
                        Component::ParentDir | Component::RootDir | Component::Prefix(_)
                    ) {
                        return Err(RootfsError::Archive(format!(
                            "hard link target `{}` escapes the destination",
                            target.display()
                        )));
                    }
                }
            }
        }
        // `unpack_in` refuses `..`, absolute paths and symlinked parents that
        // would resolve outside `dest` (tar 0.4's guarded unpacker); `false`
        // means the entry was skipped, which we treat as a hostile archive.
        let unpacked = entry
            .unpack_in(dest)
            .map_err(|error| RootfsError::Archive(error.to_string()))?;
        if !unpacked {
            return Err(RootfsError::Archive(
                "archive entry would escape the destination".to_string(),
            ));
        }
    }
    Ok((unpacked_bytes, entries))
}

/// Stream a file through SHA-256; returns (lowercase hex, byte length).
pub fn sha256_file(path: &Path) -> Result<(String, u64), RootfsError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        total += read as u64;
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    Ok((hex, total))
}

/// Resolve an `AISHOP_EXEC_ROOTFS` value to the tree to hand to PRoot.
///
/// A managed base directory (with a `current` pointer) resolves through it;
/// a plain rootfs directory (with `etc/os-release` or `bin`) is used as-is.
pub fn resolve_rootfs(base: &Path) -> Result<PathBuf, String> {
    let manager = RootfsManager::new(base);
    let managed = base.join(CURRENT_FILE).is_file();
    if managed {
        return match manager.current_path() {
            Ok(Some(path)) => Ok(path),
            Ok(None) => Err(format!(
                "rootfs `{}` has an empty `{CURRENT_FILE}` pointer",
                base.display()
            )),
            Err(error) => Err(error.to_string()),
        };
    }
    if base.join("etc/os-release").exists() || base.join("bin").is_dir() {
        return Ok(base.to_path_buf());
    }
    Err(format!(
        "rootfs `{}` is not installed (no `{CURRENT_FILE}` pointer and not a rootfs tree)",
        base.display()
    ))
}

/// Validate a rootfs id: 1-64 ASCII letters/digits plus `.`, `_`, `-`,
/// starting with a letter or digit.
pub fn validate_id(id: &str) -> Result<(), RootfsError> {
    let mut chars = id.chars();
    let valid = match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {
            id.len() <= 64
                && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        }
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(RootfsError::InvalidId(id.to_string()))
    }
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;

    /// Build a small gzip-compressed tar with the given (name, contents)
    /// regular files, one `bin/sh -> /bin/busybox` symlink and two fixed
    /// marker files so the tree passes the health check.
    fn build_rootfs_archive(dir: &Path, marker: &str) -> PathBuf {
        let archive_path = dir.join(format!("{marker}.tar.gz"));
        let file = File::create(&archive_path).unwrap();
        let encoder = GzEncoder::new(file, Compression::fast());
        let mut builder = tar::Builder::new(encoder);

        let mut add_file = |path: &str, data: &[u8], mode: u32| {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(mode);
            header.set_entry_type(EntryType::Regular);
            header.set_path(path).unwrap();
            header.set_cksum();
            builder.append(&header, data).unwrap();
        };
        add_file("./etc/os-release", b"NAME=TestOS\nID=test\n", 0o644);
        add_file("./bin/busybox", b"#!/bin/sh\nexit 0\n", 0o755);
        add_file("./lib/ld-musl-aarch64.so.1", b"loader", 0o755);
        add_file("./etc/marker", marker.as_bytes(), 0o644);

        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        header.set_mode(0o777);
        header.set_entry_type(EntryType::Symlink);
        header.set_path("./bin/sh").unwrap();
        header.set_link_name("/bin/busybox").unwrap();
        header.set_cksum();
        builder.append(&header, std::io::empty()).unwrap();

        let encoder = builder.into_inner().unwrap();
        encoder.finish().unwrap().sync_all().unwrap();
        archive_path
    }

    struct CopyFetcher;

    impl Fetcher for CopyFetcher {
        fn fetch(&self, url: &str, dest: &Path) -> Result<(), RootfsError> {
            let source = url
                .strip_prefix("file://")
                .ok_or_else(|| RootfsError::Download(format!("unsupported test url `{url}`")))?;
            fs::copy(source, dest)?;
            Ok(())
        }
    }

    #[test]
    fn install_verify_activate_and_reinstall() {
        let temp = tempfile::tempdir().unwrap();
        let archive = build_rootfs_archive(temp.path(), "v1");
        let (sha, size) = sha256_file(&archive).unwrap();
        assert_eq!(size, fs::metadata(&archive).unwrap().len());
        assert_eq!(sha.len(), 64);

        let manager = RootfsManager::new(temp.path().join("rootfs"));
        let spec = RootfsSpec {
            id: "testos-1".to_string(),
            version: Some("1.0".to_string()),
            sha256: Some(sha.clone()),
            url: None,
            mark_current: true,
        };
        let manifest = manager.install_from_archive(&spec, &archive).unwrap();
        assert_eq!(manifest.id, "testos-1");
        assert_eq!(manifest.layout, LAYOUT);
        assert_eq!(manifest.sha256, sha);
        assert_eq!(manifest.archive_bytes, size);
        assert!(manifest.tools.contains(&"sh".to_string()));
        assert!(!manifest.tools.contains(&"git".to_string()));
        assert_eq!(manager.current_id().unwrap().as_deref(), Some("testos-1"));
        assert_eq!(
            manager.current_path().unwrap(),
            Some(manager.root_dir("testos-1"))
        );
        assert!(manager.verify("testos-1").unwrap().ok);
        assert_eq!(manager.installed().unwrap().len(), 1);
        assert_eq!(
            fs::read(manager.root_dir("testos-1").join("etc/marker")).unwrap(),
            b"v1"
        );

        // Reinstalling the same id with the same hash is idempotent.
        let again = manager.install_from_archive(&spec, &archive).unwrap();
        assert_eq!(again, manifest);

        // A different hash for an existing id is refused.
        let other = build_rootfs_archive(temp.path(), "v2");
        let conflict = manager
            .install_from_archive(
                &RootfsSpec {
                    id: "testos-1".to_string(),
                    sha256: Some("0".repeat(64)),
                    ..RootfsSpec::default()
                },
                &other,
            )
            .unwrap_err();
        assert!(matches!(conflict, RootfsError::Conflict(_)));

        // A second version installs alongside and switches atomically.
        let second = manager
            .install_from_archive(
                &RootfsSpec {
                    id: "testos-2".to_string(),
                    sha256: Some(sha256_file(&other).unwrap().0),
                    mark_current: true,
                    ..RootfsSpec::default()
                },
                &other,
            )
            .unwrap();
        assert_eq!(second.id, "testos-2");
        assert_eq!(manager.current_id().unwrap().as_deref(), Some("testos-2"));
        assert_eq!(manager.installed().unwrap().len(), 2);
        // Rolling back is just another activate.
        manager.activate("testos-1").unwrap();
        assert_eq!(manager.current_id().unwrap().as_deref(), Some("testos-1"));
    }

    #[test]
    fn checksum_mismatch_extracts_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let archive = build_rootfs_archive(temp.path(), "v1");
        let manager = RootfsManager::new(temp.path().join("rootfs"));
        let error = manager
            .install_from_archive(
                &RootfsSpec {
                    id: "testos-1".to_string(),
                    sha256: Some("f".repeat(64)),
                    ..RootfsSpec::default()
                },
                &archive,
            )
            .unwrap_err();
        assert!(matches!(error, RootfsError::ChecksumMismatch { .. }));
        assert!(manager.installed().unwrap().is_empty());
        assert!(!manager.root_dir("testos-1").exists());
        assert!(manager.current_id().unwrap().is_none());
        let staging = fs::read_dir(manager.base().join(STAGING_DIR)).unwrap();
        assert_eq!(staging.count(), 0);
    }

    #[test]
    fn archive_with_parent_traversal_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        // Hand-craft an archive entry whose name is `../escaped.txt`.
        let archive_path = temp.path().join("evil.tar.gz");
        let file = File::create(&archive_path).unwrap();
        let encoder = GzEncoder::new(file, Compression::fast());
        let mut builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(6);
        header.set_mode(0o644);
        header.set_entry_type(EntryType::Regular);
        {
            let gnu = header.as_gnu_mut().unwrap();
            let name = b"../escaped.txt\0";
            gnu.name[..name.len()].copy_from_slice(name);
        }
        header.set_cksum();
        builder.append(&header, &b"pwned\n"[..]).unwrap();
        let encoder = builder.into_inner().unwrap();
        encoder.finish().unwrap();

        let manager = RootfsManager::new(temp.path().join("rootfs"));
        let error = manager
            .install_from_archive(
                &RootfsSpec {
                    id: "evil".to_string(),
                    ..RootfsSpec::default()
                },
                &archive_path,
            )
            .unwrap_err();
        assert!(matches!(error, RootfsError::Archive(_)));
        assert!(!temp.path().join("escaped.txt").exists());
        assert!(!temp.path().join("rootfs/roots/evil").exists());
    }

    #[test]
    fn archive_without_a_shell_fails_health_check() {
        let temp = tempfile::tempdir().unwrap();
        let archive_path = temp.path().join("noshell.tar.gz");
        let file = File::create(&archive_path).unwrap();
        let encoder = GzEncoder::new(file, Compression::fast());
        let mut builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(5);
        header.set_mode(0o644);
        header.set_entry_type(EntryType::Regular);
        header.set_path("etc/os-release").unwrap();
        header.set_cksum();
        builder.append(&header, &b"hello"[..]).unwrap();
        let encoder = builder.into_inner().unwrap();
        encoder.finish().unwrap();

        let manager = RootfsManager::new(temp.path().join("rootfs"));
        let error = manager
            .install_from_archive(
                &RootfsSpec {
                    id: "broken".to_string(),
                    mark_current: true,
                    ..RootfsSpec::default()
                },
                &archive_path,
            )
            .unwrap_err();
        assert!(matches!(error, RootfsError::Unhealthy(_, _)));
        assert!(!manager.root_dir("broken").exists());
        assert!(manager.current_id().unwrap().is_none());
    }

    #[test]
    fn install_from_url_uses_the_fetcher_and_cleans_up() {
        let temp = tempfile::tempdir().unwrap();
        let archive = build_rootfs_archive(temp.path(), "v1");
        let sha = sha256_file(&archive).unwrap().0;
        let manager = RootfsManager::new(temp.path().join("rootfs"));
        let spec = RootfsSpec {
            id: "testos-url".to_string(),
            version: Some("1.0".to_string()),
            sha256: Some(sha.clone()),
            url: Some(format!("file://{}", archive.display())),
            mark_current: true,
        };
        let manifest = manager.install_from_url(&spec, &CopyFetcher).unwrap();
        assert_eq!(manifest.source_url, spec.url);
        assert_eq!(manifest.sha256, sha);
        assert_eq!(manager.current_id().unwrap().as_deref(), Some("testos-url"));
        // The downloaded archive is gone; only the roots/ entries remain.
        let staging_entries = fs::read_dir(manager.base().join(STAGING_DIR)).unwrap();
        assert_eq!(staging_entries.count(), 0);
    }

    #[test]
    fn ids_are_validated() {
        assert!(validate_id("alpine-3.25.1").is_ok());
        assert!(validate_id("a").is_ok());
        for bad in [
            "",
            "../x",
            "a/b",
            ".hidden",
            "-dash",
            "with space",
            &"x".repeat(65),
        ] {
            assert!(validate_id(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn resolve_rootfs_handles_managed_and_plain_layouts() {
        let temp = tempfile::tempdir().unwrap();
        let managed = temp.path().join("managed");
        let manager = RootfsManager::new(&managed);
        fs::create_dir_all(manager.root_dir("v1")).unwrap();
        fs::write(manager.base().join(CURRENT_FILE), "v1\n").unwrap();
        assert_eq!(resolve_rootfs(&managed).unwrap(), manager.root_dir("v1"));

        let plain = temp.path().join("plain");
        fs::create_dir_all(plain.join("etc")).unwrap();
        fs::write(plain.join("etc/os-release"), "ID=plain\n").unwrap();
        assert_eq!(resolve_rootfs(&plain).unwrap(), plain);

        let missing = temp.path().join("missing");
        assert!(resolve_rootfs(&missing).is_err());
        fs::write(managed.join(CURRENT_FILE), "\n").unwrap();
        assert!(resolve_rootfs(&managed).is_err());
    }
}
