//! Scoped workspace filesystem for `tool-fs`.
//!
//! Every path is resolved inside one workspace root (on Android
//! `filesDir/workspace`, on desktop/server the configured directory). Reads
//! are free inside that root, while mutating operations and exports require
//! an `fs:workspace` grant. The host keeps all path checks here: plugin code
//! never sees an absolute path it can steer outside the root.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use kernel::Capability;
use plugin_sdk::{HttpRequest, PluginError};
use serde_json::{Map, Value, json};

/// Largest file the workspace reads, writes or imports in one request.
pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Maximum entries returned by one directory listing.
const MAX_LIST_ENTRIES: usize = 4000;
/// Maximum matches returned by one search.
const MAX_SEARCH_RESULTS: usize = 500;
/// Maximum filesystem entries visited by one search.
const MAX_SEARCH_VISITS: usize = 8000;
/// Hosts the import operation may fetch from by default. Operators can add
/// more with `AISHOP_FS_IMPORT_HOSTS` (comma-separated) or
/// [`Workspace::set_import_hosts`].
const DEFAULT_IMPORT_HOSTS: &[&str] = &[
    "github.com",
    "raw.githubusercontent.com",
    "objects.githubusercontent.com",
    "codeload.github.com",
];

/// Destination for a file explicitly exported by the user.
///
/// Android implements this with a JNI upcall to `AndroidBridge` (MediaStore
/// Downloads or the legacy public Downloads directory); other hosts can leave
/// it unset, in which case `fs.export` reports that no sink is wired.
pub trait ExportSink: Send + Sync {
    /// Save `bytes` under `name` with `mime`; return a human-readable
    /// location on success or an error message on failure.
    fn export(&self, name: &str, mime: &str, bytes: &[u8]) -> Result<String, String>;
}

/// One workspace root plus the optional export sink and import allowlist.
pub struct Workspace {
    root: PathBuf,
    export: RwLock<Option<Arc<dyn ExportSink>>>,
    import_hosts: RwLock<Vec<String>>,
}

