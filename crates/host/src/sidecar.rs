//! The sidecar runtime: plugins that run as external processes.
//!
//! Phase 4 of the roadmap: a plugin directory whose `[sidecar]` table names
//! an executable is run as a separate process (Node for zenproxy, an aether
//! binary, ...) instead of a WASM module. The runtime implements the same
//! [`PluginRuntime`] seam as the WASM engine, so the host, the registry and
//! the agent loop do not change.
//!
//! ## Protocol (version 1)
//!
//! The process speaks JSON lines on stdin/stdout. The host writes one object
//! per line; the sidecar answers in kind:
//!
//! ```text
//! host -> sidecar                          sidecar -> host
//! {"id":1,"cmd":"load"}                    {"event":"ready","version":1}  (first line)
//! {"id":2,"cmd":"start"}                   {"id":1,"ok":true}
//! {"id":3,"cmd":"call","tool":"echo",...}  {"id":2,"ok":true}
//! {"id":4,"cmd":"ping"}                    {"id":3,"ok":true,"output":"<base64>"}
//! {"id":5,"cmd":"stop"}                    {"id":4,"ok":true}
//!                                         {"id":5,"ok":true}  (then it exits)
//!                                         {"event":"log","level":"info","message":"..."}  (any time)
//! ```
//!
//! * Replies carry the request `id`; `ok:false` adds `code` (the [`Status`]
//!   numbering of the WASM ABI) and `error`, plus `capability` for a
//!   refusal.
//! * `input`/`output` are base64: tool bytes are opaque to the transport.
//! * The first stdout line must be `{"event":"ready","version":1}`; until it
//!   arrives the host waits, bounded by the timeout.
//! * `log` events are forwarded to [`RuntimeServices::log`] when the `log`
//!   capability was granted; any other stdout line is ignored.
//!
//! ## Sandbox mapping
//!
//! * `capabilities` -> `RUST_AI_SHOP_CAPABILITIES` (comma separated) at
//!   spawn; the process cannot use what it was not given.
//! * `project_root` -> `RUST_AI_SHOP_PROJECT_ROOT` at spawn; the process
//!   runs with its plugin directory as the working directory.
//! * `timeout` -> the deadline for the ready handshake and every reply; on
//!   expiry the process is killed and the call fails.
//! * `fuel` is not applicable: a process cannot be instruction-metered, so
//!   the wall-clock timeout is the bound.
//!
//! The sidecar is a child of the host: when the instance is dropped without
//! [`PluginInstance::stop`](plugin_sdk::PluginInstance::stop), it is killed
//! and reaped, so no sidecar outlives its host.

