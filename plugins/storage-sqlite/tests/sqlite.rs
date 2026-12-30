//! Integration tests for the SQLite storage engine.
//!
//! Everything runs against a temporary directory: no network, no shared
//! state, no workspace files. The durability test (`values_survive_reopen`)
//! is the phase-5 acceptance criterion.

use std::{fs, sync::Arc, thread};

use storage_sqlite::SqliteStorage;

#[test]
fn set_then_get_roundtrips() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let store = SqliteStorage::open(directory.path().join("store.sqlite"))?;

    store.set("greeting", "hello")?;

    assert_eq!(store.get("greeting").as_deref(), Some("hello"));
    Ok(())
}

#[test]
fn set_overwrites_an_existing_value() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let store = SqliteStorage::open(directory.path().join("store.sqlite"))?;

    store.set("key", "first")?;
    store.set("key", "second")?;

    assert_eq!(store.get("key").as_deref(), Some("second"));
    Ok(())
}

#[test]
fn get_of_a_missing_key_is_none() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let store = SqliteStorage::open(directory.path().join("store.sqlite"))?;

    assert_eq!(store.get("absent"), None);
    assert_eq!(store.try_get("absent")?, None);
    Ok(())
}

#[test]
fn remove_deletes_the_key() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let store = SqliteStorage::open(directory.path().join("store.sqlite"))?;
    store.set("doomed", "value")?;

    store.remove("doomed")?;

    assert_eq!(store.get("doomed"), None);
    Ok(())
}

#[test]
fn removing_a_missing_key_is_ok() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let store = SqliteStorage::open(directory.path().join("store.sqlite"))?;

    // Parity with the JSONL store, which persisted an unchanged map.
    store.remove("never-written")?;
    store.remove("")?;

    Ok(())
}

/// Phase-5 acceptance criterion: a written value must outlive the process
/// that wrote it, i.e. survive a full drop of the store and a reopen of the
/// same path.
#[test]
fn values_survive_reopening_the_database() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("durable.sqlite");
    {
        let store = SqliteStorage::open(&path)?;
        store.set("phase", "5")?;
        store.set("acceptance", "durable")?;
        store.remove("acceptance")?;
        store.set("acceptance", "still durable")?;
    }

    let reopened = SqliteStorage::open(&path)?;
    assert_eq!(reopened.get("phase").as_deref(), Some("5"));
    assert_eq!(reopened.get("acceptance").as_deref(), Some("still durable"));
    assert_eq!(reopened.get("removed"), None);
    Ok(())
}

/// `get` cannot report failures, so `try_get` must surface a corrupt file as
/// an error instead of pretending the key is missing.
#[test]
fn try_get_reports_a_corrupt_database() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("corrupt.sqlite");
    {
        let store = SqliteStorage::open(&path)?;
        store.set("key", "value")?;
    } // clean close: the WAL is checkpointed into the main file

    // Keep page 1 (file header + `sqlite_master`) intact so `open` still
    // succeeds — it only reads the schema — and garbage out every later page
    // so walking the `kv` b-tree fails.
    let mut bytes = fs::read(&path)?;
    let page_size = match u16::from_be_bytes([bytes[16], bytes[17]]) {
        // The header stores the page size big-endian; 1 means 64 KiB.
        1 => 65536,
        size => usize::from(size),
    };
    assert!(
        bytes.len() > page_size,
        "expected at least two pages, got {} bytes",
        bytes.len()
    );
    for byte in bytes.iter_mut().skip(page_size) {
        *byte = 0xFF;
    }
    fs::write(&path, &bytes)?;

    let store = SqliteStorage::open(&path)?;
    assert!(
        store.try_get("key").is_err(),
        "a corrupt database must be reported, not read as missing"
    );
    // The convenience read degrades to `None` by design; callers that care
    // about the difference use `try_get`.
    assert_eq!(store.get("key"), None);
    Ok(())
}

/// Compile-time proof that the store can be shared across threads.
#[test]
fn storage_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SqliteStorage>();
}

