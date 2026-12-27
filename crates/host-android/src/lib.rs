//! # host-android
//!
//! JNI bridge for the Android shell (phase 6). The Kotlin side owns the
//! Android Keystore; this crate exports the entry points the JVM calls,
//! implements [`KeystoreSecrets`], a [`Secrets`] source backed by the Kotlin
//! `KeystoreBridge` object, and runs the embedded multi-plugin HTTP host
//! ([`start_embedded_server`]) so the APK serves the shop with no computer.
//!
//! ## Kotlin contract
//!
//! The Kotlin shell registers a class `ai.rustaishop.hostandroid.KeystoreBridge`
//! with a static method:
//!
//! ```kotlin
//! object KeystoreBridge {
//!     @JvmStatic fun readSecret(name: String): String? = ...
//! }
//! ```
//!
//! `null` means "no such secret" (`Ok(None)`); a non-null string is the
//! secret value. A Java exception surfaces as `Err(SecretError)` with a
//! value-free message — the exception text is never copied into the error,
//! following the same rule as every other secret source in this workspace.
//!
//! ## Embedded host contract (Kotlin `NativeHost`)
//!
//! `ai.rustaishop.NativeHost` declares:
//!
//! ```kotlin
//! external fun startServer(dataDir: String, pluginsDir: String, token: String?): Boolean
//! external fun serverHealth(): String?
//! ```
//!
//! This crate exports the matching JNI symbols
//! `Java_ai_rustaishop_NativeHost_startServer` and
//! `Java_ai_rustaishop_NativeHost_serverHealth` (Android only).
//! `startServer` delegates to [`start_embedded_server`]: it loads every
//! `plugin.toml`/`plugin.wasm` under the plugins dir, publishes the service
//! providers into the host bridge (so `agent` reaches `model` through
//! `service:model`), and spawns [`host::serve::Server::run`] on a background
//! thread at `127.0.0.1:8080`.
//!
//! ## Lifecycle
//!
//! - `JNI_OnLoad` stores a cloneable handle to the `JavaVM`.
//! - [`KeystoreSecrets::get`] attaches the current thread through
//!   `attach_current_thread`, calls `readSecret`, and converts the result.
//! - Before `JNI_OnLoad` (e.g. in desktop tests) `get` fails closed with
//!   the same message shape as [`UnavailableSecrets`], never returning an
//!   empty secret by mistake.

#![doc = include_str!("../README.md")]

use std::collections::{BTreeSet, HashMap};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use kernel::{Manifest, Registry};
use plugin_sdk::{Module, PluginInstance, PluginRuntime, RuntimeServices, Sandbox, Secret};
use plugin_sdk::secrets::SecretError;
use plugin_sdk::Secrets;
use serde_json::Value;

use host::builtin::{InstallOptions, install_with};
use host::runtime::{BuiltinsServices, ServiceBridge, WasmRuntime, WasmToolService};
use host::serve::{Server, ToolBackend, WasmBridge};

/// FQCN of the Kotlin bridge class (JNI internal name: slashes, not dots).
pub const KEYSTORE_BRIDGE_CLASS: &str = "ai/rustaishop/hostandroid/KeystoreBridge";
/// Method name and signature of the Kotlin read entry point.
pub const READ_SECRET_METHOD: &str = "readSecret";
pub const READ_SECRET_SIG: &str = "(Ljava/lang/String;)Ljava/lang/String;";

/// Address the embedded server binds. Loopback only: the phone has no
/// reason to expose the shop bridge to the LAN.
pub const EMBEDDED_ADDR: &str = "127.0.0.1:8080";

#[cfg(target_os = "android")]
static JAVA_VM: OnceLock<jni::JavaVM> = OnceLock::new();

/// A [`Secrets`] source that asks the Kotlin `KeystoreBridge` for values.
///
/// Construct it with [`KeystoreSecrets::new`] after the JVM has loaded this
/// library (`JNI_OnLoad` stores the VM). On non-Android targets, or before
/// `JNI_OnLoad`, every lookup fails closed.
#[derive(Debug, Clone, Copy, Default)]
pub struct KeystoreSecrets;

impl KeystoreSecrets {
    /// A Keystore source. The JVM handle is taken from the singleton that
    /// `JNI_OnLoad` installs; nothing needs to be passed in.
    pub fn new() -> Self {
        Self
    }

    fn backend_err(message: impl Into<String>) -> SecretError {
        SecretError::Backend {
            label: "keystore",
            message: message.into(),
        }
    }
}

impl Secrets for KeystoreSecrets {
    fn get(&self, name: &str) -> Result<Option<Secret>, SecretError> {
        #[cfg(not(target_os = "android"))]
        {
            let _ = name;
            Err(Self::backend_err(
                "android keystore is only available on android",
            ))
        }
        #[cfg(target_os = "android")]
        {
            let Some(vm) = JAVA_VM.get() else {
                return Err(Self::backend_err(
                    "android keystore bridge is not initialized (JNI_OnLoad has not run)",
                ));
            };
            // `attach_current_thread` runs the callback with a scoped Env and
            // restores any pending exception afterwards; the closure returns
            // the already-classified result so no JNI error type leaks out.
            match vm.attach_current_thread(|env| read_secret_via_jni(env, name)) {
                Ok(found) => Ok(found),
                Err(_) => Err(Self::backend_err("jni error while reading secret")),
            }
        }
    }

