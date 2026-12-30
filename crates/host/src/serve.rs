//! # server
//!
//! A small HTTP bridge that exposes a rust-ai-shop plugin's tools to
//! network clients (such as a mobile UI). It loads a WASM plugin through the
//! host's [`crate::runtime::WasmRuntime`], dispatches tool calls, and serves
//! them over a minimal HTTP/1.1 server built on `std::net` (no async runtime,
//! matching the rest of the project).
//!
//! ## Routes
//!
//! - `GET /live` — process liveness: answers `{"status":"ok"}` without
//!   calling a plugin, no auth. This is what a startup probe should wait on.
//! - `GET /health` — the plugin's health (`proxy.health`) or a liveness
//!   probe, no auth.
//! - `GET /tools` — the plugin's tool list (calls its `*.tools.list` tool);
//!   mutating tools carry `"writes": true`.
//! - `POST /call` — one tool call. Body: `{"tool":"...","input":{...}}`.
//!   Response: `{"result": ...}` or `{"error": "..."}`.
//!   Write tools (the manifest's `write_tools`) are gated: the first call
//!   returns `{"requires_approval": true, "approval": "<token>", ...}` and
//!   runs nothing; resending the same call with `"approval": "<token>"`
//!   executes it exactly once (single-use, 10-minute expiry, `403` on a
//!   wrong or expired token). Which of those happens is the access mode
//!   below: `full` runs the write straight through (no token), `readonly`
//!   answers `403` without running anything, `ask` (the default) keeps the
//!   two-step gate. Read tools are never gated in any mode.
//! - `GET /access` / `PUT /access` — read or change that access mode
//!   (`{"result":{"mode":"ask"}}`; `full`, `readonly` or `ask`), persisted
//!   under the data directory so the choice survives a restart.
//! - `GET /usage` — the tokens the model provider has spent so far
//!   (`model.usage`), for the usage row in the composer.
//! - `GET /v1/models` — OpenAI-compatible free-model list (`proxy.models`).
//! - `POST /v1/chat/completions` — OpenAI-compatible chat completion
//!   (`model.chat`).
//! - `GET /plugins` — every installed bundle with its status (`loaded`,
//!   `disabled` or `failed`), roles and tools.
//! - `POST /plugins/install` — install or update a bundle from
//!   `{"archive_base64": ...}` (zip/tar.gz), `{"url": "https://..."}` or
//!   `{"dir": "/local/path"}`, optionally `overwrite` and `sha256`.
//! - `POST /plugins/reload` — rescan the plugins directory without a restart.
//! - `POST /plugins/{id}/enable` / `POST /plugins/{id}/disable` — flip a
//!   plugin's persisted `enabled` flag and reload.
//! - `DELETE /plugins/{id}` — back up (when versioned) and remove a plugin.
//! - `GET /ui/*` — static files from the editable UI directory (default
//!   `<data>/ui` on the desktop host, `<filesDir>/ui` on Android), served
//!   from its live `current/` slot when present (flat directory fallback for
//!   older installs). `/` redirects to `/ui/index.html`. These responses are
//!   not bearer-gated: the WebView has to fetch the page before it can read
//!   the token from `android.token()`. Every response carries a strict CSP
//!   whose `connect-src` is limited to self/loopback. Non-GET/HEAD methods
//!   return `405`.
//! - `GET /ui/status` — the UI store's version, reload counter and
//!   `current`/`candidate`/`previous` state (authenticated).
//! - `POST /ui/reload` — bump the reload counter so a polling UI reloads
//!   (authenticated).
//! - `GET /catalog[?url=...]` — authenticated, server-side fetch of the v2
//!   catalog (default [`crate::bootstrap::DEFAULT_CATALOG_URL`]) so the UI
//!   can show runtime-installable packages without opening an arbitrary
//!   cross-origin connection from the WebView.
//!
//! ## Auth
//!
//! Every API route except `/health` and `/live` requires `Authorization:
//! Bearer <token>`. The token is configured on the [`Server`] (from `--token`
//! or an environment variable by the binary). Static UI files under `/ui/*`
//! and the `/` redirect are the only unauthenticated non-API responses.
//!
//! ## Secrets
//!
//! The loaded plugin reads its secrets (e.g. a WooCommerce consumer
//! key/secret) from environment variables through the host's built-in
//! secret source: `AISHOP_SECRET_<NAME>` (see
//! [`plugin_sdk::secrets::EnvSecrets`]).

use std::collections::HashMap;
use std::hash::BuildHasher;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{fs, str};

use kernel::Manifest;
use plugin_sdk::{Module, PluginInstance, PluginRuntime, RuntimeServices, Sandbox};
use serde_json::{Value, json};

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
}

/// How long an approval token stays valid.
const APPROVAL_TTL: Duration = Duration::from_secs(600);

/// File under the data directory holding the operator's `role → plugin id`
/// provider choice, written by `PUT /providers` and read at startup.
const PROVIDERS_FILE: &str = "providers.json";

/// File under the data directory holding the write-gate policy, written by
/// `PUT /access` and read at startup.
const ACCESS_FILE: &str = "access.json";

/// The write-gate policy the composer's access selector picks.
///
/// It decides what a *write* tool does when `POST /call` reaches the
/// approval gate; read tools are never gated in any mode. Serde spells the
/// variants the way the HTTP contract does, so `PUT /access` can parse the
/// body straight out of the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessMode {
    /// Writes run directly: no approval token is minted at all.
    Full,
    /// Writes are refused with `403` before anything runs.
    ReadOnly,
    /// The two-step approval gate: mint, confirm, run once.
    Ask,
}

impl Default for AccessMode {
    /// `ask` — the gate every write tool has always gone through, so a
    /// server that never heard of the access selector behaves exactly as
    /// it did before.
    fn default() -> Self {
        Self::Ask
    }
}

impl AccessMode {
    /// The wire spelling of this mode (`full`, `readonly` or `ask`).
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::ReadOnly => "readonly",
            Self::Ask => "ask",
        }
    }
}

/// Two-step approval state for write tools, and the [`AccessMode`] that
/// decides whether that gate applies at all.
///
/// A gated call *without* an `approval` field runs nothing: it mints a
/// single-use token bound to the exact `(tool, input)` pair. The client
/// confirms by resending the same call with `"approval": "<token>"`; the
/// token is consumed on first use and expires after [`APPROVAL_TTL`].
/// In `full` mode nothing is minted and the call runs on the spot; in
/// `readonly` mode nothing runs and no token exists to ask for.
pub struct Approvals {
    pending: Mutex<HashMap<String, Pending>>,
    /// The write-gate policy, read by every gated call and written by
    /// `PUT /access`. A lock rather than a plain field because the setter
    /// arrives over an immutable `&Approvals`.
    mode: std::sync::RwLock<AccessMode>,
    /// Where the mode is persisted, or `None` when the server was built
    /// without a data directory — then the mode lives for the process only.
    mode_path: Option<std::path::PathBuf>,
}

/// One minted, not-yet-confirmed call.
struct Pending {
    tool: String,
    input: Vec<u8>,
    expires: Instant,
}

impl Approvals {
    /// An empty approval store (one per server process) in the default
    /// [`AccessMode::Ask`], persisting nothing.
    pub fn new() -> Self {
        Self {
            pending: Mutex::new(HashMap::new()),
            mode: std::sync::RwLock::new(AccessMode::default()),
            mode_path: None,
        }
    }

