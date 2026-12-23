//! Doctor: structural checks over the installed plugin directories.
//!
//! [`diagnose`] reads every plugin directory under a plugins root and reports
//! problems as a [`Report`] of [`Issue`]s instead of failing on the first one.
//! It never starts a plugin and never talks to the network; the dependency
//! checks reuse the kernel's own `startup_order` on a fresh registry, so the
//! report matches what boot would actually complain about.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use kernel::{KernelError, Manifest, PluginId, Registry};
use semver::Version;

use crate::{HOST_VERSION, MANIFEST_FILE};

/// Severity of a diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Error,
    Warning,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

/// One problem found by the doctor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    /// The plugin the issue is about, when it could be identified.
    pub plugin: Option<PluginId>,
    pub severity: Severity,
    /// Stable machine-readable code, such as `manifest-parse`.
    pub code: &'static str,
    pub message: String,
}

impl Issue {
    fn error(plugin: Option<PluginId>, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            plugin,
            severity: Severity::Error,
            code,
            message: message.into(),
        }
    }

    fn warning(plugin: Option<PluginId>, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            plugin,
            severity: Severity::Warning,
            code,
            message: message.into(),
        }
    }
}

/// Everything the doctor found.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Report {
    pub issues: Vec<Issue>,
}

impl Report {
    /// True when no issue is an error (warnings alone keep it healthy).
    pub fn ok(&self) -> bool {
        !self
            .issues
            .iter()
            .any(|issue| issue.severity == Severity::Error)
    }

    pub fn errors(&self) -> usize {
        self.issues
            .iter()
            .filter(|issue| issue.severity == Severity::Error)
            .count()
    }

    pub fn warnings(&self) -> usize {
        self.issues
            .iter()
            .filter(|issue| issue.severity == Severity::Warning)
            .count()
    }

    /// Issues about one plugin (or about a directory with that name).
    pub fn for_plugin(&self, plugin: &PluginId) -> Vec<&Issue> {
        self.issues
            .iter()
            .filter(|issue| issue.plugin.as_ref() == Some(plugin))
            .collect()
    }

    pub fn codes(&self) -> Vec<&'static str> {
        self.issues.iter().map(|issue| issue.code).collect()
    }
}

/// A manifest that parsed, with where it came from.
struct Installed {
    directory_name: String,
    manifest: Manifest,
}

/// Check every plugin directory under `plugins_dir`.
pub fn diagnose(plugins_dir: &Path) -> Report {
    let mut issues = Vec::new();
    let installed = scan(plugins_dir, &mut issues);

    check_duplicates(&installed, &mut issues);
    check_version_conflicts(&installed, &mut issues);
    check_dependencies(&installed, &mut issues);

    Report { issues }
}

/// Read the directories once: a directory without `plugin.toml` is an issue,
/// a broken manifest is an issue, everything else is collected.
fn scan(plugins_dir: &Path, issues: &mut Vec<Issue>) -> Vec<Installed> {
    let entries = match fs::read_dir(plugins_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            issues.push(Issue::warning(
                None,
                "plugins-dir-missing",
                format!("plugins directory {} does not exist", plugins_dir.display()),
            ));
            return Vec::new();
        }
        Err(error) => {
            issues.push(Issue::error(
                None,
                "plugins-dir-unreadable",
                format!("reading {}: {error}", plugins_dir.display()),
            ));
            return Vec::new();
        }
    };

    let mut directories: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    directories.sort();

    let mut installed = Vec::new();
    for directory in directories {
        let directory_name = directory
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        // The backup and history store are not plugins, and neither are
        // other dot directories.
        if directory_name.starts_with('.') {
            continue;
        }
        let manifest_path = directory.join(MANIFEST_FILE);
        if !manifest_path.is_file() {
            issues.push(Issue::error(
                None,
                "manifest-missing",
                format!("{} has no {MANIFEST_FILE}", directory.display()),
            ));
            continue;
        }
        let text = match fs::read_to_string(&manifest_path) {
            Ok(text) => text,
            Err(error) => {
                issues.push(Issue::error(
                    None,
                    "manifest-unreadable",
                    format!("reading {}: {error}", manifest_path.display()),
                ));
                continue;
            }
        };
        let manifest: Manifest = match toml::from_str(&text) {
            Ok(manifest) => manifest,
            Err(error) => {
                issues.push(Issue::error(
                    None,
                    "manifest-parse",
                    format!("{}: {error}", manifest_path.display()),
                ));
                continue;
            }
        };
        if manifest.id.as_str() != directory_name {
            issues.push(Issue::error(
                Some(manifest.id.clone()),
                "id-mismatch",
                format!(
                    "{} declares id `{}` but the directory is named `{directory_name}`",
                    manifest_path.display(),
                    manifest.id
                ),
            ));
        }
        // `host_min` is not a field of the kernel manifest yet, so read it
        // straight from the TOML. It keeps working once the field merges.
        if let Some(host_min) = toml::from_str::<toml::Value>(&text)
            .ok()
            .and_then(|value| value.get("host_min").cloned())
        {
            check_host_minimum(&manifest.id, &host_min, issues);
        }
        installed.push(Installed {
            directory_name,
            manifest,
        });
    }
    installed
}

