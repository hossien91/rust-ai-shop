//! Plugin runtime glue for the host.
//!
//! The WASM sandbox lives in the `wasm-engine` crate: [`WasmRuntime`] is a
//! re-export of its `PluginEngine`, which links the vendored extism kernel and
//! the `extism:host/user` host functions without the extism host crate. This
//! module keeps the host-side [`BuiltinsServices`] (log, storage, secrets,
//! HTTP, UI, service bridge) and the service bridge itself.
//!
//! `host_call_service` checks the caller's sandbox before it touches the
//! [`ServiceBridge`], which routes to the installed provider through
//! [`RuntimeServices::call_service`].

use std::collections::BTreeMap;
#[allow(unused_imports)]
use std::io::{Read, Write};
#[allow(unused_imports)]
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use exec_mgr::{ExecConfig, ExecError, ExecRequest, ExecutionManager};
use plugin_sdk::{
    HttpRequest, HttpResponse, LogLevel, PluginError, PluginInstance, RuntimeServices, Secret,
    ToolService,
};
use ureq::RequestExt;

use crate::builtin::{Builtins, Storage};

/// The wasmtime-backed runtime for `Module::Wasm` plugins.
pub use wasm_engine::PluginEngine as WasmRuntime;

/// Whole-request budget for one plugin HTTP call. LLM endpoints are slow:
/// a large chat completion can legitimately take a minute.
const HTTP_TIMEOUT: Duration = Duration::from_secs(120);
/// Connect budget, kept short so a dead endpoint fails fast instead of
/// holding the plugin call for the whole global timeout.
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest response body a plugin HTTP call may pull in; beyond this the
/// call is a typed error instead of unbounded memory growth.
const MAX_HTTP_BODY: u64 = 8 * 1024 * 1024;

/// Service name the native SQLite store is published under.
pub const STORAGE_SERVICE: &str = "storage";

/// Whether a tool reached through [`RuntimeServices::call_service`] is one of
/// the sensitive writes that must go through the core's two-step approval
/// gate instead. The plugin service bridge has no way to show a confirmation
/// or bind a token to the exact input, so it fails closed: the caller gets
/// `ApprovalDenied` and the user performs the operation over HTTP (`/call`,
/// `/plugins/*`, `/packages/*`) where the core mints and consumes the token.
fn service_tool_requires_approval(service: &str, tool: &str) -> bool {
    match service {
        STORAGE_SERVICE => storage_tool_is_write(tool),
        "ui" => matches!(tool, "ui.apply" | "ui.rollback"),
        "plugin" => matches!(
            tool,
            "plugin.install"
                | "plugin.uninstall"
                | "plugin.enable"
                | "plugin.disable"
                | "plugin.reload"
                | "plugin.rollback"
        ),
        "fs" => matches!(
            tool,
            "fs.write"
                | "write"
                | "fs.edit"
                | "edit"
                | "fs.mkdir"
                | "mkdir"
                | "fs.move"
                | "move"
                | "fs.copy"
                | "copy"
                | "fs.delete"
                | "delete"
                | "fs.export"
                | "export"
                | "fs.import"
                | "import"
        ),
        _ => false,
    }
}

pub struct BuiltinsServices {
    builtins: Builtins,
    bridge: ServiceBridge,
    ui_dir: Option<PathBuf>,
    workspace: Arc<crate::workspace::Workspace>,
    executor: Option<Arc<ExecutionManager>>,
}

impl BuiltinsServices {
    /// Wrap the installed builtins, with an empty service bridge.
    pub fn new(builtins: Builtins) -> Self {
        let storage = Arc::clone(&builtins.storage);
        let services = Self {
            builtins,
            bridge: ServiceBridge::default(),
            ui_dir: None,
            workspace: Arc::new(crate::workspace::Workspace::new(
                std::env::current_dir()
                    .unwrap_or_default()
                    .join("workspace"),
            )),
            executor: None,
        };
        services
            .bridge
            .provide(STORAGE_SERVICE, Arc::new(NativeStorageService { storage }));
        services
    }

