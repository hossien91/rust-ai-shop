//! The native `tool-fs` plugin: free reads inside the project root and
//! approved writes only under granted `fs` roots.
//!
//! The rule is the one in `docs/ARCHITECTURE-fa.md` §11: the agent may read
//! the whole project (the kernel included), but every change needs the `fs`
//! capability and a user approval bound to a hash of the exact arguments.
//! Reading never asks for approval.
//!
//! [`plugin_sdk::Plugin::call`] has no context parameter, so the guards that
//! `Context::require_read` and `Context::require_fs` would perform are
//! repeated here on canonical paths: the read root is the project directory
//! passed to [`ToolFs::new`], and the write roots are the `fs` grant.
//!
//! Path safety: every path is resolved against the project root, then
//! canonicalized. Lexical `..` climbs and symlinks are therefore resolved by
//! the operating system before the prefix check, so a `..` escape or a
//! symlink pointing outside the root is refused. For a file that does not
//! exist yet, the parent directory is canonicalized and checked, and a
//! dangling symlink at the target is refused. A check and the following
//! operation are not one atomic step; a concurrent rename could still race
//! them, which is why writable roots should be dedicated directories.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use kernel::{Capability, Manifest, PluginId};
use plugin_sdk::{Plugin, PluginError, Tool};
use semver::Version;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Manifest id and plugin name.
pub const PLUGIN_ID: &str = "tool-fs";
/// Service this plugin provides.
pub const TOOLS_SERVICE: &str = "tools";
/// Version of the `tools` service.
pub const TOOLS_SERVICE_VERSION: &str = "1.0.0";

/// The tools this plugin exposes, each with its JSON input schema.
pub const TOOLS: &[Tool] = &[
    Tool::with_schema(
        "fs.read",
        "Read a UTF-8 text file with 1-based numbered lines.",
        r#"{
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "File, relative to the project root or absolute." },
                "offset": { "type": "integer", "minimum": 1, "description": "First line to return (1-based)." },
                "limit": { "type": "integer", "minimum": 0, "description": "Maximum number of lines." }
            },
            "required": ["path"],
            "additionalProperties": false
        }"#,
    ),
    Tool::with_schema(
        "fs.list",
        "List a directory inside the project, sorted, directories ending in `/`.",
        r#"{
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Directory, relative to the project root or absolute." },
                "depth": { "type": "integer", "minimum": 1, "description": "How many levels to descend (default 1)." }
            },
            "required": ["path"],
            "additionalProperties": false
        }"#,
    ),
    Tool::with_schema(
        "fs.search",
        "Literal (non-regex) grep under a path, printing `file:line:preview`.",
        r#"{
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Exact text to find on a line." },
                "path": { "type": "string", "description": "File or directory to search (default: project root)." },
                "include": { "type": "string", "description": "Glob filter on the file name or relative path, e.g. `*.rs`." }
            },
            "required": ["pattern"],
            "additionalProperties": false
        }"#,
    ),
    Tool::with_schema(
        "fs.write",
        "Create or replace a file. Needs the `fs` capability and user approval.",
        r#"{
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "File to write." },
                "content": { "type": "string", "description": "Complete new contents." }
            },
            "required": ["path", "content"],
            "additionalProperties": false
        }"#,
    ),
    Tool::with_schema(
        "fs.edit",
        "Replace exact text in a file. Needs `fs` and user approval.",
        r#"{
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "File to edit." },
                "old": { "type": "string", "description": "Exact text to replace; must occur exactly once unless replace_all." },
                "new": { "type": "string", "description": "Replacement text." },
                "replace_all": { "type": "boolean", "description": "Replace every occurrence (default false)." }
            },
            "required": ["path", "old", "new"],
            "additionalProperties": false
        }"#,
    ),
    Tool::with_schema(
        "fs.delete",
        "Delete a file or directory tree. Needs `fs` and user approval.",
        r#"{
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "File or directory to delete." }
            },
            "required": ["path"],
            "additionalProperties": false
        }"#,
    ),
];