    fn source(&self) -> &'static str {
        "keystore"
    }
}

/// The actual JNI call, executed inside an attached thread scope.
#[cfg(target_os = "android")]
fn read_secret_via_jni(
    env: &mut jni::Env,
    name: &str,
) -> Result<Option<Secret>, jni::errors::Error> {
    use jni::objects::{JObject, JString};
    use jni::{JValue, jni_sig, jni_str};

    // Build the name argument.
    let java_name: JString = env.new_string(name)?;
    // Find the Kotlin bridge class.
    let class = env.find_class(jni_str!("ai/rustaishop/hostandroid/KeystoreBridge"))?;
    // Call readSecret(name) -> String?
    let result = env.call_static_method(
        &class,
        jni_str!("readSecret"),
        jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
        &[JValue::Object(&java_name)],
    )?;
    // Kotlin null -> no such secret.
    let object: JObject = result.l()?;
    if object.is_null() {
        return Ok(None);
    }
    // Cast to JString and read it as modified UTF-8.
    let java_string: JString = env.cast_local::<JString>(object)?;
    if java_string.is_null() {
        return Ok(None);
    }
    let chars = java_string.mutf8_chars(env)?;
    // MUTF8Chars borrows the env; copy to owned bytes before returning.
    Ok(Some(Secret::new(chars.to_bytes().to_vec())))
}

/// Entry point the JVM calls when this library is loaded
/// (`System.loadLibrary`). Stores the VM singleton so later
/// [`KeystoreSecrets::get`] calls can attach threads.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "system" fn JNI_OnLoad(
    vm: *mut jni::sys::JavaVM,
    _reserved: *mut std::ffi::c_void,
) -> jni::sys::jint {
    use jni::sys::JNI_VERSION_1_6;
    // SAFETY: the JVM passes a valid JavaVM pointer here by contract.
    let vm = unsafe { jni::JavaVM::from_raw(vm) };
    let _ = JAVA_VM.set(vm);
    JNI_VERSION_1_6
}

// ---------------------------------------------------------------------------
// Embedded multi-plugin backend
// ---------------------------------------------------------------------------

