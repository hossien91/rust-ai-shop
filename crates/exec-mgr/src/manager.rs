//! The execution manager: backend routing, sessions, background processes,
//! limits, policy and the audit log — independent of agents and plugins.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::backend::{ExecutionBackend, ProcessKiller, RunningProcess};
use crate::native::{NativeBackend, NativeConfig};
use crate::proot::{ProotBackend, ProotConfig};
use crate::remote::RemoteBackend;
use crate::types::{
    DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_TIMEOUT_MS, ExecError, ExecRequest, ExecResult,
    MAX_OUTPUT_BYTES_LIMIT, MAX_TIMEOUT_MS, validate_session_id,
};

/// Limits, command policy and bookkeeping sizes for a manager.
#[derive(Debug, Clone)]
pub struct ExecPolicy {
    /// Timeout used when a request sets none (ms).
    pub default_timeout_ms: u64,
    /// Largest timeout a request may set (ms).
    pub max_timeout_ms: u64,
    /// Capture limit used when a request sets none (bytes per stream).
    pub default_max_output_bytes: usize,
    /// Largest capture limit a request may set (bytes per stream).
    pub max_output_bytes: usize,
    /// When set, only these programs (full name or basename) may run.
    pub allowed_commands: Option<BTreeSet<String>>,
    /// Processes (foreground + background) allowed to run at once.
    pub max_concurrent: usize,
    /// Audit entries kept in memory (oldest dropped first).
    pub audit_capacity: usize,
}

impl Default for ExecPolicy {
    fn default() -> Self {
        Self {
            default_timeout_ms: DEFAULT_TIMEOUT_MS,
            max_timeout_ms: MAX_TIMEOUT_MS,
            default_max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            max_output_bytes: MAX_OUTPUT_BYTES_LIMIT,
            allowed_commands: None,
            max_concurrent: 8,
            audit_capacity: 256,
        }
    }
}

impl ExecPolicy {
    fn validate(&self) -> Result<(), ExecError> {
        if self.default_timeout_ms == 0 || self.default_timeout_ms > self.max_timeout_ms {
            return Err(ExecError::InvalidRequest(format!(
                "timeout policy: default ({} ms) must be within 1..=max ({} ms)",
                self.default_timeout_ms, self.max_timeout_ms
            )));
        }
        if self.max_timeout_ms > MAX_TIMEOUT_MS {
            return Err(ExecError::InvalidRequest(format!(
                "timeout policy: max ({} ms) exceeds the hard limit of {MAX_TIMEOUT_MS} ms",
                self.max_timeout_ms
            )));
        }
        if self.default_max_output_bytes == 0
            || self.default_max_output_bytes > self.max_output_bytes
        {
            return Err(ExecError::InvalidRequest(format!(
                "output policy: default ({} bytes) must be within 1..=max ({} bytes)",
                self.default_max_output_bytes, self.max_output_bytes
            )));
        }
        if self.max_output_bytes > MAX_OUTPUT_BYTES_LIMIT {
            return Err(ExecError::InvalidRequest(format!(
                "output policy: max ({} bytes) exceeds the hard limit of {MAX_OUTPUT_BYTES_LIMIT} bytes",
                self.max_output_bytes
            )));
        }
        if self.max_concurrent == 0 {
            return Err(ExecError::InvalidRequest(
                "concurrency policy: max_concurrent must be at least 1".to_string(),
            ));
        }
        Ok(())
    }
}

/// Everything needed to build an [`ExecutionManager`].
#[derive(Debug, Clone, Default)]
pub struct ExecConfig {
    /// `native`, `proot`, `remote` or `auto`/`None` (pick the platform default).
    pub default_backend: Option<String>,
    /// Host workspace root; also the native backend's default cwd.
    pub workspace_root: Option<PathBuf>,
    /// Guest path mapped to the workspace (default `/workspace`).
    pub workspace_guest: String,
    /// Limits and command policy.
    pub policy: ExecPolicy,
    /// PRoot configuration; required to register the `proot` backend.
    pub proot: Option<ProotConfig>,
    /// Optional endpoint recorded by the `remote` placeholder backend.
    pub remote_endpoint: Option<String>,
}

impl ExecConfig {
    /// Configuration with only the native backend (desktop tests, simple hosts).
    pub fn native_only(workspace_root: Option<PathBuf>) -> Self {
        let workspace_guest = "/workspace".to_string();
        Self {
            default_backend: Some("native".to_string()),
            workspace_root,
            workspace_guest,
            policy: ExecPolicy::default(),
            proot: None,
            remote_endpoint: None,
        }
    }

