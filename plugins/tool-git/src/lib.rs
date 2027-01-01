//! # tool-git
//!
//! WASM plugin providing git tools. Local repository operations run entirely
//! in-process through `gix` (pure Rust, no native `git` binary required), so
//! they work on hosts such as Android where toybox ships no git. Network
//! operations (`git.clone`, `git.fetch`, `git.pull`, `git.push`) use the host's
//! [`Context::exec`] seam and still require a `git` executable.
//!
//! The plugin asks for `log`, `process` and `fs:workspace`, provides the `git`
//! service (version `1.0.0`) and exposes read-only inspection tools plus
//! explicitly gated mutation and network tools. Every input is validated before
//! any operation; paths are workspace-relative and cannot escape the workspace
//! or touch `.git`. Before any local command other than `git.init`, the plugin
//! checks that the workspace has its own `.git`, so an enclosing repository
//! above the workspace is never touched.
//!
//! Read tools (`git.status`, `git.diff`, `git.log`, `git.show`,
//! `git.branch.list`, `git.remote.list`) run without an approval gate. Tools
//! that change the working tree, refs, or remote state are listed in
//! `write_tools` in `plugin.toml`: `git.init`, `git.clone`, `git.add`,
//! `git.commit`, `git.branch.create`, `git.branch.delete`, `git.branch.switch`,
//! `git.fetch`, `git.pull`, `git.push`. The host's service bridge refuses those
//! writes with `ApprovalDenied`, while `POST /call` asks for the two-step
//! approval token.
//!
//! Build the artifact with:
//!
//! ```text
//! cd plugins/tool-git
//! cargo build --target wasm32-wasip1 --release
//! ```
//!
//! which writes `plugins/tool-git/target/wasm32-wasip1/release/tool_git.wasm`
//! (the plugin's `.cargo/config.toml` keeps the target directory local; from
//! the workspace root the artifact lands in the workspace `target/`).

#![deny(missing_docs)]

use kernel::{Capability, Manifest, PluginId};
use plugin_sdk::{Context, Plugin, PluginError, Tool, unsupported};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[cfg(target_family = "wasm")]
mod abi;

mod git_ops;

/// Guest path the host maps to the workspace root.
const WORKSPACE_CWD: &str = "/workspace";
/// Largest accepted relative path argument, in bytes.
const MAX_PATH_CHARS: usize = 1024;
/// Largest accepted commit message, in bytes.
const MAX_MESSAGE_BYTES: usize = 64 * 1024;
/// Upper bound on the number of paths in one `git.add` call.
const MAX_PATHS: usize = 200;
/// Default number of commits returned by `git.log`.
const DEFAULT_LOG_LIMIT: u64 = 20;
/// Largest number of commits one `git.log` call may request.
const MAX_LOG_LIMIT: u64 = 200;
/// Largest shallow-clone depth accepted by `git.clone`.
const MAX_CLONE_DEPTH: u64 = 1000;

