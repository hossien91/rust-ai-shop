//! The editable UI store under `<filesDir>/ui`.
//!
//! # Layout
//!
//! ```text
//! ui/
//!   current/    the files the gateway serves (index.html, app.js, ...)
//!   candidate/  agent edits waiting to be applied
//!   previous/   the files replaced by the last successful apply
//!   version     monotonic revision counter (an integer)
//!   prev_ver    revision the `previous/` directory belongs to
//!   reload      reload counter the shell polls
//! ```
//!
//! `apply` validates that the candidate carries `index.html` and `app.js`,
//! then swaps `current -> previous` and `candidate -> current` with directory
//! renames. `rollback` swaps the other way. Both bump `version` and `reload`
//! so a shell watching the store knows to reload the WebView.
//!
//! Every path an agent supplies is treated as untrusted: it must be relative,
//! must not contain `..` or a backslash, and the resolved file (after
//! following parents) must stay under the target subdirectory and not be a
//! symlink.

use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

use serde_json::{Value, json};

/// Subdirectory holding the live UI.
pub const CURRENT: &str = "current";
/// Subdirectory holding agent edits waiting to be applied.
pub const CANDIDATE: &str = "candidate";
/// Subdirectory holding the backup created by the last apply.
pub const PREVIOUS: &str = "previous";

const VERSION_FILE: &str = "version";
const PREVIOUS_VERSION_FILE: &str = "prev_ver";
const RELOAD_FILE: &str = "reload";

/// Files `apply` insists on: without them the UI cannot boot.
pub const REQUIRED_FILES: &[&str] = &["index.html", "app.js"];

/// The largest single UI file the store accepts (2 MiB is plenty for HTML,
/// CSS and the Preact bundle).
const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;

/// A refused UI store operation.
#[derive(Debug)]
pub enum UiError {
    /// The request was malformed or referenced an unsafe path.
    Invalid(String),
    /// The requested file or directory does not exist.
    NotFound(String),
    /// The operation could not be completed on disk.
    Io(String),
}

impl UiError {
    fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound(message.into())
    }

    fn io(message: impl Into<String>) -> Self {
        Self::Io(message.into())
    }
}

impl std::fmt::Display for UiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) | Self::NotFound(message) | Self::Io(message) => {
                f.write_str(message)
            }
        }
    }
}

impl std::error::Error for UiError {}

/// Handle one UI operation from the `ui` plugin (or a test): `list`, `read`,
/// `write`, `apply`, `rollback`, `status` or `reload`. `input` is a JSON
/// object with the operation's arguments.
pub fn dispatch(root: &Path, operation: &str, input: &[u8]) -> Result<Value, UiError> {
    let input: Value = if input.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        serde_json::from_slice(input).map_err(|error| {
            UiError::invalid(format!("ui `{operation}` input is not JSON: {error}"))
        })?
    };
    let input = if input.is_null() { json!({}) } else { input };
    if !input.is_object() {
        return Err(UiError::invalid(format!(
            "ui `{operation}` input must be a JSON object"
        )));
    }
    match operation {
        "list" => list(root, &input),
        "read" => read(root, &input),
        "write" => write(root, &input),
        "apply" => apply(root),
        "rollback" => rollback(root),
        "status" => Ok(status(root)),
        "reload" => {
            let reload = bump_counter(root, RELOAD_FILE)?;
            Ok(json!({ "ok": true, "reload": reload }))
        }
        other => Err(UiError::invalid(format!("unknown ui operation `{other}`"))),
    }
}

/// The shape `GET /ui/status` and `ui.status` return.
pub fn status(root: &Path) -> Value {
    let version = read_counter(root, VERSION_FILE).unwrap_or(0);
    let reload = read_counter(root, RELOAD_FILE).unwrap_or(0);
    let has_current = root.join(CURRENT).join("index.html").is_file();
    let has_previous = root.join(PREVIOUS).join("index.html").is_file();
    let has_candidate = root.join(CANDIDATE).is_dir();
    let previous_version = if has_previous {
        read_counter(root, PREVIOUS_VERSION_FILE).ok()
    } else {
        None
    };
    let files = list_dir_relative(&root.join(CURRENT)).unwrap_or_default();
    let candidate_files = list_dir_relative(&root.join(CANDIDATE)).unwrap_or_default();
    let candidate_ready = REQUIRED_FILES
        .iter()
        .all(|required| root.join(CANDIDATE).join(required).is_file());
    json!({
        "version": version,
        "previous_version": previous_version,
        "reload": reload,
        "state": if has_current { "ready" } else { "missing" },
        "has_current": has_current,
        "has_previous": has_previous,
        "has_candidate": has_candidate,
        "candidate_ready": candidate_ready,
        "files": files,
        "candidate_files": candidate_files,
    })
}