    /// Read the execution configuration from `AISHOP_EXEC_*` variables.
    ///
    /// * `AISHOP_EXEC_BACKEND` — `native`, `proot`, `remote` or `auto`
    /// * `AISHOP_EXEC_WORKSPACE` — host workspace root (overrides the
    ///   caller-provided default)
    /// * `AISHOP_EXEC_ROOTFS`, `AISHOP_EXEC_PROOT_TRACER`,
    ///   `AISHOP_EXEC_PROOT_LOADER`, `AISHOP_EXEC_PROOT_TMPDIR`,
    ///   `AISHOP_EXEC_RESOLV_CONF`, `AISHOP_EXEC_PROOT_VERBOSE` — PRoot
    ///   (see [`ProotConfig::from_env`])
    /// * `AISHOP_EXEC_REMOTE_ENDPOINT` — remote placeholder endpoint
    ///
    /// On Android the native backend is never registered and `native` is
    /// rejected. Without PRoot configuration an Android manager has only the
    /// unavailable remote placeholder, so process grants stay closed.
    pub fn from_env(workspace_root: Option<&Path>) -> Result<Self, ExecError> {
        let workspace = std::env::var_os("AISHOP_EXEC_WORKSPACE")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| workspace_root.map(Path::to_path_buf));
        let requested = std::env::var("AISHOP_EXEC_BACKEND")
            .ok()
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty());
        if let Some(name) = &requested
            && !matches!(name.as_str(), "native" | "proot" | "remote" | "auto")
        {
            return Err(ExecError::UnknownBackend(name.clone()));
        }
        if cfg!(target_os = "android") && requested.as_deref() == Some("native") {
            return Err(ExecError::InvalidRequest(
                "the native backend is not available on Android; use the PRoot backend".to_string(),
            ));
        }
        let has_proot = requested.as_deref() == Some("proot")
            || nonempty_env("AISHOP_EXEC_ROOTFS").is_some()
            || nonempty_env("AISHOP_EXEC_PROOT_TRACER").is_some();
        let proot = if has_proot {
            Some(
                ProotConfig::from_env(workspace.as_deref()).map_err(|reason| {
                    ExecError::InvalidRequest(format!("PRoot configuration: {reason}"))
                })?,
            )
        } else {
            None
        };
        let backend = requested.or_else(|| {
            if cfg!(target_os = "android") {
                proot.as_ref().map(|_| "proot".to_string())
            } else {
                None
            }
        });
        Ok(Self {
            default_backend: backend,
            workspace_root: workspace,
            workspace_guest: "/workspace".to_string(),
            policy: ExecPolicy::default(),
            proot,
            remote_endpoint: nonempty_env("AISHOP_EXEC_REMOTE_ENDPOINT"),
        })
    }

    /// Build the manager from this configuration.
    pub fn build(self) -> Result<ExecutionManager, ExecError> {
        self.policy.validate()?;
        let workspace_guest = if self.workspace_guest.is_empty() {
            "/workspace".to_string()
        } else {
            crate::proot::normalize_guest_path(&self.workspace_guest)
                .map_err(ExecError::InvalidRequest)?
        };
        let mut backends: Vec<Arc<dyn ExecutionBackend>> = Vec::new();
        if !cfg!(target_os = "android") {
            backends.push(Arc::new(NativeBackend::new(NativeConfig {
                workspace_root: self.workspace_root.clone(),
                workspace_guest: workspace_guest.clone(),
            })));
        }
        if let Some(proot) = self.proot.clone() {
            backends.push(Arc::new(ProotBackend::new(proot)?));
        }
        backends.push(Arc::new(RemoteBackend::new(self.remote_endpoint.clone())));

        let default_backend = match self.default_backend.as_deref() {
            Some("auto") | None => {
                if cfg!(target_os = "android") {
                    if self.proot.is_some() {
                        "proot".to_string()
                    } else {
                        "remote".to_string()
                    }
                } else {
                    "native".to_string()
                }
            }
            Some(name) => name.to_string(),
        };
        if !backends
            .iter()
            .any(|backend| backend.name() == default_backend)
        {
            return Err(ExecError::InvalidRequest(format!(
                "default backend `{default_backend}` is not registered (available: {})",
                backends
                    .iter()
                    .map(|backend| backend.name())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        Ok(ExecutionManager {
            inner: Arc::new(Inner {
                backends,
                default_backend,
                policy: self.policy,
                workspace_root: self.workspace_root,
                workspace_guest,
                sessions: Mutex::new(HashMap::new()),
                processes: Mutex::new(HashMap::new()),
                audit: Mutex::new(VecDeque::new()),
                next_process_id: AtomicU64::new(1),
                next_session_id: AtomicU64::new(1),
                active: AtomicUsize::new(0),
            }),
        })
    }
}

/// A request-visible view of one backend's state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendStatus {
    /// Backend name.
    pub name: String,
    /// Whether it is selected when a request asks for `auto`.
    pub default: bool,
    /// Whether it can run a request right now.
    pub available: bool,
    /// Why it is unavailable (`None` when available).
    pub reason: Option<String>,
}

/// Configuration for a logical session.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionSpec {
    /// Session id; generated when omitted.
    #[serde(default)]
    pub id: Option<String>,
    /// Default backend for requests that do not name one.
    #[serde(default)]
    pub backend: Option<String>,
    /// Default working directory for requests that do not name one.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Environment entries merged under each request's own entries.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// A session as returned by the manager.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    /// Session id.
    pub id: String,
    /// Default backend override.
    pub backend: Option<String>,
    /// Default cwd override.
    pub cwd: Option<String>,
    /// Session environment defaults.
    pub env: BTreeMap<String, String>,
    /// Creation time (Unix milliseconds).
    pub created_at_unix_ms: u64,
}

/// Lifecycle state reported for a background process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessStatus {
    /// Manager-assigned process id (not the OS pid).
    pub id: u64,
    /// OS process-group leader pid while running.
    pub pid: Option<u32>,
    /// Backend that runs the job.
    pub backend: String,
    /// Program name.
    pub command: String,
    /// Session the job belongs to, if any.
    pub session_id: Option<String>,
    /// `running`, `exited` or `failed`.
    pub state: String,
    /// Exit code once finished normally.
    pub exit_code: Option<i32>,
    /// Terminating signal once finished by a signal.
    pub signal: Option<i32>,
    /// Whether the timeout killed it.
    pub timed_out: Option<bool>,
    /// Wall-clock duration once finished.
    pub duration_ms: Option<u64>,
    /// Start time (Unix milliseconds).
    pub started_at_unix_ms: u64,
    /// Failure text for `failed` jobs.
    pub error: Option<String>,
}

