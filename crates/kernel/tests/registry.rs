use std::sync::Arc;

use kernel::{Capability, KernelError, LifecycleEvent, Manifest, PluginId, PluginState, Registry};
use semver::{Version, VersionReq};

/// A service is an ordinary shared type: plugins agree on the struct (or the
/// trait they coerce it to) and look it up by name.
#[derive(Debug, PartialEq, Eq)]
struct Greeter {
    greeting: String,
}

impl Greeter {
    fn greet(&self) -> &str {
        &self.greeting
    }
}

fn id(text: &str) -> PluginId {
    PluginId::new(text).unwrap()
}

fn version(text: &str) -> Version {
    Version::parse(text).unwrap()
}

fn req(text: &str) -> VersionReq {
    VersionReq::parse(text).unwrap()
}

fn manifest(plugin: &str, provides: &[(&str, &str)], requires: &[(&str, &str)]) -> Manifest {
    Manifest {
        id: id(plugin),
        name: plugin.to_owned(),
        version: version("1.0.0"),
        provides: provides
            .iter()
            .map(|(name, version_text)| ((*name).to_owned(), version(version_text)))
            .collect(),
        requires: requires
            .iter()
            .map(|(name, req_text)| ((*name).to_owned(), req(req_text)))
            .collect(),
        capabilities: [Capability::Log, Capability::Http(vec!["shop.test".into()])]
            .into_iter()
            .collect(),
        signature: None,
        host_min: None,
    }
}

fn loaded_provider(registry: &Registry) -> PluginId {
    let plugin = id("greeter");
    registry
        .register(manifest("greeter", &[("greeter", "1.2.0")], &[]))
        .unwrap();
    registry.load(&plugin).unwrap();
    registry
        .provide(
            &plugin,
            "greeter",
            version("1.2.0"),
            Arc::new(Greeter {
                greeting: "hello".into(),
            }),
        )
        .unwrap();
    plugin
}

#[test]
fn plugin_ids_are_validated() {
    assert!(PluginId::new("agent").is_ok());
    assert!(PluginId::new("store-woo").is_ok());
    assert!(PluginId::new("a.b_c-1").is_ok());
    assert!(PluginId::new("").is_err());
    assert!(PluginId::new("-agent").is_err());
    assert!(PluginId::new("Agent").is_err());
    assert!(PluginId::new("a b").is_err());
    assert!(PluginId::new("a".repeat(65)).is_err());
    assert!(PluginId::new("a".repeat(64)).is_ok());
}

#[test]
fn capabilities_round_trip_as_manifest_strings() {
    let parse = |text: &str| -> Result<Capability, String> {
        toml::Value::String(text.to_owned())
            .try_into()
            .map_err(|error: toml::de::Error| error.to_string())
    };

    assert_eq!(parse("log"), Ok(Capability::Log));
    assert_eq!(parse("kv"), Ok(Capability::Kv));
    assert_eq!(parse("process"), Ok(Capability::Process));
    assert_eq!(
        parse("http:api.shop.test,cdn.shop.test"),
        Ok(Capability::Http(vec![
            "api.shop.test".into(),
            "cdn.shop.test".into()
        ]))
    );
    assert_eq!(
        parse("fs:/data/workspace"),
        Ok(Capability::Fs(vec!["/data/workspace".into()]))
    );
    assert!(parse("network").is_err());
    assert!(parse("http:").is_err());

    assert_eq!(Capability::Log.to_string(), "log");
    assert_eq!(
        Capability::Http(vec!["a.test".into()]).to_string(),
        "http:a.test"
    );
}

#[test]
fn duplicate_plugins_are_rejected() {
    let registry = Registry::new();
    registry.register(manifest("agent", &[], &[])).unwrap();
    let error = registry.register(manifest("agent", &[], &[])).unwrap_err();
    assert_eq!(error, KernelError::PluginAlreadyRegistered("agent".into()));
}

