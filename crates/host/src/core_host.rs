//! Native [`CoreHost`] implementation: the bridge between the pure-policy
//! core (`raishop_core`) and the host's real filesystem, editable UI, plugin
//! backend and HTTPS stack.
//!
//! Every method mirrors the `host_*` imports frozen in `docs/CORE-ABI-fa.md`.
//! The core runs the same code natively (tests, the desktop `serve` command)
//! and as `core.wasm` inside the WebAssembly engine, so all policy lives in
//! one place while the operating-system access stays here.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use plugin_sdk::{HttpMethod, HttpRequest};
use raishop_core::host::{CoreHost, HostError, HostResult};
use serde_json::{Value, json};

use crate::core_store::{self, CoreError};
use crate::serve::ToolBackend;
use crate::tls_http;
use crate::ui_store;

/// Maximum accepted request body for `host_http`.
const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;
/// Maximum accepted response body for `host_http`.
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum file size read through `host_fs`.
const MAX_FS_READ_BYTES: u64 = 16 * 1024 * 1024;
/// Hard timeout for one `host_http` request.
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Hosts the core's own download logic is always allowed to reach: the
/// rolling `plugins` release assets live on GitHub.
const RELEASE_HOSTS: [&str; 4] = [
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "raw.githubusercontent.com",
];

/// The scoped root directories exposed to the core through `host_fs` and
/// `host_ui`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreRoots {
    /// `<filesDir>/core`: the A/B core store (`current/`, `previous/`, ...).
    pub core: PathBuf,
    /// `<filesDir>`: `access.json`, `providers.json`, ... and the host log.
    pub data: PathBuf,
    /// `<filesDir>/plugins`: installed plugin bundles.
    pub plugins: PathBuf,
    /// `<filesDir>/ui`: the editable UI (live files in `current/`).
    pub ui: PathBuf,
    /// Directory holding `host.log.jsonl`; defaults to [`CoreRoots::data`].
    pub logs: PathBuf,
}

impl CoreRoots {
    /// Build the roots for the standard layout. `logs` defaults to `data`,
    /// matching the host's own `host.log.jsonl`.
    pub fn new(
        core: impl Into<PathBuf>,
        data: impl Into<PathBuf>,
        plugins: impl Into<PathBuf>,
        ui: impl Into<PathBuf>,
    ) -> Self {
        let data = data.into();
        Self {
            core: core.into(),
            logs: data.clone(),
            data,
            plugins: plugins.into(),
            ui: ui.into(),
        }
    }
}

/// The real host side of [`CoreHost`]: filesystem roots, the plugin backend,
/// the HTTP client and the clock, with the same allowlist and traversal
/// guards the native server used before the core took over the routes.
#[derive(Clone)]
pub struct NativeCoreHost {
    backend: Arc<dyn ToolBackend>,
    roots: CoreRoots,
    platform: String,
    host_version: String,
    catalog_url: Arc<std::sync::RwLock<String>>,
    started: Instant,
}

impl NativeCoreHost {
    /// Build a host for `backend` over `roots`.
    ///
    /// `catalog_url` is the configured default v2 catalog; its host (when the
    /// URL is a valid `https://` URL) joins the fixed release hosts in the
    /// `host_http` allowlist.
    pub fn new(
        backend: Arc<dyn ToolBackend>,
        roots: CoreRoots,
        platform: impl Into<String>,
        host_version: impl Into<String>,
        catalog_url: impl Into<String>,
    ) -> Self {
        Self {
            backend,
            roots,
            platform: platform.into(),
            host_version: host_version.into(),
            catalog_url: Arc::new(std::sync::RwLock::new(catalog_url.into())),
            started: Instant::now(),
        }
    }

    /// The roots this host serves.
    pub fn roots(&self) -> &CoreRoots {
        &self.roots
    }

