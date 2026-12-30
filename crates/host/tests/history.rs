//! Integration tests for the operation history and rollback.
//!
//! Everything is real: entries are recorded into a temporary plugins
//! directory, plugin directories are moved by the same atomic rename code the
//! installer will call, and the rollback undoes them on disk. Timestamps come
//! from the clock, so assertions only rely on ordering, never on a value.

use std::{
    fs,
    path::{Path, PathBuf},
};

use host::{
    HostError,
    history::{self, Actor, Entry, History, Op},
};
use kernel::PluginId;
use semver::Version;
use tempfile::tempdir;

fn id(text: &str) -> PluginId {
    PluginId::new(text).expect("valid plugin id")
}

fn version(text: &str) -> Version {
    Version::parse(text).expect("valid version")
}

/// Write `<root>/<dir>/plugin.toml` with `version` in it.
fn write_plugin(root: &Path, plugin: &str, plugin_version: &str) -> PathBuf {
    let directory = root.join(plugin);
    fs::create_dir_all(&directory).unwrap();
    fs::write(
        directory.join("plugin.toml"),
        format!("id = \"{plugin}\"\nname = \"{plugin}\"\nversion = \"{plugin_version}\"\n"),
    )
    .unwrap();
    directory
}

fn manifest_version(directory: &Path) -> String {
    let text = fs::read_to_string(directory.join("plugin.toml")).unwrap();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("version = ")
            && let Some(value) = rest.trim().strip_prefix('"')
        {
            return value.trim_end_matches('"').to_owned();
        }
    }
    panic!("no version in {}", directory.display());
}

fn entry(op: Op, plugin: &str) -> Entry {
    Entry {
        at: history::unix_now(),
        op,
        plugin: id(plugin),
        from_version: None,
        to_version: None,
        backup: None,
        actor: Actor::Cli,
    }
}

// 1. record appends one JSON object per line and open reads them back in order.
#[test]
fn record_appends_and_open_reads_back() {
    let plugins = tempdir().unwrap();
    let history = History::open(plugins.path()).unwrap();
    assert!(history.entries(0).is_empty());

    let mut install = entry(Op::Install, "agent");
    install.to_version = Some(version("0.1.0"));
    let mut disable = entry(Op::Disable, "agent");
    disable.from_version = Some(version("0.1.0"));
    disable.to_version = Some(version("0.1.0"));
    disable.actor = Actor::Agent;
    history.record(install.clone()).unwrap();
    history.record(disable.clone()).unwrap();

    let file = plugins.path().join(history::HISTORY_FILE);
    let lines: Vec<String> = fs::read_to_string(&file)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(lines.len(), 2);
    for line in &lines {
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        assert!(value.get("at").is_some(), "missing at: {line}");
        assert!(value.get("op").is_some(), "missing op: {line}");
        assert!(value.get("plugin").is_some(), "missing plugin: {line}");
        assert!(value.get("actor").is_some(), "missing actor: {line}");
    }
    assert_eq!(lines[0], serde_json::to_string(&install).unwrap());
    assert!(lines[0].contains("\"from_version\":null"));

    // A fresh handle sees the same entries, oldest first in the file.
    let reopened = History::open(plugins.path()).unwrap();
    let all = reopened.entries(0);
    assert_eq!(all, vec![disable.clone(), install.clone()]);
    assert_eq!(all[0].actor, Actor::Agent);
}

// 2. entries(limit) returns the newest first, capped at limit.
#[test]
fn entries_are_newest_first_and_limited() {
    let plugins = tempdir().unwrap();
    let history = History::open(plugins.path()).unwrap();
    for (index, op) in [Op::Install, Op::Enable, Op::Disable, Op::Update]
        .into_iter()
        .enumerate()
    {
        let mut item = entry(op, "agent");
        item.at = 1_700_000_000 + index as u64;
        history.record(item).unwrap();
    }

    let all: Vec<Op> = history.entries(0).iter().map(|item| item.op).collect();
    assert_eq!(all, vec![Op::Update, Op::Disable, Op::Enable, Op::Install]);

    let two: Vec<Op> = history.entries(2).iter().map(|item| item.op).collect();
    assert_eq!(two, vec![Op::Update, Op::Disable]);

    assert!(history.entries(0)[0].at >= history.entries(0)[1].at);
}

// 3. A malformed line is an error that names the line, not a silent skip.
#[test]
fn open_rejects_a_malformed_line() {
    let plugins = tempdir().unwrap();
    let history = History::open(plugins.path()).unwrap();
    history.record(entry(Op::Install, "agent")).unwrap();
    let file = plugins.path().join(history::HISTORY_FILE);
    let mut text = fs::read_to_string(&file).unwrap();
    text.push_str("not json\n");
    fs::write(&file, text).unwrap();

    match History::open(plugins.path()) {
        Err(HostError::History { line, .. }) => assert_eq!(line, 2),
        other => panic!("expected a history error on line 2, got {other:?}"),
    }
}