/// One line of the in-memory audit log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    /// Completion time (Unix milliseconds).
    pub at_unix_ms: u64,
    /// Backend that handled the request.
    pub backend: String,
    /// Program name.
    pub command: String,
    /// Number of arguments (values are not logged).
    pub arg_count: usize,
    /// Working directory after session defaults were applied.
    pub cwd: Option<String>,
    /// Session id, if any.
    pub session_id: Option<String>,
    /// `ok` or `error:<kind>`.
    pub status: String,
    /// Exit code when the process ran.
    pub exit_code: Option<i32>,
    /// Whether the timeout killed it.
    pub timed_out: bool,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: u64,
}

/// Backend-agnostic execution manager. Cheap to clone (`Arc` inside).
#[derive(Clone)]
pub struct ExecutionManager {
    inner: Arc<Inner>,
}

struct Inner {
    backends: Vec<Arc<dyn ExecutionBackend>>,
    default_backend: String,
    policy: ExecPolicy,
    workspace_root: Option<PathBuf>,
    workspace_guest: String,
    sessions: Mutex<HashMap<String, Session>>,
    processes: Mutex<HashMap<u64, ProcessEntry>>,
    audit: Mutex<VecDeque<AuditEntry>>,
    next_process_id: AtomicU64,
    next_session_id: AtomicU64,
    active: AtomicUsize,
}

#[derive(Debug, Clone)]
struct Session {
    backend: Option<String>,
    cwd: Option<String>,
    env: BTreeMap<String, String>,
    created_at_unix_ms: u64,
}

struct ProcessEntry {
    id: u64,
    backend: String,
    command: String,
    session_id: Option<String>,
    started_at_unix_ms: u64,
    started: Instant,
    state: ProcessState,
}

enum ProcessState {
    Running {
        pid: Option<u32>,
        killer: ProcessKiller,
    },
    Finished(Result<ExecResult, String>),
}

struct Prepared {
    backend: Arc<dyn ExecutionBackend>,
    request: ExecRequest,
    timeout: std::time::Duration,
    max_output: usize,
}

/// Decrements the active-process counter on every exit path.
struct Slot {
    inner: Arc<Inner>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.inner.active.fetch_sub(1, Ordering::AcqRel);
    }
}

impl ExecutionManager {
    /// Build a manager from explicit configuration.
    pub fn new(config: ExecConfig) -> Result<Self, ExecError> {
        config.build()
    }

    /// Build a manager from `AISHOP_EXEC_*` variables.
    pub fn from_env(workspace_root: Option<&Path>) -> Result<Self, ExecError> {
        ExecConfig::from_env(workspace_root)?.build()
    }

    /// Configured workspace mapping `(host root, guest path)`, if any.
    pub fn workspace(&self) -> (Option<&Path>, &str) {
        (
            self.inner.workspace_root.as_deref(),
            &self.inner.workspace_guest,
        )
    }

    /// Name of the backend selected for `auto`/unspecified requests.
    pub fn default_backend(&self) -> &str {
        &self.inner.default_backend
    }

