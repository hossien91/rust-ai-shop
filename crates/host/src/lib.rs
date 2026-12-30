//! # host
//!
//! Boots the [`kernel`] registry: reads plugin manifests from a directory,
//! registers them, grants what the user allows and starts them in dependency
//! order. It owns all I/O; the kernel owns none.

#![forbid(unsafe_code)]

pub mod bootstrap;
pub mod builtin;
pub mod config;
pub mod diagnostics;
pub mod history;
pub mod installer;
pub mod ops;
pub mod runtime;
pub mod secrets;
pub mod serve;
pub mod sidecar;
pub mod signing;
pub mod tls_http;
pub mod tool_fs;
pub mod trust;
pub mod ui_store;

use std::{
    fs,
    path::{Path, PathBuf},
};

use kernel::{KernelError, LifecycleEvent, Manifest, PluginId, Registry, ServiceInfo};
use thiserror::Error;

use crate::history::{Entry, Op};

/// File name every plugin directory carries.
pub const MANIFEST_FILE: &str = "plugin.toml";

/// The host version the diagnostics compare `host_min` against.
pub const HOST_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Error)]
pub enum HostError {
    #[error("reading {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("parsing {path}: {source}")]
    Manifest {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("parsing history {path}, line {line}: {source}")]
    History {
        path: PathBuf,
        line: usize,
        #[source]
        source: serde_json::Error,
    },
    #[error("encoding history {path}: {source}")]
    HistoryEncode {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("reading or writing state {path}: {source}")]
    State {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error(
        "rollback stopped at `{op}` of `{plugin}` ({reason}); {remaining} entr(y/ies) left untouched"
    )]
    Rollback {
        /// Entries already undone, oldest undo first.
        done: Vec<Entry>,
        op: Op,
        plugin: PluginId,
        /// Entries that were not touched, including the failing one.
        remaining: usize,
        reason: String,
    },
    #[error("plugin `{plugin}` is not installed in {path}")]
    PluginNotInstalled { plugin: String, path: PathBuf },
    #[error("update source {path} is invalid: {reason}")]
    InvalidUpdateSource { path: PathBuf, reason: String },
    #[error("update of plugin `{plugin}` rejected: {reason}")]
    UpdateRejected { plugin: String, reason: String },
    #[error("plugin `{id}` is already installed at {path} (pass --overwrite to replace it)")]
    AlreadyInstalled { id: String, path: PathBuf },
    #[error("config selects storage backend `sqlite` but no plugin in {path} provides `storage`")]
    MissingStorageProvider { path: PathBuf },
    #[error("plugin `{0}` is not installed")]
    NotInstalled(String),
    #[error("no {file} in the archive root or its top-level directory ({path})")]
    MissingManifest { path: PathBuf, file: &'static str },
    #[error("unsafe archive entry `{entry}`: {reason}")]
    UnsafeEntry { entry: String, reason: &'static str },
    #[error("bad archive: {0}")]
    Archive(String),
    #[error("sha256 mismatch: expected {expected}, got {found}")]
    ChecksumMismatch { expected: String, found: String },
    #[error("invalid sha256 `{0}` (expected 64 hex characters)")]
    InvalidChecksum(String),
    #[error("downloading {url}: {source}")]
    Download {
        url: String,
        #[source]
        source: ureq::Error,
    },
    #[error(transparent)]
    Kernel(#[from] KernelError),
    #[error("plugin `{plugin}` has no signature")]
    Unsigned { plugin: String },
    #[error("plugin `{plugin}` uses unsupported signature algorithm `{algorithm}`")]
    UnsupportedAlgorithm { plugin: String, algorithm: String },
    #[error("plugin `{plugin}` is signed by untrusted key `{public_key}`")]
    UnknownKey { plugin: String, public_key: String },
    #[error("plugin `{plugin}` has a bad signature: the manifest was modified")]
    BadSignature { plugin: String },
    #[error("decoding the {field} from base64: {source}")]
    Base64 {
        field: &'static str,
        #[source]
        source: base64::DecodeError,
    },
    #[error("invalid {field}: {message}")]
    InvalidKey {
        field: &'static str,
        message: String,
    },
    #[error("invalid signature: {message}")]
    InvalidSignature { message: String },
    #[error("reading trusted keys from {path}: {source}")]
    TrustStoreIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("parsing trusted keys from {path}: {message}")]
    TrustStore { path: PathBuf, message: String },
}

/// A manifest together with where it was found.
#[derive(Debug, Clone)]
pub struct DiscoveredPlugin {
    pub manifest: Manifest,
    pub directory: PathBuf,
}

fn read_manifest(directory: &Path) -> Result<DiscoveredPlugin, HostError> {
    let path = directory.join(MANIFEST_FILE);
    let text = fs::read_to_string(&path).map_err(|source| HostError::Io {
        path: path.clone(),
        source,
    })?;
    let manifest: Manifest = toml::from_str(&text).map_err(|source| HostError::Manifest {
        path: path.clone(),
        source,
    })?;
    Ok(DiscoveredPlugin {
        manifest,
        directory: directory.to_path_buf(),
    })
}

/// Every plugin under `root`, sorted by id so discovery is deterministic.
/// Directories without a `plugin.toml` are skipped.
pub fn discover(root: &Path) -> Result<Vec<DiscoveredPlugin>, HostError> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(HostError::Io {
                path: root.to_path_buf(),
                source,
            });
        }
    };
    let mut plugins = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| HostError::Io {
            path: root.to_path_buf(),
            source,
        })?;
        let directory = entry.path();
        if directory.is_dir() && directory.join(MANIFEST_FILE).is_file() {
            plugins.push(read_manifest(&directory)?);
        }
    }
    plugins.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
    Ok(plugins)
}