// 4. An update rolls back to the previous version, and the rollback keeps
//    the updated version in a backup instead of deleting it.
#[test]
fn rollback_of_update_restores_the_previous_version() {
    let plugins = tempdir().unwrap();
    let history = History::open(plugins.path()).unwrap();

    // Before the update: v0.1.0 installed.
    write_plugin(plugins.path(), "agent", "0.1.0");
    let mut install = entry(Op::Install, "agent");
    install.to_version = Some(version("0.1.0"));
    history.record(install).unwrap();

    // The update backs up 0.1.0 and puts 0.2.0 in place.
    let backup = history.backup(&id("agent"), &version("0.1.0")).unwrap();
    assert!(backup.starts_with(Path::new(history::BACKUP_DIR)));
    assert!(!plugins.path().join("agent").exists());
    write_plugin(plugins.path(), "agent", "0.2.0");
    let mut update = entry(Op::Update, "agent");
    update.from_version = Some(version("0.1.0"));
    update.to_version = Some(version("0.2.0"));
    update.backup = Some(backup);
    history.record(update).unwrap();

    // Rolling back one step undoes only the update.
    let done = history::rollback(plugins.path(), 1).unwrap();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].op, Op::Rollback);
    assert_eq!(done[0].from_version, Some(version("0.2.0")));
    assert_eq!(done[0].to_version, Some(version("0.1.0")));

    let directory = plugins.path().join("agent");
    assert_eq!(manifest_version(&directory), "0.1.0");
    // The updated version was kept in a backup, not thrown away.
    let kept = done[0].backup.clone().unwrap();
    assert!(history.resolve(&kept).is_dir());
    assert_eq!(manifest_version(&history.resolve(&kept)), "0.2.0");

    // The rollback itself is in the history, and it is not rolled back again.
    let reopened = History::open(plugins.path()).unwrap();
    assert_eq!(reopened.entries(1)[0].op, Op::Rollback);
    let second = history::rollback(plugins.path(), 1).unwrap();
    assert_eq!(second[0].op, Op::Rollback);
    assert!(!plugins.path().join("agent").exists(), "install undone");
}

// 5. An uninstall is restored from its backup.
#[test]
fn rollback_of_uninstall_restores_the_plugin() {
    let plugins = tempdir().unwrap();
    let history = History::open(plugins.path()).unwrap();
    write_plugin(plugins.path(), "store-woo", "1.2.3");

    let backup = history.backup(&id("store-woo"), &version("1.2.3")).unwrap();
    let mut uninstall = entry(Op::Uninstall, "store-woo");
    uninstall.from_version = Some(version("1.2.3"));
    uninstall.backup = Some(backup);
    history.record(uninstall).unwrap();
    assert!(!plugins.path().join("store-woo").exists());

    let done = history::rollback(plugins.path(), 1).unwrap();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].to_version, Some(version("1.2.3")));
    assert_eq!(manifest_version(&plugins.path().join("store-woo")), "1.2.3");
}

// 6. An enable is flipped back to disabled and a disable back to enabled.
#[test]
fn rollback_flips_enable_and_disable() {
    let plugins = tempdir().unwrap();
    let history = History::open(plugins.path()).unwrap();
    write_plugin(plugins.path(), "agent", "0.1.0");
    let agent = id("agent");

    history.set_enabled(&agent, false).unwrap();
    assert!(!history.is_enabled(&agent));
    let mut disable = entry(Op::Disable, "agent");
    disable.to_version = Some(version("0.1.0"));
    history.record(disable).unwrap();

    history.set_enabled(&agent, true).unwrap();
    assert!(history.is_enabled(&agent));
    let mut enable = entry(Op::Enable, "agent");
    enable.from_version = Some(version("0.1.0"));
    history.record(enable).unwrap();

    // Undo the enable: disabled again.
    history::rollback(plugins.path(), 1).unwrap();
    assert!(!history.is_enabled(&agent));

    // The rollback was recorded, so undoing one more step hits the disable
    // entry: enabled again. (Rollback entries are skipped.)
    history::rollback(plugins.path(), 1).unwrap();
    assert!(history.is_enabled(&agent));
}

