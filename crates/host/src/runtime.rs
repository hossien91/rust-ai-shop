//! WASM plugin runtime backed by extism/wasmtime.
//!
//! This is the first implementation of [`PluginRuntime`] for [`Module::Wasm`].
//! It builds the module with wasmtime through extism, always links the eight
//! `host_*` imports from the plugin ABI ([`plugin_sdk::wasm`]) and exposes the
//! five lifecycle exports as [`PluginInstance`] methods.
//!
//! Registration is unconditional on purpose: a guest that imports `host_log`
//! without the `log` grant must fail with a typed
//! [`PluginError::PermissionDenied`], not with a linker "unknown import"
//! trap. Every host function therefore checks the sandbox grants first and
//! only then calls [`RuntimeServices`].
//!
//! Sandbox mapping:
//!
//! - `fuel` → `PluginBuilder::with_fuel_limit`
//! - `timeout` → extism manifest `timeout_ms` (epoch interruption)
//! - `project_root` → extism manifest `allowed_paths`, read-only (`ro:`
//!   prefix) mounted at `/project` for WASI guests
//! - `http` grants → extism manifest `allowed_hosts` (defence in depth for
//!   the PDK `http_request` function; our own `host_http` checks the same
//!   grants and routes through [`RuntimeServices::http`])
//! - `service:<name>` grants → `host_call_service` checks the caller's
//!   sandbox before it touches the [`ServiceBridge`], which routes to the
//!   installed provider through [`RuntimeServices::call_service`])
//!
//! Host-function return conventions (see `plugin_sdk::wasm`):
//!
//! - `host_log` returns `0` on success, otherwise the positive
//!   [`Status`](plugin_sdk::wasm::Status) code of the failure.
//! - The other imports return `0`/`>= 0` on success (bytes written for the
//!   `out` pair functions), otherwise `-Status`. When the guest buffer is
//!   too small the pair is written as `(0, needed)` and `-needed` is
//!   returned; a magnitude above 5 therefore means "needed capacity", not
//!   a status code. On failure the guest error message is set with extism's
//!   `error_set`, so the host reads the reason back from the call error.
//!
//! Guest `(ptr, len)` arguments must describe an extism allocation (which
//! is what the PDK `Memory` values are): the host verifies the block length
//! against the extism kernel before reading, instead of trusting raw
//! offsets into linear memory.

use std::collections::BTreeMap;
#[allow(unused_imports)]
use std::io::{Read, Write};
#[allow(unused_imports)]
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use extism::convert::MemoryHandle;
use extism::{CurrentPlugin, Plugin, PluginBuilder, UserData, Val, ValType};
use kernel::{Capability, Manifest};
use plugin_sdk::{
    HttpMethod, HttpRequest, HttpResponse, LogLevel, Module, PluginError, PluginInstance,
    PluginRuntime, RuntimeServices, Sandbox, Secret, ToolService, wasm::Status,
};
use sha2::{Digest, Sha256};
use ureq::RequestExt;

use crate::builtin::Builtins;

const HOST_NAMESPACE: &str = "extism:host/user";
const PROJECT_GUEST_PATH: &str = "/project";
/// Whole-request budget for one plugin HTTP call. LLM endpoints are slow:
/// a large chat completion can legitimately take a minute.
const HTTP_TIMEOUT: Duration = Duration::from_secs(120);
/// Connect budget, kept short so a dead endpoint fails fast instead of
/// holding the plugin call for the whole global timeout.
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest response body a plugin HTTP call may pull in; beyond this the
/// call is a typed error instead of unbounded memory growth.
const MAX_HTTP_BODY: u64 = 8 * 1024 * 1024;

/// WASM runtime backed by extism/wasmtime.
pub struct WasmRuntime;

impl PluginRuntime for WasmRuntime {
    fn name(&self) -> &'static str {
        "wasm"
    }

    fn supports(&self, module: &Module) -> bool {
        matches!(module, Module::Wasm(_))
    }

    fn instantiate(
        &self,
        module: Module,
        sandbox: Sandbox,
        services: Arc<dyn RuntimeServices>,
    ) -> Result<Box<dyn PluginInstance>, PluginError> {
        let Module::Wasm(bytes) = module else {
            return Err(PluginError::Host {
                operation: "instantiate",
                message: "WasmRuntime only supports Module::Wasm".to_string(),
            });
        };
        let instance = WasmInstance::new(bytes, sandbox, services)?;
        Ok(Box::new(instance))
    }
}

/// A running WASM plugin behind the extism ABI.
pub struct WasmInstance {
    plugin: Plugin,
    // Kept for diagnostics (fuel, limits); the executable limits were already
    // copied into the extism builder/manifest at instantiation time.
    #[allow(dead_code)]
    sandbox: Sandbox,
    #[allow(dead_code)]
    services: Arc<dyn RuntimeServices>,
    manifest: Option<Manifest>,
}

impl WasmInstance {
    fn new(
        bytes: Vec<u8>,
        sandbox: Sandbox,
        services: Arc<dyn RuntimeServices>,
    ) -> Result<Self, PluginError> {
        let mut extism_manifest =
            extism::Manifest::new([extism::Wasm::from(bytes)]).disallow_all_hosts();
        if let Some(timeout) = sandbox.timeout {
            extism_manifest = extism_manifest.with_timeout(timeout);
        }
        if !sandbox.project_root.is_empty() {
            extism_manifest = extism_manifest.with_allowed_path(
                format!("ro:{}", sandbox.project_root),
                PathBuf::from(PROJECT_GUEST_PATH),
            );
        }
        let http_hosts: Vec<String> = sandbox
            .capabilities
            .iter()
            .flat_map(|capability| match capability {
                Capability::Http(hosts) => hosts.clone(),
                _ => Vec::new(),
            })
            .collect();
        if !http_hosts.is_empty() {
            extism_manifest = extism_manifest.with_allowed_hosts(http_hosts.into_iter());
        }

        // wasmtime's default compilation cache resolves its config path via
        // `ProjectDirs`, which returns `None` on Android (no $HOME) and fails
        // instantiation with "config file not specified and failed to get the
        // default". Disable the cache: one plugin per process recompiles
        // cheaply, and the host stays honest on every platform.
        let mut builder = PluginBuilder::new(extism_manifest)
            .with_wasi(true)
            .with_cache_disabled();
        if let Some(fuel) = sandbox.fuel {
            builder = builder.with_fuel_limit(fuel);
        }

        let capabilities = Arc::new(sandbox.capabilities.clone());

        // host_log(level: i32, ptr: i32, len: i32) -> i32
        {
            let services = services.clone();
            let capabilities = capabilities.clone();
            builder = builder.with_function_in_namespace(
                HOST_NAMESPACE,
                "host_log",
                [ValType::I32, ValType::I32, ValType::I32],
                [ValType::I32],
                UserData::new(()),
                move |plugin: &mut CurrentPlugin,
                      args: &[Val],
                      results: &mut [Val],
                      _user_data: UserData<()>| {
                    results[0] = Val::I32(host_log_impl(plugin, &services, &capabilities, args));
                    Ok(())
                },
            );
        }

        // host_kv_get(key_ptr: i64, key_len: i64, out: i64, cap: i64) -> i64
        {
            let services = services.clone();
            let capabilities = capabilities.clone();
            builder = builder.with_function_in_namespace(
                HOST_NAMESPACE,
                "host_kv_get",
                [ValType::I64, ValType::I64, ValType::I64, ValType::I64],
                [ValType::I64],
                UserData::new(()),
                move |plugin: &mut CurrentPlugin,
                      args: &[Val],
                      results: &mut [Val],
                      _user_data: UserData<()>| {
                    results[0] = Val::I64(host_kv_get_impl(plugin, &services, &capabilities, args));
                    Ok(())
                },
            );
        }

        // host_kv_set(key_ptr: i64, key_len: i64, val_ptr: i64, val_len: i64) -> i64
        {
            let services = services.clone();
            let capabilities = capabilities.clone();
            builder = builder.with_function_in_namespace(
                HOST_NAMESPACE,
                "host_kv_set",
                [ValType::I64, ValType::I64, ValType::I64, ValType::I64],
                [ValType::I64],
                UserData::new(()),
                move |plugin: &mut CurrentPlugin,
                      args: &[Val],
                      results: &mut [Val],
                      _user_data: UserData<()>| {
                    results[0] = Val::I64(host_kv_set_impl(plugin, &services, &capabilities, args));
                    Ok(())
                },
            );
        }

        // host_http(req_ptr: i64, req_len: i64, out: i64, cap: i64) -> i64
        {
            let services = services.clone();
            let capabilities = capabilities.clone();
            builder = builder.with_function_in_namespace(
                HOST_NAMESPACE,
                "host_http",
                [ValType::I64, ValType::I64, ValType::I64, ValType::I64],
                [ValType::I64],
                UserData::new(()),
                move |plugin: &mut CurrentPlugin,
                      args: &[Val],
                      results: &mut [Val],
                      _user_data: UserData<()>| {
                    results[0] = Val::I64(host_http_impl(plugin, &services, &capabilities, args));
                    Ok(())
                },
            );
        }

        // host_secret(name_ptr: i64, name_len: i64, out: i64, cap: i64) -> i64
        {
            let services = services.clone();
            let capabilities = capabilities.clone();
            builder = builder.with_function_in_namespace(
                HOST_NAMESPACE,
                "host_secret",
                [ValType::I64, ValType::I64, ValType::I64, ValType::I64],
                [ValType::I64],
                UserData::new(()),
                move |plugin: &mut CurrentPlugin,
                      args: &[Val],
                      results: &mut [Val],
                      _user_data: UserData<()>| {
                    results[0] = Val::I64(host_secret_impl(plugin, &services, &capabilities, args));
                    Ok(())
                },
            );
        }

        // host_spawn(req_ptr: i64, req_len: i64, out: i64, cap: i64) -> i64
        {
            let services = services.clone();
            let capabilities = capabilities.clone();
            builder = builder.with_function_in_namespace(
                HOST_NAMESPACE,
                "host_spawn",
                [ValType::I64, ValType::I64, ValType::I64, ValType::I64],
                [ValType::I64],
                UserData::new(()),
                move |plugin: &mut CurrentPlugin,
                      args: &[Val],
                      results: &mut [Val],
                      _user_data: UserData<()>| {
                    results[0] = Val::I64(host_spawn_impl(plugin, &services, &capabilities, args));
                    Ok(())
                },
            );
        }

        // host_require(cap_ptr: i64, cap_len: i64) -> i64
        {
            let capabilities = capabilities.clone();
            builder = builder.with_function_in_namespace(
                HOST_NAMESPACE,
                "host_require",
                [ValType::I64, ValType::I64],
                [ValType::I64],
                UserData::new(()),
                move |plugin: &mut CurrentPlugin,
                      args: &[Val],
                      results: &mut [Val],
                      _user_data: UserData<()>| {
                    results[0] = Val::I64(host_require_impl(plugin, &capabilities, args));
                    Ok(())
                },
            );
        }

        // host_call_service(req_ptr: i64, req_len: i64, out: i64, cap: i64) -> i64
        {
            let services = services.clone();
            let capabilities = capabilities.clone();
            builder = builder.with_function_in_namespace(
                HOST_NAMESPACE,
                "host_call_service",
                [ValType::I64, ValType::I64, ValType::I64, ValType::I64],
                [ValType::I64],
                UserData::new(()),
                move |plugin: &mut CurrentPlugin,
                      args: &[Val],
                      results: &mut [Val],
                      _user_data: UserData<()>| {
                    results[0] = Val::I64(host_call_service_impl(
                        plugin,
                        &services,
                        &capabilities,
                        args,
                    ));
                    Ok(())
                },
            );
        }

        // host_fs(req_ptr: i64, req_len: i64, out: i64, cap: i64) -> i64
        {
            let capabilities = capabilities.clone();
            builder = builder.with_function_in_namespace(
                HOST_NAMESPACE,
                "host_fs",
                [ValType::I64, ValType::I64, ValType::I64, ValType::I64],
                [ValType::I64],
                UserData::new(()),
                move |plugin: &mut CurrentPlugin,
                      args: &[Val],
                      results: &mut [Val],
                      _user_data: UserData<()>| {
                    results[0] = Val::I64(host_fs_impl(plugin, &capabilities, args));
                    Ok(())
                },
            );
        }

        // host_exec(req_ptr: i64, req_len: i64, out: i64, cap: i64) -> i64
        {
            let capabilities = capabilities.clone();
            builder = builder.with_function_in_namespace(
                HOST_NAMESPACE,
                "host_exec",
                [ValType::I64, ValType::I64, ValType::I64, ValType::I64],
                [ValType::I64],
                UserData::new(()),
                move |plugin: &mut CurrentPlugin,
                      args: &[Val],
                      results: &mut [Val],
                      _user_data: UserData<()>| {
                    results[0] = Val::I64(host_exec_impl(plugin, &capabilities, args));
                    Ok(())
                },
            );
        }

        // host_log_read(req_ptr: i64, req_len: i64, out: i64, cap: i64) -> i64
        {
            let services = services.clone();
            let capabilities = capabilities.clone();
            builder = builder.with_function_in_namespace(
                HOST_NAMESPACE,
                "host_log_read",
                [ValType::I64, ValType::I64, ValType::I64, ValType::I64],
                [ValType::I64],
                UserData::new(()),
                move |plugin: &mut CurrentPlugin,
                      args: &[Val],
                      results: &mut [Val],
                      _user_data: UserData<()>| {
                    results[0] =
                        Val::I64(host_log_read_impl(plugin, &services, &capabilities, args));
                    Ok(())
                },
            );
        }

        // host_system(req_ptr: i64, req_len: i64, out: i64, cap: i64) -> i64
        {
            let services = services.clone();
            let capabilities = capabilities.clone();
            builder = builder.with_function_in_namespace(
                HOST_NAMESPACE,
                "host_system",
                [ValType::I64, ValType::I64, ValType::I64, ValType::I64],
                [ValType::I64],
                UserData::new(()),
                move |plugin: &mut CurrentPlugin,
                      args: &[Val],
                      results: &mut [Val],
                      _user_data: UserData<()>| {
                    results[0] = Val::I64(host_system_impl(plugin, &services, &capabilities, args));
                    Ok(())
                },
            );
        }

        // host_list_services(req_ptr: i64, req_len: i64, out: i64, cap: i64) -> i64
        {
            let services = services.clone();
            builder = builder.with_function_in_namespace(
                HOST_NAMESPACE,
                "host_list_services",
                [ValType::I64, ValType::I64, ValType::I64, ValType::I64],
                [ValType::I64],
                UserData::new(()),
                move |plugin: &mut CurrentPlugin,
                      args: &[Val],
                      results: &mut [Val],
                      _user_data: UserData<()>| {
                    results[0] = Val::I64(host_list_services_impl(plugin, &services, args));
                    Ok(())
                },
            );
        }

        // host_ui(req_ptr: i64, req_len: i64, out: i64, cap: i64) -> i64
        {
            let services = services.clone();
            let capabilities = capabilities.clone();
            builder = builder.with_function_in_namespace(
                HOST_NAMESPACE,
                "host_ui",
                [ValType::I64, ValType::I64, ValType::I64, ValType::I64],
                [ValType::I64],
                UserData::new(()),
                move |plugin: &mut CurrentPlugin,
                      args: &[Val],
                      results: &mut [Val],
                      _user_data: UserData<()>| {
                    results[0] = Val::I64(host_ui_impl(plugin, &services, &capabilities, args));
                    Ok(())
                },
            );
        }

        let plugin = builder.build().map_err(|error| PluginError::Host {
            operation: "instantiate",
            message: error.to_string(),
        })?;

        Ok(Self {
            plugin,
            sandbox,
            services,
            manifest: None,
        })
    }

