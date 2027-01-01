//! The engine seam: one interface every plugin runtime implements.
//!
//! A runtime is what turns a [`Module`] into a running [`PluginInstance`]. The
//! host does not care which engine it is: the same interface covers the
//! in-process native runtime, the WASM sandbox (extism/wasmtime today), a
//! JavaScript runtime (QuickJS or Deno later) and a Node sidecar. Adding an
//! engine means adding an implementation, never touching the kernel or the
//! agent loop.
//!
//! ```text
//! host
//!   └─ PluginRuntime::instantiate(module, sandbox, services)
//!        ├─ runtime-native    in-process Rust
//!        ├─ runtime-wasm      extism/wasmtime
//!        ├─ runtime-quickjs   rquickjs
//!        ├─ runtime-deno      deno_core
//!        └─ runtime-node      embedded Node (bundled binary; nodejs-mobile
//!                             dropped — zenproxy is rewritten as WASM)
//!             └─ Box<dyn PluginInstance>
//!                  manifest / load / start / stop / call
//! ```
//!
//! The interface deliberately names no engine, no file format and no async
//! runtime: an engine may be synchronous or thread its own executor, as long
//! as it honours the [`Sandbox`] limits and routes every outside-world access
//! through [`RuntimeServices`].

use alloc::{boxed::Box, string::String, vec::Vec};

use kernel::{Capability, Manifest};

use crate::PluginError;

/// What a runtime is asked to run.
///
/// The variants are the worlds a plugin can come from; the bytes or source
/// are opaque to the host and interpreted only by the runtime that claims to
/// [`support`](PluginRuntime::supports) the module.
pub enum Module {
    /// A compiled WASM module.
    Wasm(Vec<u8>),
    /// JavaScript (or another script language) source, with the path it came
    /// from for diagnostics only.
    Script {
        /// Where the source was read from, for error messages.
        path: String,
        /// The script text.
        source: String,
    },
    /// A native Rust plugin value, already constructed by the host.
    Native(Box<dyn crate::Plugin>),
    /// A sidecar: an external process started from a plugin directory.
    ///
    /// The signed manifest carries the run spec (`command`, `args`); the
    /// runtime only spawns the process and speaks the JSON-line protocol
    /// documented in the host's `sidecar` module. The working directory is
    /// the plugin directory so relative files resolve inside it.
    ///
    /// Boxed because a [`Manifest`] is far larger than the other variants
    /// and [`Module`] is passed by value everywhere.
    Sidecar(Box<SidecarModule>),
}

/// What a [`Module::Sidecar`] carries: the signed manifest of the plugin
/// directory and the process to spawn from it.
pub struct SidecarModule {
    /// The signed manifest of the plugin directory it came from.
    pub manifest: Manifest,
    /// Executable: an absolute path or a name found on `PATH`.
    pub command: String,
    /// Arguments appended after `command`.
    pub args: Vec<String>,
    /// Working directory of the process (the plugin directory).
    pub directory: String,
}

impl core::fmt::Debug for Module {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Wasm(bytes) => f.debug_tuple("Wasm").field(&bytes.len()).finish(),
            Self::Script { path, source } => f
                .debug_struct("Script")
                .field("path", path)
                .field("bytes", &source.len())
                .finish(),
            Self::Native(_) => f.write_str("Native(..)"),
            Self::Sidecar(sidecar) => f
                .debug_struct("Sidecar")
                .field("command", &sidecar.command)
                .finish(),
        }
    }
}

/// The limits and grants one instance runs under.
///
/// Built by the host from the kernel registry: `capabilities` are exactly the
/// grants the user approved, `project_root` bounds free reads, `fuel` and
/// `timeout` bound how long a plugin may run.
#[derive(Debug, Clone)]
pub struct Sandbox {
    /// Capabilities granted to this instance (the kernel's grant set).
    pub capabilities: Vec<Capability>,
    /// Deterministic instruction budget, if the engine can count it.
    pub fuel: Option<u64>,
    /// Wall-clock limit for one lifecycle call.
    pub timeout: Option<core::time::Duration>,
    /// Directory reads are scoped to (never the whole device).
    pub project_root: String,
}