// 7. On the first failure the rollback stops, reports what was done and
//    leaves the rest untouched.
#[test]
fn rollback_stops_at_the_first_failure() {
    let plugins = tempdir().unwrap();
    let history = History::open(plugins.path()).unwrap();
    write_plugin(plugins.path(), "agent", "0.1.0");

    // Older entry: a disable that can be undone.
    let mut disable = entry(Op::Disable, "agent");
    disable.to_version = Some(version("0.1.0"));
    history.record(disable).unwrap();
    history.set_enabled(&id("agent"), false).unwrap();

    // Newer entry: an uninstall whose backup is gone, so it cannot be undone.
    let mut uninstall = entry(Op::Uninstall, "beta");
    uninstall.from_version = Some(version("0.1.0"));
    uninstall.backup = Some(PathBuf::from(".backup/beta-0.1.0-1"));
    history.record(uninstall).unwrap();

    let error = history::rollback(plugins.path(), 2).unwrap_err();
    match error {
        HostError::Rollback {
            done,
            op,
            plugin,
            remaining,
            reason,
        } => {
            // Nothing was undone: the failure is the newest entry.
            assert!(done.is_empty());
            assert_eq!(op, Op::Uninstall);
            assert_eq!(plugin, id("beta"));
            assert_eq!(remaining, 2);
            assert!(reason.contains("beta"), "reason: {reason}");
        }
        other => panic!("expected a rollback error, got {other:?}"),
    }
    // The older disable entry was not touched.
    assert!(!history.is_enabled(&id("agent")));

    // With the backup back in place the same rollback now succeeds for both.
    fs::create_dir_all(plugins.path().join(".backup/beta-0.1.0-1")).unwrap();
    fs::write(
        plugins.path().join(".backup/beta-0.1.0-1/plugin.toml"),
        "id = \"beta\"\nname = \"Beta\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let done = history::rollback(plugins.path(), 2).unwrap();
    assert_eq!(done.len(), 2);
    assert_eq!(done[0].plugin, id("beta"));
    assert_eq!(done[1].plugin, id("agent"));
    assert!(history.is_enabled(&id("agent")));
}

// 8. steps = 0 does nothing, and a plugin with no history rolls back to an
//    empty result instead of an error.
#[test]
fn rollback_with_nothing_to_do() {
    let plugins = tempdir().unwrap();
    assert!(history::rollback(plugins.path(), 0).unwrap().is_empty());
    assert!(history::rollback(plugins.path(), 3).unwrap().is_empty());
    let history = History::open(plugins.path()).unwrap();
    assert!(history.entries(5).is_empty());
}

// 9. Entries survive as a plain JSONL contract that another tool can write.
#[test]
fn history_reads_a_hand_written_file() {
    let plugins = tempdir().unwrap();
    let line = r#"{"at":1700000000,"op":"install","plugin":"agent","from_version":null,"to_version":"0.1.0","backup":null,"actor":"agent"}"#;
    fs::write(
        plugins.path().join(history::HISTORY_FILE),
        format!("{line}\n"),
    )
    .unwrap();

    let history = History::open(plugins.path()).unwrap();
    let entries = history.entries(0);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].op, Op::Install);
    assert_eq!(entries[0].actor, Actor::Agent);
    assert_eq!(entries[0].to_version, Some(version("0.1.0")));
    assert_eq!(entries[0].backup, None);
}

// 10. A filtered rollback removes only that plugin's entry, so a later
//     global rollback still undoes the other plugin.
#[test]
fn filtered_rollback_leaves_other_plugins_pending() {
    let plugins = tempdir().unwrap();
    let history = History::open(plugins.path()).unwrap();

    write_plugin(plugins.path(), "agent", "0.1.0");
    let mut agent_install = entry(Op::Install, "agent");
    agent_install.to_version = Some(version("0.1.0"));
    history.record(agent_install).unwrap();

    write_plugin(plugins.path(), "store-woo", "1.0.0");
    let mut store_install = entry(Op::Install, "store-woo");
    store_install.to_version = Some(version("1.0.0"));
    history.record(store_install).unwrap();

    let done = history::rollback_plugin(plugins.path(), "agent", 1).unwrap();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].plugin, id("agent"));
    assert!(!plugins.path().join("agent").exists());
    assert!(plugins.path().join("store-woo").exists());

    // No agent entry is pending any more, and the rollback entry must not
    // consume the newer store-woo entry.
    assert!(
        history::rollback_plugin(plugins.path(), "agent", 1)
            .unwrap()
            .is_empty()
    );
    assert!(plugins.path().join("store-woo").exists());

    let done = history::rollback(plugins.path(), 1).unwrap();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].plugin, id("store-woo"));
    assert!(!plugins.path().join("store-woo").exists());
}

// 11. An externally created backup can be imported into the history backup
//     directory and reports the same relative path layout as `backup`.
#[test]
fn import_backup_moves_an_external_directory_into_history() {
    let plugins = tempdir().unwrap();
    let history = History::open(plugins.path()).unwrap();
    let external = plugins.path().join(".bak-agent");
    write_plugin(plugins.path(), ".bak-agent", "0.1.0");

    let imported = history
        .import_backup(&id("agent"), &version("0.1.0"), &external)
        .unwrap();
    assert!(imported.starts_with(Path::new(history::BACKUP_DIR)));
    assert!(!external.exists());
    let resolved = history.resolve(&imported);
    assert!(resolved.is_dir());
    assert_eq!(manifest_version(&resolved), "0.1.0");
}