    /// An approval store whose access mode is persisted at `path` as
    /// `{"mode":"..."}`.
    ///
    /// A missing file means "ask", and so does an unreadable or malformed
    /// one: a damaged `access.json` must not stop the bridge from starting
    /// (and the next `PUT /access` repairs it).
    pub fn with_access_file(path: impl Into<std::path::PathBuf>) -> Self {
        let path = path.into();
        let mode = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| serde_json::from_value::<AccessMode>(value.get("mode")?.clone()).ok())
            .unwrap_or_default();
        Self {
            pending: Mutex::new(HashMap::new()),
            mode: std::sync::RwLock::new(mode),
            mode_path: Some(path),
        }
    }

    /// The current write-gate policy.
    pub fn mode(&self) -> AccessMode {
        *self
            .mode
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Switch the write-gate policy, persisting it so the next start picks
    /// it up again.
    ///
    /// The file is written before the in-memory mode changes, so an `Err`
    /// means the new policy is *not* in effect: the caller gets a `500` to
    /// retry rather than a mode that looked saved and then did not stick.
    /// With no [`mode_path`](Self::with_access_file) the change is memory
    /// only, which is all a server built by [`Self::new`] can offer.
    pub fn set_mode(&self, mode: AccessMode) -> Result<(), String> {
        if let Some(path) = &self.mode_path {
            let text = serde_json::to_string(&json!({ "mode": mode.as_str() }))
                .map_err(|error| format!("encoding {ACCESS_FILE}: {error}"))?;
            // The data directory normally exists already (plugins are
            // loaded from it); creating it keeps a fresh-but-empty data
            // dir from turning every PUT into a failure.
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(path, text)
                .map_err(|error| format!("writing {}: {error}", path.display()))?;
        }
        *self
            .mode
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = mode;
        Ok(())
    }

    /// Mint a token for `(tool, input)`, pruning expired entries first.
    pub fn mint(&self, tool: &str, input: &[u8]) -> String {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.retain(|_, entry| entry.expires > Instant::now());
        let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        // RandomState is seeded from the OS, so tokens are not guessable.
        let token =
            std::collections::hash_map::RandomState::new().hash_one((tool, input, counter, nanos));
        pending.insert(
            format!("{token:016x}"),
            Pending {
                tool: tool.to_string(),
                input: input.to_vec(),
                expires: Instant::now() + APPROVAL_TTL,
            },
        );
        format!("{token:016x}")
    }

    /// Validate and consume a token for `(tool, input)`.
    ///
    /// The error string is the client-facing message for `403`.
    pub fn consume(&self, token: &str, tool: &str, input: &[u8]) -> Result<(), String> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = pending.remove(token) else {
            return Err("approval token is unknown; request approval again".to_string());
        };
        if entry.expires <= Instant::now() {
            return Err("approval token expired; request approval again".to_string());
        }
        if entry.tool != tool || entry.input != input {
            return Err("approval token does not match this call".to_string());
        }
        Ok(())
    }
}

impl Default for Approvals {
    fn default() -> Self {
        Self::new()
    }
}

/// A [`ToolBackend`] backed by one loaded WASM plugin instance.
pub struct WasmBridge {
    /// The running instance, behind a shared handle: the service bridge
    /// publishes the same mutex under the plugin's roles so `call_service`
    /// and `POST /call` serialize onto one instance (extism needs `&mut`).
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
        let services: Arc<dyn RuntimeServices> =
            Arc::new(crate::runtime::BuiltinsServices::new(builtins).with_ui_dir(ui_dir));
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
}

/// One installed plugin that `plugins.lock` marks as disabled.
#[derive(Debug, Clone)]
struct DisabledPlugin {
    id: String,
    version: String,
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
        let shared = Arc::new(crate::runtime::BuiltinsServices::new(builtins).with_ui_dir(ui_dir));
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
        // the agent's `tool.call` reaches through `call_service`.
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
            if !new_roles.contains(role) {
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

        // Record the install in the same history file the CLI uses, so a
        // later rewrite through the bridge is visible to `rollback`.
        if let Ok(history) = crate::history::History::open(&plugins_dir) {
            let mut entry = crate::history::Entry::new(
                crate::history::unix_now(),
                crate::history::Op::Install,
                installed.id.clone(),
            );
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
                });
                continue;
            }
        };
        let id = manifest.id.as_str().to_string();
        let version = manifest.version.to_string();
        if !lock.enabled(&manifest.id) {
            state.disabled.push(DisabledPlugin { id, version });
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

/// The tool catalog the agent's `tool.list` shows for the `plugin` service.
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
            "name": "plugin.tools.list",
            "description": "List the plugin management tools.",
            "input_schema": { "type": "object", "properties": {} },
        }),
    ]
}

impl ToolBackend for PluginRouter {
    fn call(&self, tool: &str, input: &[u8]) -> Result<Vec<u8>, String> {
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
        self.core.read_state().tools.clone()
    }

