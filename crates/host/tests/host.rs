//! Integration tests for the host: built-ins, discovery, boot and events.
//!
//! Everything here is real. Manifests are written to temporary directories
//! with `std::fs`, discovered by the host and driven through the kernel; the
//! built-ins write real JSONL log lines and a real SQLite database. No
//! mocks, no network and no sleeping.

use std::{fs, path::Path, sync::Arc};

use host::{
    boot, builtin, discover, events_json, ops, register_all, register_all_with_state, services,
    status_lines,
};
use kernel::{Capability, LifecycleEvent, PluginId, PluginState, Registry};
use semver::{Version, VersionReq};
use tempfile::tempdir;

fn id(text: &str) -> PluginId {
    PluginId::new(text).expect("valid plugin id")
}

/// Write `<root>/<dir>/plugin.toml` containing `manifest`.
fn write_plugin(root: &Path, dir: &str, manifest: &str) {
    let directory = root.join(dir);
    fs::create_dir_all(&directory).expect("create plugin directory");
    fs::write(directory.join("plugin.toml"), manifest).expect("write plugin.toml");
}

// 1. Installing the built-ins twice on the same registry and data dir is a
//    no-op: nothing is registered twice and the plugins stay started.
#[test]
fn builtin_install_is_idempotent() {
    let data = tempdir().unwrap();
    let registry = Registry::new();

    let first = builtin::install(&registry, data.path()).unwrap();
    let second = builtin::install(&registry, data.path()).unwrap();

    // Both built-ins exist exactly once and are still running.
    assert_eq!(registry.plugins().len(), 2);
    for plugin in ["log-jsonl", "storage-sqlite"] {
        let summary = registry.plugin(&id(plugin)).unwrap();
        assert_eq!(summary.state, PluginState::Started, "{plugin}");
        assert_eq!(summary.version, Version::new(0, 1, 0), "{plugin}");
    }

    // The services are still published, once each.
    let offered = services(&registry);
    let names: Vec<&str> = offered
        .iter()
        .map(|service| service.name.as_str())
        .collect();
    assert_eq!(names, vec!["log", "storage"]);
    assert_eq!(offered[0].provider, id("log-jsonl"));
    assert_eq!(offered[1].provider, id("storage-sqlite"));
    assert_eq!(offered[1].version, Version::new(1, 0, 0));

    // The second call hands back handles on the same files.
    assert_eq!(second.log.path(), first.log.path());
    assert_eq!(second.storage.path(), first.storage.path());
    assert_eq!(second.storage.path(), data.path().join("shop.db"));

    // Exactly one registration event per built-in: the second install did
    // not register anything again.
    let registered = registry
        .drain_events()
        .into_iter()
        .filter(|event| matches!(event, LifecycleEvent::Registered { .. }))
        .count();
    assert_eq!(registered, 2);
}

// 2. Storage keeps values in the SQLite file, lists them by key, and a fresh
//    handle on the same path reads them back.
#[test]
fn storage_round_trips_through_the_sqlite_file() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("shop.db");

    let storage = builtin::Storage::open(&path).unwrap();
    assert_eq!(storage.get("theme"), None);

    storage.set("theme", "dark").unwrap();
    storage.set("lang", "fa").unwrap();
    assert_eq!(storage.get("theme").as_deref(), Some("dark"));

    // It is a real SQLite database, not a JSON sidecar file.
    assert!(fs::read(&path).unwrap().starts_with(b"SQLite format 3\0"));

    // A second `open` on the same path sees the persisted values.
    let reopened = builtin::Storage::open(&path).unwrap();
    assert_eq!(reopened.get("theme").as_deref(), Some("dark"));
    assert_eq!(reopened.get("lang").as_deref(), Some("fa"));

    storage.remove("theme").unwrap();
    assert_eq!(storage.get("theme"), None);

    // The removal is persisted too, and listing is sorted by key.
    assert_eq!(
        storage.try_list("").unwrap(),
        vec![("lang".to_string(), "fa".to_string())]
    );
    assert_eq!(builtin::Storage::open(&path).unwrap().get("theme"), None);
}