/// Increment the reload counter; the shell polls it to know when to reload.
pub fn bump_reload(root: &Path) -> Result<u64, UiError> {
    bump_counter(root, RELOAD_FILE)
}

/// Roll the previous UI back into `current`; the Android watchdog uses this
/// when a freshly applied UI never reports ready.
pub fn rollback(root: &Path) -> Result<Value, UiError> {
    let current = root.join(CURRENT);
    let candidate = root.join(CANDIDATE);
    let previous = root.join(PREVIOUS);
    if !previous.join("index.html").is_file() {
        return Err(UiError::not_found("no previous UI to restore"));
    }
    // Keep the broken current around as `candidate` so it can be inspected
    // (and fixed) instead of silently disappearing.
    remove_path(&candidate)?;
    let had_current = current.exists();
    if had_current {
        fs::rename(&current, &candidate)
            .map_err(|error| UiError::io(format!("moving current UI aside: {error}")))?;
    }
    if let Err(error) = fs::rename(&previous, &current) {
        if had_current {
            let _ = fs::rename(&candidate, &current);
        }
        return Err(UiError::io(format!("restoring previous UI: {error}")));
    }
    let _ = fs::remove_file(root.join(PREVIOUS_VERSION_FILE));
    bump_counter(root, VERSION_FILE)?;
    bump_counter(root, RELOAD_FILE)?;
    Ok(json!({ "ok": true, "status": status(root) }))
}

/// List the files of one UI directory, or all three when `dir` is absent.
fn list(root: &Path, input: &Value) -> Result<Value, UiError> {
    match input.get("dir").and_then(Value::as_str) {
        Some(dir) => {
            let dir = subdir(dir)?;
            let files = list_dir_relative(&root.join(dir))
                .map_err(|error| UiError::io(format!("listing `{dir}`: {error}")))?;
            Ok(json!({ "dir": dir, "files": files }))
        }
        None => Ok(json!({
            "current": list_dir_relative(&root.join(CURRENT)).unwrap_or_default(),
            "candidate": list_dir_relative(&root.join(CANDIDATE)).unwrap_or_default(),
            "previous": list_dir_relative(&root.join(PREVIOUS)).unwrap_or_default(),
        })),
    }
}

/// Read one text file from `current` (default), `candidate` or `previous`.
fn read(root: &Path, input: &Value) -> Result<Value, UiError> {
    let dir = input
        .get("dir")
        .and_then(Value::as_str)
        .map(subdir)
        .transpose()?
        .unwrap_or(CURRENT);
    let path = required_str(input, "path")?;
    let relative = safe_relative(path)?;
    let base = root.join(dir);
    let file = resolve_inside(&base, &relative)?;
    let bytes = fs::read(&file)
        .map_err(|error| UiError::not_found(format!("reading `{dir}/{path}`: {error}")))?;
    let content = String::from_utf8(bytes)
        .map_err(|_| UiError::invalid(format!("`{dir}/{path}` is not valid UTF-8")))?;
    Ok(json!({ "dir": dir, "path": path, "content": content }))
}

