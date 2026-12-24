//! A sample plugin driven by a recording, capability-enforcing context.

use alloc::{
    collections::{BTreeMap, BTreeSet},
    format,
    string::{String, ToString},
    vec,
    vec::Vec,
};

use kernel::{Capability, Manifest, PluginId};

use crate::{
    Context, HttpMethod, HttpRequest, HttpResponse, LogLevel, Plugin, PluginError, Secret,
    SpawnRequest, SpawnResult, Tool, allows, unsupported,
};

/// A plugin that provides the service `greeter` and the tool `greet`.
struct GreeterPlugin {
    greeted: usize,
}

impl GreeterPlugin {
    fn new() -> Self {
        Self { greeted: 0 }
    }
}

impl Plugin for GreeterPlugin {
    fn manifest() -> Manifest {
        let mut provides = BTreeMap::new();
        provides.insert("greeter".to_string(), "0.1.0".parse().unwrap());
        let mut capabilities = BTreeSet::new();
        capabilities.insert(Capability::Log);
        capabilities.insert(Capability::Kv);
        Manifest {
            id: PluginId::new("greeter").unwrap(),
            name: "Greeter".to_string(),
            version: "0.1.0".parse().unwrap(),
            provides,
            requires: BTreeMap::new(),
            capabilities,
            signature: None,
            host_min: None,
            sidecar: None,
        }
    }

    fn tools(&self) -> &'static [Tool] {
        const TOOLS: &[Tool] = &[Tool::new("greet", "Say hello to a name.")];
        TOOLS
    }

    fn on_load(&mut self, ctx: &mut dyn Context) -> Result<(), PluginError> {
        ctx.log(LogLevel::Info, "greeter loaded")?;
        Ok(())
    }

    fn on_start(&mut self, ctx: &mut dyn Context) -> Result<(), PluginError> {
        ctx.kv_set("greeted", b"0")?;
        ctx.log(LogLevel::Info, "greeter started")?;
        Ok(())
    }

    fn on_stop(&mut self, ctx: &mut dyn Context) -> Result<(), PluginError> {
        ctx.log(LogLevel::Info, "greeter stopped")?;
        Ok(())
    }

    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        match tool {
            "greet" => {
                let name = core::str::from_utf8(input)
                    .map_err(|error| PluginError::invalid_input(tool, error.to_string()))?;
                self.greeted += 1;
                Ok([b"hello ".as_slice(), name.as_bytes()].concat())
            }
            other => Err(unsupported(other)),
        }
    }
}

/// A context that records every effect and enforces a capability set.
#[derive(Default)]
struct FakeContext {
    capabilities: Vec<Capability>,
    logs: Vec<(LogLevel, String)>,
    kv: BTreeMap<String, Vec<u8>>,
    http_calls: Vec<String>,
    secrets: BTreeMap<String, Vec<u8>>,
    spawns: Vec<String>,
    approvals: bool,
}

impl FakeContext {
    fn with(capabilities: Vec<Capability>) -> Self {
        Self {
            capabilities,
            approvals: true,
            ..Self::default()
        }
    }
}

impl Context for FakeContext {
    fn capabilities(&self) -> &[Capability] {
        &self.capabilities
    }

    fn log(&mut self, level: LogLevel, message: &str) -> Result<(), PluginError> {
        self.require(&Capability::Log)?;
        self.logs.push((level, message.to_string()));
        Ok(())
    }

    fn kv_get(&mut self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
        self.require(&Capability::Kv)?;
        Ok(self.kv.get(key).cloned())
    }

    fn kv_set(&mut self, key: &str, value: &[u8]) -> Result<(), PluginError> {
        self.require(&Capability::Kv)?;
        self.kv.insert(key.to_string(), value.to_vec());
        Ok(())
    }

    fn http(&mut self, request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
        let host = request
            .url
            .split_once("://")
            .and_then(|(_, rest)| rest.split('/').next())
            .ok_or_else(|| PluginError::Host {
                operation: "http",
                message: "URL has no host".to_string(),
            })?;
        self.require_http(host)?;
        self.http_calls.push(request.url.to_string());
        Ok(HttpResponse {
            status: 200,
            headers: Vec::new(),
            body: match request.method {
                HttpMethod::Get => b"ok".to_vec(),
                _ => request.body.to_vec(),
            },
        })
    }

    fn secret(&mut self, name: &str) -> Result<Secret, PluginError> {
        self.require(&Capability::Secrets)?;
        self.secrets
            .get(name)
            .cloned()
            .map(Secret::new)
            .ok_or_else(|| PluginError::Host {
                operation: "secret",
                message: "missing secret".to_string(),
            })
    }