/// Tools this plugin exposes.
pub const TOOLS: &[Tool] = &[
    Tool::with_schema(
        "git.status",
        "Show the workspace repository's short branch and working tree status.",
        r#"{"type":"object","properties":{},"required":[]}"#,
    ),
    Tool::with_schema(
        "git.diff",
        "Show working tree or staged changes, optionally limited to one path.",
        r#"{"type":"object","properties":{"staged":{"type":"boolean","description":"Show staged changes (`--cached`) instead of unstaged changes."},"stat":{"type":"boolean","description":"Show a diffstat instead of the full patch."},"path":{"type":"string","description":"Optional workspace-relative path to limit the diff."}},"required":[]}"#,
    ),
    Tool::with_schema(
        "git.log",
        "Show recent commits in one-line form, optionally limited to one path.",
        r#"{"type":"object","properties":{"limit":{"type":"integer","minimum":1,"maximum":200,"description":"Number of commits to show (default 20)."},"path":{"type":"string","description":"Optional workspace-relative path to limit the history."}},"required":[]}"#,
    ),
    Tool::with_schema(
        "git.show",
        "Show one commit or revision, optionally limited to one path.",
        r#"{"type":"object","properties":{"rev":{"type":"string","description":"Commit-ish to show (for example HEAD, a branch, a tag or HEAD~1)."},"path":{"type":"string","description":"Optional workspace-relative path to limit the diff."}},"required":["rev"]}"#,
    ),
    Tool::with_schema(
        "git.branch.list",
        "List local and remote-tracking branches with their short commit ids and upstreams.",
        r#"{"type":"object","properties":{},"required":[]}"#,
    ),
    Tool::with_schema(
        "git.remote.list",
        "List configured remotes and their fetch/push URLs.",
        r#"{"type":"object","properties":{},"required":[]}"#,
    ),
    Tool::with_schema(
        "git.init",
        "Initialize a git repository in the workspace root.",
        r#"{"type":"object","properties":{"default_branch":{"type":"string","description":"Optional initial branch name (for example main)."}},"required":[]}"#,
    ),
    Tool::with_schema(
        "git.clone",
        "Clone a remote repository into the workspace root. The workspace must be empty.",
        r#"{"type":"object","properties":{"url":{"type":"string","description":"https, http, ssh, git or scp-like remote URL. Local paths and file:// are rejected."},"depth":{"type":"integer","minimum":1,"maximum":1000,"description":"Optional shallow-clone depth."}},"required":["url"]}"#,
    ),
    Tool::with_schema(
        "git.add",
        "Stage workspace-relative paths (including deletions) for the next commit.",
        r#"{"type":"object","properties":{"paths":{"type":"array","items":{"type":"string"},"description":"Workspace-relative paths to stage."}},"required":["paths"]}"#,
    ),
    Tool::with_schema(
        "git.commit",
        "Create a commit from the staged changes with the given message.",
        r#"{"type":"object","properties":{"message":{"type":"string","description":"Commit message."},"all":{"type":"boolean","description":"Also stage changes to tracked files (`--all`)."}},"required":["message"]}"#,
    ),
    Tool::with_schema(
        "git.branch.create",
        "Create a branch at the current HEAD or at an optional start point.",
        r#"{"type":"object","properties":{"name":{"type":"string","description":"New branch name."},"start_point":{"type":"string","description":"Optional commit-ish to start from (default HEAD)."}},"required":["name"]}"#,
    ),
    Tool::with_schema(
        "git.branch.delete",
        "Delete a local branch; force deletes even if it is not merged.",
        r#"{"type":"object","properties":{"name":{"type":"string","description":"Branch name to delete."},"force":{"type":"boolean","description":"Use `git branch -D` instead of `-d`."}},"required":["name"]}"#,
    ),
    Tool::with_schema(
        "git.branch.switch",
        "Switch the working tree to an existing local branch.",
        r#"{"type":"object","properties":{"name":{"type":"string","description":"Branch name to switch to."}},"required":["name"]}"#,
    ),
    Tool::with_schema(
        "git.fetch",
        "Fetch updates from a remote (or the current branch's upstream).",
        r#"{"type":"object","properties":{"remote":{"type":"string","description":"Optional remote name (default: the upstream remote)."},"prune":{"type":"boolean","description":"Remove remote-tracking refs that no longer exist on the remote (`--prune`)."}},"required":[]}"#,
    ),
    Tool::with_schema(
        "git.pull",
        "Fetch and fast-forward the current branch; fails instead of creating a merge.",
        r#"{"type":"object","properties":{"remote":{"type":"string","description":"Optional remote name."},"branch":{"type":"string","description":"Optional branch name; requires `remote`."}},"required":[]}"#,
    ),
    Tool::with_schema(
        "git.push",
        "Push commits to a remote (or the current branch's upstream).",
        r#"{"type":"object","properties":{"remote":{"type":"string","description":"Optional remote name."},"branch":{"type":"string","description":"Optional branch name; requires `remote`."},"set_upstream":{"type":"boolean","description":"Record the pushed branch as upstream (`-u`); requires `remote` and `branch`."}},"required":[]}"#,
    ),
    Tool::new("git.tools.list", "List this plugin's tools"),
];

/// Mutating and network tools declared in `plugin.toml`'s `write_tools`.
#[cfg(test)]
const WRITE_TOOLS: &[&str] = &[
    "git.init",
    "git.clone",
    "git.add",
    "git.commit",
    "git.branch.create",
    "git.branch.delete",
    "git.branch.switch",
    "git.fetch",
    "git.pull",
    "git.push",
];

