//! PRoot backend: runs a guest command through the `proot-rs` sidecar.
//!
//! `proot-rs` 0.2.0 is a ptrace tracer plus a small static loader. The
//! tracer accepts `-r ROOTFS`, `--bind=HOST[:GUEST]`, `-w CWD`, `--` and the
//! guest command; it reads `PROOT_LOADER` and `PROOT_TMP_DIR` from its own
//! environment and hands that environment to the guest. This backend builds
//! that invocation without ever going through a shell, clears the tracer's
//! environment first (so host variables never leak into the guest), and
//! keeps the guest confined to the configured binds.
//!
//! `proot-rs` is **not** a security sandbox. The isolation here comes from
//! the rootfs plus the explicit bind list (workspace, `/dev`, `/proc`,
//! `/sys`), not from ptrace.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::backend::{ExecutionBackend, RunningProcess};
use crate::process::spawn_with_capture;
use crate::rootfs::resolve_rootfs;
use crate::types::{ExecError, ExecRequest, ResolvedLimits};

/// Loader names `proot-rs` itself looks for next to the tracer.
const LOADER_NAMES: &[&str] = &["proot-rs-loader", "libproot_rs_loader.so"];

/// One host path shown at a guest path inside the rootfs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bind {
    /// Existing host path.
    pub host: PathBuf,
    /// Absolute guest path (normalised, no `..`).
    pub guest: String,
}

/// Everything the PRoot backend needs to know.
#[derive(Debug, Clone)]
pub struct ProotConfig {
    /// Managed base directory (`<base>/current` → `<base>/roots/<id>`) or a
    /// plain rootfs directory.
    pub rootfs: PathBuf,
    /// `proot-rs` tracer binary, usually packaged as `libproot_rs.so`.
    pub tracer: PathBuf,
    /// Loader binary passed as `PROOT_LOADER`; `None` uses a sibling of the
    /// tracer (`proot-rs-loader` / `libproot_rs_loader.so`).
    pub loader: Option<PathBuf>,
    /// Host directory for the tracer's own files (`PROOT_TMP_DIR`).
    pub tmp_dir: PathBuf,
    /// Bind mounts, in command-line order.
    pub binds: Vec<Bind>,
    /// Environment every guest command starts with (unless `clear_env`).
    pub default_env: BTreeMap<String, String>,
    /// Extra tracer environment merged after defaults (e.g. `PROOT_VERBOSE`).
    pub extra_env: BTreeMap<String, String>,
    /// Guest path that maps to the workspace and is the default cwd.
    pub workspace_guest: String,
    /// Host workspace directory (also the tracer's working directory).
    pub workspace_host: Option<PathBuf>,
}

impl ProotConfig {
    /// Minimal config: rootfs + tracer, standard guest PATH/HOME, tmp dir
    /// under the system temp directory, default workspace guest `/workspace`.
    pub fn new(rootfs: impl Into<PathBuf>, tracer: impl Into<PathBuf>) -> Self {
        Self {
            rootfs: rootfs.into(),
            tracer: tracer.into(),
            loader: None,
            tmp_dir: std::env::temp_dir().join("aishop-proot"),
            binds: Vec::new(),
            default_env: default_guest_env(),
            extra_env: BTreeMap::new(),
            workspace_guest: "/workspace".to_string(),
            workspace_host: None,
        }
    }