impl Sandbox {
    /// A sandbox with no grants, no limits and the current directory as root.
    pub fn new(project_root: impl Into<String>) -> Self {
        Self {
            capabilities: Vec::new(),
            fuel: None,
            timeout: None,
            project_root: project_root.into(),
        }
    }

    /// Add one grant.
    pub fn with_capability(mut self, capability: Capability) -> Self {
        self.capabilities.push(capability);
        self
    }

    /// Set the instruction budget.
    pub fn with_fuel(mut self, fuel: u64) -> Self {
        self.fuel = Some(fuel);
        self
    }

    /// Set the wall-clock limit.
    pub fn with_timeout(mut self, timeout: core::time::Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Whether `capability` is covered by the grants.
    pub fn granted(&self, capability: &Capability) -> bool {
        self.capabilities
            .iter()
            .any(|held| crate::allows(held, capability))
    }
}

/// Host-side hooks an instance may call, one per capability.
///
/// Each runtime forwards its imports here; the host implements this trait
/// with the built-in log, storage, secrets, approver and HTTP allowlist. A
/// method must refuse with [`PluginError::PermissionDenied`] when the sandbox
/// did not grant the matching capability.
pub trait RuntimeServices: Send + Sync {
    /// Append one line to the structured log (`log`).
    fn log(&self, level: crate::LogLevel, message: &str) -> Result<(), PluginError>;
    /// Read a value (`kv`).
    fn kv_get(&self, key: &str) -> Result<Option<Vec<u8>>, PluginError>;
    /// Write a value (`kv`).
    fn kv_set(&self, key: &str, value: &[u8]) -> Result<(), PluginError>;
    /// Delete a key (`kv`/`storage`).
    fn kv_delete(&self, key: &str) -> Result<(), PluginError> {
        let _ = key;
        Err(PluginError::Host {
            operation: "kv_delete",
            message: String::from("this host does not support deleting keys"),
        })
    }
    /// List `(key, value)` pairs whose key starts with `prefix`, sorted by
    /// key (`kv`/`storage`).
    fn kv_list(&self, prefix: &str) -> Result<Vec<(String, Vec<u8>)>, PluginError> {
        let _ = prefix;
        Err(PluginError::Host {
            operation: "kv_list",
            message: String::from("this host does not support listing keys"),
        })
    }
    /// Read one named secret (`secrets`); the value is redacted on drop.
    fn secret(&self, name: &str) -> Result<crate::Secret, PluginError>;
    /// Ask the user to approve an action bound to the argument hash
    /// (`process`, or any destructive write).
    fn approve(&self, action: &str, arguments_hash: &str) -> Result<(), PluginError>;
    /// Perform one HTTP request (`http`, host allowlist enforced by the
    /// caller's sandbox).
    fn http(&self, request: crate::HttpRequest<'_>) -> Result<crate::HttpResponse, PluginError>;
    /// Run one scoped workspace filesystem request (`fs`).
    ///
    /// The host checks each path against its workspace root and checks the
    /// caller's grants for mutating operations. A host without a workspace
    /// answers with a typed error instead of pretending the operation worked.
    fn fs_request(
        &self,
        request: &[u8],
        capabilities: &[kernel::Capability],
    ) -> Result<Vec<u8>, PluginError> {
        let _ = (request, capabilities);
        Err(PluginError::Host {
            operation: "fs",
            message: String::from("no fs access is wired into this host"),
        })
    }
    /// Run one process-execution request (`process`, JSON-encoded
    /// `{command, args, cwd?, env?, timeout_ms?, ...}`) through the host's
    /// execution manager.
    ///
    /// The reply is a JSON object: `{status, stdout, stderr, exit_code,
    /// signal, timed_out, stdout_truncated, stderr_truncated, backend,
    /// duration_ms}`. Requests are passed as bytes so this trait stays
    /// usable from WASM guests, which cannot share host Rust types.
    ///
    /// Deny-by-default: a host with no execution manager wired in answers
    /// with a typed error instead of pretending the command ran.
    fn exec_request(&self, request: &[u8]) -> Result<Vec<u8>, PluginError> {
        let _ = request;
        Err(PluginError::Host {
            operation: "exec",
            message: String::from("no execution manager is wired into this host"),
        })
    }

    /// Whether this host currently has an execution manager that can run
    /// at least one request.
    ///
    /// The WASM runtime consults this when deciding whether a sandbox's
    /// `process` grant can ever succeed. On Android the process capability
    /// is withheld unless a PRoot-backed manager is configured and its
    /// rootfs and tracer are present.
    fn exec_available(&self) -> bool {
        false
    }

    /// Run a tool on another plugin through the service bridge
    /// (`service:<name>`, granted by the caller's sandbox).
    ///
    /// Deny-by-default: a host without a bridge answers with a typed error
    /// instead of pretending success. The host's built-in services override
    /// this to route to the installed providers.
    fn call_service(
        &self,
        service: &str,
        tool: &str,
        input: &[u8],
    ) -> Result<Vec<u8>, PluginError> {
        let _ = (service, tool, input);
        Err(PluginError::Host {
            operation: "call_service",
            message: String::from("no service bridge is wired into this host"),
        })
    }

    /// Run one operation against the host's editable UI store (`ui`).
    ///
    /// Deny-by-default: a host that was not wired with a UI directory answers
    /// with a typed error instead of pretending the operation worked.
    fn ui_op(&self, operation: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let _ = (operation, input);
        Err(PluginError::Host {
            operation: "ui",
            message: String::from("no ui store is wired into this host"),
        })
    }

    /// Read structured log entries (`log`).
    fn log_read(&self, limit: usize) -> Vec<crate::LogEntry> {
        let _ = limit;
        Vec::new()
    }

    /// The service roles the bridge currently publishes. Read-only
    /// discovery for an orchestrator (the agent's catalog of what it may
    /// call); no capability beyond the caller's own sandbox.
    fn list_services(&self) -> Vec<String> {
        Vec::new()
    }

    /// Get system information (OS, arch, hostname). Read-only, no capability.
    fn system_info(&self) -> crate::SystemInfo {
        crate::SystemInfo {
            os: String::new(),
            arch: String::new(),
            hostname: String::new(),
            path_separator: String::new(),
        }
    }
}

/// A cross-plugin service: one started plugin's tools, callable by another
/// plugin through the host's service bridge (`host_call_service`).
///
/// The host wraps every discovered provider (a plugin whose manifest has a
/// non-empty `provides` map) in this trait and keys it by the service name,
/// so a caller asks for a *role* (`model`), not a plugin id, and another
/// provider can take the role over without touching the caller.
pub trait ToolService: Send + Sync {
    /// Run `tool` on the provider with `input` and return its output.
    fn call(&self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError>;
}

/// Anything that can turn a [`Module`] into a [`PluginInstance`].
///
/// Implementations are registered as services (`runtime:wasm`,
/// `runtime:quickjs`, ...) so the host can pick one by name or by
/// [`supports`](Self::supports).
pub trait PluginRuntime: Send + Sync {
    /// Short engine name, such as `wasm`, `quickjs`, `deno`, `node` or
    /// `native`.
    fn name(&self) -> &'static str;