/// Every non-write tool, including the discovery tool.
#[cfg(test)]
const READ_TOOLS: &[&str] = &[
    "git.status",
    "git.diff",
    "git.log",
    "git.show",
    "git.branch.list",
    "git.remote.list",
    "git.tools.list",
];

/// The git tools plugin: validates inputs, runs local operations in-process
/// via `gix`, and delegates network operations to the host execution manager.
pub struct ToolGitPlugin<C: Context> {
    context: C,
    workspace: PathBuf,
}

impl<C: Context> Plugin for ToolGitPlugin<C> {
    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        match tool {
            "git.status" => self.status(input),
            "git.diff" => self.diff(input),
            "git.log" => self.log(input),
            "git.show" => self.show(input),
            "git.branch.list" => self.branch_list(input),
            "git.remote.list" => self.remote_list(input),
            "git.init" => self.init(input),
            "git.clone" => self.clone_repo(input),
            "git.add" => self.add(input),
            "git.commit" => self.commit(input),
            "git.branch.create" => self.branch_create(input),
            "git.branch.delete" => self.branch_delete(input),
            "git.branch.switch" => self.branch_switch(input),
            "git.fetch" => self.fetch(input),
            "git.pull" => self.pull(input),
            "git.push" => self.push(input),
            "git.tools.list" => self.tools_list(),
            _ => Err(unsupported(tool)),
        }
    }

    fn manifest() -> Manifest {
        Manifest {
            id: PluginId::new("tool-git").expect("static id is valid"),
            name: "Git tools".to_string(),
            version: "0.1.0".parse().expect("static version is valid"),
            provides: [(
                "git".to_owned(),
                "1.0.0".parse().expect("static version is valid"),
            )]
            .into(),
            requires: BTreeMap::new(),
            capabilities: BTreeSet::from([
                Capability::Log,
                Capability::Process,
                Capability::Fs(vec!["workspace".to_string()]),
            ]),
            signature: None,
            host_min: None,
            sidecar: None,
        }
    }
}

impl<C: Context> ToolGitPlugin<C> {
    /// Create a new instance with `/workspace` as the workspace root.
    pub fn new(context: C) -> Self {
        Self {
            context,
            workspace: "/workspace".into(),
        }
    }

    /// Create a new instance with an explicit workspace root (used in tests).
    pub fn with_workspace(context: C, workspace: PathBuf) -> Self {
        Self { context, workspace }
    }

    /// Map a `git_ops` error to a host error.
    fn ops_err(e: git_ops::OpsError) -> PluginError {
        PluginError::Host {
            operation: "git",
            message: e.to_string(),
        }
    }