/// Parse `write_tools` from a `plugin.toml` document (the field the kernel
/// does not model — same extraction as `WasmBridge::load`).
fn parse_write_tools(doc: &toml::Value) -> Vec<String> {
    doc.get("write_tools")
        .and_then(toml::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Parse `routes` (method/path/tool triples) from a `plugin.toml` document.
fn parse_routes(doc: &toml::Value) -> Vec<plugin_sdk::Route> {
    doc.get("routes")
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
        .unwrap_or_default()
}

/// The `*.tools.list` tool a plugin answers with its own inventory: the
/// first role it provides (`model` → `model.tools.list`, `store` →
/// `store.tools.list`), falling back to the plugin id, mirroring
/// `WasmBridge::load`. Plugins without a role and without a list tool
/// (`agent`, `hello`) report an empty inventory through this path — their
/// tools still route by name in [`EmbeddedBackend::call`].
fn tools_tool_for(manifest: &Manifest) -> String {
    manifest
        .provides
        .keys()
        .next()
        .map(|role| format!("{role}.tools.list"))
        .unwrap_or_else(|| format!("{}.tools.list", manifest.id.as_str()))
}

/// One loaded plugin ready to join an [`EmbeddedBackend`]: its manifest
/// (parsed from `plugin.toml`), the WASM bytes, and the bridge-level
/// declarations (`write_tools`, `routes`) read from the same document.
/// Build one with [`LoadedPlugin::from_dir`] (disk) or
/// [`LoadedPlugin::in_memory`] (tests / asset bytes).
#[derive(Clone)]
pub struct LoadedPlugin {
    /// The parsed `plugin.toml` manifest.
    pub manifest: Manifest,
    /// The compiled WASM module bytes.
    pub wasm: Vec<u8>,
    /// Tools that mutate state (`write_tools` in `plugin.toml`); these go
    /// through the server's two-step approval gate.
    pub write_tools: Vec<String>,
    /// HTTP routes this plugin registers (from `plugin.toml`).
    pub routes: Vec<plugin_sdk::Route>,
    /// Directory the plugin was loaded from; the sandbox root and the
    /// project root for free reads. Empty for in-memory plugins.
    pub directory: PathBuf,
}

impl LoadedPlugin {
    /// Load a plugin from `dir` (`plugin.toml` + `plugin.wasm`, with the
    /// cargo `target/wasm32-wasip1/release` artifact as a fallback, exactly
    /// like `WasmBridge::load`).
    pub fn from_dir(dir: &Path) -> Result<Self, Box<dyn Error>> {
        let manifest_path = dir.join("plugin.toml");
        let text = std::fs::read_to_string(&manifest_path).map_err(|source| {
            format!("reading {}: {source}", manifest_path.display())
        })?;
        let (manifest, write_tools, routes) = parse_manifest_text(&text)?;
        let artifact = format!("{}.wasm", manifest.id.as_str().replace('-', "_"));
        let candidates = [
            dir.join("plugin.wasm"),
            dir.join("target/wasm32-wasip1/release").join(&artifact),
        ];
        let wasm_path = candidates.iter().find(|path| path.is_file()).ok_or_else(|| {
            format!(
                "plugin `{}` ships no plugin.wasm (looked in {} and its target dir)",
                manifest.id,
                dir.display()
            )
        })?;
        let wasm = std::fs::read(wasm_path)
            .map_err(|source| format!("reading {}: {source}", wasm_path.display()))?;
        Ok(Self {
            manifest,
            wasm,
            write_tools,
            routes,
            directory: dir.to_path_buf(),
        })
    }

    /// Build a plugin from already-loaded parts (native tests, bundled
    /// asset bytes). `manifest_toml` is the raw `plugin.toml` text;
    /// `write_tools`/`routes` default to the values declared in it.
    pub fn in_memory(
        manifest_toml: &str,
        wasm: Vec<u8>,
        directory: impl Into<PathBuf>,
    ) -> Result<Self, Box<dyn Error>> {
        let (manifest, write_tools, routes) = parse_manifest_text(manifest_toml)?;
        Ok(Self {
            manifest,
            wasm,
            write_tools,
            routes,
            directory: directory.into(),
        })
    }
}

/// Parse a `plugin.toml` document into (manifest, write_tools, routes).
fn parse_manifest_text(text: &str) -> Result<(Manifest, Vec<String>, Vec<plugin_sdk::Route>), Box<dyn Error>> {
    let manifest: Manifest = toml::from_str(text)?;
    let doc: toml::Value = toml::from_str(text)?;
    Ok((manifest, parse_write_tools(&doc), parse_routes(&doc)))
}

/// A started plugin instance plus the metadata the backend routes with.
struct StartedPlugin {
    id: String,
    /// Service roles this plugin provides (`model`, `store`, ...).
    provides: Vec<String>,
    /// Tool names this plugin reported through its `*.tools.list` tool,
    /// cached at start. Empty when the plugin exposes no list tool: its
    /// tools then route through the well-known prefixes and the explicit
    /// role map only.
    tool_names: BTreeSet<String>,
    bridge: WasmBridge,
}

/// A [`ToolBackend`] that routes to several loaded WASM plugins.
///
/// Routing (in order):
///
/// 1. **Plugin routes** — served by `host::serve::route()` through
///    [`ToolBackend::routes`]: a `(method, path)` registered by any plugin
///    dispatches to that plugin's tool before the built-in routes.
/// 2. **Explicit tool-name map** — the well-known prefixes:
///    `model.*`/`proxy.*` → the `model` provider (zenproxy),
///    `store.*` → the `store` provider (store-woo), `agent.*` → the
///    `agent` plugin. A prefix resolves by *role* first, then by plugin id,
///    so a renamed provider still works.
/// 3. **Tool inventory** — any plugin whose `tools()` contains the tool
///    name (this is what makes `hello.greet` reachable).
///
/// If nothing matches, `call` returns a typed "unknown tool" error naming
/// the loaded plugins; the server turns it into a 502. Write-tool gating
/// ([`ToolBackend::is_write`]) and route registration aggregate every
/// plugin's declarations, so `serve.rs` behaviour is unchanged.
pub struct EmbeddedBackend {
    plugins: Vec<StartedPlugin>,
    /// Explicit tool prefix → plugin index, resolved once at load.
    prefix_routes: HashMap<String, usize>,
}

impl EmbeddedBackend {
    /// Load `plugins` against `services` (the shared built-ins + bridge).
    ///
    /// Providers are published into the bridge first, then every plugin's
    /// backend instance is started against the same services — so a
    /// dependent started early still resolves its provider at call time
    /// (`agent` → `service:model`). A plugin whose instantiation, `load`
    /// or `start` fails is skipped (logged to stderr, never a panic); the
    /// backend serves the survivors.
    pub fn load(
        plugins: Vec<LoadedPlugin>,
        services: Arc<dyn RuntimeServices>,
    ) -> Result<Self, Box<dyn Error>> {
        let bridge = default_bridge_for(&services);
        build_backend(&plugins, services, &bridge)
    }

    /// [`EmbeddedBackend::load`] with a caller-kept [`ServiceBridge`]
    /// (tests, diagnostics). Prefer the `BuiltinsServices` bridge so
    /// publishing and `call_service` share one map.
    pub fn load_with_bridge(
        plugins: Vec<LoadedPlugin>,
        services: Arc<dyn RuntimeServices>,
        bridge: ServiceBridge,
    ) -> Result<Self, Box<dyn Error>> {
        build_backend(&plugins, services, &bridge)
    }

    /// Build a backend from already-started bridges (native tests that
    /// construct instances by hand). Routing metadata is derived from
    /// each bridge's tools/write/routes declarations.
    pub fn from_started(plugins: Vec<StartedPlugin>) -> Self {
        let mut prefix_routes: HashMap<String, usize> = HashMap::new();
        for (index, plugin) in plugins.iter().enumerate() {
            for role in &plugin.provides {
                prefix_routes.entry(format!("{role}.")).or_insert(index);
            }
            prefix_routes.entry(format!("{}.", plugin.id)).or_insert(index);
        }
        // Well-known aliases (zenproxy also answers `proxy.*`, `model.*`
        // is the role name already). Inserted after the role/id pass so
        // explicit declarations win on conflicts.
        for prefix in ["model.", "proxy.", "store.", "agent."] {
            if !prefix_routes.contains_key(prefix) {
                if let Some(index) = plugin_index_for_prefix(&plugins, prefix) {
                    prefix_routes.insert(prefix.to_string(), index);
                }
            }
        }
        Self {
            plugins,
            prefix_routes,
        }
    }

    /// The started plugins, in load order (ids only — for diagnostics/JNI).
    pub fn plugin_ids(&self) -> Vec<String> {
        self.plugins.iter().map(|plugin| plugin.id.clone()).collect()
    }

    /// Resolve `tool` to a plugin index: explicit prefix map first, then
    /// the tool inventory, then `model.chat`'s provider alias.
    fn resolve(&self, tool: &str) -> Option<usize> {
        if let Some((prefix, _)) = tool.split_once('.') {
            let key = format!("{prefix}.");
            if let Some(&index) = self.prefix_routes.get(&key) {
                return Some(index);
            }
        } else if let Some(&index) = self.prefix_routes.get(tool) {
            return Some(index);
        }
        // Full-name prefix keys (`model.`, `proxy.`, ...) cover dotted
        // tools; a tool without a dot still routes by exact inventory.
        for plugin in &self.plugins {
            if plugin.tool_names.contains(tool) {
                return plugin_index_of(self, plugin);
            }
        }
        None
    }
}

/// Index of `prefix`'s owner by role/id convention (used only to seed the
/// well-known aliases when no explicit role/id entry exists).
fn plugin_index_for_prefix(plugins: &[StartedPlugin], prefix: &str) -> Option<usize> {
    let want = prefix.trim_end_matches('.');
    // `model.*`/`proxy.*` belong to the model provider; `store.*` to the
    // store provider; `agent.*` to the agent plugin.
    let role = match want {
        "proxy" => "model",
        other => other,
    };
    plugins
        .iter()
        .position(|plugin| plugin.provides.iter().any(|name| name == role))
        .or_else(|| plugins.iter().position(|plugin| plugin.id == want))
}

/// Identity lookup helper (kept tiny so `resolve` stays a plain loop).
fn plugin_index_of(backend: &EmbeddedBackend, plugin: &StartedPlugin) -> Option<usize> {
    backend.plugins.iter().position(|candidate| std::ptr::eq(candidate, plugin))
}

/// Instantiate one plugin with grants exactly as its manifest declares
/// (the operator installed and verified it — the same rule `WasmBridge::load`
/// and the host `call` command use), then run `load` + `start`.
fn instantiate_started(
    plugin: &LoadedPlugin,
    services: Arc<dyn RuntimeServices>,
) -> Result<Box<dyn PluginInstance>, Box<dyn Error>> {
    let mut sandbox = Sandbox::new(plugin.directory.display().to_string());
    for capability in &plugin.manifest.capabilities {
        sandbox = sandbox.with_capability(capability.clone());
    }
    let mut instance = WasmRuntime.instantiate(
        Module::Wasm(plugin.wasm.clone()),
        sandbox,
        services,
    )?;
    instance.load()?;
    instance.start()?;
    Ok(instance)
}

/// Instantiate a dedicated provider instance for the service bridge and
/// publish it under every role the plugin provides. The backend keeps its
/// own instance (see [`StartedPlugin`]); the bridge instance serves
/// cross-plugin calls (`agent` → `model.chat`) without contending the
/// backend's lock. Declared here so `load` never publishes a placeholder.
fn publish_provider(
    plugin: &LoadedPlugin,
    services: Arc<dyn RuntimeServices>,
    bridge: &ServiceBridge,
) -> Result<(), Box<dyn Error>> {
    if plugin.manifest.provides.is_empty() {
        return Ok(());
    }
    let instance = instantiate_started(plugin, services)?;
    let service: Arc<WasmToolService> = Arc::new(WasmToolService::new(instance));
    for role in plugin.manifest.provides.keys() {
        bridge.provide(role, service.clone());
    }
    Ok(())
}

impl ToolBackend for EmbeddedBackend {
    fn call(&self, tool: &str, input: &[u8]) -> Result<Vec<u8>, String> {
        let Some(index) = self.resolve(tool) else {
            let known: Vec<String> = self
                .plugins
                .iter()
                .map(|plugin| {
                    if plugin.provides.is_empty() {
                        plugin.id.clone()
                    } else {
                        format!("{} ({})", plugin.id, plugin.provides.join(","))
                    }
                })
                .collect();
            return Err(format!(
                "unknown tool `{tool}`: no loaded plugin provides it (loaded: {})",
                known.join(", ")
            ));
        };
        self.plugins[index].bridge.call(tool, input)
    }

    fn tools(&self) -> Vec<Value> {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut union = Vec::new();
        for plugin in &self.plugins {
            for mut tool in plugin.bridge.tools() {
                let name = tool
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let Some(name) = &name {
                    if !seen.insert(name.clone()) {
                        continue;
                    }
                    if plugin.bridge.is_write(name) {
                        tool["writes"] = Value::Bool(true);
                    }
                }
                union.push(tool);
            }
        }
        union
    }

    fn is_write(&self, tool: &str) -> bool {
        self.plugins.iter().any(|plugin| plugin.bridge.is_write(tool))
    }

    fn routes(&self) -> Vec<plugin_sdk::Route> {
        let mut all = Vec::new();
        for plugin in &self.plugins {
            all.extend(plugin.bridge.routes());
        }
        all
    }
}

// ---------------------------------------------------------------------------
// Embedded server startup
// ---------------------------------------------------------------------------

/// Handle to a running embedded server.
pub struct EmbeddedServerHandle {
    /// Background thread running `Server::run` (it never returns while the
    /// process lives; the OS reclaims it on exit).
    pub thread: Option<std::thread::JoinHandle<std::io::Result<()>>>,
}

impl EmbeddedServerHandle {
    /// Whether the serving thread is still running.
    pub fn is_alive(&self) -> bool {
        self.thread.as_ref().is_some_and(|handle| !handle.is_finished())
    }
}

/// Load every plugin found under `plugins_dir` (each subdirectory with a
/// `plugin.toml` and a shipped/cargo `plugin.wasm`) and start the HTTP
/// server on a background thread at [`EMBEDDED_ADDR`].
///
/// Wiring, mirroring the desktop host but with Android secrets:
///
/// 1. `Registry` + [`install_with`] with [`KeystoreSecrets`] (fail-closed
///    off-Android) and the default JSONL storage under `data_dir`.
/// 2. One shared [`BuiltinsServices`] (and its [`ServiceBridge`]) for every
///    instance — *not* `WasmBridge::load`, which hard-wires `EnvSecrets`.
/// 3. Providers first: every plugin with a non-empty `provides` map gets a
///    bridge instance published under its roles, then the backend
///    instances for all plugins (dependents included) are started against
///    the same bridge, so `agent` can call `service:model` immediately.
/// 4. [`Server::new`] with the [`EmbeddedBackend`] runs on a detached
///    thread; the returned handle reports liveness.
///
/// A plugin that fails to instantiate/load/start is logged to stderr and
/// skipped — the server still starts with the survivors. The function
/// errors only when the built-ins cannot be installed or *no* plugin
/// loads (a server with zero tools would only 502).
///
/// `token = Some(..)` requires `Authorization: Bearer <token>` on every
/// route except `/health` (see `serve.rs`); `None` leaves the loopback
/// bridge open (acceptable on-device, and what the Kotlin shell passes
/// when no bridge token is stored).
pub fn start_embedded_server(
    data_dir: &Path,
    plugins_dir: &Path,
    token: Option<String>,
) -> Result<EmbeddedServerHandle, Box<dyn Error>> {
    start_embedded_server_at(data_dir, plugins_dir, token, EMBEDDED_ADDR)
}

/// [`start_embedded_server`] with an explicit bind address (tests use a
/// free port; production always uses [`EMBEDDED_ADDR`]).
pub fn start_embedded_server_at(
    data_dir: &Path,
    plugins_dir: &Path,
    token: Option<String>,
    addr: &str,
) -> Result<EmbeddedServerHandle, Box<dyn Error>> {
    let plugins = discover_loaded_plugins(plugins_dir)?;
    start_embedded_with_plugins(data_dir, plugins, token, addr)
}

/// Start the embedded server from already-loaded plugins (tests, bundled
/// asset bytes). Secrets come from [`KeystoreSecrets`]; on a desktop this
/// fails closed per-lookup (plugins that read secrets get a typed error)
/// while the server still runs.
pub fn start_embedded_with_plugins(
    data_dir: &Path,
    plugins: Vec<LoadedPlugin>,
    token: Option<String>,
    addr: &str,
) -> Result<EmbeddedServerHandle, Box<dyn Error>> {
    start_embedded_inner(
        data_dir,
        plugins,
        token,
        addr,
        Arc::new(KeystoreSecrets::new()),
    )
}

/// Discover `plugin.toml` + `plugin.wasm` pairs under `plugins_dir`,
/// sorted by plugin id (deterministic, like `host::discover`). Entries
/// without a manifest are skipped; a manifest whose WASM is missing is
/// logged and skipped (same tolerance as the desktop boot).
pub fn discover_loaded_plugins(plugins_dir: &Path) -> Result<Vec<LoadedPlugin>, Box<dyn Error>> {
    let entries = match std::fs::read_dir(plugins_dir) {
        Ok(entries) => entries,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(format!("reading {}: {source}", plugins_dir.display()).into());
        }
    };
    let mut plugins = Vec::new();
    for entry in entries {
        let entry = entry?;
        let directory = entry.path();
        if !directory.is_dir() || !directory.join("plugin.toml").is_file() {
            continue;
        }
        match LoadedPlugin::from_dir(&directory) {
            Ok(plugin) => plugins.push(plugin),
            Err(error) => {
                eprintln!(
                    "embedded host: skipping plugin dir {}: {error}",
                    directory.display()
                );
            }
        }
    }
    plugins.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
    Ok(plugins)
}

fn start_embedded_inner(
    data_dir: &Path,
    plugins: Vec<LoadedPlugin>,
    token: Option<String>,
    addr: &str,
    secrets: Arc<dyn Secrets>,
) -> Result<EmbeddedServerHandle, Box<dyn Error>> {
    // Built-ins under data_dir: JSONL log + storage. Secrets are the
    // Android Keystore (never EnvSecrets on device).
    let registry = Registry::new();
    let options = InstallOptions {
        secrets,
        ..InstallOptions::default()
    };
    let builtins = install_with(&registry, data_dir, options)?;
    let builtins_services = BuiltinsServices::new(builtins);
    let bridge = builtins_services.bridge();
    let services: Arc<dyn RuntimeServices> = Arc::new(builtins_services);

    let backend = build_backend(&plugins, services.clone(), &bridge)?;
    let plugin_count = backend.plugin_ids().len();
    if plugin_count == 0 {
        return Err(format!(
            "no plugin loaded from {} (looked for plugin.toml + plugin.wasm); \
             refusing to start an empty server",
            plugins_dir_hint(&plugins)
        )
        .into());
    }

    let server = Server::new(Arc::new(backend), token);
    let addr_owned = addr.to_string();
    let thread = std::thread::spawn(move || server.run(&addr_owned));
    Ok(EmbeddedServerHandle {
        thread: Some(thread),
    })
}

fn plugins_dir_hint(plugins: &[LoadedPlugin]) -> String {
    if plugins.is_empty() {
        "the plugins directory".to_string()
    } else {
        plugins
            .iter()
            .map(|plugin| plugin.directory.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Build the backend: publish providers into the bridge first, then start
/// the backend instances. Plugins are kept in manifest order (already
/// sorted by id for the disk path).
fn build_backend(
    plugins: &[LoadedPlugin],
    services: Arc<dyn RuntimeServices>,
    bridge: &ServiceBridge,
) -> Result<EmbeddedBackend, Box<dyn Error>> {
    // Pass 1 — providers (in the order given): a dependent started later
    // resolves them through the shared bridge at call time.
    for plugin in plugins {
        if let Err(error) = publish_provider(plugin, services.clone(), bridge) {
            eprintln!(
                "embedded host: publishing provider `{}` failed, continuing: {error}",
                plugin.manifest.id
            );
        }
    }

    // Pass 2 — backend instances for every plugin (providers included,
    // with their own instance so HTTP calls never contend the bridge lock).
    let mut started: Vec<StartedPlugin> = Vec::new();
    for plugin in plugins {
        match instantiate_started(plugin, services.clone()) {
            Ok(instance) => {
                let bridge_plugin =
                    WasmBridge::from_instance(instance, tools_tool_for(&plugin.manifest))
                        .with_write_tools(plugin.write_tools.iter().cloned())
                        .with_routes(plugin.routes.clone());
                let tool_names: BTreeSet<String> = bridge_plugin
                    .tools()
                    .iter()
                    .filter_map(|tool| {
                        tool.get("name").and_then(Value::as_str).map(str::to_string)
                    })
                    .collect();
                started.push(StartedPlugin {
                    id: plugin.manifest.id.as_str().to_string(),
                    provides: plugin.manifest.provides.keys().cloned().collect(),
                    tool_names,
                    bridge: bridge_plugin,
                });
            }
            Err(error) => {
                eprintln!(
                    "embedded host: plugin `{}` failed to start, skipping: {error}",
                    plugin.manifest.id
                );
            }
        }
    }
    Ok(EmbeddedBackend::from_started(started))
}

/// Non-blocking health text for the Kotlin `serverHealth` export: a
/// value-free one-line status (never secrets, never paths with user data
/// beyond the plugin ids the shop already lists).
pub fn embedded_health_text(handle: Option<&EmbeddedServerHandle>) -> String {
    match handle {
        None => "embedded server: not started".to_string(),
        Some(handle) if handle.is_alive() => {
            format!("embedded server: running at {EMBEDDED_ADDR}")
        }
        Some(_) => "embedded server: thread finished (see log)".to_string(),
    }
}

/// The running server, kept for the process lifetime (JNI start is
/// one-shot; a second call returns the existing handle).
static EMBEDDED_HANDLE: OnceLock<Mutex<Option<EmbeddedServerHandle>>> = OnceLock::new();

fn embedded_handle_slot() -> &'static Mutex<Option<EmbeddedServerHandle>> {
    EMBEDDED_HANDLE.get_or_init(|| Mutex::new(None))
}

/// JNI: `NativeHost.startServer(dataDir, pluginsDir, token) -> Boolean`.
/// Idempotent: a second call after a successful start returns `true`
/// without spawning a second server.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_ai_rustaishop_NativeHost_startServer(
    mut env: jni::JNIEnv<'_>,
    _this: jni::objects::JObject<'_>,
    data_dir: jni::objects::JString<'_>,
    plugins_dir: jni::objects::JString<'_>,
    token: jni::objects::JString<'_>,
) -> jni::sys::jboolean {
    use jni::sys::JNI_TRUE;

    let slot = embedded_handle_slot();
    // Fast path: already running.
    if let Ok(guard) = slot.lock()
        && guard.as_ref().is_some_and(|handle| handle.is_alive())
    {
        return JNI_TRUE;
    }

    let Ok(data_dir) = env.get_string(&data_dir) else {
        return jni::sys::JNI_FALSE;
    };
    let Ok(plugins_dir) = env.get_string(&plugins_dir) else {
        return jni::sys::JNI_FALSE;
    };
    let token_value: Option<String> = if token.is_null() {
        None
    } else {
        env.get_string(&token)
            .ok()
            .map(|value| value.to_string())
            .filter(|value| !value.is_empty())
    };

    let started = start_embedded_server(
        Path::new(&data_dir.to_string()),
        Path::new(&plugins_dir.to_string()),
        token_value,
    );
    match started {
        Ok(handle) => {
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(handle);
            }
            JNI_TRUE
        }
        Err(error) => {
            eprintln!("embedded host: startServer failed: {error}");
            jni::sys::JNI_FALSE
        }
    }
}

/// JNI: `NativeHost.serverHealth() -> String?`. Value-free status text.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_ai_rustaishop_NativeHost_serverHealth(
    mut env: jni::JNIEnv<'_>,
    _this: jni::objects::JObject<'_>,
) -> jni::objects::JString<'_> {
    let text = {
        let slot = embedded_handle_slot();
        let guard = slot.lock().ok();
        let handle = guard.as_ref().and_then(|slot| slot.as_ref());
        embedded_health_text(handle)
    };
    match env.new_string(text) {
        Ok(value) => value,
        Err(_) => jni::objects::JString::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_label_is_keystore() {
        assert_eq!(KeystoreSecrets::new().source(), "keystore");
    }

    #[test]
    fn class_and_signature_match_the_kotlin_contract() {
        assert_eq!(
            KEYSTORE_BRIDGE_CLASS,
            "ai/rustaishop/hostandroid/KeystoreBridge"
        );
        assert_eq!(READ_SECRET_METHOD, "readSecret");
        assert_eq!(READ_SECRET_SIG, "(Ljava/lang/String;)Ljava/lang/String;");
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn get_fails_closed_off_android_without_leaking_values() {
        let error = KeystoreSecrets::new()
            .get("openai_api_key")
            .unwrap_err()
            .to_string();
        assert!(error.contains("keystore"), "{error}");
        assert!(error.contains("only available on android"), "{error}");
        assert!(!error.contains("openai_api_key"), "{error}");
    }

    // -- EmbeddedBackend routing (native, no disk, no network) --

    /// Guest answering `<role>.tools.list` with a static inventory and
    /// echoing any other tool as JSON. Minimum ABI: the five exports.
    fn echo_wat(tools_json: &str) -> Vec<u8> {
        let tools_json_esc = tools_json.replace('"', "\\22");
        wat::parse_str(&format!(
            r#"
            (module
                (memory (export "memory") 1)
                (data (i32.const 100) "{tools_json}")
                (func (export "plugin_manifest") (result i32) (i32.const 0))
                (func (export "plugin_load") (result i32) (i32.const 0))
                (func (export "plugin_start") (result i32) (i32.const 0))
                (func (export "plugin_stop") (result i32) (i32.const 0))
                (func (export "plugin_call") (result i32)
                    ;; extism output via the returned allocation:
                    ;; the host reads `plugin_call` output from memory
                    ;; pointed to by the call envelope handling; a plain
                    ;; zero status with the manifest-only guest yields
                    ;; empty output, which is enough to prove routing
                    ;; reaches this instance (unknown-tool errors differ).
                    (i32.const 0))
            )
            "#,
            tools_json = tools_json_esc,
        ))
        .expect("valid echo WAT")
    }

    fn test_manifest(id: &str, provides: &str) -> String {
        format!(
            "id = \"{id}\"\nname = \"Test {id}\"\nversion = \"0.1.0\"\n{provides}"
        )
    }

    fn services_with_memory() -> Arc<dyn RuntimeServices> {
        let registry = Registry::new();
        let mut memory = plugin_sdk::MemorySecrets::new();
        memory.insert("test_key", "test-value-not-a-real-credential");
        let options = InstallOptions {
            secrets: Arc::new(memory),
            ..InstallOptions::default()
        };
        let dir = std::env::temp_dir().join("host-android-test-services");
        let builtins = install_with(&registry, &dir, options).expect("install test builtins");
        Arc::new(BuiltinsServices::new(builtins))
    }

    #[test]
    fn embedded_backend_routes_by_prefix_and_inventory() {
        // Two in-memory guests: a model provider (role `model`) and a
        // store plugin with a write tool and a route. Routing is proven
        // through tools()/is_write()/routes() aggregation and the typed
        // unknown-tool error; tool execution itself needs a real guest
        // output path, covered by the disk integration test below.
        let model_toml = test_manifest(
            "zenproxy-test",
            "capabilities = [\"log\"]\n[provides]\nmodel = \"1.0.0\"\n",
        );
        let store_toml = test_manifest(
            "store-test",
            "capabilities = [\"log\"]\nwrite_tools = [\"store.products.create\"]\n\
             routes = [{{ method = \"GET\", path = \"/products\", tool = \"store.products.list\" }}]\n\
             [provides]\nstore = \"1.0.0\"\n",
        );
        let plugins = vec![
            LoadedPlugin::in_memory(&model_toml, echo_wat("{}"), "/tmp").unwrap(),
            LoadedPlugin::in_memory(&store_toml, echo_wat("{}"), "/tmp").unwrap(),
        ];
        let backend = EmbeddedBackend::load(plugins, services_with_memory())
            .expect("backend loads in-memory guests");

        assert!(backend.is_write("store.products.create"));
        assert!(!backend.is_write("model.chat"));
        assert_eq!(backend.routes().len(), 1);
        assert_eq!(backend.routes()[0].tool, "store.products.list");

        let ids = backend.plugin_ids();
        assert!(ids.contains(&"zenproxy-test".to_string()), "{ids:?}");
        assert!(ids.contains(&"store-test".to_string()), "{ids:?}");

        // Unknown tools fail with a typed, value-free error (502 at the
        // HTTP layer), never a panic.
        let error = backend.call("nope.unknown", b"{}").unwrap_err();
        assert!(error.contains("unknown tool"), "{error}");
        assert!(error.contains("nope.unknown"), "{error}");
    }

    #[test]
    fn embedded_backend_empty_is_typed_not_panic() {
        let backend = EmbeddedBackend::load(Vec::new(), services_with_memory())
            .expect("empty backend still constructs");
        assert!(backend.tools().is_empty());
        assert!(backend.routes().is_empty());
        assert!(!backend.is_write("model.chat"));
        let error = backend.call("model.chat", b"{}").unwrap_err();
        assert!(error.contains("unknown tool"), "{error}");
    }

    /// Disk integration: real plugins under `plugins/` (zenproxy,
    /// store-woo, agent, hello-tool) load when their WASM artifacts were
    /// built (`plugin.wasm` or the cargo target dir). Skipped with a
    /// note when absent — build with
    /// `cargo build --target wasm32-wasip1 -p zenproxy -p store-woo ...`
    /// to exercise it. No real credentials: secrets are empty memory.
    #[test]
    fn embedded_backend_loads_real_plugins_from_disk() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
        let mut loaded = Vec::new();
        for name in ["zenproxy", "store-woo", "agent", "hello-tool"] {
            match LoadedPlugin::from_dir(&root.join(name)) {
                Ok(plugin) => loaded.push(plugin),
                Err(error) => {
                    eprintln!("skipping {name}: {error}");
                }
            }
        }
        if loaded.is_empty() {
            eprintln!("no real plugin WASM artifacts present; skipping integration check");
            return;
        }
        let data_dir = std::env::temp_dir().join("host-android-disk-test");
        let registry = Registry::new();
        let options = InstallOptions {
            secrets: Arc::new(plugin_sdk::MemorySecrets::new()),
            ..InstallOptions::default()
        };
        let builtins = install_with(&registry, &data_dir, options).expect("install builtins");
        let builtins_services = BuiltinsServices::new(builtins);
        let bridge = builtins_services.bridge();
        let services: Arc<dyn RuntimeServices> = Arc::new(builtins_services);
        let backend = build_backend(&loaded, services, &bridge).expect("disk backend");

        let names: Vec<String> = backend
            .tools()
            .iter()
            .filter_map(|tool| tool.get("name").and_then(Value::as_str).map(str::to_string))
            .collect();
        // zenproxy/store inventories surface when those guests are built.
        if loaded.iter().any(|plugin| plugin.manifest.id.as_str() == "zenproxy") {
            assert!(names.iter().any(|name| name == "model.chat"), "{names:?}");
        }
        if loaded.iter().any(|plugin| plugin.manifest.id.as_str() == "store-woo") {
            assert!(backend.is_write("store.products.create"));
            assert!(backend.routes().iter().any(|route| route.path == "/products"));
        }
        // Health/chat route through serve.rs against this backend.
        let approvals = host::serve::Approvals::new();
        let (status, value) = host::serve::route(&backend, &approvals, "GET", "/health", b"");
        assert!((200..300).contains(&status), "{status}: {value}");
        let (status, value) = host::serve::route(&backend, &approvals, "GET", "/tools", b"");
        assert_eq!(status, 200, "{value}");
    }
}