#[test]
fn services_are_looked_up_by_name_version_and_type() {
    let registry = Registry::new();
    let plugin = loaded_provider(&registry);

    let greeter = registry.require::<Greeter>("greeter", &req("^1")).unwrap();
    assert_eq!(greeter.greet(), "hello");

    assert!(matches!(
        registry.require::<Greeter>("greeter", &req("^2")),
        Err(KernelError::ServiceVersionMismatch { .. })
    ));
    assert!(matches!(
        registry.require::<String>("greeter", &req("^1")),
        Err(KernelError::ServiceTypeMismatch { .. })
    ));
    assert!(matches!(
        registry.require::<Greeter>("missing", &req("^1")),
        Err(KernelError::ServiceMissing { .. })
    ));

    let info = registry.service("greeter").unwrap();
    assert_eq!(info.version, version("1.2.0"));
    assert_eq!(info.provider, plugin);
}

#[test]
fn a_service_can_only_be_claimed_once() {
    let registry = Registry::new();
    loaded_provider(&registry);
    // A second plugin claiming the same service is rejected at registration,
    // before it can ever provide a competing value.
    let error = registry
        .register(manifest("other", &[("greeter", "1.2.0")], &[]))
        .unwrap_err();
    assert_eq!(
        error,
        KernelError::ServiceAlreadyProvided {
            name: "greeter".into()
        }
    );
}

#[test]
fn provided_services_must_be_declared_in_the_manifest() {
    let registry = Registry::new();
    let plugin = id("sneaky");
    registry.register(manifest("sneaky", &[], &[])).unwrap();
    registry.load(&plugin).unwrap();
    let error = registry
        .provide(
            &plugin,
            "greeter",
            version("1.0.0"),
            Arc::new(Greeter {
                greeting: "hi".into(),
            }),
        )
        .unwrap_err();
    assert!(matches!(error, KernelError::ServiceNotDeclared { .. }));
}

#[test]
fn capabilities_are_granted_only_if_requested() {
    let registry = Registry::new();
    let plugin = id("agent");
    registry.register(manifest("agent", &[], &[])).unwrap();

    registry.grant(&plugin, Capability::Log).unwrap();
    let error = registry.grant(&plugin, Capability::Process).unwrap_err();
    assert!(matches!(error, KernelError::CapabilityNotRequested { .. }));

    let summary = registry.plugin(&plugin).unwrap();
    assert_eq!(summary.granted, vec![Capability::Log]);

    let events = registry.drain_events();
    assert!(events.contains(&LifecycleEvent::Granted {
        plugin: plugin.clone(),
        capability: Capability::Log,
    }));
    assert!(registry.drain_events().is_empty());
}

#[test]
fn lifecycle_transitions_are_enforced() {
    let registry = Registry::new();
    let plugin = id("agent");
    registry.register(manifest("agent", &[], &[])).unwrap();

    assert!(matches!(
        registry.start(&plugin),
        Err(KernelError::InvalidTransition { .. })
    ));
    registry.load(&plugin).unwrap();
    registry.start(&plugin).unwrap();
    assert_eq!(
        registry.plugin(&plugin).unwrap().state,
        PluginState::Started
    );

    registry.stop(&plugin).unwrap();
    assert_eq!(
        registry.plugin(&plugin).unwrap().state,
        PluginState::Stopped
    );
    registry.start(&plugin).unwrap();

    registry.fail(&plugin, "boom").unwrap();
    assert_eq!(
        registry.plugin(&plugin).unwrap().state,
        PluginState::Failed("boom".into())
    );
    assert!(matches!(
        registry.start(&plugin),
        Err(KernelError::InvalidTransition { .. })
    ));
}

