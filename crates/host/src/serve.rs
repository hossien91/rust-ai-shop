//! # server
//!
//! The HTTP transport and plugin runtime around the updatable core.
//!
//! Routing, bearer auth, the approval/access gate, the plugin-admin API, the
//! OpenAI-compatible model routes and the editable UI all live in the core
//! (`raishop_core`, shipped as `core.wasm`); see `docs/CORE-ABI-fa.md`. This
//! module keeps what is native by design:
//!
//! - [`ToolBackend`], the plugin side the core reaches through `host_plugin`:
//!   [`WasmBridge`] wraps one loaded WASM plugin, [`PluginRouter`] routes
//!   across the whole plugin directory and implements the `plugin` admin
//!   service;
//! - [`CoreHandler`] and its two implementations: [`WasmCore`] runs the live
//!   `core.wasm` under the wasmtime engine, [`NativeCore`] runs the same core
//!   policy compiled natively against a [`crate::core_host::NativeCoreHost`];
//! - [`boot_core`], which activates a staged candidate, probes `/live`, and
//!   rolls back to `previous/` (or quarantines the broken core) on failure;
//! - [`Server`], a minimal HTTP/1.1 transport built on `std::net` (no async
//!   runtime, matching the rest of the project) that parses the request,
//!   hands it to the core and writes the response back.
//!
//! The routes themselves are owned by the core: `/live`, `/health`, `/tools`,
//! `/call`, `/access`, `/usage`, `/providers`, `/plugins*`, `/catalog`,
//! `/v1/models`, `/v1/chat/completions`, `/ui/*`, the `/` redirect and the
//! routes plugins register in their manifests. Bearer auth, the
//! `readonly`/`full`/`ask` write gate, the static UI and its CSP are all
//! enforced there; the transport only frames bytes.
//!
//! ## Secrets
//!
//! The loaded plugin reads its secrets (e.g. a WooCommerce consumer
//! key/secret) from environment variables through the host's built-in
//! secret source: `AISHOP_SECRET_<NAME>` (see
//! [`plugin_sdk::secrets::EnvSecrets`]).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::str;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kernel::Manifest;
use plugin_sdk::{Module, PluginInstance, PluginRuntime, RuntimeServices, Sandbox};
use serde_json::{Value, json};
use wasm_engine::{CoreEngine, CoreResponse};

use crate::plugin_config::PluginConfig;

/// The workspace directory beside the bridge data directory.
///
/// Desktop/server installs store data in `<root>/data`, so the workspace is
/// `<root>/workspace`; Android sets it explicitly to `filesDir/workspace`.
pub fn default_workspace_dir(data_dir: &Path) -> PathBuf {
    match data_dir.parent() {
        Some(parent) if !parent.as_os_str().is_empty() && parent != Path::new("/") => {
            parent.join("workspace")
        }
        _ => data_dir.join("workspace"),
    }
}

/// A backend that dispatches one tool call and reports the plugin's tools.
///
/// Implemented by [`WasmBridge`] (a loaded WASM plugin) and by test doubles.
pub trait ToolBackend: Send + Sync {
    /// Run `tool` with `input` (raw bytes, JSON when the tool declares a
    /// schema) and return its raw output bytes.
    fn call(&self, tool: &str, input: &[u8]) -> Result<Vec<u8>, String>;
    /// The tools the backend exposes, as JSON values (name, description,
    /// input schema).
    fn tools(&self) -> Vec<Value>;
    /// Whether `tool` mutates external state (the shop, a file, a model) and
    /// therefore goes through the bridge's two-step approval gate. Read-only
    /// by default; [`WasmBridge`] implements it from the manifest's
    /// `write_tools` list.
    fn is_write(&self, _tool: &str) -> bool {
        false
    }
    /// HTTP routes this backend registers. The host matches incoming
    /// requests against these before falling back to the built-in routes.
    fn routes(&self) -> Vec<plugin_sdk::Route> {
        Vec::new()
    }
    /// What the Providers page renders: the `role → plugin id` the operator
    /// has selected, plus every loaded plugin that offers each role.
    ///
    /// A backend with one plugin per role — every test double, and the
    /// desktop host before a second provider is installed — reports empty
    /// maps: there is nothing to choose between, and the page says so.
    fn providers(&self) -> Value {
        json!({ "selection": {}, "roles": {} })
    }
    /// Make `plugin_id` the provider for `role`, persisting the choice so it
    /// survives a restart, and return the new [`providers`](Self::providers)
    /// state.
    ///
    /// The default refuses: a backend that does not model competing
    /// providers has nothing to persist.
    fn select_provider(&self, _role: &str, _plugin_id: &str) -> Result<Value, String> {
        Err("this backend has no providers to select between".to_string())
    }
    /// Run `tool` on a named plugin instead of whichever one owns it.
    ///
    /// The Providers page edits a provider that is *not* the active one —
    /// configuring `model-openai` while `zenproxy` holds the `model` role —
    /// and routing by tool name alone would always edit the selected
    /// provider. The default ignores `plugin_id`: a backend with one plugin
    /// per tool has only one place to run it.
    fn call_from(&self, _plugin_id: &str, tool: &str, input: &[u8]) -> Result<Vec<u8>, String> {
        self.call(tool, input)
    }
    /// What the plugins page lists: every installed plugin, its status, the
    /// roles it provides and the tools it answers to.
    fn plugins(&self) -> Value {
        json!({ "plugins": [] })
    }

    /// Install or update a plugin bundle from the JSON request described by
    /// [`PluginRouter::install_plugin`]. Backends that cannot change their
    /// plugin set at runtime refuse instead of pretending.
    fn install_plugin(&self, _request: &Value) -> Result<Value, String> {
        Err("this backend cannot install plugins at runtime".to_string())
    }

    /// Remove an installed plugin by id.
    fn uninstall_plugin(&self, _id: &str) -> Result<Value, String> {
        Err("this backend cannot remove plugins at runtime".to_string())
    }

    /// Enable or disable an installed plugin by id.
    fn set_plugin_enabled(&self, _id: &str, _enabled: bool) -> Result<Value, String> {
        Err("this backend cannot toggle plugins at runtime".to_string())
    }

    /// Re-scan the plugin directory and reload every enabled plugin.
    fn reload_plugins(&self) -> Result<Value, String> {
        Err("this backend cannot reload plugins at runtime".to_string())
    }

    /// Undo the last `steps` plugin history entries, optionally only for one
    /// plugin id, then hot-reload the plugin set.
    fn rollback_plugins(&self, _plugin: Option<&str>, _steps: usize) -> Result<Value, String> {
        Err("this backend cannot roll back plugins at runtime".to_string())
    }
}

/// File under the data directory holding the operator's `role → plugin id`
/// provider choice, written by `PUT /providers` and read at startup.
const PROVIDERS_FILE: &str = "providers.json";

/// A [`ToolBackend`] backed by one loaded WASM plugin instance.
pub struct WasmBridge {
    /// The running instance, behind a shared handle: the service bridge
    /// publishes the same mutex under the plugin's roles so `call_service`
    /// and `POST /call` serialize onto one instance (the wasm engine needs `&mut`).
    instance: Arc<Mutex<Box<dyn PluginInstance>>>,
    /// The plugin id from `plugin.toml` — what `providers.json` names when
    /// the operator picks between two plugins that expose the same tool.
    plugin_id: String,
    /// The manifest's version, shown on the plugins page.
    version: String,
    /// Roles this plugin provides (the `provides` table in `plugin.toml`).
    roles: Vec<String>,
    /// The tool this bridge calls to list its tools (a plugin convention).
    tools_tool: String,
    /// Tools the manifest marks as mutating (`write_tools` in plugin.toml);
    /// these go through the approval gate.
    write_tools: Vec<String>,
    /// HTTP routes the plugin registers (from `plugin.toml`).
    routes: Vec<plugin_sdk::Route>,
    /// The settings form the plugin declares (`[[config]]` in `plugin.toml`).
    config: PluginConfig,
}

impl WasmBridge {
    /// Load a plugin from `plugin_dir` (a directory with `plugin.toml` and a
    /// `plugin.wasm`, or a cargo `target/wasm32-wasip1/release` artifact),
    /// installing the host built-ins under `data_dir`.
    ///
    /// The sandbox grants are exactly the capabilities the manifest declares
    /// (the operator installed and verified the plugin, so the manifest *is*
    /// the capability decision — the same rule the host's `call` command uses).
    pub fn load(plugin_dir: &Path, data_dir: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        Self::load_with_secrets(
            plugin_dir,
            data_dir,
            Arc::new(plugin_sdk::EnvSecrets::with_default_prefix()),
        )
    }

    /// [`load`] with an explicit secret source.
    ///
    /// The desktop host reads `AISHOP_SECRET_<NAME>` out of the environment;
    /// Android has no environment to read, so the shell passes a
    /// Keystore-backed source here. Without this override every secret
    /// lookup on a phone fails closed and a plugin such as `model-openai`
    /// can never see its API key.
    pub fn load_with_secrets(
        plugin_dir: &Path,
        data_dir: &Path,
        secrets: Arc<dyn plugin_sdk::Secrets>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Self::load_with_secrets_and_ui(plugin_dir, data_dir, &data_dir.join("ui"), secrets)
    }

    /// [`load`] with an explicit UI directory, so `serve --plugin ui --ui DIR`
    /// reads and swaps the same tree the static server serves.
    pub fn load_with_ui_dir(
        plugin_dir: &Path,
        data_dir: &Path,
        ui_dir: &Path,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Self::load_with_secrets_and_ui(
            plugin_dir,
            data_dir,
            ui_dir,
            Arc::new(plugin_sdk::EnvSecrets::with_default_prefix()),
        )
    }

    fn load_with_secrets_and_ui(
        plugin_dir: &Path,
        data_dir: &Path,
        ui_dir: &Path,
        secrets: Arc<dyn plugin_sdk::Secrets>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        // Built-in services (log, storage, secrets) under `data_dir`. Secrets
        // come from the environment (`AISHOP_SECRET_<NAME>`) so a real store's
        // consumer key/secret never live in the manifest or in code.
        let registry = kernel::Registry::new();
        let options = crate::builtin::InstallOptions {
            secrets,
            ..crate::builtin::InstallOptions::default()
        };
        let builtins = crate::builtin::install_with(&registry, data_dir, options)?;
        let storage = std::sync::Arc::clone(&builtins.storage);
        if let Some(plugins_dir) = plugin_dir.parent() {
            crate::builtin::migrate_legacy_sidecar(&storage, plugins_dir)?;
        }
        let workspace = default_workspace_dir(data_dir);
        let services: Arc<dyn RuntimeServices> = Arc::new(
            crate::runtime::BuiltinsServices::new(builtins)
                .with_ui_dir(ui_dir)
                .with_workspace_dir(workspace.clone())
                .with_executor_from_env(&workspace),
        );
        Self::load_with_services(plugin_dir, services)
    }