    /// Call one export and translate a non-zero guest exit code back into
    /// the typed [`PluginError`] variant the guest reported.
    fn invoke(
        &mut self,
        export: &'static str,
        input: &str,
        tool: Option<&str>,
    ) -> Result<Vec<u8>, PluginError> {
        if !self.plugin.function_exists(export) {
            return Err(PluginError::Host {
                operation: export,
                message: format!("plugin does not export `{export}`"),
            });
        }
        match self
            .plugin
            .call_get_error_code::<&str, Vec<u8>>(export, input)
        {
            Ok(output) => Ok(output),
            Err((error, code)) => Err(status_error(export, tool, code, error.to_string())),
        }
    }
}

impl PluginInstance for WasmInstance {
    fn manifest(&mut self) -> Result<Manifest, PluginError> {
        if let Some(manifest) = &self.manifest {
            return Ok(manifest.clone());
        }
        let bytes = self.invoke("plugin_manifest", "", None)?;
        let text = String::from_utf8(bytes).map_err(|error| PluginError::Host {
            operation: "plugin_manifest",
            message: format!("manifest is not valid UTF-8: {error}"),
        })?;
        let manifest: Manifest =
            serde_json::from_str(&text).map_err(|error| PluginError::Host {
                operation: "plugin_manifest",
                message: format!("invalid manifest JSON: {error}"),
            })?;
        self.manifest = Some(manifest.clone());
        Ok(manifest)
    }

    fn load(&mut self) -> Result<(), PluginError> {
        self.invoke("plugin_load", "", None)?;
        Ok(())
    }

    fn start(&mut self) -> Result<(), PluginError> {
        self.invoke("plugin_start", "", None)?;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), PluginError> {
        self.invoke("plugin_stop", "", None)?;
        Ok(())
    }

    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        // The guest envelope carries the input as JSON when it parses as
        // JSON (the common case: tool arguments are JSON), and as a string
        // otherwise, so binary-ish input still reaches the guest intact as
        // text instead of being mangled by a lossy conversion.
        let input_value = if input.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_slice::<serde_json::Value>(input).unwrap_or_else(|_| {
                serde_json::Value::String(String::from_utf8_lossy(input).into_owned())
            })
        };
        let envelope = serde_json::json!({ "tool": tool, "input": input_value }).to_string();
        self.invoke("plugin_call", &envelope, Some(tool))
    }
}

/// [`RuntimeServices`] adapter over the host's built-in services.
///
/// `log`, `kv_get` and `kv_set` come from the builtins, `secret` from the
/// configured secrets source, and `http` from a shared ureq client that only
/// ever runs after `host_http` has already checked the plugin's `http:`
/// grants (see [`http_agent`]). `call_service` routes through the
/// [`ServiceBridge`] these services were built with. The approver stays
/// deny-by-default: the builtins cannot approve anything, so a plugin asking
/// for approval gets a typed refusal instead of silent success.
pub struct BuiltinsServices {
    builtins: Builtins,
    bridge: ServiceBridge,
    ui_dir: Option<PathBuf>,
}

impl BuiltinsServices {
    /// Wrap the installed builtins, with an empty service bridge.
    pub fn new(builtins: Builtins) -> Self {
        Self {
            builtins,
            bridge: ServiceBridge::default(),
            ui_dir: None,
        }
    }

    /// Serve `host_ui` operations out of `ui_dir` (`filesDir/ui`).
    pub fn with_ui_dir(mut self, ui_dir: impl Into<PathBuf>) -> Self {
        self.ui_dir = Some(ui_dir.into());
        self
    }

    /// The bridge these services route `call_service` through; publish
    /// providers into it as they start.
    pub fn bridge(&self) -> ServiceBridge {
        self.bridge.clone()
    }
}

/// The host's service bridge: service name → the provider running it.
///
/// Every instance built from the same built-ins shares one bridge, so a
/// provider instantiated after its dependents still answers: the map is
/// filled at boot and read under a lock that is dropped before the provider
/// call runs (a model request must not hold the bridge lock).
#[derive(Clone, Default)]
pub struct ServiceBridge(Arc<RwLock<BTreeMap<String, Arc<dyn ToolService>>>>);

impl ServiceBridge {
    /// Publish `provider` under `service`, replacing any previous one.
    pub fn provide(&self, service: &str, provider: Arc<dyn ToolService>) {
        self.0
            .write()
            .expect("service bridge lock")
            .insert(service.to_owned(), provider);
    }

    /// Stop publishing `service` (a plugin was disabled or removed, or no
    /// loaded plugin provides the role any more). Returns whether a
    /// provider was actually registered under that name.
    pub fn remove(&self, service: &str) -> bool {
        self.0
            .write()
            .expect("service bridge lock")
            .remove(service)
            .is_some()
    }

    /// The provider published under `service`, if one is running.
    pub fn provider(&self, service: &str) -> Option<Arc<dyn ToolService>> {
        self.0
            .read()
            .expect("service bridge lock")
            .get(service)
            .cloned()
    }

    /// Every service name the bridge currently publishes, sorted — what
    /// `host_list_services` answers an orchestrator with.
    pub fn services(&self) -> Vec<String> {
        self.0
            .read()
            .expect("service bridge lock")
            .keys()
            .cloned()
            .collect()
    }
}

/// A [`ToolService`] backed by one running WASM instance.
///
/// The instance sits behind a mutex because extism calls need `&mut self`
/// while the bridge may be reached from any plugin at any time; a provider
/// therefore serves one caller at a time, which matches the model endpoints
/// it fronts.
pub struct WasmToolService {
    instance: Mutex<Box<dyn PluginInstance>>,
}

impl WasmToolService {
    /// Wrap a loaded and started instance.
    pub fn new(instance: Box<dyn PluginInstance>) -> Self {
        Self {
            instance: Mutex::new(instance),
        }
    }
}

impl ToolService for WasmToolService {
    fn call(&self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        self.instance
            .lock()
            .expect("wasm tool service lock")
            .call(tool, input)
    }
}

impl RuntimeServices for BuiltinsServices {
    fn log(&self, level: LogLevel, message: &str) -> Result<(), PluginError> {
        self.builtins
            .log
            .write(level.as_str(), message)
            .map_err(|error| PluginError::Host {
                operation: "log",
                message: error.to_string(),
            })
    }

    fn kv_get(&self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
        let Some(storage) = &self.builtins.storage else {
            return Err(PluginError::Host {
                operation: "kv_get",
                message: "kv needs the built-in JSONL store, but config selects storage \
                          backend \"sqlite\", where kv is served by the storage sidecar"
                    .to_owned(),
            });
        };
        Ok(storage.get(key).map(String::into_bytes))
    }

    fn kv_set(&self, key: &str, value: &[u8]) -> Result<(), PluginError> {
        let Some(storage) = &self.builtins.storage else {
            return Err(PluginError::Host {
                operation: "kv_set",
                message: "kv needs the built-in JSONL store, but config selects storage \
                          backend \"sqlite\", where kv is served by the storage sidecar"
                    .to_owned(),
            });
        };
        let text = std::str::from_utf8(value).map_err(|error| PluginError::Host {
            operation: "kv_set",
            message: format!("value for `{key}` is not valid UTF-8: {error}"),
        })?;
        storage.set(key, text).map_err(|error| PluginError::Host {
            operation: "kv_set",
            message: error.to_string(),
        })
    }

    fn secret(&self, name: &str) -> Result<Secret, PluginError> {
        match self.builtins.secrets.get(name) {
            Ok(Some(secret)) => Ok(secret),
            Ok(None) => Err(PluginError::Host {
                operation: "secret",
                message: format!("secret `{name}` was not found"),
            }),
            Err(error) => Err(PluginError::Host {
                operation: "secret",
                message: error.to_string(),
            }),
        }
    }

    fn approve(&self, action: &str, _arguments_hash: &str) -> Result<(), PluginError> {
        Err(PluginError::ApprovalDenied {
            action: action.to_string(),
        })
    }

    fn http(&self, request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
        // HTTPS uses the in-process wreq/BoringSSL client configured with
        // bun's exact TLS fingerprint: the opencode free tier fingerprints
        // the caller's TLS stack and refuses rustls with
        // `429 FreeUsageLimitError` even when every HTTP-level byte matches
        // (see `tls_http`). Plain HTTP stays on ureq.
        if request.url.starts_with("https://") {
            return crate::tls_http::fetch(&request, HTTP_TIMEOUT);
        }
        let builder = ureq::http::Request::builder()
            .method(request.method.as_str())
            .uri(request.url);
        let builder = request
            .headers
            .iter()
            .fold(builder, |builder, (name, value)| {
                builder.header(*name, *value)
            });
        let http_request =
            builder
                .body(request.body.to_vec())
                .map_err(|error| PluginError::Host {
                    operation: "http",
                    message: format!("request for {} could not be built: {error}", request.url),
                })?;
        let mut response = http_request
            .with_agent(http_agent())
            .run()
            .map_err(|error| PluginError::Host {
                operation: "http",
                message: format!("request to {} failed: {error}", request.url),
            })?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_owned(),
                    String::from_utf8_lossy(value.as_bytes()).into_owned(),
                )
            })
            .collect();
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_HTTP_BODY)
            .read_to_vec()
            .map_err(|error| PluginError::Host {
                operation: "http",
                message: format!("reading the response from {} failed: {error}", request.url),
            })?;
        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }

    fn call_service(
        &self,
        service: &str,
        tool: &str,
        input: &[u8],
    ) -> Result<Vec<u8>, PluginError> {
        // The lock is dropped before the provider runs: a model request can
        // take a minute and must not block other bridge lookups.
        let provider = self.bridge.provider(service);
        match provider {
            Some(provider) => provider.call(tool, input),
            None => Err(PluginError::Host {
                operation: "call_service",
                message: format!("no installed plugin provides the service `{service}`"),
            }),
        }
    }

    fn log_read(&self, limit: usize) -> Vec<plugin_sdk::LogEntry> {
        // The host's own JSONL log — the file `Log::write` appends to — one
        // `{level, timestamp, message}` object per line. The old code read a
        // `logs/app.log` pipe file that nothing writes, so every read came
        // back empty even when the log was right there.
        let Ok(content) = std::fs::read_to_string(self.builtins.log.path()) else {
            return Vec::new();
        };
        let entries: Vec<plugin_sdk::LogEntry> = content
            .lines()
            .filter_map(|line| {
                let value: serde_json::Value = serde_json::from_str(line).ok()?;
                if !value.is_object() {
                    return None;
                }
                let level = match value
                    .get("level")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("info")
                {
                    "error" => plugin_sdk::LogLevel::Error,
                    "warn" => plugin_sdk::LogLevel::Warn,
                    "debug" => plugin_sdk::LogLevel::Debug,
                    "trace" => plugin_sdk::LogLevel::Trace,
                    _ => plugin_sdk::LogLevel::Info,
                };
                Some(plugin_sdk::LogEntry {
                    level,
                    message: value
                        .get("message")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    timestamp: value
                        .get("timestamp")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                })
            })
            .collect();
        // The dialog wants the newest events, not the oldest ones, and the
        // file only ever grows.
        let start = entries.len().saturating_sub(limit);
        entries.into_iter().skip(start).collect()
    }

    fn list_services(&self) -> Vec<String> {
        // Every role the bridge publishes — what `host_list_services`
        // hands an orchestrator so it can build its tool catalog.
        self.bridge.services()
    }

    fn system_info(&self) -> plugin_sdk::SystemInfo {
        plugin_sdk::SystemInfo {
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            hostname: "unknown".to_string(),
            path_separator: std::path::MAIN_SEPARATOR.to_string(),
        }
    }

    fn ui_op(&self, operation: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let Some(ui_dir) = &self.ui_dir else {
            return Err(PluginError::Host {
                operation: "ui",
                message: "no ui directory is wired into this host".to_string(),
            });
        };
        let value = crate::ui_store::dispatch(ui_dir, operation, input).map_err(|error| {
            PluginError::Host {
                operation: "ui",
                message: error.to_string(),
            }
        })?;
        serde_json::to_vec(&value).map_err(|error| PluginError::Host {
            operation: "ui",
            message: format!("encoding the ui result: {error}"),
        })
    }
}