#[test]
fn dependencies_are_resolved_from_manifests() {
    let registry = Registry::new();
    let consumer = id("consumer");
    registry
        .register(manifest("consumer", &[], &[("greeter", "^1")]))
        .unwrap();

    // No plugin claims `greeter` yet, so the consumer cannot even load.
    assert!(matches!(
        registry.load(&consumer),
        Err(KernelError::UnresolvedDependency { .. })
    ));

    let provider = id("greeter");
    registry
        .register(manifest("greeter", &[("greeter", "1.2.0")], &[]))
        .unwrap();
    registry.load(&provider).unwrap();
    registry
        .provide(
            &provider,
            "greeter",
            version("1.2.0"),
            Arc::new(Greeter {
                greeting: "hello".into(),
            }),
        )
        .unwrap();
    registry.load(&consumer).unwrap();
    assert!(matches!(
        registry.start(&consumer),
        Err(KernelError::DependencyNotStarted { .. })
    ));

    registry.start(&provider).unwrap();
    registry.start(&consumer).unwrap();

    assert!(matches!(
        registry.stop(&provider),
        Err(KernelError::PluginInUse { .. })
    ));
    registry.stop(&consumer).unwrap();
    registry.stop(&provider).unwrap();
}

#[test]
fn startup_order_is_providers_first_and_deterministic() {
    let registry = Registry::new();
    registry
        .register(manifest("storage", &[("storage", "1.0.0")], &[]))
        .unwrap();
    registry
        .register(manifest(
            "agent",
            &[("agent", "1.0.0")],
            &[("storage", "^1")],
        ))
        .unwrap();
    registry
        .register(manifest(
            "store-woo",
            &[("store", "1.0.0")],
            &[("storage", "^1"), ("agent", "^1")],
        ))
        .unwrap();

    let order: Vec<String> = registry
        .startup_order()
        .unwrap()
        .into_iter()
        .map(|plugin| plugin.to_string())
        .collect();
    assert_eq!(order, ["storage", "agent", "store-woo"]);

    let position = |name: &str| order.iter().position(|item| item == name).unwrap();
    assert!(position("storage") < position("agent"));
    assert!(position("agent") < position("store-woo"));
}

#[test]
fn startup_order_reports_cycles() {
    let registry = Registry::new();
    registry
        .register(manifest("a", &[("a", "1.0.0")], &[("b", "^1")]))
        .unwrap();
    registry
        .register(manifest("b", &[("b", "1.0.0")], &[("a", "^1")]))
        .unwrap();
    match registry.startup_order() {
        Err(KernelError::DependencyCycle { plugins }) => {
            assert!(plugins.contains(&"a".to_owned()));
            assert!(plugins.contains(&"b".to_owned()));
        }
        other => panic!("expected a cycle, got {other:?}"),
    }
}

#[test]
fn unregister_removes_services_and_refuses_dependents() {
    let registry = Registry::new();
    let provider = loaded_provider(&registry);
    registry
        .register(manifest("consumer", &[], &[("greeter", "^1")]))
        .unwrap();

    assert!(matches!(
        registry.unregister(&provider),
        Err(KernelError::PluginInUse { .. })
    ));

    registry.unregister(&id("consumer")).unwrap();
    registry.unregister(&provider).unwrap();
    assert!(registry.service("greeter").is_none());
    assert!(registry.plugin(&provider).is_none());
}

#[test]
fn manifests_parse_from_toml() {
    let text = r#"
id = "store-woo"
name = "WooCommerce store"
version = "0.1.0"
capabilities = ["log", "http:shop.example.com"]
[provides]
store = "1.0.0"
[requires]
storage = "^1"
"#;
    let manifest: Manifest = toml::from_str(text).unwrap();
    assert_eq!(manifest.id, id("store-woo"));
    assert_eq!(manifest.provides["store"], version("1.0.0"));
    assert_eq!(manifest.requires["storage"], req("^1"));
    assert!(
        manifest
            .capabilities
            .contains(&Capability::Http(vec!["shop.example.com".into()]))
    );

    let bad = r#"
id = "Bad Id"
name = "bad"
version = "0.1.0"
"#;
    assert!(toml::from_str::<Manifest>(bad).is_err());
}