    /// Registered backend names in registration order.
    pub fn backend_names(&self) -> Vec<&'static str> {
        self.inner
            .backends
            .iter()
            .map(|backend| backend.name())
            .collect()
    }

    /// Availability of every registered backend, for status endpoints.
    pub fn backend_status(&self) -> Vec<BackendStatus> {
        self.inner
            .backends
            .iter()
            .map(|backend| {
                let availability = backend.available();
                BackendStatus {
                    name: backend.name().to_string(),
                    default: backend.name() == self.inner.default_backend,
                    available: availability.is_ok(),
                    reason: availability.err(),
                }
            })
            .collect()
    }

    /// True when at least one backend can run a request right now.
    pub fn has_available_backend(&self) -> bool {
        self.inner
            .backends
            .iter()
            .any(|backend| backend.available().is_ok())
    }

    /// A copy of the audit log, oldest first.
    pub fn audit_log(&self) -> Vec<AuditEntry> {
        self.inner
            .audit
            .lock()
            .expect("audit mutex")
            .iter()
            .cloned()
            .collect()
    }

    /// Run one request to completion: select the backend, enforce limits and
    /// policy, wait (killing the process group at the timeout) and audit it.
    pub fn execute(&self, request: ExecRequest) -> Result<ExecResult, ExecError> {
        let prepared = self.prepare(request)?;
        let slot = self.acquire_slot()?;
        let started = Instant::now();
        let backend_name = prepared.backend.name();
        let outcome = prepared
            .backend
            .spawn(&prepared.request, &self.limits_of(&prepared))
            .and_then(|process| process.wait(Some(prepared.timeout)));
        let result = match outcome {
            Ok(outcome) => Ok(ExecResult::from_outcome(
                backend_name,
                &prepared.request.command,
                prepared.request.session_id.as_deref(),
                outcome,
            )),
            Err(error) => Err(error),
        };
        self.record_audit(&prepared, &result, started.elapsed());
        drop(slot);
        result
    }

    /// Start a request in the background and return its manager process id.
    /// The same limits and timeout apply; the result is available through
    /// [`Self::process_status`] / [`Self::process_result`].
    pub fn start(&self, request: ExecRequest) -> Result<u64, ExecError> {
        let prepared = self.prepare(request)?;
        let slot = self.acquire_slot()?;
        let limits = self.limits_of(&prepared);
        let process = prepared.backend.spawn(&prepared.request, &limits)?;
        let pid = process.pid();
        let id = self.inner.next_process_id.fetch_add(1, Ordering::AcqRel);
        let started_at_unix_ms = unix_ms();
        // The process handle is parked in a shared slot so a failure to start
        // the worker thread can still kill and reap the child.
        let holder: Arc<Mutex<Option<Box<dyn RunningProcess>>>> =
            Arc::new(Mutex::new(Some(process)));
        self.inner.processes.lock().expect("process mutex").insert(
            id,
            ProcessEntry {
                id,
                backend: prepared.backend.name().to_string(),
                command: prepared.request.command.clone(),
                session_id: prepared.request.session_id.clone(),
                started_at_unix_ms,
                started: Instant::now(),
                state: ProcessState::Running {
                    pid,
                    killer: ProcessKiller::new(pid),
                },
            },
        );

        let inner = Arc::clone(&self.inner);
        let backend_name = prepared.backend.name();
        let command = prepared.request.command.clone();
        let session_id = prepared.request.session_id.clone();
        let timeout = prepared.timeout;
        let arg_count = prepared.request.args.len();
        let cwd = prepared.request.cwd.clone();
        let thread_holder = Arc::clone(&holder);
        let thread_result = std::thread::Builder::new()
            .name(format!("exec-job-{id}"))
            .spawn(move || {
                // Holding the slot in the worker keeps max_concurrent honest
                // for the whole lifetime of the background job.
                let _slot = slot;
                let started = Instant::now();
                let outcome = match thread_holder.lock().expect("process holder").take() {
                    Some(process) => process.wait(Some(timeout)),
                    None => Err(ExecError::Backend(
                        "background process handle was already taken".to_string(),
                    )),
                };
                let result = outcome.map(|outcome| {
                    ExecResult::from_outcome(backend_name, &command, session_id.as_deref(), outcome)
                });
                let elapsed = started.elapsed();
                {
                    let mut processes = inner.processes.lock().expect("process mutex");
                    if let Some(entry) = processes.get_mut(&id) {
                        entry.state = ProcessState::Finished(match &result {
                            Ok(value) => Ok(value.clone()),
                            Err(error) => Err(error.to_string()),
                        });
                    }
                }
                push_audit(
                    &inner,
                    AuditEntry {
                        at_unix_ms: unix_ms(),
                        backend: backend_name.to_string(),
                        command: command.clone(),
                        arg_count,
                        cwd: cwd.clone(),
                        session_id: session_id.clone(),
                        status: match &result {
                            Ok(_) => "ok".to_string(),
                            Err(error) => format!("error:{}", error.kind()),
                        },
                        exit_code: result.as_ref().ok().and_then(|value| value.exit_code),
                        timed_out: result.as_ref().is_ok_and(|value| value.timed_out),
                        duration_ms: duration_ms(elapsed),
                    },
                );
            });
        if let Err(error) = thread_result {
            // The job never started: forget it, kill the process and let the
            // slot drop with the error return. The closure (and with it the
            // worker's Arc) was dropped, so taking the handle here is safe.
            if let Some(mut process) = holder.lock().expect("process holder").take() {
                process.kill();
                let _ = process.wait(Some(std::time::Duration::from_secs(2)));
            }
            self.inner
                .processes
                .lock()
                .expect("process mutex")
                .remove(&id);
            return Err(ExecError::Backend(format!(
                "could not start a worker thread for process {id}: {error}"
            )));
        }
        Ok(id)
    }

    /// Status of one background process.
    pub fn process_status(&self, id: u64) -> Option<ProcessStatus> {
        let processes = self.inner.processes.lock().expect("process mutex");
        processes.get(&id).map(|entry| entry.status())
    }

    /// Result of a finished background process.
    pub fn process_result(&self, id: u64) -> Option<Result<ExecResult, String>> {
        let processes = self.inner.processes.lock().expect("process mutex");
        match &processes.get(&id)?.state {
            ProcessState::Running { .. } => None,
            ProcessState::Finished(result) => Some(result.clone()),
        }
    }

    /// Status of every background process, in id order.
    pub fn list_processes(&self) -> Vec<ProcessStatus> {
        let processes = self.inner.processes.lock().expect("process mutex");
        let mut list: Vec<ProcessStatus> = processes.values().map(ProcessEntry::status).collect();
        list.sort_by_key(|status| status.id);
        list
    }

    /// Kill a running background process group. Returns `true` when a
    /// signal was sent, `false` when the process had already finished.
    pub fn kill_process(&self, id: u64) -> Result<bool, ExecError> {
        let processes = self.inner.processes.lock().expect("process mutex");
        let entry = processes.get(&id).ok_or(ExecError::ProcessNotFound(id))?;
        match &entry.state {
            ProcessState::Running { killer, .. } => Ok(killer.kill()),
            ProcessState::Finished(_) => Ok(false),
        }
    }

    /// Forget a finished background process. Running processes are refused
    /// until they are killed and observed as finished.
    pub fn remove_process(&self, id: u64) -> Result<(), ExecError> {
        let mut processes = self.inner.processes.lock().expect("process mutex");
        match processes.get(&id) {
            None => Err(ExecError::ProcessNotFound(id)),
            Some(entry) if matches!(entry.state, ProcessState::Running { .. }) => Err(
                ExecError::InvalidRequest(format!("process {id} is still running; kill it first")),
            ),
            Some(_) => {
                processes.remove(&id);
                Ok(())
            }
        }
    }

    /// Create (or replace) a session with defaults.
    pub fn open_session(&self, spec: SessionSpec) -> Result<SessionInfo, ExecError> {
        let id = match spec.id {
            Some(id) => {
                validate_session_id(&id)?;
                id
            }
            None => format!(
                "session-{}",
                self.inner.next_session_id.fetch_add(1, Ordering::AcqRel)
            ),
        };
        if let Some(backend) = &spec.backend {
            if !matches!(backend.as_str(), "native" | "proot" | "remote" | "auto") {
                return Err(ExecError::UnknownBackend(backend.clone()));
            }
        }
        let session = Session {
            backend: spec.backend,
            cwd: spec.cwd,
            env: spec.env,
            created_at_unix_ms: unix_ms(),
        };
        let info = SessionInfo {
            id: id.clone(),
            backend: session.backend.clone(),
            cwd: session.cwd.clone(),
            env: session.env.clone(),
            created_at_unix_ms: session.created_at_unix_ms,
        };
        self.inner
            .sessions
            .lock()
            .expect("session mutex")
            .insert(id, session);
        Ok(info)
    }

    /// Description of one session.
    pub fn session(&self, id: &str) -> Option<SessionInfo> {
        let sessions = self.inner.sessions.lock().expect("session mutex");
        sessions.get(id).map(|session| SessionInfo {
            id: id.to_string(),
            backend: session.backend.clone(),
            cwd: session.cwd.clone(),
            env: session.env.clone(),
            created_at_unix_ms: session.created_at_unix_ms,
        })
    }

    /// Every session, sorted by id.
    pub fn list_sessions(&self) -> Vec<SessionInfo> {
        let sessions = self.inner.sessions.lock().expect("session mutex");
        let mut list: Vec<SessionInfo> = sessions
            .iter()
            .map(|(id, session)| SessionInfo {
                id: id.clone(),
                backend: session.backend.clone(),
                cwd: session.cwd.clone(),
                env: session.env.clone(),
                created_at_unix_ms: session.created_at_unix_ms,
            })
            .collect();
        list.sort_by(|left, right| left.id.cmp(&right.id));
        list
    }

    /// Close a session, killing the process groups of its running
    /// background jobs. Returns how many signals were sent.
    pub fn close_session(&self, id: &str) -> Result<usize, ExecError> {
        let removed = self
            .inner
            .sessions
            .lock()
            .expect("session mutex")
            .remove(id)
            .ok_or_else(|| ExecError::SessionNotFound(id.to_string()))?;
        let _ = removed;
        let processes = self.inner.processes.lock().expect("process mutex");
        let mut signalled = 0usize;
        for entry in processes.values() {
            if entry.session_id.as_deref() == Some(id)
                && let ProcessState::Running { killer, .. } = &entry.state
                && killer.kill()
            {
                signalled += 1;
            }
        }
        Ok(signalled)
    }

    /// Resolve session defaults, validate and select the backend.
    fn prepare(&self, mut request: ExecRequest) -> Result<Prepared, ExecError> {
        let session = match &request.session_id {
            Some(id) => {
                validate_session_id(id)?;
                let mut sessions = self.inner.sessions.lock().expect("session mutex");
                Some(
                    sessions
                        .entry(id.clone())
                        .or_insert_with(|| Session {
                            backend: None,
                            cwd: None,
                            env: BTreeMap::new(),
                            created_at_unix_ms: unix_ms(),
                        })
                        .clone(),
                )
            }
            None => None,
        };
        if let Some(session) = session {
            if request.backend.is_none() || request.backend.as_deref() == Some("auto") {
                request.backend = session.backend.clone();
            }
            if request.cwd.is_none() {
                request.cwd = session.cwd.clone();
            }
            for (key, value) in session.env {
                request.env.entry(key).or_insert(value);
            }
        }

        let limits = request.resolve_limits(
            self.inner.policy.default_timeout_ms,
            self.inner.policy.max_timeout_ms,
            self.inner.policy.default_max_output_bytes,
            self.inner.policy.max_output_bytes,
        )?;

        if let Some(allowed) = &self.inner.policy.allowed_commands {
            let basename = Path::new(&request.command)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(&request.command);
            if !allowed.contains(&request.command) && !allowed.contains(basename) {
                return Err(ExecError::Denied(request.command.clone()));
            }
        }

        let requested = request.backend.as_deref().unwrap_or("auto");
        let name = if requested == "auto" {
            self.inner.default_backend.as_str()
        } else {
            requested
        };
        let backend = self
            .inner
            .backends
            .iter()
            .find(|backend| backend.name() == name)
            .cloned()
            .ok_or_else(|| ExecError::UnknownBackend(name.to_string()))?;
        backend
            .available()
            .map_err(|reason| ExecError::Unavailable {
                backend: name.to_string(),
                reason,
            })?;
        Ok(Prepared {
            backend,
            request,
            timeout: limits.timeout,
            max_output: limits.max_output,
        })
    }

    fn limits_of(&self, prepared: &Prepared) -> crate::types::ResolvedLimits {
        crate::types::ResolvedLimits {
            timeout: prepared.timeout,
            max_output: prepared.max_output,
        }
    }

    fn acquire_slot(&self) -> Result<Slot, ExecError> {
        let mut current = self.inner.active.load(Ordering::Relaxed);
        loop {
            if current >= self.inner.policy.max_concurrent {
                return Err(ExecError::Busy);
            }
            match self.inner.active.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    return Ok(Slot {
                        inner: Arc::clone(&self.inner),
                    });
                }
                Err(actual) => current = actual,
            }
        }
    }

    fn record_audit(
        &self,
        prepared: &Prepared,
        result: &Result<ExecResult, ExecError>,
        elapsed: std::time::Duration,
    ) {
        push_audit(
            &self.inner,
            AuditEntry {
                at_unix_ms: unix_ms(),
                backend: prepared.backend.name().to_string(),
                command: prepared.request.command.clone(),
                arg_count: prepared.request.args.len(),
                cwd: prepared.request.cwd.clone(),
                session_id: prepared.request.session_id.clone(),
                status: match result {
                    Ok(_) => "ok".to_string(),
                    Err(error) => format!("error:{}", error.kind()),
                },
                exit_code: result.as_ref().ok().and_then(|value| value.exit_code),
                timed_out: result.as_ref().is_ok_and(|value| value.timed_out),
                duration_ms: duration_ms(elapsed),
            },
        );
    }
}