impl Workspace {
    /// Build a workspace rooted at `root`. The directory is created on the
    /// first operation that needs it.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            export: RwLock::new(None),
            import_hosts: RwLock::new(Vec::new()),
        }
    }

    /// The workspace root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Install the sink used by `fs.export`.
    pub fn set_export_sink(&self, sink: Arc<dyn ExportSink>) {
        if let Ok(mut slot) = self.export.write() {
            *slot = Some(sink);
        }
    }

    /// Add extra host names to the default import allowlist.
    pub fn set_import_hosts(&self, hosts: Vec<String>) {
        if let Ok(mut slot) = self.import_hosts.write() {
            *slot = hosts;
        }
    }

    /// Run one filesystem request from a plugin.
    pub fn dispatch(
        &self,
        request: &[u8],
        capabilities: &[Capability],
    ) -> Result<Vec<u8>, PluginError> {
        let value: Value = serde_json::from_slice(request)
            .map_err(|error| bad("fs", format!("expected a JSON fs request: {error}")))?;
        let Some(object) = value.as_object() else {
            return Err(bad("fs", "expected a JSON object"));
        };
        let op = object
            .get("op")
            .and_then(Value::as_str)
            .or_else(|| match object.get("mode").and_then(Value::as_str) {
                Some("read") => Some("read"),
                Some("write") => Some("write"),
                _ => None,
            })
            .ok_or_else(|| bad("fs", "missing or unknown `op`"))?;

        if (is_mutating(op) || op == "export") && !self.has_workspace_grant(capabilities) {
            return Err(PluginError::PermissionDenied {
                capability: "fs:workspace".to_string(),
            });
        }

        match op {
            "list" => self.list(object),
            "stat" => self.stat(object),
            "read" => self.read(object),
            "content" => self.content(object),
            "write" => self.write(object),
            "edit" => self.edit(object),
            "search" => self.search(object),
            "mkdir" => self.mkdir(object),
            "move" => self.move_entry(object),
            "copy" => self.copy_entry(object),
            "delete" => self.delete(object),
            "export" => self.export(object),
            "import" => self.import(object),
            other => Err(bad(other, format!("unsupported fs operation `{other}`"))),
        }
    }

    fn has_workspace_grant(&self, capabilities: &[Capability]) -> bool {
        let root = self.root.to_string_lossy();
        capabilities.iter().any(|held| match held {
            Capability::Fs(roots) => roots.iter().any(|granted| {
                granted == "*"
                    || granted == "workspace"
                    || self.root.starts_with(Path::new(granted))
                    || root.starts_with(granted.as_str())
            }),
            _ => false,
        })
    }

    fn canonical_root(&self, op: &str) -> Result<PathBuf, PluginError> {
        fs::create_dir_all(&self.root)
            .map_err(|error| io_error(op, "creating the workspace root", error))?;
        fs::canonicalize(&self.root)
            .map_err(|error| io_error(op, "resolving the workspace root", error))
    }

    fn list(&self, object: &Map<String, Value>) -> Result<Vec<u8>, PluginError> {
        let requested = optional_str(object, "path", "list")?.unwrap_or(".");
        let rel = relative_path(requested, "list")?;
        let root = self.canonical_root("list")?;
        let dir = resolve_existing_dir(&root, &rel, "list")?;
        let mut entries = Vec::new();
        let iterator =
            fs::read_dir(&dir).map_err(|error| io_error("list", "reading directory", error))?;
        for item in iterator {
            let item = item.map_err(|error| io_error("list", "reading directory entry", error))?;
            let full = item.path();
            let Ok(resolved) = fs::canonicalize(&full) else {
                continue;
            };
            if !resolved.starts_with(&root) {
                continue;
            }
            let Ok(metadata) = fs::metadata(&resolved) else {
                continue;
            };
            let name = item.file_name().to_string_lossy().to_string();
            let kind = if metadata.is_dir() { "dir" } else { "file" };
            let path = resolved
                .strip_prefix(&root)
                .map(path_string)
                .unwrap_or(name.clone());
            entries.push(json!({
                "name": name,
                "path": path,
                "kind": kind,
                "size": if metadata.is_file() { metadata.len() } else { 0 },
            }));
            if entries.len() >= MAX_LIST_ENTRIES {
                break;
            }
        }
        entries.sort_by(|left, right| {
            let left_dir = left.get("kind").and_then(Value::as_str) == Some("dir");
            let right_dir = right.get("kind").and_then(Value::as_str) == Some("dir");
            right_dir.cmp(&left_dir).then_with(|| {
                left.get("name")
                    .and_then(Value::as_str)
                    .cmp(&right.get("name").and_then(Value::as_str))
            })
        });
        Ok(json_bytes(
            json!({ "path": path_string(&rel), "entries": entries }),
        ))
    }

    fn stat(&self, object: &Map<String, Value>) -> Result<Vec<u8>, PluginError> {
        let raw = required_str(object, "path", "stat")?;
        let rel = relative_path(raw, "stat")?;
        let root = self.canonical_root("stat")?;
        if rel.as_os_str().is_empty() {
            return Ok(json_bytes(json!({
                "exists": true,
                "kind": "dir",
                "size": 0,
            })));
        }
        let (_, target) = resolve_parent_target(&root, &rel, "stat", false)?;
        match fs::symlink_metadata(&target) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Ok(json_bytes(json!({
                        "exists": false,
                        "size": 0,
                    })));
                }
                Ok(json_bytes(json!({
                    "exists": true,
                    "kind": if metadata.is_dir() { "dir" } else { "file" },
                    "size": if metadata.is_file() { metadata.len() } else { 0 },
                })))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(json_bytes(json!({
                "exists": false,
                "size": 0,
            }))),
            Err(error) => Err(io_error("stat", "reading metadata", error)),
        }
    }

    fn read(&self, object: &Map<String, Value>) -> Result<Vec<u8>, PluginError> {
        let raw = required_str(object, "path", "read")?;
        let bytes = self.read_file(raw, "read")?;
        Ok(bytes)
    }

    fn content(&self, object: &Map<String, Value>) -> Result<Vec<u8>, PluginError> {
        let raw = required_str(object, "path", "content")?;
        let rel = relative_path(raw, "content")?;
        let bytes = self.read_file(raw, "content")?;
        let is_text = bytes.len() as u64 <= MAX_FILE_BYTES
            && std::str::from_utf8(&bytes).is_ok()
            && !bytes.contains(&0);
        Ok(json_bytes(json!({
            "path": path_string(&rel),
            "size": bytes.len(),
            "content_b64": STANDARD.encode(&bytes),
            "is_text": is_text,
        })))
    }

    fn read_file(&self, raw: &str, op: &str) -> Result<Vec<u8>, PluginError> {
        let rel = relative_path(raw, op)?;
        let root = self.canonical_root(op)?;
        if rel.as_os_str().is_empty() {
            return Err(bad(op, "path must name a file"));
        }
        let (_, target) = resolve_parent_target(&root, &rel, op, false)?;
        let metadata = fs::symlink_metadata(&target)
            .map_err(|error| io_error(op, "reading metadata", error))?;
        if metadata.file_type().is_symlink() {
            return Err(bad(op, "refusing to follow a symlink"));
        }
        if !metadata.is_file() {
            return Err(bad(op, "path is not a regular file"));
        }
        if metadata.len() > MAX_FILE_BYTES {
            return Err(bad(
                op,
                format!("file is larger than {MAX_FILE_BYTES} bytes"),
            ));
        }
        fs::read(&target).map_err(|error| io_error(op, "reading file", error))
    }

    fn write(&self, object: &Map<String, Value>) -> Result<Vec<u8>, PluginError> {
        let raw = required_str(object, "path", "write")?;
        let encoded = object
            .get("content_b64")
            .and_then(Value::as_str)
            .or_else(|| object.get("content").and_then(Value::as_str))
            .ok_or_else(|| bad("write", "missing or non-string `content_b64`"))?;
        let bytes = STANDARD.decode(encoded).map_err(|error| {
            bad(
                "write",
                format!("`content_b64` is not valid base64: {error}"),
            )
        })?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(bad(
                "write",
                format!("file is larger than {MAX_FILE_BYTES} bytes"),
            ));
        }
        let rel = relative_path(raw, "write")?;
        let root = self.canonical_root("write")?;
        let (_, target) = resolve_parent_target(&root, &rel, "write", true)?;
        reject_symlink_target(&target, "write")?;
        write_atomic(&target, &bytes, "write")?;
        Ok(json_bytes(json!({
            "ok": true,
            "path": path_string(&rel),
            "size": bytes.len(),
        })))
    }

    fn edit(&self, object: &Map<String, Value>) -> Result<Vec<u8>, PluginError> {
        let raw = required_str(object, "path", "edit")?;
        let old = required_str(object, "old_text", "edit")?;
        let new = required_str(object, "new_text", "edit")?;
        let replace_all = optional_bool(object, "replace_all", "edit")?.unwrap_or(false);
        if old.is_empty() {
            return Err(bad("edit", "`old_text` must not be empty"));
        }
        let rel = relative_path(raw, "edit")?;
        let root = self.canonical_root("edit")?;
        let (_, target) = resolve_parent_target(&root, &rel, "edit", false)?;
        let metadata = fs::symlink_metadata(&target)
            .map_err(|error| io_error("edit", "reading metadata", error))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(bad("edit", "path is not a regular file"));
        }
        if metadata.len() > MAX_FILE_BYTES {
            return Err(bad(
                "edit",
                format!("file is larger than {MAX_FILE_BYTES} bytes"),
            ));
        }
        let text = fs::read_to_string(&target)
            .map_err(|error| io_error("edit", "reading UTF-8 file", error))?;
        let (updated, replacements) = if replace_all {
            let count = text.matches(old).count();
            (text.replace(old, new), count)
        } else {
            match text.find(old) {
                Some(index) => {
                    let mut updated = String::with_capacity(text.len() + new.len());
                    updated.push_str(&text[..index]);
                    updated.push_str(new);
                    updated.push_str(&text[index + old.len()..]);
                    (updated, 1)
                }
                None => (text, 0),
            }
        };
        if replacements == 0 {
            return Err(bad("edit", "`old_text` was not found in the file"));
        }
        if updated.len() as u64 > MAX_FILE_BYTES {
            return Err(bad(
                "edit",
                format!("file is larger than {MAX_FILE_BYTES} bytes"),
            ));
        }
        write_atomic(&target, updated.as_bytes(), "edit")?;
        Ok(json_bytes(json!({
            "ok": true,
            "path": path_string(&rel),
            "size": updated.len(),
            "replacements": replacements,
        })))
    }

    fn search(&self, object: &Map<String, Value>) -> Result<Vec<u8>, PluginError> {
        let requested = optional_str(object, "path", "search")?.unwrap_or(".");
        let query = object
            .get("query")
            .and_then(Value::as_str)
            .or_else(|| object.get("q").and_then(Value::as_str))
            .ok_or_else(|| bad("search", "missing or non-string `query`"))?;
        if query.is_empty() {
            return Err(bad("search", "`query` must not be empty"));
        }
        let max_results = object
            .get("max_results")
            .and_then(Value::as_u64)
            .map(|value| (value as usize).clamp(1, MAX_SEARCH_RESULTS))
            .unwrap_or(MAX_SEARCH_RESULTS);
        let rel = relative_path(requested, "search")?;
        let root = self.canonical_root("search")?;
        let candidate = root.join(&rel);
        let base = fs::canonicalize(&candidate)
            .map_err(|error| io_error("search", "resolving path", error))?;
        if !base.starts_with(&root) {
            return Err(permission());
        }
        if !base.is_dir() && !base.is_file() {
            return Err(bad("search", "path is neither a file nor a directory"));
        }
        let mut files = Vec::new();
        let mut visits = 0usize;
        if base.is_file() {
            files.push(base);
        } else {
            collect_files(&base, &mut files, &mut visits);
        }
        let needle = query.to_lowercase();
        let mut matches = Vec::new();
        'files: for file in files {
            if matches.len() >= max_results {
                break;
            }
            let Ok(metadata) = fs::metadata(&file) else {
                continue;
            };
            if metadata.len() > MAX_FILE_BYTES {
                continue;
            }
            let Ok(bytes) = fs::read(&file) else {
                continue;
            };
            let Ok(text) = std::str::from_utf8(&bytes) else {
                continue;
            };
            let relative = file
                .strip_prefix(&root)
                .map(path_string)
                .unwrap_or_else(|_| path_string(&file));
            for (index, line) in text.lines().enumerate() {
                let haystack = line.to_lowercase();
                let Some(offset) = haystack.find(&needle) else {
                    continue;
                };
                let column = haystack[..offset].chars().count() + 1;
                let preview: String = line.chars().take(240).collect();
                matches.push(json!({
                    "path": relative,
                    "line": index + 1,
                    "column": column,
                    "preview": preview,
                }));
                if matches.len() >= max_results {
                    break 'files;
                }
            }
        }
        Ok(json_bytes(json!({ "matches": matches })))
    }

    fn mkdir(&self, object: &Map<String, Value>) -> Result<Vec<u8>, PluginError> {
        let raw = required_str(object, "path", "mkdir")?;
        let rel = relative_path(raw, "mkdir")?;
        if rel.as_os_str().is_empty() {
            return Err(bad("mkdir", "path must name a directory"));
        }
        let root = self.canonical_root("mkdir")?;
        ensure_dirs(&root, &rel, "mkdir")?;
        Ok(json_bytes(json!({ "ok": true, "path": path_string(&rel) })))
    }

    fn move_entry(&self, object: &Map<String, Value>) -> Result<Vec<u8>, PluginError> {
        let from_raw = required_str(object, "from", "move")?;
        let to_raw = required_str(object, "to", "move")?;
        let from_rel = relative_path(from_raw, "move")?;
        let to_rel = relative_path(to_raw, "move")?;
        let root = self.canonical_root("move")?;
        let (_, source) = resolve_parent_target(&root, &from_rel, "move", false)?;
        let source_metadata = fs::symlink_metadata(&source)
            .map_err(|error| io_error("move", "reading source metadata", error))?;
        if source_metadata.file_type().is_symlink() {
            return Err(bad("move", "refusing to move a symlink"));
        }
        let (_, destination) = resolve_parent_target(&root, &to_rel, "move", true)?;
        if source == destination {
            return Err(bad("move", "source and destination are the same path"));
        }
        reject_symlink_target(&destination, "move")?;
        if source_metadata.is_dir() {
            let source_canon = fs::canonicalize(&source)
                .map_err(|error| io_error("move", "resolving source", error))?;
            if destination.starts_with(&source_canon) {
                return Err(bad("move", "cannot move a directory into itself"));
            }
        }
        if let Ok(metadata) = fs::symlink_metadata(&destination) {
            if source_metadata.is_dir() || metadata.is_dir() {
                return Err(bad("move", "destination already exists"));
            }
        }
        fs::rename(&source, &destination)
            .map_err(|error| io_error("move", "moving entry", error))?;
        Ok(json_bytes(
            json!({ "ok": true, "path": path_string(&to_rel) }),
        ))
    }

    fn copy_entry(&self, object: &Map<String, Value>) -> Result<Vec<u8>, PluginError> {
        let from_raw = required_str(object, "from", "copy")?;
        let to_raw = required_str(object, "to", "copy")?;
        let from_rel = relative_path(from_raw, "copy")?;
        let to_rel = relative_path(to_raw, "copy")?;
        let root = self.canonical_root("copy")?;
        let (_, source) = resolve_parent_target(&root, &from_rel, "copy", false)?;
        let source_metadata = fs::symlink_metadata(&source)
            .map_err(|error| io_error("copy", "reading source metadata", error))?;
        if source_metadata.file_type().is_symlink() {
            return Err(bad("copy", "refusing to copy a symlink"));
        }
        let (_, destination) = resolve_parent_target(&root, &to_rel, "copy", true)?;
        if source == destination {
            return Err(bad("copy", "source and destination are the same path"));
        }
        reject_symlink_target(&destination, "copy")?;
        if source_metadata.is_dir() {
            let source_canon = fs::canonicalize(&source)
                .map_err(|error| io_error("copy", "resolving source", error))?;
            if destination.starts_with(&source_canon) {
                return Err(bad("copy", "cannot copy a directory into itself"));
            }
            copy_recursive(&root, &source, &destination, "copy")?;
        } else {
            if let Ok(metadata) = fs::symlink_metadata(&destination) {
                if metadata.is_dir() {
                    return Err(bad("copy", "destination is a directory"));
                }
            }
            if source_metadata.len() > MAX_FILE_BYTES {
                return Err(bad(
                    "copy",
                    format!("file is larger than {MAX_FILE_BYTES} bytes"),
                ));
            }
            let bytes =
                fs::read(&source).map_err(|error| io_error("copy", "reading source", error))?;
            write_atomic(&destination, &bytes, "copy")?;
        }
        Ok(json_bytes(
            json!({ "ok": true, "path": path_string(&to_rel) }),
        ))
    }

    fn delete(&self, object: &Map<String, Value>) -> Result<Vec<u8>, PluginError> {
        let raw = required_str(object, "path", "delete")?;
        let recursive = optional_bool(object, "recursive", "delete")?.unwrap_or(false);
        let rel = relative_path(raw, "delete")?;
        if rel.as_os_str().is_empty() {
            return Err(bad("delete", "refusing to delete the workspace root"));
        }
        let root = self.canonical_root("delete")?;
        let (_, target) = resolve_parent_target(&root, &rel, "delete", false)?;
        let metadata = fs::symlink_metadata(&target)
            .map_err(|error| io_error("delete", "reading metadata", error))?;
        if metadata.file_type().is_symlink() || metadata.is_file() {
            fs::remove_file(&target).map_err(|error| io_error("delete", "removing file", error))?;
        } else if metadata.is_dir() {
            if !recursive {
                return Err(bad("delete", "directory requires `recursive: true`"));
            }
            let canonical = fs::canonicalize(&target)
                .map_err(|error| io_error("delete", "resolving directory", error))?;
            if !canonical.starts_with(&root) || canonical == root {
                return Err(PluginError::PermissionDenied {
                    capability: "fs:workspace".to_string(),
                });
            }
            fs::remove_dir_all(&canonical)
                .map_err(|error| io_error("delete", "removing directory", error))?;
        } else {
            return Err(bad("delete", "unsupported entry type"));
        }
        Ok(json_bytes(json!({ "ok": true, "path": path_string(&rel) })))
    }

    fn export(&self, object: &Map<String, Value>) -> Result<Vec<u8>, PluginError> {
        let raw = required_str(object, "path", "export")?;
        let bytes = self.read_file(raw, "export")?;
        let fallback = Path::new(raw)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("file.bin");
        let requested_name = optional_str(object, "name", "export")?.unwrap_or(fallback);
        let name = sanitize_name(requested_name, "file.bin");
        let mime = optional_str(object, "mime", "export")?
            .filter(|value| !value.is_empty() && !value.contains(['\r', '\n']))
            .unwrap_or("application/octet-stream");
        let sink = self
            .export
            .read()
            .ok()
            .and_then(|slot| slot.clone())
            .ok_or_else(|| PluginError::Host {
                operation: "fs",
                message: "export failed: no export sink is wired into this host".to_string(),
            })?;
        let location = sink
            .export(&name, mime, &bytes)
            .map_err(|error| PluginError::Host {
                operation: "fs",
                message: format!("export failed: {error}"),
            })?;
        Ok(json_bytes(json!({
            "ok": true,
            "name": name,
            "mime": mime,
            "size": bytes.len(),
            "location": location,
        })))
    }

    fn import(&self, object: &Map<String, Value>) -> Result<Vec<u8>, PluginError> {
        let url = required_str(object, "url", "import")?;
        if !url.starts_with("https://") {
            return Err(bad("import", "`url` must use https://"));
        }
        let Some(host) = url_host(url) else {
            return Err(bad("import", "`url` has no host"));
        };
        if !self.import_allowed(&host) {
            return Err(PluginError::PermissionDenied {
                capability: format!("http:{host}"),
            });
        }
        let target_raw = if let Some(path) = optional_str(object, "path", "import")? {
            path.to_string()
        } else if let Some(name) = optional_str(object, "name", "import")? {
            sanitize_name(name, "download.bin")
        } else {
            let derived = url
                .split('#')
                .next()
                .and_then(|value| value.split('?').next())
                .and_then(|value| value.rsplit('/').next())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| bad("import", "cannot derive a file name from `url`"))?;
            sanitize_name(derived, "download.bin")
        };
        let rel = relative_path(&target_raw, "import")?;
        if rel.as_os_str().is_empty() {
            return Err(bad("import", "path must name a file"));
        }
        let request = HttpRequest::get(url);
        let response = crate::tls_http::fetch(&request, Duration::from_secs(30))
            .map_err(|error| bad("import", format!("fetch failed: {error}")))?;
        if !(200..300).contains(&response.status) {
            return Err(bad(
                "import",
                format!("server answered with HTTP {}", response.status),
            ));
        }
        if response.body.len() as u64 > MAX_FILE_BYTES {
            return Err(bad(
                "import",
                format!("file is larger than {MAX_FILE_BYTES} bytes"),
            ));
        }
        let root = self.canonical_root("import")?;
        let (_, target) = resolve_parent_target(&root, &rel, "import", true)?;
        reject_symlink_target(&target, "import")?;
        write_atomic(&target, &response.body, "import")?;
        Ok(json_bytes(json!({
            "ok": true,
            "path": path_string(&rel),
            "size": response.body.len(),
        })))
    }

    fn import_allowed(&self, host: &str) -> bool {
        let host = host.to_ascii_lowercase();
        if DEFAULT_IMPORT_HOSTS.iter().any(|allowed| *allowed == host) {
            return true;
        }
        if let Ok(extra) = self.import_hosts.read() {
            if extra
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(&host))
            {
                return true;
            }
        }
        if let Ok(env) = std::env::var("AISHOP_FS_IMPORT_HOSTS") {
            return env
                .split(',')
                .map(|item| item.trim().to_ascii_lowercase())
                .any(|allowed| !allowed.is_empty() && allowed == host);
        }
        false
    }
}