    /// Read `AISHOP_EXEC_ROOTFS`, `AISHOP_EXEC_PROOT_TRACER`,
    /// `AISHOP_EXEC_PROOT_LOADER`, `AISHOP_EXEC_PROOT_TMPDIR`,
    /// `AISHOP_EXEC_RESOLV_CONF` and the optional `AISHOP_EXEC_PROOT_VERBOSE`.
    ///
    /// The bind list is [`standard_binds`] for `workspace_root`.
    pub fn from_env(workspace_root: Option<&Path>) -> Result<Self, String> {
        let rootfs = env_nonempty("AISHOP_EXEC_ROOTFS")
            .ok_or_else(|| "AISHOP_EXEC_ROOTFS is not set".to_string())?;
        let tracer = env_nonempty("AISHOP_EXEC_PROOT_TRACER")
            .ok_or_else(|| "AISHOP_EXEC_PROOT_TRACER is not set".to_string())?;
        let mut config = Self::new(rootfs, tracer);
        if let Some(loader) = env_nonempty("AISHOP_EXEC_PROOT_LOADER") {
            config.loader = Some(PathBuf::from(loader));
        }
        if let Some(tmp) = env_nonempty("AISHOP_EXEC_PROOT_TMPDIR") {
            config.tmp_dir = PathBuf::from(tmp);
        }
        config.workspace_host = workspace_root.map(Path::to_path_buf);
        config.binds = standard_binds(workspace_root, &config.workspace_guest);
        if let Some(resolv) = env_nonempty("AISHOP_EXEC_RESOLV_CONF") {
            let host = PathBuf::from(resolv);
            if host.is_file() {
                upsert_bind(
                    &mut config.binds,
                    Bind {
                        host,
                        guest: "/etc/resolv.conf".to_string(),
                    },
                );
            }
        }
        if let Some(verbose) = env_nonempty("AISHOP_EXEC_PROOT_VERBOSE") {
            config
                .extra_env
                .insert("PROOT_VERBOSE".to_string(), verbose);
        }
        Ok(config)
    }

    /// Add the workspace bind (`workspace_host` at `workspace_guest`).
    pub fn with_workspace(mut self, host: impl Into<PathBuf>) -> Self {
        let host = host.into();
        upsert_bind(
            &mut self.binds,
            Bind {
                host: host.clone(),
                guest: self.workspace_guest.clone(),
            },
        );
        self.workspace_host = Some(host);
        self
    }
}

/// The environment a guest command gets when no `clear_env` is requested.
pub fn default_guest_env() -> BTreeMap<String, String> {
    [
        (
            "PATH",
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        ),
        ("HOME", "/root"),
        ("TERM", "dumb"),
        ("LANG", "C.UTF-8"),
        ("TMPDIR", "/tmp"),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value.to_string()))
    .collect()
}

/// Binds the PRoot guest normally needs: the workspace (read-write),
/// `/dev`, `/proc`, `/sys` and `/etc/resolv.conf` when they exist on the
/// host. Nothing else from the host filesystem is exposed.
pub fn standard_binds(workspace_root: Option<&Path>, workspace_guest: &str) -> Vec<Bind> {
    let mut binds: Vec<Bind> = Vec::new();
    if let Some(workspace) = workspace_root {
        upsert_bind(
            &mut binds,
            Bind {
                host: workspace.to_path_buf(),
                guest: workspace_guest.to_string(),
            },
        );
    }
    for guest in ["/dev", "/proc", "/sys"] {
        let host = PathBuf::from(guest);
        if host.exists() {
            upsert_bind(
                &mut binds,
                Bind {
                    host,
                    guest: guest.to_string(),
                },
            );
        }
    }
    let resolv = PathBuf::from("/etc/resolv.conf");
    if resolv.is_file() {
        upsert_bind(
            &mut binds,
            Bind {
                host: resolv,
                guest: "/etc/resolv.conf".to_string(),
            },
        );
    }
    binds
}

fn upsert_bind(binds: &mut Vec<Bind>, bind: Bind) {
    if let Some(existing) = binds.iter_mut().find(|item| item.guest == bind.guest) {
        *existing = bind;
    } else {
        binds.push(bind);
    }
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// A fully built tracer invocation; kept separate from spawning so the
/// argument and environment shape can be asserted without a working tracer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProotInvocation {
    /// Tracer executable.
    pub program: PathBuf,
    /// Tracer arguments, including the guest command after `--`.
    pub args: Vec<String>,
    /// Complete environment of the tracer (and therefore the guest).
    pub env: BTreeMap<String, String>,
    /// Host working directory for the tracer process itself.
    pub cwd_host: Option<PathBuf>,
}