    fn catalog_url(&self) -> String {
        self.catalog_url
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn root(&self, name: &str) -> HostResult<&Path> {
        match name {
            "core" => Ok(&self.roots.core),
            "data" => Ok(&self.roots.data),
            "plugins" => Ok(&self.roots.plugins),
            "ui" => Ok(&self.roots.ui),
            "logs" => Ok(&self.roots.logs),
            other => Err(HostError::InvalidInput(format!(
                "unknown fs root `{other}`"
            ))),
        }
    }

    fn allowed_host(&self, host: &str) -> bool {
        if RELEASE_HOSTS.contains(&host) {
            return true;
        }
        let catalog_url = self.catalog_url();
        match https_host(&catalog_url) {
            Ok(catalog_host) => catalog_host == host,
            Err(_) => false,
        }
    }
}

impl CoreHost for NativeCoreHost {
    fn log(&self, level: i32, message: &str) {
        let level_name = match level {
            0 => "error",
            1 => "warn",
            2 => "info",
            3 => "debug",
            _ => "trace",
        };
        let line = json!({
            "ts_ms": system_now_ms(),
            "level": level_name,
            "source": "core",
            "message": message,
        });
        core_store::append_host_log(&self.roots.logs, &line.to_string());
        if level <= 1 {
            eprintln!("core: {message}");
        }
    }

    fn http(&self, request: &[u8]) -> HostResult<Vec<u8>> {
        let request = parse_object(request)?;
        let url = string_field(&request, "url")?.trim();
        let method_text = request
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("GET")
            .to_ascii_uppercase();
        let method = match method_text.as_str() {
            "GET" => HttpMethod::Get,
            "POST" => HttpMethod::Post,
            "PUT" => HttpMethod::Put,
            "PATCH" => HttpMethod::Patch,
            "DELETE" => HttpMethod::Delete,
            other => {
                return Err(HostError::InvalidInput(format!(
                    "unsupported http method `{other}`"
                )));
            }
        };
        let host = https_host(url)?;
        if !self.allowed_host(&host) {
            return Err(HostError::PermissionDenied(format!(
                "http host `{host}` is not allowed"
            )));
        }

        let mut headers: Vec<(String, String)> = Vec::new();
        if let Some(list) = request.get("headers")
            && !list.is_null()
        {
            let list = list.as_array().ok_or_else(|| {
                HostError::InvalidInput("`headers` must be an array of pairs".to_string())
            })?;
            for pair in list {
                let pair = pair
                    .as_array()
                    .filter(|pair| pair.len() == 2)
                    .ok_or_else(|| {
                        HostError::InvalidInput(
                            "each header must be a [name, value] pair".to_string(),
                        )
                    })?;
                let name = pair[0].as_str().ok_or_else(|| {
                    HostError::InvalidInput("header name must be a string".to_string())
                })?;
                let value = pair[1].as_str().ok_or_else(|| {
                    HostError::InvalidInput("header value must be a string".to_string())
                })?;
                if name.is_empty()
                    || name
                        .bytes()
                        .any(|byte| byte == b'\r' || byte == b'\n' || byte == b':')
                    || value.bytes().any(|byte| byte == b'\r' || byte == b'\n')
                {
                    return Err(HostError::InvalidInput(
                        "invalid http header name or value".to_string(),
                    ));
                }
                headers.push((name.to_string(), value.to_string()));
            }
        }

        let body = match request.get("body_b64") {
            Some(Value::String(encoded)) if !encoded.is_empty() => {
                STANDARD.decode(encoded).map_err(|error| {
                    HostError::InvalidInput(format!("`body_b64` is not base64: {error}"))
                })?
            }
            _ => Vec::new(),
        };
        if body.len() > MAX_REQUEST_BYTES {
            return Err(HostError::InvalidInput(format!(
                "http request body is too large ({} bytes)",
                body.len()
            )));
        }

        let header_refs: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let outgoing = HttpRequest {
            method,
            url,
            headers: &header_refs,
            body: &body,
        };
        let response = tls_http::fetch(&outgoing, HTTP_TIMEOUT)
            .map_err(|error| HostError::Error(error.to_string()))?;
        if response.body.len() > MAX_RESPONSE_BYTES {
            return Err(HostError::Error(format!(
                "response from `{host}` is too large ({} bytes)",
                response.body.len()
            )));
        }
        let headers: Vec<Value> = response
            .headers
            .iter()
            .map(|(name, value)| json!([name, value]))
            .collect();
        Ok(json_bytes(json!({
            "status": response.status,
            "headers": headers,
            "body_b64": STANDARD.encode(&response.body),
        })))
    }