// 3. Every write appends exactly one line, and every line is a JSON object
//    with a level and a message.
#[test]
fn log_appends_one_json_line_per_write() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("host.log.jsonl");
    let log = builtin::Log::new(&path);

    let writes = [("info", "first"), ("warn", "second"), ("error", "third")];
    for (level, message) in writes {
        log.write(level, message).unwrap();
    }

    let text = fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), writes.len());

    for (line, (level, message)) in lines.iter().zip(writes) {
        let entry: serde_json::Value = serde_json::from_str(line).unwrap();
        assert!(entry.is_object(), "not a JSON object: {line}");
        assert_eq!(entry["level"], level);
        assert_eq!(entry["message"], message);
    }

    // A second handle appends instead of truncating.
    builtin::Log::new(&path).write("info", "fourth").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 4);
}

// 4. A discovered plugin that requires `storage` loads and starts once the
//    built-ins are installed, and it can really use the service.
#[test]
fn plugin_requiring_storage_starts_after_builtins() {
    let plugins = tempdir().unwrap();
    let data = tempdir().unwrap();
    let registry = Registry::new();
    let builtins = builtin::install(&registry, data.path()).unwrap();

    write_plugin(
        plugins.path(),
        "agent",
        r#"
id = "agent"
name = "Agent loop"
version = "0.1.0"
capabilities = ["kv"]

[requires]
storage = "^1"
"#,
    );

    let discovered = discover(plugins.path()).unwrap();
    assert_eq!(discovered.len(), 1);
    let registered = register_all(&registry, &discovered).unwrap();
    assert_eq!(registered, vec![id("agent")]);

    // boot skips the already started built-ins and starts only the new one.
    let started = boot(&registry).unwrap();
    assert_eq!(started, vec![id("agent")]);

    let summary = registry.plugin(&id("agent")).unwrap();
    assert_eq!(summary.state, PluginState::Started);
    assert_eq!(summary.requires, vec!["storage".to_owned()]);

    // The dependency is the real built-in service, not a placeholder.
    let storage: Arc<builtin::Storage> = registry
        .require("storage", &VersionReq::parse("^1").unwrap())
        .unwrap();
    storage.set("agent.ready", "yes").unwrap();
    assert_eq!(builtins.storage.get("agent.ready").as_deref(), Some("yes"));
}

// 5. A plugin that is held up at start time fails, is recorded as Failed
//    with a reason, and boot carries on with the other plugins.
//
//    `store-claimed` promises `store` in its manifest but never publishes it
//    (this host has no store implementation), so when the dependents start,
//    nobody actually provides `store`.
#[test]
fn boot_marks_failed_plugin_and_continues() {
    let plugins = tempdir().unwrap();
    let data = tempdir().unwrap();
    let registry = Registry::new();
    builtin::install(&registry, data.path()).unwrap();

    write_plugin(
        plugins.path(),
        "store-claimed",
        r#"
id = "store-claimed"
name = "Store that never publishes"
version = "0.1.0"

[provides]
store = "1.0.0"
"#,
    );
    write_plugin(
        plugins.path(),
        "needs-store",
        r#"
id = "needs-store"
name = "Needs the store"
version = "0.1.0"

[requires]
store = "^1"
"#,
    );
    // Sorts after both of the above: it only starts if boot keeps going.
    write_plugin(
        plugins.path(),
        "zz-agent",
        r#"
id = "zz-agent"
name = "Agent that still starts"
version = "0.1.0"

[requires]
storage = "^1"
"#,
    );

    register_all(&registry, &discover(plugins.path()).unwrap()).unwrap();
    let started = boot(&registry).unwrap();

    assert_eq!(started, vec![id("zz-agent")]);
    assert_eq!(
        registry.plugin(&id("zz-agent")).unwrap().state,
        PluginState::Started
    );

    match registry.plugin(&id("needs-store")).unwrap().state {
        PluginState::Failed(reason) => {
            assert!(reason.contains("store"), "unexpected reason: {reason}");
        }
        other => panic!("needs-store should have failed, was {other:?}"),
    }
    assert!(matches!(
        registry.plugin(&id("store-claimed")).unwrap().state,
        PluginState::Failed(_)
    ));

    // The operator can see the failure in the status lines.
    let lines = status_lines(&registry);
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("needs-store") && line.contains("failed")),
        "status lines: {lines:?}"
    );
}

// 5b. The literal "requires a service nobody provides" case: the kernel
//     refuses to compute a startup order, so boot returns the error before
//     anything is started or marked failed.
#[test]
fn boot_stops_at_an_unresolved_dependency() {
    let plugins = tempdir().unwrap();
    let registry = Registry::new();

    write_plugin(
        plugins.path(),
        "needs-mystery",
        r#"
id = "needs-mystery"
name = "Needs a service nobody offers"
version = "0.1.0"

[requires]
mystery = "^1"
"#,
    );

    register_all(&registry, &discover(plugins.path()).unwrap()).unwrap();
    let error = boot(&registry).unwrap_err();
    assert!(error.to_string().contains("mystery"), "error: {error}");
    assert_eq!(
        registry.plugin(&id("needs-mystery")).unwrap().state,
        PluginState::Registered
    );
}

