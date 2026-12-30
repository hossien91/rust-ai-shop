//! In-process native plugins used until the WASM runtime lands (Phase 3).
//!
//! They are real implementations, not stubs: `log-jsonl` appends JSON lines to
//! a file, and `storage-sqlite` owns the durable SQLite key-value store at
//! `<data_dir>/shop.db`. Both are registered in the same kernel as any
//! external plugin, with a manifest, capabilities and the usual lifecycle.
//!
//! Storage is always native from Phase 18 on: the old JSONL file and the old
//! storage sidecar database are one-time import sources, never the live store.

use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use kernel::{Capability, KernelError, Manifest, PluginId, Registry};
use semver::{Version, VersionReq};

use crate::secrets::{Secrets, UnavailableSecrets};

pub use storage_sqlite::SqliteStorage as Storage;

/// A structured log that appends one JSON object per line.
#[derive(Debug)]
pub struct Log {
    path: PathBuf,
    lock: Mutex<()>,
}

impl Log {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn write(&self, level: &str, message: &str) -> std::io::Result<()> {
        let _guard = self.lock.lock().unwrap_or_else(|error| error.into_inner());
        let entry = serde_json::json!({
            "level": level,
            "timestamp": now_rfc3339(),
            "message": message,
        });
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        writeln!(file, "{entry}")
    }
}

/// The current UTC instant as RFC 3339, `2025-12-27T13:25:03Z`.
///
/// Every log line carries one, because a log copied into a bug report has to
/// say *when* it happened. Deliberately dependency-free: `host` ships no date
/// library and does not need one for a single field.
fn now_rfc3339() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0);
    let (year, month, day, hour, minute, second) = utc_fields(seconds);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Seconds since the epoch split into UTC calendar fields.
///
/// Days are converted with the `civil_from_days` algorithm (shifted epoch,
/// era-based year-of-era), which is exact for every non-negative instant and
/// avoids pulling a calendar library in for one timestamp.
fn utc_fields(seconds: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (seconds / 86_400) as i64;
    let rem = seconds % 86_400;
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = (shifted - era * 146_097) as u64;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era as i64 + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    } as u32;
    let year = if month <= 2 { year + 1 } else { year };
    (
        year,
        month,
        day,
        (rem / 3_600) as u32,
        ((rem % 3_600) / 60) as u32,
        (rem % 60) as u32,
    )
}

/// Handles to the built-in services once they are installed.
#[derive(Clone)]
pub struct Builtins {
    pub log: Arc<Log>,
    /// The native SQLite store shared by the `storage` service tools, the
    /// plugin `kv` host functions and the agent session.
    pub storage: Arc<Storage>,
    /// Where secret values are read from; defaults to the fail-closed
    /// [`UnavailableSecrets`] source.
    pub secrets: Arc<dyn Secrets>,
}

// Manual on purpose: `Arc<dyn Secrets>` is not `Debug`, and even if it were,
// the secret source must only be named, never rendered with its contents.
impl std::fmt::Debug for Builtins {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Builtins")
            .field("log", &self.log)
            .field("storage", &self.storage)
            .field("secrets", &self.secrets.source())
            .finish()
    }
}

/// How [`install_with`] should wire the built-in services.
///
/// Plain public fields on purpose: the host adds further options here
/// without breaking existing construction.
pub struct InstallOptions {
    /// The secret source the builtins hand to [`crate::runtime::BuiltinsServices`].
    pub secrets: Arc<dyn Secrets>,
    /// Retained for API compatibility. Storage is always native SQLite now;
    /// both legacy `jsonl` and `sqlite` config values select this store.
    pub storage: crate::config::StorageBackend,
}

impl Default for InstallOptions {
    fn default() -> Self {
        Self {
            secrets: Arc::new(UnavailableSecrets),
            storage: crate::config::StorageBackend::Sqlite,
        }
    }
}

fn id(text: &str) -> Result<PluginId, KernelError> {
    PluginId::new(text)
}

fn version() -> Version {
    Version::new(1, 0, 0)
}

/// Register, grant, load, provide and start the built-in plugins under
/// `data_dir`. Returns the service handles for the host itself.
///
/// Equivalent to [`install_with`] with [`InstallOptions::default`]: the
/// secret source is the fail-closed [`UnavailableSecrets`].
pub fn install(registry: &Registry, data_dir: &Path) -> std::io::Result<Builtins> {
    install_with(registry, data_dir, InstallOptions::default())
}