    /// [`load_with_secrets`] with the services object the instance runs
    /// under. `PluginRouter::load_all` builds ONE of these for every
    /// bundle: one builtins install (shared log/kv) and — the part the
    /// agent depends on — one service bridge, so `call_service` from one
    /// plugin reaches the others instead of an empty per-plugin bridge.
    pub fn load_with_services(
        plugin_dir: &Path,
        services: Arc<dyn RuntimeServices>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let manifest_text = std::fs::read_to_string(plugin_dir.join("plugin.toml"))?;
        let manifest: Manifest = toml::from_str(&manifest_text)?;
        if manifest.sidecar.is_some() {
            return Err(format!(
                "plugin `{}` uses the sidecar runtime; the server router only loads WASM plugins",
                manifest.id
            )
            .into());
        }
        // Bridge-level manifest field the kernel does not model: which tools
        // mutate the shop and need the two-step approval gate.
        let doc: toml::Value = toml::from_str(&manifest_text)?;
        let write_tools = doc
            .get("write_tools")
            .and_then(toml::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let routes = doc
            .get("routes")
            .and_then(toml::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let method = item.get("method")?.as_str()?;
                        let path = item.get("path")?.as_str()?;
                        let tool = item.get("tool")?.as_str()?;
                        Some(plugin_sdk::Route::new(
                            method.to_string(),
                            path.to_string(),
                            tool.to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        // The settings block is presentation metadata for the editable UI: a
        // malformed one must never stop the plugin itself from loading.
        // Unknown `kind`s and extra attributes already pass through unchanged.
        let config = PluginConfig::from_manifest_text(&manifest_text).unwrap_or_default();

        // The WASM module: the shipped `plugin.wasm`, or the cargo artifact.
        let artifact = format!("{}.wasm", manifest.id.as_str().replace('-', "_"));
        let candidates = [
            plugin_dir.join("plugin.wasm"),
            plugin_dir
                .join("target/wasm32-wasip1/release")
                .join(&artifact),
        ];
        let wasm_path = candidates
            .iter()
            .find(|path| path.is_file())
            .ok_or_else(|| {
                format!(
                    "plugin `{}` ships no plugin.wasm (looked in {} and its target dir)",
                    manifest.id,
                    plugin_dir.display()
                )
            })?;
        let bytes = std::fs::read(wasm_path)?;

        // Grants: exactly what the manifest declares.
        let mut sandbox = Sandbox::new(plugin_dir.display().to_string());
        for capability in &manifest.capabilities {
            sandbox = sandbox.with_capability(capability.clone());
        }

        let mut instance =
            crate::runtime::WasmRuntime.instantiate(Module::Wasm(bytes), sandbox, services)?;
        instance.load()?;
        instance.start()?;
        // The tool this plugin calls to list its tools: the first role it
        // provides, so `store-woo` (role `store`) → `store.tools.list` and
        // `zenproxy` (role `model`) → `model.tools.list`; the plugin id when
        // it provides no role.
        let tools_tool = manifest
            .provides
            .keys()
            .next()
            .map(|role| format!("{role}.tools.list"))
            .unwrap_or_else(|| format!("{}.tools.list", manifest.id.as_str()));
        Ok(Self {
            instance: Arc::new(Mutex::new(instance)),
            plugin_id: manifest.id.as_str().to_string(),
            version: manifest.version.to_string(),
            roles: manifest.provides.keys().cloned().collect(),
            tools_tool,
            write_tools,
            routes,
            config,
        })
    }

    /// Build a bridge from an already-constructed instance (for tests).
    pub fn from_instance(instance: Box<dyn PluginInstance>, tools_tool: impl Into<String>) -> Self {
        Self {
            instance: Arc::new(Mutex::new(instance)),
            plugin_id: String::new(),
            version: String::new(),
            roles: Vec::new(),
            tools_tool: tools_tool.into(),
            write_tools: Vec::new(),
            routes: Vec::new(),
            config: PluginConfig::default(),
        }
    }

    /// The plugin id this bridge serves.
    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    /// The manifest version this bridge loaded.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Roles the plugin provides, from the `provides` table.
    pub fn roles(&self) -> &[String] {
        &self.roles
    }

    /// The settings form this plugin declares in `plugin.toml`.
    pub fn config(&self) -> &PluginConfig {
        &self.config
    }

    /// A shared handle to the running instance — what the service bridge
    /// wraps in an [`InstanceToolService`] under this plugin's roles.
    fn instance_handle(&self) -> Arc<Mutex<Box<dyn PluginInstance>>> {
        Arc::clone(&self.instance)
    }

    /// Declare which plugin this bridge serves and what roles it provides
    /// (test helper; the loaded bridge reads them from `plugin.toml`).
    pub fn with_identity(
        mut self,
        plugin_id: impl Into<String>,
        roles: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.plugin_id = plugin_id.into();
        self.roles = roles.into_iter().map(Into::into).collect();
        self
    }

    /// Declare the mutating tools this bridge must gate (test helper; the
    /// loaded bridge reads them from `plugin.toml`).
    pub fn with_write_tools(mut self, tools: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.write_tools = tools.into_iter().map(Into::into).collect();
        self
    }

    /// Declare HTTP routes this bridge serves (test helper; the loaded
    /// bridge reads them from `plugin.toml`).
    pub fn with_routes(mut self, routes: impl IntoIterator<Item = plugin_sdk::Route>) -> Self {
        self.routes = routes.into_iter().collect();
        self
    }
}

impl ToolBackend for WasmBridge {
    fn call(&self, tool: &str, input: &[u8]) -> Result<Vec<u8>, String> {
        let mut instance = self.instance.lock().map_err(|e| e.to_string())?;
        instance.call(tool, input).map_err(|e| e.to_string())
    }

    fn tools(&self) -> Vec<Value> {
        // Ask the plugin for its own tool list through its `*.tools.list`
        // tool; an empty list when the plugin does not expose one.
        let mut instance = match self.instance.lock() {
            Ok(instance) => instance,
            Err(_) => return Vec::new(),
        };
        let Ok(output) = instance.call(&self.tools_tool, b"{}") else {
            return Vec::new();
        };
        let Ok(value) = serde_json::from_slice::<Value>(&output) else {
            return Vec::new();
        };
        value
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    fn is_write(&self, tool: &str) -> bool {
        self.write_tools.iter().any(|write| write == tool)
    }

    fn routes(&self) -> Vec<plugin_sdk::Route> {
        self.routes.clone()
    }

    fn plugins(&self) -> Value {
        if self.plugin_id.is_empty() {
            return json!({ "plugins": [] });
        }
        let tools: Vec<String> = self
            .tools()
            .iter()
            .filter_map(|tool| tool.get("name").and_then(Value::as_str).map(str::to_string))
            .collect();
        json!({
            "plugins": [{
                "id": self.plugin_id,
                "version": self.version,
                "enabled": true,
                "loaded": true,
                "status": "loaded",
                "roles": self.roles,
                "tools": tools,
                "config": self.config,
            }]
        })
    }
}

/// A [`plugin_sdk::ToolService`] over one loaded bridge's instance — what
/// the service bridge publishes under a role so a plugin's
/// `call_service("store", …)` lands on the same WASM instance (and the
/// same provider choice) as `POST /call`.
struct InstanceToolService {
    instance: Arc<Mutex<Box<dyn PluginInstance>>>,
}

impl plugin_sdk::ToolService for InstanceToolService {
    fn call(&self, tool: &str, input: &[u8]) -> Result<Vec<u8>, plugin_sdk::PluginError> {
        let mut instance = self
            .instance
            .lock()
            .map_err(|error| plugin_sdk::PluginError::Host {
                operation: "call_service",
                message: error.to_string(),
            })?;
        instance.call(tool, input)
    }
}

/// One bundle that failed to load, or whose manifest did not parse.
#[derive(Debug, Clone)]
struct PluginFailure {
    id: String,
    version: String,
    error: String,
    config: PluginConfig,
}

/// One installed plugin that `plugins.lock` marks as disabled.
#[derive(Debug, Clone)]
struct DisabledPlugin {
    id: String,
    version: String,
    config: PluginConfig,
}

/// The result of one scan of the plugins directory.
#[derive(Default)]
struct RouterState {
    bridges: Vec<Arc<WasmBridge>>,
    /// Tool name → the bridges that expose it, in load order. Several
    /// plugins may list the same tool — two providers both ship
    /// `model.chat` — so [`RouterCore::choose`] picks one.
    index: HashMap<String, Vec<usize>>,
    /// Every loaded plugin's tools, de-duplicated, for `GET /tools`.
    tools: Vec<Value>,
    /// Bundles that are installed but could not be loaded right now.
    failed: Vec<PluginFailure>,
    /// Bundles that are installed but switched off in `plugins.lock`.
    disabled: Vec<DisabledPlugin>,
}

/// Name the host publishes its own plugin-management tools under, so the
/// agent reaches them through `call_service("plugin", …)` exactly like any
/// other service.
const PLUGIN_ADMIN_SERVICE: &str = "plugin";

/// Shared mutable state behind a [`PluginRouter`].
///
/// The route is behind locks rather than plain fields because plugin
/// management arrives over an immutable `&dyn ToolBackend`: installing or
/// disabling a plugin swaps the loaded bridges while the HTTP server keeps
/// running. The host-side `plugin` service holds a `Weak<RouterCore>` so
/// the agent reaches the same operations without an ownership cycle.
struct RouterCore {
    state: std::sync::RwLock<RouterState>,
    /// `role → plugin id`: the operator's provider choice. A lock rather
    /// than a plain field because selecting one arrives over an immutable
    /// `&dyn ToolBackend`, and the next call must see it.
    providers: std::sync::RwLock<HashMap<String, String>>,
    /// Where [`PROVIDERS_FILE`] lives.
    data_dir: std::path::PathBuf,
    /// Where the installed plugin bundles live, or `None` for a router
    /// built from in-memory bridges in tests.
    plugins_dir: Option<std::path::PathBuf>,
    /// The services object every bundle runs under — its service bridge is
    /// where [`RouterCore::publish_services`] registers the roles.
    services: Arc<crate::runtime::BuiltinsServices>,
    /// Serializes install/uninstall/enable/disable/reload so two management
    /// requests cannot interleave their disk changes.
    admin_lock: Mutex<()>,
}

/// A [`ToolBackend`] that fans a tool call out to whichever loaded plugin
/// provides it.
///
/// One socket, several bundles: the Android shell ships the store plugin
/// *and* the model provider, and the bridge has to answer `store.*` from
/// `store-woo` while `model.chat` / `proxy.*` go to `zenproxy`. The routing
/// index is built at load time by asking each plugin for its own tool list —
/// the same `*.tools.list` convention [`WasmBridge::tools`] already uses —
/// so a plugin never has to declare its tools twice.
pub struct PluginRouter {
    core: Arc<RouterCore>,
}

impl PluginRouter {
    /// Load every plugin directory under `plugins_dir` (each holding
    /// `plugin.toml` plus a `plugin.wasm`) and build the routing index.
    ///
    /// A bundle that fails to load is skipped and reported in the second
    /// return value rather than failing the whole call: the bridge answers
    /// every tool that did load, so one broken bundle costs the app that
    /// plugin instead of taking the app down. With no usable bundle at all
    /// the router still comes up (zero bridges): `GET /plugins` names what
    /// failed and `POST /plugins/install` can repair the directory without
    /// restarting the app. Only an unusable data directory is an error.
    pub fn load_all(
        plugins_dir: &Path,
        data_dir: &Path,
        secrets: Arc<dyn plugin_sdk::Secrets>,
    ) -> Result<(Self, Vec<String>), Box<dyn std::error::Error>> {
        let ui_dir = data_dir.join("ui");
        Self::load_all_with_ui(plugins_dir, data_dir, &ui_dir, secrets)
    }

    /// [`load_all`] with an explicit UI directory (`filesDir/ui` on Android,
    /// which sits beside rather than under the bridge data directory).
    pub fn load_all_with_ui(
        plugins_dir: &Path,
        data_dir: &Path,
        ui_dir: &Path,
        secrets: Arc<dyn plugin_sdk::Secrets>,
    ) -> Result<(Self, Vec<String>), Box<dyn std::error::Error>> {
        let workspace_dir = default_workspace_dir(data_dir);
        Self::load_all_with_ui_and_workspace(
            plugins_dir,
            data_dir,
            ui_dir,
            &workspace_dir,
            secrets,
            None,
        )
    }

    /// [`load_all_with_ui`] with an explicit workspace root and optional
    /// export destination (Android passes `filesDir/workspace` and the
    /// MediaStore bridge; the desktop defaults to the sibling `workspace`
    /// directory and has no export sink until one is installed).
    pub fn load_all_with_ui_and_workspace(
        plugins_dir: &Path,
        data_dir: &Path,
        ui_dir: &Path,
        workspace_dir: &Path,
        secrets: Arc<dyn plugin_sdk::Secrets>,
        export_sink: Option<Arc<dyn crate::workspace::ExportSink>>,
    ) -> Result<(Self, Vec<String>), Box<dyn std::error::Error>> {
        Self::load_all_with_ui_and_executor(
            plugins_dir,
            data_dir,
            ui_dir,
            workspace_dir,
            secrets,
            export_sink,
            None,
        )
    }

    /// [`load_all_with_ui_and_workspace`] with an explicit execution manager.
    ///
    /// `None` builds one from the `AISHOP_EXEC_*` environment (see
    /// [`crate::runtime::BuiltinsServices::with_executor_from_env`]). Android
    /// passes a PRoot manager built from paths it knows, because it has no
    /// environment to configure.
    pub fn load_all_with_ui_and_executor(
        plugins_dir: &Path,
        data_dir: &Path,
        ui_dir: &Path,
        workspace_dir: &Path,
        secrets: Arc<dyn plugin_sdk::Secrets>,
        export_sink: Option<Arc<dyn crate::workspace::ExportSink>>,
        executor: Option<Arc<exec_mgr::ExecutionManager>>,
    ) -> Result<(Self, Vec<String>), Box<dyn std::error::Error>> {
        // ONE services object for every bundle: one builtins install
        // (shared log/kv) and — what `agent.run` on a phone needs — ONE
        // service bridge, so a plugin's `call_service` reaches the other
        // bundles. Per-bridge services would hand each plugin its own
        // empty bridge and the agent could never reach `model`/`store`.
        let registry = kernel::Registry::new();
        let builtins = crate::builtin::install_with(
            &registry,
            data_dir,
            crate::builtin::InstallOptions {
                secrets,
                ..crate::builtin::InstallOptions::default()
            },
        )?;
        let storage = std::sync::Arc::clone(&builtins.storage);
        crate::builtin::migrate_legacy_sidecar(&storage, plugins_dir)?;
        let mut services = crate::runtime::BuiltinsServices::new(builtins)
            .with_ui_dir(ui_dir)
            .with_workspace_dir(workspace_dir);
        services = match executor {
            Some(manager) => services.with_executor(manager),
            None => services.with_executor_from_env(workspace_dir),
        };
        if let Some(sink) = export_sink {
            services = services.with_export_sink(sink);
        }
        let shared = Arc::new(services);
        // A fresh app data directory starts with no `plugins/` at all; the
        // management routes must still be able to install the first bundle.
        std::fs::create_dir_all(plugins_dir)?;
        let (state, skipped) = build_router_state(plugins_dir, shared.clone(), data_dir);
        let core = Arc::new(RouterCore {
            state: std::sync::RwLock::new(state),
            providers: std::sync::RwLock::new(read_providers(data_dir)),
            data_dir: data_dir.to_path_buf(),
            plugins_dir: Some(plugins_dir.to_path_buf()),
            services: shared,
            admin_lock: Mutex::new(()),
        });
        // Publish the roles now that the winners are known: this is what
        // the agent's `tool_call` reaches through `call_service`.
        core.publish_services();
        core.publish_admin();
        Ok((Self { core }, skipped))
    }

    /// Build a router from bridges that are already loaded, indexing their
    /// tool lists exactly the way [`load_all`](Self::load_all) does.
    ///
    /// Tests use this to exercise routing and provider selection without a
    /// WASM module on disk; every other caller wants `load_all`.
    #[cfg(test)]
    fn from_bridges(
        bridges: Vec<WasmBridge>,
        data_dir: std::path::PathBuf,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        if bridges.is_empty() {
            return Err("no bridges to route through".into());
        }
        let listed_all: Vec<Vec<Value>> = bridges.iter().map(WasmBridge::tools).collect();
        let (index, tools) = index_tools(listed_all);
        let registry = kernel::Registry::new();
        let builtins = crate::builtin::install_with(
            &registry,
            &data_dir,
            crate::builtin::InstallOptions::default(),
        )?;
        let services = Arc::new(crate::runtime::BuiltinsServices::new(builtins));
        let state = RouterState {
            bridges: bridges.into_iter().map(Arc::new).collect(),
            index,
            tools,
            ..RouterState::default()
        };
        let core = Arc::new(RouterCore {
            state: std::sync::RwLock::new(state),
            providers: std::sync::RwLock::new(read_providers(&data_dir)),
            data_dir,
            plugins_dir: None,
            services,
            admin_lock: Mutex::new(()),
        });
        core.publish_services();
        core.publish_admin();
        Ok(Self { core })
    }
}

impl RouterCore {
    fn read_state(&self) -> std::sync::RwLockReadGuard<'_, RouterState> {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The bridge that owns `tool`.
    ///
    /// When exactly one plugin lists it there is nothing to decide. When
    /// several do — two providers both shipping `model.chat` — the
    /// operator's `providers.json` picks by role, and without a saved
    /// choice the last bridge in load order wins. Load order is the sorted
    /// plugin directory, so the default is arbitrary but identical on every
    /// restart instead of depending on the filesystem.
    fn choose(&self, tool: &str) -> Option<Arc<WasmBridge>> {
        let state = self.read_state();
        let candidates = state.index.get(tool)?;
        if candidates.len() == 1 {
            return candidates
                .first()
                .map(|&position| Arc::clone(&state.bridges[position]));
        }
        let providers = self
            .providers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for plugin_id in providers.values() {
            if let Some(&position) = candidates
                .iter()
                .find(|&&position| state.bridges[position].plugin_id() == plugin_id)
            {
                return Some(Arc::clone(&state.bridges[position]));
            }
        }
        candidates
            .last()
            .map(|&position| Arc::clone(&state.bridges[position]))
    }

    /// The bridge that currently owns `role`: the saved provider choice
    /// when it provides the role, otherwise the last one in load order —
    /// the same rule [`choose`](Self::choose) applies to a tool.
    fn role_winner(&self, state: &RouterState, role: &str) -> Option<usize> {
        let candidates: Vec<usize> = state
            .bridges
            .iter()
            .enumerate()
            .filter(|(_, bridge)| bridge.roles().iter().any(|item| item == role))
            .map(|(position, _)| position)
            .collect();
        match candidates.len() {
            0 => None,
            1 => Some(candidates[0]),
            _ => {
                let providers = self
                    .providers
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(plugin_id) = providers.get(role)
                    && let Some(position) = candidates
                        .iter()
                        .copied()
                        .find(|&position| state.bridges[position].plugin_id() == plugin_id)
                {
                    Some(position)
                } else {
                    candidates.last().copied()
                }
            }
        }
    }

    /// Publish `role`'s winner on the service bridge, so a plugin's
    /// `call_service("<role>", …)` reaches the same instance — and the
    /// same [`select_provider`](ToolBackend::select_provider) choice —
    /// as `POST /call`.
    fn publish_role(&self, role: &str) {
        // The native SQLite storage service is owned by the host and must
        // never be replaced by a plugin claiming the same role.
        if role == crate::runtime::STORAGE_SERVICE {
            return;
        }
        let bridge = {
            let state = self.read_state();
            self.role_winner(&state, role)
                .map(|position| Arc::clone(&state.bridges[position]))
        };
        let Some(bridge) = bridge else {
            return;
        };
        let service = Arc::new(InstanceToolService {
            instance: bridge.instance_handle(),
        });
        self.services.bridge().provide(role, service);
    }

    /// Every role the currently loaded bridges provide, de-duplicated.
    fn roles(state: &RouterState) -> Vec<String> {
        let mut roles: Vec<String> = Vec::new();
        for bridge in &state.bridges {
            for role in bridge.roles() {
                if !roles.iter().any(|seen| seen == role) {
                    roles.push(role.clone());
                }
            }
        }
        roles
    }

    /// Publish every role this router serves — once after load, and again
    /// whenever a plugin set or provider choice changes.
    fn publish_services(&self) {
        let roles = {
            let state = self.read_state();
            Self::roles(&state)
        };
        for role in roles {
            self.publish_role(&role);
        }
    }

    /// Publish the host's own management tools under [`PLUGIN_ADMIN_SERVICE`].
    fn publish_admin(self: &Arc<Self>) {
        let admin: Arc<dyn plugin_sdk::ToolService> = Arc::new(PluginAdminService {
            core: Arc::downgrade(self),
        });
        self.services.bridge().provide(PLUGIN_ADMIN_SERVICE, admin);
    }

    /// What `GET /plugins` reports: every installed plugin, whether it is
    /// loaded, disabled or failed, plus what the loaded ones provide.
    fn plugins_json(&self) -> Value {
        let state = self.read_state();
        let mut entries: Vec<(String, Value)> = Vec::new();
        for (position, bridge) in state.bridges.iter().enumerate() {
            if bridge.plugin_id().is_empty() {
                continue;
            }
            let mut tools: Vec<&str> = state
                .index
                .iter()
                .filter(|(_, positions)| positions.contains(&position))
                .map(|(name, _)| name.as_str())
                .collect();
            tools.sort_unstable();
            entries.push((
                bridge.plugin_id().to_string(),
                json!({
                    "id": bridge.plugin_id(),
                    "version": bridge.version(),
                    "enabled": true,
                    "loaded": true,
                    "status": "loaded",
                    "roles": bridge.roles(),
                    "tools": tools,
                    "config": bridge.config(),
                }),
            ));
        }
        for failure in &state.failed {
            entries.push((
                failure.id.clone(),
                json!({
                    "id": failure.id,
                    "version": failure.version,
                    "enabled": true,
                    "loaded": false,
                    "status": "failed",
                    "roles": [],
                    "tools": [],
                    "error": failure.error,
                    "config": failure.config,
                }),
            ));
        }
        for disabled in &state.disabled {
            entries.push((
                disabled.id.clone(),
                json!({
                    "id": disabled.id,
                    "version": disabled.version,
                    "enabled": false,
                    "loaded": false,
                    "status": "disabled",
                    "roles": [],
                    "tools": [],
                    "config": disabled.config,
                }),
            ));
        }
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        let plugins: Vec<Value> = entries.into_iter().map(|(_, entry)| entry).collect();
        json!({ "plugins": plugins })
    }

    fn plugins_dir(&self) -> Result<std::path::PathBuf, String> {
        self.plugins_dir.clone().ok_or_else(|| {
            "this backend was built without an on-disk plugins directory".to_string()
        })
    }

    /// Re-scan `plugins_dir`, swap the loaded bridges, and republish every
    /// service role. The caller must hold [`admin_lock`](Self::admin_lock).
    fn reload_locked(self: &Arc<Self>) -> Result<Value, String> {
        let Some(plugins_dir) = self.plugins_dir.clone() else {
            return Err("this backend was built without an on-disk plugins directory".to_string());
        };
        let (new_state, _skipped) =
            build_router_state(&plugins_dir, self.services.clone(), &self.data_dir);
        let old_roles = {
            let old = self.read_state();
            Self::roles(&old)
        };
        let new_roles = Self::roles(&new_state);
        *self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_state;
        for role in &old_roles {
            if role != crate::runtime::STORAGE_SERVICE && !new_roles.contains(role) {
                self.services.bridge().remove(role);
            }
        }
        for role in &new_roles {
            self.publish_role(role);
        }
        // A plugin may claim the `plugin` role itself; the host's own
        // management service must stay reachable regardless.
        self.publish_admin();
        Ok(self.plugins_json())
    }

    /// Install (or overwrite) a plugin bundle, then hot-load it.
    ///
    /// Sources: `archive_base64` (a `.zip`/`.tar.gz` with `plugin.toml` at
    /// its root or under one top-level directory), `url` (https only), or a
    /// local `dir` (desktop host). Exactly one source must be present;
    /// `overwrite` replaces an installed plugin of the same id and `sha256`
    /// verifies the archive bytes (or directory hash for `dir`).
    fn install_plugin(self: &Arc<Self>, request: &Value) -> Result<Value, String> {
        let plugins_dir = self.plugins_dir()?;
        let _guard = self
            .admin_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::fs::create_dir_all(&plugins_dir)
            .map_err(|error| format!("creating {}: {error}", plugins_dir.display()))?;

        let overwrite = request
            .get("overwrite")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut options = crate::installer::InstallOptions::new().overwrite(overwrite);
        options = options.keep_backup(overwrite).wasm_only(true);
        if let Some(hex) = request.get("sha256").and_then(Value::as_str) {
            options = options
                .verify(crate::installer::Sha256::parse_hex(hex).map_err(|e| e.to_string())?);
        }
        let archive = request.get("archive_base64").and_then(Value::as_str);
        let url = request.get("url").and_then(Value::as_str);
        let dir = request.get("dir").and_then(Value::as_str);
        let sources = [archive.is_some(), url.is_some(), dir.is_some()]
            .into_iter()
            .filter(|chosen| *chosen)
            .count();
        if sources != 1 {
            return Err(
                "install needs exactly one of `archive_base64`, `url` or `dir`".to_string(),
            );
        }
        let installed = if let Some(encoded) = archive {
            let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded)
                .map_err(|error| format!("invalid `archive_base64`: {error}"))?;
            if bytes.len() > MAX_PLUGIN_ARCHIVE_BYTES {
                return Err(format!(
                    "plugin archive is {} bytes, over the {MAX_PLUGIN_ARCHIVE_BYTES}-byte limit",
                    bytes.len()
                ));
            }
            crate::installer::install_from_archive_bytes(&bytes, &plugins_dir, &options)
        } else if let Some(url) = url {
            if !url.starts_with("https://") {
                return Err("`url` must use https://".to_string());
            }
            crate::installer::install_from_url(url, &plugins_dir, &options)
        } else {
            let dir = dir.unwrap_or_default();
            crate::installer::install_from_dir_with(Path::new(dir), &plugins_dir, &options)
        }
        .map_err(|error| error.to_string())?;

        // Keep the replaced version in the history backup directory so a
        // package rollback restores it instead of just removing the plugin.
        let history = crate::history::History::open(&plugins_dir).ok();
        let mut previous: Option<(semver::Version, std::path::PathBuf)> = None;
        if let Some(backup_path) = installed.backup.as_deref() {
            let previous_version = std::fs::read_to_string(backup_path.join(crate::MANIFEST_FILE))
                .ok()
                .and_then(|text| toml::from_str::<Manifest>(&text).ok())
                .map(|manifest| manifest.version)
                .unwrap_or_else(|| installed.version.clone());
            match history.as_ref() {
                Some(history) => {
                    match history.import_backup(&installed.id, &previous_version, backup_path) {
                        Ok(backup) => previous = Some((previous_version, backup)),
                        Err(_) => {
                            let _ = std::fs::remove_dir_all(backup_path);
                        }
                    }
                }
                None => {
                    let _ = std::fs::remove_dir_all(backup_path);
                }
            }
        }
        // Record the install/update in the same history file the CLI uses, so
        // a later rewrite through the bridge is visible to `rollback`.
        if let Some(history) = history {
            let mut entry = crate::history::Entry::new(
                crate::history::unix_now(),
                crate::history::Op::Install,
                installed.id.clone(),
            );
            if let Some((from_version, backup)) = previous {
                entry.op = crate::history::Op::Update;
                entry.from_version = Some(from_version);
                entry.backup = Some(backup);
            }
            entry.to_version = Some(installed.version.clone());
            let _ = history.record(entry);
        }

        let plugins = self.reload_locked()?;
        let plugin = find_plugin_entry(&plugins, installed.id.as_str());
        Ok(json!({
            "id": installed.id.as_str(),
            "version": installed.version.to_string(),
            "plugin": plugin,
            "plugins": plugins["plugins"],
        }))
    }

    /// Remove an installed plugin, keeping the CLI's backup-by-default
    /// history semantics, then hot-unload it.
    fn uninstall_plugin(self: &Arc<Self>, id: &str) -> Result<Value, String> {
        let plugins_dir = self.plugins_dir()?;
        let _guard = self
            .admin_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let plugin_id = kernel::PluginId::new(id.to_string()).map_err(|error| error.to_string())?;
        let history = crate::history::History::open(&plugins_dir).map_err(|e| e.to_string())?;
        // The version may only exist in the manifest (an install through the
        // installer does not write plugins.lock), so fall back to it.
        let version = match crate::ops::current_version(&plugins_dir, &plugin_id)
            .ok()
            .flatten()
        {
            Some(version) => Some(version),
            None => {
                let directory = plugins_dir.join(plugin_id.as_str());
                std::fs::read_to_string(directory.join(crate::MANIFEST_FILE))
                    .ok()
                    .and_then(|text| toml::from_str::<Manifest>(&text).ok())
                    .map(|manifest| manifest.version)
            }
        };
        let backup = match &version {
            Some(version) => Some(
                history
                    .backup(&plugin_id, version)
                    .map_err(|error| error.to_string())?,
            ),
            None => None,
        };
        let removed = match &backup {
            Some(backup) => history.resolve(backup),
            None => crate::installer::uninstall(&plugins_dir, &plugin_id)
                .map_err(|error| error.to_string())?,
        };
        if let Ok(mut state) = crate::ops::PluginStateFile::load(&plugins_dir) {
            state.forget(&plugin_id);
            let _ = state.save(&plugins_dir);
        }
        let mut entry = crate::history::Entry::new(
            crate::history::unix_now(),
            crate::history::Op::Uninstall,
            plugin_id.clone(),
        );
        entry.from_version = version;
        entry.backup = backup;
        history.record(entry).map_err(|error| error.to_string())?;
        let plugins = self.reload_locked()?;
        Ok(json!({
            "id": plugin_id.as_str(),
            "removed": removed.display().to_string(),
            "plugins": plugins["plugins"],
        }))
    }

    /// Switch a plugin off or on in `plugins.lock` and hot-(un)load it.
    fn set_plugin_enabled(self: &Arc<Self>, id: &str, enabled: bool) -> Result<Value, String> {
        let plugins_dir = self.plugins_dir()?;
        let _guard = self
            .admin_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let plugin_id = kernel::PluginId::new(id.to_string()).map_err(|error| error.to_string())?;
        let changed = crate::ops::set_enabled(&plugins_dir, &plugin_id, enabled)
            .map_err(|error| error.to_string())?;
        if changed {
            let version = crate::ops::current_version(&plugins_dir, &plugin_id)
                .ok()
                .flatten();
            let history = crate::history::History::open(&plugins_dir).map_err(|e| e.to_string())?;
            let mut entry = crate::history::Entry::new(
                crate::history::unix_now(),
                if enabled {
                    crate::history::Op::Enable
                } else {
                    crate::history::Op::Disable
                },
                plugin_id.clone(),
            );
            entry.from_version = version.clone();
            entry.to_version = version;
            history.record(entry).map_err(|error| error.to_string())?;
        }
        let plugins = self.reload_locked()?;
        let plugin = find_plugin_entry(&plugins, plugin_id.as_str());
        Ok(json!({
            "id": plugin_id.as_str(),
            "enabled": enabled,
            "changed": changed,
            "plugin": plugin,
            "plugins": plugins["plugins"],
        }))
    }

    /// Re-scan the plugins directory without any other change.
    fn reload_plugins(self: &Arc<Self>) -> Result<Value, String> {
        let _guard = self
            .admin_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.reload_locked()
    }

    fn rollback_plugins(
        self: &Arc<Self>,
        plugin: Option<&str>,
        steps: usize,
    ) -> Result<Value, String> {
        let plugins_dir = self.plugins_dir()?;
        let _guard = self
            .admin_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let done = match plugin {
            Some(id) => crate::history::rollback_plugin(&plugins_dir, id, steps),
            None => crate::history::rollback(&plugins_dir, steps),
        }
        .map_err(|error| error.to_string())?;
        let plugins = self.reload_locked()?;
        Ok(json!({
            "rolled_back": done,
            "plugins": plugins["plugins"],
        }))
    }

    /// Run one read-only tool or registered GET route for diagnostics.
    ///
    /// Writes are refused: `plugin.invoke` never mints or consumes a core
    /// approval token, so it must not be a back door around the two-step
    /// gate. A write is exercised through `POST /call`, `/plugins/*` or
    /// `/packages/*` with the user's approval.
    fn invoke_tool(&self, args: &Value) -> Result<Value, String> {
        let input = args.get("input").cloned().unwrap_or(Value::Null);
        if let Some(tool) = args
            .get("tool")
            .and_then(Value::as_str)
            .filter(|tool| !tool.is_empty())
        {
            if tool.starts_with("plugin.") {
                return Err(format!(
                    "`plugin.invoke` cannot call the management tool `{tool}`"
                ));
            }
            if crate::runtime::is_storage_tool(tool) {
                if crate::runtime::storage_tool_is_write(tool) {
                    return Err(format!(
                        "`{tool}` is a write tool; plugin.invoke is read-only"
                    ));
                }
                let input = if input.is_null() {
                    b"{}".to_vec()
                } else {
                    serde_json::to_vec(&input)
                        .map_err(|error| format!("encoding the invoke input: {error}"))?
                };
                let output =
                    crate::runtime::call_storage_tool(&self.services.storage(), tool, &input)
                        .map_err(|error| error.to_string())?;
                return Ok(json!({
                    "tool": tool,
                    "result": parse_invoked_output(&output),
                }));
            }
            let bridge = match args.get("plugin").and_then(Value::as_str) {
                Some(id) => {
                    let state = self.read_state();
                    state
                        .bridges
                        .iter()
                        .find(|bridge| bridge.plugin_id() == id)
                        .cloned()
                        .ok_or_else(|| format!("no loaded plugin `{id}`"))?
                }
                None => self
                    .choose(tool)
                    .ok_or_else(|| format!("no loaded plugin provides the tool `{tool}`"))?,
            };
            if bridge.is_write(tool) {
                return Err(format!(
                    "`{tool}` is a write tool; plugin.invoke is read-only"
                ));
            }
            let input = if input.is_null() {
                b"{}".to_vec()
            } else {
                serde_json::to_vec(&input)
                    .map_err(|error| format!("encoding the invoke input: {error}"))?
            };
            let output = bridge.call(tool, &input)?;
            return Ok(json!({
                "tool": tool,
                "plugin": bridge.plugin_id(),
                "result": parse_invoked_output(&output),
            }));
        }
        let Some(route_text) = args
            .get("route")
            .and_then(Value::as_str)
            .filter(|route| !route.is_empty())
        else {
            return Err("plugin.invoke needs a `tool` or `route` string".to_string());
        };
        let (method, raw_path) = match route_text.trim().split_once(char::is_whitespace) {
            Some((method, path)) => (method.trim().to_ascii_uppercase(), path.trim().to_string()),
            None => ("GET".to_string(), route_text.trim().to_string()),
        };
        let path = raw_path.split('?').next().unwrap_or("/");
        let mut input = if input.is_null() { json!({}) } else { input };
        if let Some((_, query)) = raw_path.split_once('?') {
            let Some(object) = input.as_object_mut() else {
                return Err("a route's `input` must be a JSON object".to_string());
            };
            for pair in query.split('&') {
                if let Some((key, value)) = pair.split_once('=') {
                    object.insert(key.to_string(), invoke_param_value(value));
                }
            }
        }
        let (bridge, tool) =
            {
                let state = self.read_state();
                let mut found = None;
                for bridge in &state.bridges {
                    if let Some(route) = bridge.routes().into_iter().find(|route| {
                        route.method.eq_ignore_ascii_case(&method) && route.path == path
                    }) {
                        found = Some((Arc::clone(bridge), route.tool));
                        break;
                    }
                }
                found.ok_or_else(|| format!("no registered route for `{method} {path}`"))?
            };
        if tool.starts_with("plugin.") || bridge.is_write(&tool) {
            return Err(format!(
                "route `{method} {path}` reaches the write tool `{tool}`; plugin.invoke is read-only"
            ));
        }
        let bytes = serde_json::to_vec(&input)
            .map_err(|error| format!("encoding the invoke input: {error}"))?;
        let output = bridge.call(&tool, &bytes)?;
        Ok(json!({
            "route": format!("{method} {path}"),
            "tool": tool,
            "plugin": bridge.plugin_id(),
            "result": parse_invoked_output(&output),
        }))
    }
}

/// Decode a tool's JSON answer, keeping non-JSON bytes visible as text.
fn parse_invoked_output(output: &[u8]) -> Value {
    serde_json::from_slice(output)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(output).to_string() }))
}

/// A query-string value for `plugin.invoke`: numbers and booleans typed the
/// same way the core's plugin routes type their query parameters.
fn invoke_param_value(raw: &str) -> Value {
    if let Ok(number) = raw.parse::<i64>() {
        return json!(number);
    }
    match raw {
        "true" => json!(true),
        "false" => json!(false),
        _ => json!(raw),
    }
}

/// The entry for `id` in a `plugins` listing, or `null` when it is absent.
fn find_plugin_entry(plugins: &Value, id: &str) -> Value {
    plugins
        .get("plugins")
        .and_then(Value::as_array)
        .and_then(|entries| {
            entries
                .iter()
                .find(|entry| entry.get("id").and_then(Value::as_str) == Some(id))
                .cloned()
        })
        .unwrap_or(Value::Null)
}

/// The size cap on a base64-encoded plugin archive sent through the bridge:
/// larger payloads are refused before any extraction work begins.
const MAX_PLUGIN_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;

/// Scan `plugins_dir` once: parse each manifest, honour `plugins.lock`'s
/// enabled flag, load every enabled bundle, and collect failures instead of
/// aborting the scan. Problems are also appended to the host's JSONL log,
/// which is what the app's logs screen reads.
fn build_router_state(
    plugins_dir: &Path,
    services: Arc<crate::runtime::BuiltinsServices>,
    data_dir: &Path,
) -> (RouterState, Vec<String>) {
    let mut state = RouterState::default();
    let mut skipped: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let log = crate::builtin::Log::new(data_dir.join("host.log.jsonl"));
    let lock = crate::ops::PluginStateFile::load(plugins_dir).unwrap_or_else(|error| {
        let _ = log.write(
            "warn",
            &format!("reading plugins.lock failed; treating every plugin as enabled: {error}"),
        );
        crate::ops::PluginStateFile::default()
    });

    let mut dirs: Vec<std::path::PathBuf> = match std::fs::read_dir(plugins_dir) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.is_dir() && path.join("plugin.toml").is_file())
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            let note = format!("reading {}: {error}", plugins_dir.display());
            skipped.push(note.clone());
            state.failed.push(PluginFailure {
                id: String::new(),
                version: String::new(),
                error: note,
                config: PluginConfig::default(),
            });
            Vec::new()
        }
    };
    // Sorted so the load order (and therefore which plugin wins a name
    // collision) does not depend on the filesystem.
    dirs.sort();

    let runtime_services: Arc<dyn RuntimeServices> = services;
    let mut listed_all: Vec<Vec<Value>> = Vec::with_capacity(dirs.len());
    for dir in dirs {
        let directory_name = dir
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("?")
            .to_string();
        let manifest_text = match std::fs::read_to_string(dir.join("plugin.toml")) {
            Ok(text) => text,
            Err(error) => {
                let message = format!("reading plugin.toml: {error}");
                skipped.push(format!("{}: {message}", dir.display()));
                state.failed.push(PluginFailure {
                    id: directory_name,
                    version: String::new(),
                    error: message,
                    config: PluginConfig::default(),
                });
                continue;
            }
        };
        let manifest: Manifest = match toml::from_str(&manifest_text) {
            Ok(manifest) => manifest,
            Err(error) => {
                let message = format!("plugin.toml: {error}");
                skipped.push(format!("{}: {message}", dir.display()));
                state.failed.push(PluginFailure {
                    id: directory_name,
                    version: String::new(),
                    error: message,
                    config: PluginConfig::default(),
                });
                continue;
            }
        };
        let id = manifest.id.as_str().to_string();
        let version = manifest.version.to_string();
        // Best-effort here too, matching `WasmBridge::load`: a broken form
        // schema leaves that plugin without a settings form, never unloaded.
        let config = PluginConfig::from_manifest_text(&manifest_text).unwrap_or_default();
        if manifest.sidecar.is_some() {
            let message =
                "sidecar plugins are not supported by the server router (WASM only)".to_string();
            skipped.push(format!("{}: {message}", dir.display()));
            state.failed.push(PluginFailure {
                id,
                version,
                error: message,
                config,
            });
            continue;
        }
        if !lock.enabled(&manifest.id) {
            state.disabled.push(DisabledPlugin {
                id,
                version,
                config,
            });
            continue;
        }
        match WasmBridge::load_with_services(&dir, runtime_services.clone()) {
            Ok(bridge) => {
                let listed = bridge.tools();
                if listed.is_empty() {
                    warnings.push(format!(
                        "{}: loaded but reported no tools; does it implement `*.tools.list`?",
                        dir.display()
                    ));
                }
                state.bridges.push(Arc::new(bridge));
                listed_all.push(listed);
            }
            Err(error) => {
                let message = error.to_string();
                skipped.push(format!("{}: {message}", dir.display()));
                state.failed.push(PluginFailure {
                    id,
                    version,
                    error: message,
                    config,
                });
            }
        }
    }
    if !skipped.is_empty() || !warnings.is_empty() {
        for note in &skipped {
            let _ = log.write("error", &format!("plugin not loaded: {note}"));
        }
        for note in &warnings {
            let _ = log.write("warn", &format!("plugin loaded without tools: {note}"));
        }
    }
    let (index, tools) = index_tools(listed_all);
    state.index = index;
    state.tools = tools;
    (state, skipped)
}