// 6. The kernel's startup order over discovered manifests puts providers
//    before the plugins that depend on them.
#[test]
fn startup_order_puts_providers_before_dependents() {
    let plugins = tempdir().unwrap();

    write_plugin(
        plugins.path(),
        "alpha-storage",
        r#"
id = "alpha-storage"
name = "Storage"
version = "0.1.0"

[provides]
storage = "1.0.0"
"#,
    );
    write_plugin(
        plugins.path(),
        "middle-store",
        r#"
id = "middle-store"
name = "Store"
version = "0.1.0"

[provides]
store = "1.0.0"

[requires]
storage = "^1"
"#,
    );
    write_plugin(
        plugins.path(),
        "zeta-agent",
        r#"
id = "zeta-agent"
name = "Agent"
version = "0.1.0"

[requires]
storage = "^1"
store = "^1"
"#,
    );

    let registry = Registry::new();
    register_all(&registry, &discover(plugins.path()).unwrap()).unwrap();
    let order = registry.startup_order().unwrap();

    fn position(order: &[PluginId], plugin: &str) -> usize {
        order
            .iter()
            .position(|id| id.as_str() == plugin)
            .unwrap_or_else(|| panic!("{plugin} missing from {order:?}"))
    }

    assert_eq!(order.len(), 3);
    assert!(position(&order, "alpha-storage") < position(&order, "middle-store"));
    assert!(position(&order, "middle-store") < position(&order, "zeta-agent"));
    assert!(position(&order, "alpha-storage") < position(&order, "zeta-agent"));
}

// 7. events_json emits exactly one JSON object per event and each line
//    deserialises back into the same LifecycleEvent.
#[test]
fn events_json_is_one_json_object_per_event() {
    let data = tempdir().unwrap();
    let registry = Registry::new();
    builtin::install(&registry, data.path()).unwrap();

    let events = registry.drain_events();
    assert!(!events.is_empty());
    let lines = events_json(&events);
    assert_eq!(lines.len(), events.len());

    let mut parsed = Vec::new();
    for (line, event) in lines.iter().zip(&events) {
        assert!(!line.contains('\n'), "one event per line: {line}");
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        assert!(value.is_object(), "not a JSON object: {line}");
        assert!(value.get("event").is_some(), "missing event tag: {line}");
        let round_tripped: LifecycleEvent = serde_json::from_str(line).unwrap();
        assert_eq!(&round_tripped, event);
        parsed.push(round_tripped);
    }

    // Every lifecycle step of the built-ins made it through.
    for expected in [
        LifecycleEvent::Registered {
            plugin: id("log-jsonl"),
        },
        LifecycleEvent::Granted {
            plugin: id("log-jsonl"),
            capability: Capability::Log,
        },
        LifecycleEvent::Started {
            plugin: id("storage-sqlite"),
        },
        LifecycleEvent::ServiceProvided {
            plugin: id("storage-sqlite"),
            service: "storage".to_owned(),
            version: Version::new(1, 0, 0),
        },
    ] {
        assert!(parsed.contains(&expected), "missing {expected:?}");
    }

    // Draining took them: the queue is empty now.
    assert!(registry.drain_events().is_empty());
}