/// [`install`] with explicit [`InstallOptions`].
pub fn install_with(
    registry: &Registry,
    data_dir: &Path,
    options: InstallOptions,
) -> std::io::Result<Builtins> {
    fs::create_dir_all(data_dir)?;
    let log = Arc::new(Log::new(data_dir.join("host.log.jsonl")));
    let storage = Arc::new(Storage::open(data_dir.join("shop.db")).map_err(std::io::Error::other)?);
    migrate_legacy_json(&storage, data_dir)?;
    let secrets = options.secrets;

    let kernel_error = |error: KernelError| std::io::Error::other(error.to_string());

    let log_plugin = id("log-jsonl").map_err(kernel_error)?;
    if registry.plugin(&log_plugin).is_none() {
        registry
            .register(Manifest {
                id: log_plugin.clone(),
                name: "JSONL log".into(),
                version: Version::new(0, 1, 0),
                provides: [("log".to_owned(), version())].into(),
                requires: Default::default(),
                capabilities: [Capability::Log].into(),
                signature: None,
                host_min: None,
                sidecar: None,
            })
            .map_err(kernel_error)?;
        registry
            .grant(&log_plugin, Capability::Log)
            .map_err(kernel_error)?;
        registry.load(&log_plugin).map_err(kernel_error)?;
        registry
            .provide(&log_plugin, "log", version(), log.clone())
            .map_err(kernel_error)?;
        registry.start(&log_plugin).map_err(kernel_error)?;
    }

    let storage_plugin = id("storage-sqlite").map_err(kernel_error)?;
    if registry.plugin(&storage_plugin).is_none() {
        registry
            .register(Manifest {
                id: storage_plugin.clone(),
                name: "SQLite storage".into(),
                version: Version::new(0, 1, 0),
                provides: [("storage".to_owned(), version())].into(),
                requires: [(
                    "log".to_owned(),
                    VersionReq::parse("^1").expect("static requirement"),
                )]
                .into(),
                capabilities: [Capability::Kv].into(),
                signature: None,
                host_min: None,
                sidecar: None,
            })
            .map_err(kernel_error)?;
        registry
            .grant(&storage_plugin, Capability::Kv)
            .map_err(kernel_error)?;
        registry.load(&storage_plugin).map_err(kernel_error)?;
        registry
            .provide(&storage_plugin, "storage", version(), storage.clone())
            .map_err(kernel_error)?;
        registry.start(&storage_plugin).map_err(kernel_error)?;
    }

    Ok(Builtins {
        log,
        storage,
        secrets,
    })
}

/// Import the pre-Phase-18 `<data_dir>/storage.json` file once.
///
/// The marker lives in `shop.db`'s `meta` table, so restarts do not re-read
/// the legacy file and keys written since the migration are never overwritten.
pub fn migrate_legacy_json(storage: &Storage, data_dir: &Path) -> std::io::Result<bool> {
    const SOURCE: &str = "legacy:storage.json";
    if storage.is_imported(SOURCE).map_err(std::io::Error::other)? {
        return Ok(false);
    }
    let path = data_dir.join("storage.json");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let entries: BTreeMap<String, String> =
        serde_json::from_str(&text).map_err(std::io::Error::other)?;
    let entries: Vec<(String, String)> = entries.into_iter().collect();
    storage
        .import_once(SOURCE, &entries)
        .map_err(std::io::Error::other)
}

/// Import the old storage sidecar's `<plugins_dir>/storage-sqlite/storage.sqlite`
/// database once, when present.
///
/// The sidecar used its plugin directory as the working directory, so the
/// legacy database sits there. It is only opened when the marker is absent,
/// and the migration is idempotent just like [`migrate_legacy_json`].
pub fn migrate_legacy_sidecar(storage: &Storage, plugins_dir: &Path) -> std::io::Result<bool> {
    const SOURCE: &str = "legacy:storage-sidecar";
    if storage.is_imported(SOURCE).map_err(std::io::Error::other)? {
        return Ok(false);
    }
    let path = plugins_dir.join("storage-sqlite").join("storage.sqlite");
    if !path.is_file() {
        return Ok(false);
    }
    let legacy = Storage::open(&path).map_err(std::io::Error::other)?;
    let entries = legacy.try_list("").map_err(std::io::Error::other)?;
    storage
        .import_once(SOURCE, &entries)
        .map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::utc_fields;

    /// Known instants against the civil-from-days conversion — epoch, a new
    /// year, a leap day, a century year that is *not* a leap year (2100) and
    /// a leap day in a leap century (2000).
    #[test]
    fn utc_fields_splits_known_instants() {
        let cases = [
            (0, (1970, 1, 1, 0, 0, 0)),
            (1_735_689_600, (2025, 1, 1, 0, 0, 0)),
            (1_766_841_903, (2025, 12, 27, 13, 25, 3)),
            (1_709_164_800, (2024, 2, 29, 0, 0, 0)),
            (4_107_585_600, (2100, 3, 1, 12, 0, 0)),
            (951_868_799, (2000, 2, 29, 23, 59, 59)),
        ];
        for (seconds, expected) in cases {
            assert_eq!(utc_fields(seconds), expected, "at {seconds} seconds");
        }
    }
}