/// PRoot execution backend.
#[derive(Debug, Clone)]
pub struct ProotBackend {
    config: ProotConfig,
    tracer: PathBuf,
    loader: PathBuf,
    tmp_dir: PathBuf,
    binds: Vec<Bind>,
}

impl ProotBackend {
    /// Validate the tracer, loader, tmp dir and bind specs. The rootfs is
    /// resolved at spawn time, so a rootfs that is installed (or activated)
    /// later becomes usable without rebuilding the backend.
    pub fn new(mut config: ProotConfig) -> Result<Self, ExecError> {
        let unavailable = |reason: String| ExecError::Unavailable {
            backend: "proot".to_string(),
            reason,
        };
        let tracer = std::fs::canonicalize(&config.tracer).map_err(|error| {
            unavailable(format!("tracer `{}`: {error}", config.tracer.display()))
        })?;
        if !tracer.is_file() {
            return Err(unavailable(format!(
                "tracer `{}` is not a file",
                tracer.display()
            )));
        }
        let loader = match &config.loader {
            Some(loader) => std::fs::canonicalize(loader)
                .map_err(|error| unavailable(format!("loader `{}`: {error}", loader.display())))?,
            None => {
                let dir = tracer.parent().unwrap_or(Path::new("/"));
                LOADER_NAMES
                    .iter()
                    .map(|name| dir.join(name))
                    .find(|path| path.is_file())
                    .ok_or_else(|| {
                        unavailable(format!(
                            "no loader found next to `{}` (set AISHOP_EXEC_PROOT_LOADER)",
                            tracer.display()
                        ))
                    })?
            }
        };
        if !loader.is_file() {
            return Err(unavailable(format!(
                "loader `{}` is not a file",
                loader.display()
            )));
        }
        let tmp_dir = config.tmp_dir.clone();
        if tmp_dir.as_os_str().is_empty() {
            return Err(unavailable("PROOT_TMP_DIR is empty".to_string()));
        }
        std::fs::create_dir_all(&tmp_dir).map_err(|error| {
            unavailable(format!(
                "cannot create tmp dir `{}`: {error}",
                tmp_dir.display()
            ))
        })?;
        if config.workspace_guest.is_empty() {
            config.workspace_guest = "/workspace".to_string();
        }
        normalize_guest_path(&config.workspace_guest).map_err(unavailable)?;

        let mut binds = config.binds.clone();
        for bind in &mut binds {
            normalize_guest_path(&bind.guest).map_err(unavailable)?;
            if !bind.host.is_absolute() {
                return Err(unavailable(format!(
                    "bind host `{}` must be absolute",
                    bind.host.display()
                )));
            }
            if let Some(text) = bind.host.to_str() {
                if text.contains(':') {
                    return Err(unavailable(format!(
                        "bind host `{text}` contains ':', which proot-rs uses as the HOST:GUEST separator"
                    )));
                }
            } else {
                return Err(unavailable(format!(
                    "bind host `{}` is not valid UTF-8",
                    bind.host.display()
                )));
            }
        }
        Ok(Self {
            config,
            tracer,
            loader,
            tmp_dir,
            binds,
        })
    }

    /// The configuration this backend was built from.
    pub fn config(&self) -> &ProotConfig {
        &self.config
    }

    /// Default guest working directory: the workspace guest path when a
    /// workspace host directory is configured, else `/`.
    pub fn default_guest_cwd(&self) -> String {
        if self.config.workspace_host.is_some() {
            normalize_guest_path(&self.config.workspace_guest).unwrap_or_else(|_| "/".to_string())
        } else {
            "/".to_string()
        }
    }

    /// Resolve the rootfs tree that would be used right now.
    pub fn rootfs_path(&self) -> Result<PathBuf, String> {
        resolve_rootfs(&self.config.rootfs)
    }