// 8. Disabling a plugin on disk keeps its directory and manifest, records the
//    flag in plugins.lock, and a boot with that state does not start it.
#[test]
fn disabled_plugin_is_not_started_on_boot() {
    let plugins = tempdir().unwrap();
    let data = tempdir().unwrap();
    write_plugin(
        plugins.path(),
        "agent",
        r#"
id = "agent"
name = "Agent loop"
version = "0.1.0"

[requires]
storage = "^1"
"#,
    );

    let directory = plugins.path().join("agent");
    assert!(ops::set_enabled(plugins.path(), &id("agent"), false).unwrap());
    assert!(!ops::set_enabled(plugins.path(), &id("agent"), false).unwrap());
    // Disabling does not uninstall: the manifest stays.
    assert!(directory.join("plugin.toml").is_file());

    // The state file records it as JSON.
    let state: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(plugins.path().join(ops::STATE_FILE)).unwrap())
            .unwrap();
    assert_eq!(state["plugins"]["agent"]["enabled"], false);
    assert_eq!(state["plugins"]["agent"]["version"], "0.1.0");

    let registry = Registry::new();
    builtin::install(&registry, data.path()).unwrap();
    let discovered = discover(plugins.path()).unwrap();
    let state = ops::PluginStateFile::load(plugins.path()).unwrap();
    register_all_with_state(&registry, &discovered, &state).unwrap();

    let started = boot(&registry).unwrap();
    assert!(started.is_empty(), "started: {started:?}");
    let summary = registry.plugin(&id("agent")).unwrap();
    assert!(!summary.enabled);
    assert_ne!(summary.state, PluginState::Started);

    // status shows it as disabled, not as stopped or failed.
    let lines = status_lines(&registry);
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("agent")
                && line.split_whitespace().nth(1) == Some("disabled")),
        "status lines: {lines:?}"
    );

    // Enabling it again and booting starts it.
    ops::set_enabled(plugins.path(), &id("agent"), true).unwrap();
    let registry = Registry::new();
    builtin::install(&registry, data.path()).unwrap();
    let state = ops::PluginStateFile::load(plugins.path()).unwrap();
    register_all_with_state(&registry, &discover(plugins.path()).unwrap(), &state).unwrap();
    assert_eq!(boot(&registry).unwrap(), vec![id("agent")]);
    assert_eq!(
        registry.plugin(&id("agent")).unwrap().state,
        PluginState::Started
    );
}

// 9. Updating a plugin swaps the directory contents, bumps the recorded
//    version and keeps the enabled flag; the previous copy is removed only
//    after the new one is recorded.
#[test]
fn update_swaps_version_and_keeps_enabled_flag() {
    let plugins = tempdir().unwrap();
    let source = tempdir().unwrap();

    write_plugin(
        plugins.path(),
        "store-woo",
        r#"
id = "store-woo"
name = "Store"
version = "0.1.0"
"#,
    );
    ops::set_enabled(plugins.path(), &id("store-woo"), false).unwrap();
    assert_eq!(
        ops::current_version(plugins.path(), &id("store-woo")).unwrap(),
        Some(Version::new(0, 1, 0))
    );

    // The update source carries a newer manifest and an extra file.
    write_plugin(
        source.path(),
        "store-woo",
        r#"
id = "store-woo"
name = "Store"
version = "0.2.0"
"#,
    );
    fs::write(source.path().join("store-woo").join("extra.txt"), "payload").unwrap();

    let updated = ops::update_from_dir(&source.path().join("store-woo"), plugins.path()).unwrap();
    assert_eq!(updated.id, id("store-woo"));
    assert_eq!(updated.version, Version::new(0, 2, 0));
    assert!(!updated.enabled, "the enabled flag survives an update");

    // The installed directory is the new one, with the extra file.
    let directory = plugins.path().join("store-woo");
    let manifest: kernel::Manifest =
        toml::from_str(&fs::read_to_string(directory.join("plugin.toml")).unwrap()).unwrap();
    assert_eq!(manifest.version, Version::new(0, 2, 0));
    assert_eq!(
        fs::read_to_string(directory.join("extra.txt")).unwrap(),
        "payload"
    );

    // The state file has the new version and a manifest hash.
    let state = ops::PluginStateFile::load(plugins.path()).unwrap();
    let entry = state.entry(&id("store-woo")).unwrap();
    assert_eq!(entry.version, Version::new(0, 2, 0));
    assert_eq!(entry.manifest_hash.len(), 64);
    assert!(!entry.enabled);

    // The temporary and the previous copy are gone.
    assert!(!plugins.path().join("store-woo.new").exists());
    assert!(!plugins.path().join("store-woo.previous-0.1.0").exists());

    let installed = ops::list_installed(plugins.path()).unwrap();
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0].version, Version::new(0, 2, 0));
    assert!(!installed[0].enabled);
}