    /// Whether this runtime can run `module`.
    fn supports(&self, module: &Module) -> bool;

    /// Instantiate one plugin under `sandbox`, calling `services` for every
    /// outside-world access.
    fn instantiate(
        &self,
        module: Module,
        sandbox: Sandbox,
        services: alloc::sync::Arc<dyn RuntimeServices>,
    ) -> Result<Box<dyn PluginInstance>, PluginError>;
}

/// A running plugin, whatever engine runs it.
///
/// The lifecycle mirrors [`Plugin`](crate::Plugin): `load` once, `start`
/// before calls, `stop` before unload. `call` dispatches one tool.
pub trait PluginInstance: Send {
    /// Metadata the instance declares.
    fn manifest(&mut self) -> Result<Manifest, PluginError>;
    /// One-time initialisation after registration and grants.
    fn load(&mut self) -> Result<(), PluginError>;
    /// Start after every dependency started.
    fn start(&mut self) -> Result<(), PluginError>;
    /// Stop before the instance is dropped.
    fn stop(&mut self) -> Result<(), PluginError>;
    /// Run one tool with opaque input.
    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError>;
}

#[cfg(test)]
mod tests {
    use alloc::{boxed::Box, string::ToString, sync::Arc, vec};

    use kernel::Capability;

    use super::{Module, PluginRuntime, Sandbox};
    use crate::LogLevel;