use std::{
    fs::OpenOptions,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use kernel::{Capability, Manifest, Registry, Sidecar};
use plugin_sdk::{
    LogLevel, Module, PluginError, PluginInstance, PluginRuntime, RuntimeServices, Sandbox,
    SidecarModule, wasm::Status,
};
use serde_json::{Value, json};

use crate::DiscoveredPlugin;

/// Environment variable carrying the granted capabilities to the process.
pub const ENV_CAPABILITIES: &str = "RUST_AI_SHOP_CAPABILITIES";
/// Environment variable carrying the free-read root to the process.
pub const ENV_PROJECT_ROOT: &str = "RUST_AI_SHOP_PROJECT_ROOT";
/// Environment variable carrying the plugin id to the process.
pub const ENV_PLUGIN_ID: &str = "RUST_AI_SHOP_PLUGIN_ID";

/// What the host waits for a sidecar when neither the manifest nor the
/// sandbox sets a timeout.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// Inbound messages the reader thread hands to the caller: the ready
/// handshake and id-matched replies. Log events never arrive here; the
/// reader forwards them straight to [`RuntimeServices::log`].
enum Inbound {
    /// The sidecar announced itself.
    Ready,
    /// A reply to a request with a matching id.
    Reply(Value),
}

/// A runtime that runs plugins as external processes ("sidecars").
pub struct SidecarRuntime {
    /// Where each sidecar's stderr is appended: `<log_dir>/<id>.log`.
    log_dir: PathBuf,
}

impl SidecarRuntime {
    /// Create a runtime that writes each sidecar's stderr to
    /// `log_dir/<plugin id>.log`.
    pub fn new(log_dir: impl Into<PathBuf>) -> Self {
        Self {
            log_dir: log_dir.into(),
        }
    }

    /// Spawn the sidecar of `module` and wait for its ready handshake.
    ///
    /// This is the concrete return type behind
    /// [`PluginRuntime::instantiate`]; the host CLI uses it directly to
    /// reach the sidecar-specific methods (`health`, `pid`, `running`,
    /// `log_path`).
    pub fn spawn(
        &self,
        module: Module,
        sandbox: Sandbox,
        services: Arc<dyn RuntimeServices>,
    ) -> Result<SidecarInstance, PluginError> {
        let Module::Sidecar(sidecar) = module else {
            return Err(PluginError::Host {
                operation: "instantiate",
                message: "SidecarRuntime only supports Module::Sidecar".to_owned(),
            });
        };
        let SidecarModule {
            manifest,
            command,
            args,
            directory,
        } = *sidecar;
        let timeout = resolve_timeout(&sandbox, manifest.sidecar.as_ref());

        std::fs::create_dir_all(&self.log_dir).map_err(|error| PluginError::Host {
            operation: "sidecar:log",
            message: format!("creating {}: {error}", self.log_dir.display()),
        })?;
        let log_path = self.log_dir.join(format!("{}.log", manifest.id));
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(|error| PluginError::Host {
                operation: "sidecar:log",
                message: format!("opening {}: {error}", log_path.display()),
            })?;

        let mut child = Command::new(&command)
            .args(&args)
            .current_dir(&directory)
            .env(ENV_PLUGIN_ID, manifest.id.as_str())
            .env(
                ENV_CAPABILITIES,
                sandbox
                    .capabilities
                    .iter()
                    .map(Capability::to_string)
                    .collect::<Vec<_>>()
                    .join(","),
            )
            .env(ENV_PROJECT_ROOT, &sandbox.project_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(log))
            .spawn()
            .map_err(|error| PluginError::Host {
                operation: "sidecar:spawn",
                message: format!("spawning `{command}`: {error}"),
            })?;

        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        let (request_tx, request_rx) = mpsc::channel::<String>();
        thread::spawn(move || write_sidecar(stdin, request_rx));

        let log_granted = sandbox.granted(&Capability::Log);
        let (response_tx, response_rx) = mpsc::channel::<Inbound>();
        let reader_services = Arc::clone(&services);
        thread::spawn(move || read_sidecar(stdout, response_tx, reader_services, log_granted));

        match response_rx.recv_timeout(timeout) {
            Ok(Inbound::Ready) => {}
            Ok(Inbound::Reply(_)) => {
                terminate(&mut child);
                return Err(PluginError::Host {
                    operation: "sidecar:ready",
                    message: format!("`{command}` replied before the ready handshake"),
                });
            }
            Err(RecvTimeoutError::Timeout) => {
                terminate(&mut child);
                return Err(PluginError::Host {
                    operation: "sidecar:ready",
                    message: format!("`{command}` did not become ready within {timeout:?}"),
                });
            }
            Err(RecvTimeoutError::Disconnected) => {
                let _ = child.wait();
                return Err(PluginError::Host {
                    operation: "sidecar:ready",
                    message: format!(
                        "`{command}` exited before the ready handshake (see {})",
                        log_path.display()
                    ),
                });
            }
        }

        if log_granted {
            let _ = services.log(
                LogLevel::Info,
                &format!("sidecar `{}` ready (pid {})", manifest.id, child.id()),
            );
        }

        Ok(SidecarInstance {
            manifest,
            child,
            requests: request_tx,
            responses: response_rx,
            services,
            sandbox,
            log_path,
            timeout,
            next_id: 0,
            finished: false,
        })
    }
}

impl PluginRuntime for SidecarRuntime {
    fn name(&self) -> &'static str {
        "sidecar"
    }

    fn supports(&self, module: &Module) -> bool {
        matches!(module, Module::Sidecar { .. })
    }

    fn instantiate(
        &self,
        module: Module,
        sandbox: Sandbox,
        services: Arc<dyn RuntimeServices>,
    ) -> Result<Box<dyn PluginInstance>, PluginError> {
        Ok(Box::new(self.spawn(module, sandbox, services)?))
    }
}