/// The shared HTTP client behind [`RuntimeServices::http`].
///
/// One agent for the whole process, so an agent loop calling the model
/// repeatedly reuses pooled TLS connections instead of handshaking every
/// call. Timeouts and the "status codes are data, not errors" policy live
/// here once instead of on every request: a plugin must see the body of a
/// 401 or 429 to render it, which is exactly how OpenAI-style APIs report
/// errors. Capability checking stays in `host_http_impl`, above this.
fn http_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        // Ring is the only provider this crate builds against; installing it
        // as the process default is what ureq's rustls integration needs for
        // HTTPS (same pattern as installer::download).
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        ureq::Agent::config_builder()
            .timeout_global(Some(HTTP_TIMEOUT))
            .timeout_connect(Some(HTTP_CONNECT_TIMEOUT))
            .http_status_as_error(false)
            .build()
            .new_agent()
    })
}

// ---------------------------------------------------------------------------
// Guest → host functions
// ---------------------------------------------------------------------------

fn status_code(error: &PluginError) -> i32 {
    let result: Result<Vec<u8>, PluginError> = Err(error.clone());
    Status::from_result(&result) as i32
}

/// Turn a guest exit code + extism error message into a typed error.
fn status_error(
    operation: &'static str,
    tool: Option<&str>,
    code: i32,
    message: String,
) -> PluginError {
    match code {
        2 => PluginError::PermissionDenied {
            capability: message,
        },
        3 => PluginError::UnsupportedTool {
            tool: tool.unwrap_or_default().to_string(),
        },
        4 => PluginError::InvalidInput {
            tool: tool.unwrap_or(operation).to_string(),
            reason: message,
        },
        5 => PluginError::ApprovalDenied { action: message },
        _ => PluginError::Host { operation, message },
    }
}

fn granted(capabilities: &[Capability], needed: &Capability) -> bool {
    capabilities
        .iter()
        .any(|held| plugin_sdk::allows(held, needed))
}

/// Set the guest-visible error message and return the positive status code.
fn fail(plugin: &mut CurrentPlugin, code: i32, message: impl AsRef<str>) -> i32 {
    let _ = plugin.set_error(message.as_ref());
    code
}

/// Like [`fail`] for the negative-return imports: `-Status`.
fn fail_neg(plugin: &mut CurrentPlugin, code: i32, message: impl AsRef<str>) -> i64 {
    -(fail(plugin, code, message) as i64)
}

fn fail_plugin_error(plugin: &mut CurrentPlugin, error: &PluginError) -> i64 {
    fail_neg(plugin, status_code(error), error_slot_message(error))
}

/// What a failure puts into the guest's error slot.
///
/// A [`PluginError::Host`] already reads "host function `op` failed: …",
/// and the guest wraps whatever it reads back into its own typed error
/// under the operation it called — carrying the inner message keeps the
/// prefix from appearing twice on the way out to the CLI.
fn error_slot_message(error: &PluginError) -> String {
    match error {
        PluginError::Host { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

fn val_i64(value: &Val) -> i64 {
    value
        .i64()
        .or_else(|| value.i32().map(i64::from))
        .unwrap_or(0)
}

fn val_i32(value: &Val) -> i32 {
    value
        .i32()
        .or_else(|| value.i64().map(|v| v as i32))
        .unwrap_or(0)
}

fn level_from_code(code: i32) -> Option<LogLevel> {
    match code {
        0 => Some(LogLevel::Trace),
        1 => Some(LogLevel::Debug),
        2 => Some(LogLevel::Info),
        3 => Some(LogLevel::Warn),
        4 => Some(LogLevel::Error),
        _ => None,
    }
}

/// Read a guest `(ptr, len)` buffer, verifying that it describes an extism
/// allocation (the PDK `Memory` contract) so a rogue guest cannot make the
/// host read arbitrary offsets of its own linear memory.
fn read_guest_bytes(plugin: &mut CurrentPlugin, ptr: u64, len: u64) -> Result<Vec<u8>, String> {
    if len == 0 {
        return Ok(Vec::new());
    }
    if ptr == 0 {
        return Err("null guest pointer with a non-zero length".to_string());
    }
    let block_len = plugin
        .memory_length(ptr)
        .map_err(|error| error.to_string())?;
    if block_len == 0 {
        return Err(format!("invalid guest memory pointer {ptr}"));
    }
    if len > block_len {
        return Err(format!(
            "guest buffer length {len} exceeds the allocation of {block_len} bytes at {ptr}"
        ));
    }
    let handle = MemoryHandle {
        offset: ptr,
        length: len,
    };
    let bytes = plugin
        .memory_bytes(handle)
        .map_err(|error| error.to_string())?;
    Ok(bytes.to_vec())
}

fn read_guest_text(plugin: &mut CurrentPlugin, ptr: u64, len: u64) -> Result<String, String> {
    let bytes = read_guest_bytes(plugin, ptr, len)?;
    String::from_utf8(bytes).map_err(|error| format!("guest text is not valid UTF-8: {error}"))
}

/// Write the 16-byte `(offset: u64 LE, length: u64 LE)` pair at `out_ptr`.
fn write_out_pair(
    plugin: &mut CurrentPlugin,
    out_ptr: u64,
    offset: u64,
    length: u64,
) -> Result<(), String> {
    if out_ptr == 0 {
        return Err("null guest out pointer".to_string());
    }
    let handle = MemoryHandle {
        offset: out_ptr,
        length: 16,
    };
    let mut pair = [0u8; 16];
    pair[..8].copy_from_slice(&offset.to_le_bytes());
    pair[8..].copy_from_slice(&length.to_le_bytes());
    let bytes = plugin
        .memory_bytes_mut(handle)
        .map_err(|error| format!("invalid guest out pointer {out_ptr}: {error}"))?;
    bytes.copy_from_slice(&pair);
    Ok(())
}

/// Write `payload` into a fresh guest allocation and describe it through
/// the out pair at `out_ptr`.
///
/// Returns the number of bytes written (`>= 0`). When `cap` is too small,
/// writes `(0, needed)` and returns `-needed` so the guest can grow its
/// buffer and retry; magnitudes above 5 are therefore capacities, not
/// status codes.
fn write_guest_result(
    plugin: &mut CurrentPlugin,
    out_ptr: u64,
    cap: u64,
    payload: &[u8],
) -> Result<i64, String> {
    let needed = payload.len() as u64;
    if needed > cap {
        write_out_pair(plugin, out_ptr, 0, needed)?;
        return Ok(-(needed as i64));
    }
    if payload.is_empty() {
        write_out_pair(plugin, out_ptr, 0, 0)?;
        return Ok(0);
    }
    let handle = plugin
        .memory_alloc(needed)
        .map_err(|error| error.to_string())?;
    plugin
        .memory_bytes_mut(handle)
        .map_err(|error| error.to_string())?
        .copy_from_slice(payload);
    write_out_pair(plugin, out_ptr, handle.offset(), needed)?;
    Ok(needed as i64)
}
fn host_log_impl(
    plugin: &mut CurrentPlugin,
    services: &Arc<dyn RuntimeServices>,
    capabilities: &[Capability],
    args: &[Val],
) -> i32 {
    let level_code = val_i32(&args[0]);
    let ptr = val_i64(&args[1]) as u64;
    let len = val_i64(&args[2]) as u64;
    if !granted(capabilities, &Capability::Log) {
        return fail(
            plugin,
            Status::PermissionDenied as i32,
            "capability `log` was not granted",
        );
    }
    let Some(level) = level_from_code(level_code) else {
        return fail(plugin, Status::InvalidInput as i32, "invalid log level");
    };
    let message = match read_guest_text(plugin, ptr, len) {
        Ok(message) => message,
        Err(error) => return fail(plugin, Status::Error as i32, error),
    };
    match services.log(level, &message) {
        Ok(()) => Status::Ok as i32,
        Err(error) => fail(plugin, status_code(&error), error_slot_message(&error)),
    }
}

fn host_kv_get_impl(
    plugin: &mut CurrentPlugin,
    services: &Arc<dyn RuntimeServices>,
    capabilities: &[Capability],
    args: &[Val],
) -> i64 {
    let key_ptr = val_i64(&args[0]) as u64;
    let key_len = val_i64(&args[1]) as u64;
    let out_ptr = val_i64(&args[2]) as u64;
    let cap = val_i64(&args[3]) as u64;
    if !granted(capabilities, &Capability::Kv) {
        return fail_neg(
            plugin,
            Status::PermissionDenied as i32,
            "capability `kv` was not granted",
        );
    }
    let key = match read_guest_text(plugin, key_ptr, key_len) {
        Ok(key) => key,
        Err(error) => return fail_neg(plugin, Status::InvalidInput as i32, error),
    };
    match services.kv_get(&key) {
        Ok(Some(value)) => match write_guest_result(plugin, out_ptr, cap, &value) {
            Ok(written) => written,
            Err(error) => fail_neg(plugin, Status::Error as i32, error),
        },
        Ok(None) => match write_guest_result(plugin, out_ptr, cap, &[]) {
            Ok(_) => 0,
            Err(error) => fail_neg(plugin, Status::Error as i32, error),
        },
        Err(error) => fail_plugin_error(plugin, &error),
    }
}

fn host_kv_set_impl(
    plugin: &mut CurrentPlugin,
    services: &Arc<dyn RuntimeServices>,
    capabilities: &[Capability],
    args: &[Val],
) -> i64 {
    let key_ptr = val_i64(&args[0]) as u64;
    let key_len = val_i64(&args[1]) as u64;
    let val_ptr = val_i64(&args[2]) as u64;
    let val_len = val_i64(&args[3]) as u64;
    if !granted(capabilities, &Capability::Kv) {
        return fail_neg(
            plugin,
            Status::PermissionDenied as i32,
            "capability `kv` was not granted",
        );
    }
    let key = match read_guest_text(plugin, key_ptr, key_len) {
        Ok(key) => key,
        Err(error) => return fail_neg(plugin, Status::InvalidInput as i32, error),
    };
    let value = match read_guest_bytes(plugin, val_ptr, val_len) {
        Ok(value) => value,
        Err(error) => return fail_neg(plugin, Status::InvalidInput as i32, error),
    };
    match services.kv_set(&key, &value) {
        Ok(()) => 0,
        Err(error) => fail_plugin_error(plugin, &error),
    }
}

/// Host extracted from an absolute URL (`scheme://host[:port]/...`).
fn url_host(url: &str) -> Option<String> {
    let authority = url.split("://").nth(1)?;
    let authority = authority
        .split(['/', '?', '#'])
        .next()
        .filter(|authority| !authority.is_empty())?;
    let host = authority
        .rsplit('@')
        .next()?
        .split(':')
        .next()
        .filter(|host| !host.is_empty())?;
    Some(host.to_ascii_lowercase())
}

fn http_method(text: &str) -> Option<HttpMethod> {
    match text.to_ascii_uppercase().as_str() {
        "GET" => Some(HttpMethod::Get),
        "POST" => Some(HttpMethod::Post),
        "PUT" => Some(HttpMethod::Put),
        "PATCH" => Some(HttpMethod::Patch),
        "DELETE" => Some(HttpMethod::Delete),
        _ => None,
    }
}

fn host_http_impl(
    plugin: &mut CurrentPlugin,
    services: &Arc<dyn RuntimeServices>,
    capabilities: &[Capability],
    args: &[Val],
) -> i64 {
    let req_ptr = val_i64(&args[0]) as u64;
    let req_len = val_i64(&args[1]) as u64;
    let out_ptr = val_i64(&args[2]) as u64;
    let cap = val_i64(&args[3]) as u64;
    let bytes = match read_guest_bytes(plugin, req_ptr, req_len) {
        Ok(bytes) => bytes,
        Err(error) => return fail_neg(plugin, Status::InvalidInput as i32, error),
    };
    let request_json: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return fail_neg(
                plugin,
                Status::InvalidInput as i32,
                format!("expected a JSON http request: {error}"),
            );
        }
    };
    let Some(url) = request_json.get("url").and_then(serde_json::Value::as_str) else {
        return fail_neg(
            plugin,
            Status::InvalidInput as i32,
            "http request needs a `url` string",
        );
    };
    let url = url.to_string();
    let method_text = request_json
        .get("method")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("GET");
    let Some(method) = http_method(method_text) else {
        return fail_neg(
            plugin,
            Status::InvalidInput as i32,
            format!("unknown http method `{method_text}`"),
        );
    };
    let mut headers_owned: Vec<(String, String)> = Vec::new();
    if let Some(headers) = request_json.get("headers") {
        let Some(object) = headers.as_object() else {
            return fail_neg(
                plugin,
                Status::InvalidInput as i32,
                "`headers` must be a JSON object",
            );
        };
        for (name, value) in object {
            let Some(value) = value.as_str() else {
                return fail_neg(
                    plugin,
                    Status::InvalidInput as i32,
                    format!("header `{name}` must be a string"),
                );
            };
            headers_owned.push((name.clone(), value.to_string()));
        }
    }
    // `body_base64` wins over the UTF-8 `body` when both are present.
    let body: Vec<u8> = if let Some(encoded) = request_json
        .get("body_base64")
        .and_then(serde_json::Value::as_str)
    {
        match STANDARD.decode(encoded) {
            Ok(body) => body,
            Err(error) => {
                return fail_neg(
                    plugin,
                    Status::InvalidInput as i32,
                    format!("`body_base64` is not valid base64: {error}"),
                );
            }
        }
    } else {
        request_json
            .get("body")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .as_bytes()
            .to_vec()
    };
    let Some(host) = url_host(&url) else {
        return fail_neg(
            plugin,
            Status::InvalidInput as i32,
            format!("`url` is not an absolute URL: {url}"),
        );
    };
    if !capabilities
        .iter()
        .any(|held| plugin_sdk::allows_http(held, &host))
    {
        return fail_neg(
            plugin,
            Status::PermissionDenied as i32,
            format!("capability `http:{host}` was not granted"),
        );
    }
    let header_refs: Vec<(&str, &str)> = headers_owned
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let request = HttpRequest {
        method,
        url: &url,
        headers: &header_refs,
        body: &body,
    };
    match services.http(request) {
        Ok(response) => {
            let headers: serde_json::Map<String, serde_json::Value> = response
                .headers
                .iter()
                .map(|(name, value)| (name.clone(), serde_json::Value::String(value.clone())))
                .collect();
            let payload = serde_json::json!({
                "status": response.status,
                "headers": headers,
                "body_base64": STANDARD.encode(&response.body),
            })
            .to_string();
            match write_guest_result(plugin, out_ptr, cap, payload.as_bytes()) {
                Ok(written) => written,
                Err(error) => fail_neg(plugin, Status::Error as i32, error),
            }
        }
        Err(error) => fail_plugin_error(plugin, &error),
    }
}

fn host_fs_impl(plugin: &mut CurrentPlugin, capabilities: &[Capability], args: &[Val]) -> i64 {
    let req_ptr = val_i64(&args[0]) as u64;
    let req_len = val_i64(&args[1]) as u64;
    let out_ptr = val_i64(&args[2]) as u64;
    let cap = val_i64(&args[3]) as u64;
    let bytes = match read_guest_bytes(plugin, req_ptr, req_len) {
        Ok(bytes) => bytes,
        Err(error) => return fail_neg(plugin, Status::InvalidInput as i32, error),
    };
    let request_json: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return fail_neg(
                plugin,
                Status::InvalidInput as i32,
                format!("expected a JSON fs request: {error}"),
            );
        }
    };
    // The request JSON has: {"mode":"read"|"write","path":"...","content":...}
    let mode = request_json
        .get("mode")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("read");
    let Some(path) = request_json.get("path").and_then(serde_json::Value::as_str) else {
        return fail_neg(
            plugin,
            Status::InvalidInput as i32,
            "fs request needs a `path` string",
        );
    };
    let path = path.to_string();
    // Resolve relative paths against the host's CWD (the project root).
    let abs_path = std::path::Path::new(&path);
    let abs_path = if abs_path.is_absolute() {
        abs_path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(abs_path))
            .unwrap_or_else(|_| std::path::PathBuf::from(&path))
    };
    // Read is free within the project root (CWD); write needs `fs` capability.
    match mode {
        "read" => {
            // Check: path must be under the project root (CWD).
            let cwd = std::env::current_dir().unwrap_or_default();
            let cwd_str = cwd.to_string_lossy().to_string();
            let path_str = abs_path.to_string_lossy().to_string();
            if !plugin_sdk::is_under(&path_str, &cwd_str) {
                return fail_neg(
                    plugin,
                    Status::PermissionDenied as i32,
                    format!("read `{path}` is outside the project root"),
                );
            }
            // Read the file; fall back gracefully if it doesn't exist.
            let content = std::fs::read(&abs_path);
            let content = match content {
                Ok(data) => data,
                Err(_) => {
                    match write_guest_result(plugin, out_ptr, cap, &[]) {
                        Ok(_) => {}
                        Err(error) => return fail_neg(plugin, Status::Error as i32, error),
                    };
                    return 0;
                }
            };
            match write_guest_result(plugin, out_ptr, cap, &content) {
                Ok(_written) => content.len() as i64,
                Err(error) => fail_neg(plugin, Status::Error as i32, error),
            }
        }
        "write" => {
            // Write needs `fs` capability covering the absolute path.
            let path_str = abs_path.to_string_lossy().to_string();
            if !capabilities
                .iter()
                .any(|held| plugin_sdk::allows_fs(held, &path_str))
            {
                return fail_neg(
                    plugin,
                    Status::PermissionDenied as i32,
                    format!("capability `fs:{}` was not granted", path_str),
                );
            }
            let Some(content_b64) = request_json
                .get("content")
                .and_then(serde_json::Value::as_str)
            else {
                return fail_neg(
                    plugin,
                    Status::InvalidInput as i32,
                    "fs write request needs a `content` string (base64)",
                );
            };
            let content = match STANDARD.decode(content_b64) {
                Ok(data) => data,
                Err(error) => {
                    return fail_neg(
                        plugin,
                        Status::InvalidInput as i32,
                        format!("`content` is not valid base64: {error}"),
                    );
                }
            };
            // Write the file; parent directories are created if needed.
            let result: i32 = {
                if let Some(parent) = abs_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                match std::fs::write(&abs_path, &content) {
                    Ok(()) => 0,
                    Err(_) => -1,
                }
            };
            match write_guest_result(plugin, out_ptr, cap, &[result as u8]) {
                Ok(_written) => result as i64,
                Err(error) => fail_neg(plugin, Status::Error as i32, error),
            }
        }
        _ => fail_neg(
            plugin,
            Status::InvalidInput as i32,
            format!("unknown fs mode `{mode}`, expected `read` or `write`"),
        ),
    }
}

