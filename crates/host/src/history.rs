//! Operation history and rollback for plugin mutations.
//!
//! Every mutating plugin operation (install, update, uninstall, enable,
//! disable and rollback itself) appends one JSON object to
//! `<plugins_dir>/.history.jsonl`:
//!
//! ```json
//! {"at":1700000000,"op":"update","plugin":"agent","from_version":"0.1.0","to_version":"0.2.0","backup":".backup/agent-0.1.0-1","actor":"cli"}
//! ```
//!
//! Before a plugin directory is replaced or removed, the previous state is
//! moved into `<plugins_dir>/.backup/<id>-<version>-<n>`. [`rollback`] walks
//! the history backwards and undoes the last entries using those backups.
//! Every directory move is a rename into a temporary sibling followed by a
//! rename into place, so a plugin directory is never half-written.
//!
//! Plugins live in `<plugins_dir>/<id>/`. The enabled state is the absence of
//! a `.disabled` marker file inside that directory ([`DISABLED_MARKER`]).

use std::{
    fmt,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use kernel::PluginId;
use semver::Version;
use serde::{Deserialize, Serialize};

use crate::HostError;

/// File the operation history is appended to, inside the plugins directory.
pub const HISTORY_FILE: &str = ".history.jsonl";
/// Directory that keeps the previous state of every mutated plugin.
pub const BACKUP_DIR: &str = ".backup";
/// Marker file inside a plugin directory that means "disabled".
pub const DISABLED_MARKER: &str = ".disabled";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Current unix time in seconds. `0` if the clock is before the epoch.
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// What a history entry did to a plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    Install,
    Update,
    Uninstall,
    Enable,
    Disable,
    Rollback,
}

impl Op {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Update => "update",
            Self::Uninstall => "uninstall",
            Self::Enable => "enable",
            Self::Disable => "disable",
            Self::Rollback => "rollback",
        }
    }
}

impl fmt::Display for Op {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Who triggered the operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Actor {
    Cli,
    Agent,
}

impl Actor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Agent => "agent",
        }
    }
}