impl ProcessEntry {
    fn status(&self) -> ProcessStatus {
        match &self.state {
            ProcessState::Running { pid, .. } => ProcessStatus {
                id: self.id,
                pid: *pid,
                backend: self.backend.clone(),
                command: self.command.clone(),
                session_id: self.session_id.clone(),
                state: "running".to_string(),
                exit_code: None,
                signal: None,
                timed_out: None,
                duration_ms: None,
                started_at_unix_ms: self.started_at_unix_ms,
                error: None,
            },
            ProcessState::Finished(result) => {
                let duration_ms = Some(duration_ms(self.started.elapsed()));
                match result {
                    Ok(value) => ProcessStatus {
                        id: self.id,
                        pid: None,
                        backend: self.backend.clone(),
                        command: self.command.clone(),
                        session_id: self.session_id.clone(),
                        state: "exited".to_string(),
                        exit_code: value.exit_code,
                        signal: value.signal,
                        timed_out: Some(value.timed_out),
                        duration_ms: Some(value.duration_ms),
                        started_at_unix_ms: self.started_at_unix_ms,
                        error: None,
                    },
                    Err(error) => ProcessStatus {
                        id: self.id,
                        pid: None,
                        backend: self.backend.clone(),
                        command: self.command.clone(),
                        session_id: self.session_id.clone(),
                        state: "failed".to_string(),
                        exit_code: None,
                        signal: None,
                        timed_out: None,
                        duration_ms,
                        started_at_unix_ms: self.started_at_unix_ms,
                        error: Some(error.clone()),
                    },
                }
            }
        }
    }
}