    /// Refuse to run local commands outside a workspace-root repository.
    fn ensure_repo(&mut self) -> Result<(), PluginError> {
        let git_dir = self.workspace.join(".git");
        if !git_dir.exists() {
            return Err(PluginError::Host {
                operation: "git",
                message: "workspace is not a git repository (missing `.git`); run `git.init` or `git.clone` first".to_string(),
            });
        }
        if git_dir
            .symlink_metadata()
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            return Err(PluginError::Host {
                operation: "git",
                message: "workspace `.git` is a symlink; refusing to operate outside workspace"
                    .to_string(),
            });
        }
        git_ops::open_repo(&self.workspace).map_err(Self::ops_err)?;
        Ok(())
    }

    /// Run one `git` argument vector in the workspace root and wrap the
    /// result as `{status, stdout, stderr}`. Used only for network operations.
    fn run_git(&mut self, args: &[String]) -> Result<Vec<u8>, PluginError> {
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let result = self.context.exec("git", &arg_refs, Some(WORKSPACE_CWD))?;
        let output = serde_json::json!({
            "status": result.status,
            "stdout": String::from_utf8_lossy(&result.stdout),
            "stderr": String::from_utf8_lossy(&result.stderr),
        });
        serde_json::to_vec(&output).map_err(|error| PluginError::Internal {
            message: format!("encoding the git result: {error}"),
        })
    }

    fn status(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let _ = parse_object("git.status", input)?;
        self.ensure_repo()?;
        Ok(git_ops::status(&self.workspace)
            .map_err(Self::ops_err)?
            .to_json())
    }

    fn diff(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let tool = "git.diff";
        let object = parse_object(tool, input)?;
        let staged = optional_bool(tool, &object, "staged")?.unwrap_or(false);
        let stat = optional_bool(tool, &object, "stat")?.unwrap_or(false);
        let path = optional_path(tool, &object)?;
        self.ensure_repo()?;
        Ok(
            git_ops::diff(&self.workspace, staged, stat, path.as_deref())
                .map_err(Self::ops_err)?
                .to_json(),
        )
    }

    fn log(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let tool = "git.log";
        let object = parse_object(tool, input)?;
        let limit = optional_u64(tool, &object, "limit")?.unwrap_or(DEFAULT_LOG_LIMIT);
        if !(1..=MAX_LOG_LIMIT).contains(&limit) {
            return Err(PluginError::invalid_input(
                tool,
                format!("`limit` must be between 1 and {MAX_LOG_LIMIT}"),
            ));
        }
        let path = optional_path(tool, &object)?;
        self.ensure_repo()?;
        Ok(
            git_ops::log(&self.workspace, limit as usize, path.as_deref())
                .map_err(Self::ops_err)?
                .to_json(),
        )
    }

    fn show(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let tool = "git.show";
        let object = parse_object(tool, input)?;
        let rev = required_rev(tool, &object, "rev")?;
        let path = optional_path(tool, &object)?;
        self.ensure_repo()?;
        Ok(git_ops::show(&self.workspace, &rev, path.as_deref())
            .map_err(Self::ops_err)?
            .to_json())
    }

    fn branch_list(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let _ = parse_object("git.branch.list", input)?;
        self.ensure_repo()?;
        Ok(git_ops::branch_list(&self.workspace)
            .map_err(Self::ops_err)?
            .to_json())
    }

    fn remote_list(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let _ = parse_object("git.remote.list", input)?;
        self.ensure_repo()?;
        Ok(git_ops::remote_list(&self.workspace)
            .map_err(Self::ops_err)?
            .to_json())
    }

    fn init(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let tool = "git.init";
        let object = parse_object(tool, input)?;
        let branch = match optional_str(tool, &object, "default_branch")? {
            Some(raw) => Some(validate_ref_name(tool, "default_branch", &raw)?),
            None => None,
        };
        Ok(git_ops::init(&self.workspace, branch.as_deref())
            .map_err(Self::ops_err)?
            .to_json())
    }

    fn clone_repo(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let tool = "git.clone";
        let object = parse_object(tool, input)?;
        let url = required_str(tool, &object, "url")?;
        validate_clone_url(tool, &url)?;
        let depth = optional_u64(tool, &object, "depth")?;
        if depth.is_some_and(|value| !(1..=MAX_CLONE_DEPTH).contains(&value)) {
            return Err(PluginError::invalid_input(
                tool,
                format!("`depth` must be between 1 and {MAX_CLONE_DEPTH}"),
            ));
        }
        let mut args = vec!["clone".to_string()];
        if let Some(depth) = depth {
            args.push("--depth".to_string());
            args.push(depth.to_string());
        }
        args.push("--".to_string());
        args.push(url);
        args.push(".".to_string());
        self.run_git(&args)
    }

    fn add(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let tool = "git.add";
        let object = parse_object(tool, input)?;
        let paths = required_paths(tool, &object)?;
        self.ensure_repo()?;
        Ok(git_ops::add(&self.workspace, &paths)
            .map_err(Self::ops_err)?
            .to_json())
    }

    fn commit(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let tool = "git.commit";
        let object = parse_object(tool, input)?;
        let message = required_message(tool, &object)?;
        let all = optional_bool(tool, &object, "all")?.unwrap_or(false);
        self.ensure_repo()?;
        Ok(git_ops::commit(&self.workspace, &message, all)
            .map_err(Self::ops_err)?
            .to_json())
    }

    fn branch_create(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let tool = "git.branch.create";
        let object = parse_object(tool, input)?;
        let name = required_ref_name(tool, &object, "name")?;
        let start_point = match optional_str(tool, &object, "start_point")? {
            Some(raw) => Some(validate_rev(tool, "start_point", &raw)?),
            None => None,
        };
        self.ensure_repo()?;
        Ok(
            git_ops::branch_create(&self.workspace, &name, start_point.as_deref())
                .map_err(Self::ops_err)?
                .to_json(),
        )
    }

    fn branch_delete(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let tool = "git.branch.delete";
        let object = parse_object(tool, input)?;
        let name = required_ref_name(tool, &object, "name")?;
        let force = optional_bool(tool, &object, "force")?.unwrap_or(false);
        self.ensure_repo()?;
        Ok(git_ops::branch_delete(&self.workspace, &name, force)
            .map_err(Self::ops_err)?
            .to_json())
    }

    fn branch_switch(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let tool = "git.branch.switch";
        let object = parse_object(tool, input)?;
        let name = required_ref_name(tool, &object, "name")?;
        self.ensure_repo()?;
        Ok(git_ops::branch_switch(&self.workspace, &name)
            .map_err(Self::ops_err)?
            .to_json())
    }

    fn fetch(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let tool = "git.fetch";
        let object = parse_object(tool, input)?;
        let remote = optional_remote(tool, &object, "remote")?;
        let prune = optional_bool(tool, &object, "prune")?.unwrap_or(false);
        self.ensure_repo()?;
        let mut args = vec!["fetch".to_string()];
        if prune {
            args.push("--prune".to_string());
        }
        if let Some(remote) = remote {
            args.push(remote);
        }
        self.run_git(&args)
    }

    fn pull(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let tool = "git.pull";
        let object = parse_object(tool, input)?;
        let remote = optional_remote(tool, &object, "remote")?;
        let branch = optional_branch(tool, &object, "branch")?;
        if branch.is_some() && remote.is_none() {
            return Err(PluginError::invalid_input(
                tool,
                "`branch` requires `remote`",
            ));
        }
        self.ensure_repo()?;
        let mut args = vec!["pull".to_string(), "--ff-only".to_string()];
        if let Some(remote) = remote {
            args.push(remote);
            if let Some(branch) = branch {
                args.push(branch);
            }
        }
        self.run_git(&args)
    }

    fn push(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let tool = "git.push";
        let object = parse_object(tool, input)?;
        let remote = optional_remote(tool, &object, "remote")?;
        let branch = optional_branch(tool, &object, "branch")?;
        let set_upstream = optional_bool(tool, &object, "set_upstream")?.unwrap_or(false);
        if branch.is_some() && remote.is_none() {
            return Err(PluginError::invalid_input(
                tool,
                "`branch` requires `remote`",
            ));
        }
        if set_upstream && (remote.is_none() || branch.is_none()) {
            return Err(PluginError::invalid_input(
                tool,
                "`set_upstream` requires both `remote` and `branch`",
            ));
        }
        self.ensure_repo()?;
        let mut args = vec!["push".to_string()];
        if set_upstream {
            args.push("-u".to_string());
        }
        if let Some(remote) = remote {
            args.push(remote);
            if let Some(branch) = branch {
                args.push(branch);
            }
        }
        self.run_git(&args)
    }

    /// List this plugin's tools (`git.tools.list`).
    fn tools_list(&mut self) -> Result<Vec<u8>, PluginError> {
        let tools: Vec<Value> = TOOLS
            .iter()
            .map(|tool| {
                serde_json::json!({
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.input_schema,
                })
            })
            .collect();
        Ok(serde_json::to_vec(&serde_json::json!({ "tools": tools })).unwrap_or_default())
    }
}