    fn is_write(&self, tool: &str) -> bool {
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

/// Plugin management endpoints. Returns `None` when `(method, path)` is not
/// one of them, so the caller falls through to the rest of [`route`].
///
/// `path` is already query-stripped. Success bodies use the same
/// `{"result": ...}` envelope as every other route; failures are
/// `{"error": "..."}` with `400` for a bad request and `404` when the named
/// plugin is not installed.
fn plugin_admin_route(
    backend: &dyn ToolBackend,
    method: &str,
    path: &str,
    body: &[u8],
) -> Option<(u16, Value)> {
    let result = match (method, path) {
        ("POST", "/plugins/install") => {
            let request: Value = match serde_json::from_slice(body) {
                Ok(value) => value,
                Err(error) => {
                    return Some((
                        400,
                        json!({ "error": format!("invalid JSON body: {error}") }),
                    ));
                }
            };
            backend.install_plugin(&request)
        }
        ("POST", "/plugins/reload") => backend.reload_plugins(),
        ("DELETE", path) if path.starts_with("/plugins/") => {
            let id = &path["/plugins/".len()..];
            if id.is_empty() || id.contains('/') {
                return None;
            }
            backend.uninstall_plugin(id)
        }
        ("POST", path) if path.starts_with("/plugins/") => {
            let rest = &path["/plugins/".len()..];
            match rest.strip_suffix("/enable") {
                Some(id) if !id.is_empty() && !id.contains('/') => {
                    backend.set_plugin_enabled(id, true)
                }
                None => match rest.strip_suffix("/disable") {
                    Some(id) if !id.is_empty() && !id.contains('/') => {
                        backend.set_plugin_enabled(id, false)
                    }
                    _ => return None,
                },
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(match result {
        Ok(value) => (200, json!({ "result": value })),
        Err(error) => {
            let status = if error.contains("is not installed") {
                404
            } else {
                400
            };
            (status, json!({ "error": error }))
        }
    })
}

/// Route one request: `(method, path, body)` → `(status, json body)`.
///
/// Pure and backend-injected so it is testable without a socket or a plugin.
/// `approvals` holds the two-step approval state for write tools: a gated
/// call without `"approval"` only mints a token (nothing runs), the
/// confirmed call carries it back and is executed exactly once — and the
/// [`AccessMode`] stored beside it can refuse a write outright
/// (`readonly`) or run it without a token (`full`). It also serves
/// `GET /access`, `PUT /access` and `GET /usage`.
pub fn route(
    backend: &dyn ToolBackend,
    approvals: &Approvals,
    method: &str,
    path: &str,
    body: &[u8],
) -> (u16, Value) {
    // Plugin management is built into the bridge and must not be hijackable
    // by a plugin that declares the same `/plugins/...` route, so it is
    // matched before plugin routes.
    let raw_path = path;
    let path = raw_path.split('?').next().unwrap_or("/");
    if let Some(result) = plugin_admin_route(backend, method, path, body) {
        return result;
    }

    // Plugin routes first: if the backend registered a matching route,
    // dispatch to it with path/query/body merged into the tool input.
    if let Some(result) = try_plugin_route(backend, approvals, method, raw_path, body) {
        return result;
    }

    // Built-in route matching on the query-stripped path.
    match (method, path) {
        // Liveness, answered without touching a plugin: the shell's startup
        // probe must not wait on an upstream health check (zenproxy's
        // `proxy.health` does a real round-trip, which can outlive the
        // probe's read timeout and fail startup on a slow network).
        ("GET", "/live") => (200, json!({ "status": "ok" })),
        ("GET", "/health") => health_route(backend),
        ("GET", "/tools") => {
            let tools: Vec<Value> = backend
                .tools()
                .into_iter()
                .map(|mut tool| {
                    let name = tool.get("name").and_then(Value::as_str).map(str::to_string);
                    if let Some(name) = name
                        && backend.is_write(&name)
                    {
                        tool["writes"] = json!(true);
                    }
                    tool
                })
                .collect();
            (200, json!({ "tools": tools }))
        }
        // The usage row in the composer: what the model provider has spent
        // so far, read from the plugin's own `model.usage` totals.
        ("GET", "/usage") => usage_route(backend),
        // The Providers page. Reading it calls no plugin, so it answers
        // before any provider is configured; writing it persists the choice
        // so the next chat turn — and every restart — uses it.
        ("GET", "/providers") => (200, json!({ "result": backend.providers() })),
        // The access selector's write-gate policy. Reading it answers the
        // default (`ask`) even before anything was ever saved; writing it
        // changes what the next gated `POST /call` does and persists the
        // choice, so a restart does not silently reopen the gate.
        ("GET", "/access") => (
            200,
            json!({ "result": { "mode": approvals.mode().as_str() } }),
        ),
        // The plugins page: every installed bundle with its status
        // (`loaded`, `disabled` or `failed`), roles and tools.
        ("GET", "/plugins") => (200, json!({ "result": backend.plugins() })),
        // Server-side catalog fetch for the editable UI. Keeping this on
        // loopback lets the WebView keep a loopback-only `connect-src`.
        ("GET", "/catalog") => catalog_route(raw_path),
        ("PUT", "/access") => {
            let request: Value = match serde_json::from_slice(body) {
                Ok(value) => value,
                Err(error) => {
                    return (
                        400,
                        json!({ "error": format!("invalid JSON body: {error}") }),
                    );
                }
            };
            let Some(mode) = request.get("mode") else {
                return (400, json!({ "error": "missing `mode`" }));
            };
            // Parsed through serde so the accepted spellings stay exactly
            // the ones `AccessMode` declares; anything else — an unknown
            // mode, or a mode that is not a string at all — is a client
            // error and leaves the current policy untouched.
            let mode: AccessMode = match serde_json::from_value(mode.clone()) {
                Ok(mode) => mode,
                Err(error) => {
                    return (400, json!({ "error": format!("invalid `mode`: {error}") }));
                }
            };
            match approvals.set_mode(mode) {
                Ok(()) => (200, json!({ "result": { "mode": mode.as_str() } })),
                // Persisting failed, so the mode did not change either —
                // say so instead of reporting a success that a restart
                // would undo.
                Err(error) => (500, json!({ "error": error })),
            }
        }
        ("PUT", "/providers") => {
            let request: Value = match serde_json::from_slice(body) {
                Ok(value) => value,
                Err(error) => {
                    return (
                        400,
                        json!({ "error": format!("invalid JSON body: {error}") }),
                    );
                }
            };
            let role = request
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let plugin = request
                .get("plugin")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if role.is_empty() || plugin.is_empty() {
                return (400, json!({ "error": "missing `role` or `plugin`" }));
            }
            match backend.select_provider(role, plugin) {
                Ok(providers) => (200, json!({ "result": providers })),
                Err(error) => (400, json!({ "error": error })),
            }
        }
        ("POST", "/call") => {
            let request: Value = match serde_json::from_slice(body) {
                Ok(value) => value,
                Err(error) => {
                    return (
                        400,
                        json!({ "error": format!("invalid JSON body: {error}") }),
                    );
                }
            };
            let tool = request
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if tool.is_empty() {
                return (400, json!({ "error": "missing `tool`" }));
            }
            let input = request.get("input").cloned().unwrap_or(Value::Null);
            let input_bytes = serde_json::to_vec(&input).unwrap_or_default();
            // Optional: pin the call to one plugin instead of the one that
            // owns the tool. The Providers page edits a provider that is not
            // the active one, so routing by tool name alone would always edit
            // whichever plugin currently holds the role.
            let plugin = request.get("plugin").and_then(Value::as_str);

            // The approval gate for write tools, which the access mode
            // decides the shape of: `readonly` refuses before a token is
            // even minted (there is then nothing to confirm and nothing
            // runs), `full` falls through to the dispatch below without a
            // token because the operator already said writes are allowed,
            // and `ask` keeps the two-step gate — a gated call without
            // `"approval"` only mints a token (nothing runs), the confirmed
            // call carries it back and is executed exactly once.
            if backend.is_write(tool) {
                match approvals.mode() {
                    AccessMode::ReadOnly => {
                        return (
                            403,
                            json!({ "error": format!("read-only mode: `{tool}` was not run") }),
                        );
                    }
                    AccessMode::Full => {}
                    AccessMode::Ask => match request.get("approval") {
                        None => {
                            let token = approvals.mint(tool, &input_bytes);
                            return (
                                200,
                                json!({
                                    "requires_approval": true,
                                    "approval": token,
                                    "tool": tool,
                                    "input": input,
                                    "expires_in": APPROVAL_TTL.as_secs(),
                                }),
                            );
                        }
                        Some(Value::String(token)) => {
                            if let Err(error) = approvals.consume(token, tool, &input_bytes) {
                                return (403, json!({ "error": error }));
                            }
                        }
                        Some(_) => {
                            return (400, json!({ "error": "`approval` must be a string token" }));
                        }
                    },
                }
            }

            let dispatched = match plugin {
                Some(plugin_id) => backend.call_from(plugin_id, tool, &input_bytes),
                None => backend.call(tool, &input_bytes),
            };
            match dispatched {
                Ok(output) => {
                    // Surface the tool's JSON output when it is JSON, else the
                    // raw text, so the client never sees a bare byte blob.
                    let result = serde_json::from_slice::<Value>(&output)
                        .unwrap_or_else(|_| json!(String::from_utf8_lossy(&output).to_string()));
                    (200, json!({ "result": result }))
                }
                Err(error) => (502, json!({ "error": error })),
            }
        }
        ("GET", "/v1/models") => models_route(backend),
        ("POST", "/v1/chat/completions") => chat_route(backend, body),
        _ => (
            404,
            json!({ "error": format!("no route for {method} {path}") }),
        ),
    }
}

/// Try to match an incoming request against a plugin-registered route.
///
/// Returns `Some((status, json))` when a route matches, `None` otherwise
/// (the caller falls through to the built-in routes).
fn try_plugin_route(
    backend: &dyn ToolBackend,
    approvals: &Approvals,
    method: &str,
    path: &str,
    body: &[u8],
) -> Option<(u16, Value)> {
    let routes = backend.routes();
    if routes.is_empty() {
        return None;
    }

    for route in &routes {
        if route.method != method {
            continue;
        }
        // Strip query string for path matching.
        let path_without_query = path.split('?').next().unwrap_or("/");
        let Some(path_params) = match_path(&route.path, path_without_query) else {
            continue;
        };

        // Build the tool input: path params + query params + JSON body.
        let mut input = json!({});
        for (key, value) in &path_params {
            input[key] = param_value(value);
        }

        // Query parameters (from the `?key=value` part of the URL).
        if let Some(query_start) = path.find('?') {
            let query = &path[query_start + 1..];
            for pair in query.split('&') {
                if let Some((key, value)) = pair.split_once('=') {
                    input[key] = param_value(value);
                }
            }
        }

        // JSON body (for POST/PUT).
        if !body.is_empty()
            && let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(body)
        {
            for (key, value) in map {
                input[key] = value;
            }
        }

        // Build input without approval field so the token is bound to
        // the tool + input (without approval). The client resubmits the
        // same call with "approval" added.
        let input_no_approval: Value = {
            let mut m = serde_json::Map::new();
            if let Value::Object(original) = &input {
                for (k, v) in original {
                    if k != "approval" {
                        m.insert(k.clone(), v.clone());
                    }
                }
                Value::Object(m)
            } else {
                Value::Null
            }
        };
        let input_no_approval_bytes = serde_json::to_vec(&input_no_approval).unwrap_or_default();

        let input_bytes = serde_json::to_vec(&input).unwrap_or_default();
        let tool = &route.tool;

        // Approval gate for write tools, under the same access mode as the
        // `POST /call` gate: a plugin-registered route must not be the hole
        // that lets a write through while the selector says it may not.
        if backend.is_write(tool) {
            match approvals.mode() {
                AccessMode::ReadOnly => {
                    return Some((
                        403,
                        json!({ "error": format!("read-only mode: `{tool}` was not run") }),
                    ));
                }
                AccessMode::Full => {}
                AccessMode::Ask => {
                    // Check for approval token in input.
                    let approval = input.get("approval").and_then(|v| v.as_str());

                    match approval {
                        None => {
                            let token = approvals.mint(tool, &input_no_approval_bytes);
                            return Some((
                                200,
                                json!({
                                    "requires_approval": true,
                                    "approval": token,
                                    "tool": tool,
                                    "input": input,
                                    "expires_in": APPROVAL_TTL.as_secs(),
                                }),
                            ));
                        }
                        Some(token) => {
                            // Verify the token was minted for this exact tool+input
                            // (without the approval field). The client resubmits with
                            // the token; we check it was minted for the same tool+input.
                            if let Err(error) =
                                approvals.consume(token, tool, &input_no_approval_bytes)
                            {
                                return Some((403, json!({ "error": error })));
                            }
                        }
                    }
                }
            }
        }

        match backend.call(tool, &input_bytes) {
            Ok(output) => {
                let result = serde_json::from_slice::<Value>(&output)
                    .unwrap_or_else(|_| json!(String::from_utf8_lossy(&output).to_string()));
                return Some((200, json!({ "result": result })));
            }
            Err(error) => return Some((502, json!({ "error": error }))),
        }
    }

    None
}

/// A path or query segment as JSON.
///
/// Route parameters arrive as text, but the tools that receive them read ids
/// and pagination with `Value::as_i64`/`as_u64`: passing `"42"` as a string
/// made `require_id` reject every `/products/{id}` call with "missing
/// required `id`". A segment that parses as an integer becomes one; anything
/// else stays a string so names, statuses and search terms are untouched.
fn param_value(raw: &str) -> Value {
    match raw.parse::<i64>() {
        Ok(int) => json!(int),
        Err(_) => json!(raw),
    }
}

/// Match a path pattern like `/products/{id}` against an actual path
/// like `/products/42`. Returns the extracted parameters on match.
fn match_path(pattern: &str, path: &str) -> Option<Vec<(String, String)>> {
    let pattern_segments: Vec<&str> = pattern.trim_start_matches('/').split('/').collect();
    let path_segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();

    if pattern_segments.len() != path_segments.len() {
        return None;
    }

    let mut params = Vec::new();
    for (pattern_seg, path_seg) in pattern_segments.iter().zip(path_segments.iter()) {
        if pattern_seg.starts_with('{') && pattern_seg.ends_with('}') {
            let param_name = &pattern_seg[1..pattern_seg.len() - 1];
            params.push((param_name.to_string(), path_seg.to_string()));
        } else if pattern_seg != path_seg {
            return None;
        }
    }

    Some(params)
}

/// `GET /health`: the loaded plugin's health when it exposes one
/// (`proxy.health`), otherwise a plain liveness probe. `200` when healthy,
/// `503` when the plugin reports itself unhealthy.
fn health_route(backend: &dyn ToolBackend) -> (u16, Value) {
    match backend.call("proxy.health", b"{}") {
        Ok(output) => {
            let value = serde_json::from_slice::<Value>(&output)
                .unwrap_or_else(|_| json!({ "status": "ok" }));
            let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(true);
            (if ok { 200 } else { 503 }, value)
        }
        // A plugin without a health tool still answers the liveness probe.
        Err(_) => (200, json!({ "status": "ok" })),
    }
}

/// `GET /usage`: the model provider's accumulated token totals, read from
/// its `model.usage` tool and wrapped in `{"result": ...}` the way every
/// other plugin-backed GET route wraps. A backend that ships no usage tool
/// answers `502`, exactly as `/call` reports a tool it cannot run.
fn usage_route(backend: &dyn ToolBackend) -> (u16, Value) {
    match backend.call("model.usage", b"{}") {
        Ok(output) => {
            let value = serde_json::from_slice::<Value>(&output).unwrap_or_else(|_| {
                json!({
                    "prompt_tokens": 0,
                    "completion_tokens": 0,
                    "cached_tokens": 0,
                    "total_tokens": 0,
                    "requests": 0,
                    "last_prompt_tokens": 0,
                })
            });
            (200, json!({ "result": value }))
        }
        Err(error) => (502, json!({ "error": error })),
    }
}

/// `GET /v1/models`: the plugin's free-model catalog in OpenAI's list shape.
fn models_route(backend: &dyn ToolBackend) -> (u16, Value) {
    match backend.call("proxy.models", b"{}") {
        Ok(output) => {
            let value = serde_json::from_slice::<Value>(&output)
                .unwrap_or_else(|_| json!({ "models": [] }));
            (200, models_to_openai(&value))
        }
        Err(error) => (502, json!({ "error": error })),
    }
}

/// A plugin's `{"models":[ids],"source":...}` → OpenAI's
/// `{"object":"list","data":[{"id":...,"object":"model",...}]}`.
fn models_to_openai(value: &Value) -> Value {
    let data = value
        .get("models")
        .and_then(Value::as_array)
        .map(|models| {
            models
                .iter()
                .map(|model| {
                    json!({
                        "id": model,
                        "object": "model",
                        "created": 0,
                        "owned_by": "opencode",
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    json!({ "object": "list", "data": data })
}

/// `POST /v1/chat/completions`: an OpenAI chat completion request → the
/// plugin's `model.chat` → an OpenAI chat completion response.
fn chat_route(backend: &dyn ToolBackend, body: &[u8]) -> (u16, Value) {
    let request: Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(error) => {
            return (
                400,
                json!({ "error": format!("invalid JSON body: {error}") }),
            );
        }
    };
    if request.get("messages").and_then(Value::as_array).is_none() {
        return (400, json!({ "error": "missing `messages`" }));
    }
    let model = request
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("big-pickle")
        .to_string();
    match backend.call(
        "model.chat",
        &serde_json::to_vec(&request).unwrap_or_default(),
    ) {
        Ok(output) => {
            let value = serde_json::from_slice::<Value>(&output).unwrap_or_else(
                |_| json!({ "content": String::from_utf8_lossy(&output).to_string() }),
            );
            (200, chat_to_openai(&value, &model))
        }
        Err(error) => (502, json!({ "error": error })),
    }
}

/// A plugin's `{"content","tool_calls","usage","model"}` → OpenAI's
/// `chat.completion` object.
fn chat_to_openai(value: &Value, requested_model: &str) -> Value {
    let content = value.get("content").cloned().unwrap_or(Value::Null);
    let tool_calls = value.get("tool_calls").cloned().unwrap_or(Value::Null);
    let usage = value.get("usage").cloned().unwrap_or(Value::Null);
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(requested_model);
    let finish_reason = match &tool_calls {
        Value::Array(calls) if !calls.is_empty() => "tool_calls",
        _ => "stop",
    };
    let created = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    json!({
        "id": format!("chatcmpl-{created}"),
        "object": "chat.completion",
        "created": created,
        "model": model,
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": content,
                "tool_calls": tool_calls,
            },
            "finish_reason": finish_reason,
        }],
        "usage": usage,
    })
}

/// Whether an `Authorization` header value carries the expected bearer token.
pub fn authorized(header_value: &str, token: &str) -> bool {
    header_value.trim() == format!("Bearer {token}")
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

/// Strict Content-Security-Policy for the editable UI.
///
/// The page may only load scripts, styles and modules from the gateway
/// itself; `connect-src` is narrowed to same-origin and explicit loopback.
/// No `unsafe-inline` or `unsafe-eval` is allowed, so `index.html` must keep
/// its script and styles external.
pub const UI_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data: https:; connect-src 'self' http://127.0.0.1:8080 http://localhost:8080; font-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'; worker-src 'none'";

/// `GET /catalog[?url=...]`: fetch and validate catalog v2 server-side.
fn catalog_route(raw_path: &str) -> (u16, Value) {
    let url = query_param(raw_path, "url")
        .map(|url| url.trim().to_owned())
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| crate::bootstrap::DEFAULT_CATALOG_URL.to_owned());
    if !url.starts_with("https://") {
        return (400, json!({ "error": "`url` must use https://" }));
    }
    match crate::bootstrap::fetch_catalog(&url) {
        Ok(catalog) => (200, json!({ "result": catalog })),
        Err(error) => (502, json!({ "error": error.to_string() })),
    }
}

/// Decode a query-string component (`+` means space) or a path segment.
fn percent_decode(input: &str, plus_as_space: bool) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                if index + 2 >= bytes.len() {
                    return None;
                }
                let high = hex_value(bytes[index + 1])?;
                let low = hex_value(bytes[index + 2])?;
                out.push((high << 4) | low);
                index += 3;
            }
            b'+' if plus_as_space => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn query_param(raw_path: &str, name: &str) -> Option<String> {
    let query = raw_path.split_once('?')?.1;
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(key, true)?;
        if key == name {
            return percent_decode(value, true);
        }
    }
    None
}

/// Resolve a `/ui/...` path to a regular file inside `root`.
///
/// Rejects encoded slashes, backslashes, NULs, `.`/`..` segments and any
/// canonicalized target that escapes `root` (including through symlinks).
fn resolve_ui_file(root: &Path, relative: &str) -> Result<PathBuf, u16> {
    if relative.is_empty() {
        return Err(400);
    }
    let mut decoded = Vec::new();
    for segment in relative.split('/') {
        if segment.is_empty() {
            return Err(400);
        }
        let segment = percent_decode(segment, false).ok_or(400u16)?;
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.contains('/')
            || segment.contains('\\')
            || segment.contains('\0')
        {
            return Err(400);
        }
        decoded.push(segment);
    }
    let root = fs::canonicalize(root).map_err(|_| 404u16)?;
    if !root.is_dir() {
        return Err(404);
    }
    let candidate = decoded
        .iter()
        .fold(root.clone(), |path, segment| path.join(segment));
    let candidate = fs::canonicalize(candidate).map_err(|_| 404u16)?;
    if !candidate.starts_with(&root) || !candidate.is_file() {
        return Err(404);
    }
    Ok(candidate)
}

fn ui_content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("html") | Some("htm") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") | Some("map") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("txt") => "text/plain; charset=utf-8",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn ui_error_response(status: u16, reason: &str, message: &str) -> Vec<u8> {
    let body = format!("{message}\n");
    format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: {UI_CSP}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn serve_ui_file(path: &Path, head_only: bool) -> Result<Vec<u8>, u16> {
    let bytes = fs::read(path).map_err(|_| 500u16)?;
    let mut response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nCross-Origin-Resource-Policy: same-origin\r\nContent-Security-Policy: {}\r\nConnection: close\r\n\r\n",
        ui_content_type(path),
        bytes.len(),
        UI_CSP
    )
    .into_bytes();
    if !head_only {
        response.extend_from_slice(&bytes);
    }
    Ok(response)
}

/// Serve `GET /` and `GET /ui/*` from `ui_dir`, bypassing bearer auth.
///
/// Returns `None` when the request is not for the UI, so the caller can
/// continue with authentication and API routing.
fn static_ui_response(method: &str, path: &str, ui_dir: Option<&Path>) -> Option<Vec<u8>> {
    // The two debug routes below are JSON API routes, not static files.
    if path == "/ui/status" || path == "/ui/reload" {
        return None;
    }
    let is_root = path == "/";
    let is_ui = path == "/ui" || path.starts_with("/ui/");
    if !is_root && !is_ui {
        return None;
    }
    if method != "GET" && method != "HEAD" {
        return Some(ui_error_response(
            405,
            "Method Not Allowed",
            "method not allowed",
        ));
    }
    if is_root {
        return Some(
            "HTTP/1.1 302 Found\r\nLocation: /ui/index.html\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
                .as_bytes()
                .to_vec(),
        );
    }
    let Some(root) = ui_dir else {
        return Some(ui_error_response(
            404,
            "Not Found",
            "ui directory is not configured",
        ));
    };
    let relative = if path == "/ui" || path == "/ui/" {
        "index.html"
    } else {
        &path["/ui/".len()..]
    };
    // The store keeps the live UI in `<ui_dir>/current`; a flat directory is
    // still accepted for older installs and hand-made fixtures.
    let live = root.join(crate::ui_store::CURRENT);
    let serve_root = if live.is_dir() {
        live
    } else {
        root.to_path_buf()
    };
    let response = match resolve_ui_file(&serve_root, relative) {
        Ok(file) => serve_ui_file(&file, method == "HEAD").unwrap_or_else(|status| {
            ui_error_response(status, "Internal Server Error", "could not read ui file")
        }),
        Err(400) => ui_error_response(400, "Bad Request", "invalid ui path"),
        Err(_) => ui_error_response(404, "Not Found", "ui file not found"),
    };
    Some(response)
}

/// Encode a `(status, json)` pair as a raw HTTP/1.1 response.
fn http_response(status: u16, value: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(value).unwrap_or_default();
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        502 => "Bad Gateway",
        500 => "Internal Server Error",
        _ => "OK",
    };
    let mut out = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(&body);
    out
}

/// A minimal HTTP/1.1 server that dispatches to a [`ToolBackend`].
pub struct Server {
    backend: Arc<dyn ToolBackend>,
    token: Option<String>,
    approvals: Arc<Approvals>,
    ui_dir: Option<PathBuf>,
}

impl Server {
    /// A server dispatching to `backend`, requiring `token` (except
    /// `/health`), keeping its access mode in `<data_dir>/access.json`.
    ///
    /// `data_dir` is where the rest of the host's state already lives
    /// (`providers.json`, the KV store), so the access selector persists
    /// next to it; passing `None` keeps the mode in memory for the life of
    /// the process only — which is all a caller with no data directory can
    /// honestly offer.
    pub fn new(
        backend: Arc<dyn ToolBackend>,
        token: Option<String>,
        data_dir: Option<&std::path::Path>,
    ) -> Self {
        let approvals = match data_dir {
            Some(dir) => Approvals::with_access_file(dir.join(ACCESS_FILE)),
            None => Approvals::new(),
        };
        Self {
            backend,
            token,
            approvals: Arc::new(approvals),
            ui_dir: None,
        }
    }

    /// Serve the editable UI (`GET /ui/*`, `/` redirect) from `ui_dir`.
    ///
    /// Without this the static routes answer 404 while every API route keeps
    /// working; the Android shell always passes `<filesDir>/ui`.
    pub fn with_ui_dir(mut self, ui_dir: impl Into<PathBuf>) -> Self {
        self.ui_dir = Some(ui_dir.into());
        self
    }

    /// Bind `addr` (e.g. `127.0.0.1:8080`) and serve until the process ends.
    /// One thread per connection; tool calls are serialised by the backend's
    /// own lock, which is fine for a single-shop bridge.
    pub fn run(&self, addr: &str) -> std::io::Result<()> {
        let listener = TcpListener::bind(addr)?;
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let backend = self.backend.clone();
                    let token = self.token.clone();
                    let approvals = self.approvals.clone();
                    let ui_dir = self.ui_dir.clone();
                    std::thread::spawn(move || {
                        let _ = serve_connection(
                            &stream,
                            backend.as_ref(),
                            token.as_deref(),
                            &approvals,
                            ui_dir.as_deref(),
                        );
                    });
                }
                Err(error) => eprintln!("server: accept failed: {error}"),
            }
        }
        Ok(())
    }
}

