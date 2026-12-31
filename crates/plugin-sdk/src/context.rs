//! The host surface a plugin is allowed to touch.
//!
//! [`Context`] mirrors the [`Capability`] enum exactly: a plugin gets a log
//! sink only with `Log`, a key-value store only with `Kv`, HTTP only with
//! `Http(hosts)`, secrets only with `Secrets` and process spawning only with
//! `Process` (and even then behind a user approval). The trait is the whole
//! world of a plugin; it never sees the [`kernel::Registry`], the filesystem
//! or the network directly.

use alloc::{format, string::String, vec::Vec};
use core::fmt;

use kernel::Capability;

use crate::{
    PluginError,
    capability::{allows, allows_fs, allows_http, allows_service, is_under},
};

/// Severity of a log line, matching the usual syslog ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LogLevel {
    /// Fine-grained tracing, off in normal runs.
    Trace,
    /// Developer detail.
    Debug,
    /// Normal lifecycle and business events.
    Info,
    /// Something suspicious but not fatal.
    Warn,
    /// A failed operation.
    Error,
}

impl LogLevel {
    /// Lowercase name used on the wire and in logs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// HTTP verb of an [`HttpRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpMethod {
    /// Read.
    Get,
    /// Create.
    Post,
    /// Replace.
    Put,
    /// Partially update.
    Patch,
    /// Remove.
    Delete,
}

impl HttpMethod {
    /// Uppercase name used on the wire.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }
}

impl fmt::Display for HttpMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A borrowed HTTP request. Headers and body live in the caller's buffer, so
/// building a request allocates nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpRequest<'a> {
    /// Verb.
    pub method: HttpMethod,
    /// Absolute URL; its host is checked against the `http` grant.
    pub url: &'a str,
    /// Additional headers, already lowercased by the caller if it cares.
    pub headers: &'a [(&'a str, &'a str)],
    /// Request body, empty for `GET`.
    pub body: &'a [u8],
}

impl<'a> HttpRequest<'a> {
    /// A `GET` request without headers or body.
    pub const fn get(url: &'a str) -> Self {
        Self {
            method: HttpMethod::Get,
            url,
            headers: &[],
            body: &[],
        }
    }

    /// A `POST` request with a body and no headers.
    pub const fn post(url: &'a str, body: &'a [u8]) -> Self {
        Self {
            method: HttpMethod::Post,
            url,
            headers: &[],
            body,
        }
    }
}

/// An owned HTTP response. The body is the only large allocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    /// HTTP status code.
    pub status: u16,
    /// Response headers.
    pub headers: Vec<(String, String)>,
    /// Response body.
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// Whether the status is in the `2xx` range.
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The body as UTF-8, or an [`PluginError::Host`] when it is not text.
    pub fn text(&self) -> Result<&str, PluginError> {
        core::str::from_utf8(&self.body).map_err(|error| PluginError::Host {
            operation: "http",
            message: format!("response body is not UTF-8: {error}"),
        })
    }
}

/// A secret read from the host secret store.
///
/// It deliberately implements neither `Display` nor `Serialize`, redacts
/// itself in `Debug`, and zeroes its bytes on drop, so a key cannot leak into
/// a log line by accident. The host store (Keystore on Android) remains the
/// only durable copy.
pub struct Secret(Vec<u8>);

impl Secret {
    /// Wrap bytes returned by the host.
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// Borrow the secret. Use it immediately and do not copy it elsewhere.
    pub fn expose(&self) -> &[u8] {
        &self.0
    }

    /// Length in bytes, for validation without exposing the value.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the secret is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

/// A process spawn request. It is always shown to the user for approval
/// before anything runs, and the approval is bound to a hash of these fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpawnRequest<'a> {
    /// Executable to run, resolved by the host against its allow-list.
    pub program: &'a str,
    /// Arguments, passed verbatim.
    pub args: &'a [&'a str],
    /// Working directory, if the plugin needs a specific one.
    pub cwd: Option<&'a str>,
}

impl<'a> SpawnRequest<'a> {
    /// A request with no arguments and no working directory.
    pub const fn new(program: &'a str) -> Self {
        Self {
            program,
            args: &[],
            cwd: None,
        }
    }
}

/// What a finished process produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnResult {
    /// Exit status, or `-1` when the process was killed by a signal.
    pub status: i32,
    /// Captured standard output.
    pub stdout: Vec<u8>,
    /// Captured standard error.
    pub stderr: Vec<u8>,
}

impl SpawnResult {
    /// Whether the process exited with status `0`.
    pub fn is_success(&self) -> bool {
        self.status == 0
    }
}

/// Result of executing a shell command via `exec`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecResult {
    /// Exit status, or `-1` when the process was killed by a signal.
    pub status: i32,
    /// Captured standard output.
    pub stdout: Vec<u8>,
    /// Captured standard error.
    pub stderr: Vec<u8>,
}