fn push_audit(inner: &Inner, entry: AuditEntry) {
    let mut audit = inner.audit.lock().expect("audit mutex");
    while audit.len() >= inner.policy.audit_capacity.max(1) {
        audit.pop_front();
    }
    audit.push_back(entry);
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn duration_ms(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn nonempty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn native_manager(workspace: &Path) -> ExecutionManager {
        ExecConfig::native_only(Some(workspace.to_path_buf()))
            .build()
            .unwrap()
    }

    fn echo_request(text: &str) -> ExecRequest {
        ExecRequest {
            command: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), format!("printf '%s' '{text}'")],
            ..ExecRequest::default()
        }
    }

    #[test]
    fn native_execute_captures_output_and_exit_code() {
        let temp = tempfile::tempdir().unwrap();
        let manager = native_manager(temp.path());
        let result = manager.execute(echo_request("hello")).unwrap();
        assert_eq!(result.backend, "native");
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.stdout, b"hello");
        assert!(result.stderr.is_empty());
        assert!(!result.timed_out);
        assert_eq!(manager.audit_log().len(), 1);
        assert_eq!(manager.audit_log()[0].status, "ok");
        assert_eq!(manager.audit_log()[0].arg_count, 2);

        let failing = manager
            .execute(ExecRequest {
                command: "/bin/sh".to_string(),
                args: vec!["-c".to_string(), "exit 3".to_string()],
                ..ExecRequest::default()
            })
            .unwrap();
        assert_eq!(failing.exit_code, Some(3));
    }

    #[test]
    fn native_execute_passes_cwd_env_and_maps_the_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let nested = workspace.join("project");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("file.txt"), b"from-disk").unwrap();
        let manager = native_manager(&workspace);
        let result = manager
            .execute(ExecRequest {
                command: "/bin/sh".to_string(),
                args: vec![
                    "-c".to_string(),
                    "pwd; cat file.txt; printf '%s' \"$GREETING\"".to_string(),
                ],
                cwd: Some("/workspace/project".to_string()),
                env: [("GREETING".to_string(), "hello-env".to_string())]
                    .into_iter()
                    .collect(),
                ..ExecRequest::default()
            })
            .unwrap();
        let text = String::from_utf8(result.stdout).unwrap();
        assert!(text.contains(&nested.display().to_string()), "{text}");
        assert!(text.contains("from-disk"), "{text}");
        assert!(text.ends_with("hello-env"), "{text}");
    }

    #[test]
    fn arguments_are_never_reinterpreted_by_a_shell() {
        let temp = tempfile::tempdir().unwrap();
        let manager = native_manager(temp.path());
        let marker = temp.path().join("pwned");
        let result = manager
            .execute(ExecRequest {
                command: "/bin/echo".to_string(),
                args: vec![format!("; touch {}", marker.display())],
                ..ExecRequest::default()
            })
            .unwrap();
        assert_eq!(result.exit_code, Some(0));
        assert!(!marker.exists());
        assert!(String::from_utf8_lossy(&result.stdout).contains("touch"));
    }

    #[test]
    fn timeout_kills_the_process_group_and_flags_the_result() {
        let temp = tempfile::tempdir().unwrap();
        let manager = native_manager(temp.path());
        let started = Instant::now();
        let result = manager
            .execute(ExecRequest {
                command: "/bin/sh".to_string(),
                args: vec!["-c".to_string(), "sleep 30 & sleep 30".to_string()],
                timeout_ms: Some(250),
                ..ExecRequest::default()
            })
            .unwrap();
        assert!(result.timed_out);
        assert_eq!(result.exit_code, None);
        assert!(started.elapsed() < Duration::from_secs(5));
        // Both the shell and its children are gone.
        let ps = std::process::Command::new("/bin/sh")
            .args(["-c", "ps -eo args | grep -c '[s]leep 30' || true"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&ps.stdout).trim(), "0");
    }

    #[test]
    fn output_is_capped_and_truncation_is_reported() {
        let temp = tempfile::tempdir().unwrap();
        let manager = native_manager(temp.path());
        let result = manager
            .execute(ExecRequest {
                command: "/bin/sh".to_string(),
                args: vec!["-c".to_string(), "printf 'abcdefghij'".to_string()],
                max_output_bytes: Some(4),
                ..ExecRequest::default()
            })
            .unwrap();
        assert_eq!(result.stdout, b"abcd");
        assert!(result.stdout_truncated);
        assert!(!result.stderr_truncated);
    }

    #[test]
    fn policy_and_request_limits_are_enforced() {
        let temp = tempfile::tempdir().unwrap();
        let mut config = ExecConfig::native_only(Some(temp.path().to_path_buf()));
        config.policy.allowed_commands = Some(BTreeSet::from(["echo".to_string()]));
        let manager = config.build().unwrap();
        let denied = manager.execute(echo_request("nope")).unwrap_err();
        assert!(matches!(denied, ExecError::Denied(_)));
        let allowed = manager
            .execute(ExecRequest {
                command: "echo".to_string(),
                args: vec!["ok".to_string()],
                ..ExecRequest::default()
            })
            .unwrap();
        assert_eq!(allowed.stdout, b"ok\n");

        let too_long = manager
            .execute(ExecRequest {
                command: "echo".to_string(),
                timeout_ms: Some(MAX_TIMEOUT_MS + 1),
                ..ExecRequest::default()
            })
            .unwrap_err();
        assert!(matches!(too_long, ExecError::InvalidRequest(_)));
    }

    #[test]
    fn unknown_and_unavailable_backends_are_reported() {
        let temp = tempfile::tempdir().unwrap();
        let manager = native_manager(temp.path());
        let unknown = manager
            .execute(ExecRequest {
                command: "echo".to_string(),
                backend: Some("qemu".to_string()),
                ..ExecRequest::default()
            })
            .unwrap_err();
        assert!(matches!(unknown, ExecError::UnknownBackend(_)));

        let remote = manager
            .execute(ExecRequest {
                command: "echo".to_string(),
                backend: Some("remote".to_string()),
                ..ExecRequest::default()
            })
            .unwrap_err();
        assert!(matches!(remote, ExecError::Unavailable { .. }));
        let statuses = manager.backend_status();
        let remote_status = statuses
            .iter()
            .find(|status| status.name == "remote")
            .unwrap();
        assert!(!remote_status.available);
        assert!(
            remote_status
                .reason
                .as_deref()
                .unwrap()
                .contains("not implemented")
        );
    }

    #[test]
    fn sessions_lazily_created_and_apply_defaults() {
        let temp = tempfile::tempdir().unwrap();
        let manager = native_manager(temp.path());
        let session = manager
            .open_session(SessionSpec {
                id: Some("work".to_string()),
                backend: Some("native".to_string()),
                cwd: Some(temp.path().display().to_string()),
                env: [("GREETING".to_string(), "from-session".to_string())]
                    .into_iter()
                    .collect(),
            })
            .unwrap();
        assert_eq!(session.id, "work");
        let result = manager
            .execute(ExecRequest {
                command: "/bin/sh".to_string(),
                args: vec![
                    "-c".to_string(),
                    "printf '%s:%s' \"$GREETING\" \"$PWD\"".to_string(),
                ],
                session_id: Some("work".to_string()),
                ..ExecRequest::default()
            })
            .unwrap();
        let text = String::from_utf8(result.stdout).unwrap();
        assert!(text.starts_with("from-session:"), "{text}");
        assert!(text.contains(&temp.path().display().to_string()), "{text}");
        assert_eq!(result.session_id.as_deref(), Some("work"));
        // Request env overrides the session default.
        let overridden = manager
            .execute(ExecRequest {
                command: "/bin/sh".to_string(),
                args: vec!["-c".to_string(), "printf '%s' \"$GREETING\"".to_string()],
                env: [("GREETING".to_string(), "from-request".to_string())]
                    .into_iter()
                    .collect(),
                session_id: Some("work".to_string()),
                ..ExecRequest::default()
            })
            .unwrap();
        assert_eq!(overridden.stdout, b"from-request");

        // Unknown ids are created on first use.
        let lazy = manager
            .execute(ExecRequest {
                command: "echo".to_string(),
                args: vec!["hi".to_string()],
                session_id: Some("auto-session".to_string()),
                ..ExecRequest::default()
            })
            .unwrap();
        assert_eq!(lazy.session_id.as_deref(), Some("auto-session"));
        assert!(manager.session("auto-session").is_some());
        assert_eq!(manager.list_sessions().len(), 2);
    }

    #[test]
    fn background_processes_can_be_observed_killed_and_removed() {
        let temp = tempfile::tempdir().unwrap();
        let manager = native_manager(temp.path());
        let marker = temp.path().join("started");
        let id = manager
            .start(ExecRequest {
                command: "/bin/sh".to_string(),
                args: vec![
                    "-c".to_string(),
                    format!("printf started > {}; sleep 30", marker.display()),
                ],
                session_id: Some("jobs".to_string()),
                ..ExecRequest::default()
            })
            .unwrap();
        // Let the shell reach `sleep` so the output is in the pipe already.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !marker.exists() {
            assert!(Instant::now() < deadline, "job never started");
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(50));
        assert!(manager.process_result(id).is_none());
        assert_eq!(
            manager.process_status(id).unwrap().state,
            "running",
            "{:?}",
            manager.process_status(id)
        );
        assert!(manager.kill_process(id).unwrap());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let status = manager.process_status(id).unwrap();
            if status.state != "running" {
                assert_eq!(status.state, "exited");
                assert_eq!(status.signal, Some(9));
                break;
            }
            assert!(Instant::now() < deadline, "job did not die: {status:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!manager.kill_process(id).unwrap());
        let result = manager.process_result(id).unwrap().unwrap();
        assert!(!result.timed_out);
        manager.remove_process(id).unwrap();
        assert!(manager.process_status(id).is_none());
        assert!(matches!(
            manager.remove_process(id),
            Err(ExecError::ProcessNotFound(_))
        ));
        // The background job inherited the session id, so close_session can
        // still be exercised even with nothing running.
        assert_eq!(manager.close_session("jobs").unwrap(), 0);
        assert!(matches!(
            manager.close_session("jobs"),
            Err(ExecError::SessionNotFound(_))
        ));

        let ok_id = manager
            .start(ExecRequest {
                command: "echo".to_string(),
                args: vec!["background".to_string()],
                ..ExecRequest::default()
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = manager.process_result(ok_id) {
                assert_eq!(result.unwrap().stdout, b"background\n");
                break;
            }
            assert!(Instant::now() < deadline, "job did not finish");
            std::thread::sleep(Duration::from_millis(10));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while manager.audit_log().len() < 2 {
            assert!(Instant::now() < deadline, "audit entry was not written");
            std::thread::sleep(Duration::from_millis(10));
        }
        // The killed job was removed above; only the echo job remains.
        assert_eq!(manager.list_processes().len(), 1);
        assert_eq!(manager.audit_log().len(), 2);
    }

    #[test]
    fn closing_a_session_kills_its_running_jobs() {
        let temp = tempfile::tempdir().unwrap();
        let manager = native_manager(temp.path());
        let id = manager
            .start(ExecRequest {
                command: "sleep".to_string(),
                args: vec!["30".to_string()],
                session_id: Some("teardown".to_string()),
                ..ExecRequest::default()
            })
            .unwrap();
        // Wait until the job is registered and running.
        assert_eq!(manager.process_status(id).unwrap().state, "running");
        assert_eq!(manager.close_session("teardown").unwrap(), 1);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let status = manager.process_status(id).unwrap();
            if status.state != "running" {
                assert_eq!(status.state, "exited");
                break;
            }
            assert!(Instant::now() < deadline, "job did not die: {status:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn concurrency_limit_rejects_excess_requests() {
        let temp = tempfile::tempdir().unwrap();
        let mut config = ExecConfig::native_only(Some(temp.path().to_path_buf()));
        config.policy.max_concurrent = 1;
        let manager = config.build().unwrap();
        let id = manager
            .start(ExecRequest {
                command: "sleep".to_string(),
                args: vec!["2".to_string()],
                ..ExecRequest::default()
            })
            .unwrap();
        let busy = manager.execute(echo_request("x")).unwrap_err();
        assert!(matches!(busy, ExecError::Busy));
        manager.kill_process(id).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if manager.process_status(id).unwrap().state != "running" {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        // Slot is returned by the worker when it finishes; give it a moment.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match manager.execute(echo_request("again")) {
                Ok(_) => break,
                Err(ExecError::Busy) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("slot was not released: {error}"),
            }
        }
    }

    #[test]
    fn proot_requests_route_through_the_fake_tracer() {
        use crate::proot::{Bind, ProotConfig};
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let rootfs = base.join("rootfs");
        let tracer = base.join("libproot_rs.so");
        let loader = base.join("libproot_rs_loader.so");
        let workspace = base.join("workspace");
        std::fs::create_dir_all(rootfs.join("etc")).unwrap();
        std::fs::create_dir_all(rootfs.join("bin")).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(rootfs.join("etc/os-release"), "ID=fixture\n").unwrap();
        std::fs::write(rootfs.join("bin/busybox"), b"stub").unwrap();
        std::fs::write(&loader, b"loader").unwrap();
        std::fs::write(
            &tracer,
            "#!/bin/sh\nprintf 'fake-proot:%s' \"$PROOT_LOADER\"\n",
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tracer, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut proot = ProotConfig::new(&rootfs, &tracer);
        proot.loader = Some(loader);
        proot.tmp_dir = base.join("tmp");
        proot.workspace_host = Some(workspace.clone());
        proot.binds = vec![Bind {
            host: workspace,
            guest: "/workspace".to_string(),
        }];
        let mut config = ExecConfig::native_only(Some(base.to_path_buf()));
        config.proot = Some(proot);
        let manager = config.build().unwrap();
        assert_eq!(manager.backend_names(), vec!["native", "proot", "remote"]);
        let result = manager
            .execute(ExecRequest {
                backend: Some("proot".to_string()),
                command: "/bin/echo".to_string(),
                args: vec!["hi".to_string()],
                ..ExecRequest::default()
            })
            .unwrap();
        assert_eq!(result.backend, "proot");
        assert_eq!(result.exit_code, Some(0));
        assert!(String::from_utf8_lossy(&result.stdout).starts_with("fake-proot:/"));
    }
}