/// The host's plugin-management tools, published under [`PLUGIN_ADMIN_SERVICE`]
/// so the agent can list, install, remove and toggle plugins without a
/// restart — the same operations the HTTP bridge exposes.
struct PluginAdminService {
    core: std::sync::Weak<RouterCore>,
}

impl plugin_sdk::ToolService for PluginAdminService {
    fn call(&self, tool: &str, input: &[u8]) -> Result<Vec<u8>, plugin_sdk::PluginError> {
        let core = self
            .core
            .upgrade()
            .ok_or_else(|| plugin_sdk::PluginError::Host {
                operation: "call_service",
                message: "the plugin host is no longer running".to_string(),
            })?;
        let args: Value = if input.is_empty() {
            json!({})
        } else {
            serde_json::from_slice(input).unwrap_or(Value::Null)
        };
        let id = || -> Result<&str, String> {
            args.get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| "missing `id`".to_string())
        };
        let result = match tool {
            "plugin.tools.list" => Ok(json!({ "tools": plugin_admin_tool_definitions() })),
            "plugin.list" => Ok(core.plugins_json()),
            "plugin.install" => core.install_plugin(&args),
            "plugin.uninstall" => id().and_then(|id| core.uninstall_plugin(id)),
            "plugin.enable" => id().and_then(|id| core.set_plugin_enabled(id, true)),
            "plugin.disable" => id().and_then(|id| core.set_plugin_enabled(id, false)),
            "plugin.reload" => core.reload_plugins(),
            "plugin.rollback" => core.rollback_plugins(
                args.get("id").and_then(Value::as_str),
                args.get("steps").and_then(Value::as_u64).unwrap_or(1) as usize,
            ),
            "plugin.invoke" => core.invoke_tool(&args),
            other => Err(format!("unknown plugin management tool `{other}`")),
        };
        match result {
            Ok(value) => {
                serde_json::to_vec(&value).map_err(|error| plugin_sdk::PluginError::Internal {
                    message: format!("encoding `{tool}` result: {error}"),
                })
            }
            Err(message) => Err(plugin_sdk::PluginError::Host {
                operation: "call_service",
                message,
            }),
        }
    }
}

/// The tool catalog the agent's `tool_list` shows for the `plugin` service.
fn plugin_admin_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "plugin.list",
            "description": "List every installed plugin with its version, enabled flag, load status, roles and tools.",
            "input_schema": { "type": "object", "properties": {} },
        }),
        json!({
            "name": "plugin.install",
            "description": "Install or update a plugin bundle. Pass exactly one of `archive_base64` (zip or tar.gz containing plugin.toml and plugin.wasm), `url` (https), or a local `dir`; `overwrite` replaces an existing plugin and `sha256` verifies the bytes.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "archive_base64": { "type": "string" },
                    "url": { "type": "string" },
                    "dir": { "type": "string" },
                    "overwrite": { "type": "boolean" },
                    "sha256": { "type": "string" },
                },
            },
        }),
        json!({
            "name": "plugin.uninstall",
            "description": "Remove an installed plugin by id (kept in the host history backup).",
            "input_schema": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"],
            },
        }),
        json!({
            "name": "plugin.enable",
            "description": "Enable an installed plugin and hot-load it.",
            "input_schema": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"],
            },
        }),
        json!({
            "name": "plugin.disable",
            "description": "Disable an installed plugin and unload it without restarting.",
            "input_schema": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"],
            },
        }),
        json!({
            "name": "plugin.reload",
            "description": "Re-scan the plugins directory and reload every enabled plugin, picking up files changed on disk.",
            "input_schema": { "type": "object", "properties": {} },
        }),
        json!({
            "name": "plugin.rollback",
            "description": "Undo the last plugin history step (optionally for one `id`); the previous bundle is restored and reloaded.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "steps": { "type": "integer" },
                },
            },
        }),
        json!({
            "name": "plugin.invoke",
            "description": "Diagnostics: run a read-only plugin or native storage tool, or a registered GET route, and return its answer. Pass `tool` (plus optional `plugin` and `input`) or `route` such as `GET /logs?limit=5`. Writes and management tools are refused; approve those through POST /call or the admin routes.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "tool": { "type": "string" },
                    "plugin": { "type": "string" },
                    "route": { "type": "string" },
                    "input": { "type": "object" },
                },
            },
        }),
        json!({
            "name": "plugin.tools.list",
            "description": "List the plugin management tools.",
            "input_schema": { "type": "object", "properties": {} },
        }),
    ]
}

impl ToolBackend for PluginRouter {
    fn call(&self, tool: &str, input: &[u8]) -> Result<Vec<u8>, String> {
        if crate::runtime::is_storage_tool(tool) {
            return crate::runtime::call_storage_tool(&self.core.services.storage(), tool, input)
                .map_err(|error| error.to_string());
        }
        match self.core.choose(tool) {
            Some(bridge) => bridge.call(tool, input),
            None => Err(format!(
                "no loaded plugin provides the tool `{tool}` ({} plugin(s) loaded)",
                self.core.read_state().bridges.len()
            )),
        }
    }

    fn call_from(&self, plugin_id: &str, tool: &str, input: &[u8]) -> Result<Vec<u8>, String> {
        let bridge = {
            let state = self.core.read_state();
            state
                .bridges
                .iter()
                .find(|bridge| bridge.plugin_id() == plugin_id)
                .cloned()
        };
        let bridge = bridge.ok_or_else(|| format!("no loaded plugin `{plugin_id}`"))?;
        // A plugin that does not implement the tool answers with its own
        // "unsupported" error, which is how the Providers page tells a
        // configurable provider from one that has no settings.
        bridge.call(tool, input)
    }

    fn tools(&self) -> Vec<Value> {
        let mut tools: Vec<Value> = self
            .core
            .read_state()
            .tools
            .iter()
            .filter(|tool| {
                !tool
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(crate::runtime::is_storage_tool)
            })
            .cloned()
            .collect();
        tools.extend(crate::runtime::storage_tool_definitions());
        tools
    }

    fn is_write(&self, tool: &str) -> bool {
        if crate::runtime::is_storage_tool(tool) {
            return crate::runtime::storage_tool_is_write(tool);
        }
        self.core
            .choose(tool)
            .is_some_and(|bridge| bridge.is_write(tool))
    }

    fn routes(&self) -> Vec<plugin_sdk::Route> {
        self.core
            .read_state()
            .bridges
            .iter()
            .flat_map(|bridge| bridge.routes())
            .collect()
    }

    fn providers(&self) -> Value {
        let saved = self
            .core
            .providers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let selection: HashMap<&str, &str> = saved
            .iter()
            .map(|(role, plugin_id)| (role.as_str(), plugin_id.as_str()))
            .collect();

        // Every loaded plugin, grouped by the roles it provides: the choice
        // the Providers page offers for each role. A plugin that provides no
        // role (and one that failed to report an id) is not a candidate for
        // anything, so it never appears here.
        let mut roles: HashMap<&str, Vec<&str>> = HashMap::new();
        let state = self.core.read_state();
        for bridge in &state.bridges {
            if bridge.plugin_id().is_empty() {
                continue;
            }
            for role in bridge.roles() {
                roles
                    .entry(role.as_str())
                    .or_default()
                    .push(bridge.plugin_id());
            }
        }

        json!({ "selection": selection, "roles": roles })
    }

    fn select_provider(&self, role: &str, plugin_id: &str) -> Result<Value, String> {
        // The plugin must be loaded *and* actually provide the role —
        // otherwise the choice would look saved and then silently do nothing
        // on the next chat turn.
        let loaded = {
            let state = self.core.read_state();
            state.bridges.iter().any(|bridge| {
                bridge.plugin_id() == plugin_id && bridge.roles().iter().any(|item| item == role)
            })
        };
        if !loaded {
            return Err(format!(
                "no loaded plugin `{plugin_id}` provides the role `{role}`"
            ));
        }

        let mut providers = self
            .core
            .providers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        providers.insert(role.to_string(), plugin_id.to_string());

        let path = self.core.data_dir.join(PROVIDERS_FILE);
        let text = serde_json::to_string_pretty(&*providers)
            .map_err(|error| format!("encoding {PROVIDERS_FILE}: {error}"))?;
        std::fs::write(&path, text)
            .map_err(|error| format!("writing {}: {error}", path.display()))?;
        drop(providers);

        // The bridge must follow the choice: the role's new winner takes
        // over the service so `call_service` agrees with `POST /call`.
        self.core.publish_role(role);

        Ok(self.providers())
    }

    fn plugins(&self) -> Value {
        self.core.plugins_json()
    }

    fn install_plugin(&self, request: &Value) -> Result<Value, String> {
        self.core.install_plugin(request)
    }

    fn uninstall_plugin(&self, id: &str) -> Result<Value, String> {
        self.core.uninstall_plugin(id)
    }

    fn set_plugin_enabled(&self, id: &str, enabled: bool) -> Result<Value, String> {
        self.core.set_plugin_enabled(id, enabled)
    }

    fn reload_plugins(&self) -> Result<Value, String> {
        self.core.reload_plugins()
    }

    fn rollback_plugins(&self, plugin: Option<&str>, steps: usize) -> Result<Value, String> {
        self.core.rollback_plugins(plugin, steps)
    }
}