/// Decode a tool input as a JSON object. Empty input is accepted as `{}` for
/// tools without arguments; `tool` named in every error.
fn parse_object(tool: &str, input: &[u8]) -> Result<Map<String, Value>, PluginError> {
    let text = std::str::from_utf8(input).map_err(|error| {
        PluginError::invalid_input(tool, format!("expected UTF-8 JSON: {error}"))
    })?;
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    let value: Value = serde_json::from_str(text)
        .map_err(|error| PluginError::invalid_input(tool, format!("expected JSON: {error}")))?;
    match value {
        Value::Object(object) => Ok(object),
        _ => Err(PluginError::invalid_input(tool, "expected a JSON object")),
    }
}

/// Read a required string field.
fn required_str(tool: &str, object: &Map<String, Value>, key: &str) -> Result<String, PluginError> {
    match object.get(key) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(_) => Err(PluginError::invalid_input(
            tool,
            format!("`{key}` must be a string"),
        )),
        None => Err(PluginError::invalid_input(tool, format!("missing `{key}`"))),
    }
}

/// Read an optional string field; `null` counts as absent.
fn optional_str(
    tool: &str,
    object: &Map<String, Value>,
    key: &str,
) -> Result<Option<String>, PluginError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(PluginError::invalid_input(
            tool,
            format!("`{key}` must be a string"),
        )),
    }
}