/// The approval seam for destructive operations.
///
/// The plugin calls it with the tool name and the SHA-256 hex digest of the
/// canonical JSON arguments, so the human approves exactly the operation that
/// will run: a different path or different content produces a different hash.
pub trait Approver: Send + Sync {
    /// Return `true` to let the operation run.
    fn approve(&self, action: &str, arguments_hash: &str) -> bool;
}

/// The default approver: refuses every change.
#[derive(Debug, Clone, Copy, Default)]
pub struct DenyAll;

impl Approver for DenyAll {
    fn approve(&self, _action: &str, _arguments_hash: &str) -> bool {
        false
    }
}

/// The native file-tool plugin.
pub struct ToolFs {
    project_root: PathBuf,
    writable_roots: Vec<PathBuf>,
    approver: Arc<dyn Approver>,
}

impl ToolFs {
    /// Build the plugin for `project_root` with `writable_roots` as its `fs`
    /// grant. Reading is limited to `project_root`; writing additionally needs
    /// a path under one of `writable_roots`. Roots are canonicalized when they
    /// already exist.
    pub fn new(project_root: PathBuf, writable_roots: Vec<PathBuf>) -> Self {
        Self {
            project_root: canonical_root(project_root),
            writable_roots: writable_roots.into_iter().map(canonical_root).collect(),
            approver: Arc::new(DenyAll),
        }
    }

    /// Use `approver` for writes, edits and deletes instead of [`DenyAll`].
    pub fn with_approver(mut self, approver: Arc<dyn Approver>) -> Self {
        self.approver = approver;
        self
    }

    /// The canonical read root.
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// The canonical `fs` roots.
    pub fn writable_roots(&self) -> &[PathBuf] {
        &self.writable_roots
    }

    /// Capabilities this configuration declares: `fs:<roots>` only when at
    /// least one writable root was passed. The read root is never a
    /// capability.
    pub fn capabilities(&self) -> Vec<Capability> {
        if self.writable_roots.is_empty() {
            Vec::new()
        } else {
            vec![Capability::Fs(
                self.writable_roots
                    .iter()
                    .map(|root| root.display().to_string())
                    .collect(),
            )]
        }
    }

    /// The manifest for this instance.
    ///
    /// [`Plugin::manifest`] is an associated function without access to the
    /// instance, so it returns the read-only manifest; a host registering a
    /// configured plugin uses this method to include the `fs` grant.
    pub fn configured_manifest(&self) -> Manifest {
        manifest_for(&self.writable_roots)
    }