/// The saved `role → plugin id` selection, or empty when the file is absent
/// or unreadable.
///
/// A file that cannot be read is treated as "no choice yet": the router then
/// falls back to a stable default rather than refusing to start, and the
/// operator's next selection simply overwrites it.
fn read_providers(data_dir: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(data_dir.join(PROVIDERS_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<HashMap<String, String>>(&text).ok())
        .unwrap_or_default()
}

/// Build the name → candidate index and the de-duplicated tool catalog from
/// each bridge's tool list, in load order.
///
/// A name maps to *every* bridge that lists it, not just the first: two
/// providers both shipping `model.chat` is the normal case once a second
/// provider is installed, and [`PluginRouter::choose`] needs both candidates
/// to pick between them.
fn index_tools(listed_all: Vec<Vec<Value>>) -> (HashMap<String, Vec<usize>>, Vec<Value>) {
    let mut index: HashMap<String, Vec<usize>> = HashMap::new();
    let mut tools: Vec<Value> = Vec::new();
    for (position, listed) in listed_all.into_iter().enumerate() {
        for tool in listed {
            let Some(name) = tool.get("name").and_then(Value::as_str) else {
                continue;
            };
            index.entry(name.to_string()).or_default().push(position);
            if !tools
                .iter()
                .any(|seen| seen.get("name").and_then(Value::as_str) == Some(name))
            {
                tools.push(tool);
            }
        }
    }
    (index, tools)
}

/// Mint a random bearer token for the loopback bridge.
///
/// 32 bytes from the OS CSPRNG, rendered as 64 lowercase hex characters.
/// The Android host mints the token in Rust so the JNI shell never has to
/// invent its own crypto.
pub fn generate_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|error| format!("generating bridge token: {error}"))?;
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut token, "{byte:02x}");
    }
    Ok(token)
}

/// Request policy behind the HTTP transport.
///
/// [`WasmCore`] runs the live `core.wasm`; [`NativeCore`] runs the same core
/// policy compiled natively (tests and hosts without a WASM core). Everything
/// the transport needs to know about a request is the [`CoreResponse`] it
/// returns.
pub trait CoreHandler: Send + Sync {
    /// Route one parsed HTTP request and return the response to write.
    fn handle(
        &self,
        method: &str,
        path: &str,
        headers: &[(String, String)],
        body: &[u8],
    ) -> CoreResponse;
}

/// A [`CoreHandler`] running the updatable core (`core.wasm`) under wasmtime.
///
/// The engine needs `&mut self` for every call and the core keeps a single
/// request arena, so the mutex serialises requests. An engine failure becomes
/// a `503` with a JSON error instead of dropping the connection.
pub struct WasmCore {
    engine: Mutex<CoreEngine>,
}

impl WasmCore {
    /// Wrap an initialised core engine.
    pub fn new(engine: CoreEngine) -> Self {
        Self {
            engine: Mutex::new(engine),
        }
    }
}

impl CoreHandler for WasmCore {
    fn handle(
        &self,
        method: &str,
        path: &str,
        headers: &[(String, String)],
        body: &[u8],
    ) -> CoreResponse {
        let mut engine = self
            .engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let result = if is_conversation_request(method, path, body) {
            // One agent turn makes several upstream model requests, so the
            // engine's ordinary deadline would interrupt it between steps.
            engine.handle_with_timeout(method, path, headers, body, CORE_CONVERSATION_TIMEOUT)
        } else {
            engine.handle(method, path, headers, body)
        };
        match result {
            Ok(response) => response,
            Err(error) => {
                eprintln!("rust-ai-shop: core request {method} {path} failed: {error}");
                json_response(
                    503,
                    &json!({ "error": format!("core request failed: {error}") }),
                )
            }
        }
    }
}

/// A [`CoreHandler`] running the core policy natively (`raishop_core`).
///
/// Production always boots the WASM core ([`WasmCore`]); this exists so the
/// transport, the native [`crate::core_host::NativeCoreHost`] and the whole
/// route surface can be tested (and used on a development host) without a
/// compiled `core.wasm`. It is the exact same policy code that is compiled
/// into the module.
pub struct NativeCore {
    core: raishop_core::Core,
}

impl NativeCore {
    /// Build the native core over `host` with `config`.
    pub fn new(host: crate::core_host::NativeCoreHost, config: raishop_core::CoreConfig) -> Self {
        Self {
            core: raishop_core::Core::new(config, Box::new(host)),
        }
    }

    /// The current write-gate policy.
    pub fn access_mode(&self) -> raishop_core::approvals::AccessMode {
        self.core.access_mode()
    }
}

impl CoreHandler for NativeCore {
    fn handle(
        &self,
        method: &str,
        path: &str,
        headers: &[(String, String)],
        body: &[u8],
    ) -> CoreResponse {
        let response = self.core.handle(method, path, headers, body);
        CoreResponse {
            status: response.status,
            headers: response.headers,
            body: response.body,
        }
    }
}

/// Fuel budget for the boot `/live` probe: small enough that a looping core
/// fails fast instead of stalling startup.
const CORE_PROBE_FUEL: u64 = 50_000_000;
/// Wall-clock timeout for the boot `/live` probe.
const CORE_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Wall-clock timeout for one chat/agent conversation request. An agent turn
/// runs up to `max_steps` model requests plus its tool calls inside a single
/// HTTP request; the ordinary `CoreEngine` timeout is meant for one route, not
/// for that whole loop. Each upstream request already has its own 30-second
/// timeout, so eight slow steps plus tool work still fit under five minutes.
const CORE_CONVERSATION_TIMEOUT: Duration = Duration::from_secs(300);

/// Whether `method path body` is a chat or agent conversation that may span
/// several upstream calls and therefore needs [`CORE_CONVERSATION_TIMEOUT`].
fn is_conversation_request(method: &str, path: &str, body: &[u8]) -> bool {
    if !method.eq_ignore_ascii_case("POST") {
        return false;
    }
    let route = path.split('?').next().unwrap_or(path);
    if route == "/v1/chat/completions" {
        return true;
    }
    if route != "/call" {
        return false;
    }
    let Ok(request) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    request.get("tool").and_then(Value::as_str) == Some("agent.run")
}

/// Boot the live core from `roots.core` and return a handler for it.
///
/// 1. A verified `candidate/` staged by an earlier install is activated first
///    (`current/` becomes `previous/`), so an update takes effect on restart.
/// 2. The active `current/core.wasm` is loaded, initialised and probed with
///    `GET /live` under [`CORE_PROBE_FUEL`] and [`CORE_PROBE_TIMEOUT`].
/// 3. If the probe fails, `previous/` is restored and probed once; without a
///    valid previous slot the broken `current/` is quarantined under
///    `failed/` and never booted.
///
/// The error string always names the core so the Android shell can tell a
/// missing core from a missing plugin.
pub fn boot_core(
    backend: Arc<dyn ToolBackend>,
    roots: crate::core_host::CoreRoots,
    token: &str,
    platform: &str,
    catalog_url: &str,
) -> Result<Arc<dyn CoreHandler>, String> {
    let candidate = roots.core.join(crate::core_store::CANDIDATE);
    if crate::core_store::validate_slot(&candidate, crate::HOST_VERSION).is_ok() {
        match crate::core_store::activate_candidate(&roots.core) {
            Ok(_) => log_core_event(&roots, "activated_candidate", None),
            Err(error) => {
                eprintln!("rust-ai-shop: activating the staged core failed: {error}");
                log_core_event(&roots, "activate_failed", Some(&error.to_string()));
            }
        }
    }

    let host = crate::core_host::NativeCoreHost::new(
        Arc::clone(&backend),
        roots.clone(),
        platform,
        crate::HOST_VERSION,
        catalog_url,
    );
    let config = raishop_core::CoreConfig {
        token: token.to_string(),
        platform: platform.to_string(),
        host_version: crate::HOST_VERSION.to_string(),
        catalog_url: catalog_url.to_string(),
    };
    let config = serde_json::to_vec(&config)
        .map_err(|error| format!("encoding the core config: {error}"))?;

    match probe_and_build(&roots, &host, &config) {
        Ok(core) => Ok(Arc::new(core)),
        Err(reason) => {
            eprintln!("rust-ai-shop: core failed its live probe: {reason}");
            log_core_event(&roots, "boot_failed", Some(&reason));
            match crate::core_store::promote_previous_after_failure(&roots.core, &reason) {
                Ok(_) => {
                    log_core_event(&roots, "rolled_back", Some(&reason));
                    match probe_and_build(&roots, &host, &config) {
                        Ok(core) => Ok(Arc::new(core)),
                        Err(second) => {
                            let _ = crate::core_store::quarantine_current(&roots.core, &second);
                            log_core_event(&roots, "rollback_failed", Some(&second));
                            Err(format!("booting core: {second}"))
                        }
                    }
                }
                Err(error) => {
                    let _ = crate::core_store::quarantine_current(&roots.core, &reason);
                    log_core_event(&roots, "quarantined", Some(&reason));
                    Err(format!(
                        "booting core: {reason} (no previous core to restore: {error})"
                    ))
                }
            }
        }
    }
}

/// Load, initialise and `/live`-probe `current/core.wasm`, then build the
/// production handler around a fresh engine with the default budgets.
fn probe_and_build(
    roots: &crate::core_host::CoreRoots,
    host: &crate::core_host::NativeCoreHost,
    config: &[u8],
) -> Result<WasmCore, String> {
    let (_manifest, wasm) = crate::core_store::live_module(&roots.core)
        .map_err(|error| format!("core is not installed or is invalid: {error}"))?;

    let mut probe = CoreEngine::with_limits(
        &wasm,
        Arc::new(host.clone()),
        CORE_PROBE_FUEL,
        CORE_PROBE_TIMEOUT,
    )
    .map_err(|error| format!("loading core.wasm: {error}"))?;
    probe
        .init(config)
        .map_err(|error| format!("initialising the core: {error}"))?;
    let live = probe
        .handle("GET", "/live", &[], b"")
        .map_err(|error| format!("running the core /live probe: {error}"))?;
    let ok = live.status == 200
        && serde_json::from_slice::<Value>(&live.body)
            .ok()
            .and_then(|value| {
                value
                    .get("status")
                    .and_then(Value::as_str)
                    .map(|status| status == "ok")
            })
            .unwrap_or(false);
    if !ok {
        return Err(format!(
            "core /live probe answered HTTP {} with body `{}`",
            live.status,
            String::from_utf8_lossy(&live.body)
        ));
    }

    let mut engine = CoreEngine::new(&wasm, Arc::new(host.clone()))
        .map_err(|error| format!("loading core.wasm: {error}"))?;
    engine
        .init(config)
        .map_err(|error| format!("initialising the core: {error}"))?;
    Ok(WasmCore::new(engine))
}

/// Append a boot/rollback event to `host.log.jsonl`; failures are ignored.
fn log_core_event(roots: &crate::core_host::CoreRoots, event: &str, reason: Option<&str>) {
    let mut entry = json!({
        "ts_ms": SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as u64)
            .unwrap_or(0),
        "level": if reason.is_some() { "warn" } else { "info" },
        "source": "core_boot",
        "event": event,
    });
    if let Some(reason) = reason
        && let Some(object) = entry.as_object_mut()
    {
        object.insert("reason".to_string(), json!(reason));
    }
    crate::core_store::append_host_log(&roots.logs, &entry.to_string());
}

/// A minimal HTTP/1.1 server that hands every request to a [`CoreHandler`].
pub struct Server {
    core: Arc<dyn CoreHandler>,
}

impl Server {
    /// A server that delegates every request to `core`; routing, auth and the
    /// approval gate are the core's job.
    pub fn new(core: Arc<dyn CoreHandler>) -> Self {
        Self { core }
    }

    /// Bind `addr` (e.g. `127.0.0.1:8080`) and serve until the process ends.
    /// One thread per connection; the core serialises requests itself, which
    /// is fine for a single-shop bridge.
    pub fn run(&self, addr: &str) -> std::io::Result<()> {
        let listener = TcpListener::bind(addr)?;
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let core = Arc::clone(&self.core);
                    std::thread::spawn(move || {
                        if let Err(error) = serve_connection(&stream, core.as_ref()) {
                            eprintln!("server: connection failed: {error}");
                        }
                    });
                }
                Err(error) => eprintln!("server: accept failed: {error}"),
            }
        }
        Ok(())
    }
}

/// Largest request body the transport will buffer: a 64 MiB plugin archive
/// in base64 plus its JSON envelope fits comfortably.
const MAX_REQUEST_BODY: usize = 128 * 1024 * 1024;

/// Handle one connection: parse the HTTP request, hand it to the core and
/// write the response the core produced.
fn serve_connection(stream: &TcpStream, core: &dyn CoreHandler) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);

    // Request line: METHOD PATH VERSION
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let raw_path = parts.next().unwrap_or("/").to_string();

    // Headers until the blank line.
    let mut headers: Vec<(String, String)> = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }

    // Body, when a Content-Length is declared.
    let content_length = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    if content_length > MAX_REQUEST_BODY {
        let response = json_response(413, &json!({ "error": "request body too large" }));
        write_response(stream, &method, &response)?;
        return Ok(());
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body)?;
    }

    let response = core.handle(&method, &raw_path, &headers, &body);
    write_response(stream, &method, &response)
}

/// Write one framed response back to `stream`.
fn write_response(
    stream: &TcpStream,
    method: &str,
    response: &CoreResponse,
) -> std::io::Result<()> {
    let bytes = http_response_bytes(method, response);
    let mut stream = stream.try_clone()?;
    stream.write_all(&bytes)?;
    stream.flush()
}