impl ExecResult {
    /// Whether the command exited with status `0`.
    pub fn is_success(&self) -> bool {
        self.status == 0
    }
}

/// A structured log entry returned by `log_read`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    /// Severity level of the entry.
    pub level: LogLevel,
    /// The log message.
    pub message: String,
    /// RFC 3339 timestamp when the entry was recorded.
    pub timestamp: String,
}

/// System information returned by `system_info`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemInfo {
    /// Operating system name (e.g. "linux", "macos", "windows").
    pub os: String,
    /// CPU architecture (e.g. "x86_64", "aarch64").
    pub arch: String,
    /// Hostname of the machine.
    pub hostname: String,
    /// Path separator character.
    pub path_separator: String,
}

/// Everything a plugin may ask the host to do.
///
/// Implementations live in the host (native) and in the `runtime-wasm` plugin
/// (WASM host functions). Every operation must call
/// [`require`](Context::require), [`require_http`](Context::require_http),
/// [`require_fs`](Context::require_fs) or
/// [`require_read`](Context::require_read) before it touches the outside
/// world; the SDK's test double and the WASM runtime both do. A call that was
/// not granted returns [`PluginError::PermissionDenied`] and has no side
/// effect.
pub trait Context {
    /// The capabilities granted to this plugin instance. This is the only
    /// source of truth for [`require`](Context::require).
    fn capabilities(&self) -> &[Capability];

    /// Whether `capability` is covered by the grants. Unlike
    /// [`require`](Context::require) this does not build an error.
    fn granted(&self, capability: &Capability) -> bool {
        self.capabilities()
            .iter()
            .any(|held| allows(held, capability))
    }

    /// The capability guard: `Ok(())` when granted, otherwise
    /// [`PluginError::PermissionDenied`].
    fn require(&self, capability: &Capability) -> Result<(), PluginError> {
        if self.granted(capability) {
            Ok(())
        } else {
            Err(PluginError::permission_denied(capability))
        }
    }

    /// Like [`require`](Context::require), for one HTTP host, without
    /// allocating a `Capability::Http`.
    fn require_http(&self, host: &str) -> Result<(), PluginError> {
        if self
            .capabilities()
            .iter()
            .any(|held| allows_http(held, host))
        {
            Ok(())
        } else {
            Err(PluginError::PermissionDenied {
                capability: format!("http:{host}"),
            })
        }
    }

    /// The write guard: `fs` must cover `path` before a plugin may create,
    /// modify or delete it.
    fn require_fs(&self, path: &str) -> Result<(), PluginError> {
        if self.capabilities().iter().any(|held| allows_fs(held, path)) {
            Ok(())
        } else {
            Err(PluginError::PermissionDenied {
                capability: format!("fs:{path}"),
            })
        }
    }

    /// The read guard: reading is always allowed inside the project root, so
    /// this only enforces the root (which the host sets), not a capability.
    /// `root` is the project/workspace directory, never the whole device.
    fn require_read(&self, path: &str, root: &str) -> Result<(), PluginError> {
        if is_under(path, root) {
            Ok(())
        } else {
            Err(PluginError::PermissionDenied {
                capability: format!("read:{path}"),
            })
        }
    }

    /// Append one line to the structured log. Needs `Log`.
    fn log(&mut self, level: LogLevel, message: &str) -> Result<(), PluginError>;

    /// Read a value. Needs `Kv`; `None` means the key is absent.
    fn kv_get(&mut self, key: &str) -> Result<Option<Vec<u8>>, PluginError>;

    /// Write a value. Needs `Kv`.
    fn kv_set(&mut self, key: &str, value: &[u8]) -> Result<(), PluginError>;

    /// Delete a key. Needs `Kv`/`Storage`.
    fn kv_delete(&mut self, key: &str) -> Result<(), PluginError> {
        let _ = key;
        Err(PluginError::Host {
            operation: "kv_delete",
            message: String::from("this context does not support deleting keys"),
        })
    }

    /// List `(key, value)` pairs starting with `prefix`, sorted by key.
    /// Needs `Kv`/`Storage`.
    fn kv_list(&mut self, prefix: &str) -> Result<Vec<(String, Vec<u8>)>, PluginError> {
        let _ = prefix;
        Err(PluginError::Host {
            operation: "kv_list",
            message: String::from("this context does not support listing keys"),
        })
    }