/// Write one text file into `candidate/`, seeding it from `current/` the
/// first time so an agent only has to send the files it changes.
fn write(root: &Path, input: &Value) -> Result<Value, UiError> {
    let path = required_str(input, "path")?;
    let content = input
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| UiError::invalid("ui.write needs a `content` string"))?;
    if content.len() > MAX_FILE_BYTES {
        return Err(UiError::invalid(format!(
            "ui.write refuses files over {MAX_FILE_BYTES} bytes"
        )));
    }
    let relative = safe_relative(path)?;
    let candidate = root.join(CANDIDATE);
    let current = root.join(CURRENT);
    if !candidate.exists() && current.is_dir() {
        copy_tree(&current, &candidate)?;
    }
    fs::create_dir_all(&candidate)
        .map_err(|error| UiError::io(format!("creating the candidate dir: {error}")))?;
    let file = writable_inside(&candidate, &relative)?;
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| UiError::io(format!("creating `{}`: {error}", parent.display())))?;
    }
    // Re-check after creating the parents in case a symlink appeared.
    let file = writable_inside(&candidate, &relative)?;
    fs::write(&file, content.as_bytes())
        .map_err(|error| UiError::io(format!("writing `{path}`: {error}")))?;
    Ok(json!({ "ok": true, "path": format!("{CANDIDATE}/{path}") }))
}

/// Validate the candidate and swap it into `current`, keeping the old
/// `current` as `previous`.
fn apply(root: &Path) -> Result<Value, UiError> {
    let current = root.join(CURRENT);
    let candidate = root.join(CANDIDATE);
    let previous = root.join(PREVIOUS);
    for required in REQUIRED_FILES {
        if !candidate.join(required).is_file() {
            return Err(UiError::invalid(format!(
                "candidate is missing required file `{required}`"
            )));
        }
    }
    let old_version = read_counter(root, VERSION_FILE).unwrap_or(0);
    remove_path(&previous)?;
    let had_current = current.is_dir();
    if had_current {
        fs::rename(&current, &previous)
            .map_err(|error| UiError::io(format!("moving current UI to previous: {error}")))?;
    }
    if let Err(error) = fs::rename(&candidate, &current) {
        if had_current {
            let _ = fs::rename(&previous, &current);
        }
        return Err(UiError::io(format!("installing the candidate UI: {error}")));
    }
    if had_current {
        let _ = write_counter(root, PREVIOUS_VERSION_FILE, old_version);
    } else {
        let _ = fs::remove_file(root.join(PREVIOUS_VERSION_FILE));
    }
    bump_counter(root, VERSION_FILE)?;
    bump_counter(root, RELOAD_FILE)?;
    Ok(json!({ "ok": true, "status": status(root) }))
}

fn required_str<'a>(input: &'a Value, field: &str) -> Result<&'a str, UiError> {
    input
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| UiError::invalid(format!("missing `{field}` string")))
}

fn subdir(dir: &str) -> Result<&'static str, UiError> {
    match dir {
        CURRENT => Ok(CURRENT),
        CANDIDATE => Ok(CANDIDATE),
        PREVIOUS => Ok(PREVIOUS),
        other => Err(UiError::invalid(format!(
            "unknown ui directory `{other}` (expected current, candidate or previous)"
        ))),
    }
}

/// Turn an agent-supplied path into a safe relative `PathBuf`.
fn safe_relative(path: &str) -> Result<PathBuf, UiError> {
    if path.is_empty() || path.len() > 512 {
        return Err(UiError::invalid("ui path is empty or too long"));
    }
    if path.contains('\\') || path.contains('\0') {
        return Err(UiError::invalid("ui path contains a forbidden character"));
    }
    let mut out = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => {
                return Err(UiError::invalid(
                    "ui path must be relative and must not contain `..`",
                ));
            }
        }
        if !out.as_os_str().is_empty() && out.is_absolute() {
            return Err(UiError::invalid("ui path must be relative"));
        }
    }
    if out.as_os_str().is_empty() {
        return Err(UiError::invalid("ui path has no file name"));
    }
    Ok(out)
}

/// Resolve an existing file under `base`, refusing anything that escapes it
/// (including through symlinks).
fn resolve_inside(base: &Path, relative: &Path) -> Result<PathBuf, UiError> {
    let base_canon = fs::canonicalize(base)
        .map_err(|_| UiError::not_found(format!("`{}` is not available", base.display())))?;
    let candidate = base_canon.join(relative);
    let file = fs::canonicalize(&candidate)
        .map_err(|_| UiError::not_found(format!("`{}` does not exist", relative.display())))?;
    if !file.starts_with(&base_canon) || !file.is_file() {
        return Err(UiError::not_found(format!(
            "`{}` is not a file in this UI directory",
            relative.display()
        )));
    }
    Ok(file)
}