// 10. Updating a plugin whose dependent requires an incompatible version is
//     rejected by the kernel and the registry keeps the old manifest.
#[test]
fn update_incompatible_with_a_dependent_is_rejected() {
    let registry = Registry::new();
    registry
        .register(
            toml::from_str::<kernel::Manifest>(
                r#"
id = "store-woo"
name = "Store"
version = "1.0.0"
[provides]
store = "1.2.0"
"#,
            )
            .unwrap(),
        )
        .unwrap();
    registry
        .register(
            toml::from_str::<kernel::Manifest>(
                r#"
id = "checkout"
name = "Checkout"
version = "0.1.0"
[requires]
store = "^1"
"#,
            )
            .unwrap(),
        )
        .unwrap();

    // In-range: accepted.
    registry
        .replace_manifest(
            toml::from_str(
                r#"
id = "store-woo"
name = "Store"
version = "1.1.0"
[provides]
store = "1.5.0"
"#,
            )
            .unwrap(),
        )
        .unwrap();

    // Major bump: checkout requires ^1, so this is refused.
    let error = registry
        .replace_manifest(
            toml::from_str(
                r#"
id = "store-woo"
name = "Store"
version = "2.0.0"
[provides]
store = "2.0.0"
"#,
            )
            .unwrap(),
        )
        .unwrap_err();
    match error {
        kernel::KernelError::UpdateRejected { plugin, reason } => {
            assert_eq!(plugin, "store-woo");
            assert!(reason.contains("checkout"), "reason: {reason}");
        }
        other => panic!("expected UpdateRejected, got {other:?}"),
    }
    assert_eq!(
        registry.plugin(&id("store-woo")).unwrap().version,
        Version::new(1, 1, 0)
    );
}

// 11. An update source without a manifest is refused and nothing changes.
#[test]
fn update_without_a_manifest_is_refused() {
    let plugins = tempdir().unwrap();
    let source = tempdir().unwrap();
    let error = ops::update_from_dir(source.path(), plugins.path()).unwrap_err();
    assert!(matches!(error, host::HostError::Io { .. }));
    assert!(ops::list_installed(plugins.path()).unwrap().is_empty());
}

// 12. The installed table reads the manifest as the source of truth and the
//     lock file for the enabled flag.
#[test]
fn list_installed_reports_id_version_and_enabled() {
    let plugins = tempdir().unwrap();
    write_plugin(
        plugins.path(),
        "b-plugin",
        r#"
id = "b-plugin"
name = "B"
version = "2.0.0"
"#,
    );
    write_plugin(
        plugins.path(),
        "a-plugin",
        r#"
id = "a-plugin"
name = "A"
version = "1.0.0"
"#,
    );
    ops::set_enabled(plugins.path(), &id("b-plugin"), false).unwrap();

    let installed = ops::list_installed(plugins.path()).unwrap();
    assert_eq!(installed.len(), 2);
    assert_eq!(installed[0].id, id("a-plugin"));
    assert!(installed[0].enabled);
    assert_eq!(installed[1].id, id("b-plugin"));
    assert_eq!(installed[1].version, Version::new(2, 0, 0));
    assert!(!installed[1].enabled);
}

// 13. A filesystem update that would break an installed dependent is refused
//     before anything is touched, and the old directory stays as it was.
#[test]
fn update_incompatible_with_an_installed_dependent_is_refused_on_disk() {
    let plugins = tempdir().unwrap();
    let source = tempdir().unwrap();

    write_plugin(
        plugins.path(),
        "store-woo",
        r#"
id = "store-woo"
name = "Store"
version = "1.0.0"

[provides]
store = "1.2.0"
"#,
    );
    write_plugin(
        plugins.path(),
        "checkout",
        r#"
id = "checkout"
name = "Checkout"
version = "0.1.0"

[requires]
store = "^1"
"#,
    );
    write_plugin(
        source.path(),
        "store-woo",
        r#"
id = "store-woo"
name = "Store"
version = "2.0.0"

[provides]
store = "2.0.0"
"#,
    );

    let error = ops::update_from_dir(&source.path().join("store-woo"), plugins.path()).unwrap_err();
    match error {
        host::HostError::UpdateRejected { plugin, reason } => {
            assert_eq!(plugin, "store-woo");
            assert!(reason.contains("checkout"), "reason: {reason}");
        }
        other => panic!("expected UpdateRejected, got {other:?}"),
    }

    // Nothing changed on disk: same manifest, no staging leftovers.
    let manifest: kernel::Manifest =
        toml::from_str(&fs::read_to_string(plugins.path().join("store-woo/plugin.toml")).unwrap())
            .unwrap();
    assert_eq!(manifest.version, Version::new(1, 0, 0));
    assert!(!plugins.path().join("store-woo.new").exists());
    assert!(!plugins.path().read_dir().unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".previous-")
    }));
}