fn is_mutating(op: &str) -> bool {
    matches!(
        op,
        "write" | "edit" | "mkdir" | "move" | "copy" | "delete" | "import"
    )
}

fn bad(op: &str, reason: impl Into<String>) -> PluginError {
    PluginError::invalid_input(format!("fs.{op}"), reason)
}

fn io_error(op: &str, action: &str, error: io::Error) -> PluginError {
    PluginError::Host {
        operation: "fs",
        message: format!("{op}: {action}: {error}"),
    }
}

fn permission() -> PluginError {
    PluginError::PermissionDenied {
        capability: "fs:workspace".to_string(),
    }
}

fn required_str<'a>(
    object: &'a Map<String, Value>,
    key: &str,
    op: &str,
) -> Result<&'a str, PluginError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| bad(op, format!("missing or non-string `{key}`")))
}

fn optional_str<'a>(
    object: &'a Map<String, Value>,
    key: &str,
    op: &str,
) -> Result<Option<&'a str>, PluginError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.as_str())),
        Some(_) => Err(bad(op, format!("`{key}` must be a string"))),
    }
}

fn optional_bool(
    object: &Map<String, Value>,
    key: &str,
    op: &str,
) -> Result<Option<bool>, PluginError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(bad(op, format!("`{key}` must be a boolean"))),
    }
}