impl fmt::Display for Actor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One line of `.history.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Unix seconds.
    pub at: u64,
    pub op: Op,
    pub plugin: PluginId,
    /// Version before the operation (`null` for install).
    pub from_version: Option<Version>,
    /// Version after the operation (`null` for uninstall).
    pub to_version: Option<Version>,
    /// Backup directory relative to the plugins directory, if any.
    pub backup: Option<PathBuf>,
    pub actor: Actor,
}

impl Entry {
    /// An entry with only the mandatory fields; the caller fills the rest.
    pub fn new(at: u64, op: Op, plugin: PluginId) -> Self {
        Self {
            at,
            op,
            plugin,
            from_version: None,
            to_version: None,
            backup: None,
            actor: Actor::Cli,
        }
    }
}

/// Append-only view of `<plugins_dir>/.history.jsonl`.
#[derive(Debug)]
pub struct History {
    plugins_dir: PathBuf,
    path: PathBuf,
    entries: Mutex<Vec<Entry>>,
}

impl History {
    /// Read the history that already exists. A missing file is an empty
    /// history; a malformed line is an error, not a silent skip.
    pub fn open(plugins_dir: impl AsRef<Path>) -> Result<Self, HostError> {
        let plugins_dir = plugins_dir.as_ref().to_path_buf();
        let path = plugins_dir.join(HISTORY_FILE);
        let entries = match fs::read_to_string(&path) {
            Ok(text) => parse_entries(&path, &text)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(source) => {
                return Err(HostError::Io {
                    path: path.clone(),
                    source,
                });
            }
        };
        Ok(Self {
            plugins_dir,
            path,
            entries: Mutex::new(entries),
        })
    }

    pub fn plugins_dir(&self) -> &Path {
        &self.plugins_dir
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Append one entry to the file and to the in-memory view.
    pub fn record(&self, entry: Entry) -> Result<(), HostError> {
        let text = serde_json::to_string(&entry).map_err(|source| HostError::HistoryEncode {
            path: self.path.clone(),
            source,
        })?;
        let mut entries = self.lock();
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|source| HostError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|source| HostError::Io {
                path: self.path.clone(),
                source,
            })?;
        writeln!(file, "{text}").map_err(|source| HostError::Io {
            path: self.path.clone(),
            source,
        })?;
        entries.push(entry);
        Ok(())
    }

    /// The newest `limit` entries, newest first. `limit == 0` means all.
    pub fn entries(&self, limit: usize) -> Vec<Entry> {
        let entries = self.lock();
        let take = if limit == 0 {
            entries.len()
        } else {
            limit.min(entries.len())
        };
        entries.iter().rev().take(take).cloned().collect()
    }

    /// Entries that no later rollback entry has consumed, oldest first.
    ///
    /// Every rollback entry stands for one undone entry, so replaying the log
    /// as a stack (push an operation, pop on rollback) gives exactly what is
    /// still applied. That is what a repeated rollback continues from.
    fn pending(&self) -> Vec<Entry> {
        let entries = self.lock();
        let mut stack: Vec<&Entry> = Vec::new();
        for entry in entries.iter() {
            if entry.op == Op::Rollback {
                // A rollback entry names the plugin it undid. Filtered
                // rollbacks can undo an entry that is not the newest on the
                // stack, so remove the newest pending entry of that plugin.
                if let Some(index) = stack
                    .iter()
                    .rposition(|pending| pending.plugin.as_str() == entry.plugin.as_str())
                {
                    stack.remove(index);
                }
            } else {
                stack.push(entry);
            }
        }
        stack.into_iter().cloned().collect()
    }

    /// Where a plugin's directory is expected: `<plugins_dir>/<id>`.
    pub fn plugin_dir(&self, plugin: &PluginId) -> PathBuf {
        self.plugins_dir.join(plugin.as_str())
    }

    /// Move `<plugins_dir>/<id>` into a fresh backup directory and return its
    /// path relative to the plugins directory.
    pub fn backup(&self, plugin: &PluginId, version: &Version) -> Result<PathBuf, HostError> {
        let source = self.plugin_dir(plugin);
        if !source.is_dir() {
            return Err(HostError::Io {
                path: source,
                source: io::Error::new(
                    io::ErrorKind::NotFound,
                    "the plugin directory does not exist",
                ),
            });
        }
        let target = self.next_backup(plugin, version);
        atomic_move(&source, &target)?;
        Ok(relative_to(&self.plugins_dir, &target))
    }

    /// Move an externally created backup directory into the history backup
    /// directory and return its path relative to the plugins directory.
    pub fn import_backup(
        &self,
        plugin: &PluginId,
        version: &Version,
        source: &Path,
    ) -> Result<PathBuf, HostError> {
        let target = self.next_backup(plugin, version);
        atomic_move(source, &target)?;
        Ok(relative_to(&self.plugins_dir, &target))
    }

    /// Move a backup directory (relative or absolute) back to
    /// `<plugins_dir>/<id>`. Refuses to overwrite an existing directory.
    pub fn restore(&self, backup: &Path, plugin: &PluginId) -> Result<(), HostError> {
        let source = self.resolve(backup);
        let target = self.plugin_dir(plugin);
        if target.exists() {
            return Err(HostError::Io {
                path: target.clone(),
                source: io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} already exists", target.display()),
                ),
            });
        }
        atomic_move(&source, &target)
    }

    /// Enable or disable a plugin in the same state file the CLI uses
    /// (`plugins.lock`), so a rollback is visible to the next boot.
    pub fn set_enabled(&self, plugin: &PluginId, enabled: bool) -> Result<(), HostError> {
        if !self.plugin_dir(plugin).is_dir() {
            return Err(HostError::Io {
                path: self.plugin_dir(plugin),
                source: io::Error::new(
                    io::ErrorKind::NotFound,
                    "the plugin directory does not exist",
                ),
            });
        }
        crate::ops::set_enabled(&self.plugins_dir, plugin, enabled).map(|_| ())
    }

    /// Whether `<plugins_dir>/<id>` is a directory (the backup source).
    pub fn plugin_dir_is_installed(&self, plugin: &PluginId) -> bool {
        self.plugin_dir(plugin).is_dir()
    }

    /// A plugin is enabled unless `plugins.lock` says otherwise.
    pub fn is_enabled(&self, plugin: &PluginId) -> bool {
        crate::ops::PluginStateFile::load(&self.plugins_dir)
            .map(|state| state.enabled(plugin))
            .unwrap_or(true)
    }

    /// Join a relative backup path against the plugins directory.
    pub fn resolve(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.plugins_dir.join(path)
        }
    }

    fn next_backup(&self, plugin: &PluginId, version: &Version) -> PathBuf {
        let directory = self.plugins_dir.join(BACKUP_DIR);
        let prefix = format!("{plugin}-{version}-");
        let mut next = 1;
        if let Ok(entries) = fs::read_dir(&directory) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Some(rest) = name.strip_prefix(&prefix)
                    && let Ok(number) = rest.parse::<u64>()
                {
                    next = next.max(number + 1);
                }
            }
        }
        directory.join(format!("{prefix}{next}"))
    }
}

fn parse_entries(path: &Path, text: &str) -> Result<Vec<Entry>, HostError> {
    let mut entries = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let entry = serde_json::from_str(line).map_err(|source| HostError::History {
            path: path.to_path_buf(),
            line: index + 1,
            source,
        })?;
        entries.push(entry);
    }
    Ok(entries)
}

fn relative_to(root: &Path, path: &Path) -> PathBuf {
    path.strip_prefix(root)
        .map_or_else(|_| path.to_path_buf(), Path::to_path_buf)
}

/// Undo the last `steps` rollbackable entries, newest first.
///
/// Entries already undone by an earlier rollback are skipped (see
/// [`History::pending`]). Each undone entry is recorded as a new `rollback`
/// entry, so there is no recursion. On the first failure the error carries
/// the entries already undone and how many were left, and nothing after the
/// failure is touched.
pub fn rollback(plugins_dir: &Path, steps: usize) -> Result<Vec<Entry>, HostError> {
    rollback_selected(plugins_dir, None, steps)
}

/// Undo the last `steps` rollbackable entries for `plugin`, newest first.
pub fn rollback_plugin(
    plugins_dir: &Path,
    plugin: &str,
    steps: usize,
) -> Result<Vec<Entry>, HostError> {
    rollback_selected(plugins_dir, Some(plugin), steps)
}

fn rollback_selected(
    plugins_dir: &Path,
    plugin: Option<&str>,
    steps: usize,
) -> Result<Vec<Entry>, HostError> {
    let history = History::open(plugins_dir)?;
    if steps == 0 {
        return Ok(Vec::new());
    }
    let candidates: Vec<Entry> = history
        .pending()
        .into_iter()
        .rev()
        .filter(|entry| plugin.is_none_or(|plugin| entry.plugin.as_str() == plugin))
        .take(steps)
        .collect();
    let total = candidates.len();
    let mut done: Vec<Entry> = Vec::new();
    for (index, entry) in candidates.into_iter().enumerate() {
        let recorded = match undo_entry(&history, &entry) {
            Ok(recorded) => recorded,
            Err(reason) => {
                return Err(HostError::Rollback {
                    done,
                    op: entry.op,
                    plugin: entry.plugin,
                    remaining: total - index,
                    reason,
                });
            }
        };
        if let Err(error) = history.record(recorded.clone()) {
            done.push(recorded);
            return Err(HostError::Rollback {
                done,
                op: entry.op,
                plugin: entry.plugin,
                remaining: total - index,
                reason: error.to_string(),
            });
        }
        done.push(recorded);
    }
    Ok(done)
}

fn undo_entry(history: &History, entry: &Entry) -> Result<Entry, String> {
    match entry.op {
        Op::Install => undo_install(history, entry),
        Op::Update => undo_update(history, entry),
        Op::Uninstall => undo_uninstall(history, entry),
        Op::Enable | Op::Disable => undo_toggle(history, entry),
        Op::Rollback => Err("a rollback entry cannot be rolled back".to_owned()),
    }
}

fn undo_install(history: &History, entry: &Entry) -> Result<Entry, String> {
    let version = entry
        .to_version
        .clone()
        .ok_or_else(|| "install entry has no to_version".to_owned())?;
    let backup = history
        .backup(&entry.plugin, &version)
        .map_err(|error| error.to_string())?;
    Ok(rollback_entry(entry, Some(version), None, Some(backup)))
}

fn undo_update(history: &History, entry: &Entry) -> Result<Entry, String> {
    let previous = entry
        .from_version
        .clone()
        .ok_or_else(|| "update entry has no from_version".to_owned())?;
    let current = entry
        .to_version
        .clone()
        .ok_or_else(|| "update entry has no to_version".to_owned())?;
    let previous_backup = entry
        .backup
        .clone()
        .ok_or_else(|| "update entry has no backup".to_owned())?;

    // Keep the updated version around too: a rollback must not destroy data.
    let current_backup = history
        .backup(&entry.plugin, &current)
        .map_err(|error| error.to_string())?;
    if let Err(error) = history.restore(&previous_backup, &entry.plugin) {
        // Put the plugin back the way it was before trying.
        let _ = history.restore(&current_backup, &entry.plugin);
        return Err(error.to_string());
    }
    Ok(rollback_entry(
        entry,
        Some(current),
        Some(previous),
        Some(current_backup),
    ))
}

fn undo_uninstall(history: &History, entry: &Entry) -> Result<Entry, String> {
    let version = entry
        .from_version
        .clone()
        .ok_or_else(|| "uninstall entry has no from_version".to_owned())?;
    let backup = entry
        .backup
        .clone()
        .ok_or_else(|| "uninstall entry has no backup".to_owned())?;
    history
        .restore(&backup, &entry.plugin)
        .map_err(|error| error.to_string())?;
    Ok(rollback_entry(entry, None, Some(version), None))
}

fn undo_toggle(history: &History, entry: &Entry) -> Result<Entry, String> {
    // Undoing a disable enables, undoing an enable disables.
    let enable = entry.op == Op::Disable;
    history
        .set_enabled(&entry.plugin, enable)
        .map_err(|error| error.to_string())?;
    Ok(rollback_entry(
        entry,
        entry.to_version.clone(),
        entry.from_version.clone(),
        None,
    ))
}

fn rollback_entry(
    original: &Entry,
    from_version: Option<Version>,
    to_version: Option<Version>,
    backup: Option<PathBuf>,
) -> Entry {
    Entry {
        at: unix_now(),
        op: Op::Rollback,
        plugin: original.plugin.clone(),
        from_version,
        to_version,
        backup,
        actor: Actor::Cli,
    }
}

/// Move `from` to `to` with two renames: into a temporary sibling of `to`,
/// then into place. On failure the original location is restored when
/// possible.
fn atomic_move(from: &Path, to: &Path) -> Result<(), HostError> {
    let parent = to.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(|source| HostError::Io {
        path: parent.to_path_buf(),
        source,
    })?;
    let sequence = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = to.file_name().map_or_else(
        || "move".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    let temporary = parent.join(format!(".{name}.tmp-{}-{sequence}", std::process::id()));

    fs::rename(from, &temporary).map_err(|source| HostError::Io {
        path: from.to_path_buf(),
        source,
    })?;
    if let Err(source) = fs::rename(&temporary, to) {
        let _ = fs::rename(&temporary, from);
        return Err(HostError::Io {
            path: to.to_path_buf(),
            source,
        });
    }
    Ok(())
}