    /// Install the execution manager that `host_exec` delegates to.
    pub fn with_executor(mut self, executor: Arc<ExecutionManager>) -> Self {
        self.executor = Some(executor);
        self
    }

    /// Build an execution manager from the `AISHOP_EXEC_*` environment (see
    /// [`ExecConfig::from_env`]) for `workspace_root` and install it.
    ///
    /// A configuration error is logged and leaves the services without an
    /// executor, so `host_exec` fails closed with "no execution manager"
    /// rather than silently falling back to a different policy.
    pub fn with_executor_from_env(mut self, workspace_root: &Path) -> Self {
        match ExecConfig::from_env(Some(workspace_root)).and_then(ExecConfig::build) {
            Ok(manager) => {
                let available = manager.has_available_backend();
                let summary = format!(
                    "execution manager installed: default backend `{}` ({})",
                    manager.default_backend(),
                    if available {
                        "available"
                    } else {
                        "no backend available yet"
                    }
                );
                let _ = self
                    .builtins
                    .log
                    .write(if available { "info" } else { "warn" }, &summary);
                self.executor = Some(Arc::new(manager));
            }
            Err(error) => {
                let summary = format!("execution manager disabled: {error}");
                let _ = self.builtins.log.write("warn", &summary);
            }
        }
        self
    }

    /// The installed execution manager, if any.
    pub fn executor(&self) -> Option<Arc<ExecutionManager>> {
        self.executor.clone()
    }

    /// Serve `host_ui` operations out of `ui_dir` (`filesDir/ui`).
    pub fn with_ui_dir(mut self, ui_dir: impl Into<PathBuf>) -> Self {
        self.ui_dir = Some(ui_dir.into());
        self
    }

    /// Serve `host_fs` workspace operations out of `workspace_dir`.
    pub fn with_workspace_dir(mut self, workspace_dir: impl Into<PathBuf>) -> Self {
        self.workspace = Arc::new(crate::workspace::Workspace::new(workspace_dir));
        self
    }

    /// Install the destination used by `fs.export` (Android MediaStore).
    pub fn with_export_sink(self, sink: Arc<dyn crate::workspace::ExportSink>) -> Self {
        self.workspace.set_export_sink(sink);
        self
    }

    /// The workspace root these services expose through `host_fs`.
    pub fn workspace_root(&self) -> PathBuf {
        self.workspace.root().to_path_buf()
    }

    /// The bridge these services route `call_service` through; publish
    /// providers into it as they start.
    pub fn bridge(&self) -> ServiceBridge {
        self.bridge.clone()
    }

    /// The native SQLite store shared by this services object.
    pub fn storage(&self) -> Arc<Storage> {
        Arc::clone(&self.builtins.storage)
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

/// Translate an execution-manager failure into the plugin-visible error.
fn exec_error_to_plugin(error: ExecError) -> PluginError {
    match error {
        ExecError::InvalidRequest(message) => PluginError::InvalidInput {
            tool: "host_exec".to_string(),
            reason: message,
        },
        ExecError::UnknownBackend(name) => PluginError::InvalidInput {
            tool: "host_exec".to_string(),
            reason: format!("unknown exec backend `{name}`"),
        },
        other => PluginError::Host {
            operation: "exec",
            message: other.to_string(),
        },
    }
}

/// A [`ToolService`] backed by one running WASM instance.
///
/// The instance sits behind a mutex because plugin calls need `&mut self`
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
        self.builtins
            .storage
            .try_get(key)
            .map(|value| value.map(String::into_bytes))
            .map_err(|error| PluginError::Host {
                operation: "kv_get",
                message: error.to_string(),
            })
    }