/// Read an optional boolean field; `null` counts as absent.
fn optional_bool(
    tool: &str,
    object: &Map<String, Value>,
    key: &str,
) -> Result<Option<bool>, PluginError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(PluginError::invalid_input(
            tool,
            format!("`{key}` must be a boolean"),
        )),
    }
}

/// Read an optional unsigned integer field; `null` counts as absent.
fn optional_u64(
    tool: &str,
    object: &Map<String, Value>,
    key: &str,
) -> Result<Option<u64>, PluginError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number.as_u64().map(Some).ok_or_else(|| {
            PluginError::invalid_input(tool, format!("`{key}` must be a non-negative integer"))
        }),
        Some(_) => Err(PluginError::invalid_input(
            tool,
            format!("`{key}` must be an integer"),
        )),
    }
}

/// Read and validate an optional workspace-relative `path`.
fn optional_path(tool: &str, object: &Map<String, Value>) -> Result<Option<String>, PluginError> {
    match optional_str(tool, object, "path")? {
        Some(path) => Ok(Some(validate_relative_path(tool, &path)?)),
        None => Ok(None),
    }
}

/// Read and validate an optional remote name.
fn optional_remote(
    tool: &str,
    object: &Map<String, Value>,
    key: &str,
) -> Result<Option<String>, PluginError> {
    match optional_str(tool, object, key)? {
        Some(name) => Ok(Some(validate_remote(tool, &name)?)),
        None => Ok(None),
    }
}

/// Read and validate an optional branch name.
fn optional_branch(
    tool: &str,
    object: &Map<String, Value>,
    key: &str,
) -> Result<Option<String>, PluginError> {
    match optional_str(tool, object, key)? {
        Some(name) => Ok(Some(validate_ref_name(tool, key, &name)?)),
        None => Ok(None),
    }
}

/// Read a required branch/ref name field.
fn required_ref_name(
    tool: &str,
    object: &Map<String, Value>,
    key: &str,
) -> Result<String, PluginError> {
    let raw = required_str(tool, object, key)?;
    validate_ref_name(tool, key, &raw)
}

/// Read a required revision field.
fn required_rev(tool: &str, object: &Map<String, Value>, key: &str) -> Result<String, PluginError> {
    let raw = required_str(tool, object, key)?;
    validate_rev(tool, key, &raw)
}

/// Read and validate the `paths` array of `git.add`.
fn required_paths(tool: &str, object: &Map<String, Value>) -> Result<Vec<String>, PluginError> {
    let value = object
        .get("paths")
        .ok_or_else(|| PluginError::invalid_input(tool, "missing `paths`"))?;
    let items = value
        .as_array()
        .ok_or_else(|| PluginError::invalid_input(tool, "`paths` must be an array"))?;
    if items.is_empty() {
        return Err(PluginError::invalid_input(
            tool,
            "`paths` must contain at least one path",
        ));
    }
    if items.len() > MAX_PATHS {
        return Err(PluginError::invalid_input(
            tool,
            format!("`paths` must contain at most {MAX_PATHS} paths"),
        ));
    }
    let mut paths = Vec::with_capacity(items.len());
    for item in items {
        let raw = item.as_str().ok_or_else(|| {
            PluginError::invalid_input(tool, "each entry of `paths` must be a string")
        })?;
        paths.push(validate_relative_path(tool, raw)?);
    }
    Ok(paths)
}

/// Read and validate the commit message.
fn required_message(tool: &str, object: &Map<String, Value>) -> Result<String, PluginError> {
    let message = required_str(tool, object, "message")?;
    if message.trim().is_empty() {
        return Err(PluginError::invalid_input(
            tool,
            "`message` must not be empty",
        ));
    }
    if message.len() > MAX_MESSAGE_BYTES {
        return Err(PluginError::invalid_input(
            tool,
            format!("`message` must be at most {MAX_MESSAGE_BYTES} bytes"),
        ));
    }
    if message.contains('\0') {
        return Err(PluginError::invalid_input(
            tool,
            "`message` must not contain NUL",
        ));
    }
    Ok(message)
}