fn check_duplicates(installed: &[Installed], issues: &mut Vec<Issue>) {
    let mut by_id: BTreeMap<&PluginId, Vec<&Installed>> = BTreeMap::new();
    for plugin in installed {
        by_id.entry(&plugin.manifest.id).or_default().push(plugin);
    }
    for (id, copies) in by_id {
        if copies.len() < 2 {
            continue;
        }
        let directories: Vec<&str> = copies
            .iter()
            .map(|copy| copy.directory_name.as_str())
            .collect();
        issues.push(Issue::error(
            Some(id.clone()),
            "duplicate-id",
            format!(
                "plugin `{id}` is installed {} times: {}",
                copies.len(),
                directories.join(", ")
            ),
        ));
    }
}

fn check_version_conflicts(installed: &[Installed], issues: &mut Vec<Issue>) {
    let mut by_service: BTreeMap<&str, Vec<(&PluginId, &Version)>> = BTreeMap::new();
    for plugin in installed {
        for (service, version) in &plugin.manifest.provides {
            by_service
                .entry(service)
                .or_default()
                .push((&plugin.manifest.id, version));
        }
    }
    for (service, providers) in by_service {
        if providers.len() < 2 {
            continue;
        }
        let described: Vec<String> = providers
            .iter()
            .map(|(id, version)| format!("{id} v{version}"))
            .collect();
        for (id, _) in &providers {
            issues.push(Issue::error(
                Some((*id).clone()),
                "version-conflict",
                format!(
                    "service `{service}` is provided by more than one plugin: {}",
                    described.join(", ")
                ),
            ));
        }
    }
}

fn check_dependencies(installed: &[Installed], issues: &mut Vec<Issue>) {
    let registry = Registry::new();
    for plugin in installed {
        // A duplicate id fails here; check_duplicates already reports it and
        // the first copy is enough to see the dependency graph.
        let _ = registry.register(plugin.manifest.clone());
    }
    if let Err(error) = registry.startup_order() {
        match &error {
            KernelError::UnresolvedDependency {
                plugin,
                service,
                required,
            } => {
                issues.push(Issue::error(
                    PluginId::new(plugin.clone()).ok(),
                    "missing-service",
                    format!(
                        "plugin `{plugin}` requires `{service}` ({required}) but no installed plugin provides it ({error})"
                    ),
                ));
            }
            KernelError::DependencyCycle { plugins } => {
                issues.push(Issue::error(
                    None,
                    "dependency-cycle",
                    format!("dependency cycle between plugins: {plugins:?}"),
                ));
            }
            other => {
                issues.push(Issue::error(None, "startup-order", other.to_string()));
            }
        }
    }
}

/// A plugin can declare the oldest host it runs on (`host_min` in its TOML).
/// Compare it with the running host, whose version is [`HOST_VERSION`].
fn check_host_minimum(plugin: &PluginId, host_min: &toml::Value, issues: &mut Vec<Issue>) {
    let Some(text) = host_min.as_str() else {
        issues.push(Issue::warning(
            Some(plugin.clone()),
            "host-min-invalid",
            format!("host_min must be a version string, found {host_min}"),
        ));
        return;
    };
    let needed = match Version::parse(text) {
        Ok(needed) => needed,
        Err(error) => {
            issues.push(Issue::warning(
                Some(plugin.clone()),
                "host-min-invalid",
                format!("host_min `{text}` is not a version: {error}"),
            ));
            return;
        }
    };
    let running = Version::parse(HOST_VERSION).expect("the crate version is semver");
    if running < needed {
        issues.push(Issue::error(
            Some(plugin.clone()),
            "host-too-old",
            format!("plugin needs host >= {needed}, running {running}"),
        ));
    }
}