    fn spawn(&mut self, request: SpawnRequest<'_>) -> Result<SpawnResult, PluginError> {
        self.require(&Capability::Process)?;
        if !self.approvals {
            return Err(PluginError::ApprovalDenied {
                action: request.program.to_string(),
            });
        }
        self.spawns.push(request.program.to_string());
        Ok(SpawnResult {
            status: 0,
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    }
}

fn lifecycle() -> (GreeterPlugin, FakeContext) {
    let mut plugin = GreeterPlugin::new();
    let mut context = FakeContext::with(vec![Capability::Log, Capability::Kv]);
    plugin.on_load(&mut context).unwrap();
    plugin.on_start(&mut context).unwrap();
    (plugin, context)
}

#[test]
fn sample_plugin_runs_a_full_lifecycle() {
    let (mut plugin, mut context) = lifecycle();
    let output = plugin.call("greet", b"world").unwrap();
    assert_eq!(output, b"hello world");
    plugin.on_stop(&mut context).unwrap();

    let logs: Vec<&str> = context.logs.iter().map(|(_, line)| line.as_str()).collect();
    assert_eq!(
        logs,
        ["greeter loaded", "greeter started", "greeter stopped"]
    );
    assert!(
        context
            .logs
            .iter()
            .all(|(level, _)| *level == LogLevel::Info)
    );
    assert_eq!(
        context.kv.get("greeted").map(Vec::as_slice),
        Some(&b"0"[..])
    );
    assert_eq!(plugin.greeted, 1);
}

#[test]
fn sample_plugin_manifest_matches_its_claims() {
    let manifest = GreeterPlugin::manifest();
    assert_eq!(manifest.id.as_str(), "greeter");
    assert_eq!(
        manifest.provides.get("greeter").map(ToString::to_string),
        Some("0.1.0".to_string())
    );
    assert!(manifest.capabilities.contains(&Capability::Log));
    assert!(manifest.capabilities.contains(&Capability::Kv));
    assert!(!manifest.capabilities.contains(&Capability::Secrets));

    let plugin = GreeterPlugin::new();
    let names: Vec<&str> = plugin.tools().iter().map(|tool| tool.name).collect();
    assert_eq!(names, ["greet"]);
}

#[test]
fn unknown_tool_maps_to_unsupported_tool() {
    let (mut plugin, _context) = lifecycle();
    let error = plugin.call("nope", b"").unwrap_err();
    assert_eq!(
        error,
        PluginError::UnsupportedTool {
            tool: "nope".to_string()
        }
    );
}

#[test]
fn invalid_utf8_input_maps_to_invalid_input() {
    let (mut plugin, _context) = lifecycle();
    let error = plugin.call("greet", &[0xff, 0xfe]).unwrap_err();
    assert!(matches!(
        error,
        PluginError::InvalidInput { ref tool, .. } if tool == "greet"
    ));
}

#[test]
fn missing_log_capability_is_refused_without_side_effects() {
    let mut plugin = GreeterPlugin::new();
    let mut context = FakeContext::with(vec![Capability::Kv]);
    let error = plugin.on_load(&mut context).unwrap_err();
    assert_eq!(
        error,
        PluginError::PermissionDenied {
            capability: "log".to_string()
        }
    );
    assert!(error.is_permission_denied());
    assert!(context.logs.is_empty());
}

#[test]
fn missing_kv_capability_is_refused_without_side_effects() {
    let mut plugin = GreeterPlugin::new();
    let mut context = FakeContext::with(vec![Capability::Log]);
    let error = plugin.on_start(&mut context).unwrap_err();
    assert_eq!(
        error,
        PluginError::PermissionDenied {
            capability: "kv".to_string()
        }
    );
    assert!(context.kv.is_empty());
    assert!(
        context.logs.is_empty(),
        "kv_set is the first thing on_start does, so nothing was logged"
    );
}

#[test]
fn require_returns_ok_for_granted_capabilities() {
    let context = FakeContext::with(vec![Capability::Log, Capability::Kv]);
    assert!(context.require(&Capability::Log).is_ok());
    assert!(context.require(&Capability::Kv).is_ok());
    assert!(context.granted(&Capability::Kv));
    let error = context.require(&Capability::Secrets).unwrap_err();
    assert_eq!(
        error,
        PluginError::PermissionDenied {
            capability: "secrets".to_string()
        }
    );
}

#[test]
fn require_http_checks_the_host_list() {
    let context = FakeContext::with(vec![Capability::Http(vec!["api.example.com".to_string()])]);
    assert!(context.require_http("api.example.com").is_ok());
    let error = context.require_http("evil.example.com").unwrap_err();
    assert_eq!(
        error,
        PluginError::PermissionDenied {
            capability: "http:evil.example.com".to_string()
        }
    );
}

#[test]
fn reading_is_free_inside_the_project_root() {
    // No fs capability at all: reading the project, including the kernel,
    // is still allowed because the root bounds it.
    let context = FakeContext::with(vec![]);
    let root = "/project";
    assert!(
        context
            .require_read("/project/crates/kernel/src/lib.rs", root)
            .is_ok()
    );
    assert!(context.require_read("/project/ROADMAP-fa.md", root).is_ok());
    assert!(context.require_read("/project", root).is_ok());
    // Outside the root (or climbing out of it) is refused.
    assert!(context.require_read("/etc/passwd", root).is_err());
    assert!(
        context
            .require_read("/project/../etc/passwd", root)
            .is_err()
    );
    // Reading is free, writing is not.
    assert!(
        context
            .require_fs("/project/crates/kernel/src/lib.rs")
            .is_err()
    );
}

#[test]
fn writing_needs_fs_over_the_path() {
    let context = FakeContext::with(vec![Capability::Fs(vec!["/project/workspace".to_string()])]);
    assert!(context.require_fs("/project/workspace/out.txt").is_ok());
    // Reading the kernel is allowed even though writing it is not.
    assert!(
        context
            .require_read("/project/crates/kernel/src/lib.rs", "/project")
            .is_ok()
    );
    let error = context
        .require_fs("/project/crates/kernel/src/lib.rs")
        .unwrap_err();
    assert!(error.is_permission_denied());
}

#[test]
fn require_fs_checks_the_root_list() {
    let context = FakeContext::with(vec![Capability::Fs(vec!["/data/workspace".to_string()])]);
    assert!(context.require_fs("/data/workspace/file.txt").is_ok());
    assert!(context.require_fs("/data/workspace/../escape").is_err());
    assert!(context.require_fs("/etc/passwd").is_err());
}

#[test]
fn http_is_only_allowed_to_granted_hosts() {
    let mut context =
        FakeContext::with(vec![Capability::Http(vec!["api.example.com".to_string()])]);
    context
        .http(HttpRequest::get("https://api.example.com/v1/products"))
        .unwrap();
    let error = context
        .http(HttpRequest::get("https://evil.example.com/steal"))
        .unwrap_err();
    assert!(error.is_permission_denied());
    assert_eq!(context.http_calls, ["https://api.example.com/v1/products"]);
}

#[test]
fn post_body_round_trips_through_http() {
    let mut context =
        FakeContext::with(vec![Capability::Http(vec!["api.example.com".to_string()])]);
    let response = context
        .http(HttpRequest::post("https://api.example.com/orders", b"{}"))
        .unwrap();
    assert!(response.is_success());
    assert_eq!(response.text().unwrap(), "{}");
}

#[test]
fn secrets_are_only_read_when_granted_and_stay_redacted() {
    let mut context = FakeContext::with(vec![Capability::Secrets]);
    context
        .secrets
        .insert("woo-key".to_string(), b"ck_live_123".to_vec());

    let secret = context.secret("woo-key").unwrap();
    assert_eq!(secret.expose(), b"ck_live_123");
    assert_eq!(secret.len(), 11);
    assert!(!secret.is_empty());
    assert_eq!(format!("{secret:?}"), "Secret(<redacted>)");

    let error = context.secret("missing").unwrap_err();
    assert!(matches!(
        error,
        PluginError::Host {
            operation: "secret",
            ..
        }
    ));

    let mut denied = FakeContext::default();
    assert!(denied.secret("woo-key").unwrap_err().is_permission_denied());
}

#[test]
fn spawn_needs_process_and_an_approval() {
    let mut context = FakeContext::with(vec![Capability::Process]);
    let result = context.spawn(SpawnRequest::new("git")).unwrap();
    assert!(result.is_success());
    assert_eq!(context.spawns, ["git"]);

    context.approvals = false;
    let error = context.spawn(SpawnRequest::new("rm")).unwrap_err();
    assert_eq!(
        error,
        PluginError::ApprovalDenied {
            action: "rm".to_string()
        }
    );
    assert_eq!(context.spawns, ["git"], "a denied spawn has no side effect");

    let mut denied = FakeContext::default();
    assert!(
        denied
            .spawn(SpawnRequest::new("git"))
            .unwrap_err()
            .is_permission_denied()
    );
}

#[test]
fn kernel_errors_map_into_plugin_errors() {
    let error = PluginError::from(kernel::KernelError::ServiceMissing {
        name: "store".to_string(),
    });
    assert_eq!(
        error,
        PluginError::Kernel {
            message: "service `store` is not provided".to_string()
        }
    );
    assert!(!error.is_permission_denied());
}

#[test]
fn capability_set_is_what_the_context_reports() {
    let grants = vec![Capability::Log, Capability::Kv];
    let context = FakeContext::with(grants.clone());
    assert_eq!(context.capabilities(), grants.as_slice());
    assert!(allows(&Capability::Log, &Capability::Log));
}