/// Runtime proof: two threads hammering one `Arc`ed store must not deadlock,
/// lose writes or trip the connection lock.
#[test]
fn two_threads_share_one_store() -> Result<(), Box<dyn std::error::Error>> {
    const KEYS: usize = 100;
    let directory = tempfile::tempdir()?;
    let store = Arc::new(SqliteStorage::open(directory.path().join("shared.sqlite"))?);

    let writer = {
        let store = Arc::clone(&store);
        thread::spawn(move || {
            for index in 0..KEYS {
                store
                    .set(&format!("key-{index}"), &format!("value-{index}"))
                    .expect("concurrent write");
            }
        })
    };
    let reader = {
        let store = Arc::clone(&store);
        thread::spawn(move || {
            for index in 0..KEYS {
                let _ = store.get(&format!("key-{index}"));
            }
        })
    };
    writer.join().expect("writer thread panicked");
    reader.join().expect("reader thread panicked");

    for index in 0..KEYS {
        assert_eq!(
            store.get(&format!("key-{index}")).as_deref(),
            Some(format!("value-{index}").as_str())
        );
    }
    Ok(())
}

#[test]
fn open_creates_missing_parent_directories() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("nested/deeper/store.sqlite");
    assert!(!path.exists());

    {
        let store = SqliteStorage::open(&path)?;
        store.set("key", "value")?;
    }
    assert!(path.exists());

    let reopened = SqliteStorage::open(&path)?;
    assert_eq!(reopened.get("key").as_deref(), Some("value"));
    Ok(())
}

#[test]
fn empty_key_is_a_valid_key() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let store = SqliteStorage::open(directory.path().join("store.sqlite"))?;

    store.set("", "empty")?;
    store.set(" ", "not empty")?;

    assert_eq!(store.get("").as_deref(), Some("empty"));
    assert_eq!(store.get(" ").as_deref(), Some("not empty"));
    store.remove("")?;
    assert_eq!(store.get(""), None);
    Ok(())
}

#[test]
fn try_list_filters_by_prefix_and_sorts_by_key() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let store = SqliteStorage::open(directory.path().join("store.sqlite"))?;

    for (key, value) in [
        ("agent/2", "two"),
        ("agent/10", "ten"),
        ("agent/1", "one"),
        ("theme", "dark"),
    ] {
        store.set(key, value)?;
    }

    let entries = store.try_list("agent/")?;
    assert_eq!(
        entries,
        vec![
            ("agent/1".to_string(), "one".to_string()),
            ("agent/10".to_string(), "ten".to_string()),
            ("agent/2".to_string(), "two".to_string()),
        ]
    );
    assert_eq!(store.try_list("missing/")?, Vec::new());

    let all = store.try_list("")?;
    let keys: Vec<&str> = all.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(keys, vec!["agent/1", "agent/10", "agent/2", "theme"]);
    Ok(())
}

#[test]
fn import_once_is_idempotent_and_keeps_existing_values() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("store.sqlite");
    let store = SqliteStorage::open(&path)?;
    store.set("keep", "new")?;

    assert!(!store.is_imported("legacy:test")?);
    let entries = vec![
        ("keep".to_string(), "old".to_string()),
        ("imported".to_string(), "v1".to_string()),
    ];
    assert!(store.import_once("legacy:test", &entries)?);
    assert!(store.is_imported("legacy:test")?);
    assert_eq!(store.get("keep").as_deref(), Some("new"));
    assert_eq!(store.get("imported").as_deref(), Some("v1"));

    // A second import for the same source is a no-op, even with new entries.
    let later = vec![
        ("imported".to_string(), "v2".to_string()),
        ("second".to_string(), "v3".to_string()),
    ];
    assert!(!store.import_once("legacy:test", &later)?);
    assert_eq!(store.get("imported").as_deref(), Some("v1"));
    assert_eq!(store.get("second"), None);

    // Another source still gets its own one-time import.
    assert!(store.import_once("legacy:other", &later)?);
    assert_eq!(store.get("second").as_deref(), Some("v3"));

    // The marker lives in the database, not in process memory.
    drop(store);
    let reopened = SqliteStorage::open(&path)?;
    assert!(reopened.is_imported("legacy:test")?);
    assert!(!reopened.import_once("legacy:test", &entries)?);
    assert_eq!(reopened.get("imported").as_deref(), Some("v1"));
    Ok(())
}