/// One running sidecar process behind the JSON-line protocol.
pub struct SidecarInstance {
    manifest: Manifest,
    child: Child,
    /// Lines going to the sidecar's stdin (owned by the writer thread).
    requests: Sender<String>,
    /// Replies coming from the reader thread.
    responses: Receiver<Inbound>,
    services: Arc<dyn RuntimeServices>,
    sandbox: Sandbox,
    log_path: PathBuf,
    /// Deadline for the ready handshake and every reply.
    timeout: Duration,
    /// Last request id sent; ids are monotonic per instance.
    next_id: u64,
    /// Set once the process is known to be gone (exited or killed).
    finished: bool,
}

impl SidecarInstance {
    /// The sidecar's process id.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Where the sidecar's stderr is appended.
    pub fn log_path(&self) -> &Path {
        &self.log_path
    }

    /// Whether the process is still running (reaps it if it exited).
    pub fn running(&mut self) -> bool {
        if self.finished {
            return false;
        }
        match self.child.try_wait() {
            Ok(Some(_)) => {
                self.finished = true;
                false
            }
            Ok(None) => true,
            Err(_) => false,
        }
    }

    /// Ask the sidecar whether it is alive and answering.
    pub fn health(&mut self) -> Result<(), PluginError> {
        self.exchange(json!({"cmd": "ping"}), "sidecar:ping", "")
            .map(|_| ())
    }

    /// Round-trip one request, bounded by the resolved timeout. A timeout
    /// or a dead pipe kills the process, because after it the protocol is
    /// out of sync and the instance can no longer be trusted.
    fn exchange(
        &mut self,
        mut payload: Value,
        operation: &'static str,
        tool: &str,
    ) -> Result<Value, PluginError> {
        if self.finished {
            return Err(PluginError::Host {
                operation,
                message: "the sidecar is not running".to_owned(),
            });
        }
        self.next_id += 1;
        let id = self.next_id;
        payload["id"] = json!(id);
        self.requests
            .send(payload.to_string())
            .map_err(|_| PluginError::Host {
                operation,
                message: "the sidecar stopped accepting requests".to_owned(),
            })?;
        let deadline = Instant::now() + self.timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let reason = format!("{operation} timed out after {:?}", self.timeout);
                self.kill(&reason);
                return Err(PluginError::Host {
                    operation,
                    message: reason,
                });
            }
            match self.responses.recv_timeout(remaining) {
                Ok(Inbound::Ready) => continue,
                Ok(Inbound::Reply(value)) => {
                    if value.get("id").and_then(Value::as_u64) == Some(id) {
                        decode(&value, operation, tool)?;
                        return Ok(value);
                    }
                }
                // The loop re-checks the deadline on the next pass.
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    let exited = matches!(self.child.try_wait(), Ok(Some(_)));
                    if exited {
                        self.finished = true;
                    }
                    return Err(PluginError::Host {
                        operation,
                        message: if exited {
                            "the sidecar exited".to_owned()
                        } else {
                            "the sidecar closed its output".to_owned()
                        },
                    });
                }
            }
        }
    }

    /// Kill and reap the process, unless it is already gone.
    fn kill(&mut self, reason: &str) {
        if self.finished {
            return;
        }
        terminate(&mut self.child);
        self.finished = true;
        if self.sandbox.granted(&Capability::Log) {
            let _ = self.services.log(
                LogLevel::Warn,
                &format!("sidecar `{}` killed: {reason}", self.manifest.id),
            );
        }
    }
}

impl PluginInstance for SidecarInstance {
    fn manifest(&mut self) -> Result<Manifest, PluginError> {
        Ok(self.manifest.clone())
    }

    fn load(&mut self) -> Result<(), PluginError> {
        self.exchange(json!({"cmd": "load"}), "sidecar:load", "")
            .map(|_| ())
    }

    fn start(&mut self) -> Result<(), PluginError> {
        self.exchange(json!({"cmd": "start"}), "sidecar:start", "")
            .map(|_| ())
    }

    fn stop(&mut self) -> Result<(), PluginError> {
        if self.finished {
            return Ok(());
        }
        // Ask politely first; anything that does not answer is killed below.
        let _ = self.exchange(json!({"cmd": "stop"}), "sidecar:stop", "");
        let deadline = Instant::now() + self.timeout;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => {
                    self.finished = true;
                    return Ok(());
                }
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(20));
                }
                Ok(None) => break,
                Err(error) => {
                    return Err(PluginError::Host {
                        operation: "sidecar:stop",
                        message: format!("waiting for exit: {error}"),
                    });
                }
            }
        }
        self.kill("did not exit after stop");
        Ok(())
    }

    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let value = self.exchange(
            json!({"cmd": "call", "tool": tool, "input": STANDARD.encode(input)}),
            "sidecar:call",
            tool,
        )?;
        let encoded = value.get("output").and_then(Value::as_str).unwrap_or("");
        STANDARD.decode(encoded).map_err(|error| PluginError::Host {
            operation: "sidecar:call",
            message: format!("bad output encoding: {error}"),
        })
    }
}