    fn fs(&self, request: &[u8]) -> HostResult<Vec<u8>> {
        let request = parse_object(request)?;
        let root_name = string_field(&request, "root")?;
        let op = string_field(&request, "op")?;
        let path = string_field(&request, "path")?;
        let root = self.root(root_name)?;
        let relative = core_store::safe_relative(path).map_err(core_error)?;

        match op {
            "read" => {
                let resolved = core_store::resolve_read(root, &relative).map_err(core_error)?;
                let metadata = fs::metadata(&resolved)
                    .map_err(|error| HostError::Error(format!("reading `{path}`: {error}")))?;
                if metadata.len() > MAX_FS_READ_BYTES {
                    return Err(HostError::Error(format!(
                        "`{path}` is too large to read through host_fs"
                    )));
                }
                fs::read(&resolved)
                    .map_err(|error| HostError::Error(format!("reading `{path}`: {error}")))
            }
            "write" => {
                let encoded = request
                    .get("content_b64")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let bytes = STANDARD.decode(encoded).map_err(|error| {
                    HostError::InvalidInput(format!("`content_b64` is not base64: {error}"))
                })?;
                let target = core_store::resolve_write(root, &relative).map_err(core_error)?;
                write_atomic(&target, &bytes)
                    .map_err(|error| HostError::Error(format!("writing `{path}`: {error}")))?;
                Ok(json_bytes(json!({ "ok": true })))
            }
            "list" => {
                let directory = existing_entry(root, &relative, path)?;
                let metadata = fs::metadata(&directory)
                    .map_err(|error| HostError::Error(format!("reading `{path}`: {error}")))?;
                if !metadata.is_dir() {
                    return Err(HostError::Error(format!("`{path}` is not a directory")));
                }
                let mut entries = Vec::new();
                let listing = fs::read_dir(&directory)
                    .map_err(|error| HostError::Error(format!("listing `{path}`: {error}")))?;
                for entry in listing {
                    let entry = entry
                        .map_err(|error| HostError::Error(format!("listing `{path}`: {error}")))?;
                    let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
                        continue;
                    };
                    let kind = if metadata.file_type().is_symlink() {
                        "symlink"
                    } else if metadata.is_dir() {
                        "dir"
                    } else {
                        "file"
                    };
                    entries.push(json!({
                        "name": entry.file_name().to_string_lossy(),
                        "kind": kind,
                        "size": if metadata.is_file() { metadata.len() } else { 0 },
                    }));
                }
                entries.sort_by(|left, right| {
                    left["name"]
                        .as_str()
                        .unwrap_or_default()
                        .cmp(right["name"].as_str().unwrap_or_default())
                });
                Ok(json_bytes(json!({ "entries": entries })))
            }
            "stat" => {
                let Ok(directory) = fs::canonicalize(root) else {
                    return Ok(json_bytes(json!({ "exists": false })));
                };
                let candidate = directory.join(&relative);
                let Ok(metadata) = fs::symlink_metadata(&candidate) else {
                    return Ok(json_bytes(json!({ "exists": false })));
                };
                if metadata.file_type().is_symlink() {
                    return Ok(json_bytes(json!({ "exists": true, "kind": "symlink" })));
                }
                let Ok(resolved) = fs::canonicalize(&candidate) else {
                    return Ok(json_bytes(json!({ "exists": false })));
                };
                if !resolved.starts_with(&directory) {
                    return Err(HostError::InvalidInput(
                        "path escapes the base directory".to_string(),
                    ));
                }
                let kind = if metadata.is_dir() { "dir" } else { "file" };
                Ok(json_bytes(json!({
                    "exists": true,
                    "kind": kind,
                    "size": if metadata.is_file() { metadata.len() } else { 0 },
                })))
            }
            "mkdir" => {
                let leaf = core_store::resolve_write(root, &relative).map_err(core_error)?;
                fs::create_dir_all(&leaf)
                    .map_err(|error| HostError::Error(format!("creating `{path}`: {error}")))?;
                Ok(json_bytes(json!({ "ok": true })))
            }
            "remove" => {
                remove_entry(root, &relative, path)?;
                Ok(json_bytes(json!({ "ok": true })))
            }
            other => Err(HostError::InvalidInput(format!(
                "unsupported fs operation `{other}`"
            ))),
        }
    }

