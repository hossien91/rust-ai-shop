//! Filesystem side of plugin lifecycle: enable/disable, in-place update and
//! listing. The kernel decides *whether* an operation is legal; this module
//! owns the disk layout and never rebuilds the host.
//!
//! Layout under the plugins directory:
//!
//! ```text
//! plugins/
//!   <id>/plugin.toml     the manifest, source of truth for a plugin
//!   plugins.lock         JSON state: enabled flag and installed version+hash
//! ```
//!
//! `plugin.toml` is authoritative for what a plugin *is*; `plugins.lock`
//! records what the operator did with it (enabled/disabled) and which exact
//! manifest bytes were installed (version + sha256 hash). A plugin directory
//! without an entry in the lock file is treated as enabled.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use kernel::{Manifest, PluginId};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{HostError, MANIFEST_FILE};

/// File name of the JSON state file inside the plugins directory.
pub const STATE_FILE: &str = "plugins.lock";

/// One plugin as found on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPlugin {
    pub id: PluginId,
    pub version: Version,
    pub enabled: bool,
    pub path: PathBuf,
}

/// Persisted lifecycle state of one plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginStateEntry {
    pub version: Version,
    /// SHA-256 of the installed `plugin.toml`, lowercase hex.
    pub manifest_hash: String,
    pub enabled: bool,
}

/// The `plugins.lock` file: plugin id -> persisted state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginStateFile {
    #[serde(default)]
    pub plugins: BTreeMap<String, PluginStateEntry>,
}

impl PluginStateFile {
    pub fn load(plugins_dir: &Path) -> Result<Self, HostError> {
        let path = plugins_dir.join(STATE_FILE);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(source) => return Err(HostError::Io { path, source }),
        };
        serde_json::from_str(&text).map_err(|source| HostError::State {
            path: path.clone(),
            source,
        })
    }

    pub fn save(&self, plugins_dir: &Path) -> Result<(), HostError> {
        fs::create_dir_all(plugins_dir).map_err(|source| HostError::Io {
            path: plugins_dir.to_path_buf(),
            source,
        })?;
        let path = plugins_dir.join(STATE_FILE);
        let text = serde_json::to_string_pretty(self).map_err(|source| HostError::State {
            path: path.clone(),
            source,
        })?;
        let temporary = path.with_extension("lock.tmp");
        write_file(&temporary, text.as_bytes())?;
        fs::rename(&temporary, &path).map_err(|source| HostError::Io { path, source })
    }

    pub fn entry(&self, plugin: &PluginId) -> Option<&PluginStateEntry> {
        self.plugins.get(plugin.as_str())
    }

    pub fn enabled(&self, plugin: &PluginId) -> bool {
        self.entry(plugin).is_none_or(|entry| entry.enabled)
    }

    /// Drop a plugin's record after it was uninstalled.
    pub fn forget(&mut self, plugin: &PluginId) {
        self.plugins.remove(plugin.as_str());
    }
}