    fn candidate(&self, input: &str) -> PathBuf {
        let path = Path::new(input);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.project_root.join(path)
        }
    }

    /// The read guard: reading is free, but only inside the project root.
    fn require_read(&self, path: &Path) -> Result<(), PluginError> {
        if path.starts_with(&self.project_root) {
            Ok(())
        } else {
            Err(PluginError::PermissionDenied {
                capability: format!("read:{}", path.display()),
            })
        }
    }

    /// The write guard: `fs` must cover the canonical path.
    fn require_fs(&self, path: &Path) -> Result<(), PluginError> {
        if self
            .writable_roots
            .iter()
            .any(|root| path.starts_with(root))
        {
            Ok(())
        } else {
            Err(PluginError::PermissionDenied {
                capability: format!("fs:{}", path.display()),
            })
        }
    }

    fn resolve_read(&self, tool: &'static str, input: &str) -> Result<PathBuf, PluginError> {
        if input.is_empty() {
            return Err(PluginError::invalid_input(tool, "path is empty"));
        }
        let candidate = self.candidate(input);
        let canonical = candidate
            .canonicalize()
            .map_err(|error| io_error(tool, &candidate, error))?;
        self.require_read(&canonical)?;
        Ok(canonical)
    }

    fn resolve_write(&self, tool: &'static str, input: &str) -> Result<PathBuf, PluginError> {
        if input.is_empty() {
            return Err(PluginError::invalid_input(tool, "path is empty"));
        }
        let candidate = self.candidate(input);
        let name = candidate
            .file_name()
            .ok_or_else(|| PluginError::invalid_input(tool, "path has no file name"))?;
        let parent = candidate
            .parent()
            .ok_or_else(|| PluginError::invalid_input(tool, "path has no parent"))?
            .canonicalize()
            .map_err(|error| io_error(tool, &candidate, error))?;
        self.require_fs(&parent)?;
        let target = parent.join(name);
        if target.exists() {
            let canonical = target
                .canonicalize()
                .map_err(|error| io_error(tool, &target, error))?;
            self.require_fs(&canonical)?;
            if canonical.is_dir() {
                return Err(PluginError::invalid_input(tool, "path is a directory"));
            }
            Ok(canonical)
        } else if fs::symlink_metadata(&target).is_ok_and(|meta| meta.file_type().is_symlink()) {
            Err(PluginError::invalid_input(
                tool,
                "refusing to write through a dangling symlink",
            ))
        } else {
            Ok(target)
        }
    }

    fn resolve_delete(&self, tool: &'static str, input: &str) -> Result<PathBuf, PluginError> {
        if input.is_empty() {
            return Err(PluginError::invalid_input(tool, "path is empty"));
        }
        let candidate = self.candidate(input);
        let canonical = candidate
            .canonicalize()
            .map_err(|error| io_error(tool, &candidate, error))?;
        self.require_fs(&canonical)?;
        if self.project_root == canonical
            || self.writable_roots.iter().any(|root| root == &canonical)
        {
            return Err(PluginError::PermissionDenied {
                capability: format!("fs:{}", canonical.display()),
            });
        }
        Ok(canonical)
    }

    fn approve(&self, action: &str, arguments: &Value) -> Result<(), PluginError> {
        let hash = arguments_hash(arguments);
        if self.approver.approve(action, &hash) {
            Ok(())
        } else {
            Err(PluginError::ApprovalDenied {
                action: action.to_owned(),
            })
        }
    }

    fn read(&self, args: &ReadArgs) -> Result<Vec<u8>, PluginError> {
        let path = self.resolve_read("fs.read", &args.path)?;
        let text = fs::read_to_string(&path).map_err(|error| io_error("fs.read", &path, error))?;
        let lines: Vec<&str> = text.lines().collect();
        let offset = args.offset.unwrap_or(1);
        if offset == 0 {
            return Err(PluginError::invalid_input(
                "fs.read",
                "offset is 1-based and must be at least 1",
            ));
        }
        let start = (offset - 1).min(lines.len());
        let end = match args.limit {
            Some(limit) => start.saturating_add(limit).min(lines.len()),
            None => lines.len(),
        };
        let numbered: Vec<String> = lines[start..end]
            .iter()
            .enumerate()
            .map(|(index, line)| format!("{}: {line}", start + index + 1))
            .collect();
        Ok(numbered.join("\n").into_bytes())
    }

    fn list(&self, args: &ListArgs) -> Result<Vec<u8>, PluginError> {
        let path = self.resolve_read("fs.list", &args.path)?;
        if !path.is_dir() {
            return Err(PluginError::invalid_input(
                "fs.list",
                "path is not a directory",
            ));
        }
        let depth = args.depth.unwrap_or(1);
        if depth == 0 {
            return Err(PluginError::invalid_input(
                "fs.list",
                "depth must be at least 1",
            ));
        }
        let mut lines = Vec::new();
        self.walk_list(&path, &path, depth, &mut lines)?;
        Ok(lines.join("\n").into_bytes())
    }

    fn walk_list(
        &self,
        root: &Path,
        directory: &Path,
        depth: usize,
        lines: &mut Vec<String>,
    ) -> Result<(), PluginError> {
        let mut entries = read_directory("fs.list", directory)?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let relative = path.strip_prefix(root).unwrap_or(&path);
            let file_type = entry
                .file_type()
                .map_err(|error| io_error("fs.list", &path, error))?;
            if file_type.is_dir() {
                lines.push(format!("{}/", relative.display()));
                if depth > 1 {
                    self.walk_list(root, &path, depth - 1, lines)?;
                }
            } else {
                lines.push(relative.display().to_string());
            }
        }
        Ok(())
    }

    fn search(&self, args: &SearchArgs) -> Result<Vec<u8>, PluginError> {
        if args.pattern.is_empty() {
            return Err(PluginError::invalid_input(
                "fs.search",
                "pattern is empty; a literal empty match would list every line",
            ));
        }
        let root = match &args.path {
            Some(path) => self.resolve_read("fs.search", path)?,
            None => self.project_root.clone(),
        };
        let mut lines = Vec::new();
        self.walk_search(&root, &args.pattern, args.include.as_deref(), &mut lines)?;
        Ok(lines.join("\n").into_bytes())
    }

    fn walk_search(
        &self,
        path: &Path,
        pattern: &str,
        include: Option<&str>,
        lines: &mut Vec<String>,
    ) -> Result<(), PluginError> {
        let metadata =
            fs::symlink_metadata(path).map_err(|error| io_error("fs.search", path, error))?;
        if metadata.file_type().is_symlink() {
            return Ok(());
        }
        if metadata.is_dir() {
            for entry in read_directory("fs.search", path)? {
                self.walk_search(&entry.path(), pattern, include, lines)?;
            }
        } else if metadata.is_file() {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let relative = path.strip_prefix(&self.project_root).unwrap_or(path);
            if include.is_some_and(|glob| {
                !glob_match(glob, &name) && !glob_match(glob, &relative.to_string_lossy())
            }) {
                return Ok(());
            }
            let canonical = path
                .canonicalize()
                .map_err(|error| io_error("fs.search", path, error))?;
            if !canonical.starts_with(&self.project_root) {
                return Ok(());
            }
            let Ok(text) = fs::read_to_string(&canonical) else {
                // Binary or unreadable file: skip it, a search is best effort.
                return Ok(());
            };
            let display = canonical
                .strip_prefix(&self.project_root)
                .unwrap_or(&canonical);
            for (index, line) in text.lines().enumerate() {
                if line.contains(pattern) {
                    lines.push(format!("{}:{}:{line}", display.display(), index + 1));
                }
            }
        }
        Ok(())
    }

    fn write(&self, args: &WriteArgs, arguments: &Value) -> Result<Vec<u8>, PluginError> {
        let path = self.resolve_write("fs.write", &args.path)?;
        self.approve("fs.write", arguments)?;
        fs::write(&path, args.content.as_bytes())
            .map_err(|error| io_error("fs.write", &path, error))?;
        Ok(serde_json::json!({
            "path": path.display().to_string(),
            "bytes": args.content.len(),
        })
        .to_string()
        .into_bytes())
    }

    fn edit(&self, args: &EditArgs, arguments: &Value) -> Result<Vec<u8>, PluginError> {
        let path = self.resolve_write("fs.edit", &args.path)?;
        self.approve("fs.edit", arguments)?;
        if args.old.is_empty() {
            return Err(PluginError::invalid_input("fs.edit", "old text is empty"));
        }
        let text = fs::read_to_string(&path).map_err(|error| io_error("fs.edit", &path, error))?;
        let matches = text.matches(&args.old).count();
        if matches == 0 {
            return Err(PluginError::invalid_input(
                "fs.edit",
                "old text does not occur in the file",
            ));
        }
        if matches > 1 && !args.replace_all {
            return Err(PluginError::invalid_input(
                "fs.edit",
                format!("old text occurs {matches} times; set replace_all or pass more context"),
            ));
        }
        let updated = if args.replace_all {
            text.replace(&args.old, &args.new)
        } else {
            text.replacen(&args.old, &args.new, 1)
        };
        fs::write(&path, updated).map_err(|error| io_error("fs.edit", &path, error))?;
        Ok(serde_json::json!({
            "path": path.display().to_string(),
            "replacements": matches,
        })
        .to_string()
        .into_bytes())
    }

    fn delete(&self, args: &DeleteArgs, arguments: &Value) -> Result<Vec<u8>, PluginError> {
        let path = self.resolve_delete("fs.delete", &args.path)?;
        self.approve("fs.delete", arguments)?;
        let metadata =
            fs::symlink_metadata(&path).map_err(|error| io_error("fs.delete", &path, error))?;
        if metadata.is_dir() {
            fs::remove_dir_all(&path).map_err(|error| io_error("fs.delete", &path, error))?;
        } else {
            fs::remove_file(&path).map_err(|error| io_error("fs.delete", &path, error))?;
        }
        Ok(serde_json::json!({
            "path": path.display().to_string(),
            "deleted": true,
        })
        .to_string()
        .into_bytes())
    }
}