    fn clock(&self, _request: &[u8]) -> HostResult<Vec<u8>> {
        Ok(json_bytes(json!({
            "now_ms": system_now_ms(),
            "monotonic_ms": self.started.elapsed().as_millis() as u64,
        })))
    }

    fn ui(&self, request: &[u8]) -> HostResult<Vec<u8>> {
        let request = parse_object(request)?;
        let op = string_field(&request, "op")?;
        match op {
            "status" => Ok(json_bytes(ui_store::status(&self.roots.ui))),
            "reload" => {
                let reload = ui_store::bump_reload(&self.roots.ui)
                    .map_err(|error| HostError::Error(error.to_string()))?;
                Ok(json_bytes(json!({ "ok": true, "reload": reload })))
            }
            "read" => {
                let path = string_field(&request, "path")?;
                let relative = ui_relative(path)?;
                let current = self.roots.ui.join(ui_store::CURRENT);
                let base = if current.is_dir() {
                    current
                } else {
                    self.roots.ui.clone()
                };
                let resolved =
                    core_store::resolve_read(&base, &relative).map_err(|error| match error {
                        CoreError::Invalid(message) => HostError::InvalidInput(message),
                        other => HostError::Error(other.to_string()),
                    })?;
                let metadata = fs::metadata(&resolved).map_err(|error| {
                    HostError::Error(format!("reading ui file `{path}`: {error}"))
                })?;
                if metadata.len() > MAX_FS_READ_BYTES {
                    return Err(HostError::Error(format!(
                        "ui file `{path}` is too large to serve"
                    )));
                }
                fs::read(&resolved)
                    .map_err(|error| HostError::Error(format!("reading ui file `{path}`: {error}")))
            }
            other => Err(HostError::InvalidInput(format!(
                "unknown ui operation `{other}`"
            ))),
        }
    }

    fn plugin(&self, request: &[u8]) -> HostResult<Vec<u8>> {
        let request = parse_object(request)?;
        let op = string_field(&request, "op")?;
        let reply: Result<Value, String> = match op {
            "tools" => Ok(json!({ "tools": self.backend.tools() })),
            "is_write" => {
                let tool = string_field(&request, "tool")?;
                Ok(json!({ "write": self.backend.is_write(tool) }))
            }
            "routes" => {
                let routes: Vec<Value> = self
                    .backend
                    .routes()
                    .into_iter()
                    .map(|route| {
                        json!({
                            "method": route.method,
                            "path": route.path,
                            "tool": route.tool,
                        })
                    })
                    .collect();
                Ok(json!({ "routes": routes }))
            }
            "call" => {
                let tool = string_field(&request, "tool")?;
                let input = decode_input(&request)?;
                self.backend
                    .call(tool, &input)
                    .map(|output| json!({ "output_b64": STANDARD.encode(output) }))
            }
            "call_from" => {
                let plugin = string_field(&request, "plugin")?;
                let tool = string_field(&request, "tool")?;
                let input = decode_input(&request)?;
                self.backend
                    .call_from(plugin, tool, &input)
                    .map(|output| json!({ "output_b64": STANDARD.encode(output) }))
            }
            "providers" => Ok(self.backend.providers()),
            "select_provider" => {
                let role = string_field(&request, "role")?;
                let plugin = string_field(&request, "plugin")?;
                self.backend.select_provider(role, plugin)
            }
            "plugins" => Ok(self.backend.plugins()),
            "install" => {
                let Some(inner) = request.get("request") else {
                    return Err(HostError::InvalidInput(
                        "missing `request` for plugin install".to_string(),
                    ));
                };
                self.backend.install_plugin(inner)
            }
            "uninstall" => {
                let id = string_field(&request, "id")?;
                self.backend.uninstall_plugin(id)
            }
            "enable" => {
                let id = string_field(&request, "id")?;
                self.backend.set_plugin_enabled(id, true)
            }
            "disable" => {
                let id = string_field(&request, "id")?;
                self.backend.set_plugin_enabled(id, false)
            }
            "rollback" => {
                let plugin = request.get("plugin").and_then(Value::as_str);
                let steps = request
                    .get("steps")
                    .and_then(Value::as_u64)
                    .unwrap_or(1)
                    .clamp(1, 50) as usize;
                self.backend.rollback_plugins(plugin, steps)
            }
            "reload" => self.backend.reload_plugins(),
            other => {
                return Err(HostError::InvalidInput(format!(
                    "unknown plugin operation `{other}`"
                )));
            }
        };
        let value = reply.map_err(HostError::Error)?;
        serde_json::to_vec(&value)
            .map_err(|error| HostError::Error(format!("encoding plugin reply: {error}")))
    }