/// Which storage provider may exist, per `config.storage.backend`.
///
/// * `jsonl` — the bootstrap's built-in store owns `storage`, so a
///   discovered plugin promising the same service is skipped with a note
///   on stderr (registering it would fail with `ServiceAlreadyProvided`).
/// * `sqlite` — the storage sidecar owns `storage`; at least one
///   discovered plugin must promise it, otherwise the configuration
///   cannot be honoured and this is [`HostError::MissingStorageProvider`].
pub fn apply_storage_backend(
    discovered: Vec<DiscoveredPlugin>,
    backend: crate::config::StorageBackend,
    plugins: &Path,
) -> Result<Vec<DiscoveredPlugin>, HostError> {
    match backend {
        crate::config::StorageBackend::Jsonl => {
            let mut kept = Vec::with_capacity(discovered.len());
            for plugin in discovered {
                if plugin.manifest.provides.contains_key("storage") {
                    eprintln!(
                        "note: `{}` provides `storage` but config selects storage backend \
                         `jsonl` (the bootstrap provides it); skipped",
                        plugin.manifest.id
                    );
                    continue;
                }
                kept.push(plugin);
            }
            Ok(kept)
        }
        crate::config::StorageBackend::Sqlite => {
            if !discovered
                .iter()
                .any(|plugin| plugin.manifest.provides.contains_key("storage"))
            {
                return Err(HostError::MissingStorageProvider {
                    path: plugins.to_path_buf(),
                });
            }
            Ok(discovered)
        }
    }
}

/// Register every discovered plugin. Capabilities are not granted here: the
/// caller decides per plugin, exactly like the approval flow in the app.
pub fn register_all(
    registry: &Registry,
    plugins: &[DiscoveredPlugin],
) -> Result<Vec<PluginId>, HostError> {
    let mut ids = Vec::new();
    for plugin in plugins {
        ids.push(registry.register(plugin.manifest.clone())?);
    }
    Ok(ids)
}

/// Register every discovered plugin and apply the persisted enabled flag, so
/// disabled plugins are registered (their manifests are kept) but never
/// started.
pub fn register_all_with_state(
    registry: &Registry,
    plugins: &[DiscoveredPlugin],
    state: &ops::PluginStateFile,
) -> Result<Vec<PluginId>, HostError> {
    let ids = register_all(registry, plugins)?;
    for id in &ids {
        if !state.enabled(id) {
            registry.disable(id)?;
        }
    }
    Ok(ids)
}

/// Load and start every registered plugin in dependency order, skipping the
/// ones already started (such as the built-ins). A plugin that fails is
/// marked failed and does not stop the others.
pub fn boot(registry: &Registry) -> Result<Vec<PluginId>, HostError> {
    let order = registry.startup_order()?;
    let mut started = Vec::new();
    for plugin in order {
        let Some(summary) = registry.plugin(&plugin) else {
            continue;
        };
        if summary.state == kernel::PluginState::Started {
            continue;
        }
        // Disabled plugins are skipped entirely: not loaded, not started and
        // not marked failed. Their dependents fail below with a clear reason.
        if !summary.enabled {
            continue;
        }
        if let Err(error) = registry
            .load(&plugin)
            .and_then(|()| registry.start(&plugin))
        {
            registry.fail(&plugin, error.to_string())?;
            continue;
        }
        started.push(plugin);
    }
    Ok(started)
}

/// Human-readable one-line status per plugin. A disabled plugin shows
/// `disabled` instead of its lifecycle state, so an operator can tell a
/// switched-off plugin from a stopped or failed one.
pub fn status_lines(registry: &Registry) -> Vec<String> {
    registry
        .plugins()
        .into_iter()
        .map(|plugin| {
            let state = if plugin.enabled {
                plugin.state.label()
            } else {
                "disabled"
            };
            format!(
                "{:<20} {:<10} v{} provides=[{}] requires=[{}]",
                plugin.id.as_str(),
                state,
                plugin.version,
                plugin.provides.join(","),
                plugin.requires.join(","),
            )
        })
        .collect()
}

/// Services currently published, for the CLI.
pub fn services(registry: &Registry) -> Vec<ServiceInfo> {
    let mut names: Vec<String> = registry
        .plugins()
        .into_iter()
        .flat_map(|plugin| plugin.provides)
        .collect();
    names.sort();
    names.dedup();
    names
        .into_iter()
        .filter_map(|name| registry.service(&name))
        .collect()
}

/// Events as JSON lines, for logs.
pub fn events_json(events: &[LifecycleEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| serde_json::to_string(event).ok())
        .collect()
}
