//! Durable SQLite key-value storage for the host (phase 5).
//!
//! The host used to keep its `storage` service in a JSON file that is rewritten
//! atomically on every write. That is fine for a tiny map, but it is neither
//! crash-safe nor cheap once the host keeps more state, and phase 5 asks for
//! *durable* data. This crate offers the same `get` / `set` / `remove` surface
//! backed by a real database file, so the host can select it as an alternative
//! `storage` backend behind one enum without touching call sites.
//!
//! # Durability
//!
//! [`SqliteStorage::open`] applies two pragmas before anything else:
//!
//! * `PRAGMA journal_mode=WAL;` — writes go to a write-ahead log first, so a
//!   crash rolls back to the last checkpoint instead of corrupting the file,
//!   and readers never block the writer.
//! * `PRAGMA synchronous=FULL;` — every commit waits for the disk. In WAL mode
//!   `NORMAL` would only sync at checkpoint time, which would lose the most
//!   recent commits on power loss. Writes in this store are rare (host state),
//!   so the extra fsync is the right trade for the acceptance criterion.
//!
//! # Schema
//!
//! Created idempotently on open, so reopening an existing file is a no-op:
//!
//! ```sql
//! CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
//! CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
//! ```
//!
//! The primary key *is* the lookup path, which keeps `get` a single b-tree
//! walk. `meta` records one-time migration markers (for example the legacy
//! JSONL file already imported), so restarting never imports the same data
//! twice. Keeping the table name `kv` also makes the file easy to inspect with
//! the `sqlite3` CLI.
//!
//! Keys and values are plain `TEXT`. SQLite only forbids `NULL` inside a
//! `PRIMARY KEY`, so the empty string is a valid key — deliberately at parity
//! with the JSONL store, where `""` is an ordinary map key.
//!
//! # Threading
//!
//! `rusqlite::Connection` is `Send` but not `Sync`, so the handle stores it in
//! a [`std::sync::Mutex`]. That makes [`SqliteStorage`] `Send + Sync` and
//! shareable behind an `Arc`, while serializing statements exactly the way the
//! single-writer JSONL store did. A poisoned lock is reported as
//! [`SqliteError::Locked`] instead of panicking.

#![forbid(unsafe_code)]