/// Reject absolute paths, traversal, backslashes, control characters and
/// git pathspec magic.
fn validate_relative_path(tool: &str, raw: &str) -> Result<String, PluginError> {
    if raw.is_empty() || raw.trim().is_empty() {
        return Err(PluginError::invalid_input(tool, "path must not be empty"));
    }
    if raw.len() > MAX_PATH_CHARS {
        return Err(PluginError::invalid_input(
            tool,
            format!("path must be at most {MAX_PATH_CHARS} bytes"),
        ));
    }
    if raw.starts_with('/') || raw.starts_with(':') {
        return Err(PluginError::invalid_input(
            tool,
            "path must be relative and must not start with `:`",
        ));
    }
    if raw.contains('\\') || raw.contains('\0') || raw.chars().any(|c| c.is_control()) {
        return Err(PluginError::invalid_input(
            tool,
            "path contains a forbidden character",
        ));
    }
    if raw.split('/').any(|part| part.is_empty() || part == "..") {
        return Err(PluginError::invalid_input(
            tool,
            "path must not contain empty components or `..`",
        ));
    }
    Ok(raw.to_string())
}

/// Validate a branch name using git's ref-format rules approximated by a
/// conservative ASCII whitelist.
fn validate_ref_name(tool: &str, field: &str, raw: &str) -> Result<String, PluginError> {
    validate_common_ref(tool, field, raw)?;
    if !raw
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '/' | '-' | '+' | '@'))
    {
        return Err(PluginError::invalid_input(
            tool,
            format!("`{field}` contains a character not allowed in a ref name"),
        ));
    }
    if raw == "@" || raw.contains("@{") || raw.contains("..") {
        return Err(PluginError::invalid_input(
            tool,
            format!("`{field}` is not a valid ref name"),
        ));
    }
    for part in raw.split('/') {
        if part.starts_with('.') || part.ends_with(".lock") {
            return Err(PluginError::invalid_input(
                tool,
                format!("`{field}` is not a valid ref name"),
            ));
        }
    }
    if raw.ends_with('.') {
        return Err(PluginError::invalid_input(
            tool,
            format!("`{field}` is not a valid ref name"),
        ));
    }
    Ok(raw.to_string())
}

/// Validate a revision accepted by `git.show` or as a branch start point.
fn validate_rev(tool: &str, field: &str, raw: &str) -> Result<String, PluginError> {
    validate_common_ref(tool, field, raw)?;
    if !raw.chars().all(|ch| {
        ch.is_ascii_alphanumeric()
            || matches!(
                ch,
                '.' | '_' | '/' | '-' | '~' | '^' | '@' | '{' | '}' | '+'
            )
    }) {
        return Err(PluginError::invalid_input(
            tool,
            format!("`{field}` contains a character not allowed in a revision"),
        ));
    }
    if raw.contains("..") || raw.contains("@{") || raw.contains(':') || raw.starts_with('/') {
        return Err(PluginError::invalid_input(
            tool,
            format!("`{field}` is not a valid revision"),
        ));
    }
    if raw
        .split('/')
        .any(|part| part.is_empty() || part.ends_with(".lock"))
    {
        return Err(PluginError::invalid_input(
            tool,
            format!("`{field}` is not a valid revision"),
        ));
    }
    Ok(raw.to_string())
}

