//! The native backend: runs programs directly on the host OS.
//!
//! This is the desktop and test backend. It is **not** a sandbox — a process
//! started here has exactly the host user's access, just like the
//! `std::process::Command` call `host_exec` used to make. On Android it is
//! disabled at compile time by [`NativeBackend::available`]; Android process
//! execution must go through PRoot.

use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::backend::{ExecutionBackend, RunningProcess};
use crate::process::spawn_with_capture;
use crate::types::{ExecError, ExecRequest, ResolvedLimits};

/// Where the guest-visible workspace lives on the host, if any.
#[derive(Debug, Clone, Default)]
pub struct NativeConfig {
    /// Host directory that `/workspace/...` paths translate to.
    pub workspace_root: Option<PathBuf>,
    /// Guest path prefix mapped to [`Self::workspace_root`].
    pub workspace_guest: String,
}

impl NativeConfig {
    /// Build a config whose `/workspace` prefix maps to `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: Some(root.into()),
            workspace_guest: "/workspace".to_string(),
        }
    }
}

/// Runs commands with `std::process::Command` semantics, plus timeout,
/// output caps and process-group kill.
#[derive(Debug, Clone)]
pub struct NativeBackend {
    config: NativeConfig,
}

impl NativeBackend {
    /// Create a backend. `config.workspace_guest` defaults to `/workspace`.
    pub fn new(mut config: NativeConfig) -> Self {
        if config.workspace_guest.is_empty() {
            config.workspace_guest = "/workspace".to_string();
        }
        Self { config }
    }

    /// Translate `cwd` for the host.
    ///
    /// * `None` → the workspace root when one is configured;
    /// * `/workspace` or `/workspace/<rest>` → `<workspace_root>/<rest>`
    ///   (lexical escapes through `..` are rejected);
    /// * anything else → passed through unchanged, as `host_exec` always did.
    fn resolve_cwd(&self, cwd: Option<&str>) -> Result<Option<PathBuf>, ExecError> {
        let Some(cwd) = cwd else {
            return Ok(self.config.workspace_root.clone());
        };
        let guest = &self.config.workspace_guest;
        let rest = if cwd == guest {
            Some("")
        } else {
            cwd.strip_prefix(guest)
                .and_then(|rest| rest.strip_prefix('/'))
        };
        match (rest, self.config.workspace_root.as_ref()) {
            (Some(rest), Some(root)) => {
                let relative = Path::new(rest);
                for component in relative.components() {
                    if matches!(
                        component,
                        Component::ParentDir | Component::RootDir | Component::Prefix(_)
                    ) {
                        return Err(ExecError::InvalidRequest(format!(
                            "`cwd` `{cwd}` escapes the workspace"
                        )));
                    }
                }
                Ok(Some(root.join(relative)))
            }
            _ => Ok(Some(PathBuf::from(cwd))),
        }
    }
}

impl ExecutionBackend for NativeBackend {
    fn name(&self) -> &'static str {
        "native"
    }

    fn available(&self) -> Result<(), String> {
        if cfg!(target_os = "android") {
            return Err(
                "the native backend is disabled on Android; configure the PRoot backend"
                    .to_string(),
            );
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
        let mut command = Command::new(&request.command);
        command.args(&request.args);
        if request.clear_env {
            command.env_clear();
        }
        if !request.env.is_empty() {
            command.envs(&request.env);
        }
        if let Some(cwd) = self.resolve_cwd(request.cwd.as_deref())? {
            command.current_dir(cwd);
        }
        let child =
            spawn_with_capture(command, limits.max_output).map_err(|source| ExecError::Spawn {
                command: request.command.clone(),
                source,
            })?;
        Ok(Box::new(child))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cwd_maps_the_guest_workspace_prefix() {
        let backend = NativeBackend::new(NativeConfig::new("/data/workspace"));
        assert_eq!(
            backend.resolve_cwd(Some("/workspace")).unwrap(),
            Some(PathBuf::from("/data/workspace"))
        );
        assert_eq!(
            backend.resolve_cwd(Some("/workspace/repo/src")).unwrap(),
            Some(PathBuf::from("/data/workspace/repo/src"))
        );
        assert_eq!(
            backend.resolve_cwd(Some("/tmp")).unwrap(),
            Some(PathBuf::from("/tmp"))
        );
        assert_eq!(
            backend.resolve_cwd(None).unwrap(),
            Some(PathBuf::from("/data/workspace"))
        );
    }

    #[test]
    fn cwd_cannot_escape_the_workspace_through_dotdot() {
        let backend = NativeBackend::new(NativeConfig::new("/data/workspace"));
        let error = backend.resolve_cwd(Some("/workspace/../etc")).unwrap_err();
        assert!(matches!(error, ExecError::InvalidRequest(_)));
    }

    #[test]
    fn cwd_without_workspace_passes_through() {
        let backend = NativeBackend::new(NativeConfig::default());
        assert_eq!(
            backend.resolve_cwd(Some("/workspace/x")).unwrap(),
            Some(PathBuf::from("/workspace/x"))
        );
        assert_eq!(backend.resolve_cwd(None).unwrap(), None);
    }
}