    /// Build the tracer invocation for one request. Performs every check
    /// that can fail before a process is started.
    pub fn build_invocation(&self, request: &ExecRequest) -> Result<ProotInvocation, ExecError> {
        let rootfs = self
            .rootfs_path()
            .map_err(|reason| ExecError::Unavailable {
                backend: "proot".to_string(),
                reason,
            })?;
        let cwd = guest_cwd(request.cwd.as_deref(), &self.default_guest_cwd())?;
        let env = self.build_env(request)?;

        let mut args: Vec<String> = Vec::new();
        args.push("-r".to_string());
        args.push(path_text(&rootfs, "rootfs")?);
        for bind in &self.binds {
            args.push(format!(
                "--bind={}:{}",
                path_text(&bind.host, "bind host")?,
                normalize_guest_path(&bind.guest).map_err(ExecError::InvalidRequest)?
            ));
        }
        args.push("-w".to_string());
        args.push(cwd);
        args.push("--".to_string());
        args.push(request.command.clone());
        args.extend(request.args.iter().cloned());

        let cwd_host = self
            .config
            .workspace_host
            .clone()
            .filter(|path| path.is_dir())
            .or_else(|| Some(self.tmp_dir.clone()));
        Ok(ProotInvocation {
            program: self.tracer.clone(),
            args,
            env,
            cwd_host,
        })
    }

    fn build_env(&self, request: &ExecRequest) -> Result<BTreeMap<String, String>, ExecError> {
        let mut env = if request.clear_env {
            BTreeMap::new()
        } else {
            self.config.default_env.clone()
        };
        for (key, value) in &self.config.extra_env {
            env.insert(key.clone(), value.clone());
        }
        for (key, value) in &request.env {
            if key.starts_with("PROOT_") {
                return Err(ExecError::InvalidRequest(format!(
                    "environment variable `{key}` is reserved for the PRoot tracer"
                )));
            }
            env.insert(key.clone(), value.clone());
        }
        // Reserved last: a caller can never redirect the loader or tmp dir.
        env.insert(
            "PROOT_LOADER".to_string(),
            path_text(&self.loader, "loader")?,
        );
        env.insert(
            "PROOT_TMP_DIR".to_string(),
            path_text(&self.tmp_dir, "tmp dir")?,
        );
        Ok(env)
    }
}

impl ExecutionBackend for ProotBackend {
    fn name(&self) -> &'static str {
        "proot"
    }

    fn available(&self) -> Result<(), String> {
        let rootfs = self.rootfs_path()?;
        if !rootfs.is_dir() {
            return Err(format!("rootfs `{}` is not a directory", rootfs.display()));
        }
        if !self.tracer.is_file() {
            return Err(format!("tracer `{}` is missing", self.tracer.display()));
        }
        if !self.loader.is_file() {
            return Err(format!("loader `{}` is missing", self.loader.display()));
        }
        Ok(())
    }

    fn spawn(
        &self,
        request: &ExecRequest,
        limits: &ResolvedLimits,
    ) -> Result<Box<dyn RunningProcess>, ExecError> {
        self.available().map_err(|reason| ExecError::Unavailable {
            backend: self.name().to_string(),
            reason,
        })?;
        let invocation = self.build_invocation(request)?;
        let mut command = Command::new(&invocation.program);
        command.args(&invocation.args);
        // The tracer forwards its own environment to the guest, so the
        // clear+set here is exactly the guest's environment too.
        command.env_clear();
        command.envs(&invocation.env);
        if let Some(cwd) = &invocation.cwd_host {
            command.current_dir(cwd);
        }
        let child =
            spawn_with_capture(command, limits.max_output).map_err(|source| ExecError::Spawn {
                command: invocation.program.display().to_string(),
                source,
            })?;
        Ok(Box::new(child))
    }
}

fn path_text(path: &Path, what: &str) -> Result<String, ExecError> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        ExecError::InvalidRequest(format!(
            "{what} path `{}` is not valid UTF-8",
            path.display()
        ))
    })
}

