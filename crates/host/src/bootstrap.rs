//! First-boot bootstrap for the editable UI package.
//!
//! On a fresh install the APK carries only the thin shell and `boot.html`.
//! The native host fetches the v2 catalog, pins the `ui` package by SHA-256,
//! downloads `ui.zip`, verifies it and unpacks it into `<filesDir>/ui`.
//! The swap is atomic: the previous directory stays in place until the new
//! archive has been fully verified and extracted beside it.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::installer::{self, Sha256};

/// Default location of the rolling `catalog-v2.json` release asset.
pub const DEFAULT_CATALOG_URL: &str =
    "https://github.com/hossien91/rust-ai-shop/releases/download/plugins/catalog-v2.json";

/// The id of the built-in UI package in the v2 catalog.
pub const UI_PACKAGE_ID: &str = "ui";

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// `catalog-v2.json`: one list of typed packages (`ui`, `plugin`, ...).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogV2 {
    pub schema: u32,
    #[serde(default)]
    pub packages: Vec<CatalogPackage>,
}

/// One package entry of the v2 catalog.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogPackage {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub requires: Vec<String>,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub url: String,
}

/// What [`ensure_ui`] installed (or found already installed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiInstall {
    pub version: String,
    pub sha256: String,
    pub bytes: usize,
    pub already_installed: bool,
}