    fn info(&self, _request: &[u8]) -> HostResult<Vec<u8>> {
        Ok(json_bytes(json!({
            "platform": self.platform,
            "host_version": self.host_version,
            "abi": core_store::CORE_ABI_VERSION,
            "catalog_url": self.catalog_url(),
        })))
    }

    fn core_control(&self, request: &[u8]) -> HostResult<Vec<u8>> {
        let request = parse_object(request)?;
        let op = string_field(&request, "op")?;
        match op {
            "set_catalog_url" => {
                let url = string_field(&request, "url")?.trim();
                if !url.starts_with("https://") {
                    return Err(HostError::InvalidInput(
                        "catalog url must use https://".to_string(),
                    ));
                }
                let _host = https_host(url)?;
                match self.catalog_url.write() {
                    Ok(mut guard) => *guard = url.to_string(),
                    Err(poisoned) => *poisoned.into_inner() = url.to_string(),
                }
                Ok(json_bytes(json!({
                    "ok": true,
                    "catalog_url": url,
                })))
            }
            "install" => {
                let default_url = self.catalog_url();
                let url = request
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|url| !url.is_empty())
                    .unwrap_or(default_url.as_str());
                let force = request
                    .get("force")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let installed = if force {
                    crate::bootstrap::update_core(&self.roots.core, url)
                } else {
                    crate::bootstrap::ensure_core(&self.roots.core, url)
                }
                .map_err(|error| HostError::Error(error.to_string()))?;
                Ok(json_bytes(json!({
                    "ok": true,
                    "version": installed.version,
                    "sha256": installed.sha256,
                    "already_installed": installed.already_installed,
                })))
            }
            "rollback" => {
                let value = crate::core_store::rollback(&self.roots.core).map_err(core_error)?;
                Ok(json_bytes(value))
            }
            "install_ui" => {
                let default_url = self.catalog_url();
                let url = request
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|url| !url.is_empty())
                    .unwrap_or(default_url.as_str());
                let installed = crate::bootstrap::update_ui(&self.roots.ui, url)
                    .map_err(|error| HostError::Error(error.to_string()))?;
                Ok(json_bytes(json!({
                    "ok": true,
                    "version": installed.version,
                    "sha256": installed.sha256,
                    "bytes": installed.bytes,
                    "already_installed": installed.already_installed,
                })))
            }
            "rollback_ui" => {
                let value = crate::ui_store::rollback(&self.roots.ui)
                    .map_err(|error| HostError::Error(error.to_string()))?;
                Ok(json_bytes(value))
            }
            "status" => Ok(json_bytes(crate::core_store::status(&self.roots.core))),
            "restart" => Err(HostError::Error(
                "core restart is not available in-process".to_string(),
            )),
            other => Err(HostError::InvalidInput(format!(
                "unknown core-control operation `{other}`"
            ))),
        }
    }
}

/// Parse a host request: JSON object, with an empty body treated as `{}`.
fn parse_object(request: &[u8]) -> HostResult<Value> {
    if request.iter().all(u8::is_ascii_whitespace) {
        return Ok(json!({}));
    }
    let value: Value = serde_json::from_slice(request)
        .map_err(|error| HostError::InvalidInput(format!("request is not JSON: {error}")))?;
    if !value.is_object() {
        return Err(HostError::InvalidInput(
            "request must be a JSON object".to_string(),
        ));
    }
    Ok(value)
}

fn string_field<'a>(value: &'a Value, name: &str) -> HostResult<&'a str> {
    value
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| HostError::InvalidInput(format!("missing string field `{name}`")))
}