fn relative_path(raw: &str, op: &str) -> Result<PathBuf, PluginError> {
    if raw.contains('\0') || raw.contains('\\') {
        return Err(bad(op, "path contains a forbidden character"));
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err(bad(op, "path must be relative to the workspace root"));
    }
    let mut relative = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => relative.push(part),
            Component::CurDir => {}
            _ => return Err(bad(op, "path escapes the workspace root")),
        }
    }
    Ok(relative)
}

fn path_string(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn resolve_existing_dir(root: &Path, rel: &Path, op: &str) -> Result<PathBuf, PluginError> {
    let candidate = root.join(rel);
    let canonical =
        fs::canonicalize(&candidate).map_err(|error| io_error(op, "resolving path", error))?;
    if !canonical.starts_with(root) {
        return Err(permission());
    }
    if !canonical.is_dir() {
        return Err(bad(op, "path is not a directory"));
    }
    Ok(canonical)
}

fn ensure_dirs(root: &Path, rel: &Path, op: &str) -> Result<PathBuf, PluginError> {
    let mut current = root.to_path_buf();
    for component in rel.components() {
        let Component::Normal(part) = component else {
            return Err(bad(op, "path escapes the workspace root"));
        };
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Err(bad(op, "refusing to traverse a symlink"));
                }
                if !metadata.is_dir() {
                    return Err(bad(
                        op,
                        format!("`{}` is not a directory", path_string(rel)),
                    ));
                }
                let canonical = fs::canonicalize(&current)
                    .map_err(|error| io_error(op, "resolving directory", error))?;
                if !canonical.starts_with(root) {
                    return Err(permission());
                }
                current = canonical;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&current)
                    .map_err(|error| io_error(op, "creating directory", error))?;
                current = fs::canonicalize(&current)
                    .map_err(|error| io_error(op, "resolving directory", error))?;
                if !current.starts_with(root) {
                    return Err(permission());
                }
            }
            Err(error) => return Err(io_error(op, "reading directory metadata", error)),
        }
    }
    Ok(current)
}

