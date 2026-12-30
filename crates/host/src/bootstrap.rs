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
    pub channel: String,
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
    pub runtime: String,
    #[serde(default)]
    pub abi: Option<u32>,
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

/// What [`ensure_core`] installed (or found already installed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreInstall {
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
    #[error("catalog has no `core` package")]
    MissingCorePackage,
    #[error("ui package has no https url")]
    InsecureUrl,
    #[error("ui package size mismatch: expected {expected} bytes, got {found}")]
    SizeMismatch { expected: u64, found: u64 },
    #[error("sha256 mismatch for ui package: expected {expected}, got {found}")]
    ChecksumMismatch { expected: String, found: String },
    #[error("ui archive has no index.html at its root")]
    MissingIndex,
    #[error("core package: {0}")]
    Core(String),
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

/// Fetch the pinned `ui` package from the v2 catalog and install it even when
/// a live UI already exists. The replaced `current/` is kept as `previous/`
/// so a bad update can be rolled back, and the reload counter is bumped.
pub fn update_ui(ui_dir: &Path, catalog_url: &str) -> Result<UiInstall, BootstrapError> {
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
    let installed = install_ui_package(ui_dir, package)?;
    let _ = crate::ui_store::bump_reload(ui_dir);
    Ok(installed)
}

/// Ensure a live core (`<core_dir>/current/core.toml` + `core.wasm`) exists,
/// downloading the pinned `core` package from the v2 catalog when it does not.
///
/// A live core that already validates is never replaced here: updates go
/// through `candidate/` and [`crate::core_store::activate_candidate`], which
/// keeps `previous/` for rollback. This is the first-boot installer behind
/// `core_control install` and the Android boot gate.
pub fn ensure_core(core_dir: &Path, catalog_url: &str) -> Result<CoreInstall, BootstrapError> {
    if let Ok((manifest, _wasm)) = crate::core_store::live_module(core_dir) {
        return Ok(CoreInstall {
            version: manifest.version,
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
    let package = core_package(&catalog)?;
    install_core_package(core_dir, package)
}

/// Fetch the pinned `core` package from the v2 catalog and stage and activate
/// it even when a live core already exists. The replaced `current/` is kept as
/// `previous/` for rollback.
pub fn update_core(core_dir: &Path, catalog_url: &str) -> Result<CoreInstall, BootstrapError> {
    let catalog_url = match catalog_url.trim() {
        "" => DEFAULT_CATALOG_URL,
        url => url,
    };
    let catalog = fetch_catalog(catalog_url)?;
    let package = core_package(&catalog)?;
    install_core_package(core_dir, package)
}

fn core_package(catalog: &CatalogV2) -> Result<&CatalogPackage, BootstrapError> {
    catalog
        .packages
        .iter()
        .find(|package| package.kind == "core" && package.id == crate::core_store::CORE_PACKAGE_ID)
        .ok_or(BootstrapError::MissingCorePackage)
}

fn install_core_package(
    core_dir: &Path,
    package: &CatalogPackage,
) -> Result<CoreInstall, BootstrapError> {
    if !package.is_wasm() {
        return Err(BootstrapError::Core(format!(
            "package uses unsupported runtime `{}`",
            package.runtime_kind()
        )));
    }
    if let Some(abi) = package.abi
        && abi != crate::core_store::CORE_ABI_VERSION
    {
        return Err(BootstrapError::Core(format!(
            "package targets ABI {abi}, this host supports ABI {}",
            crate::core_store::CORE_ABI_VERSION
        )));
    }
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
    let actual = installer::hash_bytes(&bytes);
    if actual != expected {
        return Err(BootstrapError::ChecksumMismatch {
            expected: expected.to_hex(),
            found: actual.to_hex(),
        });
    }
    crate::core_store::stage_candidate(core_dir, &bytes, crate::HOST_VERSION)
        .map_err(|error| BootstrapError::Core(error.to_string()))?;
    let activated = crate::core_store::activate_candidate(core_dir)
        .map_err(|error| BootstrapError::Core(error.to_string()))?;
    let version = activated
        .get("manifest")
        .and_then(|manifest| manifest.get("version"))
        .and_then(|version| version.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| package.version.clone());
    Ok(CoreInstall {
        version,
        sha256: expected.to_hex(),
        bytes: bytes.len(),
        already_installed: false,
    })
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
    let previous = ui_dir.join(crate::ui_store::PREVIOUS);
    fs::create_dir_all(ui_dir).map_err(|source| io_at(ui_dir, source))?;
    let previous_counter = fs::read_to_string(ui_dir.join("version"))
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let had_current = current.exists();
    if had_current {
        remove_any(&previous).map_err(|source| io_at(&previous, source))?;
        fs::rename(&current, &previous).map_err(|source| io_at(&current, source))?;
    }
    if let Err(source) = fs::rename(&content, &current) {
        if had_current {
            let _ = fs::rename(&previous, &current);
        }
        return Err(io_at(&current, source));
    }
    if had_current {
        let _ = fs::write(ui_dir.join("prev_ver"), format!("{previous_counter}\n"));
    } else {
        let _ = fs::remove_file(ui_dir.join("prev_ver"));
    }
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

impl CatalogPackage {
    /// The package runtime kind; catalogs written before `runtime` existed
    /// omit it and default to `wasm`.
    pub fn runtime_kind(&self) -> &str {
        if self.runtime.is_empty() {
            "wasm"
        } else {
            &self.runtime
        }
    }

    /// Whether this package runs as a WASM module (the only runtime Android
    /// accepts).
    pub fn is_wasm(&self) -> bool {
        self.runtime_kind() == "wasm"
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

    fn core_package_entry(runtime: &str, abi: Option<u32>, url: &str) -> CatalogPackage {
        CatalogPackage {
            kind: "core".to_string(),
            id: "core".to_string(),
            name: "AI Shop Core".to_string(),
            version: "1.2.3".to_string(),
            roles: Vec::new(),
            requires: Vec::new(),
            runtime: runtime.to_string(),
            abi,
            size: 0,
            sha256: "0".repeat(64),
            url: url.to_string(),
        }
    }

    #[test]
    fn ensure_core_is_a_noop_when_already_installed() {
        let temp = tempdir().unwrap();
        let core_dir = temp.path().join("core");
        let current = core_dir.join("current");
        fs::create_dir_all(&current).unwrap();
        fs::write(
            current.join("core.toml"),
            "id = \"core\"\nname = \"AI Shop Core\"\nversion = \"2.4.6\"\nabi = 1\nhost_min = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(current.join("core.wasm"), b"\0asm\x01\x00\x00\x00").unwrap();
        let result = ensure_core(&core_dir, "http://insecure.test/catalog.json").unwrap();
        assert!(result.already_installed);
        assert_eq!(result.version, "2.4.6");
        assert_eq!(result.bytes, 0);
    }

    #[test]
    fn catalog_must_carry_a_core_package() {
        let only_ui = CatalogV2 {
            schema: 2,
            channel: String::new(),
            packages: vec![CatalogPackage {
                kind: "ui".to_string(),
                id: "ui".to_string(),
                name: "UI".to_string(),
                version: "1.0.0".to_string(),
                roles: Vec::new(),
                requires: Vec::new(),
                runtime: "wasm".to_string(),
                abi: None,
                size: 0,
                sha256: "0".repeat(64),
                url: "https://example.test/ui.zip".to_string(),
            }],
        };
        assert!(matches!(
            core_package(&only_ui),
            Err(BootstrapError::MissingCorePackage)
        ));
        let with_core = CatalogV2 {
            packages: vec![core_package_entry(
                "wasm",
                Some(1),
                "https://example.test/core.zip",
            )],
            ..only_ui
        };
        let package = core_package(&with_core).unwrap();
        assert_eq!(package.version, "1.2.3");
    }

    #[test]
    fn core_package_validation_rejects_bad_runtime_abi_and_url_before_download() {
        let temp = tempdir().unwrap();
        let core_dir = temp.path().join("core");

        let sidecar = core_package_entry("sidecar", Some(1), "https://example.test/core.zip");
        let error = install_core_package(&core_dir, &sidecar).unwrap_err();
        assert!(matches!(error, BootstrapError::Core(_)), "{error}");
        assert!(error.to_string().contains("unsupported runtime"));

        let wrong_abi = core_package_entry("wasm", Some(99), "https://example.test/core.zip");
        let error = install_core_package(&core_dir, &wrong_abi).unwrap_err();
        assert!(matches!(error, BootstrapError::Core(_)), "{error}");
        assert!(error.to_string().contains("ABI 99"));

        let plain_http = core_package_entry("wasm", Some(1), "http://example.test/core.zip");
        let error = install_core_package(&core_dir, &plain_http).unwrap_err();
        assert!(matches!(error, BootstrapError::InsecureUrl), "{error}");
    }
}