#[derive(Debug, Error)]
pub enum BootstrapError {
    #[error("invalid catalog: {0}")]
    Catalog(String),
    #[error("catalog has no `ui` package")]
    MissingUiPackage,
    #[error("ui package has no https url")]
    InsecureUrl,
    #[error("ui package size mismatch: expected {expected} bytes, got {found}")]
    SizeMismatch { expected: u64, found: u64 },
    #[error("sha256 mismatch for ui package: expected {expected}, got {found}")]
    ChecksumMismatch { expected: String, found: String },
    #[error("ui archive has no index.html at its root")]
    MissingIndex,
    #[error("ui package is missing a valid `{0}` field")]
    InvalidPackage(&'static str),
    #[error("reading/writing {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Installer(#[from] crate::HostError),
}

/// Parse and validate a v2 catalog. A v1 catalog (`schema: 1`) is rejected so
/// a misconfigured URL cannot silently look like a usable bootstrap source.
pub fn parse_catalog(bytes: &[u8]) -> Result<CatalogV2, BootstrapError> {
    let catalog: CatalogV2 = serde_json::from_slice(bytes)
        .map_err(|error| BootstrapError::Catalog(format!("invalid JSON: {error}")))?;
    if catalog.schema != 2 {
        return Err(BootstrapError::Catalog(format!(
            "unsupported schema {} (expected 2)",
            catalog.schema
        )));
    }
    Ok(catalog)
}

/// Fetch and validate a v2 catalog from an https URL.
pub fn fetch_catalog(url: &str) -> Result<CatalogV2, BootstrapError> {
    if !url.starts_with("https://") {
        return Err(BootstrapError::InsecureUrl);
    }
    let bytes = installer::download(url)?;
    parse_catalog(&bytes)
}

/// Ensure the live UI (`<ui_dir>/current/index.html`) exists, downloading the
/// pinned `ui` package from the v2 catalog when it does not.
pub fn ensure_ui(ui_dir: &Path, catalog_url: &str) -> Result<UiInstall, BootstrapError> {
    if live_ui_present(ui_dir) {
        return Ok(UiInstall {
            version: installed_version(ui_dir),
            sha256: String::new(),
            bytes: 0,
            already_installed: true,
        });
    }

    let catalog_url = match catalog_url.trim() {
        "" => DEFAULT_CATALOG_URL,
        url => url,
    };
    let catalog = fetch_catalog(catalog_url)?;
    let package = catalog
        .packages
        .iter()
        .find(|package| package.kind == "ui" && package.id == UI_PACKAGE_ID)
        .ok_or(BootstrapError::MissingUiPackage)?;
    install_ui_package(ui_dir, package)
}

fn install_ui_package(
    ui_dir: &Path,
    package: &CatalogPackage,
) -> Result<UiInstall, BootstrapError> {
    if !package.url.starts_with("https://") {
        return Err(BootstrapError::InsecureUrl);
    }
    let expected =
        Sha256::parse_hex(&package.sha256).map_err(|_| BootstrapError::InvalidPackage("sha256"))?;
    let bytes = installer::download(&package.url)?;
    if package.size != 0 && bytes.len() as u64 != package.size {
        return Err(BootstrapError::SizeMismatch {
            expected: package.size,
            found: bytes.len() as u64,
        });
    }
    let installed = install_ui_archive(&bytes, ui_dir, Some(expected))?;
    Ok(UiInstall {
        version: if installed.version.is_empty() {
            package.version.clone()
        } else {
            installed.version
        },
        sha256: expected.to_hex(),
        bytes: bytes.len(),
        already_installed: false,
    })
}

/// Verify an archive against `expected` (when given) and atomically replace
/// `ui_dir` with its contents.
///
/// The archive must contain `index.html` at its root (a single wrapping
/// directory is tolerated). Extraction rejects absolute paths, `..`,
/// backslashes, symlinks and special files through the installer's safe
/// unzip. On any failure the currently installed UI directory is untouched.
pub fn install_ui_archive(
    bytes: &[u8],
    ui_dir: &Path,
    expected: Option<Sha256>,
) -> Result<UiInstall, BootstrapError> {
    let actual = installer::hash_bytes(bytes);
    if let Some(expected) = expected {
        if actual != expected {
            return Err(BootstrapError::ChecksumMismatch {
                expected: expected.to_hex(),
                found: actual.to_hex(),
            });
        }
    }

    let parent = ui_dir.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|source| io_at(parent, source))?;
    let staging_path = parent.join(format!(
        ".ui-stage-{}-{}",
        std::process::id(),
        STAGING_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&staging_path).map_err(|source| io_at(&staging_path, source))?;
    let _staging = Staging(staging_path.clone());

    installer::extract_zip(bytes, &staging_path)?;

    let content = find_content_root(&staging_path)?;
    let version = read_theme_version(&content).unwrap_or_default();

    let current = ui_dir.join(crate::ui_store::CURRENT);
    let backup = parent.join(format!(
        ".ui-old-{}-{}",
        std::process::id(),
        STAGING_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(ui_dir).map_err(|source| io_at(ui_dir, source))?;
    let had_previous = current.exists();
    if had_previous {
        fs::rename(&current, &backup).map_err(|source| io_at(&current, source))?;
    }
    if let Err(source) = fs::rename(&content, &current) {
        if had_previous {
            let _ = fs::rename(&backup, &current);
        }
        return Err(io_at(&current, source));
    }
    if had_previous {
        let _ = remove_any(&backup);
    }
    let previous_counter = fs::read_to_string(ui_dir.join("version"))
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let next_counter = if previous_counter == 0 {
        1
    } else {
        previous_counter + 1
    };
    let _ = fs::write(ui_dir.join("version"), format!("{next_counter}\n"));

    Ok(UiInstall {
        version,
        sha256: actual.to_hex(),
        bytes: bytes.len(),
        already_installed: false,
    })
}

/// Whether the live UI directory has an `index.html` (either the current
/// layout or the older flat layout).
fn live_ui_present(ui_dir: &Path) -> bool {
    ui_dir
        .join(crate::ui_store::CURRENT)
        .join("index.html")
        .is_file()
        || ui_dir.join("index.html").is_file()
}

fn installed_version(ui_dir: &Path) -> String {
    let current = ui_dir.join(crate::ui_store::CURRENT);
    let live = if current.join("index.html").is_file() {
        current
    } else {
        ui_dir.to_path_buf()
    };
    read_theme_version(&live)
        .or_else(|| {
            fs::read_to_string(ui_dir.join("version"))
                .ok()
                .map(|text| text.trim().to_owned())
                .filter(|text| !text.is_empty())
        })
        .unwrap_or_default()
}

fn find_content_root(staging: &Path) -> Result<PathBuf, BootstrapError> {
    if staging.join("index.html").is_file() {
        return Ok(staging.to_path_buf());
    }
    let entries = fs::read_dir(staging).map_err(|source| io_at(staging, source))?;
    let mut only_child: Option<PathBuf> = None;
    for entry in entries {
        let entry = entry.map_err(|source| io_at(staging, source))?;
        if only_child.is_some() {
            return Err(BootstrapError::MissingIndex);
        }
        only_child = Some(entry.path());
    }
    match only_child {
        Some(child) if child.is_dir() && child.join("index.html").is_file() => Ok(child),
        _ => Err(BootstrapError::MissingIndex),
    }
}

fn read_theme_version(root: &Path) -> Option<String> {
    let text = fs::read(root.join("theme.json")).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&text).ok()?;
    value
        .get("version")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

fn remove_any(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn io_at(path: &Path, source: io::Error) -> BootstrapError {
    BootstrapError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Remove the staging directory whether the install succeeded or failed.
struct Staging(PathBuf);

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use tempfile::tempdir;
    use zip::write::SimpleFileOptions;

    use super::*;

    fn zip_with(entries: &[(&str, &str)]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, content) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(content.as_bytes()).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn ui_zip(version: &str, extra: &[(&str, &str)]) -> Vec<u8> {
        let theme = format!("{{\"version\":\"{version}\"}}");
        let mut entries = vec![
            ("index.html", "<!doctype html><title>ui</title>"),
            ("theme.json", theme.as_str()),
        ];
        entries.extend_from_slice(extra);
        zip_with(&entries)
    }

    #[test]
    fn catalog_requires_schema_2_and_parses_packages() {
        let v2 = br#"{"schema":2,"packages":[{"kind":"ui","id":"ui","version":"1.0.0","sha256":"aa","url":"https://example.test/ui.zip"}]}"#;
        let catalog = parse_catalog(v2).unwrap();
        assert_eq!(catalog.schema, 2);
        assert_eq!(catalog.packages.len(), 1);
        assert_eq!(catalog.packages[0].kind, "ui");

        let v1 = br#"{"schema":1,"plugins":[]}"#;
        assert!(parse_catalog(v1).is_err());
        assert!(parse_catalog(b"not json").is_err());
    }

    #[test]
    fn fetch_rejects_plain_http_before_any_network_call() {
        assert!(matches!(
            fetch_catalog("http://example.test/catalog-v2.json"),
            Err(BootstrapError::InsecureUrl)
        ));
    }

    #[test]
    fn installs_and_replaces_ui_atomically() {
        let temp = tempdir().unwrap();
        let ui_dir = temp.path().join("ui");
        let first = ui_zip("1.0.0", &[("old-marker.txt", "old")]);
        let digest = installer::hash_bytes(&first);
        let installed = install_ui_archive(&first, &ui_dir, Some(digest)).unwrap();
        assert_eq!(installed.version, "1.0.0");
        assert_eq!(installed.sha256, digest.to_hex());
        let current = ui_dir.join("current");
        assert!(current.join("index.html").is_file());
        assert!(current.join("old-marker.txt").is_file());
        assert_eq!(
            fs::read_to_string(ui_dir.join("version")).unwrap().trim(),
            "1"
        );

        let second = ui_zip("2.0.0", &[("app.js", "export {};")]);
        let installed = install_ui_archive(&second, &ui_dir, None).unwrap();
        assert_eq!(installed.version, "2.0.0");
        assert!(current.join("app.js").is_file());
        assert!(!current.join("old-marker.txt").exists());
        assert_eq!(
            fs::read_to_string(ui_dir.join("version")).unwrap().trim(),
            "2"
        );
        // No staging directories are left behind.
        let leftovers: Vec<_> = fs::read_dir(temp.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".ui-"))
            .collect();
        assert!(leftovers.is_empty(), "leftovers: {leftovers:?}");
    }

    #[test]
    fn bad_checksum_leaves_existing_ui_untouched() {
        let temp = tempdir().unwrap();
        let ui_dir = temp.path().join("ui");
        fs::create_dir_all(&ui_dir).unwrap();
        fs::write(ui_dir.join("marker.txt"), "keep me").unwrap();

        let archive = ui_zip("1.0.0", &[]);
        let wrong = Sha256::from_bytes([0u8; 32]);
        let error = install_ui_archive(&archive, &ui_dir, Some(wrong)).unwrap_err();
        assert!(matches!(error, BootstrapError::ChecksumMismatch { .. }));
        assert_eq!(
            fs::read_to_string(ui_dir.join("marker.txt")).unwrap(),
            "keep me"
        );
        assert!(!ui_dir.join("index.html").exists());
    }

    #[test]
    fn traversal_archive_is_rejected_without_touching_the_ui_dir() {
        let temp = tempdir().unwrap();
        let ui_dir = temp.path().join("ui");
        fs::create_dir_all(&ui_dir).unwrap();
        fs::write(ui_dir.join("marker.txt"), "keep me").unwrap();

        let archive = zip_with(&[
            ("index.html", "<!doctype html>"),
            ("../escape.txt", "escaped"),
        ]);
        let error = install_ui_archive(&archive, &ui_dir, None).unwrap_err();
        assert!(matches!(
            error,
            BootstrapError::Installer(crate::HostError::UnsafeEntry { .. })
        ));
        assert!(!temp.path().join("escape.txt").exists());
        assert_eq!(
            fs::read_to_string(ui_dir.join("marker.txt")).unwrap(),
            "keep me"
        );
    }

    #[test]
    fn archive_without_index_is_rejected() {
        let temp = tempdir().unwrap();
        let ui_dir = temp.path().join("ui");
        let archive = zip_with(&[("theme.json", "{\"version\":\"1.0.0\"}")]);
        let error = install_ui_archive(&archive, &ui_dir, None).unwrap_err();
        assert!(matches!(error, BootstrapError::MissingIndex));
        assert!(!ui_dir.exists());
    }

    #[test]
    fn ensure_ui_is_a_noop_when_already_installed() {
        let temp = tempdir().unwrap();
        let ui_dir = temp.path().join("ui");
        let current = ui_dir.join("current");
        fs::create_dir_all(&current).unwrap();
        fs::write(current.join("index.html"), "<!doctype html>").unwrap();
        fs::write(current.join("theme.json"), r#"{"version":"9.9.9"}"#).unwrap();
        let result = ensure_ui(&ui_dir, "http://insecure.test/catalog.json").unwrap();
        assert!(result.already_installed);
        assert_eq!(result.version, "9.9.9");
    }
}