/// Shared checks for refs/revisions.
fn validate_common_ref(tool: &str, field: &str, raw: &str) -> Result<(), PluginError> {
    if raw.is_empty() || raw.len() > 255 {
        return Err(PluginError::invalid_input(
            tool,
            format!("`{field}` must be between 1 and 255 bytes"),
        ));
    }
    if raw.starts_with('-') {
        return Err(PluginError::invalid_input(
            tool,
            format!("`{field}` must not start with `-`"),
        ));
    }
    if raw.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err(PluginError::invalid_input(
            tool,
            format!("`{field}` must not contain whitespace or control characters"),
        ));
    }
    if raw.starts_with('/') || raw.ends_with('/') || raw.contains("//") {
        return Err(PluginError::invalid_input(
            tool,
            format!("`{field}` has an empty path component"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_tools_match_read_and_write_lists() {
        let names: BTreeSet<&str> = TOOLS.iter().map(|tool| tool.name).collect();
        let write: BTreeSet<&str> = WRITE_TOOLS.iter().copied().collect();
        let read: BTreeSet<&str> = READ_TOOLS.iter().copied().collect();
        assert!(write.is_disjoint(&read));
        assert_eq!(write.union(&read).copied().collect::<BTreeSet<_>>(), names);
    }

    #[test]
    fn plugin_toml_write_tools_match_const() {
        let raw: toml::Value = include_str!("../plugin.toml")
            .parse()
            .expect("valid plugin.toml");
        let declared: BTreeSet<&str> = raw["write_tools"]
            .as_array()
            .expect("write_tools array")
            .iter()
            .map(|value| value.as_str().expect("tool name"))
            .collect();
        assert_eq!(
            declared,
            WRITE_TOOLS.iter().copied().collect::<BTreeSet<_>>()
        );
        assert_eq!(raw["provides"]["git"].as_str(), Some("1.0.0"));
        let capabilities: BTreeSet<&str> = raw["capabilities"]
            .as_array()
            .expect("capabilities array")
            .iter()
            .map(|value| value.as_str().expect("capability"))
            .collect();
        assert_eq!(
            capabilities,
            BTreeSet::from(["fs:workspace", "log", "process"])
        );
    }
}

/// Validate a remote name.
fn validate_remote(tool: &str, raw: &str) -> Result<String, PluginError> {
    if raw.is_empty() || raw.len() > 128 {
        return Err(PluginError::invalid_input(
            tool,
            "remote name must be between 1 and 128 bytes",
        ));
    }
    if raw.starts_with('-') || raw.starts_with('.') || raw.contains("..") {
        return Err(PluginError::invalid_input(tool, "remote name is not valid"));
    }
    if !raw
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        return Err(PluginError::invalid_input(
            tool,
            "remote name contains an unsupported character",
        ));
    }
    Ok(raw.to_string())
}

/// Accept only remote clone URLs: `https`, `http`, `ssh`, `git`, or an
/// scp-like `[user@]host:path`.
fn validate_clone_url(tool: &str, raw: &str) -> Result<(), PluginError> {
    if raw.is_empty() || raw.len() > 2048 {
        return Err(PluginError::invalid_input(
            tool,
            "`url` must be between 1 and 2048 bytes",
        ));
    }
    if raw.starts_with('-') {
        return Err(PluginError::invalid_input(
            tool,
            "`url` must not start with `-`",
        ));
    }
    if raw.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err(PluginError::invalid_input(
            tool,
            "`url` must not contain whitespace or control characters",
        ));
    }
    if raw.contains("::") {
        return Err(PluginError::invalid_input(
            tool,
            "`url` must not use git remote-helper syntax",
        ));
    }
    if let Some((scheme, rest)) = raw.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        let host = rest.split('/').next().unwrap_or("");
        if !matches!(scheme.as_str(), "https" | "http" | "ssh" | "git")
            || host.is_empty()
            || host.starts_with(':')
        {
            return Err(PluginError::invalid_input(
                tool,
                "`url` must be an http(s), ssh or git URL with a host",
            ));
        }
        return Ok(());
    }
    let Some((left, right)) = raw.split_once(':') else {
        return Err(PluginError::invalid_input(
            tool,
            "`url` must be a remote URL, not a local path",
        ));
    };
    if left.is_empty() || right.is_empty() || left.contains('/') || right.starts_with(':') {
        return Err(PluginError::invalid_input(
            tool,
            "`url` must be a remote URL, not a local path",
        ));
    }
    let (user, host) = match left.split_once('@') {
        Some((user, host)) if !user.is_empty() => (Some(user), host),
        Some(_) => {
            return Err(PluginError::invalid_input(
                tool,
                "`url` has an empty user before `@`",
            ));
        }
        None => (None, left),
    };
    let host_ok = !host.is_empty()
        && !host.starts_with('-')
        && !host.starts_with('.')
        && !host.contains('@')
        && host
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'));
    let user_ok = user.is_none_or(|user| {
        !user.is_empty()
            && !user.starts_with('-')
            && user
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    });
    if !host_ok || !user_ok {
        return Err(PluginError::invalid_input(
            tool,
            "`url` must be an http(s), ssh or git URL, or a scp-like user@host:path",
        ));
    }
    Ok(())
}
