//! Plugin installer: gets a plugin into the plugin directory from a local
//! directory, a `.zip`/`.tar.gz` archive or an URL.
//!
//! Everything is staged in a temporary sibling directory and only renamed
//! into place once the manifest, the optional SHA-256 and every archive entry
//! have been validated. An error therefore leaves the plugin directory
//! exactly as it was, including any previously installed version.

use std::{
    fmt, fs,
    io::{self, Cursor},
    path::{Component, Path, PathBuf},
    str::FromStr,
    sync::atomic::{AtomicU64, Ordering},
};

use kernel::{Manifest, PluginId};
use semver::Version;
use sha2::{Digest, Sha256 as Sha256Hasher};

use crate::{HostError, MANIFEST_FILE};

/// Prefix of the staging directory inside the plugin directory.
const TEMP_PREFIX: &str = ".tmp-";
/// Prefix of the directory that holds the previous version during an
/// overwrite.
const BACKUP_PREFIX: &str = ".bak-";
/// Upper bound for a downloaded archive.
const MAX_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;

/// A SHA-256 digest, written as 64 lowercase hex characters.
///
/// Install options use it to pin exactly the directory or archive the user
/// approved: the installer hashes the staged bytes itself and refuses to
/// swap anything in when the digest differs.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sha256([u8; 32]);

impl Sha256 {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Parse 64 hex characters, with optional surrounding whitespace.
    pub fn parse_hex(text: &str) -> Result<Self, HostError> {
        let text = text.trim();
        if text.len() != 64 {
            return Err(HostError::InvalidChecksum(text.to_owned()));
        }
        let mut bytes = [0u8; 32];
        for (index, chunk) in text.as_bytes().chunks(2).enumerate() {
            let chunk = std::str::from_utf8(chunk)
                .map_err(|_| HostError::InvalidChecksum(text.to_owned()))?;
            bytes[index] = u8::from_str_radix(chunk, 16)
                .map_err(|_| HostError::InvalidChecksum(text.to_owned()))?;
        }
        Ok(Self(bytes))
    }

    pub fn to_hex(&self) -> String {
        self.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

impl FromStr for Sha256 {
    type Err = HostError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse_hex(text)
    }
}

impl fmt::Display for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sha256({})", self.to_hex())
    }
}

/// How an install is allowed to proceed.
#[derive(Debug, Clone, Default)]
pub struct InstallOptions {
    /// Replace an already installed plugin with the same id.
    pub overwrite: bool,
    /// Refuse the install unless the content hashes to this digest. For a
    /// directory the digest is [`hash_dir`]; for an archive or URL it is the
    /// SHA-256 of the archive bytes, exactly what `sha256sum file` prints.
    pub verify: Option<Sha256>,
    /// Keep the replaced plugin directory instead of deleting it after an
    /// overwrite, and report its path in [`Installed::backup`]. The caller
    /// owns the backup and can move or remove it afterwards.
    pub keep_backup: bool,
    /// Refuse sidecar (`[sidecar]`) bundles; the server/router path only
    /// runs WASM plugins from Phase 18 on.
    pub wasm_only: bool,
}

impl InstallOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn overwrite(mut self, overwrite: bool) -> Self {
        self.overwrite = overwrite;
        self
    }

    pub fn verify(mut self, digest: Sha256) -> Self {
        self.verify = Some(digest);
        self
    }

    pub fn keep_backup(mut self, keep: bool) -> Self {
        self.keep_backup = keep;
        self
    }

    pub fn wasm_only(mut self, wasm_only: bool) -> Self {
        self.wasm_only = wasm_only;
        self
    }
}

/// What an install produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub id: PluginId,
    pub path: PathBuf,
    pub version: Version,
    /// The previous plugin directory when an overwrite kept it.
    pub backup: Option<PathBuf>,
}

/// Hash arbitrary bytes (an archive, a manifest, a file).
pub fn hash_bytes(bytes: &[u8]) -> Sha256 {
    let mut hasher = Sha256Hasher::new();
    hasher.update(bytes);
    finish(hasher)
}

/// Hash every regular file under `root` into one digest.
///
/// Files are visited in sorted path order. For each file the digest absorbs
/// its relative path with `/` separators, a NUL byte, its size as a
/// little-endian `u64` and finally its bytes. The result does not depend on
/// the absolute location of the directory or on filesystem ordering, but it
/// does change when a file is added, removed, renamed or edited.
pub fn hash_dir(root: &Path) -> Result<Sha256, HostError> {
    let mut hasher = Sha256Hasher::new();
    hash_dir_into(root, root, &mut hasher)?;
    Ok(finish(hasher))
}