/// Resolve a non-empty relative path to `(root, literal target)` by checking
/// its parent directory. When `create_parents` is true, missing parent
/// components are created one at a time with symlink checks in between.
fn resolve_parent_target(
    root: &Path,
    rel: &Path,
    op: &str,
    create_parents: bool,
) -> Result<(PathBuf, PathBuf), PluginError> {
    let Some(name) = rel.file_name().and_then(|name| name.to_str()) else {
        return Err(bad(op, "path must name an entry inside the workspace"));
    };
    let parent_rel = rel.parent().unwrap_or_else(|| Path::new(""));
    let parent = if create_parents {
        ensure_dirs(root, parent_rel, op)?
    } else {
        resolve_existing_dir(root, parent_rel, op)?
    };
    Ok((root.to_path_buf(), parent.join(name)))
}

fn reject_symlink_target(target: &Path, op: &str) -> Result<(), PluginError> {
    match fs::symlink_metadata(target) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(bad(op, "refusing to write through a symlink"))
        }
        Ok(metadata) if metadata.is_dir() => Err(bad(op, "path is a directory")),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(op, "reading target metadata", error)),
    }
}

fn write_atomic(target: &Path, bytes: &[u8], op: &str) -> Result<(), PluginError> {
    let parent = target
        .parent()
        .ok_or_else(|| bad(op, "target has no parent directory"))?;
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temporary = parent.join(format!(".{name}.tmp-{}-{stamp}", std::process::id()));
    if let Err(error) = fs::write(&temporary, bytes) {
        let _ = fs::remove_file(&temporary);
        return Err(io_error(op, "writing temporary file", error));
    }
    if let Err(error) = fs::rename(&temporary, target) {
        let _ = fs::remove_file(&temporary);
        return Err(io_error(op, "replacing target file", error));
    }
    Ok(())
}