use std::{
    fmt, fs,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use rusqlite::{Connection, OptionalExtension, params};

/// Errors reported by [`SqliteStorage`].
///
/// The variants separate *opening* (missing directories, unreadable or
/// non-database files, pragma failures) from *querying* an already-open
/// database, so the host can tell "this path is unusable" from "this
/// statement failed". Messages carry paths, statement context and SQLite's own
/// diagnostics — never key or value payloads — so a log line cannot leak
/// stored data.
#[derive(Debug, thiserror::Error)]
pub enum SqliteError {
    /// The database file could not be opened, or the pragmas/schema could not
    /// be applied to it (for example a file that is not a database).
    #[error("failed to open sqlite database at {path}: {source}")]
    Open {
        /// The path that could not be opened, included for the log line.
        path: String,
        /// The underlying SQLite failure.
        #[source]
        source: rusqlite::Error,
    },

    /// The parent directory of the database could not be created.
    #[error("failed to create parent directory {path}: {source}")]
    CreateDir {
        /// The directory that could not be created.
        path: String,
        /// The underlying I/O failure.
        #[source]
        source: std::io::Error,
    },

    /// A statement failed against an already-open database.
    #[error("sqlite statement failed: {source}")]
    Query {
        /// The underlying SQLite failure.
        #[from]
        source: rusqlite::Error,
    },

    /// Another thread panicked while holding the connection lock, so the
    /// database may be mid-transaction; the operation was refused rather than
    /// risking a half-applied write.
    #[error("storage lock was poisoned")]
    Locked,
}

/// A durable key-value store backed by one SQLite database file.
///
/// The type is `Send + Sync` (see the [crate docs](self)) and is meant to be
/// shared through an `Arc`; it is not `Clone` because every clone would need
/// its own connection to the same file.
///
/// Keys are arbitrary strings, including the empty string, at parity with the
/// JSONL store the host replaces.
pub struct SqliteStorage {
    path: PathBuf,
    /// `rusqlite::Connection` is `Send` but not `Sync`; the mutex makes the
    /// whole store shareable across threads (and reports poisoning as
    /// [`SqliteError::Locked`] instead of panicking).
    connection: Mutex<Connection>,
}

impl fmt::Debug for SqliteStorage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SqliteStorage")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl SqliteStorage {
    /// Open (creating parent directories and the database if needed).
    ///
    /// Also applies the durability pragmas and creates the `kv` schema, so a
    /// successful return means the store is ready to use. Opening an existing
    /// database is idempotent.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SqliteError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|source| SqliteError::CreateDir {
                    path: parent.display().to_string(),
                    source,
                })?;
            }
        }

        let connection = Connection::open(path).map_err(|source| SqliteError::Open {
            path: path.display().to_string(),
            source,
        })?;
        connection
            .execute_batch(
                "PRAGMA journal_mode=WAL;\n\
                 PRAGMA synchronous=FULL;\n\
                 CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);\n\
                 CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
            )
            .map_err(|source| SqliteError::Open {
                path: path.display().to_string(),
                source,
            })?;

        Ok(Self {
            path: path.to_path_buf(),
            connection: Mutex::new(connection),
        })
    }

    /// The database file this store writes to.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Convenience read: `None` when the key is missing.
    ///
    /// This is the JSONL-parity API, and it is deliberately *degraded*: any
    /// query failure — a corrupt file, a poisoned lock, an I/O error — also
    /// yields `None`, because the signature cannot carry an error. That is the
    /// right default for callers that treat absence as "no cached value yet",
    /// but it silently hides real failures, so callers that need to
    /// distinguish "missing" from "unreadable" must use [`Self::try_get`].
    pub fn get(&self, key: &str) -> Option<String> {
        self.try_get(key).ok().flatten()
    }

    /// Full read that reports query errors: `Ok(None)` only for a genuinely
    /// missing key, `Err` for everything else.
    pub fn try_get(&self, key: &str) -> Result<Option<String>, SqliteError> {
        let connection = self.lock()?;
        let value = connection
            .query_row("SELECT value FROM kv WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?;
        Ok(value)
    }

    /// Insert or update, in a single transaction so a crash can never leave a
    /// half-written row behind. The empty key is allowed.
    pub fn set(&self, key: &str, value: &str) -> Result<(), SqliteError> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        transaction.execute(
            "INSERT INTO kv (key, value) VALUES (?1, ?2) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Delete the key; deleting a missing key is `Ok(())`, matching the JSONL
    /// store where removing an absent key simply persisted an unchanged map.
    pub fn remove(&self, key: &str) -> Result<(), SqliteError> {
        let connection = self.lock()?;
        connection.execute("DELETE FROM kv WHERE key = ?1", [key])?;
        Ok(())
    }

    /// List every `(key, value)` whose key starts with `prefix`, sorted by
    /// key. An empty prefix lists the whole store.
    pub fn try_list(&self, prefix: &str) -> Result<Vec<(String, String)>, SqliteError> {
        let connection = self.lock()?;
        let mut statement = connection.prepare(
            "SELECT key, value FROM kv \
             WHERE substr(key, 1, length(?1)) = ?1 ORDER BY key",
        )?;
        let rows = statement.query_map([prefix], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let mut entries = Vec::new();
        for row in rows {
            entries.push(row?);
        }
        Ok(entries)
    }

    /// Whether a one-time import from `source` has already been recorded.
    pub fn is_imported(&self, source: &str) -> Result<bool, SqliteError> {
        let connection = self.lock()?;
        let marker = import_marker(source);
        let marker: Option<String> = connection
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                [marker.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(marker.is_some())
    }

    /// Import `entries` exactly once for `source`.
    ///
    /// The marker check, the inserts and the marker write share one
    /// transaction. Existing keys in the live store win (`INSERT OR IGNORE`),
    /// so a migration can never clobber newer data. Returns `true` only when
    /// this call performed the import.
    pub fn import_once(
        &self,
        source: &str,
        entries: &[(String, String)],
    ) -> Result<bool, SqliteError> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        let marker = import_marker(source);
        let already: Option<String> = transaction
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                [marker.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        if already.is_some() {
            return Ok(false);
        }
        for (key, value) in entries {
            transaction.execute(
                "INSERT OR IGNORE INTO kv (key, value) VALUES (?1, ?2)",
                params![key, value],
            )?;
        }
        transaction.execute(
            "INSERT INTO meta (key, value) VALUES (?1, '1')",
            [marker.as_str()],
        )?;
        transaction.commit()?;
        Ok(true)
    }

    /// Lock the connection, turning a poisoned mutex into
    /// [`SqliteError::Locked`] rather than panicking mid-request.
    fn lock(&self) -> Result<MutexGuard<'_, Connection>, SqliteError> {
        self.connection.lock().map_err(|_| SqliteError::Locked)
    }
}

fn import_marker(source: &str) -> String {
    format!("import:{source}")
}