/// Serialise one core response as an HTTP/1.1 message.
///
/// Route headers from the core are written in order, skipping any
/// `Content-Length`/`Connection` the core might have added (the transport owns
/// framing) and refusing header names/values that could inject a new line.
/// `Content-Type: application/json` is added when the core did not provide
/// one; the declared length is the body length; `HEAD` responses carry the
/// headers but no body.
fn http_response_bytes(method: &str, response: &CoreResponse) -> Vec<u8> {
    if !(100..=599).contains(&response.status) {
        return http_response_bytes(
            method,
            &json_response(503, &json!({ "error": "core returned an invalid status" })),
        );
    }
    let mut out = format!(
        "HTTP/1.1 {} {}\r\n",
        response.status,
        reason_phrase(response.status)
    )
    .into_bytes();
    let mut has_content_type = false;
    for (name, value) in &response.headers {
        let name = name.trim();
        if name.is_empty()
            || name
                .bytes()
                .any(|byte| byte == b'\r' || byte == b'\n' || byte == b':' || byte == b' ')
            || value.bytes().any(|byte| byte == b'\r' || byte == b'\n')
        {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if lower == "content-length" || lower == "connection" {
            continue;
        }
        if lower == "content-type" {
            has_content_type = true;
        }
        out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    if !has_content_type {
        out.extend_from_slice(b"Content-Type: application/json\r\n");
    }
    out.extend_from_slice(
        format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            response.body.len()
        )
        .as_bytes(),
    );
    if method != "HEAD" {
        out.extend_from_slice(&response.body);
    }
    out
}

fn json_response(status: u16, value: &Value) -> CoreResponse {
    CoreResponse {
        status,
        headers: vec![("content-type".to_string(), "application/json".to_string())],
        body: serde_json::to_vec(value).unwrap_or_default(),
    }
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "OK",
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicU64, Ordering};

    use raishop_core::approvals::AccessMode;
    use raishop_core::host::{CoreHost, HostResult};
    use raishop_core::{AbiResponse, Core, CoreConfig};

    use crate::core_host::{CoreRoots, NativeCoreHost};

    use super::*;

    #[test]
    fn agent_and_chat_requests_get_the_conversation_timeout() {
        assert!(is_conversation_request(
            "POST",
            "/call",
            br#"{"tool":"agent.run","input":{"task":"hi"}}"#
        ));
        assert!(is_conversation_request(
            "POST",
            "/call?trace=1",
            br#"{"tool":"agent.run","input":{"task":"hi"}}"#
        ));
        assert!(is_conversation_request(
            "POST",
            "/v1/chat/completions",
            b"{}"
        ));
    }

    #[test]
    fn ordinary_requests_keep_the_engine_default_timeout() {
        assert!(!is_conversation_request("GET", "/live", b""));
        assert!(!is_conversation_request("POST", "/call", b"{}"));
        assert!(!is_conversation_request(
            "POST",
            "/call",
            br#"{"tool":"fs.list","input":{"path":"."}}"#
        ));
        assert!(!is_conversation_request("POST", "/v1/models", b"{}"));
        assert!(!is_conversation_request("GET", "/v1/chat/completions", b""));
    }

    /// Wraps the real native host and replaces only the clock, so approval
    /// expiry can be tested by moving time instead of sleeping.
    struct TestHost {
        inner: NativeCoreHost,
        now_ms: Arc<AtomicU64>,
    }

    impl CoreHost for TestHost {
        fn log(&self, level: i32, message: &str) {
            self.inner.log(level, message);
        }

        fn http(&self, request: &[u8]) -> HostResult<Vec<u8>> {
            self.inner.http(request)
        }

        fn fs(&self, request: &[u8]) -> HostResult<Vec<u8>> {
            self.inner.fs(request)
        }

        fn clock(&self, _request: &[u8]) -> HostResult<Vec<u8>> {
            let now = self.now_ms.load(Ordering::Relaxed);
            Ok(
                serde_json::to_vec(&json!({ "now_ms": now, "monotonic_ms": now }))
                    .unwrap_or_default(),
            )
        }

        fn ui(&self, request: &[u8]) -> HostResult<Vec<u8>> {
            self.inner.ui(request)
        }

        fn plugin(&self, request: &[u8]) -> HostResult<Vec<u8>> {
            self.inner.plugin(request)
        }

        fn info(&self, request: &[u8]) -> HostResult<Vec<u8>> {
            self.inner.info(request)
        }

        fn core_control(&self, request: &[u8]) -> HostResult<Vec<u8>> {
            self.inner.core_control(request)
        }
    }

    fn harness_over(
        backend: Arc<dyn ToolBackend>,
        roots: CoreRoots,
        token: &str,
        platform: &str,
        now_ms: Arc<AtomicU64>,
    ) -> Core {
        let host = NativeCoreHost::new(
            backend,
            roots,
            platform,
            crate::HOST_VERSION,
            crate::bootstrap::DEFAULT_CATALOG_URL,
        );
        let host = TestHost {
            inner: host,
            now_ms,
        };
        let config = CoreConfig {
            token: token.to_string(),
            platform: platform.to_string(),
            host_version: crate::HOST_VERSION.to_string(),
            catalog_url: crate::bootstrap::DEFAULT_CATALOG_URL.to_string(),
        };
        Core::new(config, Box::new(host))
    }

    /// One native core over a temporary directory layout with a movable clock.
    struct Harness {
        core: Core,
        roots: CoreRoots,
        now_ms: Arc<AtomicU64>,
        _temp: tempfile::TempDir,
    }

    impl Harness {
        fn new(backend: Arc<dyn ToolBackend>) -> Self {
            Self::with_platform(backend, "", "desktop")
        }

        fn with_token(backend: Arc<dyn ToolBackend>, token: &str) -> Self {
            Self::with_platform(backend, token, "desktop")
        }

        fn with_platform(backend: Arc<dyn ToolBackend>, token: &str, platform: &str) -> Self {
            let temp = tempfile::tempdir().expect("tempdir");
            let base = temp.path();
            let roots = CoreRoots::new(
                base.join("core"),
                base.join("data"),
                base.join("plugins"),
                base.join("ui"),
            );
            let now_ms = Arc::new(AtomicU64::new(1_700_000_000_000));
            let core = harness_over(backend, roots.clone(), token, platform, Arc::clone(&now_ms));
            Self {
                core,
                roots,
                now_ms,
                _temp: temp,
            }
        }

        fn advance_ms(&self, delta: u64) {
            self.now_ms.fetch_add(delta, Ordering::Relaxed);
        }

        fn request(&self, method: &str, path: &str, body: &[u8]) -> AbiResponse {
            self.core.handle(method, path, &[], body)
        }

        fn request_with(
            &self,
            method: &str,
            path: &str,
            headers: &[(String, String)],
            body: &[u8],
        ) -> AbiResponse {
            self.core.handle(method, path, headers, body)
        }

        fn json(&self, method: &str, path: &str, body: &[u8]) -> (u16, Value) {
            let response = self.request(method, path, body);
            let value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
            (response.status, value)
        }

        /// Call a gated route as the UI does: confirm the minted token by
        /// resending the same request with `approval` added. A route that
        /// does not ask for approval returns its first answer unchanged.
        fn json_approved(&self, method: &str, path: &str, body: &[u8]) -> (u16, Value) {
            let (status, first) = self.json(method, path, body);
            if first.get("requires_approval").and_then(Value::as_bool) != Some(true) {
                return (status, first);
            }
            let approval = first["approval"]
                .as_str()
                .expect("an approval token")
                .to_string();
            let mut request: Value = if body.iter().all(u8::is_ascii_whitespace) {
                json!({})
            } else {
                serde_json::from_slice(body).unwrap_or_else(|_| json!({}))
            };
            if let Some(object) = request.as_object_mut() {
                object.insert("approval".to_string(), json!(approval));
            } else {
                request = json!({ "approval": approval });
            }
            let body = serde_json::to_vec(&request).expect("encode approval request");
            self.json(method, path, &body)
        }

        fn bearer(&self, token: &str) -> Vec<(String, String)> {
            vec![("authorization".to_string(), format!("Bearer {token}"))]
        }
    }

    fn header<'a>(response: &'a AbiResponse, name: &str) -> Option<&'a str> {
        response
            .headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// A test backend that records calls and returns canned output.
    struct MockBackend {
        calls: Mutex<Vec<(String, Vec<u8>)>>,
        tools: Vec<Value>,
    }

    impl MockBackend {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                tools: vec![
                    json!({ "name": "store.products.list" }),
                    json!({ "name": "store.products.create" }),
                ],
            }
        }
    }

    impl ToolBackend for MockBackend {
        fn call(&self, tool: &str, input: &[u8]) -> Result<Vec<u8>, String> {
            self.calls
                .lock()
                .unwrap()
                .push((tool.to_string(), input.to_vec()));
            match tool {
                "store.tools.list" | "model.tools.list" => {
                    Ok(serde_json::to_vec(&json!({ "tools": self.tools })).unwrap())
                }
                "store.products.list" => {
                    Ok(serde_json::to_vec(&json!([{"id":1,"name":"Hat"}])).unwrap())
                }
                "store.products.create" => {
                    Ok(serde_json::to_vec(&json!({"id": 99, "created": true})).unwrap())
                }
                "proxy.health" => Ok(serde_json::to_vec(&json!({
                    "ok": true,
                    "upstream": "https://opencode.ai/inference/openai/v1",
                    "models": 10,
                    "source": "live",
                }))
                .unwrap()),
                "proxy.models" => Ok(serde_json::to_vec(&json!({
                    "models": ["big-pickle", "iceman-free"],
                    "source": "live",
                }))
                .unwrap()),
                "model.usage" => Ok(serde_json::to_vec(&json!({
                    "prompt_tokens": 120,
                    "completion_tokens": 45,
                    "cached_tokens": 30,
                    "total_tokens": 165,
                    "requests": 7,
                    "last_prompt_tokens": 120,
                }))
                .unwrap()),
                "model.chat" => {
                    let request: Value = serde_json::from_slice(input).unwrap_or_default();
                    let model = request
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or("big-pickle");
                    Ok(serde_json::to_vec(&json!({
                        "content": "Hello!",
                        "tool_calls": null,
                        "usage": { "prompt_tokens": 3, "completion_tokens": 5, "total_tokens": 8 },
                        "model": model,
                    }))
                    .unwrap())
                }
                other => Err(format!("unknown tool {other}")),
            }
        }

        fn tools(&self) -> Vec<Value> {
            self.tools.clone()
        }

        fn is_write(&self, tool: &str) -> bool {
            tool == "store.products.create"
        }
    }

    #[test]
    fn health_needs_no_body() {
        let h = Harness::new(Arc::new(MockBackend::new()));
        let response = h.request("GET", "/health", b"");
        assert_eq!(response.status, 200);
        let value: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(value["ok"], true);
        assert_eq!(value["upstream"], "https://opencode.ai/inference/openai/v1");
    }

    #[test]
    fn generated_tokens_are_random_hex() {
        let first = generate_token().unwrap();
        let second = generate_token().unwrap();
        assert_eq!(first.len(), 64);
        assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(first, second);
    }

    #[test]
    fn static_ui_serves_files_and_blocks_traversal() {
        let h = Harness::new(Arc::new(MockBackend::new()));
        let ui_dir = h.roots.ui.clone();
        fs::create_dir_all(&ui_dir).unwrap();
        fs::write(
            ui_dir.join("index.html"),
            "<!doctype html><script type=\"module\" src=\"/ui/app.js\"></script>",
        )
        .unwrap();
        fs::write(ui_dir.join("app.js"), "export const ok = true;").unwrap();
        let secret = h.roots.data.parent().unwrap().join("secret.txt");
        fs::write(&secret, "do not serve").unwrap();

        let response = h.request("GET", "/", b"");
        assert_eq!(response.status, 302);
        assert_eq!(header(&response, "location"), Some("/ui/index.html"));

        let response = h.request("GET", "/ui/index.html", b"");
        assert_eq!(response.status, 200);
        assert_eq!(
            header(&response, "content-type"),
            Some("text/html; charset=utf-8")
        );
        let csp = header(&response, "content-security-policy").unwrap();
        assert_eq!(csp, raishop_core::UI_CSP);
        assert!(csp.contains("connect-src 'self' http://127.0.0.1:8080"));
        assert!(!csp.contains("unsafe-inline"));
        let body = String::from_utf8(response.body).unwrap();
        assert!(body.contains("<!doctype html>"));

        let js = h.request("GET", "/ui/app.js", b"");
        assert_eq!(js.status, 200);
        assert_eq!(
            header(&js, "content-type"),
            Some("text/javascript; charset=utf-8")
        );

        let head = h.request("HEAD", "/ui/index.html", b"");
        assert_eq!(head.status, 200);
        assert!(head.body.is_empty());

        for path in [
            "/ui/../secret.txt",
            "/ui/%2e%2e/secret.txt",
            "/ui/%2e%2e%2fsecret.txt",
            "/ui/..%5csecret.txt",
            "/ui//index.html",
        ] {
            let response = h.request("GET", path, b"");
            assert_eq!(response.status, 400, "{path}");
            assert!(
                !String::from_utf8_lossy(&response.body).contains("do not serve"),
                "{path}"
            );
        }

        let missing = h.request("GET", "/ui/missing.js", b"");
        assert_eq!(missing.status, 404);

        let wrong_method = h.request("POST", "/ui/index.html", b"");
        assert_eq!(wrong_method.status, 405);

        fs::remove_dir_all(&ui_dir).unwrap();
        let unconfigured = h.request("GET", "/ui/index.html", b"");
        assert_eq!(unconfigured.status, 404);
    }

    #[cfg(unix)]
    #[test]
    fn static_ui_refuses_symlinks_that_escape_the_root() {
        let h = Harness::new(Arc::new(MockBackend::new()));
        let ui_dir = h.roots.ui.clone();
        fs::create_dir_all(&ui_dir).unwrap();
        let secret = h.roots.data.parent().unwrap().join("secret.txt");
        fs::write(&secret, "do not serve").unwrap();
        std::os::unix::fs::symlink(&secret, ui_dir.join("leak.txt")).unwrap();
        let response = h.request("GET", "/ui/leak.txt", b"");
        assert_eq!(response.status, 404);
        assert!(!String::from_utf8_lossy(&response.body).contains("do not serve"));
    }

    #[test]
    fn static_ui_serves_the_current_store_layout() {
        let h = Harness::new(Arc::new(MockBackend::new()));
        let ui_dir = h.roots.ui.clone();
        let current = ui_dir.join("current");
        fs::create_dir_all(&current).unwrap();
        fs::write(
            current.join("index.html"),
            "<!doctype html><title>current ui</title>",
        )
        .unwrap();
        fs::write(ui_dir.join("version"), "2\n").unwrap();

        let response = h.request("GET", "/ui/index.html", b"");
        assert_eq!(response.status, 200);
        let body = String::from_utf8(response.body).unwrap();
        assert!(body.contains("<title>current ui</title>"));

        // Store metadata outside `current/` is never served as a UI file.
        for path in [
            "/ui/version",
            "/ui/candidate/index.html",
            "/ui/previous/index.html",
        ] {
            let response = h.request("GET", path, b"");
            assert_eq!(response.status, 404, "{path}");
        }
    }

    fn connection_response(ui_dir: Option<&Path>, token: Option<&str>, request: &str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let roots = CoreRoots::new(
            temp.path().join("core"),
            temp.path().join("data"),
            temp.path().join("plugins"),
            ui_dir
                .map(Path::to_path_buf)
                .unwrap_or_else(|| temp.path().join("ui")),
        );
        let host = NativeCoreHost::new(
            Arc::new(MockBackend::new()),
            roots,
            "desktop",
            crate::HOST_VERSION,
            crate::bootstrap::DEFAULT_CATALOG_URL,
        );
        let config = CoreConfig {
            token: token.unwrap_or_default().to_string(),
            platform: "desktop".to_string(),
            host_version: crate::HOST_VERSION.to_string(),
            catalog_url: crate::bootstrap::DEFAULT_CATALOG_URL.to_string(),
        };
        let core = NativeCore::new(host, config);
        let worker = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            serve_connection(&stream, &core).unwrap();
            drop(temp);
        });
        let mut client = TcpStream::connect(addr).unwrap();
        client.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        worker.join().unwrap();
        response
    }

    #[test]
    fn static_ui_does_not_require_bearer_but_apis_do() {
        let temp = tempfile::tempdir().unwrap();
        let ui_dir = temp.path().join("ui");
        fs::create_dir_all(&ui_dir).unwrap();
        fs::write(
            ui_dir.join("index.html"),
            "<!doctype html><title>ui</title>",
        )
        .unwrap();

        let request =
            "GET /ui/index.html HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nConnection: close\r\n\r\n";
        let response = connection_response(Some(&ui_dir), Some("secret"), request);
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(response.contains("<title>ui</title>"));

        let redirect = connection_response(
            Some(&ui_dir),
            Some("secret"),
            "GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        );
        assert!(redirect.starts_with("HTTP/1.1 302 Found\r\n"));

        let api = connection_response(
            Some(&ui_dir),
            Some("secret"),
            "GET /plugins HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        );
        assert!(api.starts_with("HTTP/1.1 401 Unauthorized\r\n"), "{api}");
    }

    #[test]
    fn ui_debug_routes_are_authenticated_and_track_status_and_reload() {
        let temp = tempfile::tempdir().unwrap();
        let ui_dir = temp.path().join("ui");
        let current = ui_dir.join("current");
        fs::create_dir_all(&current).unwrap();
        fs::write(current.join("index.html"), "<!doctype html>").unwrap();
        fs::write(current.join("app.js"), "export {};").unwrap();
        fs::write(current.join("theme.json"), r#"{"version":"1.2.3"}"#).unwrap();

        let get_status = "GET /ui/status HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer secret\r\nConnection: close\r\n\r\n";
        let post_reload = "POST /ui/reload HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

        let unauthorized = connection_response(
            Some(&ui_dir),
            Some("secret"),
            "GET /ui/status HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        );
        assert!(
            unauthorized.starts_with("HTTP/1.1 401 Unauthorized\r\n"),
            "{unauthorized}"
        );
        let unauthorized_reload = connection_response(
            Some(&ui_dir),
            Some("secret"),
            "POST /ui/reload HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        assert!(
            unauthorized_reload.starts_with("HTTP/1.1 401 Unauthorized\r\n"),
            "{unauthorized_reload}"
        );

        let status = connection_response(Some(&ui_dir), Some("secret"), get_status);
        assert!(status.starts_with("HTTP/1.1 200 OK\r\n"), "{status}");
        assert!(status.contains("\"state\":\"ready\""), "{status}");
        assert!(status.contains("\"version\":0"), "{status}");
        assert!(status.contains("\"reload\":0"), "{status}");
        assert!(status.contains("\"index.html\""), "{status}");
        assert!(status.contains("\"app.js\""), "{status}");

        let reload = connection_response(Some(&ui_dir), Some("secret"), post_reload);
        assert!(reload.starts_with("HTTP/1.1 200 OK\r\n"), "{reload}");
        assert!(reload.contains("\"ok\":true"), "{reload}");
        assert!(reload.contains("\"reload\":1"), "{reload}");

        let status_after = connection_response(Some(&ui_dir), Some("secret"), get_status);
        assert!(status_after.contains("\"reload\":1"), "{status_after}");
    }

    #[test]
    fn catalog_route_rejects_non_https_urls_without_network() {
        let h = Harness::new(Arc::new(MockBackend::new()));
        let (status, value) = h.json(
            "GET",
            "/catalog?url=http%3A%2F%2Fexample.test%2Fcatalog-v2.json",
            b"",
        );
        assert_eq!(status, 400);
        assert!(value["error"].as_str().unwrap().contains("https://"));
    }

    #[test]
    fn health_falls_back_to_liveness_without_a_health_tool() {
        // A backend that only knows store tools: /health finds no
        // `proxy.health`, so it answers the plain liveness probe.
        struct StoreOnlyBackend;
        impl ToolBackend for StoreOnlyBackend {
            fn call(&self, tool: &str, _input: &[u8]) -> Result<Vec<u8>, String> {
                if tool == "store.tools.list" {
                    Ok(serde_json::to_vec(&json!({ "tools": [] })).unwrap())
                } else {
                    Err(format!("unknown tool {tool}"))
                }
            }
            fn tools(&self) -> Vec<Value> {
                Vec::new()
            }
        }
        let h = Harness::new(Arc::new(StoreOnlyBackend));
        let (status, value) = h.json("GET", "/health", b"");
        assert_eq!(status, 200);
        assert_eq!(value["status"], "ok");
    }

    #[test]
    fn live_never_calls_a_plugin() {
        // The startup probe has a short read timeout: /live must answer from
        // the host alone, even when the backend's health tool would block on
        // a real upstream round-trip.
        struct SlowHealthBackend;
        impl ToolBackend for SlowHealthBackend {
            fn call(&self, tool: &str, _input: &[u8]) -> Result<Vec<u8>, String> {
                Err(format!("{tool} would block on the network"))
            }
            fn tools(&self) -> Vec<Value> {
                Vec::new()
            }
        }
        let h = Harness::new(Arc::new(SlowHealthBackend));
        let (status, value) = h.json("GET", "/live", b"");
        assert_eq!(status, 200);
        assert_eq!(value["status"], "ok");
    }

    #[test]
    fn models_route_returns_openai_list() {
        let h = Harness::new(Arc::new(MockBackend::new()));
        let (status, value) = h.json("GET", "/v1/models", b"");
        assert_eq!(status, 200);
        assert_eq!(value["object"], "list");
        assert_eq!(value["data"][0]["id"], "big-pickle");
        assert_eq!(value["data"][0]["object"], "model");
        assert_eq!(value["data"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn chat_route_returns_openai_completion() {
        let h = Harness::new(Arc::new(MockBackend::new()));
        let body = br#"{"model":"big-pickle","messages":[{"role":"user","content":"hi"}]}"#;
        let (status, value) = h.json("POST", "/v1/chat/completions", body);
        assert_eq!(status, 200);
        assert_eq!(value["object"], "chat.completion");
        assert_eq!(value["choices"][0]["message"]["content"], "Hello!");
        assert_eq!(value["choices"][0]["message"]["role"], "assistant");
        assert_eq!(value["model"], "big-pickle");
        assert_eq!(value["usage"]["total_tokens"], 8);
    }

    #[test]
    fn chat_route_without_messages_is_bad_request() {
        let h = Harness::new(Arc::new(MockBackend::new()));
        let (status, value) = h.json("POST", "/v1/chat/completions", br#"{"model":"big-pickle"}"#);
        assert_eq!(status, 400);
        assert!(value["error"].is_string());
    }

    #[test]
    fn tools_lists_backend_tools() {
        let h = Harness::new(Arc::new(MockBackend::new()));
        let (status, value) = h.json("GET", "/tools", b"");
        assert_eq!(status, 200);
        assert_eq!(value["tools"][0]["name"], "store.products.list");
    }

    #[test]
    fn call_dispatches_and_wraps_result() {
        let backend = Arc::new(MockBackend::new());
        let h = Harness::new(backend.clone());
        let body = br#"{"tool":"store.products.list","input":{"page":1}}"#;
        let (status, value) = h.json("POST", "/call", body);
        assert_eq!(status, 200);
        assert_eq!(value["result"][0]["name"], "Hat");
        let calls = backend.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "store.products.list");
    }

    #[test]
    fn call_without_tool_is_bad_request() {
        let h = Harness::new(Arc::new(MockBackend::new()));
        let (status, value) = h.json("POST", "/call", br#"{"input":{}}"#);
        assert_eq!(status, 400);
        assert!(value["error"].is_string());
    }

    #[test]
    fn call_with_bad_json_is_bad_request() {
        let h = Harness::new(Arc::new(MockBackend::new()));
        let (status, _) = h.json("POST", "/call", b"not json");
        assert_eq!(status, 400);
    }

    #[test]
    fn unknown_route_is_not_found() {
        let h = Harness::new(Arc::new(MockBackend::new()));
        let (status, _) = h.json("GET", "/nope", b"");
        assert_eq!(status, 404);
    }

    #[test]
    fn plugin_route_params_reach_the_tool_typed() {
        // Path and query segments arrive as text, but tools read ids and
        // pagination with `as_i64`/`as_u64` — a string "42" made every
        // /products/{id} call fail with "missing required `id`".
        struct Routed;
        impl ToolBackend for Routed {
            fn call(&self, _tool: &str, input: &[u8]) -> Result<Vec<u8>, String> {
                Ok(input.to_vec())
            }
            fn tools(&self) -> Vec<Value> {
                Vec::new()
            }
            fn routes(&self) -> Vec<plugin_sdk::Route> {
                vec![
                    plugin_sdk::Route::new(
                        "GET".to_string(),
                        "/products/{id}".to_string(),
                        "store.products.get".to_string(),
                    ),
                    plugin_sdk::Route::new(
                        "GET".to_string(),
                        "/logs".to_string(),
                        "logs.read".to_string(),
                    ),
                ]
            }
        }
        let h = Harness::new(Arc::new(Routed));

        let (status, value) = h.json("GET", "/products/42", b"");
        assert_eq!(status, 200);
        assert_eq!(value["result"]["id"], 42);

        let (status, value) = h.json("GET", "/logs?limit=5", b"");
        assert_eq!(status, 200);
        assert_eq!(value["result"]["limit"], 5);

        // Non-numeric segments stay strings: names, statuses, search terms.
        let (status, value) = h.json("GET", "/products/abc", b"");
        assert_eq!(status, 200);
        assert_eq!(value["result"]["id"], "abc");
    }

    #[test]
    fn call_error_becomes_bad_gateway() {
        let h = Harness::new(Arc::new(MockBackend::new()));
        let (status, value) = h.json("POST", "/call", br#"{"tool":"store.nope","input":{}}"#);
        assert_eq!(status, 502);
        assert!(value["error"].is_string());
    }

    #[test]
    fn bearer_token_matches() {
        let h = Harness::with_token(Arc::new(MockBackend::new()), "secret123");

        let missing = h.request("GET", "/plugins", b"");
        assert_eq!(missing.status, 401);
        assert!(
            String::from_utf8_lossy(&missing.body).contains("unauthorized"),
            "{}",
            String::from_utf8_lossy(&missing.body)
        );

        let ok = h.request_with("GET", "/plugins", &h.bearer("secret123"), b"");
        assert_eq!(ok.status, 200, "{}", String::from_utf8_lossy(&ok.body));

        let wrong = h.request_with("GET", "/plugins", &h.bearer("wrong"), b"");
        assert_eq!(wrong.status, 401);

        let basic = h.request_with(
            "GET",
            "/plugins",
            &[("authorization".to_string(), "Basic secret123".to_string())],
            b"",
        );
        assert_eq!(basic.status, 401);

        // `/health` and `/live` never need the token.
        assert_eq!(h.request("GET", "/health", b"").status, 200);
        assert_eq!(h.request("GET", "/live", b"").status, 200);
    }

    #[test]
    fn write_tool_without_approval_only_mints_a_token() {
        let backend = Arc::new(MockBackend::new());
        let h = Harness::new(backend.clone());
        let body = br#"{"tool":"store.products.create","input":{"name":"Hat"}}"#;
        let (status, value) = h.json("POST", "/call", body);
        assert_eq!(status, 200);
        assert_eq!(value["requires_approval"], true);
        let token = value["approval"].as_str().unwrap();
        assert_eq!(token.len(), 16);
        assert_eq!(value["tool"], "store.products.create");
        assert_eq!(value["input"]["name"], "Hat");
        assert_eq!(value["expires_in"], 600);
        // Nothing ran: the gate mints, the backend never saw the call.
        assert!(backend.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn approved_write_runs_once_and_the_token_is_single_use() {
        let backend = Arc::new(MockBackend::new());
        let h = Harness::new(backend.clone());
        let body = br#"{"tool":"store.products.create","input":{"name":"Hat"}}"#;
        let (_, minted) = h.json("POST", "/call", body);
        let token = minted["approval"].as_str().unwrap();
        let confirmed = format!(
            r#"{{"tool":"store.products.create","input":{{"name":"Hat"}},"approval":"{token}"}}"#
        );

        let (status, value) = h.json("POST", "/call", confirmed.as_bytes());
        assert_eq!(status, 200);
        assert_eq!(value["result"]["id"], 99);
        assert_eq!(backend.calls.lock().unwrap().len(), 1);

        // Single use: the same token cannot run the call again.
        let (status, value) = h.json("POST", "/call", confirmed.as_bytes());
        assert_eq!(status, 403);
        assert!(value["error"].as_str().unwrap().contains("unknown"));
        assert_eq!(backend.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn approval_token_is_bound_to_the_exact_call() {
        let backend = Arc::new(MockBackend::new());
        let h = Harness::new(backend.clone());
        let (_, minted) = h.json(
            "POST",
            "/call",
            br#"{"tool":"store.products.create","input":{"name":"Hat"}}"#,
        );
        let token = minted["approval"].as_str().unwrap();

        // Same token, different input → rejected, nothing ran.
        let confirmed = format!(
            r#"{{"tool":"store.products.create","input":{{"name":"Scarf"}},"approval":"{token}"}}"#
        );
        let (status, value) = h.json("POST", "/call", confirmed.as_bytes());
        assert_eq!(status, 403);
        assert!(value["error"].as_str().unwrap().contains("does not match"));
        assert!(backend.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn unknown_approval_token_is_rejected() {
        let backend = Arc::new(MockBackend::new());
        let h = Harness::new(backend.clone());
        let body = br#"{"tool":"store.products.create","input":{"name":"Hat"},"approval":"deadbeefdeadbeef"}"#;
        let (status, value) = h.json("POST", "/call", body);
        assert_eq!(status, 403);
        assert!(value["error"].as_str().unwrap().contains("unknown"));
        assert!(backend.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn non_string_approval_is_bad_request() {
        let backend = Arc::new(MockBackend::new());
        let h = Harness::new(backend.clone());
        let body = br#"{"tool":"store.products.create","input":{},"approval":42}"#;
        let (status, _) = h.json("POST", "/call", body);
        assert_eq!(status, 400);
        assert!(backend.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn read_tools_are_never_gated() {
        let backend = Arc::new(MockBackend::new());
        let h = Harness::new(backend.clone());
        let body = br#"{"tool":"store.products.list","input":{"page":1}}"#;
        let (status, value) = h.json("POST", "/call", body);
        assert_eq!(status, 200);
        assert_eq!(value["result"][0]["name"], "Hat");
        assert!(value.get("requires_approval").is_none());
        assert_eq!(backend.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn expired_approval_token_is_rejected() {
        let backend = Arc::new(MockBackend::new());
        let h = Harness::new(backend.clone());
        let (_, minted) = h.json(
            "POST",
            "/call",
            br#"{"tool":"store.products.create","input":{}}"#,
        );
        let token = minted["approval"].as_str().unwrap().to_string();

        // Age the token past its TTL by moving the core's host clock.
        h.advance_ms(600_001);
        let confirmed =
            format!(r#"{{"tool":"store.products.create","input":{{}},"approval":"{token}"}}"#);
        let (status, value) = h.json("POST", "/call", confirmed.as_bytes());
        assert_eq!(status, 403);
        assert!(value["error"].as_str().unwrap().contains("expired"));
        assert!(backend.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn tools_mark_write_tools() {
        let h = Harness::new(Arc::new(MockBackend::new()));
        let (status, value) = h.json("GET", "/tools", b"");
        assert_eq!(status, 200);
        let tools = value["tools"].as_array().unwrap();
        let list = tools
            .iter()
            .find(|t| t["name"] == "store.products.list")
            .unwrap();
        let create = tools
            .iter()
            .find(|t| t["name"] == "store.products.create")
            .unwrap();
        assert!(list.get("writes").is_none());
        assert_eq!(create["writes"], true);
    }

    #[test]
    fn readonly_mode_refuses_write_tools_and_runs_nothing() {
        let backend = Arc::new(MockBackend::new());
        let h = Harness::new(backend.clone());
        let (status, value) = h.json("PUT", "/access", br#"{"mode":"readonly"}"#);
        assert_eq!(status, 200, "{value}");

        let (status, value) = h.json(
            "POST",
            "/call",
            br#"{"tool":"store.products.create","input":{"name":"Hat"}}"#,
        );
        assert_eq!(status, 403, "{value}");
        assert!(
            value["error"].as_str().unwrap().contains("read-only mode"),
            "the client must be told why: {value}"
        );
        // Nothing ran, and no token was minted to confirm it with later.
        assert!(value.get("approval").is_none());
        assert!(backend.calls.lock().unwrap().is_empty());

        // Read tools stay open in every mode.
        let (status, value) = h.json(
            "POST",
            "/call",
            br#"{"tool":"store.products.list","input":{}}"#,
        );
        assert_eq!(status, 200, "{value}");
        assert_eq!(backend.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn full_mode_runs_write_tools_without_an_approval_token() {
        let backend = Arc::new(MockBackend::new());
        let h = Harness::new(backend.clone());
        let (status, value) = h.json("PUT", "/access", br#"{"mode":"full"}"#);
        assert_eq!(status, 200, "{value}");

        let (status, value) = h.json(
            "POST",
            "/call",
            br#"{"tool":"store.products.create","input":{"name":"Hat"}}"#,
        );
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["result"]["id"], 99);
        // Directly run: nothing was minted for the client to confirm.
        assert!(value.get("requires_approval").is_none());
        assert!(value.get("approval").is_none());
        assert_eq!(backend.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn the_access_mode_round_trips_and_rejects_unknown_modes() {
        let h = Harness::new(Arc::new(MockBackend::new()));

        // Nothing saved yet: the default the composer starts on.
        let (status, value) = h.json("GET", "/access", b"");
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["result"]["mode"], json!("ask"));

        let (status, value) = h.json("PUT", "/access", br#"{"mode":"readonly"}"#);
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["result"]["mode"], json!("readonly"));
        assert_eq!(h.core.access_mode(), AccessMode::ReadOnly);

        // An unknown mode is a client error that changes nothing.
        let (status, value) = h.json("PUT", "/access", br#"{"mode":"yolo"}"#);
        assert_eq!(status, 400, "{value}");
        assert!(
            value["error"].as_str().unwrap().contains("yolo"),
            "the error must name what was rejected: {value}"
        );
        assert_eq!(h.core.access_mode(), AccessMode::ReadOnly);

        // A body with no mode at all is refused the same way.
        let (status, _) = h.json("PUT", "/access", br#"{}"#);
        assert_eq!(status, 400);
        assert_eq!(h.core.access_mode(), AccessMode::ReadOnly);
    }

    #[test]
    fn the_access_mode_is_persisted_and_read_back() {
        let h = Harness::new(Arc::new(MockBackend::new()));
        let (status, value) = h.json("PUT", "/access", br#"{"mode":"full"}"#);
        assert_eq!(status, 200, "{value}");
        let path = h.roots.data.join("access.json");
        let saved: Value = serde_json::from_slice(&fs::read(&path).expect("access.json"))
            .expect("valid access.json");
        assert_eq!(saved, json!({ "mode": "full" }));

        // A fresh core — the app restarting — reads the same file.
        let restarted = harness_over(
            Arc::new(MockBackend::new()),
            h.roots.clone(),
            "",
            "desktop",
            Arc::new(AtomicU64::new(1_700_000_000_000)),
        );
        let response = restarted.handle("GET", "/access", &[], b"");
        let value: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(value["result"]["mode"], json!("full"));

        // A damaged file falls back to "ask" instead of refusing to start.
        fs::write(&path, "not json").expect("overwrite");
        let restarted = harness_over(
            Arc::new(MockBackend::new()),
            h.roots.clone(),
            "",
            "desktop",
            Arc::new(AtomicU64::new(1_700_000_000_000)),
        );
        let response = restarted.handle("GET", "/access", &[], b"");
        let value: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(value["result"]["mode"], json!("ask"));
    }

    #[test]
    fn usage_route_reports_the_plugin_totals() {
        let backend = Arc::new(MockBackend::new());
        let h = Harness::new(backend.clone());
        let (status, value) = h.json("GET", "/usage", b"");
        assert_eq!(status, 200, "{value}");
        assert_eq!(
            value["result"],
            json!({
                "prompt_tokens": 120,
                "completion_tokens": 45,
                "cached_tokens": 30,
                "total_tokens": 165,
                "requests": 7,
                "last_prompt_tokens": 120,
            })
        );

        // It only ever asks the plugin for its totals.
        let calls = backend.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "model.usage");
    }

    #[test]
    fn usage_route_is_bad_gateway_without_a_usage_tool() {
        struct NoUsage;
        impl ToolBackend for NoUsage {
            fn call(&self, tool: &str, _input: &[u8]) -> Result<Vec<u8>, String> {
                Err(format!("unknown tool {tool}"))
            }
            fn tools(&self) -> Vec<Value> {
                Vec::new()
            }
        }
        let h = Harness::new(Arc::new(NoUsage));
        let (status, value) = h.json("GET", "/usage", b"");
        assert_eq!(status, 502, "{value}");
        assert!(
            value["error"].as_str().unwrap().contains("model.usage"),
            "the error must name the tool: {value}"
        );
    }

    /// A plugin instance with no WASM behind it: it answers `*.tools.list`
    /// with a fixed catalog and records every other call, so a router can be
    /// built in memory instead of from a bundle on disk.
    struct FakeInstance {
        id: &'static str,
        tools: Vec<Value>,
        calls: Mutex<Vec<String>>,
    }

    impl FakeInstance {
        /// A provider offering `model.chat` under the `model` role.
        fn provider(id: &'static str) -> Self {
            Self {
                id,
                tools: vec![json!({ "name": "model.chat" })],
                calls: Mutex::new(Vec::new()),
            }
        }
    }

    impl plugin_sdk::PluginInstance for FakeInstance {
        fn manifest(&mut self) -> Result<Manifest, plugin_sdk::PluginError> {
            // `WasmBridge` reads `plugin.toml` itself and never asks the
            // instance, so an in-memory fake has nothing to declare.
            Err(plugin_sdk::PluginError::Host {
                operation: "manifest",
                message: "a fake instance has no manifest".to_string(),
            })
        }

        fn load(&mut self) -> Result<(), plugin_sdk::PluginError> {
            Ok(())
        }

        fn start(&mut self) -> Result<(), plugin_sdk::PluginError> {
            Ok(())
        }

        fn stop(&mut self) -> Result<(), plugin_sdk::PluginError> {
            Ok(())
        }

        fn call(&mut self, tool: &str, _input: &[u8]) -> Result<Vec<u8>, plugin_sdk::PluginError> {
            self.calls.lock().unwrap().push(tool.to_string());
            if tool.ends_with(".tools.list") {
                return Ok(serde_json::to_vec(&json!({ "tools": self.tools })).unwrap());
            }
            Ok(serde_json::to_vec(&json!({ "from": self.id })).unwrap())
        }
    }

    /// Two providers that both ship `model.chat`, over one data dir so a
    /// saved selection can be reloaded by a second router.
    fn two_providers(data_dir: &Path) -> PluginRouter {
        let bridges = vec![
            WasmBridge::from_instance(
                Box::new(FakeInstance::provider("model-openai")),
                "model.tools.list",
            )
            .with_identity("model-openai", ["model"]),
            WasmBridge::from_instance(
                Box::new(FakeInstance::provider("zenproxy")),
                "model.tools.list",
            )
            .with_identity("zenproxy", ["model"]),
        ];
        PluginRouter::from_bridges(bridges, data_dir.to_path_buf()).expect("two bridges index")
    }

    /// Which plugin actually answered `model.chat`.
    fn chat_source(router: &PluginRouter) -> String {
        let output = router
            .call("model.chat", br#"{"messages":[]}"#)
            .expect("model.chat must route");
        serde_json::from_slice::<Value>(&output).unwrap()["from"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn a_contested_tool_defaults_to_the_last_loaded_plugin() {
        let dir = tempfile::tempdir().expect("tempdir");
        let router = two_providers(dir.path());
        // Load order is the sorted plugin directory, so the fallback is
        // identical on every restart rather than depending on the filesystem.
        assert_eq!(chat_source(&router), "zenproxy");
    }

    #[test]
    fn selecting_a_provider_moves_a_contested_tool() {
        let dir = tempfile::tempdir().expect("tempdir");
        let router = two_providers(dir.path());

        let state = router
            .select_provider("model", "model-openai")
            .expect("a loaded provider of the role must be selectable");
        assert_eq!(state["selection"]["model"], json!("model-openai"));
        assert_eq!(state["roles"]["model"], json!(["model-openai", "zenproxy"]));

        assert_eq!(
            chat_source(&router),
            "model-openai",
            "the choice must take effect on the very next call"
        );
    }

    #[test]
    fn a_selection_is_read_back_on_the_next_start() {
        let dir = tempfile::tempdir().expect("tempdir");
        two_providers(dir.path())
            .select_provider("model", "model-openai")
            .expect("selectable");

        // A fresh router — the app restarting — reads the same file.
        let restarted = two_providers(dir.path());
        assert_eq!(chat_source(&restarted), "model-openai");
    }

    #[test]
    fn a_provider_that_does_not_offer_the_role_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let router = two_providers(dir.path());

        let error = router
            .select_provider("model", "store-woo")
            .expect_err("a plugin that is not loaded cannot be selected");
        assert!(
            error.contains("store-woo"),
            "the error must name the plugin: {error}"
        );
        assert!(
            !dir.path().join(PROVIDERS_FILE).exists(),
            "a refused selection must not be persisted"
        );
        assert_eq!(
            chat_source(&router),
            "zenproxy",
            "and a refused selection must not change routing"
        );
    }

    #[test]
    fn the_providers_route_reports_choices_and_saves_a_selection() {
        let dir = tempfile::tempdir().expect("tempdir");
        let router = Arc::new(two_providers(dir.path()));
        let h = Harness::new(router);

        let (status, value) = h.json("GET", "/providers", b"");
        assert_eq!(status, 200, "get failed: {value}");
        assert_eq!(
            value["result"]["roles"]["model"],
            json!(["model-openai", "zenproxy"])
        );
        assert_eq!(value["result"]["selection"], json!({}));

        let (status, value) = h.json(
            "PUT",
            "/providers",
            br#"{"role":"model","plugin":"model-openai"}"#,
        );
        assert_eq!(status, 200, "put failed: {value}");
        assert_eq!(value["result"]["selection"]["model"], json!("model-openai"));

        // A malformed selection is a client error, not a silent no-op.
        let (status, value) = h.json("PUT", "/providers", br#"{"role":"model"}"#);
        assert_eq!(status, 400, "a missing plugin must be refused: {value}");
    }

    #[test]
    fn a_call_can_be_pinned_to_one_plugin() {
        let dir = tempfile::tempdir().expect("tempdir");
        let router = two_providers(dir.path());

        // zenproxy owns `model.chat`, but a settings page still has to be
        // able to configure the other provider.
        let output = router
            .call_from("model-openai", "model.chat", br#"{"messages":[]}"#)
            .expect("an installed plugin can be addressed directly");
        assert_eq!(
            serde_json::from_slice::<Value>(&output).unwrap()["from"],
            json!("model-openai")
        );

        // An unknown plugin is an error, not a silent fallback to the owner.
        let error = router.call_from("nope", "model.chat", b"{}").unwrap_err();
        assert!(error.contains("nope"), "got: {error}");
    }

    #[test]
    fn the_call_route_honours_a_pinned_plugin() {
        let dir = tempfile::tempdir().expect("tempdir");
        let h = Harness::new(Arc::new(two_providers(dir.path())));

        let (status, value) = h.json(
            "POST",
            "/call",
            br#"{"tool":"model.chat","plugin":"model-openai","input":{}}"#,
        );
        assert_eq!(status, 200, "call failed: {value}");
        assert_eq!(value["result"]["from"], json!("model-openai"));
    }

    #[test]
    fn the_plugins_route_lists_what_is_loaded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let h = Harness::new(Arc::new(two_providers(dir.path())));

        let (status, value) = h.json("GET", "/plugins", b"");
        assert_eq!(status, 200, "get failed: {value}");

        let plugins = value["result"]["plugins"].as_array().unwrap();
        assert_eq!(plugins.len(), 2, "every loaded plugin appears: {value}");
        let ids: Vec<&str> = plugins.iter().map(|p| p["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["model-openai", "zenproxy"], "in load order");

        // What the page renders: the roles it can take and the tools it
        // answers to, so a plugin that loaded but exposes nothing is visible
        // rather than silently absent.
        assert_eq!(plugins[0]["roles"], json!(["model"]));
        assert_eq!(plugins[0]["tools"], json!(["model.chat"]));
    }

    #[test]
    fn the_plugins_route_exposes_the_declared_settings_form() {
        let root = tempfile::tempdir().expect("tempdir");
        let plugins_dir = root.path().join("plugins");
        let data_dir = root.path().join("data");
        let dir = plugins_dir.join("settings-demo");
        std::fs::create_dir_all(&dir).expect("plugin dir");
        std::fs::write(
            dir.join("plugin.toml"),
            r#"
id = "settings-demo"
name = "Settings demo"
version = "0.1.0"
config_tool = "demo.configure"
config_read_tool = "demo.settings"

[[config]]
key = "base_url"
label = "API root"
kind = "text"
required = true
default = "https://api.example.com/v1"

[[config]]
key = "demo_api_key"
label = "API key"
kind = "secret"

[[config]]
key = "mode"
label = "Mode"
kind = "select"
default = "fast"
options = [
    { value = "fast", label = "Fast" },
    { value = "accurate", label = "Accurate" },
]
"#,
        )
        .expect("manifest");
        std::fs::write(dir.join("plugin.wasm"), minimal_wasm()).expect("wasm");

        let (router, _) = load_plugins(&plugins_dir, &data_dir);
        let h = Harness::new(Arc::new(router));

        let (status, value) = h.json("GET", "/plugins", b"");
        assert_eq!(status, 200, "get failed: {value}");
        let plugin = &value["result"]["plugins"][0];
        assert_eq!(plugin["id"], "settings-demo");
        assert_eq!(plugin["config"]["tool"], "demo.configure");
        assert_eq!(plugin["config"]["read_tool"], "demo.settings");
        assert_eq!(
            plugin["config"]["fields"],
            json!([
                {
                    "key": "base_url",
                    "label": "API root",
                    "kind": "text",
                    "required": true,
                    "default": "https://api.example.com/v1"
                },
                {
                    "key": "demo_api_key",
                    "label": "API key",
                    "kind": "secret",
                    "required": false
                },
                {
                    "key": "mode",
                    "label": "Mode",
                    "kind": "select",
                    "required": false,
                    "default": "fast",
                    "options": [
                        { "value": "fast", "label": "Fast" },
                        { "value": "accurate", "label": "Accurate" }
                    ]
                }
            ])
        );
    }

    #[test]
    fn a_broken_settings_block_never_blocks_loading_the_plugin() {
        let root = tempfile::tempdir().expect("tempdir");
        let plugins_dir = root.path().join("plugins");
        let data_dir = root.path().join("data");
        let dir = plugins_dir.join("broken-form");
        std::fs::create_dir_all(&dir).expect("plugin dir");
        std::fs::write(
            dir.join("plugin.toml"),
            r#"
id = "broken-form"
name = "Broken form"
version = "0.1.0"

[[config]]
key = ""
label = "No key"
"#,
        )
        .expect("manifest");
        std::fs::write(dir.join("plugin.wasm"), minimal_wasm()).expect("wasm");

        let (router, _) = load_plugins(&plugins_dir, &data_dir);
        let h = Harness::new(Arc::new(router));

        let (status, value) = h.json("GET", "/plugins", b"");
        assert_eq!(status, 200, "get failed: {value}");
        let plugin = &value["result"]["plugins"][0];
        assert_eq!(plugin["id"], "broken-form");
        assert_eq!(plugin["loaded"], true);
        assert_eq!(plugin["status"], "loaded");
        assert!(plugin["config"].get("fields").is_none(), "{value}");
    }

    #[test]
    fn plugin_admin_routes_work() {
        let dir = tempfile::tempdir().expect("tempdir");
        let h = Harness::new(Arc::new(two_providers(dir.path())));

        // GET /plugins already lists loaded plugins
        let (status, value) = h.json("GET", "/plugins", b"");
        assert_eq!(status, 200, "get failed: {value}");
        let plugins = value["result"]["plugins"].as_array().unwrap();
        assert_eq!(plugins.len(), 2);

        // POST /plugins/reload picks up disk changes (no-op here since dir is empty)
        let (status, value) = h.json("POST", "/plugins/reload", b"");
        assert_eq!(status, 200, "reload must ask for approval: {value}");
        assert_eq!(value["requires_approval"], true, "{value}");
        assert_eq!(value["tool"], "package.plugin.reload");
        let (status, value) = h.json_approved("POST", "/plugins/reload", b"");
        assert!(
            status == 200 || status == 400,
            "reload returned unexpected status {}: {value}",
            status
        );
    }

    #[test]
    fn plugin_install_no_sources_is_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let h = Harness::new(Arc::new(two_providers(dir.path())));

        // Install needs exactly one source; zero sources → 400
        let body = br#"{"archive_base64":"","url":"","dir":""}"#;
        let (status, value) = h.json("POST", "/plugins/install", body);
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["requires_approval"], true, "{value}");
        let (status, value) = h.json_approved("POST", "/plugins/install", body);
        assert_eq!(status, 400, "install with no sources must error: {value}");
    }

    /// Minimal guest module with the five required exports, each returning 0.
    fn minimal_wasm() -> Vec<u8> {
        wat::parse_str(
            r#"
            (module
                (memory (export "memory") 1)
                (func (export "plugin_manifest") (result i32) (i32.const 0))
                (func (export "plugin_load") (result i32) (i32.const 0))
                (func (export "plugin_start") (result i32) (i32.const 0))
                (func (export "plugin_stop") (result i32) (i32.const 0))
                (func (export "plugin_call") (result i32) (i32.const 0))
            )
            "#,
        )
        .expect("valid WAT")
    }

    fn manifest_text(id: &str) -> String {
        format!("id = \"{id}\"\nname = \"Test {id}\"\nversion = \"0.1.0\"\n")
    }

    /// Write a loadable plugin bundle under `<plugins_dir>/<id>`.
    fn write_plugin_dir(plugins_dir: &Path, id: &str) {
        let dir = plugins_dir.join(id);
        std::fs::create_dir_all(&dir).expect("plugin dir");
        std::fs::write(dir.join("plugin.toml"), manifest_text(id)).expect("manifest");
        std::fs::write(dir.join("plugin.wasm"), minimal_wasm()).expect("wasm");
    }

    fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, contents) in entries {
            writer.start_file(*name, options).expect("zip entry");
            writer.write_all(contents).expect("zip write");
        }
        writer.finish().expect("zip finish").into_inner()
    }

    fn load_plugins(plugins_dir: &Path, data_dir: &Path) -> (PluginRouter, Vec<String>) {
        PluginRouter::load_all(
            plugins_dir,
            data_dir,
            Arc::new(plugin_sdk::UnavailableSecrets),
        )
        .expect("load_all")
    }

    #[test]
    fn load_all_boots_with_an_empty_plugins_dir_and_survives_a_broken_bundle() {
        let root = tempfile::tempdir().expect("tempdir");
        let plugins_dir = root.path().join("plugins");
        let data_dir = root.path().join("data");

        // No plugins at all: boot must still succeed (the app can install
        // its first bundle through POST /plugins/install).
        let (router, skipped) = load_plugins(&plugins_dir, &data_dir);
        assert!(skipped.is_empty(), "nothing to skip: {skipped:?}");
        assert_eq!(router.plugins()["plugins"], json!([]));
        // The built-in admin service is reachable even with zero bridges.
        assert!(router.core.services.bridge().provider("plugin").is_some());

        // One broken bundle (no wasm) plus one valid plugin: the valid one
        // loads, the broken one appears as failed instead of aborting boot.
        let broken = plugins_dir.join("broken");
        std::fs::create_dir_all(&broken).expect("broken dir");
        std::fs::write(broken.join("plugin.toml"), manifest_text("broken")).expect("manifest");
        write_plugin_dir(&plugins_dir, "good");

        let (router, skipped) = load_plugins(&plugins_dir, &data_dir);
        assert_eq!(
            skipped.len(),
            1,
            "the broken bundle is reported: {skipped:?}"
        );
        let plugins = router.plugins()["plugins"].clone();
        let entries = plugins.as_array().expect("plugins array");
        assert_eq!(entries.len(), 2, "{plugins}");
        let broken_entry = entries
            .iter()
            .find(|entry| entry["id"] == "broken")
            .expect("broken entry");
        assert_eq!(broken_entry["status"], "failed");
        assert_eq!(broken_entry["loaded"], false);
        assert!(
            broken_entry["error"]
                .as_str()
                .unwrap()
                .contains("plugin.wasm")
        );
        let good_entry = entries
            .iter()
            .find(|entry| entry["id"] == "good")
            .expect("good entry");
        assert_eq!(good_entry["status"], "loaded");
        assert_eq!(good_entry["loaded"], true);
        assert_eq!(good_entry["version"], "0.1.0");
    }

    #[test]
    fn load_all_skips_sidecar_manifests() {
        let root = tempfile::tempdir().expect("tempdir");
        let plugins_dir = root.path().join("plugins");
        let data_dir = root.path().join("data");
        let sidecar = plugins_dir.join("echo-sidecar");
        std::fs::create_dir_all(&sidecar).expect("sidecar dir");
        std::fs::write(
            sidecar.join("plugin.toml"),
            r#"id = "echo-sidecar"
name = "Echo sidecar"
version = "0.1.0"
capabilities = ["kv"]

[provides]
echo = "1.0.0"

[sidecar]
command = "echo"
args = []
"#,
        )
        .expect("manifest");
        write_plugin_dir(&plugins_dir, "good");

        let (router, skipped) = load_plugins(&plugins_dir, &data_dir);
        assert_eq!(skipped.len(), 1, "the sidecar is reported: {skipped:?}");
        assert!(
            skipped[0].contains("sidecar plugins are not supported"),
            "skipped: {skipped:?}"
        );
        let plugins = router.plugins();
        let entries = plugins["plugins"].as_array().expect("plugins array");
        let sidecar_entry = entries
            .iter()
            .find(|entry| entry["id"] == "echo-sidecar")
            .expect("sidecar entry");
        assert_eq!(sidecar_entry["status"], "failed");
        assert_eq!(sidecar_entry["loaded"], false);
        assert!(
            sidecar_entry["error"]
                .as_str()
                .unwrap()
                .contains("sidecar plugins are not supported")
        );
        let good_entry = entries
            .iter()
            .find(|entry| entry["id"] == "good")
            .expect("good entry");
        assert_eq!(good_entry["status"], "loaded");
    }

    #[test]
    fn router_serves_the_native_storage_tools_and_marks_writes() {
        let root = tempfile::tempdir().expect("tempdir");
        let (router, _) = load_plugins(&root.path().join("plugins"), &root.path().join("data"));

        let tools = router.tools();
        let names: Vec<&str> = tools
            .iter()
            .filter_map(|tool| tool.get("name").and_then(Value::as_str))
            .collect();
        assert_eq!(
            names
                .iter()
                .filter(|name| name.starts_with("storage."))
                .count(),
            5,
            "tools: {names:?}"
        );
        for expected in [
            "storage.tools.list",
            "storage.get",
            "storage.list",
            "storage.put",
            "storage.delete",
        ] {
            assert!(
                names.contains(&expected),
                "{expected} missing from {names:?}"
            );
        }

        for write in [
            "storage.put",
            "storage.set",
            "storage.delete",
            "storage.del",
        ] {
            assert!(router.is_write(write), "{write} must ask for approval");
        }
        for read in ["storage.tools.list", "storage.get", "storage.list"] {
            assert!(!router.is_write(read), "{read} must stay a read");
        }

        let put = router
            .call("storage.put", br#"{"key":"answer","value":"42"}"#)
            .expect("put through the router");
        let put: Value = serde_json::from_slice(&put).expect("put reply");
        assert_eq!(put["ok"], true);

        let get = router
            .call("storage.get", br#"{"key":"answer"}"#)
            .expect("get through the router");
        let get: Value = serde_json::from_slice(&get).expect("get reply");
        assert_eq!(get["found"], true);
        assert_eq!(get["value"], "42");
    }

    #[test]
    fn install_enable_disable_uninstall_through_the_http_routes() {
        let root = tempfile::tempdir().expect("tempdir");
        let plugins_dir = root.path().join("plugins");
        let data_dir = root.path().join("data");
        let (router, _) = load_plugins(&plugins_dir, &data_dir);
        let router = Arc::new(router);
        let h = Harness::new(router.clone());

        // Install a bundle from a base64-encoded zip through POST /plugins/install.
        let manifest = manifest_text("zipped");
        let wasm = minimal_wasm();
        let archive = zip_bytes(&[("plugin.toml", manifest.as_bytes()), ("plugin.wasm", &wasm)]);
        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &archive);
        let body = json!({ "archive_base64": encoded }).to_string();
        let (status, value) = h.json("POST", "/plugins/install", body.as_bytes());
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["requires_approval"], true, "{value}");
        assert_eq!(value["tool"], "package.plugin.install");
        let (status, value) = h.json_approved("POST", "/plugins/install", body.as_bytes());
        assert_eq!(status, 200, "install failed: {value}");
        assert_eq!(value["result"]["id"], "zipped");
        assert_eq!(value["result"]["plugin"]["status"], "loaded");

        // It is now loaded and listed.
        let (status, value) = h.json("GET", "/plugins", b"");
        assert_eq!(status, 200);
        let entries = value["result"]["plugins"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["id"], "zipped");
        assert_eq!(entries[0]["enabled"], true);

        // Installing the same id again without overwrite is refused.
        let (status, value) = h.json_approved("POST", "/plugins/install", body.as_bytes());
        assert_eq!(
            status, 400,
            "re-install without overwrite must fail: {value}"
        );

        // Disable: unloaded but still installed, status disabled.
        let (status, value) = h.json("POST", "/plugins/zipped/disable", b"");
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["requires_approval"], true, "{value}");
        let (status, value) = h.json_approved("POST", "/plugins/zipped/disable", b"");
        assert_eq!(status, 200, "disable failed: {value}");
        assert_eq!(value["result"]["plugin"]["status"], "disabled");
        assert_eq!(value["result"]["plugin"]["enabled"], false);
        assert_eq!(value["result"]["plugin"]["loaded"], false);
        let remaining = router.tools();
        assert!(
            remaining.iter().all(|tool| {
                tool.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(crate::runtime::is_storage_tool)
            }),
            "a disabled plugin exposes no tools: {remaining:?}"
        );

        // Enable: loaded again.
        let (status, value) = h.json_approved("POST", "/plugins/zipped/enable", b"");
        assert_eq!(status, 200, "enable failed: {value}");
        assert_eq!(value["result"]["plugin"]["status"], "loaded");

        // Uninstall asks for approval in ask mode, then removes from disk
        // and from the listing.
        let (status, value) = h.json("DELETE", "/plugins/zipped", b"");
        assert_eq!(status, 200);
        assert_eq!(value["requires_approval"], true, "{value}");
        let approval = value["approval"].as_str().unwrap().to_string();
        let confirmation = json!({ "approval": approval }).to_string();
        let (status, value) = h.json("DELETE", "/plugins/zipped", confirmation.as_bytes());
        assert_eq!(status, 200, "uninstall failed: {value}");
        let entries = value["result"]["plugins"].as_array().unwrap();
        assert!(entries.is_empty(), "the plugin is gone: {value}");
        assert!(!plugins_dir.join("zipped").exists());

        // Uninstalling an unknown id is a 404.
        let (status, value) = h.json("DELETE", "/plugins/ghost", b"");
        assert_eq!(status, 200);
        let approval = value["approval"].as_str().unwrap().to_string();
        let confirmation = json!({ "approval": approval }).to_string();
        let (status, _) = h.json("DELETE", "/plugins/ghost", confirmation.as_bytes());
        assert_eq!(status, 404);
    }

    #[test]
    fn reload_picks_up_a_plugin_copied_onto_disk_at_runtime() {
        let root = tempfile::tempdir().expect("tempdir");
        let plugins_dir = root.path().join("plugins");
        let data_dir = root.path().join("data");
        let (router, _) = load_plugins(&plugins_dir, &data_dir);
        let h = Harness::new(Arc::new(router));

        write_plugin_dir(&plugins_dir, "dropped-in");
        // Not visible until a reload happens.
        let (_, value) = h.json("GET", "/plugins", b"");
        assert_eq!(value["result"]["plugins"], json!([]));

        let (status, value) = h.json("POST", "/plugins/reload", b"");
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["requires_approval"], true, "{value}");
        let (status, value) = h.json_approved("POST", "/plugins/reload", b"");
        assert_eq!(status, 200, "reload failed: {value}");
        let entries = value["result"]["plugins"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["id"], "dropped-in");
        assert_eq!(entries[0]["status"], "loaded");
    }

    #[test]
    fn admin_service_lists_and_toggles_plugins_through_the_bridge() {
        let root = tempfile::tempdir().expect("tempdir");
        let plugins_dir = root.path().join("plugins");
        let data_dir = root.path().join("data");
        write_plugin_dir(&plugins_dir, "svc");
        let (router, _) = load_plugins(&plugins_dir, &data_dir);

        let service = router
            .core
            .services
            .bridge()
            .provider("plugin")
            .expect("the host publishes the `plugin` service");

        let listed: Value =
            serde_json::from_slice(&service.call("plugin.list", b"{}").expect("plugin.list"))
                .expect("json");
        assert_eq!(listed["plugins"][0]["id"], "svc");
        assert_eq!(listed["plugins"][0]["status"], "loaded");

        let tools: Value = serde_json::from_slice(
            &service
                .call("plugin.tools.list", b"{}")
                .expect("plugin.tools.list"),
        )
        .expect("json");
        let names: Vec<&str> = tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"plugin.install"));
        assert!(names.contains(&"plugin.disable"));
        assert!(names.contains(&"plugin.rollback"));
        assert!(names.contains(&"plugin.invoke"));

        let disabled: Value = serde_json::from_slice(
            &service
                .call("plugin.disable", br#"{"id":"svc"}"#)
                .expect("plugin.disable"),
        )
        .expect("json");
        assert_eq!(disabled["plugin"]["status"], "disabled");

        let missing = service
            .call("plugin.enable", br#"{}"#)
            .expect_err("missing id must fail");
        assert!(
            missing.to_string().contains("missing `id`"),
            "unexpected error: {missing}"
        );

        // `plugin.invoke` reads through the native storage service, refuses
        // writes, refuses the management tools, and explains missing args.
        let read: Value = serde_json::from_slice(
            &service
                .call(
                    "plugin.invoke",
                    br#"{"tool":"storage.get","input":{"key":"missing"}}"#,
                )
                .expect("storage.get via plugin.invoke"),
        )
        .expect("json");
        assert_eq!(read["tool"], "storage.get");
        assert_eq!(read["result"]["found"], false);

        let write = service
            .call(
                "plugin.invoke",
                br#"{"tool":"storage.put","input":{"key":"k","value":"v"}}"#,
            )
            .expect_err("plugin.invoke must refuse storage writes");
        assert!(
            write.to_string().contains("read-only"),
            "unexpected error: {write}"
        );

        let management = service
            .call("plugin.invoke", br#"{"tool":"plugin.install","input":{}}"#)
            .expect_err("plugin.invoke must refuse the management tools");
        assert!(
            management.to_string().contains("management tool"),
            "unexpected error: {management}"
        );

        let missing_args = service
            .call("plugin.invoke", br#"{}"#)
            .expect_err("plugin.invoke needs a tool or route");
        assert!(
            missing_args
                .to_string()
                .contains("needs a `tool` or `route`"),
            "unexpected error: {missing_args}"
        );
    }

    #[test]
    fn plugin_invoke_runs_read_only_plugin_tools_and_routes() {
        struct EchoInstance {
            id: &'static str,
            tools: Vec<Value>,
        }
        impl plugin_sdk::PluginInstance for EchoInstance {
            fn manifest(&mut self) -> Result<Manifest, plugin_sdk::PluginError> {
                Err(plugin_sdk::PluginError::Host {
                    operation: "manifest",
                    message: "a fake instance has no manifest".to_string(),
                })
            }
            fn load(&mut self) -> Result<(), plugin_sdk::PluginError> {
                Ok(())
            }
            fn start(&mut self) -> Result<(), plugin_sdk::PluginError> {
                Ok(())
            }
            fn stop(&mut self) -> Result<(), plugin_sdk::PluginError> {
                Ok(())
            }
            fn call(
                &mut self,
                tool: &str,
                input: &[u8],
            ) -> Result<Vec<u8>, plugin_sdk::PluginError> {
                if tool.ends_with(".tools.list") {
                    return Ok(serde_json::to_vec(&json!({ "tools": self.tools })).unwrap());
                }
                Ok(serde_json::to_vec(&json!({
                    "from": self.id,
                    "tool": tool,
                    "input": serde_json::from_slice::<Value>(input).unwrap_or(Value::Null),
                }))
                .unwrap())
            }
        }

        let root = tempfile::tempdir().expect("tempdir");
        let router = PluginRouter::from_bridges(
            vec![
                WasmBridge::from_instance(
                    Box::new(EchoInstance {
                        id: "routed",
                        tools: vec![json!({ "name": "model.chat" })],
                    }),
                    "model.tools.list",
                )
                .with_identity("routed", ["model"])
                .with_routes([
                    plugin_sdk::Route::new("GET", "/items", "model.chat"),
                    plugin_sdk::Route::new("GET", "/admin", "plugin.install"),
                ]),
                WasmBridge::from_instance(
                    Box::new(EchoInstance {
                        id: "writer",
                        tools: vec![json!({ "name": "custom.mutate" })],
                    }),
                    "custom.tools.list",
                )
                .with_identity("writer", ["custom"])
                .with_write_tools(["custom.mutate"]),
            ],
            root.path().to_path_buf(),
        )
        .expect("router");
        let service = router
            .core
            .services
            .bridge()
            .provider("plugin")
            .expect("the host publishes the `plugin` service");

        // A read tool is called directly, with its input preserved.
        let tool: Value = serde_json::from_slice(
            &service
                .call(
                    "plugin.invoke",
                    br#"{"tool":"model.chat","plugin":"routed","input":{"messages":[]}}"#,
                )
                .expect("read tool"),
        )
        .expect("json");
        assert_eq!(tool["plugin"], "routed");
        assert_eq!(tool["tool"], "model.chat");
        assert_eq!(tool["result"]["input"], json!({ "messages": [] }));

        // A registered route runs its tool; query values are typed.
        let route: Value = serde_json::from_slice(
            &service
                .call(
                    "plugin.invoke",
                    br#"{"route":"GET /items?limit=5&flag=true&q=hat"}"#,
                )
                .expect("route"),
        )
        .expect("json");
        assert_eq!(route["route"], "GET /items");
        assert_eq!(route["plugin"], "routed");
        assert_eq!(route["tool"], "model.chat");
        assert_eq!(
            route["result"]["input"],
            json!({ "limit": 5, "flag": true, "q": "hat" })
        );

        // Write tools and routes that reach management tools are refused.
        let write = service
            .call(
                "plugin.invoke",
                br#"{"tool":"custom.mutate","plugin":"writer"}"#,
            )
            .expect_err("write tools are refused");
        assert!(
            write.to_string().contains("read-only"),
            "unexpected error: {write}"
        );

        let admin_route = service
            .call("plugin.invoke", br#"{"route":"GET /admin"}"#)
            .expect_err("routes to writes are refused");
        assert!(
            admin_route.to_string().contains("write tool"),
            "unexpected error: {admin_route}"
        );

        let unknown_route = service
            .call("plugin.invoke", br#"{"route":"GET /missing"}"#)
            .expect_err("unknown routes fail");
        assert!(
            unknown_route.to_string().contains("no registered route"),
            "unexpected error: {unknown_route}"
        );
    }

    fn ui_wasm_artifact() -> Option<PathBuf> {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        [
            root.join("target/wasm32-wasip1/release/ui.wasm"),
            root.join("plugins/ui/target/wasm32-wasip1/release/ui.wasm"),
        ]
        .into_iter()
        .find(|path| path.is_file())
    }

    #[test]
    fn agent_ui_edit_apply_reload_and_rollback_end_to_end() {
        let Some(wasm) = ui_wasm_artifact() else {
            if std::env::var_os("CI").is_some() {
                panic!("ui.wasm is missing in CI; build plugins/ui for wasm32-wasip1");
            }
            eprintln!(
                "skipping UI edit/apply/rollback test: build plugins/ui for wasm32-wasip1 first"
            );
            return;
        };
        let temp = tempfile::tempdir().expect("tempdir");
        let base = temp.path();
        let roots = CoreRoots::new(
            base.join("core"),
            base.join("data"),
            base.join("plugins"),
            base.join("ui"),
        );
        let ui_plugin_dir = roots.plugins.join("ui");
        fs::create_dir_all(&ui_plugin_dir).expect("ui plugin dir");
        let source_manifest =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/ui/plugin.toml");
        fs::copy(source_manifest, ui_plugin_dir.join("plugin.toml")).expect("copy ui manifest");
        fs::copy(&wasm, ui_plugin_dir.join("plugin.wasm")).expect("copy ui.wasm");
        fs::create_dir_all(roots.ui.join("current")).expect("seed ui");
        fs::write(roots.ui.join("current/index.html"), "<h1>v1</h1>").unwrap();
        fs::write(roots.ui.join("current/app.js"), "console.log('v1');").unwrap();

        let (router, skipped) = PluginRouter::load_all_with_ui(
            &roots.plugins,
            &roots.data,
            &roots.ui,
            Arc::new(plugin_sdk::UnavailableSecrets),
        )
        .expect("load the ui plugin");
        assert!(skipped.is_empty(), "the ui plugin should load: {skipped:?}");

        let now_ms = Arc::new(AtomicU64::new(1_700_000_000_000));
        let core = harness_over(
            Arc::new(router),
            roots.clone(),
            "",
            "desktop",
            Arc::clone(&now_ms),
        );
        let h = Harness {
            core,
            roots,
            now_ms,
            _temp: temp,
        };

        let (status, before) = h.json("GET", "/ui/status", b"");
        assert_eq!(status, 200, "{before}");
        let before_version = before["result"]["version"].as_u64().expect("version");
        let before_reload = before["result"]["reload"].as_u64().expect("reload");

        // The agent edits the UI; `ui.write` only touches candidate/ and is
        // not a gated write, so no approval is needed.
        for (path, content) in [
            ("index.html", "<h1>v2</h1>"),
            ("app.js", "console.log('v2');"),
        ] {
            let body = json!({
                "tool": "ui.write",
                "input": { "path": path, "content": content },
            })
            .to_string();
            let (status, value) = h.json("POST", "/call", body.as_bytes());
            assert_eq!(status, 200, "ui.write {path}: {value}");
            assert!(
                value.get("requires_approval").is_none(),
                "ui.write must not need approval: {value}"
            );
        }
        assert!(h.roots.ui.join("candidate/index.html").is_file());
        assert_eq!(
            fs::read_to_string(h.roots.ui.join("current/index.html")).unwrap(),
            "<h1>v1</h1>"
        );

        // Apply is a two-step approval: the first call only mints a token.
        let apply = json!({ "tool": "ui.apply", "input": {} }).to_string();
        let (status, value) = h.json("POST", "/call", apply.as_bytes());
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["requires_approval"], true, "{value}");
        assert_eq!(value["tool"], "ui.apply");
        let token = value["approval"]
            .as_str()
            .expect("approval token")
            .to_string();
        assert_eq!(
            fs::read_to_string(h.roots.ui.join("current/index.html")).unwrap(),
            "<h1>v1</h1>",
            "nothing may swap before confirmation"
        );
        let confirmed = json!({ "tool": "ui.apply", "input": {}, "approval": token }).to_string();
        let (status, value) = h.json("POST", "/call", confirmed.as_bytes());
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["result"]["ok"], true, "{value}");
        assert_eq!(
            fs::read_to_string(h.roots.ui.join("current/index.html")).unwrap(),
            "<h1>v2</h1>"
        );
        assert_eq!(
            fs::read_to_string(h.roots.ui.join("previous/index.html")).unwrap(),
            "<h1>v1</h1>"
        );
        assert!(!h.roots.ui.join("candidate").exists());
        let (status, after) = h.json("GET", "/ui/status", b"");
        assert_eq!(status, 200, "{after}");
        assert_eq!(
            after["result"]["version"].as_u64(),
            Some(before_version + 1)
        );
        assert!(
            after["result"]["reload"].as_u64().unwrap() > before_reload,
            "reload must advance after apply: {after}"
        );
        let response = h.request("GET", "/ui/index.html", b"");
        assert_eq!(response.status, 200);
        assert_eq!(String::from_utf8_lossy(&response.body), "<h1>v2</h1>");

        // Rollback is gated the same way and restores v1, keeping the broken
        // v2 as candidate/ so it can be inspected or fixed.
        let applied_reload = after["result"]["reload"].as_u64().unwrap();
        let rollback = json!({ "tool": "ui.rollback", "input": {} }).to_string();
        let (status, value) = h.json("POST", "/call", rollback.as_bytes());
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["requires_approval"], true, "{value}");
        assert_eq!(value["tool"], "ui.rollback");
        let token = value["approval"]
            .as_str()
            .expect("approval token")
            .to_string();
        let confirmed =
            json!({ "tool": "ui.rollback", "input": {}, "approval": token }).to_string();
        let (status, value) = h.json("POST", "/call", confirmed.as_bytes());
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["result"]["ok"], true, "{value}");
        assert_eq!(
            fs::read_to_string(h.roots.ui.join("current/app.js")).unwrap(),
            "console.log('v1');"
        );
        assert_eq!(
            fs::read_to_string(h.roots.ui.join("candidate/index.html")).unwrap(),
            "<h1>v2</h1>"
        );
        let (status, restored) = h.json("GET", "/ui/status", b"");
        assert_eq!(status, 200, "{restored}");
        assert_eq!(restored["result"]["has_current"], true);
        assert_eq!(restored["result"]["has_previous"], false);
        assert!(
            restored["result"]["reload"].as_u64().unwrap() > applied_reload,
            "rollback reloads too: {restored}"
        );
        let response = h.request("GET", "/ui/index.html", b"");
        assert_eq!(response.status, 200);
        assert_eq!(String::from_utf8_lossy(&response.body), "<h1>v1</h1>");
    }

    #[test]
    fn broken_plugin_install_is_reported_failed_and_rolls_back_or_is_removed() {
        let root = tempfile::tempdir().expect("tempdir");
        let plugins_dir = root.path().join("plugins");
        let data_dir = root.path().join("data");
        let (router, _) = load_plugins(&plugins_dir, &data_dir);
        let h = Harness::new(Arc::new(router));

        let encode = |manifest: &str, wasm: &[u8]| {
            let archive = zip_bytes(&[("plugin.toml", manifest.as_bytes()), ("plugin.wasm", wasm)]);
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &archive)
        };

        // A good 0.1.0 first, so rollback has something to restore.
        let good = "id = \"zipped\"\nname = \"Test zipped\"\nversion = \"0.1.0\"\n";
        let good_wasm = minimal_wasm();
        let body = json!({ "archive_base64": encode(good, &good_wasm) }).to_string();
        let (status, value) = h.json_approved("POST", "/plugins/install", body.as_bytes());
        assert_eq!(status, 200, "good install: {value}");
        assert_eq!(value["result"]["plugin"]["status"], "loaded", "{value}");

        // An update with a valid manifest and an empty wasm module installs
        // but fails to load: the listing reports it as `failed`.
        let broken = "id = \"zipped\"\nname = \"Test zipped\"\nversion = \"0.2.0\"\n";
        let broken_wasm = b"\0asm\x01\x00\x00\x00";
        let body = json!({
            "archive_base64": encode(broken, broken_wasm),
            "overwrite": true,
        })
        .to_string();
        let (status, value) = h.json("POST", "/plugins/install", body.as_bytes());
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["requires_approval"], true, "{value}");
        assert_eq!(value["tool"], "package.plugin.install");
        let (status, value) = h.json_approved("POST", "/plugins/install", body.as_bytes());
        assert_eq!(status, 200, "broken install: {value}");
        assert_eq!(value["result"]["plugin"]["status"], "failed", "{value}");
        assert_eq!(value["result"]["plugin"]["loaded"], false, "{value}");
        let (status, listing) = h.json("GET", "/plugins", b"");
        assert_eq!(status, 200, "{listing}");
        let entries = listing["result"]["plugins"].as_array().unwrap();
        let entry = entries
            .iter()
            .find(|entry| entry["id"] == "zipped")
            .expect("zipped listed");
        assert_eq!(entry["status"], "failed", "{entry}");
        assert_eq!(entry["version"], "0.2.0", "{entry}");

        // Rolling the package back restores 0.1.0 and reloads it.
        let (status, value) = h.json("POST", "/packages/zipped/rollback", b"");
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["requires_approval"], true, "{value}");
        assert_eq!(value["tool"], "package.plugin.rollback");
        let (status, value) = h.json_approved("POST", "/packages/zipped/rollback", b"");
        assert_eq!(status, 200, "rollback: {value}");
        let rolled = value["result"]["plugins"]
            .as_array()
            .expect("plugins list")
            .iter()
            .find(|entry| entry["id"] == "zipped")
            .expect("zipped after rollback");
        assert_eq!(rolled["status"], "loaded", "{rolled}");
        assert_eq!(rolled["version"], "0.1.0", "{rolled}");

        // A broken brand-new plugin can also simply be removed; it never loads.
        let broken_new = "id = \"broken-new\"\nname = \"Broken\"\nversion = \"0.1.0\"\n";
        let body = json!({ "archive_base64": encode(broken_new, broken_wasm) }).to_string();
        let (status, value) = h.json_approved("POST", "/plugins/install", body.as_bytes());
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["result"]["plugin"]["status"], "failed", "{value}");
        let (status, value) = h.json("DELETE", "/plugins/broken-new", b"");
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["requires_approval"], true, "{value}");
        let (status, value) = h.json_approved("DELETE", "/plugins/broken-new", b"");
        assert_eq!(status, 200, "remove: {value}");
        let entries = value["result"]["plugins"].as_array().unwrap();
        assert!(
            entries.iter().all(|entry| entry["id"] != "broken-new"),
            "{value}"
        );
        assert!(!plugins_dir.join("broken-new").exists());
        assert!(
            entries
                .iter()
                .any(|entry| entry["id"] == "zipped" && entry["status"] == "loaded"),
            "{value}"
        );
    }

    #[test]
    fn http_response_filters_bad_headers_and_frames_the_body() {
        let response = CoreResponse {
            status: 200,
            headers: vec![
                ("content-type".to_string(), "text/plain".to_string()),
                ("x-ok".to_string(), "yes".to_string()),
                ("x-bad".to_string(), "a\r\nInjected: 1".to_string()),
                ("content-length".to_string(), "999".to_string()),
                ("connection".to_string(), "keep-alive".to_string()),
            ],
            body: b"hello".to_vec(),
        };
        let text = String::from_utf8(http_response_bytes("GET", &response)).unwrap();
        assert!(text.starts_with("HTTP/1.1 200 OK\r\n"), "{text}");
        assert!(text.contains("content-type: text/plain\r\n"), "{text}");
        assert!(text.contains("x-ok: yes\r\n"), "{text}");
        assert!(!text.contains("Injected"), "{text}");
        assert!(!text.contains("999"), "{text}");
        assert!(!text.contains("keep-alive"), "{text}");
        assert!(
            text.ends_with("Content-Length: 5\r\nConnection: close\r\n\r\nhello"),
            "{text}"
        );

        let head = String::from_utf8(http_response_bytes("HEAD", &response)).unwrap();
        assert!(head.ends_with("\r\n\r\n"), "{head}");
        assert!(!head.contains("hello"), "{head}");

        let bare = CoreResponse {
            status: 200,
            headers: Vec::new(),
            body: b"{}".to_vec(),
        };
        let text = String::from_utf8(http_response_bytes("GET", &bare)).unwrap();
        assert!(
            text.contains("Content-Type: application/json\r\n"),
            "{text}"
        );

        let invalid = CoreResponse {
            status: 999,
            headers: Vec::new(),
            body: Vec::new(),
        };
        let text = String::from_utf8(http_response_bytes("GET", &invalid)).unwrap();
        assert!(
            text.starts_with("HTTP/1.1 503 Service Unavailable\r\n"),
            "{text}"
        );
    }

    fn test_roots(base: &Path) -> CoreRoots {
        CoreRoots::new(
            base.join("core"),
            base.join("data"),
            base.join("plugins"),
            base.join("ui"),
        )
    }

    fn core_manifest_text(version: &str) -> String {
        format!(
            "id = \"core\"\nname = \"AI Shop Core\"\nversion = \"{version}\"\nabi = 1\nhost_min = \"0.1.0\"\n"
        )
    }

    fn write_core_slot(dir: &Path, version: &str, wasm: &[u8]) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("core.toml"), core_manifest_text(version)).unwrap();
        fs::write(dir.join("core.wasm"), wasm).unwrap();
    }

    /// A complete fake core whose `handle_http` returns `response` (the JSON
    /// response envelope the wasm ABI expects) for every request.
    fn core_wat(response: &str) -> Vec<u8> {
        let mut escaped = String::new();
        for byte in response.bytes() {
            match byte {
                b'\\' => escaped.push_str("\\\\"),
                b'"' => escaped.push_str("\\\""),
                0x20..=0x7e => escaped.push(char::from(byte)),
                other => escaped.push_str(&format!("\\{other:02x}")),
            }
        }
        let len = response.len();
        let source = format!(
            r#"
            (module
                (memory (export "memory") 1)
                (global $bump (mut i32) (i32.const 4096))
                (data (i32.const 1024) "{escaped}")
                (func (export "core_abi_version") (result i32) (i32.const 1))
                (func (export "core_alloc") (param $size i32) (result i32)
                    (local $ptr i32)
                    (local.set $ptr (global.get $bump))
                    (global.set $bump (i32.add (global.get $bump) (local.get $size)))
                    (local.get $ptr))
                (func (export "core_reset"))
                (func (export "core_init") (param i32 i32) (result i32) (i32.const 0))
                (func (export "handle_http")
                    (param i32 i32 i32 i32 i32 i32 i32 i32)
                    (result i64)
                    (i64.or (i64.shl (i64.const 1024) (i64.const 32)) (i64.const {len})))
            )
            "#
        );
        wat::parse_str(&source).expect("valid core WAT")
    }

    /// A core that answers every request with the `/live` success envelope.
    fn probe_ok_core() -> Vec<u8> {
        core_wat(
            r#"{"status":200,"headers":[["content-type","application/json"]],"body_b64":"eyJzdGF0dXMiOiJvayJ9"}"#,
        )
    }

    /// A core whose `handle_http` never produces a response.
    fn silent_core_wat() -> Vec<u8> {
        wat::parse_str(
            r#"
            (module
                (memory (export "memory") 1)
                (func (export "core_abi_version") (result i32) (i32.const 1))
                (func (export "core_alloc") (param i32) (result i32) (i32.const 1024))
                (func (export "core_reset"))
                (func (export "core_init") (param i32 i32) (result i32) (i32.const 0))
                (func (export "handle_http")
                    (param i32 i32 i32 i32 i32 i32 i32 i32)
                    (result i64)
                    (i64.const 0))
            )
            "#,
        )
        .expect("valid silent core WAT")
    }

    #[test]
    fn boot_core_reports_a_missing_core() {
        let temp = tempfile::tempdir().unwrap();
        let roots = test_roots(temp.path());
        let error = match boot_core(
            Arc::new(MockBackend::new()),
            roots.clone(),
            "",
            "desktop",
            crate::bootstrap::DEFAULT_CATALOG_URL,
        ) {
            Ok(_) => panic!("a host without a core must not boot"),
            Err(error) => error,
        };
        assert!(error.contains("core"), "{error}");
        assert!(!roots.core.join(crate::core_store::FAILED).exists());
    }

    #[test]
    fn boot_core_quarantines_a_core_that_cannot_boot() {
        let temp = tempfile::tempdir().unwrap();
        let roots = test_roots(temp.path());
        let current = roots.core.join(crate::core_store::CURRENT);
        write_core_slot(&current, "0.9.0", b"\0asm\x01\x00\x00\x00");
        let error = match boot_core(
            Arc::new(MockBackend::new()),
            roots.clone(),
            "",
            "desktop",
            crate::bootstrap::DEFAULT_CATALOG_URL,
        ) {
            Ok(_) => panic!("a core without a valid module must not boot"),
            Err(error) => error,
        };
        assert!(error.contains("core"), "{error}");
        assert!(!current.exists());
        let failed = fs::read_dir(roots.core.join(crate::core_store::FAILED))
            .expect("failed dir")
            .count();
        assert_eq!(failed, 1);
        let log = fs::read_to_string(roots.data.join("host.log.jsonl")).expect("host log");
        assert!(log.contains("\"boot_failed\""), "{log}");
        assert!(log.contains("\"quarantined\""), "{log}");
    }

    #[test]
    fn boot_core_activates_a_candidate_and_serves_live() {
        let temp = tempfile::tempdir().unwrap();
        let roots = test_roots(temp.path());
        let candidate = roots.core.join(crate::core_store::CANDIDATE);
        write_core_slot(&candidate, "9.9.9", &probe_ok_core());
        let handler = boot_core(
            Arc::new(MockBackend::new()),
            roots.clone(),
            "",
            "desktop",
            crate::bootstrap::DEFAULT_CATALOG_URL,
        )
        .expect("a valid staged candidate should boot");
        assert!(!candidate.exists());
        let current = roots.core.join(crate::core_store::CURRENT);
        assert!(current.exists());
        assert!(
            fs::read_to_string(current.join("core.toml"))
                .unwrap()
                .contains("9.9.9")
        );
        let response = handler.handle("GET", "/live", &[], b"");
        assert_eq!(response.status, 200);
        assert_eq!(
            serde_json::from_slice::<Value>(&response.body).unwrap(),
            json!({ "status": "ok" })
        );
    }

    #[test]
    fn boot_core_rolls_back_to_previous_when_current_fails_its_probe() {
        let temp = tempfile::tempdir().unwrap();
        let roots = test_roots(temp.path());
        let current = roots.core.join(crate::core_store::CURRENT);
        write_core_slot(&current, "2.0.0", &silent_core_wat());
        let previous = roots.core.join(crate::core_store::PREVIOUS);
        write_core_slot(&previous, "1.0.0", &probe_ok_core());
        let handler = boot_core(
            Arc::new(MockBackend::new()),
            roots.clone(),
            "",
            "desktop",
            crate::bootstrap::DEFAULT_CATALOG_URL,
        )
        .expect("the previous core should be restored");
        assert!(
            fs::read_to_string(current.join("core.toml"))
                .unwrap()
                .contains("1.0.0")
        );
        assert!(!previous.exists());
        let failed = fs::read_dir(roots.core.join(crate::core_store::FAILED))
            .expect("failed dir")
            .count();
        assert_eq!(failed, 1);
        let log = fs::read_to_string(roots.data.join("host.log.jsonl")).expect("host log");
        assert!(log.contains("\"rolled_back\""), "{log}");
        let response = handler.handle("GET", "/live", &[], b"");
        assert_eq!(response.status, 200);
        assert_eq!(
            serde_json::from_slice::<Value>(&response.body).unwrap(),
            json!({ "status": "ok" })
        );
    }

    #[test]
    fn a_staged_broken_core_update_boots_the_previous_core() {
        let temp = tempfile::tempdir().unwrap();
        let roots = test_roots(temp.path());
        let current = roots.core.join(crate::core_store::CURRENT);
        write_core_slot(&current, "1.0.0", &probe_ok_core());

        // The same path an update takes: stage a downloaded `core.zip`,
        // then activate it. The candidate is a valid module that never
        // answers a request, so only the boot probe can catch it.
        let manifest = core_manifest_text("2.0.0");
        let broken = silent_core_wat();
        let archive = zip_bytes(&[("core.toml", manifest.as_bytes()), ("core.wasm", &broken)]);
        crate::core_store::stage_candidate(&roots.core, &archive, crate::HOST_VERSION)
            .expect("stage the candidate core");
        crate::core_store::activate_candidate(&roots.core).expect("activate the candidate core");
        let previous = roots.core.join(crate::core_store::PREVIOUS);
        assert!(
            fs::read_to_string(current.join("core.toml"))
                .unwrap()
                .contains("2.0.0")
        );
        assert!(
            fs::read_to_string(previous.join("core.toml"))
                .unwrap()
                .contains("1.0.0")
        );

        let handler = boot_core(
            Arc::new(MockBackend::new()),
            roots.clone(),
            "",
            "desktop",
            crate::bootstrap::DEFAULT_CATALOG_URL,
        )
        .expect("the previous core should be restored");
        assert!(
            fs::read_to_string(current.join("core.toml"))
                .unwrap()
                .contains("1.0.0")
        );
        assert!(!previous.exists());
        let failed: Vec<_> = fs::read_dir(roots.core.join(crate::core_store::FAILED))
            .expect("failed dir")
            .collect();
        assert_eq!(failed.len(), 1);
        let log = fs::read_to_string(roots.data.join("host.log.jsonl")).expect("host log");
        assert!(log.contains("\"rolled_back\""), "{log}");
        let response = handler.handle("GET", "/live", &[], b"");
        assert_eq!(response.status, 200);
        assert_eq!(
            serde_json::from_slice::<Value>(&response.body).unwrap(),
            json!({ "status": "ok" })
        );
    }
}