fn hash_dir_into(
    root: &Path,
    directory: &Path,
    hasher: &mut Sha256Hasher,
) -> Result<(), HostError> {
    for entry in read_dir_sorted(directory)? {
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|source| io_error(&path, source))?;
        if file_type.is_dir() {
            hash_dir_into(root, &path, hasher)?;
            continue;
        }
        if !file_type.is_file() {
            return Err(HostError::UnsafeEntry {
                entry: path.display().to_string(),
                reason: "symbolic link or special file",
            });
        }
        let relative = path
            .strip_prefix(root)
            .expect("every hashed path is under the root");
        let label = path_label(relative);
        let bytes = fs::read(&path).map_err(|source| io_error(&path, source))?;
        hasher.update(label.as_bytes());
        hasher.update([0u8]);
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    Ok(())
}

fn finish(hasher: Sha256Hasher) -> Sha256 {
    let output = hasher.finalize();
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&output);
    Sha256(bytes)
}

/// Install a plugin from a local directory that contains `plugin.toml`.
///
/// The plugin lands in `plugins_dir/<id>` where `<id>` comes from the
/// manifest. An existing plugin with that id is refused unless
/// [`InstallOptions::overwrite`] is set, so use [`install_from_dir_with`] for
/// that.
pub fn install_from_dir(source: &Path, plugins_dir: &Path) -> Result<Installed, HostError> {
    install_from_dir_with(source, plugins_dir, &InstallOptions::default())
}

/// [`install_from_dir`] with overwrite and checksum options.
pub fn install_from_dir_with(
    source: &Path,
    plugins_dir: &Path,
    options: &InstallOptions,
) -> Result<Installed, HostError> {
    let manifest = read_manifest(source)?;
    let staging = Staging::new(plugins_dir, &manifest.id)?;
    let content = staging.path().join("plugin");
    copy_tree(source, &content)?;
    if let Some(expected) = options.verify {
        let found = hash_dir(&content)?;
        ensure_digest(expected, found)?;
    }
    staging.commit(&manifest, options)
}

/// Install a plugin from a `.zip` or `.tar.gz` file.
///
/// The format is detected from the magic bytes, not the file name. The
/// archive may carry `plugin.toml` at its root or under one top-level
/// directory.
pub fn install_from_archive(
    archive: &Path,
    plugins_dir: &Path,
    options: &InstallOptions,
) -> Result<Installed, HostError> {
    let bytes = fs::read(archive).map_err(|source| io_error(archive, source))?;
    install_from_archive_bytes(&bytes, plugins_dir, options)
}

/// [`install_from_archive`] for archive bytes already in memory.
pub fn install_from_archive_bytes(
    bytes: &[u8],
    plugins_dir: &Path,
    options: &InstallOptions,
) -> Result<Installed, HostError> {
    if let Some(expected) = options.verify {
        ensure_digest(expected, hash_bytes(bytes))?;
    }

    // Unpack first: the id (and so the final directory name) is only known
    // once the manifest has been read.
    let unpack = Staging::with_label(plugins_dir, "unpack")?;
    extract_archive(bytes, unpack.path())?;
    let root = content_root(unpack.path())?;
    let manifest = read_manifest(&root)?;

    let staging = Staging::new(plugins_dir, &manifest.id)?;
    let content = staging.path().join("plugin");
    fs::rename(&root, &content).map_err(|source| io_error(&root, source))?;
    drop(unpack);
    staging.commit(&manifest, options)
}

/// Download a `.zip`/`.tar.gz` from `url` and install it.
///
/// Only the ring crypto provider is ever used for HTTPS; no other TLS
/// backend is enabled by this crate.
pub fn install_from_url(
    url: &str,
    plugins_dir: &Path,
    options: &InstallOptions,
) -> Result<Installed, HostError> {
    let bytes = download(url)?;
    install_from_archive_bytes(&bytes, plugins_dir, options)
}

/// Remove the installed plugin `id` from `plugins_dir` and return its path.
pub fn uninstall(plugins_dir: &Path, id: &PluginId) -> Result<PathBuf, HostError> {
    let target = plugins_dir.join(id.as_str());
    match fs::metadata(&target) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(HostError::NotInstalled(id.to_string())),
        Err(source) if source.kind() == io::ErrorKind::NotFound => {
            return Err(HostError::NotInstalled(id.to_string()));
        }
        Err(source) => return Err(io_error(&target, source)),
    }
    fs::remove_dir_all(&target).map_err(|source| io_error(&target, source))?;
    Ok(target)
}

