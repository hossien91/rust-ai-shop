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
        Arc,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use kernel::{Capability, Manifest, Sidecar};
use plugin_sdk::{
    LogLevel, Module, PluginError, PluginInstance, PluginRuntime, RuntimeServices, Sandbox,
    SidecarModule, wasm::Status,
};
use serde_json::{Value, json};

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