// Manifests written before signatures and host_min existed keep parsing, and
// the new fields are simply absent.
#[test]
fn old_manifests_parse_without_the_new_fields() {
    let text = r#"
id = "agent"
name = "Agent loop"
version = "0.1.0"
capabilities = ["log", "kv"]

[requires]
storage = "^1"
"#;
    let manifest: Manifest = toml::from_str(text).unwrap();
    assert_eq!(manifest.signature, None);
    assert_eq!(manifest.host_min, None);

    // Round-tripping to TOML does not invent the optional fields.
    let encoded = toml::to_string(&manifest).unwrap();
    assert!(!encoded.contains("signature"), "{encoded}");
    assert!(!encoded.contains("host_min"), "{encoded}");
    assert_eq!(toml::from_str::<Manifest>(&encoded).unwrap(), manifest);
}

#[test]
fn signed_manifests_parse_and_carry_host_min() {
    let text = r#"
id = "store-woo"
name = "WooCommerce store"
version = "0.1.0"
host_min = "0.2.0"
capabilities = ["log"]

[signature]
algorithm = "ed25519"
public_key = "cHVibGljLWtleQ=="
signature = "c2lnbmF0dXJl"
"#;
    let manifest: Manifest = toml::from_str(text).unwrap();
    let signature = manifest.signature.clone().expect("signature parsed");
    assert_eq!(signature.algorithm, "ed25519");
    assert_eq!(signature.public_key, "cHVibGljLWtleQ==");
    assert_eq!(signature.signature, "c2lnbmF0dXJl");
    assert_eq!(manifest.host_min, Some(version("0.2.0")));
}

#[test]
fn host_min_is_checked_against_the_running_host() {
    let mut manifest = manifest("agent", &[], &[]);
    // No host_min: every host is new enough.
    assert_eq!(manifest.check_host(&version("0.0.1")), Ok(()));

    manifest.host_min = Some(version("0.2.0"));
    assert_eq!(manifest.check_host(&version("0.2.0")), Ok(()));
    assert_eq!(manifest.check_host(&version("1.0.0")), Ok(()));
    assert_eq!(
        manifest.check_host(&version("0.1.9")),
        Err(KernelError::HostTooOld {
            host: "0.1.9".into(),
            required: "0.2.0".into(),
        })
    );
}

#[test]
fn canonical_bytes_are_deterministic_and_exclude_the_signature() {
    let manifest = manifest("store-woo", &[("store", "1.0.0")], &[("storage", "^1")]);

    // Same manifest, same bytes; TOML field order does not matter.
    let text = r#"
id = "store-woo"
name = "store-woo"
version = "1.0.0"
capabilities = ["log", "http:shop.test"]

[requires]
storage = "^1"

[provides]
store = "1.0.0"
"#;
    let reordered: Manifest = toml::from_str(text).unwrap();
    assert_eq!(reordered.canonical_bytes(), manifest.canonical_bytes());

    // Exactly the documented JSON object, with sorted keys.
    let canonical = String::from_utf8(manifest.canonical_bytes()).unwrap();
    assert_eq!(
        canonical,
        r#"{"capabilities":["log","http:shop.test"],"host_min":null,"id":"store-woo","name":"store-woo","provides":{"store":"1.0.0"},"requires":{"storage":"^1"},"version":"1.0.0"}"#
    );

    // The signature is not covered: changing it leaves the bytes untouched.
    let mut signed = manifest.clone();
    signed.signature = Some(kernel::Signature {
        algorithm: "ed25519".into(),
        public_key: "a2V5".into(),
        signature: "c2ln".into(),
    });
    assert_eq!(signed.canonical_bytes(), manifest.canonical_bytes());

    // Everything else is covered.
    let mut tampered = manifest.clone();
    tampered.version = version("1.0.1");
    assert_ne!(tampered.canonical_bytes(), manifest.canonical_bytes());
    let mut tampered = manifest.clone();
    tampered.capabilities.insert(Capability::Kv);
    assert_ne!(tampered.canonical_bytes(), manifest.canonical_bytes());
    let mut tampered = manifest;
    tampered.host_min = Some(version("0.2.0"));
    assert_ne!(tampered.canonical_bytes(), signed.canonical_bytes());
}