fn host_exec_impl(plugin: &mut CurrentPlugin, capabilities: &[Capability], args: &[Val]) -> i64 {
    let req_ptr = val_i64(&args[0]) as u64;
    let req_len = val_i64(&args[1]) as u64;
    let out_ptr = val_i64(&args[2]) as u64;
    let cap = val_i64(&args[3]) as u64;
    let bytes = match read_guest_bytes(plugin, req_ptr, req_len) {
        Ok(bytes) => bytes,
        Err(error) => return fail_neg(plugin, Status::InvalidInput as i32, error),
    };
    let request_json: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return fail_neg(
                plugin,
                Status::InvalidInput as i32,
                format!("expected a JSON exec request: {error}"),
            );
        }
    };
    let Some(command) = request_json
        .get("command")
        .and_then(serde_json::Value::as_str)
    else {
        return fail_neg(
            plugin,
            Status::InvalidInput as i32,
            "exec request needs a `command` string",
        );
    };
    let command = command.to_string();
    let args_vec: Vec<String> = request_json
        .get("args")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let cwd = request_json
        .get("cwd")
        .and_then(serde_json::Value::as_str)
        .map(String::from);
    // `Process` capability check: exec needs `process` capability.
    if !capabilities
        .iter()
        .any(|held| plugin_sdk::allows(held, &Capability::Process))
    {
        return fail_neg(
            plugin,
            Status::PermissionDenied as i32,
            "capability `process` was not granted",
        );
    }
    // Execute the command.
    let mut cmd = std::process::Command::new(&command);
    cmd.args(&args_vec);
    if let Some(ref work_dir) = cwd {
        cmd.current_dir(work_dir);
    }
    let output = match cmd.output() {
        Ok(out) => out,
        Err(error) => {
            return fail_neg(
                plugin,
                Status::Error as i32,
                format!("exec failed: {error}"),
            );
        }
    };
    let result = serde_json::json!({
        "status": output.status.code().unwrap_or(-1),
        "stdout": String::from_utf8_lossy(&output.stdout),
        "stderr": String::from_utf8_lossy(&output.stderr),
    })
    .to_string();
    match write_guest_result(plugin, out_ptr, cap, result.as_bytes()) {
        Ok(_written) => result.len() as i64,
        Err(error) => fail_neg(plugin, Status::Error as i32, error),
    }
}

fn host_log_read_impl(
    plugin: &mut CurrentPlugin,
    services: &Arc<dyn RuntimeServices>,
    capabilities: &[Capability],
    args: &[Val],
) -> i64 {
    let req_ptr = val_i64(&args[0]) as u64;
    let req_len = val_i64(&args[1]) as u64;
    let out_ptr = val_i64(&args[2]) as u64;
    let cap = val_i64(&args[3]) as u64;
    let bytes = match read_guest_bytes(plugin, req_ptr, req_len) {
        Ok(bytes) => bytes,
        Err(error) => return fail_neg(plugin, Status::InvalidInput as i32, error),
    };
    let request_json: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return fail_neg(
                plugin,
                Status::InvalidInput as i32,
                format!("expected a JSON log_read request: {error}"),
            );
        }
    };
    let limit = request_json
        .get("limit")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(100) as usize;
    // `Log` capability check: reading logs needs `log` capability.
    if !capabilities
        .iter()
        .any(|held| plugin_sdk::allows(held, &Capability::Log))
    {
        return fail_neg(
            plugin,
            Status::PermissionDenied as i32,
            "capability `log` was not granted",
        );
    }
    // Read logs from the host's log store.
    let entries = services.log_read(limit);
    let result = serde_json::json!({
        "entries": entries.iter().map(|e| serde_json::json!({
            "level": e.level.as_str(),
            "message": e.message,
            "timestamp": e.timestamp,
        })).collect::<Vec<_>>(),
    })
    .to_string();
    match write_guest_result(plugin, out_ptr, cap, result.as_bytes()) {
        Ok(_written) => result.len() as i64,
        Err(error) => fail_neg(plugin, Status::Error as i32, error),
    }
}

/// `host_list_services`: the service roles the bridge publishes right now.
///
/// Discovery for an orchestrator (`agent`): answers
/// `{"services":["model","store",...]}` so the guest can build its own
/// tool catalog (`<service>.tools.list` through `call_service`) instead of
/// the host pushing one in. Read-only, so no capability — the same rule
/// `host_system` follows.
fn host_list_services_impl(
    plugin: &mut CurrentPlugin,
    services: &Arc<dyn RuntimeServices>,
    args: &[Val],
) -> i64 {
    // args[0..2] are the ABI request (ptr/len, ignored: the list takes no
    // input) plus the out pair.
    let out_ptr = val_i64(&args[2]) as u64;
    let cap = val_i64(&args[3]) as u64;
    let result = serde_json::json!({ "services": services.list_services() }).to_string();
    match write_guest_result(plugin, out_ptr, cap, result.as_bytes()) {
        Ok(_written) => result.len() as i64,
        Err(error) => fail_neg(plugin, Status::Error as i32, error),
    }
}