fn decode_input(request: &Value) -> HostResult<Vec<u8>> {
    match request.get("input_b64").and_then(Value::as_str) {
        Some(encoded) if !encoded.is_empty() => STANDARD.decode(encoded).map_err(|error| {
            HostError::InvalidInput(format!("`input_b64` is not base64: {error}"))
        }),
        _ => Ok(Vec::new()),
    }
}

fn core_error(error: CoreError) -> HostError {
    match error {
        CoreError::Invalid(message) => HostError::InvalidInput(message),
        other => HostError::Error(other.to_string()),
    }
}

fn json_bytes(value: Value) -> Vec<u8> {
    serde_json::to_vec(&value).unwrap_or_default()
}

fn system_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// Extract the lowercased host of an `https://` URL, refusing userinfo,
/// whitespace and anything that is not a plain host[:port].
fn https_host(url: &str) -> HostResult<String> {
    let Some(rest) = url.strip_prefix("https://") else {
        return Err(HostError::InvalidInput(
            "only https:// URLs are allowed".to_string(),
        ));
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(HostError::InvalidInput("URL has no valid host".to_string()));
    }
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty()
        || host.bytes().any(|byte| {
            byte.is_ascii_whitespace()
                || byte.is_ascii_control()
                || byte == b'\\'
                || byte == b'/'
                || byte == b'@'
        })
    {
        return Err(HostError::InvalidInput("URL has no valid host".to_string()));
    }
    Ok(host)
}

/// Resolve an existing entry under `base`, refusing escapes and symlinks.
fn existing_entry(base: &Path, relative: &Path, display: &str) -> HostResult<PathBuf> {
    let base_canon = fs::canonicalize(base).map_err(|error| {
        HostError::Error(format!("`{}` is not available: {error}", base.display()))
    })?;
    let candidate = base_canon.join(relative);
    let resolved = fs::canonicalize(&candidate)
        .map_err(|_| HostError::Error(format!("`{display}` does not exist")))?;
    if !resolved.starts_with(&base_canon) {
        return Err(HostError::InvalidInput(
            "path escapes the base directory".to_string(),
        ));
    }
    Ok(resolved)
}

/// Remove a file, symlink or directory under `base` without following a
/// symlink leaf or traversing symlinked ancestors.
fn remove_entry(base: &Path, relative: &Path, display: &str) -> HostResult<()> {
    let base_canon = fs::canonicalize(base)
        .map_err(|error| HostError::Error(format!("`{display}` is not available: {error}")))?;
    if let Some(parent) = relative.parent() {
        let mut probe = base_canon.clone();
        for component in parent.components() {
            probe.push(component);
            match fs::symlink_metadata(&probe) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(HostError::InvalidInput(
                        "path traverses a symlink".to_string(),
                    ));
                }
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => {
                    return Err(HostError::Error(format!(
                        "`{display}` is not a directory entry"
                    )));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Err(HostError::Error(format!("`{display}` does not exist")));
                }
                Err(error) => {
                    return Err(HostError::Error(format!("inspecting `{display}`: {error}")));
                }
            }
        }
    }
    let leaf = base_canon.join(relative);
    let metadata = match fs::symlink_metadata(&leaf) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(HostError::Error(format!("`{display}` does not exist")));
        }
        Err(error) => {
            return Err(HostError::Error(format!("inspecting `{display}`: {error}")));
        }
    };
    let result = if metadata.file_type().is_symlink() || metadata.is_file() {
        fs::remove_file(&leaf)
    } else if metadata.is_dir() {
        fs::remove_dir_all(&leaf)
    } else {
        return Err(HostError::Error(format!(
            "`{display}` is not a file or directory"
        )));
    };
    result.map_err(|error| HostError::Error(format!("removing `{display}`: {error}")))
}