pub(crate) fn download(url: &str) -> Result<Vec<u8>, HostError> {
    // Ring is the only provider this crate builds against; installing it as
    // the process default is what ureq's rustls integration needs for HTTPS.
    // The constructor is marked deprecated only because it lacks post-quantum
    // algorithms, and there is no non-deprecated public ring constructor.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut response = ureq::get(url)
        .call()
        .map_err(|source| HostError::Download {
            url: url.to_owned(),
            source,
        })?;
    response
        .body_mut()
        .with_config()
        .limit(MAX_DOWNLOAD_BYTES)
        .read_to_vec()
        .map_err(|source| HostError::Download {
            url: url.to_owned(),
            source,
        })
}

fn ensure_digest(expected: Sha256, found: Sha256) -> Result<(), HostError> {
    if expected == found {
        Ok(())
    } else {
        Err(HostError::ChecksumMismatch {
            expected: expected.to_hex(),
            found: found.to_hex(),
        })
    }
}

fn read_manifest(directory: &Path) -> Result<Manifest, HostError> {
    let path = directory.join(MANIFEST_FILE);
    let text = fs::read_to_string(&path).map_err(|source| io_error(&path, source))?;
    toml::from_str(&text).map_err(|source| HostError::Manifest {
        path: path.clone(),
        source,
    })
}

fn copy_tree(source: &Path, destination: &Path) -> Result<(), HostError> {
    fs::create_dir_all(destination).map_err(|source| io_error(destination, source))?;
    for entry in read_dir_sorted(source)? {
        let from = entry.path();
        let to = destination.join(entry.file_name());
        let file_type = entry
            .file_type()
            .map_err(|source| io_error(&from, source))?;
        if file_type.is_dir() {
            copy_tree(&from, &to)?;
        } else if file_type.is_file() {
            fs::copy(&from, &to).map_err(|source| io_error(&from, source))?;
        } else {
            return Err(HostError::UnsafeEntry {
                entry: from.display().to_string(),
                reason: "symbolic link or special file",
            });
        }
    }
    Ok(())
}

fn extract_archive(bytes: &[u8], destination: &Path) -> Result<(), HostError> {
    if bytes.starts_with(b"PK\x03\x04")
        || bytes.starts_with(b"PK\x05\x06")
        || bytes.starts_with(b"PK\x07\x08")
    {
        extract_zip(bytes, destination)
    } else if bytes.starts_with(&[0x1f, 0x8b]) {
        extract_tar_gz(bytes, destination)
    } else {
        Err(HostError::Archive(
            "not a .zip or .tar.gz archive (unrecognized magic bytes)".into(),
        ))
    }
}

pub(crate) fn extract_zip(bytes: &[u8], destination: &Path) -> Result<(), HostError> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| HostError::Archive(format!("zip: {error}")))?;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| HostError::Archive(format!("zip: {error}")))?;
        let name = entry.name().to_owned();
        if entry.is_symlink() {
            return Err(HostError::UnsafeEntry {
                entry: name,
                reason: "symbolic link",
            });
        }
        if name.contains('\\') {
            // A backslash is a separator on Windows; refuse it everywhere so
            // the check cannot be bypassed on another platform.
            return Err(HostError::UnsafeEntry {
                entry: name,
                reason: "backslash in path",
            });
        }
        if let Some(mode) = entry.unix_mode() {
            let kind = mode & 0o170000;
            if kind != 0 && kind != 0o100000 && kind != 0o040000 {
                return Err(HostError::UnsafeEntry {
                    entry: name,
                    reason: "special file",
                });
            }
        }
        let Some(relative) = safe_relative_path(Path::new(&name))? else {
            continue;
        };
        let output = destination.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&output).map_err(|source| io_error(&output, source))?;
        } else {
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent).map_err(|source| io_error(parent, source))?;
            }
            let mut file = fs::File::create(&output).map_err(|source| io_error(&output, source))?;
            io::copy(&mut entry, &mut file).map_err(|source| io_error(&output, source))?;
        }
    }
    Ok(())
}

fn extract_tar_gz(bytes: &[u8], destination: &Path) -> Result<(), HostError> {
    let decoder = flate2::read::GzDecoder::new(Cursor::new(bytes));
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|error| HostError::Archive(format!("tar: {error}")))?;
    for entry in entries {
        let mut entry = entry.map_err(|error| HostError::Archive(format!("tar: {error}")))?;
        let path = entry
            .path()
            .map_err(|error| HostError::Archive(format!("tar: {error}")))?
            .into_owned();
        let kind = entry.header().entry_type();
        if kind.is_symlink() || kind.is_hard_link() {
            return Err(HostError::UnsafeEntry {
                entry: path.display().to_string(),
                reason: "link",
            });
        }
        if !kind.is_file() && !kind.is_dir() {
            return Err(HostError::UnsafeEntry {
                entry: path.display().to_string(),
                reason: "special file",
            });
        }
        let Some(relative) = safe_relative_path(&path)? else {
            continue;
        };
        let output = destination.join(relative);
        if kind.is_dir() {
            fs::create_dir_all(&output).map_err(|source| io_error(&output, source))?;
        } else {
            if let Some(parent) = output.parent() {
                fs::create_dir_all(parent).map_err(|source| io_error(parent, source))?;
            }
            let mut file = fs::File::create(&output).map_err(|source| io_error(&output, source))?;
            io::copy(&mut entry, &mut file).map_err(|source| io_error(&output, source))?;
        }
    }
    Ok(())
}