/// Handle one connection: parse the request, check auth, route, respond.
fn serve_connection(
    stream: &TcpStream,
    backend: &dyn ToolBackend,
    token: Option<&str>,
    approvals: &Approvals,
    ui_dir: Option<&Path>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);

    // Request line: METHOD PATH VERSION
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let raw_path = parts.next().unwrap_or("/").to_string();
    // Strip query string for route matching; keep it for plugin routes.
    let path = raw_path.split('?').next().unwrap_or("/").to_string();

    // Headers until the blank line.
    let mut headers: Vec<(String, String)> = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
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
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body)?;
    }

    // Static UI files (and the `/` redirect) are served before the bearer
    // check: the WebView must load the page before it can ask
    // `android.token()` for the header. Only `/ui/*` is static; every API
    // route stays behind auth below.
    if let Some(response) = static_ui_response(&method, &path, ui_dir) {
        let mut stream = stream.try_clone()?;
        stream.write_all(&response)?;
        stream.flush()?;
        return Ok(());
    }

    // Auth: every route except /health and /live needs the bearer token.
    if let Some(token) = token
        && path != "/health"
        && path != "/live"
    {
        let ok = headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("authorization") && authorized(value, token)
        });
        if !ok {
            let response = http_response(401, &json!({ "error": "unauthorized" }));
            let mut stream = stream.try_clone()?;
            stream.write_all(&response)?;
            stream.flush()?;
            return Ok(());
        }
    }

    // UI debug/control routes: the store status the shell polls and an
    // explicit reload request for CI and desktop tests. Both are behind the
    // bearer token like every other API route.
    if let Some(root) = ui_dir {
        let debug = match (method.as_str(), path.as_str()) {
            ("GET", "/ui/status") => {
                Some((200, json!({ "result": crate::ui_store::status(root) })))
            }
            ("POST", "/ui/reload") => match crate::ui_store::bump_reload(root) {
                Ok(reload) => Some((200, json!({ "result": { "ok": true, "reload": reload } }))),
                Err(error) => Some((500, json!({ "error": error.to_string() }))),
            },
            _ => None,
        };
        if let Some((status, value)) = debug {
            let response = http_response(status, &value);
            let mut stream = stream.try_clone()?;
            stream.write_all(&response)?;
            stream.flush()?;
            return Ok(());
        }
    }

    let (status, value) = route(backend, approvals, &method, &raw_path, &body);
    let response = http_response(status, &value);
    let mut stream = stream.try_clone()?;
    stream.write_all(&response)?;
    stream.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let (status, value) = route(&backend, &approvals, "GET", "/health", b"");
        assert_eq!(status, 200);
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
        let temp = tempfile::tempdir().unwrap();
        let ui_dir = temp.path().join("ui");
        fs::create_dir_all(&ui_dir).unwrap();
        fs::write(
            ui_dir.join("index.html"),
            "<!doctype html><script type=\"module\" src=\"/ui/app.js\"></script>",
        )
        .unwrap();
        fs::write(ui_dir.join("app.js"), "export const ok = true;").unwrap();
        fs::write(temp.path().join("secret.txt"), "do not serve").unwrap();

        let response = static_ui_response("GET", "/", Some(&ui_dir)).unwrap();
        let response = String::from_utf8(response).unwrap();
        assert!(response.starts_with("HTTP/1.1 302 Found\r\n"));
        assert!(response.contains("Location: /ui/index.html\r\n"));

        let response =
            String::from_utf8(static_ui_response("GET", "/ui/index.html", Some(&ui_dir)).unwrap())
                .unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(response.contains("Content-Type: text/html; charset=utf-8\r\n"));
        assert!(response.contains(&format!("Content-Security-Policy: {UI_CSP}\r\n")));
        assert!(response.contains("connect-src 'self' http://127.0.0.1:8080"));
        assert!(!response.contains("unsafe-inline"));
        assert!(
            response.ends_with("export const ok = true;") || response.contains("<!doctype html>")
        );

        let js = String::from_utf8(static_ui_response("GET", "/ui/app.js", Some(&ui_dir)).unwrap())
            .unwrap();
        assert!(js.contains("Content-Type: text/javascript; charset=utf-8\r\n"));

        let head =
            String::from_utf8(static_ui_response("HEAD", "/ui/index.html", Some(&ui_dir)).unwrap())
                .unwrap();
        assert!(head.ends_with("\r\n\r\n"));

        for path in [
            "/ui/../secret.txt",
            "/ui/%2e%2e/secret.txt",
            "/ui/%2e%2e%2fsecret.txt",
            "/ui/..%5csecret.txt",
            "/ui//index.html",
        ] {
            let response =
                String::from_utf8(static_ui_response("GET", path, Some(&ui_dir)).unwrap()).unwrap();
            assert!(
                response.starts_with("HTTP/1.1 400 Bad Request\r\n"),
                "{path}: {response}"
            );
            assert!(!response.contains("do not serve"));
        }

        let missing =
            String::from_utf8(static_ui_response("GET", "/ui/missing.js", Some(&ui_dir)).unwrap())
                .unwrap();
        assert!(missing.starts_with("HTTP/1.1 404 Not Found\r\n"));

        let wrong_method =
            String::from_utf8(static_ui_response("POST", "/ui/index.html", Some(&ui_dir)).unwrap())
                .unwrap();
        assert!(wrong_method.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"));

        let unconfigured =
            String::from_utf8(static_ui_response("GET", "/ui/index.html", None).unwrap()).unwrap();
        assert!(unconfigured.starts_with("HTTP/1.1 404 Not Found\r\n"));
    }

    #[cfg(unix)]
    #[test]
    fn static_ui_refuses_symlinks_that_escape_the_root() {
        let temp = tempfile::tempdir().unwrap();
        let ui_dir = temp.path().join("ui");
        fs::create_dir_all(&ui_dir).unwrap();
        fs::write(temp.path().join("secret.txt"), "do not serve").unwrap();
        std::os::unix::fs::symlink(temp.path().join("secret.txt"), ui_dir.join("leak.txt"))
            .unwrap();
        let response =
            String::from_utf8(static_ui_response("GET", "/ui/leak.txt", Some(&ui_dir)).unwrap())
                .unwrap();
        assert!(response.starts_with("HTTP/1.1 404 Not Found\r\n"));
        assert!(!response.contains("do not serve"));
    }

    #[test]
    fn static_ui_serves_the_current_store_layout() {
        let temp = tempfile::tempdir().unwrap();
        let ui_dir = temp.path().join("ui");
        let current = ui_dir.join("current");
        fs::create_dir_all(&current).unwrap();
        fs::write(
            current.join("index.html"),
            "<!doctype html><title>current ui</title>",
        )
        .unwrap();
        fs::write(ui_dir.join("version"), "2\n").unwrap();

        let response =
            String::from_utf8(static_ui_response("GET", "/ui/index.html", Some(&ui_dir)).unwrap())
                .unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
        assert!(response.contains("<title>current ui</title>"));

        // Store metadata outside `current/` is never served as a UI file.
        for path in [
            "/ui/version",
            "/ui/candidate/index.html",
            "/ui/previous/index.html",
        ] {
            let response =
                String::from_utf8(static_ui_response("GET", path, Some(&ui_dir)).unwrap()).unwrap();
            assert!(
                response.starts_with("HTTP/1.1 404 Not Found\r\n"),
                "{path}: {response}"
            );
        }
    }

    fn connection_response(ui_dir: Option<&Path>, token: Option<&str>, request: &str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let backend = Arc::new(MockBackend::new());
        let approvals = Arc::new(Approvals::new());
        let ui_dir = ui_dir.map(Path::to_path_buf);
        let token = token.map(str::to_owned);
        let worker = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            serve_connection(
                &stream,
                backend.as_ref(),
                token.as_deref(),
                &approvals,
                ui_dir.as_deref(),
            )
            .unwrap();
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
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let (status, value) = route(
            &backend,
            &approvals,
            "GET",
            "/catalog?url=http%3A%2F%2Fexample.test%2Fcatalog-v2.json",
            b"",
        );
        assert_eq!(status, 400);
        assert!(value["error"].as_str().unwrap().contains("https://"));
    }

    #[test]
    fn query_params_are_percent_decoded_once() {
        assert_eq!(
            query_param("/catalog?url=https%3A%2F%2Fexample.test%2Fa+b", "url").as_deref(),
            Some("https://example.test/a b")
        );
        assert_eq!(query_param("/catalog", "url"), None);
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
        let approvals = Approvals::new();
        let (status, value) = route(&StoreOnlyBackend, &approvals, "GET", "/health", b"");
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
        let approvals = Approvals::new();
        let (status, value) = route(&SlowHealthBackend, &approvals, "GET", "/live", b"");
        assert_eq!(status, 200);
        assert_eq!(value["status"], "ok");
    }

    #[test]
    fn models_route_returns_openai_list() {
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let (status, value) = route(&backend, &approvals, "GET", "/v1/models", b"");
        assert_eq!(status, 200);
        assert_eq!(value["object"], "list");
        assert_eq!(value["data"][0]["id"], "big-pickle");
        assert_eq!(value["data"][0]["object"], "model");
        assert_eq!(value["data"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn chat_route_returns_openai_completion() {
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let body = br#"{"model":"big-pickle","messages":[{"role":"user","content":"hi"}]}"#;
        let (status, value) = route(&backend, &approvals, "POST", "/v1/chat/completions", body);
        assert_eq!(status, 200);
        assert_eq!(value["object"], "chat.completion");
        assert_eq!(value["choices"][0]["message"]["content"], "Hello!");
        assert_eq!(value["choices"][0]["message"]["role"], "assistant");
        assert_eq!(value["model"], "big-pickle");
        assert_eq!(value["usage"]["total_tokens"], 8);
    }

    #[test]
    fn chat_route_without_messages_is_bad_request() {
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let (status, value) = route(
            &backend,
            &approvals,
            "POST",
            "/v1/chat/completions",
            br#"{"model":"big-pickle"}"#,
        );
        assert_eq!(status, 400);
        assert!(value["error"].is_string());
    }

    #[test]
    fn tools_lists_backend_tools() {
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let (status, value) = route(&backend, &approvals, "GET", "/tools", b"");
        assert_eq!(status, 200);
        assert_eq!(value["tools"][0]["name"], "store.products.list");
    }

    #[test]
    fn call_dispatches_and_wraps_result() {
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let body = br#"{"tool":"store.products.list","input":{"page":1}}"#;
        let (status, value) = route(&backend, &approvals, "POST", "/call", body);
        assert_eq!(status, 200);
        assert_eq!(value["result"][0]["name"], "Hat");
        let calls = backend.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "store.products.list");
    }

    #[test]
    fn call_without_tool_is_bad_request() {
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let (status, value) = route(&backend, &approvals, "POST", "/call", br#"{"input":{}}"#);
        assert_eq!(status, 400);
        assert!(value["error"].is_string());
    }

    #[test]
    fn call_with_bad_json_is_bad_request() {
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let (status, _) = route(&backend, &approvals, "POST", "/call", b"not json");
        assert_eq!(status, 400);
    }

    #[test]
    fn unknown_route_is_not_found() {
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let (status, _) = route(&backend, &approvals, "GET", "/nope", b"");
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
        let approvals = Approvals::new();

        let (status, value) = route(&Routed, &approvals, "GET", "/products/42", b"");
        assert_eq!(status, 200);
        assert_eq!(value["result"]["id"], 42);

        let (status, value) = route(&Routed, &approvals, "GET", "/logs?limit=5", b"");
        assert_eq!(status, 200);
        assert_eq!(value["result"]["limit"], 5);

        // Non-numeric segments stay strings: names, statuses, search terms.
        let (status, value) = route(&Routed, &approvals, "GET", "/products/abc", b"");
        assert_eq!(status, 200);
        assert_eq!(value["result"]["id"], "abc");
    }

    #[test]
    fn call_error_becomes_bad_gateway() {
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let (status, value) = route(
            &backend,
            &approvals,
            "POST",
            "/call",
            br#"{"tool":"store.nope","input":{}}"#,
        );
        assert_eq!(status, 502);
        assert!(value["error"].is_string());
    }

    #[test]
    fn bearer_token_matches() {
        assert!(authorized("Bearer secret123", "secret123"));
        assert!(!authorized("Bearer wrong", "secret123"));
        assert!(!authorized("Basic secret123", "secret123"));
        assert!(authorized("  Bearer secret123  ", "secret123"));
    }

    #[test]
    fn write_tool_without_approval_only_mints_a_token() {
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let body = br#"{"tool":"store.products.create","input":{"name":"Hat"}}"#;
        let (status, value) = route(&backend, &approvals, "POST", "/call", body);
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
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let body = br#"{"tool":"store.products.create","input":{"name":"Hat"}}"#;
        let (_, minted) = route(&backend, &approvals, "POST", "/call", body);
        let token = minted["approval"].as_str().unwrap();
        let confirmed = format!(
            r#"{{"tool":"store.products.create","input":{{"name":"Hat"}},"approval":"{token}"}}"#
        );

        let (status, value) = route(&backend, &approvals, "POST", "/call", confirmed.as_bytes());
        assert_eq!(status, 200);
        assert_eq!(value["result"]["id"], 99);
        assert_eq!(backend.calls.lock().unwrap().len(), 1);

        // Single use: the same token cannot run the call again.
        let (status, value) = route(&backend, &approvals, "POST", "/call", confirmed.as_bytes());
        assert_eq!(status, 403);
        assert!(value["error"].as_str().unwrap().contains("unknown"));
        assert_eq!(backend.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn approval_token_is_bound_to_the_exact_call() {
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let (_, minted) = route(
            &backend,
            &approvals,
            "POST",
            "/call",
            br#"{"tool":"store.products.create","input":{"name":"Hat"}}"#,
        );
        let token = minted["approval"].as_str().unwrap();

        // Same token, different input → rejected, nothing ran.
        let confirmed = format!(
            r#"{{"tool":"store.products.create","input":{{"name":"Scarf"}},"approval":"{token}"}}"#
        );
        let (status, value) = route(&backend, &approvals, "POST", "/call", confirmed.as_bytes());
        assert_eq!(status, 403);
        assert!(value["error"].as_str().unwrap().contains("does not match"));
        assert!(backend.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn unknown_approval_token_is_rejected() {
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let body = br#"{"tool":"store.products.create","input":{"name":"Hat"},"approval":"deadbeefdeadbeef"}"#;
        let (status, value) = route(&backend, &approvals, "POST", "/call", body);
        assert_eq!(status, 403);
        assert!(value["error"].as_str().unwrap().contains("unknown"));
        assert!(backend.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn non_string_approval_is_bad_request() {
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let body = br#"{"tool":"store.products.create","input":{},"approval":42}"#;
        let (status, _) = route(&backend, &approvals, "POST", "/call", body);
        assert_eq!(status, 400);
        assert!(backend.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn read_tools_are_never_gated() {
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let body = br#"{"tool":"store.products.list","input":{"page":1}}"#;
        let (status, value) = route(&backend, &approvals, "POST", "/call", body);
        assert_eq!(status, 200);
        assert_eq!(value["result"][0]["name"], "Hat");
        assert!(value.get("requires_approval").is_none());
        assert_eq!(backend.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn expired_approval_token_is_rejected() {
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let (_, minted) = route(
            &backend,
            &approvals,
            "POST",
            "/call",
            br#"{"tool":"store.products.create","input":{}}"#,
        );
        let token = minted["approval"].as_str().unwrap().to_string();

        // Age the token past its TTL, as time passing would.
        {
            let mut pending = approvals.pending.lock().unwrap();
            pending.get_mut(&token).unwrap().expires = Instant::now() - Duration::from_secs(1);
        }
        let confirmed =
            format!(r#"{{"tool":"store.products.create","input":{{}},"approval":"{token}"}}"#);
        let (status, value) = route(&backend, &approvals, "POST", "/call", confirmed.as_bytes());
        assert_eq!(status, 403);
        assert!(value["error"].as_str().unwrap().contains("expired"));
        assert!(backend.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn tools_mark_write_tools() {
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let (status, value) = route(&backend, &approvals, "GET", "/tools", b"");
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
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        approvals
            .set_mode(AccessMode::ReadOnly)
            .expect("no file yet");

        let (status, value) = route(
            &backend,
            &approvals,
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
        let (status, value) = route(
            &backend,
            &approvals,
            "POST",
            "/call",
            br#"{"tool":"store.products.list","input":{}}"#,
        );
        assert_eq!(status, 200, "{value}");
        assert_eq!(backend.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn full_mode_runs_write_tools_without_an_approval_token() {
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        approvals.set_mode(AccessMode::Full).expect("no file yet");

        let (status, value) = route(
            &backend,
            &approvals,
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
        let backend = MockBackend::new();
        let approvals = Approvals::new();

        // Nothing saved yet: the default the composer starts on.
        let (status, value) = route(&backend, &approvals, "GET", "/access", b"");
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["result"]["mode"], json!("ask"));

        let (status, value) = route(
            &backend,
            &approvals,
            "PUT",
            "/access",
            br#"{"mode":"readonly"}"#,
        );
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["result"]["mode"], json!("readonly"));
        assert_eq!(approvals.mode(), AccessMode::ReadOnly);

        // An unknown mode is a client error that changes nothing.
        let (status, value) = route(
            &backend,
            &approvals,
            "PUT",
            "/access",
            br#"{"mode":"yolo"}"#,
        );
        assert_eq!(status, 400, "{value}");
        assert!(
            value["error"].as_str().unwrap().contains("yolo"),
            "the error must name what was rejected: {value}"
        );
        assert_eq!(approvals.mode(), AccessMode::ReadOnly);

        // A body with no mode at all is refused the same way.
        let (status, _) = route(&backend, &approvals, "PUT", "/access", br#"{}"#);
        assert_eq!(status, 400);
        assert_eq!(approvals.mode(), AccessMode::ReadOnly);
    }

    #[test]
    fn the_access_mode_is_persisted_and_read_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(ACCESS_FILE);

        // No file yet: the default the gate has always used.
        assert_eq!(Approvals::with_access_file(&path).mode(), AccessMode::Ask);

        Approvals::with_access_file(&path)
            .set_mode(AccessMode::Full)
            .expect("persisted");

        // A fresh store — the app restarting — reads the same file.
        assert_eq!(Approvals::with_access_file(&path).mode(), AccessMode::Full);

        // A damaged file falls back to "ask" instead of refusing to start.
        std::fs::write(&path, "not json").expect("overwrite");
        assert_eq!(Approvals::with_access_file(&path).mode(), AccessMode::Ask);
    }

    #[test]
    fn usage_route_reports_the_plugin_totals() {
        let backend = MockBackend::new();
        let approvals = Approvals::new();
        let (status, value) = route(&backend, &approvals, "GET", "/usage", b"");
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
        let approvals = Approvals::new();
        let (status, value) = route(&NoUsage, &approvals, "GET", "/usage", b"");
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
        let router = two_providers(dir.path());
        let approvals = Approvals::new();

        let (status, value) = route(&router, &approvals, "GET", "/providers", b"");
        assert_eq!(status, 200, "get failed: {value}");
        assert_eq!(
            value["result"]["roles"]["model"],
            json!(["model-openai", "zenproxy"])
        );
        assert_eq!(value["result"]["selection"], json!({}));

        let (status, value) = route(
            &router,
            &approvals,
            "PUT",
            "/providers",
            br#"{"role":"model","plugin":"model-openai"}"#,
        );
        assert_eq!(status, 200, "put failed: {value}");
        assert_eq!(value["result"]["selection"]["model"], json!("model-openai"));

        // A malformed selection is a client error, not a silent no-op.
        let (status, value) = route(
            &router,
            &approvals,
            "PUT",
            "/providers",
            br#"{"role":"model"}"#,
        );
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
        let router = two_providers(dir.path());
        let approvals = Approvals::new();

        let (status, value) = route(
            &router,
            &approvals,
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
        let router = two_providers(dir.path());
        let approvals = Approvals::new();

        let (status, value) = route(&router, &approvals, "GET", "/plugins", b"");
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
    fn plugin_admin_routes_work() {
        let dir = tempfile::tempdir().expect("tempdir");
        let router = two_providers(dir.path());
        let approvals = Approvals::new();

        // GET /plugins already lists loaded plugins
        let (status, value) = route(&router, &approvals, "GET", "/plugins", b"");
        assert_eq!(status, 200, "get failed: {value}");
        let plugins = value["result"]["plugins"].as_array().unwrap();
        assert_eq!(plugins.len(), 2);

        // POST /plugins/reload picks up disk changes (no-op here since dir is empty)
        let (status, value) = route(&router, &approvals, "POST", "/plugins/reload", b"");
        assert!(
            status == 200 || status == 400,
            "reload returned unexpected status {}: {value}",
            status
        );
    }

    #[test]
    fn plugin_install_no_sources_is_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let router = two_providers(dir.path());
        let approvals = Approvals::new();

        // Install needs exactly one source; zero sources → 400
        let body = br#"{"archive_base64":"","url":"","dir":""}"#;
        let (status, value) = route(&router, &approvals, "POST", "/plugins/install", body);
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
    fn install_enable_disable_uninstall_through_the_http_routes() {
        let root = tempfile::tempdir().expect("tempdir");
        let plugins_dir = root.path().join("plugins");
        let data_dir = root.path().join("data");
        let (router, _) = load_plugins(&plugins_dir, &data_dir);
        let approvals = Approvals::new();

        // Install a bundle from a base64-encoded zip through POST /plugins/install.
        let manifest = manifest_text("zipped");
        let wasm = minimal_wasm();
        let archive = zip_bytes(&[("plugin.toml", manifest.as_bytes()), ("plugin.wasm", &wasm)]);
        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &archive);
        let body = json!({ "archive_base64": encoded }).to_string();
        let (status, value) = route(
            &router,
            &approvals,
            "POST",
            "/plugins/install",
            body.as_bytes(),
        );
        assert_eq!(status, 200, "install failed: {value}");
        assert_eq!(value["result"]["id"], "zipped");
        assert_eq!(value["result"]["plugin"]["status"], "loaded");

        // It is now loaded and listed.
        let (status, value) = route(&router, &approvals, "GET", "/plugins", b"");
        assert_eq!(status, 200);
        let entries = value["result"]["plugins"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["id"], "zipped");
        assert_eq!(entries[0]["enabled"], true);

        // Installing the same id again without overwrite is refused.
        let (status, value) = route(
            &router,
            &approvals,
            "POST",
            "/plugins/install",
            body.as_bytes(),
        );
        assert_eq!(
            status, 400,
            "re-install without overwrite must fail: {value}"
        );

        // Disable: unloaded but still installed, status disabled.
        let (status, value) = route(&router, &approvals, "POST", "/plugins/zipped/disable", b"");
        assert_eq!(status, 200, "disable failed: {value}");
        assert_eq!(value["result"]["plugin"]["status"], "disabled");
        assert_eq!(value["result"]["plugin"]["enabled"], false);
        assert_eq!(value["result"]["plugin"]["loaded"], false);
        assert!(
            router.tools().is_empty(),
            "a disabled plugin exposes no tools"
        );

        // Enable: loaded again.
        let (status, value) = route(&router, &approvals, "POST", "/plugins/zipped/enable", b"");
        assert_eq!(status, 200, "enable failed: {value}");
        assert_eq!(value["result"]["plugin"]["status"], "loaded");

        // Uninstall: removed from disk and from the listing.
        let (status, value) = route(&router, &approvals, "DELETE", "/plugins/zipped", b"");
        assert_eq!(status, 200, "uninstall failed: {value}");
        let entries = value["result"]["plugins"].as_array().unwrap();
        assert!(entries.is_empty(), "the plugin is gone: {value}");
        assert!(!plugins_dir.join("zipped").exists());

        // Uninstalling an unknown id is a 404.
        let (status, _) = route(&router, &approvals, "DELETE", "/plugins/ghost", b"");
        assert_eq!(status, 404);
    }

    #[test]
    fn reload_picks_up_a_plugin_copied_onto_disk_at_runtime() {
        let root = tempfile::tempdir().expect("tempdir");
        let plugins_dir = root.path().join("plugins");
        let data_dir = root.path().join("data");
        let (router, _) = load_plugins(&plugins_dir, &data_dir);
        let approvals = Approvals::new();

        write_plugin_dir(&plugins_dir, "dropped-in");
        // Not visible until a reload happens.
        let (_, value) = route(&router, &approvals, "GET", "/plugins", b"");
        assert_eq!(value["result"]["plugins"], json!([]));

        let (status, value) = route(&router, &approvals, "POST", "/plugins/reload", b"");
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
    }
}