impl Drop for SidecarInstance {
    fn drop(&mut self) {
        if !self.finished {
            terminate(&mut self.child);
        }
    }
}

/// The timeout the instance runs under: the manifest spec when it declares
/// one, otherwise the default, always capped by the host's per-call
/// [`Sandbox::timeout`].
fn resolve_timeout(sandbox: &Sandbox, spec: Option<&Sidecar>) -> Duration {
    let declared = spec
        .and_then(|spec| spec.timeout_secs)
        .map(Duration::from_secs);
    let mut timeout = declared.unwrap_or(DEFAULT_TIMEOUT);
    if let Some(cap) = sandbox.timeout {
        timeout = timeout.min(cap);
    }
    timeout
}

/// Translate one `ok:false` reply into the matching typed error; `ok:true`
/// is `Ok(())`.
fn decode(value: &Value, operation: &'static str, tool: &str) -> Result<(), PluginError> {
    if value.get("ok").and_then(Value::as_bool) == Some(true) {
        return Ok(());
    }
    let code = value
        .get("code")
        .and_then(Value::as_u64)
        .unwrap_or(Status::Error as u64);
    let message = value
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("the sidecar reported an error")
        .to_owned();
    Err(match code {
        code if code == Status::PermissionDenied as u64 => PluginError::PermissionDenied {
            capability: value
                .get("capability")
                .and_then(Value::as_str)
                .map_or_else(|| message.clone(), str::to_owned),
        },
        code if code == Status::UnsupportedTool as u64 && !tool.is_empty() => {
            PluginError::UnsupportedTool {
                tool: tool.to_owned(),
            }
        }
        code if code == Status::InvalidInput as u64 => PluginError::invalid_input(tool, message),
        code if code == Status::ApprovalDenied as u64 => {
            PluginError::ApprovalDenied { action: message }
        }
        _ => PluginError::Host { operation, message },
    })
}