fn copy_recursive(
    root: &Path,
    source: &Path,
    destination: &Path,
    op: &str,
) -> Result<(), PluginError> {
    let metadata = fs::symlink_metadata(source)
        .map_err(|error| io_error(op, "reading source metadata", error))?;
    if metadata.file_type().is_symlink() {
        return Err(bad(op, "refusing to copy a symlink"));
    }
    if metadata.is_dir() {
        fs::create_dir_all(destination)
            .map_err(|error| io_error(op, "creating destination directory", error))?;
        let canonical = fs::canonicalize(destination)
            .map_err(|error| io_error(op, "resolving destination directory", error))?;
        if !canonical.starts_with(root) {
            return Err(permission());
        }
        let entries = fs::read_dir(source)
            .map_err(|error| io_error(op, "reading source directory", error))?;
        for entry in entries {
            let entry = entry.map_err(|error| io_error(op, "reading source entry", error))?;
            let name = entry.file_name();
            copy_recursive(root, &entry.path(), &canonical.join(name), op)?;
        }
        Ok(())
    } else if metadata.is_file() {
        if metadata.len() > MAX_FILE_BYTES {
            return Err(bad(
                op,
                format!("file is larger than {MAX_FILE_BYTES} bytes"),
            ));
        }
        let bytes = fs::read(source).map_err(|error| io_error(op, "reading source file", error))?;
        write_atomic(destination, &bytes, op)
    } else {
        Err(bad(op, "unsupported source entry type"))
    }
}