// 14. An interrupted update (plugin directory gone, `.previous-<version>`
//     left behind) is recovered on the next update instead of losing the
//     install.
#[test]
fn update_recovers_an_interrupted_previous_copy() {
    let plugins = tempdir().unwrap();
    let source = tempdir().unwrap();

    // Simulate the crash window: only the previous copy survives.
    write_plugin(
        plugins.path(),
        "store-woo.previous-0.1.0",
        r#"
id = "store-woo"
name = "Store"
version = "0.1.0"
"#,
    );
    write_plugin(
        source.path(),
        "store-woo",
        r#"
id = "store-woo"
name = "Store"
version = "0.2.0"
"#,
    );

    let updated = ops::update_from_dir(&source.path().join("store-woo"), plugins.path()).unwrap();
    assert_eq!(updated.version, Version::new(0, 2, 0));
    assert_eq!(
        ops::current_version(plugins.path(), &id("store-woo")).unwrap(),
        Some(Version::new(0, 2, 0))
    );
    assert!(!plugins.path().join("store-woo.previous-0.1.0").exists());
}

// 15. The legacy `<data>/storage.json` is imported into `shop.db` once; a
//     newer value in the live store wins and later edits to the legacy file
//     are ignored.
#[test]
fn legacy_json_is_imported_once_without_overwriting_newer_values() {
    let data = tempdir().unwrap();
    fs::write(
        data.path().join("storage.json"),
        r#"{"legacy.only":"old","overlap":"from legacy"}"#,
    )
    .unwrap();

    let registry = Registry::new();
    let builtins = builtin::install(&registry, data.path()).unwrap();
    assert_eq!(builtins.storage.get("legacy.only").as_deref(), Some("old"));
    assert_eq!(
        builtins.storage.get("overlap").as_deref(),
        Some("from legacy")
    );

    builtins.storage.set("overlap", "newer").unwrap();
    fs::write(
        data.path().join("storage.json"),
        r#"{"overlap":"from legacy","written.later":"ignored"}"#,
    )
    .unwrap();
    let imported = builtin::migrate_legacy_json(&builtins.storage, data.path()).unwrap();
    assert!(!imported, "the marker makes the import one-time");
    assert_eq!(builtins.storage.get("overlap").as_deref(), Some("newer"));
    assert_eq!(builtins.storage.get("written.later"), None);

    // Re-installing the builtins on the same data dir does not re-import.
    let second = builtin::install(&Registry::new(), data.path()).unwrap();
    assert_eq!(second.storage.get("overlap").as_deref(), Some("newer"));
    assert_eq!(second.storage.get("written.later"), None);
}

// 16. The old storage sidecar database beside the plugins is imported once
//     into the native store; existing native keys are preserved.
#[test]
fn legacy_sidecar_database_is_imported_once_without_overwriting() {
    let plugins = tempdir().unwrap();
    let data = tempdir().unwrap();
    let legacy_dir = plugins.path().join("storage-sqlite");
    fs::create_dir_all(&legacy_dir).unwrap();
    let legacy_path = legacy_dir.join("storage.sqlite");
    {
        let legacy = builtin::Storage::open(&legacy_path).unwrap();
        legacy.set("sidecar.only", "old").unwrap();
        legacy.set("overlap", "from sidecar").unwrap();
    }

    let registry = Registry::new();
    let builtins = builtin::install(&registry, data.path()).unwrap();
    assert_eq!(builtins.storage.get("sidecar.only"), None);

    let imported = builtin::migrate_legacy_sidecar(&builtins.storage, plugins.path()).unwrap();
    assert!(imported);
    assert_eq!(builtins.storage.get("sidecar.only").as_deref(), Some("old"));
    assert_eq!(
        builtins.storage.get("overlap").as_deref(),
        Some("from sidecar")
    );

    builtins.storage.set("overlap", "newer").unwrap();
    {
        let legacy = builtin::Storage::open(&legacy_path).unwrap();
        legacy.set("sidecar.only", "changed").unwrap();
        legacy.set("written.later", "ignored").unwrap();
    }
    let imported = builtin::migrate_legacy_sidecar(&builtins.storage, plugins.path()).unwrap();
    assert!(!imported, "the marker makes the import one-time");
    assert_eq!(builtins.storage.get("overlap").as_deref(), Some("newer"));
    assert_eq!(builtins.storage.get("sidecar.only").as_deref(), Some("old"));
    assert_eq!(builtins.storage.get("written.later"), None);
}