    /// A runtime that only accepts scripts, to prove dispatch is by
    /// `supports` and not by engine name.
    struct ScriptOnly;

    impl PluginRuntime for ScriptOnly {
        fn name(&self) -> &'static str {
            "script"
        }

        fn supports(&self, module: &Module) -> bool {
            matches!(module, Module::Script { .. })
        }

        fn instantiate(
            &self,
            _module: Module,
            _sandbox: Sandbox,
            _services: Arc<dyn super::RuntimeServices>,
        ) -> Result<alloc::boxed::Box<dyn super::PluginInstance>, crate::PluginError> {
            Err(crate::PluginError::Host {
                operation: "instantiate",
                message: "test runtime".to_string(),
            })
        }
    }

    impl super::RuntimeServices for () {
        fn log(&self, _level: LogLevel, _message: &str) -> Result<(), crate::PluginError> {
            Ok(())
        }
        fn kv_get(&self, _key: &str) -> Result<Option<vec::Vec<u8>>, crate::PluginError> {
            Ok(None)
        }
        fn kv_set(&self, _key: &str, _value: &[u8]) -> Result<(), crate::PluginError> {
            Ok(())
        }
        fn secret(&self, _name: &str) -> Result<crate::Secret, crate::PluginError> {
            Err(crate::PluginError::PermissionDenied {
                capability: "secrets".to_string(),
            })
        }
        fn approve(&self, _action: &str, _hash: &str) -> Result<(), crate::PluginError> {
            Err(crate::PluginError::ApprovalDenied {
                action: "test".to_string(),
            })
        }
        fn http(
            &self,
            _request: crate::HttpRequest<'_>,
        ) -> Result<crate::HttpResponse, crate::PluginError> {
            Err(crate::PluginError::PermissionDenied {
                capability: "http".to_string(),
            })
        }
    }

    #[test]
    fn supports_decides_dispatch_not_the_engine_name() {
        let runtime = ScriptOnly;
        assert_eq!(runtime.name(), "script");
        assert!(runtime.supports(&Module::Script {
            path: "main.js".to_string(),
            source: "export {};".to_string(),
        }));
        assert!(!runtime.supports(&Module::Wasm(vec![0, 97, 115, 109])));
        assert!(!runtime.supports(&Module::Native(Box::new(NativeNoop))));
    }

    #[test]
    fn sandbox_grants_are_checked_through_the_capability_matcher() {
        let sandbox = Sandbox::new("/project")
            .with_capability(Capability::Fs(vec!["/project/workspace".to_string()]))
            .with_fuel(10_000);
        assert!(sandbox.granted(&Capability::Fs(vec![
            "/project/workspace/out.txt".to_string()
        ])));
        assert!(!sandbox.granted(&Capability::Fs(vec!["/project/kernel".to_string()])));
        assert_eq!(sandbox.fuel, Some(10_000));
        assert_eq!(sandbox.project_root, "/project");
    }

    struct NativeNoop;

    impl crate::Plugin for NativeNoop {
        fn manifest() -> kernel::Manifest {
            panic!("not used in this test")
        }
        fn call(&mut self, tool: &str, _input: &[u8]) -> Result<vec::Vec<u8>, crate::PluginError> {
            Err(crate::unsupported(tool))
        }
    }
}