/// Resolve a write target under `base`; parents are created by the caller,
/// and symlinks in the existing part of the path are refused.
fn writable_inside(base: &Path, relative: &Path) -> Result<PathBuf, UiError> {
    let base_canon = fs::canonicalize(base)
        .map_err(|_| UiError::io(format!("`{}` is not available", base.display())))?;
    let target = base_canon.join(relative);
    // Walk up to the nearest existing ancestor (at worst `base_canon`); that
    // ancestor must resolve inside the base and must not be a symlink, and
    // the leaf, when present, must not be one either. Any missing components
    // below it will be created as plain directories/files by the caller.
    let mut probe = target.clone();
    while probe != base_canon && !probe.exists() {
        let Some(parent) = probe.parent() else { break };
        probe = parent.to_path_buf();
    }
    if probe != base_canon {
        let canon = fs::canonicalize(&probe)
            .map_err(|error| UiError::io(format!("resolving `{}`: {error}", relative.display())))?;
        if !canon.starts_with(&base_canon) {
            return Err(UiError::invalid("ui path escapes the UI directory"));
        }
        if let Ok(meta) = fs::symlink_metadata(&probe) {
            if meta.file_type().is_symlink() {
                return Err(UiError::invalid("ui path traverses a symlink"));
            }
        }
    }
    Ok(target)
}

fn list_dir_relative(dir: &Path) -> io::Result<Vec<String>> {
    let mut files = Vec::new();
    if !dir.is_dir() {
        return Ok(files);
    }
    collect_files(dir, dir, &mut files)?;
    files.sort();
    Ok(files)
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<String>) -> io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<io::Result<_>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_files(root, &path, out)?;
        } else if meta.is_file() {
            if let Ok(relative) = path.strip_prefix(root) {
                out.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    Ok(())
}

fn copy_tree(src: &Path, dst: &Path) -> Result<(), UiError> {
    fs::create_dir_all(dst)
        .map_err(|error| UiError::io(format!("creating `{}`: {error}", dst.display())))?;
    let entries = fs::read_dir(src)
        .map_err(|error| UiError::io(format!("reading `{}`: {error}", src.display())))?;
    for entry in entries {
        let entry = entry.map_err(|error| UiError::io(error.to_string()))?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let meta = fs::symlink_metadata(&from)
            .map_err(|error| UiError::io(format!("reading `{}`: {error}", from.display())))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            copy_tree(&from, &to)?;
        } else if meta.is_file() {
            fs::copy(&from, &to)
                .map_err(|error| UiError::io(format!("copying `{}`: {error}", from.display())))?;
        }
    }
    Ok(())
}

fn remove_path(path: &Path) -> Result<(), UiError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path)
            .map_err(|error| UiError::io(format!("removing `{}`: {error}", path.display()))),
        Ok(_) => fs::remove_file(path)
            .map_err(|error| UiError::io(format!("removing `{}`: {error}", path.display()))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(UiError::io(format!(
            "inspecting `{}`: {error}",
            path.display()
        ))),
    }
}

fn read_counter(root: &Path, name: &str) -> Result<u64, UiError> {
    let text = fs::read_to_string(root.join(name))
        .map_err(|error| UiError::io(format!("reading `{name}`: {error}")))?;
    text.trim()
        .parse::<u64>()
        .map_err(|_| UiError::io(format!("`{name}` is not an integer")))
}

fn write_counter(root: &Path, name: &str, value: u64) -> Result<(), UiError> {
    fs::create_dir_all(root)
        .map_err(|error| UiError::io(format!("creating the ui dir: {error}")))?;
    let temporary = root.join(format!(".{name}.tmp"));
    fs::write(&temporary, format!("{value}\n"))
        .map_err(|error| UiError::io(format!("writing `{name}`: {error}")))?;
    fs::rename(&temporary, root.join(name))
        .map_err(|error| UiError::io(format!("committing `{name}`: {error}")))
}