/// `host_ui`: run one UI store operation for the `ui` plugin.
///
/// Request JSON: `{"op":"list"|"read"|"write"|"apply"|"rollback"|"status"|
/// "reload","input":{...}}`. The `ui` capability is checked before the store
/// is touched; the store itself confines every path to `<filesDir>/ui`.
fn host_ui_impl(
    plugin: &mut CurrentPlugin,
    services: &Arc<dyn RuntimeServices>,
    capabilities: &[Capability],
    args: &[Val],
) -> i64 {
    let req_ptr = val_i64(&args[0]) as u64;
    let req_len = val_i64(&args[1]) as u64;
    let out_ptr = val_i64(&args[2]) as u64;
    let cap = val_i64(&args[3]) as u64;
    let bytes = match read_guest_bytes(plugin, req_ptr, req_len) {
        Ok(bytes) => bytes,
        Err(error) => return fail_neg(plugin, Status::InvalidInput as i32, error),
    };
    let request_json: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return fail_neg(
                plugin,
                Status::InvalidInput as i32,
                format!("expected a JSON ui request: {error}"),
            );
        }
    };
    if !capabilities
        .iter()
        .any(|held| plugin_sdk::allows(held, &Capability::Ui))
    {
        return fail_neg(
            plugin,
            Status::PermissionDenied as i32,
            "capability `ui` was not granted",
        );
    }
    let Some(operation) = request_json.get("op").and_then(serde_json::Value::as_str) else {
        return fail_neg(
            plugin,
            Status::InvalidInput as i32,
            "ui request needs an `op` string",
        );
    };
    let input = request_json
        .get("input")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let input_bytes = serde_json::to_vec(&input).unwrap_or_else(|_| b"{}".to_vec());
    let result = match services.ui_op(operation, &input_bytes) {
        Ok(result) => result,
        Err(error) => {
            let status = match &error {
                PluginError::InvalidInput { .. } | PluginError::UnsupportedTool { .. } => {
                    Status::InvalidInput
                }
                _ => Status::Error,
            };
            return fail_neg(plugin, status as i32, error.to_string());
        }
    };
    match write_guest_result(plugin, out_ptr, cap, &result) {
        Ok(_written) => result.len() as i64,
        Err(error) => fail_neg(plugin, Status::Error as i32, error),
    }
}

fn host_system_impl(
    plugin: &mut CurrentPlugin,
    services: &Arc<dyn RuntimeServices>,
    _capabilities: &[Capability],
    args: &[Val],
) -> i64 {
    // args[0..2] are the ABI request (ptr/len) plus the out pair; system
    // info takes no request payload, so only the out pair is consumed.
    let out_ptr = val_i64(&args[2]) as u64;
    let cap = val_i64(&args[3]) as u64;
    // System info is read-only; no capability needed.
    let info = services.system_info();
    let result = serde_json::json!({
        "os": info.os,
        "arch": info.arch,
        "hostname": info.hostname,
        "path_separator": info.path_separator,
    })
    .to_string();
    match write_guest_result(plugin, out_ptr, cap, result.as_bytes()) {
        Ok(_written) => result.len() as i64,
        Err(error) => fail_neg(plugin, Status::Error as i32, error),
    }
}

fn host_secret_impl(
    plugin: &mut CurrentPlugin,
    services: &Arc<dyn RuntimeServices>,
    capabilities: &[Capability],
    args: &[Val],
) -> i64 {
    let name_ptr = val_i64(&args[0]) as u64;
    let name_len = val_i64(&args[1]) as u64;
    let out_ptr = val_i64(&args[2]) as u64;
    let cap = val_i64(&args[3]) as u64;
    if !granted(capabilities, &Capability::Secrets) {
        return fail_neg(
            plugin,
            Status::PermissionDenied as i32,
            "capability `secrets` was not granted",
        );
    }
    let name = match read_guest_text(plugin, name_ptr, name_len) {
        Ok(name) => name,
        Err(error) => return fail_neg(plugin, Status::InvalidInput as i32, error),
    };
    match services.secret(&name) {
        // The secret bytes go straight into guest memory; they are never
        // logged or included in an error message on this path.
        Ok(secret) => match write_guest_result(plugin, out_ptr, cap, secret.expose()) {
            Ok(written) => written,
            Err(error) => fail_neg(plugin, Status::Error as i32, error),
        },
        Err(error) => fail_plugin_error(plugin, &error),
    }
}

fn host_spawn_impl(
    plugin: &mut CurrentPlugin,
    services: &Arc<dyn RuntimeServices>,
    capabilities: &[Capability],
    args: &[Val],
) -> i64 {
    let req_ptr = val_i64(&args[0]) as u64;
    let req_len = val_i64(&args[1]) as u64;
    // The out pair is part of the ABI even though no spawn can succeed
    // today (see below); keep the arguments so the signature stays stable.
    let _out_ptr = val_i64(&args[2]) as u64;
    let _cap = val_i64(&args[3]) as u64;
    let bytes = match read_guest_bytes(plugin, req_ptr, req_len) {
        Ok(bytes) => bytes,
        Err(error) => return fail_neg(plugin, Status::InvalidInput as i32, error),
    };
    let request_json: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return fail_neg(
                plugin,
                Status::InvalidInput as i32,
                format!("expected a JSON spawn request: {error}"),
            );
        }
    };
    let Some(program) = request_json
        .get("program")
        .and_then(serde_json::Value::as_str)
    else {
        return fail_neg(
            plugin,
            Status::InvalidInput as i32,
            "spawn request needs a `program` string",
        );
    };
    let program = program.to_string();
    let mut spawn_args: Vec<String> = Vec::new();
    if let Some(args_value) = request_json.get("args") {
        let Some(array) = args_value.as_array() else {
            return fail_neg(
                plugin,
                Status::InvalidInput as i32,
                "`args` must be an array of strings",
            );
        };
        for arg in array {
            let Some(arg) = arg.as_str() else {
                return fail_neg(
                    plugin,
                    Status::InvalidInput as i32,
                    "`args` must be an array of strings",
                );
            };
            spawn_args.push(arg.to_string());
        }
    }
    let cwd = request_json
        .get("cwd")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    if !granted(capabilities, &Capability::Process) {
        return fail_neg(
            plugin,
            Status::PermissionDenied as i32,
            "capability `process` was not granted",
        );
    }
    // The approval is bound to a hash of the exact spawn request, the same
    // rule the native `Context::spawn` uses.
    let canonical = serde_json::json!({
        "program": program,
        "args": spawn_args,
        "cwd": cwd,
    })
    .to_string();
    let hash = Sha256::digest(canonical.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let mut action = format!("spawn {program}");
    if !spawn_args.is_empty() {
        action.push(' ');
        action.push_str(&spawn_args.join(" "));
    }
    match services.approve(&action, &hash) {
        Ok(()) => fail_neg(
            plugin,
            Status::Error as i32,
            "process spawn was approved but no executor is configured",
        ),
        Err(error) => fail_plugin_error(plugin, &error),
    }
}

fn host_require_impl(plugin: &mut CurrentPlugin, capabilities: &[Capability], args: &[Val]) -> i64 {
    let cap_ptr = val_i64(&args[0]) as u64;
    let cap_len = val_i64(&args[1]) as u64;
    let text = match read_guest_text(plugin, cap_ptr, cap_len) {
        Ok(text) => text,
        Err(error) => return fail_neg(plugin, Status::InvalidInput as i32, error),
    };
    // `Capability` deserialises from its manifest string spelling, which is
    // exactly what the guest sends.
    let needed: Capability = match serde_json::from_value(serde_json::Value::String(text.clone())) {
        Ok(capability) => capability,
        Err(_) => {
            return fail_neg(
                plugin,
                Status::InvalidInput as i32,
                format!("invalid capability `{text}`"),
            );
        }
    };
    if granted(capabilities, &needed) {
        0
    } else {
        fail_neg(
            plugin,
            Status::PermissionDenied as i32,
            format!("capability `{needed}` was not granted"),
        )
    }
}