/// Kill and reap a child; both calls are best-effort because the process
/// may already be gone.
fn terminate(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Own the sidecar's stdin: forward request lines until the instance drops
/// the sender. Dropping this thread's `stdin` closes the pipe, so the
/// sidecar sees EOF and may exit on its own.
fn write_sidecar(mut stdin: ChildStdin, requests: Receiver<String>) {
    while let Ok(line) = requests.recv() {
        let written = stdin
            .write_all(line.as_bytes())
            .and_then(|()| stdin.write_all(b"\n"))
            .and_then(|()| stdin.flush());
        if written.is_err() {
            break;
        }
    }
}

/// Own the sidecar's stdout: route `ready` and replies to the instance,
/// forward `log` events to [`RuntimeServices::log`], ignore the rest. When
/// the pipe closes the channel disconnects and every pending exchange
/// fails with a typed error.
fn read_sidecar(
    stdout: ChildStdout,
    responses: Sender<Inbound>,
    services: Arc<dyn RuntimeServices>,
    log_granted: bool,
) {
    let mut lines = BufReader::new(stdout).lines();
    while let Some(Ok(line)) = lines.next() {
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        // What this line contributes: a handshake, a forwarded log event,
        // a reply, or nothing at all.
        let inbound = match value.get("event").and_then(Value::as_str) {
            Some("ready") => Some(Inbound::Ready),
            Some("log") => {
                if log_granted {
                    let level = match value.get("level").and_then(Value::as_str) {
                        Some("trace") => LogLevel::Trace,
                        Some("debug") => LogLevel::Debug,
                        Some("warn") => LogLevel::Warn,
                        Some("error") => LogLevel::Error,
                        _ => LogLevel::Info,
                    };
                    let message = value.get("message").and_then(Value::as_str).unwrap_or("");
                    let _ = services.log(level, message);
                }
                None
            }
            _ if value.get("id").is_some() => Some(Inbound::Reply(value)),
            _ => None,
        };
        let closed = match inbound {
            Some(message) => responses.send(message).is_err(),
            None => false,
        };
        if closed {
            break;
        }
    }
}

// ---------------------------------------------------------------------------
// Boot-time spawning of discovered sidecar plugins
// ---------------------------------------------------------------------------

/// A `storage` service backed by a live sidecar process.
///
/// The proxy speaks the same JSON-line protocol as every sidecar (`kv.set`,
/// `kv.get`, `kv.del` with base64 payloads) through the inner
/// [`SidecarInstance`]. Reads are degraded to `None` on any failure —
/// parity with the JSONL store's `get`, whose signature cannot carry an
/// error either — while writes report it. The database path is the
/// `storage.sqlite` file in the plugin directory, which is the sidecar's
/// working directory.
///
/// The process lives exactly as long as the last handle: the registry keeps
/// one for the whole command, and dropping it kills the sidecar.
pub struct SidecarStorage {
    instance: Mutex<SidecarInstance>,
    path: PathBuf,
}

impl SidecarStorage {
    fn new(instance: SidecarInstance, path: PathBuf) -> Self {
        Self {
            instance: Mutex::new(instance),
            path,
        }
    }

    /// The database file the sidecar writes to.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `None` when the key is missing *or* the call fails: the signature
    /// cannot carry an error, exactly like the JSONL store's `get`.
    pub fn get(&self, key: &str) -> Option<String> {
        let output = self.call("kv.get", json!({ "key": key })).ok()?;
        if output.is_empty() {
            None
        } else {
            String::from_utf8(output).ok()
        }
    }

    /// Insert or update the value.
    pub fn set(&self, key: &str, value: &str) -> std::io::Result<()> {
        self.call("kv.set", json!({ "key": key, "value": value }))
            .map(|_| ())
            .map_err(|error| std::io::Error::other(error.to_string()))
    }

    /// Delete the key; deleting a missing key is `Ok(())`, at parity with
    /// the JSONL store.
    pub fn remove(&self, key: &str) -> std::io::Result<()> {
        self.call("kv.del", json!({ "key": key }))
            .map(|_| ())
            .map_err(|error| std::io::Error::other(error.to_string()))
    }

    /// One round-trip against the sidecar; a poisoned lock means a previous
    /// call panicked mid-exchange, so the protocol state is unknown and the
    /// operation is refused instead of guessed.
    fn call(&self, tool: &str, input: Value) -> Result<Vec<u8>, PluginError> {
        let mut instance = self.instance.lock().map_err(|_| PluginError::Host {
            operation: "storage",
            message: "the storage sidecar lock is poisoned".to_owned(),
        })?;
        let payload = serde_json::to_vec(&input).map_err(|error| PluginError::Host {
            operation: "storage",
            message: format!("encoding the request: {error}"),
        })?;
        instance.call(tool, &payload)
    }
}

impl std::fmt::Debug for SidecarStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SidecarStorage")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// What [`SidecarRuntime::spawn_registered`] leaves behind: exactly one of
/// the two handles is `Some`. A service-publishing sidecar stays alive
/// through the proxy the registry holds; a worker sidecar (no services)
/// stays alive through the caller's `worker` handle.
pub struct PublishedSidecar {
    /// The live process when the sidecar publishes no service.
    pub worker: Option<SidecarInstance>,
    /// The storage proxy registered in the kernel.
    pub storage: Option<Arc<SidecarStorage>>,
}

impl SidecarRuntime {
    /// Spawn one *registered* sidecar plugin and walk it through the whole
    /// lifecycle: protocol `load`/`start`/`ping`, kernel
    /// `load`/`provide`/`start`.
    ///
    /// Capabilities: the sandbox carries what the manifest declares (the
    /// install verified the manifest's signature), and the same set is
    /// granted in the registry for bookkeeping, so `status` and `doctor`
    /// see what the process actually got.
    ///
    /// Every failure marks the plugin failed in the kernel — dependents
    /// then report a clear reason instead of hanging — and the process is
    /// killed (the instance is dropped before returning).
    pub fn spawn_registered(
        &self,
        registry: &Registry,
        plugin: &DiscoveredPlugin,
        services: Arc<dyn RuntimeServices>,
    ) -> Result<PublishedSidecar, PluginError> {
        let manifest = &plugin.manifest;
        let id = &manifest.id;
        let mark_failed = |reason: String| {
            let _ = registry.fail(id, reason);
        };

        let Some(spec) = manifest.sidecar.clone() else {
            let message = format!("plugin `{id}` has no [sidecar] table");
            mark_failed(message.clone());
            return Err(PluginError::Host {
                operation: "sidecar:spawn",
                message,
            });
        };

        // Boot grants what the manifest declares: the operator installed
        // this plugin and verified its signature, so the manifest *is* the
        // capability decision until a per-plugin grant store lands.
        let mut sandbox = Sandbox::new(plugin.directory.display().to_string());
        for capability in &manifest.capabilities {
            sandbox = sandbox.with_capability(capability.clone());
        }
        let module = Module::Sidecar(Box::new(SidecarModule {
            manifest: manifest.clone(),
            command: spec.command.clone(),
            args: spec.args.clone(),
            directory: plugin.directory.display().to_string(),
        }));

        let mut instance = match self.spawn(module, sandbox, services) {
            Ok(instance) => instance,
            Err(error) => {
                mark_failed(error.to_string());
                return Err(error);
            }
        };
        for capability in &manifest.capabilities {
            if let Err(error) = registry.grant(id, capability.clone()) {
                let message = format!("granting `{capability}`: {error}");
                mark_failed(message.clone());
                return Err(PluginError::Host {
                    operation: "sidecar:grant",
                    message,
                });
            }
        }

        // Protocol load → kernel load → protocol start → ping, while the
        // instance is still local, so a failure kills the process; the
        // kernel transitions follow the protocol steps in order.
        if let Err(error) = instance.load() {
            mark_failed(error.to_string());
            return Err(error);
        }
        if let Err(error) = registry.load(id) {
            mark_failed(error.to_string());
            return Err(PluginError::Host {
                operation: "sidecar:load",
                message: error.to_string(),
            });
        }
        if let Err(error) = instance.start() {
            mark_failed(error.to_string());
            return Err(error);
        }
        if let Err(error) = instance.health() {
            mark_failed(error.to_string());
            return Err(error);
        }

        // Publish what the manifest promises. Only `storage` has a host
        // proxy today; any other promised service cannot be published, and
        // `registry.start` would refuse with `ServiceMissing` anyway.
        let mut storage_proxy = None;
        let mut worker = Some(instance);
        for (service, version) in &manifest.provides {
            if service != "storage" {
                let message = format!(
                    "sidecar `{id}` promises `{service}` but the host has no proxy for it yet"
                );
                mark_failed(message.clone());
                return Err(PluginError::Host {
                    operation: "sidecar:provide",
                    message,
                });
            }
            let path = plugin.directory.join("storage.sqlite");
            let proxy = Arc::new(SidecarStorage::new(
                worker.take().expect("one instance per sidecar"),
                path,
            ));
            if let Err(error) = registry.provide(id, service, version.clone(), proxy.clone()) {
                let message = format!("publishing `{service}`: {error}");
                mark_failed(message.clone());
                return Err(PluginError::Host {
                    operation: "sidecar:provide",
                    message,
                });
            }
            storage_proxy = Some(proxy);
        }

        if let Err(error) = registry.start(id) {
            mark_failed(error.to_string());
            return Err(PluginError::Host {
                operation: "sidecar:start",
                message: error.to_string(),
            });
        }
        Ok(PublishedSidecar {
            worker,
            storage: storage_proxy,
        })
    }

    /// Spawn every enabled discovered plugin that has a `[sidecar]` table,
    /// walking each through [`Self::spawn_registered`]. A failure is
    /// reported on stderr and already marked failed in the kernel; the
    /// returned handles keep the processes alive for the caller's scope
    /// (dropping them kills the sidecars).
    pub fn spawn_all(
        &self,
        registry: &Registry,
        discovered: &[DiscoveredPlugin],
        services: Arc<dyn RuntimeServices>,
    ) -> Vec<PublishedSidecar> {
        let mut published = Vec::new();
        for plugin in discovered {
            if plugin.manifest.sidecar.is_none() {
                continue;
            }
            let Some(record) = registry.plugin(&plugin.manifest.id) else {
                continue;
            };
            if !record.enabled {
                continue;
            }
            match self.spawn_registered(registry, plugin, services.clone()) {
                Ok(handle) => published.push(handle),
                Err(error) => {
                    eprintln!("sidecar `{}` failed to start: {error}", plugin.manifest.id)
                }
            }
        }
        published
    }
}