fn bump_counter(root: &Path, name: &str) -> Result<u64, UiError> {
    let next = read_counter(root, name).unwrap_or(0) + 1;
    write_counter(root, name, next)?;
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_ui() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ui");
        fs::create_dir_all(root.join(CURRENT)).unwrap();
        fs::write(root.join(CURRENT).join("index.html"), "<h1>v1</h1>").unwrap();
        fs::write(root.join(CURRENT).join("app.js"), "console.log('v1')").unwrap();
        fs::write(root.join(VERSION_FILE), "1\n").unwrap();
        (temp, root)
    }

    #[test]
    fn write_seeds_candidate_from_current_and_apply_swaps() {
        let (_temp, root) = temp_ui();
        let written = dispatch(
            &root,
            "write",
            br#"{"path":"app.js","content":"console.log('v2')"}"#,
        )
        .unwrap();
        assert_eq!(written["ok"], true);
        // Seeded: index.html and the untouched vendor files came along.
        assert!(root.join(CANDIDATE).join("index.html").is_file());
        assert!(root.join(CANDIDATE).join("app.js").is_file());

        let applied = dispatch(&root, "apply", b"{}").unwrap();
        assert_eq!(applied["status"]["version"], 2);
        assert_eq!(applied["status"]["previous_version"], 1);
        assert_eq!(applied["status"]["has_previous"], true);
        assert_eq!(
            fs::read_to_string(root.join(CURRENT).join("app.js")).unwrap(),
            "console.log('v2')"
        );
        assert_eq!(
            fs::read_to_string(root.join(PREVIOUS).join("app.js")).unwrap(),
            "console.log('v1')"
        );
        assert!(!root.join(CANDIDATE).exists());
    }

    #[test]
    fn apply_requires_index_and_app() {
        let (_temp, root) = temp_ui();
        fs::create_dir_all(root.join(CANDIDATE)).unwrap();
        fs::write(root.join(CANDIDATE).join("index.html"), "x").unwrap();
        let error = dispatch(&root, "apply", b"{}").unwrap_err();
        assert!(error.to_string().contains("app.js"), "{error}");
        // The current UI was not touched.
        assert_eq!(
            fs::read_to_string(root.join(CURRENT).join("index.html")).unwrap(),
            "<h1>v1</h1>"
        );
    }

    #[test]
    fn rollback_restores_previous_and_keeps_broken_current_as_candidate() {
        let (_temp, root) = temp_ui();
        dispatch(
            &root,
            "write",
            br#"{"path":"app.js","content":"console.log('v2')"}"#,
        )
        .unwrap();
        dispatch(&root, "apply", b"{}").unwrap();
        let rolled = dispatch(&root, "rollback", b"{}").unwrap();
        assert_eq!(rolled["ok"], true);
        assert_eq!(
            fs::read_to_string(root.join(CURRENT).join("app.js")).unwrap(),
            "console.log('v1')"
        );
        assert_eq!(
            fs::read_to_string(root.join(CANDIDATE).join("app.js")).unwrap(),
            "console.log('v2')"
        );
        assert!(!root.join(PREVIOUS).exists());
    }

    #[test]
    fn paths_cannot_escape_the_directory() {
        let (_temp, root) = temp_ui();
        for path in ["../secret", "/etc/passwd", "a/../../b", "a\\b"] {
            let input = json!({ "path": path, "content": "x" }).to_string();
            assert!(
                dispatch(&root, "write", input.as_bytes()).is_err(),
                "path {path} should be refused"
            );
        }
        let input = json!({ "path": "../version" }).to_string();
        assert!(dispatch(&root, "read", input.as_bytes()).is_err());
    }

    #[test]
    fn write_and_read_round_trip_in_nested_directories() {
        let (_temp, root) = temp_ui();
        dispatch(
            &root,
            "write",
            br#"{"path":"assets/theme.json","content":"{\"color\":\"red\"}"}"#,
        )
        .unwrap();
        let read = dispatch(
            &root,
            "read",
            br#"{"dir":"candidate","path":"assets/theme.json"}"#,
        )
        .unwrap();
        assert_eq!(read["content"], "{\"color\":\"red\"}");
        let listed = dispatch(&root, "list", br#"{"dir":"candidate"}"#).unwrap();
        let files = listed["files"].as_array().unwrap();
        assert!(files.iter().any(|file| file == "assets/theme.json"));
        assert!(files.iter().any(|file| file == "index.html"));
    }

    #[test]
    fn status_reports_missing_until_current_exists() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("ui");
        let status = status(&root);
        assert_eq!(status["state"], "missing");
        assert_eq!(status["has_current"], false);
        assert_eq!(status["version"], 0);
    }
}