/// Write `bytes` to `target` atomically (temp file in the same directory,
/// then rename) so a crash never leaves a half-written state file.
fn write_atomic(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = target
        .parent()
        .ok_or_else(|| std::io::Error::other("path has no parent directory"))?;
    fs::create_dir_all(parent)?;
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let temp = parent.join(format!(
        ".{name}.tmp-{}-{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&temp, bytes)?;
    if let Err(error) = fs::rename(&temp, target) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

/// Validate and decode a UI path sent by the core. The core passes the
/// `/ui/` suffix through untouched, so native owns the traversal check:
/// split on `/`, percent-decode each segment once, and refuse empty, `.`,
/// `..`, separators, NUL and anything else that is not a single safe name.
fn ui_relative(path: &str) -> HostResult<PathBuf> {
    if path.is_empty() || path.len() > 1024 {
        return Err(HostError::InvalidInput("invalid ui path".to_string()));
    }
    let mut decoded = Vec::new();
    for segment in path.split('/') {
        let Some(segment) = percent_decode(segment) else {
            return Err(HostError::InvalidInput("invalid ui path".to_string()));
        };
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.contains('/')
            || segment.contains('\\')
            || segment.contains('\0')
        {
            return Err(HostError::InvalidInput("invalid ui path".to_string()));
        }
        decoded.push(segment);
    }
    let joined = decoded.join("/");
    core_store::safe_relative(&joined)
        .map_err(|_| HostError::InvalidInput("invalid ui path".to_string()))
}

fn percent_decode(input: &str) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    struct NoopBackend;

    impl ToolBackend for NoopBackend {
        fn call(&self, _tool: &str, _input: &[u8]) -> Result<Vec<u8>, String> {
            Err("no tools".to_string())
        }
        fn tools(&self) -> Vec<Value> {
            Vec::new()
        }
    }

    fn host() -> (tempfile::TempDir, NativeCoreHost) {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let roots = CoreRoots::new(
            base.join("core"),
            base.join("data"),
            base.join("plugins"),
            base.join("ui"),
        );
        let host = NativeCoreHost::new(
            Arc::new(NoopBackend),
            roots,
            "desktop",
            "0.1.0",
            "https://github.com/example/releases/catalog-v2.json",
        );
        (temp, host)
    }

    fn fs_request(host: &NativeCoreHost, value: Value) -> HostResult<Vec<u8>> {
        host.fs(&serde_json::to_vec(&value).unwrap())
    }

    #[test]
    fn fs_reads_and_writes_inside_the_data_root() {
        let (_temp, host) = host();
        let write = fs_request(
            &host,
            json!({
                "root": "data",
                "op": "write",
                "path": "access.json",
                "content_b64": STANDARD.encode("{\"mode\":\"full\"}"),
            }),
        )
        .expect("write");
        assert_eq!(serde_json::from_slice::<Value>(&write).unwrap()["ok"], true);
        let read = fs_request(
            &host,
            json!({ "root": "data", "op": "read", "path": "access.json" }),
        )
        .expect("read");
        assert_eq!(read, b"{\"mode\":\"full\"}");
    }

    #[test]
    fn fs_refuses_traversal_and_unknown_roots() {
        let (_temp, host) = host();
        for path in ["../secret", "/etc/passwd", "a/../../b", "a\\b"] {
            let error = fs_request(&host, json!({ "root": "data", "op": "read", "path": path }))
                .unwrap_err();
            assert!(
                matches!(error, HostError::InvalidInput(_)),
                "{path}: {error:?}"
            );
        }
        let error = fs_request(
            &host,
            json!({ "root": "secrets", "op": "read", "path": "x" }),
        )
        .unwrap_err();
        assert!(matches!(error, HostError::InvalidInput(_)), "{error:?}");
    }

    #[test]
    fn ui_read_uses_current_and_rejects_traversal() {
        let (temp, host) = host();
        let ui = host.roots().ui.clone();
        fs::create_dir_all(ui.join("current")).unwrap();
        fs::write(ui.join("current").join("index.html"), "<h1>current</h1>").unwrap();
        fs::write(ui.join("index.html"), "<h1>flat</h1>").unwrap();
        fs::write(temp.path().join("secret.txt"), "secret").unwrap();

        let read = |path: &str| {
            host.ui(&serde_json::to_vec(&json!({ "op": "read", "path": path })).unwrap())
        };
        assert_eq!(read("index.html").unwrap(), b"<h1>current</h1>");
        for path in [
            "../secret.txt",
            "%2e%2e/secret.txt",
            "..%2fsecret.txt",
            "a//b",
            "a\\b",
            "",
        ] {
            let error = read(path).unwrap_err();
            assert!(
                matches!(error, HostError::InvalidInput(_)),
                "{path}: {error:?}"
            );
        }
        let missing = read("missing.txt").unwrap_err();
        assert!(matches!(missing, HostError::Error(_)), "{missing:?}");
    }

    #[test]
    fn ui_status_and_reload_go_through_ui_store() {
        let (_temp, host) = host();
        let status = host
            .ui(&serde_json::to_vec(&json!({ "op": "status" })).unwrap())
            .unwrap();
        let status: Value = serde_json::from_slice(&status).unwrap();
        assert!(status.get("state").is_some(), "{status}");
        let reload = host
            .ui(&serde_json::to_vec(&json!({ "op": "reload" })).unwrap())
            .unwrap();
        let reload: Value = serde_json::from_slice(&reload).unwrap();
        assert_eq!(reload, json!({ "ok": true, "reload": 1 }));
    }

    #[test]
    fn plugin_ops_map_to_the_backend() {
        let (_temp, host) = host();
        let op = |value: Value| host.plugin(&serde_json::to_vec(&value).unwrap());
        let tools = op(json!({ "op": "tools" })).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&tools).unwrap(),
            json!({ "tools": [] })
        );
        let routes = op(json!({ "op": "routes" })).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&routes).unwrap(),
            json!({ "routes": [] })
        );
        let is_write = op(json!({ "op": "is_write", "tool": "x" })).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&is_write).unwrap(),
            json!({ "write": false })
        );
        let error = op(json!({ "op": "call", "tool": "x", "input_b64": "" })).unwrap_err();
        assert!(matches!(error, HostError::Error(_)), "{error:?}");
        let unknown = op(json!({ "op": "nope" })).unwrap_err();
        assert!(matches!(unknown, HostError::InvalidInput(_)), "{unknown:?}");
    }

    #[test]
    fn http_allowlist_checks_scheme_and_host() {
        assert_eq!(https_host("https://github.com/a/b").unwrap(), "github.com");
        assert_eq!(
            https_host("https://GITHUB.com:443/a").unwrap(),
            "github.com"
        );
        assert!(https_host("http://github.com/a").is_err());
        assert!(https_host("https://user@github.com/a").is_err());
        assert!(https_host("https:///nohost").is_err());

        let (_temp, host) = host();
        assert!(host.allowed_host("github.com"));
        assert!(host.allowed_host("objects.githubusercontent.com"));
        assert!(!host.allowed_host("evil.example"));
        assert!(!host.allowed_host("github.com.evil.example"));

        let error = host
            .http(br#"{"url":"https://evil.example/catalog.json","method":"GET","headers":[]}"#)
            .unwrap_err();
        assert!(matches!(error, HostError::PermissionDenied(_)), "{error:?}");
        let error = host
            .http(br#"{"url":"http://github.com/x","method":"GET","headers":[]}"#)
            .unwrap_err();
        assert!(matches!(error, HostError::InvalidInput(_)), "{error:?}");
    }

    #[test]
    fn clock_and_info_report_the_host_identity() {
        let (_temp, host) = host();
        let clock: Value = serde_json::from_slice(&host.clock(b"{}").unwrap()).unwrap();
        assert!(clock["now_ms"].as_u64().unwrap() > 0);
        let info: Value = serde_json::from_slice(&host.info(b"").unwrap()).unwrap();
        assert_eq!(
            info,
            json!({
                "platform": "desktop",
                "host_version": "0.1.0",
                "abi": 1,
                "catalog_url": "https://github.com/example/releases/catalog-v2.json",
            })
        );
    }

    #[cfg(unix)]
    #[test]
    fn remove_does_not_follow_a_symlink_leaf() {
        let (temp, host) = host();
        let data = host.roots().data.clone();
        fs::create_dir_all(&data).unwrap();
        let outside = temp.path().join("outside.txt");
        fs::write(&outside, "keep").unwrap();
        std::os::unix::fs::symlink(&outside, data.join("link.txt")).unwrap();
        fs_request(
            &host,
            json!({ "root": "data", "op": "remove", "path": "link.txt" }),
        )
        .expect("remove link");
        assert!(outside.is_file(), "the symlink target must survive");
        assert!(!data.join("link.txt").exists());
    }
}