/// Normalise an absolute guest path (`.`, duplicate `/`, trailing `/`) and
/// reject relative paths and `..` components.
pub fn normalize_guest_path(path: &str) -> Result<String, String> {
    if path.is_empty() {
        return Err("guest path is empty".to_string());
    }
    if path.contains('\0') {
        return Err("guest path contains a NUL byte".to_string());
    }
    if !path.starts_with('/') {
        return Err(format!("guest path `{path}` must be absolute"));
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(format!("guest path `{path}` must not contain `..`")),
            part => parts.push(part),
        }
    }
    if parts.is_empty() {
        return Ok("/".to_string());
    }
    Ok(format!("/{}", parts.join("/")))
}

fn guest_cwd(requested: Option<&str>, default: &str) -> Result<String, ExecError> {
    match requested {
        Some(cwd) => normalize_guest_path(cwd).map_err(|reason| {
            ExecError::InvalidRequest(format!(
                "`cwd` must be an absolute guest path without `..`: {reason}"
            ))
        }),
        None => normalize_guest_path(default).map_err(ExecError::InvalidRequest),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    struct Fixture {
        _temp: tempfile::TempDir,
        rootfs: PathBuf,
        tracer: PathBuf,
        loader: PathBuf,
        tmp: PathBuf,
        workspace: PathBuf,
        trace_out: PathBuf,
        env_out: PathBuf,
    }

    fn fake_tracer(trace_out: &Path, env_out: &Path, body: &str) -> String {
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nenv > '{}'\n{}\n",
            trace_out.display(),
            env_out.display(),
            body
        )
    }

    fn fixture(body: &str) -> Fixture {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let rootfs = base.join("rootfs");
        let tracer = base.join("libproot_rs.so");
        let loader = base.join("libproot_rs_loader.so");
        let tmp = base.join("tmp");
        let workspace = base.join("workspace");
        let trace_out = base.join("argv.txt");
        let env_out = base.join("env.txt");
        fs::create_dir_all(rootfs.join("etc")).unwrap();
        fs::create_dir_all(rootfs.join("bin")).unwrap();
        fs::create_dir_all(&workspace).unwrap();
        fs::write(rootfs.join("etc/os-release"), "ID=fixture\n").unwrap();
        fs::write(rootfs.join("bin/busybox"), b"stub").unwrap();
        fs::write(&loader, b"loader").unwrap();
        fs::write(&tracer, fake_tracer(&trace_out, &env_out, body)).unwrap();
        fs::set_permissions(&tracer, fs::Permissions::from_mode(0o755)).unwrap();
        Fixture {
            _temp: temp,
            rootfs,
            tracer,
            loader,
            tmp,
            workspace,
            trace_out,
            env_out,
        }
    }

    fn backend_for(fixture: &Fixture) -> ProotBackend {
        let mut config = ProotConfig::new(&fixture.rootfs, &fixture.tracer);
        config.loader = Some(fixture.loader.clone());
        config.tmp_dir = fixture.tmp.clone();
        config.workspace_host = Some(fixture.workspace.clone());
        config.binds = vec![Bind {
            host: fixture.workspace.clone(),
            guest: "/workspace".to_string(),
        }];
        ProotBackend::new(config).unwrap()
    }

    fn limits() -> ResolvedLimits {
        ResolvedLimits {
            timeout: Duration::from_secs(5),
            max_output: 64 * 1024,
        }
    }

    #[test]
    fn invocation_has_the_expected_argv_and_environment() {
        let fixture = fixture("echo ok");
        let backend = backend_for(&fixture);
        let request = ExecRequest {
            command: "/bin/echo".to_string(),
            args: vec![
                "hello world".to_string(),
                "$(touch /tmp/should-not-run)".to_string(),
            ],
            cwd: Some("/workspace/project".to_string()),
            env: [("GREETING".to_string(), "hi".to_string())]
                .into_iter()
                .collect(),
            ..ExecRequest::default()
        };
        let invocation = backend.build_invocation(&request).unwrap();
        assert_eq!(
            invocation.program,
            fs::canonicalize(&fixture.tracer).unwrap()
        );
        let rootfs = invocation
            .args
            .windows(2)
            .find(|pair| pair[0] == "-r")
            .map(|pair| pair[1].clone())
            .unwrap();
        assert_eq!(
            rootfs,
            fs::canonicalize(&fixture.rootfs)
                .unwrap()
                .display()
                .to_string()
        );
        assert!(invocation.args.contains(&format!(
            "--bind={}:/workspace",
            fixture.workspace.display()
        )));
        let cwd_at = invocation.args.iter().position(|arg| arg == "-w").unwrap();
        assert_eq!(invocation.args[cwd_at + 1], "/workspace/project");
        let separator = invocation.args.iter().position(|arg| arg == "--").unwrap();
        assert_eq!(
            &invocation.args[separator + 1..],
            ["/bin/echo", "hello world", "$(touch /tmp/should-not-run)"]
        );
        assert_eq!(
            invocation.env.get("GREETING").map(String::as_str),
            Some("hi")
        );
        assert_eq!(
            invocation.env.get("PROOT_LOADER").map(String::as_str),
            Some(fs::canonicalize(&fixture.loader).unwrap().to_str().unwrap())
        );
        assert_eq!(
            invocation.env.get("PROOT_TMP_DIR").map(String::as_str),
            Some(fixture.tmp.display().to_string().as_str())
        );
        assert!(invocation.env.contains_key("PATH"));
        assert_eq!(
            invocation.env.get("HOME").map(String::as_str),
            Some("/root")
        );
    }

    #[test]
    fn default_cwd_is_the_workspace_or_root() {
        let fixture = fixture("echo ok");
        let backend = backend_for(&fixture);
        let request = ExecRequest {
            command: "echo".to_string(),
            ..ExecRequest::default()
        };
        let invocation = backend.build_invocation(&request).unwrap();
        let cwd_at = invocation.args.iter().position(|arg| arg == "-w").unwrap();
        assert_eq!(invocation.args[cwd_at + 1], "/workspace");
        assert_eq!(backend.default_guest_cwd(), "/workspace");

        let mut config = ProotConfig::new(&fixture.rootfs, &fixture.tracer);
        config.loader = Some(fixture.loader.clone());
        config.tmp_dir = fixture.tmp.clone();
        let plain = ProotBackend::new(config).unwrap();
        assert_eq!(plain.default_guest_cwd(), "/");
    }

    #[test]
    fn guest_cwd_and_reserved_env_are_validated() {
        let fixture = fixture("echo ok");
        let backend = backend_for(&fixture);
        for bad in ["relative", "/workspace/../etc", "/a//../../b", ""] {
            let request = ExecRequest {
                command: "echo".to_string(),
                cwd: Some(bad.to_string()),
                ..ExecRequest::default()
            };
            assert!(matches!(
                backend.build_invocation(&request),
                Err(ExecError::InvalidRequest(_))
            ));
        }
        let request = ExecRequest {
            command: "echo".to_string(),
            env: [("PROOT_NO_SECCOMP".to_string(), "1".to_string())]
                .into_iter()
                .collect(),
            ..ExecRequest::default()
        };
        assert!(matches!(
            backend.build_invocation(&request),
            Err(ExecError::InvalidRequest(_))
        ));
        assert_eq!(normalize_guest_path("/a//b/./c/").unwrap(), "/a/b/c");
        assert_eq!(normalize_guest_path("/").unwrap(), "/");
        assert!(normalize_guest_path("../x").is_err());
    }

    #[test]
    fn clear_env_starts_from_an_empty_guest_environment() {
        let fixture = fixture("echo ok");
        let backend = backend_for(&fixture);
        let request = ExecRequest {
            command: "echo".to_string(),
            clear_env: true,
            env: [("ONLY".to_string(), "this".to_string())]
                .into_iter()
                .collect(),
            ..ExecRequest::default()
        };
        let invocation = backend.build_invocation(&request).unwrap();
        let mut keys: Vec<&String> = invocation.env.keys().collect();
        keys.sort();
        assert_eq!(
            keys,
            ["ONLY", "PROOT_LOADER", "PROOT_TMP_DIR"]
                .iter()
                .map(|key| key.to_string())
                .collect::<Vec<_>>()
                .iter()
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn missing_rootfs_is_reported_as_unavailable() {
        let fixture = fixture("echo ok");
        let mut config = ProotConfig::new(fixture._temp.path().join("missing"), &fixture.tracer);
        config.loader = Some(fixture.loader.clone());
        config.tmp_dir = fixture.tmp.clone();
        let backend = ProotBackend::new(config).unwrap();
        assert!(backend.available().is_err());
        let request = ExecRequest {
            command: "echo".to_string(),
            ..ExecRequest::default()
        };
        let error = match backend.spawn(&request, &limits()) {
            Ok(_) => panic!("spawn must fail"),
            Err(error) => error,
        };
        assert!(matches!(error, ExecError::Unavailable { .. }));
    }

    #[test]
    fn missing_loader_is_reported_when_the_backend_is_built() {
        let fixture = fixture("echo ok");
        let mut config = ProotConfig::new(&fixture.rootfs, &fixture.tracer);
        config.tmp_dir = fixture.tmp.clone();
        // No loader next to the tracer and none configured.
        fs::remove_file(&fixture.loader).unwrap();
        let error = match ProotBackend::new(config) {
            Ok(_) => panic!("loaderless backend must be rejected"),
            Err(error) => error,
        };
        assert!(matches!(error, ExecError::Unavailable { .. }));
    }

    #[test]
    fn fake_tracer_receives_argv_and_environment_without_a_shell() {
        let fixture = fixture("echo tracer-ran\nexit 7");
        let backend = backend_for(&fixture);
        let request = ExecRequest {
            command: "/bin/echo".to_string(),
            args: vec!["a b".to_string(), "; echo pwned".to_string()],
            env: [("GREETING".to_string(), "hi".to_string())]
                .into_iter()
                .collect(),
            ..ExecRequest::default()
        };
        let process = backend.spawn(&request, &limits()).unwrap();
        assert!(process.pid().is_some());
        let outcome = process.wait(Some(Duration::from_secs(5))).unwrap();
        assert_eq!(outcome.exit_code, Some(7));
        assert_eq!(outcome.stdout, b"tracer-ran\n");
        assert!(!outcome.timed_out);

        let argv = fs::read_to_string(&fixture.trace_out).unwrap();
        let lines: Vec<&str> = argv.lines().collect();
        let separator = lines.iter().position(|line| *line == "--").unwrap();
        assert_eq!(
            &lines[separator + 1..],
            ["/bin/echo", "a b", "; echo pwned"]
        );
        assert!(lines.contains(&"-r"));
        assert!(lines.contains(&"-w"));
        assert!(
            lines
                .iter()
                .any(|line| *line == format!("--bind={}:/workspace", fixture.workspace.display()))
        );

        let env = fs::read_to_string(&fixture.env_out).unwrap();
        let has = |key: &str| env.lines().any(|line| line.starts_with(&format!("{key}=")));
        assert!(has("GREETING"));
        assert!(has("PROOT_LOADER"));
        assert!(has("PROOT_TMP_DIR"));
        assert!(has("PATH"));
        // Host-only variables were cleared before the tracer started.
        assert!(!has("HOSTNAME"));
        assert!(!has("SHELL"));
    }

    #[test]
    fn fake_tracer_timeout_kills_the_process_group() {
        let fixture = fixture("sleep 30");
        let backend = backend_for(&fixture);
        let request = ExecRequest {
            command: "/bin/echo".to_string(),
            ..ExecRequest::default()
        };
        let process = backend.spawn(&request, &limits()).unwrap();
        let outcome = process.wait(Some(Duration::from_millis(200))).unwrap();
        assert!(outcome.timed_out);
        assert_eq!(outcome.exit_code, None);
        assert!(outcome.duration_ms < 5_000);
    }
}
