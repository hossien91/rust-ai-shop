//! Integration tests for the host: built-ins, discovery, boot and events.
//!
//! Everything here is real. Manifests are written to temporary directories
//! with `std::fs`, discovered by the host and driven through the kernel; the
//! built-ins write actual JSONL files. No mocks, no network and no sleeping.

use std::{fs, path::Path, sync::Arc};

use host::{boot, builtin, discover, events_json, register_all, services, status_lines};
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
    for plugin in ["log-jsonl", "storage-jsonl"] {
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
    assert_eq!(offered[1].provider, id("storage-jsonl"));
    assert_eq!(offered[1].version, Version::new(1, 0, 0));

    // The second call hands back handles on the same files.
    assert_eq!(second.log.path(), first.log.path());
    assert_eq!(second.storage.path(), first.storage.path());

    // Exactly one registration event per built-in: the second install did
    // not register anything again.
    let registered = registry
        .drain_events()
        .into_iter()
        .filter(|event| matches!(event, LifecycleEvent::Registered { .. }))
        .count();
    assert_eq!(registered, 2);
}

// 2. Storage keeps values in memory and in the JSON file, and a fresh handle
//    on the same path reads them back.
#[test]
fn storage_round_trips_through_the_json_file() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("storage.json");

    let storage = builtin::Storage::open(&path).unwrap();
    assert_eq!(storage.get("theme"), None);

    storage.set("theme", "dark").unwrap();
    storage.set("lang", "fa").unwrap();
    assert_eq!(storage.get("theme").as_deref(), Some("dark"));

    // The file is a JSON object and holds both values.
    let on_disk: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(on_disk["theme"], "dark");
    assert_eq!(on_disk["lang"], "fa");

    // A second `open` on the same path sees the persisted values.
    let reopened = builtin::Storage::open(&path).unwrap();
    assert_eq!(reopened.get("theme").as_deref(), Some("dark"));
    assert_eq!(reopened.get("lang").as_deref(), Some("fa"));

    storage.remove("theme").unwrap();
    assert_eq!(storage.get("theme"), None);

    // The removal is persisted too, and the atomic write left no temp file.
    let after_remove: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert!(after_remove.get("theme").is_none());
    assert_eq!(after_remove["lang"], "fa");
    assert!(!path.with_extension("json.tmp").exists());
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
            plugin: id("storage-jsonl"),
        },
        LifecycleEvent::ServiceProvided {
            plugin: id("storage-jsonl"),
            service: "storage".to_owned(),
            version: Version::new(1, 0, 0),
        },
    ] {
        assert!(parsed.contains(&expected), "missing {expected:?}");
    }

    // Draining took them: the queue is empty now.
    assert!(registry.drain_events().is_empty());
}