    /// Perform an HTTP request. Needs `Http` for the URL's host.
    fn http(&mut self, request: HttpRequest<'_>) -> Result<HttpResponse, PluginError>;

    /// Read or write a file. Needs `Fs` for the absolute path.
    ///
    /// `mode` is `"read"` or `"write"`. For `read`, `content` is ignored
    /// and the file's bytes are returned. For `write`, `content` holds the
    /// bytes to write; the host writes them and returns an empty `Vec`.
    fn fs(
        &mut self,
        mode: &str,
        path: &str,
        content: Option<&[u8]>,
    ) -> Result<Vec<u8>, PluginError> {
        let _ = (mode, path, content);
        Err(PluginError::Host {
            operation: "fs",
            message: String::from("no fs access is wired into this context"),
        })
    }

    /// Run one scoped workspace filesystem request.
    ///
    /// `request` is the JSON object documented by the host's `fs` host
    /// function (`{"op":"list","path":"."}`, `{"op":"write",...}`, ...).
    /// The host confining the operation to the workspace root and the
    /// capability checks both happen there; a plugin should treat this as an
    /// opaque request/response pair.
    fn fs_request(&mut self, request: &[u8]) -> Result<Vec<u8>, PluginError> {
        let _ = request;
        Err(PluginError::Host {
            operation: "fs",
            message: String::from("no fs access is wired into this context"),
        })
    }

    /// Read a named secret. Needs `Secrets`.
    fn secret(&mut self, name: &str) -> Result<Secret, PluginError>;

    /// Execute a shell command. Needs `Process` and a user approval; a refused
    /// approval returns [`PluginError::ApprovalDenied`].
    fn exec(
        &mut self,
        command: &str,
        args: &[&str],
        cwd: Option<&str>,
    ) -> Result<ExecResult, PluginError> {
        let _ = (command, args, cwd);
        Err(PluginError::Host {
            operation: "exec",
            message: String::from("no exec access is wired into this context"),
        })
    }

    /// Read structured log entries. Needs `Log`.
    fn log_read(&mut self, limit: usize) -> Result<Vec<LogEntry>, PluginError> {
        let _ = limit;
        Err(PluginError::Host {
            operation: "log_read",
            message: String::from("no log read access is wired into this context"),
        })
    }

    /// Pause the plugin for `ms` milliseconds.
    ///
    /// The default is a no-op so native and test contexts need not wait.
    /// The WASM adapter backs it with WASI's `poll_oneoff`; it adds no host
    /// import, so older hosts keep running newer plugins.
    fn sleep_ms(&mut self, ms: u64) {
        let _ = ms;
    }

    /// The service roles the host's bridge currently publishes — the
    /// discovery call behind an orchestrator's tool catalog (`tool_list`).
    /// Read-only, no capability needed, like [`system_info`](Context::system_info).
    fn list_services(&mut self) -> Result<Vec<String>, PluginError> {
        Err(PluginError::Host {
            operation: "list_services",
            message: String::from("no service bridge is wired into this context"),
        })
    }

    /// Get system information (OS, arch, hostname, etc.). Read-only, no capability needed.
    fn system_info(&mut self) -> Result<SystemInfo, PluginError> {
        Err(PluginError::Host {
            operation: "system_info",
            message: String::from("no system info access is wired into this context"),
        })
    }

    /// Spawn a process. Needs `Process` and a user approval; a refused
    /// approval returns [`PluginError::ApprovalDenied`].
    fn spawn(&mut self, request: SpawnRequest<'_>) -> Result<SpawnResult, PluginError>;

    /// The service guard: `service:<name>` must be granted before a plugin
    /// may call another plugin's tools, mirroring
    /// [`require_http`](Context::require_http) without allocating a
    /// [`Capability`].
    fn require_service(&self, service: &str) -> Result<(), PluginError> {
        if self
            .capabilities()
            .iter()
            .any(|held| allows_service(held, service))
        {
            Ok(())
        } else {
            Err(PluginError::PermissionDenied {
                capability: format!("service:{service}"),
            })
        }
    }

    /// Run a tool on another plugin through the host's service bridge.
    /// Needs `Service` for the service name.
    ///
    /// Deny-by-default: only a context wired to the bridge answers, so a
    /// plugin running without one gets a typed error instead of silent
    /// success. The WASM context overrides this with the
    /// `host_call_service` import.
    fn call_service(
        &mut self,
        service: &str,
        tool: &str,
        input: &[u8],
    ) -> Result<Vec<u8>, PluginError> {
        let _ = (service, tool, input);
        Err(PluginError::Host {
            operation: "call_service",
            message: String::from("no service bridge is wired into this context"),
        })
    }

    /// Run one operation against the editable UI store. Needs `Ui`.
    ///
    /// `operation` is one of `list`, `read`, `write`, `apply`, `rollback`,
    /// `status` or `reload`; `input` is a JSON object with the operation's
    /// arguments. The host confines every path to the UI directory and
    /// returns a JSON result. Deny-by-default: only a host with a UI store
    /// wired in answers, so a plugin without one gets a typed error instead
    /// of silent success.
    fn ui(&mut self, operation: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let _ = (operation, input);
        Err(PluginError::Host {
            operation: "ui",
            message: String::from("no ui store is wired into this context"),
        })
    }
}