fn collect_files(dir: &Path, files: &mut Vec<PathBuf>, visits: &mut usize) {
    if *visits >= MAX_SEARCH_VISITS {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    paths.sort();
    for path in paths {
        if *visits >= MAX_SEARCH_VISITS {
            return;
        }
        *visits += 1;
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            collect_files(&path, files, visits);
        } else if metadata.is_file() {
            files.push(path);
        }
    }
}

fn sanitize_name(input: &str, fallback: &str) -> String {
    let leaf = input.rsplit(['/', '\\']).next().unwrap_or(input);
    let cleaned: String = leaf
        .chars()
        .filter(|ch| !ch.is_control() && !matches!(ch, '/' | '\\'))
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return fallback.to_string();
    }
    cleaned.chars().take(120).collect()
}

pub(crate) fn url_host(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() {
        return None;
    }
    let host_port = authority.rsplit('@').next()?;
    let host = host_port.split(':').next()?;
    if host.is_empty() || host.chars().any(char::is_whitespace) {
        return None;
    }
    Some(host.to_ascii_lowercase())
}

fn json_bytes(value: Value) -> Vec<u8> {
    serde_json::to_vec(&value).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RecordingSink;

    impl ExportSink for RecordingSink {
        fn export(&self, name: &str, mime: &str, bytes: &[u8]) -> Result<String, String> {
            Ok(format!(
                "Download/rustaishop/{name} ({mime}, {})",
                bytes.len()
            ))
        }
    }

    fn request(workspace: &Workspace, body: Value, grant: bool) -> Result<Vec<u8>, PluginError> {
        let capabilities = if grant {
            vec![Capability::Fs(vec!["workspace".to_string()])]
        } else {
            vec![]
        };
        workspace.dispatch(&body.to_string().into_bytes(), &capabilities)
    }

    #[test]
    fn file_operations_stay_inside_the_workspace() {
        let base = tempfile::tempdir().unwrap();
        let workspace = Workspace::new(base.path().join("workspace"));
        let written = request(
            &workspace,
            json!({
                "op": "write",
                "path": "notes/todo.txt",
                "content_b64": STANDARD.encode(b"hello world"),
            }),
            true,
        )
        .unwrap();
        let written: Value = serde_json::from_slice(&written).unwrap();
        assert_eq!(written["size"], 11);

        let read = request(
            &workspace,
            json!({"op": "read", "path": "notes/todo.txt"}),
            false,
        )
        .unwrap();
        assert_eq!(read, b"hello world");

        let listed = request(&workspace, json!({"op": "list", "path": "."}), false).unwrap();
        let listed: Value = serde_json::from_slice(&listed).unwrap();
        assert_eq!(listed["entries"][0]["name"], "notes");

        let edited = request(
            &workspace,
            json!({
                "op": "edit",
                "path": "notes/todo.txt",
                "old_text": "world",
                "new_text": "workspace",
            }),
            true,
        )
        .unwrap();
        let edited: Value = serde_json::from_slice(&edited).unwrap();
        assert_eq!(edited["replacements"], 1);

        let content = request(
            &workspace,
            json!({"op": "content", "path": "notes/todo.txt"}),
            false,
        )
        .unwrap();
        let content: Value = serde_json::from_slice(&content).unwrap();
        assert_eq!(content["is_text"], true);

        request(&workspace, json!({"op": "mkdir", "path": "archive"}), true).unwrap();
        request(
            &workspace,
            json!({"op": "copy", "from": "notes/todo.txt", "to": "archive/todo.txt"}),
            true,
        )
        .unwrap();
        request(
            &workspace,
            json!({"op": "move", "from": "archive/todo.txt", "to": "archive/done.txt"}),
            true,
        )
        .unwrap();
        let search = request(
            &workspace,
            json!({"op": "search", "path": "archive", "query": "workspace"}),
            false,
        )
        .unwrap();
        let search: Value = serde_json::from_slice(&search).unwrap();
        assert_eq!(search["matches"][0]["path"], "archive/done.txt");
        request(
            &workspace,
            json!({"op": "delete", "path": "notes", "recursive": true}),
            true,
        )
        .unwrap();
        assert!(!base.path().join("workspace/notes").exists());
    }

    #[test]
    fn traversal_and_missing_grant_are_rejected() {
        let base = tempfile::tempdir().unwrap();
        let workspace = Workspace::new(base.path().join("workspace"));
        let error = request(
            &workspace,
            json!({"op": "read", "path": "../secret"}),
            false,
        )
        .unwrap_err();
        assert!(matches!(error, PluginError::InvalidInput { .. }));
        let error = request(
            &workspace,
            json!({
                "op": "write",
                "path": "file.txt",
                "content_b64": STANDARD.encode(b"x"),
            }),
            false,
        )
        .unwrap_err();
        assert!(error.is_permission_denied());
        let error = request(&workspace, json!({"op": "delete", "path": "."}), true).unwrap_err();
        assert!(matches!(error, PluginError::InvalidInput { .. }));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_is_rejected() {
        use std::os::unix::fs::symlink;

        let base = tempfile::tempdir().unwrap();
        let workspace = Workspace::new(base.path().join("workspace"));
        fs::create_dir_all(base.path().join("workspace")).unwrap();
        let outside = base.path().join("outside");
        fs::write(&outside, b"secret").unwrap();
        symlink(&outside, base.path().join("workspace/link")).unwrap();
        let error = request(&workspace, json!({"op": "read", "path": "link"}), false).unwrap_err();
        assert!(matches!(error, PluginError::InvalidInput { .. }));
        let listed = request(&workspace, json!({"op": "list", "path": "."}), false).unwrap();
        let listed: Value = serde_json::from_slice(&listed).unwrap();
        assert_eq!(listed["entries"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn export_requires_a_sink_and_returns_a_location() {
        let base = tempfile::tempdir().unwrap();
        let workspace = Workspace::new(base.path().join("workspace"));
        request(
            &workspace,
            json!({
                "op": "write",
                "path": "report.txt",
                "content_b64": STANDARD.encode(b"report"),
            }),
            true,
        )
        .unwrap();
        let error = request(
            &workspace,
            json!({"op": "export", "path": "report.txt"}),
            true,
        )
        .unwrap_err();
        assert!(matches!(error, PluginError::Host { .. }));
        workspace.set_export_sink(Arc::new(RecordingSink));
        let exported = request(
            &workspace,
            json!({"op": "export", "path": "report.txt", "name": "../report.txt", "mime": "text/plain"}),
            true,
        )
        .unwrap();
        let exported: Value = serde_json::from_slice(&exported).unwrap();
        assert_eq!(exported["name"], "report.txt");
        assert_eq!(exported["mime"], "text/plain");
        assert!(
            exported["location"]
                .as_str()
                .unwrap()
                .starts_with("Download/rustaishop/")
        );
    }

    #[test]
    fn import_rejects_non_https_and_unlisted_hosts() {
        let base = tempfile::tempdir().unwrap();
        let workspace = Workspace::new(base.path().join("workspace"));
        let error = request(
            &workspace,
            json!({"op": "import", "url": "http://github.com/file.bin"}),
            true,
        )
        .unwrap_err();
        assert!(matches!(error, PluginError::InvalidInput { .. }));
        let error = request(
            &workspace,
            json!({"op": "import", "url": "https://attacker.example/file.bin"}),
            true,
        )
        .unwrap_err();
        assert!(matches!(error, PluginError::PermissionDenied { .. }));
    }
}