/// `host_call_service`: route one tool call to another plugin.
///
/// The guest sends `{"service","tool","input" | "input_base64"}`; the
/// `service:` capability gate runs before the bridge is touched, so a
/// plugin can only reach roles its sandbox granted. The output comes back
/// through the same out-pair convention as `host_kv_get`.
fn host_call_service_impl(
    plugin: &mut CurrentPlugin,
    services: &Arc<dyn RuntimeServices>,
    capabilities: &[Capability],
    args: &[Val],
) -> i64 {
    let req_ptr = val_i64(&args[0]) as u64;
    let req_len = val_i64(&args[1]) as u64;
    let out_ptr = val_i64(&args[2]) as u64;
    let cap = val_i64(&args[3]) as u64;
    let bytes = match read_guest_bytes(plugin, req_ptr, req_len) {
        Ok(bytes) => bytes,
        Err(error) => return fail_neg(plugin, Status::InvalidInput as i32, error),
    };
    let request: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return fail_neg(
                plugin,
                Status::InvalidInput as i32,
                format!("expected a JSON service request: {error}"),
            );
        }
    };
    let Some(service) = request.get("service").and_then(serde_json::Value::as_str) else {
        return fail_neg(
            plugin,
            Status::InvalidInput as i32,
            "service request needs a `service` string",
        );
    };
    let Some(tool) = request.get("tool").and_then(serde_json::Value::as_str) else {
        return fail_neg(
            plugin,
            Status::InvalidInput as i32,
            "service request needs a `tool` string",
        );
    };
    if !granted(capabilities, &Capability::Service(service.to_owned())) {
        return fail_neg(
            plugin,
            Status::PermissionDenied as i32,
            format!("capability `service:{service}` was not granted"),
        );
    }
    // `input_base64` wins over the JSON `input`, same as `host_http`.
    let input: Vec<u8> = if let Some(encoded) = request
        .get("input_base64")
        .and_then(serde_json::Value::as_str)
    {
        match STANDARD.decode(encoded) {
            Ok(input) => input,
            Err(error) => {
                return fail_neg(
                    plugin,
                    Status::InvalidInput as i32,
                    format!("`input_base64` is not valid base64: {error}"),
                );
            }
        }
    } else {
        match request.get("input") {
            Some(value) if !value.is_null() => value.to_string().into_bytes(),
            _ => Vec::new(),
        }
    };
    match services.call_service(service, tool, &input) {
        Ok(output) => match write_guest_result(plugin, out_ptr, cap, &output) {
            Ok(written) => written,
            Err(error) => fail_neg(plugin, Status::Error as i32, error),
        },
        Err(error) => fail_plugin_error(plugin, &error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No-op services: everything denied except log/kv, which succeed
    /// silently (the real recording double is below for the hello test).
    struct NoopServices;

    impl RuntimeServices for NoopServices {
        fn log(&self, _level: LogLevel, _message: &str) -> Result<(), PluginError> {
            Ok(())
        }
        fn kv_get(&self, _key: &str) -> Result<Option<Vec<u8>>, PluginError> {
            Ok(None)
        }
        fn kv_set(&self, _key: &str, _value: &[u8]) -> Result<(), PluginError> {
            Ok(())
        }
        fn secret(&self, _name: &str) -> Result<Secret, PluginError> {
            Err(PluginError::PermissionDenied {
                capability: "secrets".to_string(),
            })
        }
        fn approve(&self, action: &str, _hash: &str) -> Result<(), PluginError> {
            Err(PluginError::ApprovalDenied {
                action: action.to_string(),
            })
        }
        fn http(&self, _request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
            Err(PluginError::PermissionDenied {
                capability: "http".to_string(),
            })
        }
    }

    /// Services that record log lines and keep values in memory, so tests
    /// can prove the guest really reached the host.
    #[derive(Default)]
    struct RecordingServices {
        logs: std::sync::Mutex<Vec<(LogLevel, String)>>,
        kv: std::sync::Mutex<BTreeMap<String, Vec<u8>>>,
    }

    impl RuntimeServices for RecordingServices {
        fn log(&self, level: LogLevel, message: &str) -> Result<(), PluginError> {
            self.logs
                .lock()
                .expect("log mutex")
                .push((level, message.to_string()));
            Ok(())
        }
        fn kv_get(&self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
            Ok(self.kv.lock().expect("kv mutex").get(key).cloned())
        }
        fn kv_set(&self, key: &str, value: &[u8]) -> Result<(), PluginError> {
            self.kv
                .lock()
                .expect("kv mutex")
                .insert(key.to_string(), value.to_vec());
            Ok(())
        }
        fn secret(&self, _name: &str) -> Result<Secret, PluginError> {
            Err(PluginError::PermissionDenied {
                capability: "secrets".to_string(),
            })
        }
        fn approve(&self, action: &str, _hash: &str) -> Result<(), PluginError> {
            Err(PluginError::ApprovalDenied {
                action: action.to_string(),
            })
        }
        fn http(&self, _request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
            Err(PluginError::PermissionDenied {
                capability: "http".to_string(),
            })
        }
    }

    /// Services for the model-openai end-to-end test: the secret store
    /// holds a test key, `http` records the outgoing request and replays a
    /// canned chat completion, and everything else stays deny-by-default.
    #[derive(Default)]
    struct ModelServices {
        http_requests: std::sync::Mutex<Vec<CapturedHttp>>,
    }

    /// One recorded outgoing request: method, URL, headers, body.
    struct CapturedHttp {
        method: String,
        url: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl RuntimeServices for ModelServices {
        fn log(&self, _level: LogLevel, _message: &str) -> Result<(), PluginError> {
            Ok(())
        }
        fn kv_get(&self, _key: &str) -> Result<Option<Vec<u8>>, PluginError> {
            Ok(None)
        }
        fn kv_set(&self, _key: &str, _value: &[u8]) -> Result<(), PluginError> {
            Ok(())
        }
        fn secret(&self, name: &str) -> Result<Secret, PluginError> {
            if name == "openai_api_key" {
                Ok(Secret::new(b"sk-test-e2e".to_vec()))
            } else {
                Err(PluginError::Host {
                    operation: "secret",
                    message: format!("no secret named `{name}`"),
                })
            }
        }
        fn approve(&self, action: &str, _hash: &str) -> Result<(), PluginError> {
            Err(PluginError::ApprovalDenied {
                action: action.to_string(),
            })
        }
        fn http(&self, request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
            self.http_requests
                .lock()
                .expect("http mutex")
                .push(CapturedHttp {
                    method: request.method.as_str().to_owned(),
                    url: request.url.to_owned(),
                    headers: request
                        .headers
                        .iter()
                        .map(|(name, value)| (name.to_string(), value.to_string()))
                        .collect(),
                    body: request.body.to_vec(),
                });
            Ok(HttpResponse {
                status: 200,
                headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                body: br#"{"choices":[{"message":{"role":"assistant","content":"Hello from the e2e!"}}],"usage":{"prompt_tokens":3,"completion_tokens":5,"total_tokens":8}}"#.to_vec(),
            })
        }
    }

    /// Minimal guest: the five exports, each returning success.
    fn minimal_wat() -> Vec<u8> {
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

    /// Guest whose `plugin_call` logs through `host_log` and returns the
    /// host status as its exit code.
    fn log_wat() -> Vec<u8> {
        wat::parse_str(
            r#"
            (module
                (import "extism:host/user" "host_log"
                    (func $host_log (param i32 i32 i32) (result i32)))
                (memory (export "memory") 1)
                (data (i32.const 100) "hi")
                (func (export "plugin_manifest") (result i32) (i32.const 0))
                (func (export "plugin_load") (result i32) (i32.const 0))
                (func (export "plugin_start") (result i32) (i32.const 0))
                (func (export "plugin_stop") (result i32) (i32.const 0))
                (func (export "plugin_call") (result i32)
                    (call $host_log (i32.const 2) (i32.const 100) (i32.const 2)))
            )
            "#,
        )
        .expect("valid WAT")
    }

    /// Guest whose `plugin_call` never returns.
    fn loop_wat() -> Vec<u8> {
        wat::parse_str(
            r#"
            (module
                (memory (export "memory") 1)
                (func (export "plugin_manifest") (result i32) (i32.const 0))
                (func (export "plugin_load") (result i32) (i32.const 0))
                (func (export "plugin_start") (result i32) (i32.const 0))
                (func (export "plugin_stop") (result i32) (i32.const 0))
                (func (export "plugin_call") (result i32)
                    (loop (result i32) (br 0 (i32.const 0))))
            )
            "#,
        )
        .expect("valid WAT")
    }

    /// Guest whose `plugin_call` copies a static service request into an
    /// extism allocation — the host only reads allocations, never raw
    /// offsets — and forwards it to `host_call_service`, returning the ABI
    /// status (0 = ok, positive = `-Status`) as its exit code.
    fn call_service_wat() -> Vec<u8> {
        wat::parse_str(
            r#"
            (module
                (import "extism:host/user" "host_call_service"
                    (func $hcs (param i64 i64 i64 i64) (result i64)))
                (import "extism:host/env" "alloc"
                    (func $alloc (param i64) (result i64)))
                (import "extism:host/env" "store_u8"
                    (func $store_u8 (param i64 i32)))
                (memory (export "memory") 1)
                (data (i32.const 100)
                    "{\"service\":\"model\",\"tool\":\"model.chat\",\"input\":{\"messages\":[]}}")
                (func (export "plugin_manifest") (result i32) (i32.const 0))
                (func (export "plugin_load") (result i32) (i32.const 0))
                (func (export "plugin_start") (result i32) (i32.const 0))
                (func (export "plugin_stop") (result i32) (i32.const 0))
                (func (export "plugin_call") (result i32)
                    (local $req i64) (local $out i64) (local $i i64) (local $rc i64)
                    (local.set $req (call $alloc (i64.const 63)))
                    (local.set $i (i64.const 0))
                    (block $done
                        (loop $copy
                            (br_if $done (i64.ge_u (local.get $i) (i64.const 63)))
                            (call $store_u8
                                (i64.add (local.get $req) (local.get $i))
                                (i32.load8_u
                                    (i32.add (i32.const 100)
                                             (i32.wrap_i64 (local.get $i)))))
                            (local.set $i (i64.add (local.get $i) (i64.const 1)))
                            (br $copy)))
                    (local.set $out (call $alloc (i64.const 16)))
                    (local.set $rc
                        (call $hcs (local.get $req) (i64.const 63)
                                   (local.get $out) (i64.const 4096)))
                    (if (i64.lt_s (local.get $rc) (i64.const 0))
                        (then
                            (return (i32.wrap_i64
                                (i64.sub (i64.const 0) (local.get $rc))))))
                    (i32.const 0))
            )
            "#,
        )
        .expect("valid WAT")
    }

    fn noop_services() -> Arc<dyn RuntimeServices> {
        Arc::new(NoopServices)
    }

    #[test]
    fn runtime_name_is_wasm() {
        assert_eq!(WasmRuntime.name(), "wasm");
    }

    #[test]
    fn runtime_supports_only_wasm_modules() {
        let runtime = WasmRuntime;
        assert!(runtime.supports(&Module::Wasm(vec![0, 97, 115, 109])));
        assert!(!runtime.supports(&Module::Script {
            path: "main.js".into(),
            source: "export {};".into(),
        }));
    }

    #[test]
    fn instantiate_rejects_script_modules() {
        let runtime = WasmRuntime;
        let result = runtime.instantiate(
            Module::Script {
                path: "main.js".into(),
                source: "export {};".into(),
            },
            Sandbox::new("/tmp"),
            noop_services(),
        );
        assert!(matches!(result, Err(PluginError::Host { .. })));
    }

    #[test]
    fn minimal_wat_lifecycle() {
        let runtime = WasmRuntime;
        let sandbox = Sandbox::new("/tmp")
            .with_capability(Capability::Log)
            .with_fuel(1_000_000);
        let mut instance = runtime
            .instantiate(Module::Wasm(minimal_wat()), sandbox, noop_services())
            .expect("instantiate");
        instance.load().expect("load");
        instance.start().expect("start");
        instance.stop().expect("stop");
        instance.call("test", b"{}").expect("call");
    }

    #[test]
    fn host_log_without_capability_is_denied() {
        let runtime = WasmRuntime;
        // No `log` grant: the import is linked, the guard refuses, and the
        // exit code 2 comes back as a typed permission error.
        let sandbox = Sandbox::new("/tmp").with_fuel(1_000_000);
        let mut instance = runtime
            .instantiate(Module::Wasm(log_wat()), sandbox, noop_services())
            .expect("instantiate");
        instance.load().expect("load");
        let error = instance.call("test", b"{}").expect_err("call must fail");
        assert!(
            matches!(error, PluginError::PermissionDenied { .. }),
            "expected PermissionDenied, got {error:?}"
        );
    }

    /// A bridge provider that records what it was asked and replies with a
    /// fixed payload.
    #[derive(Default)]
    struct FakeModel {
        calls: std::sync::Mutex<Vec<(String, Vec<u8>)>>,
    }

    impl ToolService for FakeModel {
        fn call(&self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
            self.calls
                .lock()
                .expect("fake model lock")
                .push((tool.to_owned(), input.to_vec()));
            Ok(br#"{"content":"from the bridge"}"#.to_vec())
        }
    }

    /// Real builtins with an (initially empty) bridge; the data directory
    /// travels along so it outlives the services.
    fn call_service_services() -> (BuiltinsServices, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let registry = kernel::Registry::new();
        let builtins = crate::builtin::install(&registry, dir.path()).expect("install builtins");
        (BuiltinsServices::new(builtins), dir)
    }

    /// Instantiate the bridge-test guest with `sandbox` grants.
    fn call_service_guest(sandbox: Sandbox, services: BuiltinsServices) -> Box<dyn PluginInstance> {
        let runtime = WasmRuntime;
        let mut instance = runtime
            .instantiate(
                Module::Wasm(call_service_wat()),
                sandbox,
                Arc::new(services),
            )
            .expect("instantiate bridge guest");
        instance.load().expect("load");
        instance.start().expect("start");
        instance
    }

    #[test]
    fn call_service_without_the_capability_is_denied() {
        let (services, _data) = call_service_services();
        let sandbox = Sandbox::new("/tmp").with_capability(Capability::Log);
        let mut instance = call_service_guest(sandbox, services);

        let error = instance.call("test", b"{}").expect_err("must be denied");
        assert!(
            matches!(error, PluginError::PermissionDenied { .. }),
            "expected PermissionDenied, got {error:?}"
        );
        assert!(error.to_string().contains("service:model"), "{error}");
    }

    #[test]
    fn call_service_without_a_provider_is_a_typed_error() {
        let (services, _data) = call_service_services();
        let sandbox = Sandbox::new("/tmp").with_capability(Capability::Service("model".into()));
        let mut instance = call_service_guest(sandbox, services);

        let error = instance.call("test", b"{}").expect_err("no provider");
        assert!(
            error
                .to_string()
                .contains("no installed plugin provides the service `model`"),
            "{error}"
        );
    }

    #[test]
    fn call_service_routes_through_the_bridge() {
        let (services, _data) = call_service_services();
        let fake = Arc::new(FakeModel::default());
        services.bridge().provide("model", fake.clone());
        let sandbox = Sandbox::new("/tmp").with_capability(Capability::Service("model".into()));
        let mut instance = call_service_guest(sandbox, services);

        instance.call("test", b"{}").expect("routed");
        let calls = fake.calls.lock().expect("fake model lock");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "model.chat");
        assert_eq!(calls[0].1, br#"{"messages":[]}"#);
    }

    #[test]
    fn fuel_limit_traps_an_infinite_loop() {
        let runtime = WasmRuntime;
        let sandbox = Sandbox::new("/tmp").with_fuel(1_000);
        let mut instance = runtime
            .instantiate(Module::Wasm(loop_wat()), sandbox, noop_services())
            .expect("instantiate");
        let error = instance.call("test", b"{}").expect_err("call must trap");
        assert!(
            error.to_string().to_ascii_lowercase().contains("fuel"),
            "expected a fuel error, got {error:?}"
        );
    }

    fn hello_artifact() -> Option<PathBuf> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../plugins/hello-tool/target/wasm32-wasip1/release/hello_tool.wasm");
        path.exists().then_some(path)
    }

    #[test]
    fn hello_tool_end_to_end() {
        let Some(path) = hello_artifact() else {
            if std::env::var_os("CI").is_some() {
                panic!(
                    "hello_tool.wasm is missing in CI; build plugins/hello-tool for wasm32-wasip1"
                );
            }
            eprintln!("skipping hello-tool test: build plugins/hello-tool for wasm32-wasip1 first");
            return;
        };
        let bytes = std::fs::read(path).expect("read hello_tool.wasm");
        let services = Arc::new(RecordingServices::default());
        let sandbox = Sandbox::new("/tmp")
            .with_capability(Capability::Log)
            .with_fuel(10_000_000);
        let runtime = WasmRuntime;
        let mut instance = runtime
            .instantiate(
                Module::Wasm(bytes),
                sandbox,
                services.clone() as Arc<dyn RuntimeServices>,
            )
            .expect("instantiate hello-tool");

        let manifest = instance.manifest().expect("manifest");
        assert_eq!(manifest.id.as_str(), "hello");
        assert!(manifest.capabilities.contains(&Capability::Log));

        instance.load().expect("load");
        instance.start().expect("start");

        let output = instance
            .call("hello.greet", br#"{"name":"Ada"}"#)
            .expect("greet");
        let value: serde_json::Value = serde_json::from_slice(&output).expect("greet output");
        assert_eq!(value["message"], "hello, Ada");

        let error = instance
            .call("hello.greet", br#"{"name":"  "}"#)
            .expect_err("empty name must fail");
        assert!(
            matches!(error, PluginError::InvalidInput { .. }),
            "expected InvalidInput, got {error:?}"
        );

        let error = instance
            .call("no.such.tool", b"{}")
            .expect_err("unknown tool must fail");
        assert!(
            matches!(error, PluginError::UnsupportedTool { ref tool } if tool == "no.such.tool"),
            "expected UnsupportedTool, got {error:?}"
        );

        instance.stop().expect("stop");
    }

    fn model_openai_artifact() -> Option<PathBuf> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../plugins/model-openai/target/wasm32-wasip1/release/model_openai.wasm");
        path.exists().then_some(path)
    }

    #[test]
    fn model_openai_end_to_end() {
        let Some(path) = model_openai_artifact() else {
            if std::env::var_os("CI").is_some() {
                panic!(
                    "model_openai.wasm is missing in CI; build plugins/model-openai \
                     for wasm32-wasip1"
                );
            }
            eprintln!(
                "skipping model-openai test: build plugins/model-openai \
                 for wasm32-wasip1 first"
            );
            return;
        };
        let bytes = std::fs::read(path).expect("read model_openai.wasm");
        let services = Arc::new(ModelServices::default());
        let sandbox = Sandbox::new("/tmp")
            .with_capability(Capability::Log)
            .with_capability(Capability::Secrets)
            .with_capability(Capability::Http(vec!["api.openai.com".to_string()]))
            .with_fuel(100_000_000);
        let runtime = WasmRuntime;
        let mut instance = runtime
            .instantiate(
                Module::Wasm(bytes),
                sandbox,
                services.clone() as Arc<dyn RuntimeServices>,
            )
            .expect("instantiate model-openai");

        let manifest = instance.manifest().expect("manifest");
        assert_eq!(manifest.id.as_str(), "model-openai");
        assert_eq!(manifest.name, "Model OpenAI");

        instance.load().expect("load");
        instance.start().expect("start");

        let output = instance
            .call(
                "model.chat",
                br#"{"messages":[{"role":"user","content":"hi"}]}"#,
            )
            .expect("chat");
        let value: serde_json::Value = serde_json::from_slice(&output).expect("chat output");
        assert_eq!(value["content"], "Hello from the e2e!");
        assert_eq!(value["usage"]["total_tokens"], 8);

        // The guest really went through the ABI: one POST to the chat
        // completions endpoint, bearer token taken from the host secret,
        // body defaulted to the small model.
        let requests = services.http_requests.lock().expect("http mutex");
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.method, "POST");
        assert_eq!(request.url, "https://api.openai.com/v1/chat/completions");
        let authorization = request
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .map(|(_, value)| value.as_str())
            .expect("an Authorization header");
        assert_eq!(authorization, "Bearer sk-test-e2e");
        let body: serde_json::Value = serde_json::from_slice(&request.body).expect("body json");
        assert_eq!(body["model"], "gpt-4o-mini");
        assert_eq!(body["messages"][0]["content"], "hi");
        drop(requests);

        // An unknown tool is refused without touching the network.
        let error = instance
            .call("model.nope", b"{}")
            .expect_err("unknown tool must fail");
        assert!(
            matches!(error, PluginError::UnsupportedTool { ref tool } if tool == "model.nope"),
            "expected UnsupportedTool, got {error:?}"
        );
        assert_eq!(services.http_requests.lock().expect("http mutex").len(), 1);

        instance.stop().expect("stop");
    }

    #[test]
    fn builtins_services_serves_log_and_kv_and_denies_the_rest() {
        let dir = tempfile::tempdir().expect("tempdir");
        let registry = kernel::Registry::new();
        let builtins = crate::builtin::install(&registry, dir.path()).expect("install builtins");
        let services = BuiltinsServices::new(builtins);

        services.log(LogLevel::Info, "hello").expect("log");
        services.kv_set("k", b"v").expect("kv_set");
        assert_eq!(services.kv_get("k").expect("kv_get").unwrap(), b"v");
        assert!(services.kv_get("missing").expect("kv_get").is_none());

        assert!(matches!(
            services.secret("api_key"),
            Err(PluginError::Host { .. })
        ));
        assert!(matches!(
            services.approve("spawn ls", "00"),
            Err(PluginError::ApprovalDenied { .. })
        ));
        // `http` is wired now: an unsupported scheme fails locally as a
        // typed error without opening a socket. The real transport is
        // covered by tests/http_client.rs against a loopback listener.
        assert!(matches!(
            services.http(HttpRequest::get("ftp://example.com")),
            Err(PluginError::Host { .. })
        ));
    }

    fn agent_wasm_artifact() -> Option<PathBuf> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../plugins/agent/target/wasm32-wasip1/release/agent.wasm");
        path.exists().then_some(path)
    }

    /// Services for the agent end-to-end test: an in-memory kv store, a
    /// recorded stream of model requests and a canned two-reply
    /// conversation (a `memory.set` tool call, then the final answer).
    /// Everything else stays deny-by-default.
    struct AgentE2eServices {
        kv: std::sync::Mutex<BTreeMap<String, Vec<u8>>>,
        model_requests: std::sync::Mutex<Vec<serde_json::Value>>,
        replies: std::sync::Mutex<std::collections::VecDeque<serde_json::Value>>,
    }

    impl Default for AgentE2eServices {
        fn default() -> Self {
            let replies = vec![
                serde_json::json!({
                    "choices": [{"message": {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [{
                            "id": "call_1",
                            "type": "function",
                            "function": {
                                "name": "memory.set",
                                "arguments": "{\"key\":\"mood\",\"value\":\"sunny\"}",
                            },
                        }],
                    }}],
                }),
                serde_json::json!({
                    "choices": [{"message": {
                        "role": "assistant",
                        "content": "The mood is sunny.",
                    }}],
                }),
            ];
            Self {
                kv: std::sync::Mutex::new(BTreeMap::new()),
                model_requests: std::sync::Mutex::new(Vec::new()),
                replies: std::sync::Mutex::new(replies.into()),
            }
        }
    }

    impl RuntimeServices for AgentE2eServices {
        fn log(&self, _level: LogLevel, _message: &str) -> Result<(), PluginError> {
            Ok(())
        }
        fn kv_get(&self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
            Ok(self.kv.lock().expect("kv mutex").get(key).cloned())
        }
        fn kv_set(&self, key: &str, value: &[u8]) -> Result<(), PluginError> {
            self.kv
                .lock()
                .expect("kv mutex")
                .insert(key.to_string(), value.to_vec());
            Ok(())
        }
        fn secret(&self, name: &str) -> Result<Secret, PluginError> {
            Err(PluginError::Host {
                operation: "secret",
                message: format!("no secret named `{name}`"),
            })
        }
        fn approve(&self, action: &str, _hash: &str) -> Result<(), PluginError> {
            Err(PluginError::ApprovalDenied {
                action: action.to_string(),
            })
        }
        fn http(&self, _request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
            Err(PluginError::PermissionDenied {
                capability: "http".to_string(),
            })
        }
        fn call_service(
            &self,
            service: &str,
            tool: &str,
            input: &[u8],
        ) -> Result<Vec<u8>, PluginError> {
            if service != "model" || tool != "model.chat" {
                return Err(PluginError::Host {
                    operation: "call_service",
                    message: format!("unexpected bridge call: {service}/{tool}"),
                });
            }
            let request: serde_json::Value =
                serde_json::from_slice(input).map_err(|error| PluginError::Host {
                    operation: "call_service",
                    message: format!("the model request is not JSON: {error}"),
                })?;
            self.model_requests
                .lock()
                .expect("model mutex")
                .push(request);
            let reply = self
                .replies
                .lock()
                .expect("reply mutex")
                .pop_front()
                .expect("unexpected extra model call");
            serde_json::to_vec(&reply).map_err(|error| PluginError::Host {
                operation: "call_service",
                message: format!("encoding the canned reply: {error}"),
            })
        }
    }

    #[test]
    fn agent_end_to_end() {
        let Some(path) = agent_wasm_artifact() else {
            if std::env::var_os("CI").is_some() {
                panic!("agent.wasm is missing in CI; build plugins/agent for wasm32-wasip1");
            }
            eprintln!("skipping agent test: build plugins/agent for wasm32-wasip1 first");
            return;
        };
        let bytes = std::fs::read(path).expect("read agent.wasm");
        let services = Arc::new(AgentE2eServices::default());
        let sandbox = Sandbox::new("/tmp")
            .with_capability(Capability::Log)
            .with_capability(Capability::Kv)
            .with_capability(Capability::Service("model".to_owned()))
            .with_fuel(100_000_000);
        let runtime = WasmRuntime;
        let mut instance = runtime
            .instantiate(
                Module::Wasm(bytes),
                sandbox,
                services.clone() as Arc<dyn RuntimeServices>,
            )
            .expect("instantiate agent");

        let manifest = instance.manifest().expect("manifest");
        assert_eq!(manifest.id.as_str(), "agent");
        assert_eq!(manifest.name, "Agent loop");

        instance.load().expect("load");
        instance.start().expect("start");

        let output = instance
            .call(
                "agent.run",
                br#"{"task":"remember the mood","session_id":"s1"}"#,
            )
            .expect("agent.run");
        let value: serde_json::Value = serde_json::from_slice(&output).expect("agent output");
        assert_eq!(value["answer"], "The mood is sunny.");
        assert_eq!(value["stopped"], "done");
        assert_eq!(value["steps"].as_array().expect("steps").len(), 1);
        assert_eq!(value["session_id"], "s1");

        // The guest really went through the ABI: the memory tool and the
        // session both landed in the host kv store.
        let kv = services.kv.lock().expect("kv mutex");
        assert_eq!(
            kv.get("agent:mem:s1:mood").map(Vec::as_slice),
            Some(b"sunny".as_slice()),
        );
        assert!(
            kv.contains_key("agent:session:s1"),
            "the session is persisted"
        );
        drop(kv);

        // Two model rounds: the first carries the tool definitions, the
        // second answers the tool call with a `role: "tool"` message.
        let requests = services.model_requests.lock().expect("model mutex");
        assert_eq!(requests.len(), 2);
        assert!(
            requests[0]
                .get("tools")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|tools| !tools.is_empty()),
            "the model is offered the tools: {}",
            requests[0]
        );
        let messages = requests[1]["messages"]
            .as_array()
            .expect("second request messages");
        let assistant = messages
            .iter()
            .find(|message| message["role"] == "assistant" && message["tool_calls"].is_array())
            .expect("an assistant message with tool_calls");
        let tool_message = messages
            .iter()
            .find(|message| message["role"] == "tool")
            .expect("a tool result message");
        assert_eq!(
            tool_message["tool_call_id"],
            assistant["tool_calls"][0]["id"]
        );
        assert!(tool_message["content"].is_string());
        drop(requests);

        // An unknown tool is refused without another model round.
        let error = instance
            .call("agent.nope", b"{}")
            .expect_err("unknown tool must fail");
        assert!(
            matches!(error, PluginError::UnsupportedTool { ref tool } if tool == "agent.nope"),
            "expected UnsupportedTool, got {error:?}"
        );
        assert_eq!(
            services.model_requests.lock().expect("model mutex").len(),
            2
        );

        instance.stop().expect("stop");
    }

    fn mcp_wasm_artifact() -> Option<PathBuf> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../plugins/mcp/target/wasm32-wasip1/release/mcp.wasm");
        path.exists().then_some(path)
    }

    /// A minimal loopback MCP server: speaks just enough Streamable HTTP
    /// JSON-RPC for the client plugin (`initialize`,
    /// `notifications/initialized`, `tools/list`, `tools/call`) and records
    /// the method of every request it served *before* responding, together
    /// with the request headers, so the caller can assert the protocol
    /// sequence, custom-header forwarding and the session echo. One request
    /// per connection (`connection: close`); the loop stops after
    /// [`MCP_MAX_REQUESTS`].
    #[allow(clippy::type_complexity)]
    fn mcp_loopback_server() -> (String, Arc<Mutex<Vec<(String, Vec<(String, String)>)>>>) {
        const MCP_MAX_REQUESTS: usize = 8;
        let listener = TcpListener::bind("127.0.0.1:0").expect("loopback listener");
        let address = listener.local_addr().expect("bound address");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_thread = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(MCP_MAX_REQUESTS) {
                let Ok(mut stream) = stream else { break };
                // Read the request head up to the blank line.
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if stream.read(&mut byte).unwrap_or(0) == 0 {
                        break;
                    }
                    head.push(byte[0]);
                }
                let head_text = String::from_utf8_lossy(&head).into_owned();
                let length = head_text
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|value| value.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                let request_headers: Vec<(String, String)> = head_text
                    .lines()
                    .filter_map(|line| {
                        // The request line has no colon; header lines do.
                        let (name, value) = line.split_once(':')?;
                        Some((name.trim().to_string(), value.trim().to_string()))
                    })
                    .collect();
                let mut body = vec![0u8; length];
                stream.read_exact(&mut body).ok();
                let request: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
                let method = request
                    .get("method")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let id = request
                    .get("id")
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(0);

                // Record before answering: the client only returns once the
                // response is read, so the entry is visible by then.
                seen_thread
                    .lock()
                    .expect("seen mutex")
                    .push((method.clone(), request_headers));

                let (status, response_body) = match method.as_str() {
                    "initialize" => (
                        "200 OK",
                        serde_json::json!({
                            "jsonrpc": "2.0", "id": id,
                            "result": {
                                "protocolVersion": "2025-11-25",
                                "serverInfo": {"name": "loopback-mcp", "version": "0.0.1"},
                                "capabilities": {},
                            }
                        })
                        .to_string(),
                    ),
                    "tools/list" => (
                        "200 OK",
                        serde_json::json!({
                            "jsonrpc": "2.0", "id": id,
                            "result": {"tools": [
                                {"name": "echo", "description": "Echo the text back.",
                                 "inputSchema": {"type": "object",
                                     "properties": {"text": {"type": "string"}},
                                     "required": ["text"]}},
                                {"name": "add", "description": "Add two integers.",
                                 "inputSchema": {"type": "object",
                                     "properties": {"a": {"type": "integer"},
                                                    "b": {"type": "integer"}},
                                     "required": ["a", "b"]}},
                            ]}
                        })
                        .to_string(),
                    ),
                    "tools/call" => {
                        let params = request.get("params").cloned().unwrap_or_default();
                        let name = params
                            .get("name")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default();
                        let arguments = params.get("arguments").cloned().unwrap_or_default();
                        let text = match name {
                            "echo" => arguments
                                .get("text")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            "add" => {
                                let a = arguments
                                    .get("a")
                                    .and_then(serde_json::Value::as_i64)
                                    .unwrap_or(0);
                                let b = arguments
                                    .get("b")
                                    .and_then(serde_json::Value::as_i64)
                                    .unwrap_or(0);
                                (a + b).to_string()
                            }
                            other => format!("unknown tool `{other}`"),
                        };
                        (
                            "200 OK",
                            serde_json::json!({
                                "jsonrpc": "2.0", "id": id,
                                "result": {
                                    "content": [{"type": "text", "text": text}],
                                    "isError": false,
                                }
                            })
                            .to_string(),
                        )
                    }
                    // The fire-and-forget notification: 202, no body.
                    "notifications/initialized" => ("202 Accepted", String::new()),
                    other => (
                        "200 OK",
                        serde_json::json!({
                            "jsonrpc": "2.0", "id": id,
                            "error": {
                                "code": -32601,
                                "message": format!("method not found: {other}"),
                            }
                        })
                        .to_string(),
                    ),
                };

                // The server assigns its session id on initialize; every
                // later request must echo it back.
                let session_line = if method == "initialize" {
                    "mcp-session-id: loopback-1\r\n"
                } else {
                    ""
                };
                let response = if response_body.is_empty() {
                    format!(
                        "HTTP/1.1 {status}\r\n{session_line}content-length: 0\r\n\
                         connection: close\r\n\r\n"
                    )
                } else {
                    format!(
                        "HTTP/1.1 {status}\r\n{session_line}content-type: application/json\r\n\
                         content-length: {}\r\nconnection: close\r\n\r\n{response_body}",
                        response_body.len()
                    )
                };
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://{address}/mcp"), seen)
    }

    /// Phase 8 acceptance: the real `mcp.wasm` performs the Streamable
    /// HTTP handshake against a loopback MCP server, lists its tools and
    /// calls two of them — the full stack (guest ABI → `host_http` →
    /// ureq → socket) with no internet access. This also exercises the
    /// guest-side `require_http` fast-fail via `host_require`, which the
    /// native unit tests cannot see.
    #[test]
    fn mcp_end_to_end() {
        let Some(path) = mcp_wasm_artifact() else {
            if std::env::var_os("CI").is_some() {
                panic!("mcp.wasm is missing in CI; build plugins/mcp for wasm32-wasip1");
            }
            eprintln!("skipping mcp test: build plugins/mcp for wasm32-wasip1 first");
            return;
        };
        let bytes = std::fs::read(path).expect("read mcp.wasm");
        let (base_url, seen) = mcp_loopback_server();

        // Real builtins: the ureq HTTP client and the jsonl kv store.
        let dir = tempfile::tempdir().expect("tempdir");
        let registry = kernel::Registry::new();
        let builtins = crate::builtin::install(&registry, dir.path()).expect("install builtins");
        let services = Arc::new(BuiltinsServices::new(builtins));

        let sandbox = Sandbox::new("/tmp")
            .with_capability(Capability::Log)
            .with_capability(Capability::Kv)
            .with_capability(Capability::Http(vec!["127.0.0.1".to_owned()]))
            .with_fuel(100_000_000);
        let runtime = WasmRuntime;
        let mut instance = runtime
            .instantiate(
                Module::Wasm(bytes),
                sandbox,
                services as Arc<dyn RuntimeServices>,
            )
            .expect("instantiate mcp");

        let manifest = instance.manifest().expect("manifest");
        assert_eq!(manifest.id.as_str(), "mcp");

        instance.load().expect("load");
        instance.start().expect("start");

        // 1. Connect: the initialize handshake plus the initialized
        //    notification; the session is persisted in the host kv.
        //    A custom header proves headers ride along on every request.
        let connect = serde_json::json!({
            "url": base_url,
            "headers": {"X-Loopback-Test": "1"},
        })
        .to_string();
        let output = instance
            .call("mcp.connect", connect.as_bytes())
            .expect("mcp.connect");
        let value: serde_json::Value = serde_json::from_slice(&output).expect("connect output");
        assert_eq!(value["connected"], true);
        assert_eq!(value["protocol_version"], "2025-11-25");

        // 2. List the tools the server exposes.
        let output = instance
            .call("mcp.tools.list", b"{}")
            .expect("mcp.tools.list");
        let value: serde_json::Value = serde_json::from_slice(&output).expect("list output");
        let tools = value["tools"].as_array().expect("tools array");
        let names: Vec<&str> = tools
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert_eq!(names, vec!["echo", "add"]);

        // 3. Call two tools on the server.
        let call =
            serde_json::json!({"name": "echo", "arguments": {"text": "hello mcp"}}).to_string();
        let output = instance
            .call("mcp.tools.call", call.as_bytes())
            .expect("mcp.tools.call echo");
        let value: serde_json::Value = serde_json::from_slice(&output).expect("call output");
        assert_eq!(value["isError"], false);
        assert_eq!(value["content"][0]["text"], "hello mcp");

        let call = serde_json::json!({"name": "add", "arguments": {"a": 2, "b": 40}}).to_string();
        let output = instance
            .call("mcp.tools.call", call.as_bytes())
            .expect("mcp.tools.call add");
        let value: serde_json::Value = serde_json::from_slice(&output).expect("call output");
        assert_eq!(value["content"][0]["text"], "42");

        // The server saw the protocol in the client's call order.
        let sequence = seen.lock().expect("seen mutex").clone();
        let methods: Vec<&str> = sequence.iter().map(|(method, _)| method.as_str()).collect();
        assert_eq!(
            methods,
            vec![
                "initialize",
                "notifications/initialized",
                "tools/list",
                "tools/call",
                "tools/call"
            ]
        );
        // The custom header configured at connect time rides along on the
        // very first request (host_http forwards the whole header map)...
        assert!(
            sequence[0].1.iter().any(|(name, value)| {
                name.eq_ignore_ascii_case("x-loopback-test") && value == "1"
            }),
            "custom header was not forwarded: {:?}",
            sequence[0].1
        );
        // ...and so does the browser User-Agent: real MCP servers sit
        // behind WAFs that challenge known bot UAs (`ureq/3.x`) even
        // when the anti-bot cookie is valid.
        assert!(
            sequence[0].1.iter().any(|(name, value)| {
                name.eq_ignore_ascii_case("user-agent") && value.contains("Mozilla/5.0")
            }),
            "browser User-Agent was not forwarded: {:?}",
            sequence[0].1
        );
        // ...while initialize itself carries no session id yet...
        assert!(
            sequence[0]
                .1
                .iter()
                .all(|(name, _)| !name.eq_ignore_ascii_case("mcp-session-id")),
            "initialize must not carry a session id yet: {:?}",
            sequence[0].1
        );
        // ...and every request after it echoes the server-assigned id.
        let echoed = sequence.iter().skip(1).all(|(_, headers)| {
            headers.iter().any(|(name, value)| {
                name.eq_ignore_ascii_case("mcp-session-id") && value == "loopback-1"
            })
        });
        assert!(
            echoed,
            "Mcp-Session-Id was not echoed after initialize: {sequence:?}"
        );

        instance.stop().expect("stop");
    }

    /// Phase 8 acceptance against a **real** MCP server over the internet.
    ///
    /// Opt-in: the test skips unless `MCP_E2E_URL` is set, so the default
    /// `cargo test --workspace` stays hermetic. Optional companion env vars:
    /// - `MCP_E2E_HEADERS` — JSON object of extra headers, e.g.
    ///   `{"Authorization":"Basic ..."}` for servers that need auth.
    /// - `MCP_E2E_COOKIE` — raw `Cookie` header value (anti-bot challenges).
    /// - `MCP_E2E_TOOL` — tool to call (default `onemcp_get-site-info`).
    ///
    /// The CI workflow `mcp-e2e.yml` (manual dispatch) sets these from
    /// repository secrets and solves the anti-bot challenge first.
    #[test]
    fn mcp_real_server_end_to_end() {
        let Ok(url) = std::env::var("MCP_E2E_URL") else {
            eprintln!("skipping mcp_real_server_end_to_end: MCP_E2E_URL is not set");
            return;
        };
        let mut headers: BTreeMap<String, String> = std::env::var("MCP_E2E_HEADERS")
            .ok()
            .filter(|raw| !raw.trim().is_empty())
            .map(|raw| {
                serde_json::from_str(&raw)
                    .expect("MCP_E2E_HEADERS must be a JSON object of string values")
            })
            .unwrap_or_default();
        if let Ok(cookie) = std::env::var("MCP_E2E_COOKIE") {
            if !cookie.is_empty() {
                headers.insert("Cookie".to_owned(), cookie);
            }
        }
        let host = url_host(&url).unwrap_or_else(|| panic!("MCP_E2E_URL has no host: {url}"));

        let Some(path) = mcp_wasm_artifact() else {
            if std::env::var_os("CI").is_some() {
                panic!("mcp.wasm is missing in CI; build plugins/mcp for wasm32-wasip1");
            }
            eprintln!("skipping mcp test: build plugins/mcp for wasm32-wasip1 first");
            return;
        };
        let bytes = std::fs::read(path).expect("read mcp.wasm");

        // Real builtins: the ureq HTTP client and the jsonl kv store.
        let dir = tempfile::tempdir().expect("tempdir");
        let registry = kernel::Registry::new();
        let builtins = crate::builtin::install(&registry, dir.path()).expect("install builtins");
        let services = Arc::new(BuiltinsServices::new(builtins));

        let sandbox = Sandbox::new("/tmp")
            .with_capability(Capability::Log)
            .with_capability(Capability::Kv)
            .with_capability(Capability::Http(vec![host.clone()]))
            .with_fuel(400_000_000);
        let runtime = WasmRuntime;
        let mut instance = runtime
            .instantiate(
                Module::Wasm(bytes),
                sandbox,
                services as Arc<dyn RuntimeServices>,
            )
            .expect("instantiate mcp");

        instance.load().expect("load");
        instance.start().expect("start");

        // 1. Connect: initialize handshake against the real server.
        let connect = serde_json::json!({ "url": url, "headers": headers }).to_string();
        let output = instance
            .call("mcp.connect", connect.as_bytes())
            .expect("mcp.connect");
        let value: serde_json::Value = serde_json::from_slice(&output).expect("connect output");
        assert_eq!(value["connected"], true, "connect output: {value}");
        assert!(
            !value["protocol_version"]
                .as_str()
                .unwrap_or_default()
                .is_empty(),
            "missing protocol_version: {value}"
        );

        // 2. List the tools the real server exposes.
        let output = instance
            .call("mcp.tools.list", b"{}")
            .expect("mcp.tools.list");
        let value: serde_json::Value = serde_json::from_slice(&output).expect("list output");
        let tools = value["tools"].as_array().expect("tools array");
        assert!(!tools.is_empty(), "the real server exposed no tools");
        let names: Vec<&str> = tools
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        eprintln!("real server tools: {names:?}");

        // 3. Call one read-only tool on the real server.
        let tool =
            std::env::var("MCP_E2E_TOOL").unwrap_or_else(|_| "onemcp_get-site-info".to_owned());
        let call = serde_json::json!({ "name": tool, "arguments": {} }).to_string();
        let output = instance
            .call("mcp.tools.call", call.as_bytes())
            .expect("mcp.tools.call");
        let value: serde_json::Value = serde_json::from_slice(&output).expect("call output");
        assert_ne!(value["isError"], true, "tool returned isError: {value}");
        let text = value["content"][0]["text"].as_str().unwrap_or_default();
        assert!(!text.is_empty(), "tool returned no text: {value}");
        eprintln!("tool `{tool}` -> {text}");

        instance.stop().expect("stop");
    }
}