/// Lowercase hex SHA-256 of `bytes`.
pub fn manifest_hash(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), HostError> {
    fs::write(path, bytes).map_err(|source| HostError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn read_manifest_at(directory: &Path) -> Result<(Manifest, Vec<u8>), HostError> {
    let path = directory.join(MANIFEST_FILE);
    let bytes = fs::read(&path).map_err(|source| HostError::Io {
        path: path.clone(),
        source,
    })?;
    let text = String::from_utf8(bytes.clone()).map_err(|source| HostError::Io {
        path: path.clone(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, source),
    })?;
    let manifest: Manifest = toml::from_str(&text).map_err(|source| HostError::Manifest {
        path: path.clone(),
        source,
    })?;
    Ok((manifest, bytes))
}

fn plugin_dir(plugins_dir: &Path, plugin: &PluginId) -> PathBuf {
    plugins_dir.join(plugin.as_str())
}

fn missing_plugin(plugins_dir: &Path, plugin: &PluginId) -> HostError {
    HostError::PluginNotInstalled {
        plugin: plugin.to_string(),
        path: plugin_dir(plugins_dir, plugin),
    }
}

/// Enable or disable an installed plugin on disk. The manifest stays where it
/// is; only the `enabled` flag in `plugins.lock` changes. Returns whether the
/// flag actually changed.
pub fn set_enabled(
    plugins_dir: &Path,
    plugin: &PluginId,
    enabled: bool,
) -> Result<bool, HostError> {
    let directory = plugin_dir(plugins_dir, plugin);
    let (manifest, bytes) = read_manifest_at(&directory).map_err(|error| match error {
        HostError::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound => {
            missing_plugin(plugins_dir, plugin)
        }
        other => other,
    })?;
    let mut state = PluginStateFile::load(plugins_dir)?;
    let hash = manifest_hash(&bytes);
    let entry = state
        .plugins
        .entry(plugin.as_str().to_owned())
        .or_insert_with(|| PluginStateEntry {
            version: manifest.version.clone(),
            manifest_hash: hash.clone(),
            enabled: true,
        });
    // Keep the recorded version/hash honest if the manifest changed on disk.
    entry.version = manifest.version.clone();
    entry.manifest_hash = hash;
    let changed = entry.enabled != enabled;
    entry.enabled = enabled;
    state.save(plugins_dir)?;
    Ok(changed)
}

/// The installed version of a plugin, as recorded in `plugins.lock` and
/// checked against its `plugin.toml`. `None` when the plugin is not installed.
pub fn current_version(
    plugins_dir: &Path,
    plugin: &PluginId,
) -> Result<Option<Version>, HostError> {
    let directory = plugin_dir(plugins_dir, plugin);
    if !directory.join(MANIFEST_FILE).is_file() {
        return Ok(None);
    }
    let (manifest, _) = read_manifest_at(&directory)?;
    Ok(Some(manifest.version))
}

/// Refuse an update that would break an installed dependent or drop a
/// provided service. A fresh install (nothing installed under the id) always
/// passes.
fn check_compatible(plugins_dir: &Path, updated: &Manifest) -> Result<(), HostError> {
    let installed = list_installed(plugins_dir)?;
    let Some(current) = installed.iter().find(|plugin| plugin.id == updated.id) else {
        return Ok(());
    };
    let (current_manifest, _) = read_manifest_at(&current.path)?;
    let reject = |reason: String| HostError::UpdateRejected {
        plugin: updated.id.to_string(),
        reason,
    };

    for service in current_manifest.provides.keys() {
        if !updated.provides.contains_key(service) {
            return Err(reject(format!(
                "service `{service}` was provided before and cannot disappear"
            )));
        }
    }

    for dependent in &installed {
        if dependent.id == updated.id {
            continue;
        }
        let (dependent_manifest, _) = read_manifest_at(&dependent.path)?;
        for (service, required) in &dependent_manifest.requires {
            let was_ok = current_manifest
                .provides
                .get(service)
                .is_some_and(|version| required.matches(version));
            let is_ok = updated
                .provides
                .get(service)
                .is_some_and(|version| required.matches(version));
            if (was_ok || is_ok) && !is_ok {
                let offered = updated
                    .provides
                    .get(service)
                    .map_or("nothing".to_string(), |version| version.to_string());
                return Err(reject(format!(
                    "dependent `{}` requires `{service}` {required} but the new manifest provides {offered}",
                    dependent.id
                )));
            }
        }
    }
    Ok(())
}

/// Install or update the plugin found in `source` into `plugins_dir`.
///
/// Before touching anything the update is checked against the plugins already
/// installed: every dependent whose `requires` range is satisfied by the
/// current provider must still be satisfied by the new manifest, and every
/// service the current plugin provides must still be provided. This is the
/// same compatibility rule the kernel enforces in
/// [`kernel::Registry::replace_manifest`], applied here so a filesystem update
/// is refused early with a clear error.
///
/// The new directory is written as a temporary sibling (`<id>.new`), the old
/// one is moved to `<id>.previous-<version>` and the new one renamed into
/// place. The previous copy is kept until the new version is recorded in
/// `plugins.lock`, then deleted; if anything fails the old directory is moved
/// back and the error returned. The enabled flag survives the update, and the
/// state file records the new version and manifest hash.
pub fn update_from_dir(source: &Path, plugins_dir: &Path) -> Result<InstalledPlugin, HostError> {
    let (manifest, bytes) = read_manifest_at(source)?;
    let id = manifest.id.clone();
    let new_version = manifest.version.clone();
    let hash = manifest_hash(&bytes);

    check_compatible(plugins_dir, &manifest)?;

    fs::create_dir_all(plugins_dir).map_err(|source| HostError::Io {
        path: plugins_dir.to_path_buf(),
        source,
    })?;

    let target = plugin_dir(plugins_dir, &id);
    let staging = plugins_dir.join(format!("{id}.new"));

    // Recover from an interrupted earlier run: if the plugin directory is
    // gone but a `.previous-*` copy exists, the old install is restored
    // before anything else happens.
    let leftovers = previous_dirs(plugins_dir, &id)?;
    if !target.is_dir() {
        if let Some(orphan) = leftovers.first() {
            fs::rename(orphan, &target).map_err(|source| HostError::Io {
                path: target.clone(),
                source,
            })?;
        }
    }
    let previous = plugins_dir.join(format!(
        "{id}.previous-{}",
        current_version(plugins_dir, &id)
            .ok()
            .flatten()
            .unwrap_or_else(|| new_version.clone())
    ));

    // Clean leftovers of an interrupted run, then stage a full copy.
    remove_dir_if_exists(&staging)?;
    for leftover in previous_dirs(plugins_dir, &id)? {
        remove_dir_if_exists(&leftover)?;
    }
    copy_dir(source, &staging)?;

    // Read the staged manifest back: the copy must be complete and parse.
    if read_manifest_at(&staging).is_err() {
        remove_dir_if_exists(&staging)?;
        return Err(HostError::InvalidUpdateSource {
            path: source.to_path_buf(),
            reason: "staged copy has no readable plugin.toml".into(),
        });
    }

    let had_previous = target.is_dir();
    if had_previous {
        fs::rename(&target, &previous).map_err(|source| HostError::Io {
            path: target.clone(),
            source,
        })?;
    }
    if let Err(source) = fs::rename(&staging, &target) {
        if had_previous {
            let _ = fs::rename(&previous, &target);
        }
        let _ = remove_dir_if_exists(&staging);
        return Err(HostError::Io {
            path: target,
            source,
        });
    }

    // Record the new version. Only after this succeeds is the old copy gone.
    let recorded = (|| -> Result<(), HostError> {
        let mut state = PluginStateFile::load(plugins_dir)?;
        let enabled = state.enabled(&id);
        state.plugins.insert(
            id.as_str().to_owned(),
            PluginStateEntry {
                version: new_version.clone(),
                manifest_hash: hash.clone(),
                enabled,
            },
        );
        state.save(plugins_dir)
    })();
    if let Err(error) = recorded {
        let _ = remove_dir_if_exists(&target);
        if had_previous {
            let _ = fs::rename(&previous, &target);
        }
        return Err(error);
    }
    remove_dir_if_exists(&previous)?;

    Ok(InstalledPlugin {
        id,
        version: new_version,
        enabled: PluginStateFile::load(plugins_dir)?.enabled(&manifest.id),
        path: target,
    })
}

fn remove_dir_if_exists(path: &Path) -> Result<(), HostError> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(HostError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Every `<id>.previous-*` directory left in `plugins_dir`, sorted.
fn previous_dirs(plugins_dir: &Path, id: &PluginId) -> Result<Vec<PathBuf>, HostError> {
    let prefix = format!("{id}.previous-");
    let entries = match fs::read_dir(plugins_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(HostError::Io {
                path: plugins_dir.to_path_buf(),
                source,
            });
        }
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| HostError::Io {
            path: plugins_dir.to_path_buf(),
            source,
        })?;
        if entry.file_name().to_string_lossy().starts_with(&prefix) && entry.path().is_dir() {
            found.push(entry.path());
        }
    }
    found.sort();
    Ok(found)
}

fn copy_dir(from: &Path, to: &Path) -> Result<(), HostError> {
    fs::create_dir_all(to).map_err(|source| HostError::Io {
        path: to.to_path_buf(),
        source,
    })?;
    let entries = fs::read_dir(from).map_err(|source| HostError::Io {
        path: from.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| HostError::Io {
            path: from.to_path_buf(),
            source,
        })?;
        let entry_path = entry.path();
        let target = to.join(entry.file_name());
        let kind = entry.file_type().map_err(|source| HostError::Io {
            path: entry_path.clone(),
            source,
        })?;
        if kind.is_dir() {
            copy_dir(&entry_path, &target)?;
        } else if kind.is_file() {
            let bytes = fs::read(&entry_path).map_err(|source| HostError::Io {
                path: entry_path.clone(),
                source,
            })?;
            write_file(&target, &bytes)?;
        }
        // Symlinks and special files are not part of a plugin package.
    }
    Ok(())
}

/// Every installed plugin under `plugins_dir`, sorted by id, with its
/// persisted enabled flag.
pub fn list_installed(plugins_dir: &Path) -> Result<Vec<InstalledPlugin>, HostError> {
    let state = PluginStateFile::load(plugins_dir)?;
    let mut installed = Vec::new();
    for discovered in crate::discover(plugins_dir)? {
        let id = discovered.manifest.id;
        installed.push(InstalledPlugin {
            version: discovered.manifest.version,
            enabled: state.enabled(&id),
            path: discovered.directory,
            id,
        });
    }
    Ok(installed)
}