impl fmt::Debug for ToolFs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolFs")
            .field("project_root", &self.project_root)
            .field("writable_roots", &self.writable_roots)
            .finish_non_exhaustive()
    }
}

impl Plugin for ToolFs {
    fn manifest() -> Manifest {
        manifest_for(&[])
    }

    fn tools(&self) -> &'static [Tool] {
        TOOLS
    }

    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let arguments: Value = serde_json::from_slice(input)
            .map_err(|error| PluginError::invalid_input(tool, format!("expected JSON: {error}")))?;
        match tool {
            "fs.read" => self.read(&parse(&arguments)?),
            "fs.list" => self.list(&parse(&arguments)?),
            "fs.search" => self.search(&parse(&arguments)?),
            "fs.write" => self.write(&parse(&arguments)?, &arguments),
            "fs.edit" => self.edit(&parse(&arguments)?, &arguments),
            "fs.delete" => self.delete(&parse(&arguments)?, &arguments),
            other => Err(plugin_sdk::unsupported(other)),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    path: String,
    depth: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    pattern: String,
    path: Option<String>,
    include: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    path: String,
    content: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EditArgs {
    path: String,
    old: String,
    new: String,
    #[serde(default)]
    replace_all: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteArgs {
    path: String,
}

fn parse<T: DeserializeOwned>(arguments: &Value) -> Result<T, PluginError> {
    T::deserialize(arguments)
        .map_err(|error| PluginError::invalid_input("tool-fs", error.to_string()))
}

fn manifest_for(writable_roots: &[PathBuf]) -> Manifest {
    let mut provides = BTreeMap::new();
    provides.insert(
        TOOLS_SERVICE.to_owned(),
        Version::parse(TOOLS_SERVICE_VERSION).expect("static service version"),
    );
    let mut capabilities = BTreeSet::new();
    if !writable_roots.is_empty() {
        capabilities.insert(Capability::Fs(
            writable_roots
                .iter()
                .map(|root| root.display().to_string())
                .collect(),
        ));
    }
    Manifest {
        id: PluginId::new(PLUGIN_ID).expect("tool-fs is a valid plugin id"),
        name: "File tools".to_owned(),
        version: Version::new(0, 1, 0),
        provides,
        requires: BTreeMap::new(),
        capabilities,
        signature: None,
        host_min: None,
        sidecar: None,
    }
}

fn canonical_root(path: PathBuf) -> PathBuf {
    let absolute = std::path::absolute(&path).unwrap_or(path);
    absolute.canonicalize().unwrap_or(absolute)
}

fn read_directory(tool: &'static str, path: &Path) -> Result<Vec<fs::DirEntry>, PluginError> {
    let entries = fs::read_dir(path).map_err(|error| io_error(tool, path, error))?;
    entries
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| io_error(tool, path, error))
}

fn io_error(tool: &'static str, path: &Path, error: std::io::Error) -> PluginError {
    PluginError::Host {
        operation: tool,
        message: format!("{}: {error}", path.display()),
    }
}

/// SHA-256 of the canonical JSON form of `arguments`, as lowercase hex.
///
/// Object keys are sorted and arrays keep their order, so the same arguments
/// always hash the same regardless of how the caller serialized them. This is
/// the value the [`Approver`] sees.
pub fn arguments_hash(arguments: &Value) -> String {
    let canonical = canonical_json(arguments);
    let digest = Sha256::digest(canonical.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
            keys.sort_unstable();
            let entries: Vec<String> = keys
                .into_iter()
                .map(|key| {
                    let name = serde_json::to_string(key).expect("a string always serialises");
                    let value = map.get(key).expect("key came from the map");
                    format!("{name}:{}", canonical_json(value))
                })
                .collect();
            format!("{{{}}}", entries.join(","))
        }
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", items.join(","))
        }
        other => other.to_string(),
    }
}

/// Match a file name or relative path against a simple glob (`*` and `?`).
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || (pattern[p] != '*' && pattern[p] == text[t]))
        {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((star_p, star_t)) = star {
            p = star_p + 1;
            t = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}