/// Reject absolute paths, `..` and Windows prefixes. `Ok(None)` means the
/// entry is the archive root itself (`.` or `./`) and can be skipped.
fn safe_relative_path(path: &Path) -> Result<Option<PathBuf>, HostError> {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(HostError::UnsafeEntry {
                    entry: path.display().to_string(),
                    reason: "absolute path or `..`",
                });
            }
        }
    }
    if clean.as_os_str().is_empty() {
        Ok(None)
    } else {
        Ok(Some(clean))
    }
}

/// The directory holding `plugin.toml`: the unpacked root itself or its
/// single top-level directory.
fn content_root(extracted: &Path) -> Result<PathBuf, HostError> {
    if extracted.join(MANIFEST_FILE).is_file() {
        return Ok(extracted.to_path_buf());
    }
    let mut entries = read_dir_sorted(extracted)?;
    if entries.len() == 1 {
        let only = entries.pop().expect("one entry").path();
        if only.is_dir() && only.join(MANIFEST_FILE).is_file() {
            return Ok(only);
        }
    }
    Err(HostError::MissingManifest {
        path: extracted.to_path_buf(),
        file: MANIFEST_FILE,
    })
}

fn read_dir_sorted(directory: &Path) -> Result<Vec<fs::DirEntry>, HostError> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(directory).map_err(|source| io_error(directory, source))? {
        entries.push(entry.map_err(|source| io_error(directory, source))?);
    }
    entries.sort_by_key(fs::DirEntry::file_name);
    Ok(entries)
}

fn path_label(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn io_error(path: &Path, source: io::Error) -> HostError {
    HostError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// A temporary sibling of the final plugin directory, removed on drop unless
/// the install committed it.
struct Staging {
    plugins_dir: PathBuf,
    directory: PathBuf,
}

impl Staging {
    fn new(plugins_dir: &Path, label: &PluginId) -> Result<Self, HostError> {
        Self::with_label(plugins_dir, label.as_str())
    }

    fn with_label(plugins_dir: &Path, label: &str) -> Result<Self, HostError> {
        fs::create_dir_all(plugins_dir).map_err(|source| io_error(plugins_dir, source))?;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let directory = plugins_dir.join(format!("{TEMP_PREFIX}{label}-{number}"));
            match fs::create_dir(&directory) {
                Ok(()) => {
                    return Ok(Self {
                        plugins_dir: plugins_dir.to_path_buf(),
                        directory,
                    });
                }
                Err(source) if source.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(source) => return Err(io_error(&directory, source)),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.directory
    }

    /// Swap the staged `plugin` directory into `plugins_dir/<id>`.
    fn commit(self, manifest: &Manifest, options: &InstallOptions) -> Result<Installed, HostError> {
        if options.wasm_only && manifest.sidecar.is_some() {
            return Err(HostError::SidecarNotAllowed {
                plugin: manifest.id.to_string(),
            });
        }
        let target = self.plugins_dir.join(manifest.id.as_str());
        let content = self.directory.join("plugin");
        let exists = target.exists();
        if exists && !options.overwrite {
            return Err(HostError::AlreadyInstalled {
                id: manifest.id.to_string(),
                path: target,
            });
        }
        let backup = if exists {
            let backup = unique_path(&self.plugins_dir, BACKUP_PREFIX, manifest.id.as_str());
            fs::rename(&target, &backup).map_err(|source| io_error(&target, source))?;
            Some(backup)
        } else {
            None
        };
        if let Err(source) = fs::rename(&content, &target) {
            if let Some(backup) = &backup {
                let _ = fs::rename(backup, &target);
            }
            return Err(io_error(&content, source));
        }
        if !options.keep_backup
            && let Some(backup) = &backup
        {
            // The new version is in place; a leftover backup is only junk.
            let _ = fs::remove_dir_all(backup);
        }
        Ok(Installed {
            id: manifest.id.clone(),
            path: target,
            version: manifest.version.clone(),
            backup: if options.keep_backup { backup } else { None },
        })
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn unique_path(plugins_dir: &Path, prefix: &str, label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let candidate = plugins_dir.join(format!("{prefix}{label}-{number}"));
        if !candidate.exists() {
            return candidate;
        }
    }
}