    fn kv_set(&self, key: &str, value: &[u8]) -> Result<(), PluginError> {
        let text = std::str::from_utf8(value).map_err(|error| PluginError::Host {
            operation: "kv_set",
            message: format!("value for `{key}` is not valid UTF-8: {error}"),
        })?;
        self.builtins
            .storage
            .set(key, text)
            .map_err(|error| PluginError::Host {
                operation: "kv_set",
                message: error.to_string(),
            })
    }

    fn kv_delete(&self, key: &str) -> Result<(), PluginError> {
        self.builtins
            .storage
            .remove(key)
            .map_err(|error| PluginError::Host {
                operation: "kv_delete",
                message: error.to_string(),
            })
    }

    fn kv_list(&self, prefix: &str) -> Result<Vec<(String, Vec<u8>)>, PluginError> {
        self.builtins
            .storage
            .try_list(prefix)
            .map(|entries| {
                entries
                    .into_iter()
                    .map(|(key, value)| (key, value.into_bytes()))
                    .collect()
            })
            .map_err(|error| PluginError::Host {
                operation: "kv_list",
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

    fn fs_request(
        &self,
        request: &[u8],
        capabilities: &[kernel::Capability],
    ) -> Result<Vec<u8>, PluginError> {
        let parsed = serde_json::from_slice::<serde_json::Value>(request).ok();
        let op = parsed
            .as_ref()
            .and_then(|value| {
                value
                    .get("op")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
                    .or_else(
                        || match value.get("mode").and_then(serde_json::Value::as_str) {
                            Some("read") => Some("read".to_string()),
                            Some("write") => Some("write".to_string()),
                            _ => None,
                        },
                    )
            })
            .unwrap_or_else(|| "unknown".to_string());
        let outcome = self.workspace.dispatch(request, capabilities);
        if matches!(
            op.as_str(),
            "write" | "edit" | "mkdir" | "move" | "copy" | "delete" | "import" | "export"
        ) {
            let target = parsed
                .as_ref()
                .and_then(|value| {
                    value
                        .get("path")
                        .or_else(|| value.get("from"))
                        .and_then(serde_json::Value::as_str)
                })
                .unwrap_or("");
            let target: String = target.chars().take(200).collect();
            let message = match &outcome {
                Ok(_) => format!("fs.{op} succeeded for `{target}`"),
                Err(error) => format!("fs.{op} failed for `{target}`: {error}"),
            };
            let level = if outcome.is_ok() { "info" } else { "warn" };
            let _ = self.builtins.log.write(level, &message);
        }
        outcome
    }

    fn call_service(
        &self,
        service: &str,
        tool: &str,
        input: &[u8],
    ) -> Result<Vec<u8>, PluginError> {
        // Fail closed for every sensitive write: service callers cannot
        // bypass the core's two-step approval gate. HTTP `/call`, `/plugins/*`
        // and `/packages/*` reach these operations through that gate instead.
        if service_tool_requires_approval(service, tool) {
            return Err(PluginError::ApprovalDenied {
                action: format!("{tool} on the `{service}` service"),
            });
        }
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
        let services = self.bridge.services();
        // Android without a working execution backend withholds the
        // `process` capability from every plugin (see `wasm_engine`'s
        // instantiate), so a `tool-shell` provider could never run there.
        // Keep its role out of the catalog instead of advertising a tool the
        // agent can only call to receive a permission error. With a PRoot
        // execution manager wired in, the role is published normally.
        if cfg!(target_os = "android") && !self.exec_available() {
            services
                .into_iter()
                .filter(|service| service != "shell")
                .collect()
        } else {
            services
        }
    }

    fn exec_available(&self) -> bool {
        self.executor
            .as_ref()
            .is_some_and(|executor| executor.has_available_backend())
    }

    fn exec_request(&self, request: &[u8]) -> Result<Vec<u8>, PluginError> {
        let Some(executor) = &self.executor else {
            return Err(PluginError::Host {
                operation: "exec",
                message: "no execution manager is configured on this host".to_string(),
            });
        };
        let request: ExecRequest =
            serde_json::from_slice(request).map_err(|error| PluginError::InvalidInput {
                tool: "host_exec".to_string(),
                reason: format!("invalid exec request: {error}"),
            })?;
        let result = executor.execute(request).map_err(exec_error_to_plugin)?;
        let reply = serde_json::json!({
            "status": result.exit_code.unwrap_or(-1),
            "stdout": String::from_utf8_lossy(&result.stdout),
            "stderr": String::from_utf8_lossy(&result.stderr),
            "exit_code": result.exit_code,
            "signal": result.signal,
            "timed_out": result.timed_out,
            "stdout_truncated": result.stdout_truncated,
            "stderr_truncated": result.stderr_truncated,
            "truncated": result.stdout_truncated || result.stderr_truncated,
            "backend": result.backend,
            "duration_ms": result.duration_ms,
            "session_id": result.session_id,
        });
        serde_json::to_vec(&reply).map_err(|error| PluginError::Host {
            operation: "exec",
            message: format!("could not encode exec result: {error}"),
        })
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

/// Tools published by the native storage service.
pub fn storage_tool_definitions() -> Vec<serde_json::Value> {
    use serde_json::json;
    vec![
        json!({
            "name": "storage.tools.list",
            "description": "List the storage service tools.",
            "input_schema": { "type": "object", "properties": {} },
        }),
        json!({
            "name": "storage.get",
            "description": "Read one value from the durable store by key.",
            "input_schema": {
                "type": "object",
                "properties": { "key": { "type": "string" } },
                "required": ["key"],
            },
        }),
        json!({
            "name": "storage.list",
            "description": "List stored entries whose key starts with `prefix`, sorted by key.",
            "input_schema": {
                "type": "object",
                "properties": { "prefix": { "type": "string" } },
            },
        }),
        json!({
            "name": "storage.put",
            "description": "Write a string value under a key (requires approval).",
            "input_schema": {
                "type": "object",
                "properties": {
                    "key": { "type": "string" },
                    "value": { "type": "string" },
                },
                "required": ["key", "value"],
            },
        }),
        json!({
            "name": "storage.delete",
            "description": "Delete a key (requires approval).",
            "input_schema": {
                "type": "object",
                "properties": { "key": { "type": "string" } },
                "required": ["key"],
            },
        }),
    ]
}

fn storage_operation(tool: &str) -> Option<&'static str> {
    match tool {
        "storage.tools.list" => Some("tools.list"),
        "storage.get" => Some("get"),
        "storage.list" => Some("list"),
        "storage.put" | "storage.set" => Some("put"),
        "storage.delete" | "storage.del" | "storage.remove" => Some("delete"),
        _ => None,
    }
}

/// Whether `tool` is a host-owned storage tool.
pub fn is_storage_tool(tool: &str) -> bool {
    storage_operation(tool).is_some()
}

/// Whether `tool` mutates the store and must pass the approval gate.
pub fn storage_tool_is_write(tool: &str) -> bool {
    matches!(storage_operation(tool), Some("put" | "delete"))
}

/// Dispatch one `storage.*` call against the native store. Shared by the
/// service bridge and the HTTP router's host-tool fallback.
pub fn call_storage_tool(
    storage: &Storage,
    tool: &str,
    input: &[u8],
) -> Result<Vec<u8>, PluginError> {
    use serde_json::{Value, json};
    let operation = storage_operation(tool).ok_or_else(|| PluginError::UnsupportedTool {
        tool: tool.to_string(),
    })?;
    let args: Value = if input.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(input).map_err(|error| {
            PluginError::invalid_input(tool, format!("invalid `{tool}` input: {error}"))
        })?
    };
    let string_arg = |name: &str| -> Result<&str, PluginError> {
        args.get(name).and_then(Value::as_str).ok_or_else(|| {
            PluginError::invalid_input(tool, format!("`{tool}` needs a string `{name}`"))
        })
    };
    let host_error = |error: storage_sqlite::SqliteError| PluginError::Host {
        operation: "storage",
        message: error.to_string(),
    };
    let result = match operation {
        "tools.list" => json!({ "tools": storage_tool_definitions() }),
        "get" => {
            let key = string_arg("key")?;
            match storage.try_get(key).map_err(host_error)? {
                Some(value) => json!({ "found": true, "key": key, "value": value }),
                None => json!({ "found": false, "key": key, "value": null }),
            }
        }
        "list" => {
            let prefix = args.get("prefix").and_then(Value::as_str).unwrap_or("");
            let entries = storage.try_list(prefix).map_err(host_error)?;
            let entries: Vec<Value> = entries
                .into_iter()
                .map(|(key, value)| json!({ "key": key, "value": value }))
                .collect();
            json!({ "prefix": prefix, "count": entries.len(), "entries": entries })
        }
        "put" => {
            let key = string_arg("key")?;
            let value = string_arg("value")?;
            storage.set(key, value).map_err(host_error)?;
            json!({ "ok": true, "key": key })
        }
        "delete" => {
            let key = string_arg("key")?;
            let existed = storage.try_get(key).map_err(host_error)?.is_some();
            storage.remove(key).map_err(host_error)?;
            json!({ "key": key, "deleted": existed })
        }
        _ => unreachable!("storage_operation only returns known operations"),
    };
    serde_json::to_vec(&result).map_err(|error| PluginError::Internal {
        message: format!("encoding `{tool}` result: {error}"),
    })
}

/// [`ToolService`] adapter around [`call_storage_tool`].
struct NativeStorageService {
    storage: Arc<Storage>,
}

impl ToolService for NativeStorageService {
    fn call(&self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        call_storage_tool(&self.storage, tool, input)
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

#[cfg(test)]
mod tests {
    use super::*;

    use kernel::Capability;
    use plugin_sdk::{Module, PluginRuntime, Sandbox};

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
        kv: std::sync::Mutex<BTreeMap<String, Vec<u8>>>,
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
            let body = if request.method.as_str() == "GET" && request.url.ends_with("/models") {
                br#"{"data":[{"id":"gpt-4o-mini"},{"id":"inferway/fast"}]}"#.to_vec()
            } else {
                br#"{"choices":[{"message":{"role":"assistant","content":"Hello from the e2e!"}}],"usage":{"prompt_tokens":3,"completion_tokens":5,"total_tokens":8}}"#.to_vec()
            };
            Ok(HttpResponse {
                status: 200,
                headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                body,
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

    fn call_storage_json(
        storage: &Storage,
        tool: &str,
        input: serde_json::Value,
    ) -> Result<serde_json::Value, PluginError> {
        let output = call_storage_tool(storage, tool, input.to_string().as_bytes())?;
        Ok(serde_json::from_slice(&output).expect("storage reply is JSON"))
    }

    #[test]
    fn storage_tools_cover_reads_writes_and_the_write_flag() {
        let (services, _data) = call_service_services();
        let storage = services.storage();

        let listed = call_storage_json(&storage, "storage.tools.list", serde_json::json!({}))
            .expect("tools.list");
        let names: Vec<&str> = listed["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "storage.tools.list",
                "storage.get",
                "storage.list",
                "storage.put",
                "storage.delete",
            ]
        );

        let put = call_storage_json(
            &storage,
            "storage.put",
            serde_json::json!({ "key": "agent/1", "value": "one" }),
        )
        .expect("put");
        assert_eq!(put, serde_json::json!({ "ok": true, "key": "agent/1" }));
        call_storage_json(
            &storage,
            "storage.set",
            serde_json::json!({ "key": "agent/2", "value": "two" }),
        )
        .expect("set alias");

        let get = call_storage_json(
            &storage,
            "storage.get",
            serde_json::json!({ "key": "agent/1" }),
        )
        .expect("get");
        assert_eq!(
            get,
            serde_json::json!({ "found": true, "key": "agent/1", "value": "one" })
        );
        let missing = call_storage_json(
            &storage,
            "storage.get",
            serde_json::json!({ "key": "agent/missing" }),
        )
        .expect("get missing");
        assert_eq!(
            missing,
            serde_json::json!({ "found": false, "key": "agent/missing", "value": null })
        );

        let list = call_storage_json(
            &storage,
            "storage.list",
            serde_json::json!({ "prefix": "agent/" }),
        )
        .expect("list");
        assert_eq!(
            list,
            serde_json::json!({
                "prefix": "agent/",
                "count": 2,
                "entries": [
                    { "key": "agent/1", "value": "one" },
                    { "key": "agent/2", "value": "two" },
                ],
            })
        );

        let deleted = call_storage_json(
            &storage,
            "storage.delete",
            serde_json::json!({ "key": "agent/1" }),
        )
        .expect("delete");
        assert_eq!(
            deleted,
            serde_json::json!({ "key": "agent/1", "deleted": true })
        );
        let again = call_storage_json(
            &storage,
            "storage.del",
            serde_json::json!({ "key": "agent/1" }),
        )
        .expect("delete missing");
        assert_eq!(
            again,
            serde_json::json!({ "key": "agent/1", "deleted": false })
        );

        assert!(is_storage_tool("storage.get"));
        assert!(!is_storage_tool("store.products.list"));
        for tool in [
            "storage.put",
            "storage.set",
            "storage.delete",
            "storage.del",
        ] {
            assert!(storage_tool_is_write(tool), "{tool} must ask for approval");
        }
        for tool in [
            "storage.tools.list",
            "storage.get",
            "storage.list",
            "store.products.create",
        ] {
            assert!(!storage_tool_is_write(tool), "{tool} must stay a read");
        }

        let error = call_storage_tool(&storage, "storage.get", b"{}").expect_err("get needs a key");
        assert!(
            matches!(error, PluginError::InvalidInput { .. }),
            "expected InvalidInput, got {error:?}"
        );
    }

    #[test]
    fn call_service_denies_storage_writes_and_allows_reads() {
        let (services, _data) = call_service_services();
        let read = services
            .call_service("storage", "storage.get", br#"{"key":"answer"}"#)
            .expect("reads pass through the native storage service");
        let value: serde_json::Value = serde_json::from_slice(&read).expect("reply");
        assert_eq!(value["found"], false);

        let error = services
            .call_service(
                "storage",
                "storage.put",
                br#"{"key":"answer","value":"42"}"#,
            )
            .expect_err("service callers cannot bypass storage approvals");
        assert!(
            matches!(error, PluginError::ApprovalDenied { .. }),
            "expected ApprovalDenied, got {error:?}"
        );
        assert_eq!(services.storage().get("answer"), None);

        // The same fail-closed rule covers the other sensitive writes: a
        // plugin cannot apply/roll back the UI or manage plugins through the
        // service bridge, because no approval token can be bound there.
        for (service, tool) in [
            ("ui", "ui.apply"),
            ("ui", "ui.rollback"),
            ("plugin", "plugin.install"),
            ("plugin", "plugin.uninstall"),
            ("plugin", "plugin.enable"),
            ("plugin", "plugin.disable"),
            ("plugin", "plugin.reload"),
            ("plugin", "plugin.rollback"),
            ("fs", "fs.write"),
            ("fs", "fs.edit"),
            ("fs", "fs.mkdir"),
            ("fs", "fs.move"),
            ("fs", "fs.copy"),
            ("fs", "fs.delete"),
            ("fs", "fs.export"),
            ("fs", "fs.import"),
        ] {
            let error = services
                .call_service(service, tool, b"{}")
                .expect_err("sensitive writes are refused on the service bridge");
            assert!(
                matches!(error, PluginError::ApprovalDenied { .. }),
                "{service}/{tool}: expected ApprovalDenied, got {error:?}"
            );
        }
        // Read-only UI/plugin diagnostics still pass the gate check (they
        // fail later with a plain host error when no provider is published).
        for (service, tool) in [
            ("ui", "ui.read"),
            ("plugin", "plugin.invoke"),
            ("fs", "fs.list"),
            ("fs", "fs.read"),
            ("fs", "fs.content"),
            ("fs", "fs.stat"),
            ("fs", "fs.search"),
            ("fs", "fs.tools.list"),
        ] {
            let error = services
                .call_service(service, tool, b"{}")
                .expect_err("no provider is published in this fixture");
            assert!(
                !matches!(error, PluginError::ApprovalDenied { .. }),
                "{service}/{tool}: reads must not be refused as approvals, got {error:?}"
            );
        }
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
            .with_capability(Capability::Kv)
            .with_capability(Capability::Secrets)
            .with_capability(Capability::Http(vec!["*".to_string()]))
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

        // Profiles really round-trip through guest KV, and the guest's HTTP
        // guard asks the host instead of hardcoding api.openai.com: listing
        // models on a different host must succeed under `http:*`.
        let saved = instance
            .call(
                "model.profiles.save",
                br#"{"id":"inferway","name":"Inferway","base_url":"https://api.inferway.ai/v1","keys":["missing_key","openai_api_key"],"models":["gpt-4o-mini","inferway/fast"],"default_model":"gpt-4o-mini"}"#,
            )
            .expect("save profile");
        let saved: serde_json::Value = serde_json::from_slice(&saved).expect("save output");
        let inferway = saved["profiles"]
            .as_array()
            .expect("profiles array")
            .iter()
            .find(|profile| profile["id"] == "inferway")
            .expect("saved inferway profile");
        assert_eq!(inferway["base_url"], "https://api.inferway.ai/v1");

        let listed = instance
            .call(
                "model.list_models",
                br#"{"base_url":"https://api.inferway.ai/v1","keys":["missing_key","openai_api_key"]}"#,
            )
            .expect("list models on a configured host");
        let listed: serde_json::Value = serde_json::from_slice(&listed).expect("list output");
        assert_eq!(listed["models"][0]["id"], "gpt-4o-mini");
        assert_eq!(listed["models"][1]["id"], "inferway/fast");

        instance
            .call(
                "model.chat",
                br#"{"model":"inferway/fast","messages":[{"role":"user","content":"hi"}]}"#,
            )
            .expect("chat via saved profile");
        let requests = services.http_requests.lock().expect("http mutex");
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[1].method, "GET");
        assert_eq!(requests[1].url, "https://api.inferway.ai/v1/models");
        assert_eq!(requests[2].method, "POST");
        assert_eq!(
            requests[2].url,
            "https://api.inferway.ai/v1/chat/completions"
        );
        let body: serde_json::Value =
            serde_json::from_slice(&requests[2].body).expect("profile chat body");
        assert_eq!(body["model"], "inferway/fast");
        drop(requests);

        // An unknown tool is refused without touching the network.
        let error = instance
            .call("model.nope", b"{}")
            .expect_err("unknown tool must fail");
        assert!(
            matches!(error, PluginError::UnsupportedTool { ref tool } if tool == "model.nope"),
            "expected UnsupportedTool, got {error:?}"
        );
        assert_eq!(services.http_requests.lock().expect("http mutex").len(), 3);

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
    /// conversation (a `memory_set` tool call, then the final answer).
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
                                "name": "memory_set",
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
        let host = crate::workspace::url_host(&url)
            .unwrap_or_else(|| panic!("MCP_E2E_URL has no host: {url}"));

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
