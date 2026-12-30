//! # tool-fs
//!
//! WASM plugin that provides filesystem tools under the project root.
//! It provides the `fs` service (version `1.0.0`) that other plugins reach
//! through the host's service bridge, and asks for `log` and `fs:workspace`.
//! It exposes `fs.list`, `fs.read`, `fs.content`, `fs.stat`, `fs.write`,
//! `fs.edit`, `fs.search`, `fs.mkdir`, `fs.move`, `fs.copy`, `fs.delete`,
//! `fs.export`, `fs.import` and `fs.tools.list`; every call is a JSON request
//! forwarded to the host's `fs` host function through [`Context::fs_request`].
//!
//! The plugin logic is ordinary Rust, so it runs natively in unit tests with
//! a recording [`Context`]; the file I/O goes through
//! [`Context::fs_request`], never through `std::fs` directly. The Extism entry
//! points (`plugin_manifest`, `plugin_load`, `plugin_start`, `plugin_stop`,
//! `plugin_call`) live in the private `abi` module and are compiled only
//! for wasm targets; the ABI they implement is documented in
//! `plugin_sdk::wasm`.
//!
//! Build the artifact with:
//!
//! ```text
//! cd plugins/tool-fs
//! cargo build --target wasm32-wasip1 --release
//! ```
//!
//! which writes `plugins/tool-fs/target/wasm32-wasip1/release/tool_fs.wasm`
//! (the plugin's `.cargo/config.toml` keeps the target directory local; from
//! the workspace root the artifact lands in the workspace `target/`).

#![deny(missing_docs)]

use kernel::{Capability, Manifest, PluginId};
use plugin_sdk::{Context, Plugin, PluginError, Tool, unsupported};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(target_family = "wasm")]
mod abi;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

/// Tools this plugin exposes.
pub const TOOLS: &[Tool] = &[
    Tool::with_schema(
        "fs.list",
        "List the entries of a directory in the workspace.",
        r#"{"type":"object","properties":{"path":{"type":"string","description":"Directory path, relative to the workspace root. Defaults to `.`."}},"required":[]}"#,
    ),
    Tool::with_schema(
        "fs.read",
        "Read a file under the project root and return its raw bytes.",
        r#"{"type":"object","properties":{"path":{"type":"string","description":"File path, relative to the workspace root."}},"required":["path"]}"#,
    ),
    Tool::with_schema(
        "fs.content",
        "Read a file under the project root and return its metadata and base64 content as JSON.",
        r#"{"type":"object","properties":{"path":{"type":"string","description":"File path, relative to the workspace root."}},"required":["path"]}"#,
    ),
    Tool::with_schema(
        "fs.stat",
        "Return whether a path exists in the workspace, along with its kind and size.",
        r#"{"type":"object","properties":{"path":{"type":"string","description":"Path, relative to the workspace root."}},"required":["path"]}"#,
    ),
    Tool::with_schema(
        "fs.write",
        "Write bytes to a file under the project root, creating parent directories as needed.",
        r#"{"type":"object","properties":{"path":{"type":"string","description":"File path, relative to the workspace root."},"content_b64":{"type":"string","description":"File content as base64."},"content":{"type":"string","description":"Alias for `content_b64` (legacy)."}},"required":["path"],"anyOf":[{"required":["content_b64"]},{"required":["content"]}]}"#,
    ),
    Tool::with_schema(
        "fs.edit",
        "Replace an exact text snippet in a file under the project root.",
        r#"{"type":"object","properties":{"path":{"type":"string","description":"File path, relative to the workspace root."},"old_text":{"type":"string","description":"Exact text to replace."},"new_text":{"type":"string","description":"Replacement text."},"replace_all":{"type":"boolean","description":"Replace every occurrence instead of only the first. Defaults to false."}},"required":["path","old_text","new_text"]}"#,
    ),
    Tool::with_schema(
        "fs.search",
        "Search files under the project root and return matching lines as JSON.",
        r#"{"type":"object","properties":{"path":{"type":"string","description":"Directory or file to search, relative to the workspace root. Defaults to `.`."},"query":{"type":"string","description":"Text to search for."},"q":{"type":"string","description":"Alias for `query`."}},"required":[],"anyOf":[{"required":["query"]},{"required":["q"]}]}"#,
    ),
    Tool::with_schema(
        "fs.mkdir",
        "Create a directory under the project root.",
        r#"{"type":"object","properties":{"path":{"type":"string","description":"Directory path, relative to the workspace root."}},"required":["path"]}"#,
    ),
    Tool::with_schema(
        "fs.move",
        "Move or rename a path inside the workspace.",
        r#"{"type":"object","properties":{"from":{"type":"string","description":"Existing path, relative to the workspace root."},"to":{"type":"string","description":"Destination path, relative to the workspace root."}},"required":["from","to"]}"#,
    ),
    Tool::with_schema(
        "fs.copy",
        "Copy a file or directory inside the workspace.",
        r#"{"type":"object","properties":{"from":{"type":"string","description":"Existing path, relative to the workspace root."},"to":{"type":"string","description":"Destination path, relative to the workspace root."}},"required":["from","to"]}"#,
    ),
    Tool::with_schema(
        "fs.delete",
        "Delete a file or directory under the project root.",
        r#"{"type":"object","properties":{"path":{"type":"string","description":"Path, relative to the workspace root."},"recursive":{"type":"boolean","description":"Delete directories recursively. Defaults to false."}},"required":["path"]}"#,
    ),
    Tool::with_schema(
        "fs.export",
        "Export a file under the project root as a downloadable attachment.",
        r#"{"type":"object","properties":{"path":{"type":"string","description":"File path, relative to the workspace root."},"name":{"type":"string","description":"Download file name."},"mime":{"type":"string","description":"MIME type of the download."}},"required":["path"]}"#,
    ),
    Tool::with_schema(
        "fs.import",
        "Download a file from a URL into the workspace.",
        r#"{"type":"object","properties":{"url":{"type":"string","description":"HTTPS URL to download."},"path":{"type":"string","description":"Destination path, relative to the workspace root."},"name":{"type":"string","description":"Display name for the import."}},"required":["url"]}"#,
    ),
    Tool::new("fs.tools.list", "List this plugin's tools."),
];

/// The fs service plugin: dispatches every filesystem tool through the
/// host's [`Context::fs_request`].
pub struct ToolFsPlugin<C: Context> {
    context: C,
}

impl<C: Context> Plugin for ToolFsPlugin<C> {
    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        match tool {
            "fs.list" => self.list(input),
            "fs.read" => self.read(input),
            "fs.content" => self.content(input),
            "fs.stat" => self.stat(input),
            "fs.write" => self.write(input),
            "fs.edit" => self.edit(input),
            "fs.search" => self.search(input),
            "fs.mkdir" => self.mkdir(input),
            "fs.move" => self.move_path(input),
            "fs.copy" => self.copy(input),
            "fs.delete" => self.delete(input),
            "fs.export" => self.export(input),
            "fs.import" => self.import(input),
            "fs.tools.list" => self.tools_list(),
            _ => Err(unsupported(tool)),
        }
    }

    fn manifest() -> Manifest {
        Manifest {
            id: PluginId::new("tool-fs").expect("static id is valid"),
            name: "Filesystem tools".to_string(),
            version: "0.1.0".parse().expect("static version is valid"),
            provides: [(
                "fs".to_owned(),
                "1.0.0".parse().expect("static version is valid"),
            )]
            .into(),
            requires: BTreeMap::new(),
            capabilities: BTreeSet::from([
                Capability::Log,
                Capability::Fs(vec!["workspace".to_string()]),
            ]),
            signature: None,
            host_min: None,
            sidecar: None,
        }
    }
}

impl<C: Context> ToolFsPlugin<C> {
    /// Create a new instance with the given context.
    pub fn new(context: C) -> Self {
        Self { context }
    }

    /// Send one JSON request to the host's `fs` host function.
    fn fs_json(&mut self, request: Value) -> Result<Vec<u8>, PluginError> {
        let payload = serde_json::to_vec(&request).map_err(|error| PluginError::Internal {
            message: format!("encoding the fs request: {error}"),
        })?;
        self.context.fs_request(&payload)
    }

    fn list(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let object = parse_object("fs.list", input)?;
        let path = optional_str("fs.list", &object, "path")?.unwrap_or_else(|| ".".to_string());
        self.fs_json(serde_json::json!({"op": "list", "path": path}))
    }

    fn read(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let object = parse_object("fs.read", input)?;
        let path = required_str("fs.read", &object, "path")?;
        self.fs_json(serde_json::json!({"op": "read", "path": path}))
    }

    fn content(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let object = parse_object("fs.content", input)?;
        let path = required_str("fs.content", &object, "path")?;
        self.fs_json(serde_json::json!({"op": "content", "path": path}))
    }

    fn stat(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let object = parse_object("fs.stat", input)?;
        let path = required_str("fs.stat", &object, "path")?;
        self.fs_json(serde_json::json!({"op": "stat", "path": path}))
    }

    fn write(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let object = parse_object("fs.write", input)?;
        let path = required_str("fs.write", &object, "path")?;
        // `content_b64` is the current spelling; `content` is the legacy
        // alias, still accepted as base64 for old callers.
        let content_b64 = match optional_str("fs.write", &object, "content_b64")? {
            Some(value) => value,
            None => required_str("fs.write", &object, "content")?,
        };
        STANDARD.decode(&content_b64).map_err(|error| {
            PluginError::invalid_input("fs.write", format!("content is not valid base64: {error}"))
        })?;
        self.fs_json(serde_json::json!({
            "op": "write",
            "path": path,
            "content_b64": content_b64,
        }))
    }

    fn edit(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let object = parse_object("fs.edit", input)?;
        let path = required_str("fs.edit", &object, "path")?;
        let old_text = required_str("fs.edit", &object, "old_text")?;
        let new_text = required_str("fs.edit", &object, "new_text")?;
        let replace_all = optional_bool("fs.edit", &object, "replace_all")?.unwrap_or(false);
        self.fs_json(serde_json::json!({
            "op": "edit",
            "path": path,
            "old_text": old_text,
            "new_text": new_text,
            "replace_all": replace_all,
        }))
    }

    fn search(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let object = parse_object("fs.search", input)?;
        let path = optional_str("fs.search", &object, "path")?.unwrap_or_else(|| ".".to_string());
        let query = match optional_str("fs.search", &object, "query")? {
            Some(value) => value,
            None => required_str("fs.search", &object, "q")?,
        };
        self.fs_json(serde_json::json!({
            "op": "search",
            "path": path,
            "query": query,
        }))
    }

    fn mkdir(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let object = parse_object("fs.mkdir", input)?;
        let path = required_str("fs.mkdir", &object, "path")?;
        self.fs_json(serde_json::json!({"op": "mkdir", "path": path}))
    }

    fn move_path(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let object = parse_object("fs.move", input)?;
        let from = required_str("fs.move", &object, "from")?;
        let to = required_str("fs.move", &object, "to")?;
        self.fs_json(serde_json::json!({"op": "move", "from": from, "to": to}))
    }

    fn copy(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let object = parse_object("fs.copy", input)?;
        let from = required_str("fs.copy", &object, "from")?;
        let to = required_str("fs.copy", &object, "to")?;
        self.fs_json(serde_json::json!({"op": "copy", "from": from, "to": to}))
    }

    fn delete(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let object = parse_object("fs.delete", input)?;
        let path = required_str("fs.delete", &object, "path")?;
        let recursive = optional_bool("fs.delete", &object, "recursive")?.unwrap_or(false);
        self.fs_json(serde_json::json!({
            "op": "delete",
            "path": path,
            "recursive": recursive,
        }))
    }

    fn export(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let object = parse_object("fs.export", input)?;
        let path = required_str("fs.export", &object, "path")?;
        let name = optional_str("fs.export", &object, "name")?;
        let mime = optional_str("fs.export", &object, "mime")?;
        let mut request = serde_json::json!({"op": "export", "path": path});
        if let Some(name) = name {
            request["name"] = Value::String(name);
        }
        if let Some(mime) = mime {
            request["mime"] = Value::String(mime);
        }
        self.fs_json(request)
    }

    fn import(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let object = parse_object("fs.import", input)?;
        let url = required_str("fs.import", &object, "url")?;
        let path = optional_str("fs.import", &object, "path")?;
        let name = optional_str("fs.import", &object, "name")?;
        let mut request = serde_json::json!({"op": "import", "url": url});
        if let Some(path) = path {
            request["path"] = Value::String(path);
        }
        if let Some(name) = name {
            request["name"] = Value::String(name);
        }
        self.fs_json(request)
    }

    /// List this plugin's tools (`fs.tools.list`).
    ///
    /// The host's bridge discovers a plugin's tools by calling
    /// `<role>.tools.list` — `fs` here — so without this entry the plugin
    /// loads fine but contributes no tools and every `fs.*` tool is
    /// unreachable over `POST /call`.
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

/// Decode a tool input as a JSON object, naming `tool` in the error.
fn parse_object(tool: &str, input: &[u8]) -> Result<Map<String, Value>, PluginError> {
    let text = std::str::from_utf8(input).map_err(|error| {
        PluginError::invalid_input(tool, format!("expected UTF-8 JSON: {error}"))
    })?;
    let value = serde_json::from_str::<Value>(text)
        .map_err(|error| PluginError::invalid_input(tool, format!("expected JSON: {error}")))?;
    match value {
        Value::Object(object) => Ok(object),
        _ => Err(PluginError::invalid_input(tool, "expected a JSON object")),
    }
}

/// A required string field, naming `tool` in the error.
fn required_str(
    tool: &str,
    object: &Map<String, Value>,
    field: &str,
) -> Result<String, PluginError> {
    match object.get(field) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(_) => Err(PluginError::invalid_input(
            tool,
            format!("`{field}` must be a string"),
        )),
        None => Err(PluginError::invalid_input(
            tool,
            format!("missing `{field}` field"),
        )),
    }
}

/// An optional string field; `null` and absent both mean `None`.
fn optional_str(
    tool: &str,
    object: &Map<String, Value>,
    field: &str,
) -> Result<Option<String>, PluginError> {
    match object.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(PluginError::invalid_input(
            tool,
            format!("`{field}` must be a string"),
        )),
    }
}

/// An optional boolean field; `null` and absent both mean `None`.
fn optional_bool(
    tool: &str,
    object: &Map<String, Value>,
    field: &str,
) -> Result<Option<bool>, PluginError> {
    match object.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(PluginError::invalid_input(
            tool,
            format!("`{field}` must be a boolean"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plugin_sdk::{Context, LogLevel, PluginError};

    struct RecordingContext {
        requests: Vec<Value>,
        read_response: Vec<u8>,
        response: Vec<u8>,
    }

    impl RecordingContext {
        fn new() -> Self {
            Self {
                requests: Vec::new(),
                read_response: Vec::new(),
                response: br#"{"ok":true}"#.to_vec(),
            }
        }
    }

    impl Context for RecordingContext {
        fn capabilities(&self) -> &[Capability] {
            &[]
        }

        fn log(&mut self, _level: LogLevel, _message: &str) -> Result<(), PluginError> {
            Ok(())
        }

        fn kv_get(&mut self, _key: &str) -> Result<Option<Vec<u8>>, PluginError> {
            Err(PluginError::Host {
                operation: "kv_get",
                message: "not available".to_string(),
            })
        }

        fn kv_set(&mut self, _key: &str, _value: &[u8]) -> Result<(), PluginError> {
            Err(PluginError::Host {
                operation: "kv_set",
                message: "not available".to_string(),
            })
        }

        fn http(
            &mut self,
            _request: plugin_sdk::HttpRequest<'_>,
        ) -> Result<plugin_sdk::HttpResponse, PluginError> {
            Err(PluginError::Host {
                operation: "http",
                message: "not available".to_string(),
            })
        }

        fn secret(&mut self, _name: &str) -> Result<plugin_sdk::Secret, PluginError> {
            Err(PluginError::Host {
                operation: "secret",
                message: "not available".to_string(),
            })
        }

        fn spawn(
            &mut self,
            _request: plugin_sdk::SpawnRequest<'_>,
        ) -> Result<plugin_sdk::SpawnResult, PluginError> {
            Err(PluginError::Host {
                operation: "spawn",
                message: "not available".to_string(),
            })
        }

        fn fs_request(&mut self, request: &[u8]) -> Result<Vec<u8>, PluginError> {
            let value: Value = serde_json::from_slice(request).expect("fs request is JSON");
            self.requests.push(value.clone());
            if value.get("op").and_then(Value::as_str) == Some("read") {
                Ok(self.read_response.clone())
            } else {
                Ok(self.response.clone())
            }
        }
    }

    #[test]
    fn read_returns_file_bytes() {
        let mut ctx = RecordingContext::new();
        ctx.read_response = b"hello world".to_vec();
        let mut plugin = ToolFsPlugin::new(ctx);
        let output = plugin.call("fs.read", br#"{"path":"test.txt"}"#).unwrap();
        assert_eq!(output, b"hello world");
        assert_eq!(plugin.context.requests.len(), 1);
        assert_eq!(
            plugin.context.requests[0],
            serde_json::json!({"op": "read", "path": "test.txt"})
        );
    }

    #[test]
    fn list_defaults_to_the_workspace_root() {
        let mut ctx = RecordingContext::new();
        ctx.response = br#"{"path":".","entries":[]}"#.to_vec();
        let mut plugin = ToolFsPlugin::new(ctx);
        let output = plugin.call("fs.list", b"{}").unwrap();
        assert_eq!(output, br#"{"path":".","entries":[]}"#);
        assert_eq!(
            plugin.context.requests[0],
            serde_json::json!({"op": "list", "path": "."})
        );
    }

    #[test]
    fn write_normalizes_content_to_content_b64() {
        let mut ctx = RecordingContext::new();
        ctx.response = br#"{"ok":true,"path":"out.txt","size":11}"#.to_vec();
        let mut plugin = ToolFsPlugin::new(ctx);
        let output = plugin
            .call(
                "fs.write",
                br#"{"path":"out.txt","content":"aGVsbG8gd29ybGQ="}"#,
            )
            .unwrap();
        assert_eq!(output, br#"{"ok":true,"path":"out.txt","size":11}"#);
        assert_eq!(plugin.context.requests.len(), 1);
        assert_eq!(
            plugin.context.requests[0],
            serde_json::json!({
                "op": "write",
                "path": "out.txt",
                "content_b64": "aGVsbG8gd29ybGQ=",
            })
        );
    }

    #[test]
    fn write_accepts_content_b64_and_prefers_it() {
        let mut plugin = ToolFsPlugin::new(RecordingContext::new());
        plugin
            .call(
                "fs.write",
                br#"{"path":"out.txt","content_b64":"aGVsbG8=","content":"d29ybGQ="}"#,
            )
            .unwrap();
        assert_eq!(
            plugin.context.requests[0],
            serde_json::json!({
                "op": "write",
                "path": "out.txt",
                "content_b64": "aGVsbG8=",
            })
        );
    }

    #[test]
    fn every_tool_sends_the_host_request() {
        let cases: Vec<(&str, &str, Value)> = vec![
            (
                "fs.list",
                r#"{"path":"src"}"#,
                serde_json::json!({"op": "list", "path": "src"}),
            ),
            (
                "fs.content",
                r#"{"path":"a.txt"}"#,
                serde_json::json!({"op": "content", "path": "a.txt"}),
            ),
            (
                "fs.stat",
                r#"{"path":"a.txt"}"#,
                serde_json::json!({"op": "stat", "path": "a.txt"}),
            ),
            (
                "fs.edit",
                r#"{"path":"a.txt","old_text":"old","new_text":"new"}"#,
                serde_json::json!({
                    "op": "edit",
                    "path": "a.txt",
                    "old_text": "old",
                    "new_text": "new",
                    "replace_all": false,
                }),
            ),
            (
                "fs.edit",
                r#"{"path":"a.txt","old_text":"old","new_text":"new","replace_all":true}"#,
                serde_json::json!({
                    "op": "edit",
                    "path": "a.txt",
                    "old_text": "old",
                    "new_text": "new",
                    "replace_all": true,
                }),
            ),
            (
                "fs.search",
                r#"{"query":"needle"}"#,
                serde_json::json!({"op": "search", "path": ".", "query": "needle"}),
            ),
            (
                "fs.search",
                r#"{"path":"src","q":"needle"}"#,
                serde_json::json!({"op": "search", "path": "src", "query": "needle"}),
            ),
            (
                "fs.mkdir",
                r#"{"path":"newdir"}"#,
                serde_json::json!({"op": "mkdir", "path": "newdir"}),
            ),
            (
                "fs.move",
                r#"{"from":"a","to":"b"}"#,
                serde_json::json!({"op": "move", "from": "a", "to": "b"}),
            ),
            (
                "fs.copy",
                r#"{"from":"a","to":"b"}"#,
                serde_json::json!({"op": "copy", "from": "a", "to": "b"}),
            ),
            (
                "fs.delete",
                r#"{"path":"a"}"#,
                serde_json::json!({"op": "delete", "path": "a", "recursive": false}),
            ),
            (
                "fs.delete",
                r#"{"path":"a","recursive":true}"#,
                serde_json::json!({"op": "delete", "path": "a", "recursive": true}),
            ),
            (
                "fs.export",
                r#"{"path":"a"}"#,
                serde_json::json!({"op": "export", "path": "a"}),
            ),
            (
                "fs.export",
                r#"{"path":"a","name":"a.txt","mime":"text/plain"}"#,
                serde_json::json!({
                    "op": "export",
                    "path": "a",
                    "name": "a.txt",
                    "mime": "text/plain",
                }),
            ),
            (
                "fs.import",
                r#"{"url":"https://example.com/a.txt"}"#,
                serde_json::json!({"op": "import", "url": "https://example.com/a.txt"}),
            ),
            (
                "fs.import",
                r#"{"url":"https://example.com/a.txt","path":"a.txt","name":"a"}"#,
                serde_json::json!({
                    "op": "import",
                    "url": "https://example.com/a.txt",
                    "path": "a.txt",
                    "name": "a",
                }),
            ),
        ];
        for (tool, input, expected) in cases {
            let mut plugin = ToolFsPlugin::new(RecordingContext::new());
            plugin.call(tool, input.as_bytes()).unwrap();
            assert_eq!(plugin.context.requests.len(), 1, "{tool}");
            assert_eq!(plugin.context.requests[0], expected, "{tool}: {input}");
        }
    }

    #[test]
    fn unknown_tool_is_rejected() {
        let mut plugin = ToolFsPlugin::new(RecordingContext::new());
        let error = plugin.call("fs.unknown", br#"{}"#).unwrap_err();
        assert!(matches!(error, PluginError::UnsupportedTool { .. }));
        assert!(plugin.context.requests.is_empty());
    }

    #[test]
    fn malformed_inputs_are_rejected_without_host_calls() {
        let cases: &[(&str, &[u8])] = &[
            ("fs.read", b"not json"),
            ("fs.read", b"{}"),
            ("fs.read", br#"{"path":5}"#),
            ("fs.read", b""),
            ("fs.stat", b"{}"),
            ("fs.list", b"[]"),
            ("fs.write", br#"{"path":"out.txt"}"#),
            (
                "fs.write",
                br#"{"path":"out.txt","content":"%%%not-base64%%%"}"#,
            ),
            ("fs.write", br#"{"path":"out.txt","content_b64":5}"#),
            ("fs.edit", br#"{"path":"a.txt","old_text":"x"}"#),
            (
                "fs.edit",
                br#"{"path":"a.txt","old_text":"x","new_text":"y","replace_all":"yes"}"#,
            ),
            ("fs.search", br#"{"query":5}"#),
            ("fs.search", b"{}"),
            ("fs.mkdir", b"{}"),
            ("fs.move", br#"{"from":"a"}"#),
            ("fs.move", br#"{"to":"b"}"#),
            ("fs.copy", br#"{"from":"a"}"#),
            ("fs.delete", br#"{"path":"a","recursive":"yes"}"#),
            ("fs.export", br#"{"path":"a","name":7}"#),
            ("fs.export", b"{}"),
            ("fs.import", b"{}"),
            ("fs.import", br#"{"url":"https://example.com/a","name":7}"#),
        ];
        for (tool, input) in cases {
            let mut plugin = ToolFsPlugin::new(RecordingContext::new());
            let error = plugin.call(tool, input).unwrap_err();
            match error {
                PluginError::InvalidInput { tool: reported, .. } => {
                    assert_eq!(reported, *tool, "{tool}: {input:?}")
                }
                other => panic!("{tool}: expected InvalidInput, got {other:?}"),
            }
            assert!(
                plugin.context.requests.is_empty(),
                "{tool}: invalid input reached the host"
            );
        }
    }

    #[test]
    fn tools_list_returns_every_tool() {
        // The host's bridge builds its routing index from this list: an
        // entry missing here means the tool cannot be reached over /call.
        let mut plugin = ToolFsPlugin::new(RecordingContext::new());
        let output = plugin.call("fs.tools.list", b"{}").unwrap();
        let parsed: Value = serde_json::from_slice(&output).unwrap();
        let tools = parsed["tools"].as_array().unwrap();
        let expected: Vec<&str> = TOOLS.iter().map(|tool| tool.name).collect();
        let names: Vec<&str> = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, expected);
        assert!(names.contains(&"fs.tools.list"));
        assert!(names.contains(&"fs.read"));
        assert!(names.contains(&"fs.write"));
        for (entry, tool) in tools.iter().zip(TOOLS) {
            assert_eq!(entry["description"].as_str().unwrap(), tool.description);
            assert_eq!(
                entry["input_schema"].as_str(),
                tool.input_schema,
                "{}",
                tool.name
            );
        }
        assert!(plugin.context.requests.is_empty());
    }

    #[test]
    fn manifest_declares_fs_service_and_capabilities() {
        let manifest = ToolFsPlugin::<RecordingContext>::manifest();
        assert_eq!(manifest.id.as_str(), "tool-fs");
        assert_eq!(manifest.provides.len(), 1);
        assert_eq!(
            manifest
                .provides
                .get("fs")
                .map(ToString::to_string)
                .as_deref(),
            Some("1.0.0")
        );
        assert!(manifest.capabilities.contains(&Capability::Log));
        assert!(
            manifest
                .capabilities
                .contains(&Capability::Fs(vec!["workspace".to_string()]))
        );
        assert_eq!(manifest.capabilities.len(), 2);
    }

    #[test]
    fn plugin_toml_matches_the_manifest() {
        let manifest = ToolFsPlugin::<RecordingContext>::manifest();
        let toml_text = include_str!("../plugin.toml");
        let parsed: toml::Value = toml::from_str(toml_text).expect("plugin.toml parses");
        assert_eq!(parsed["id"].as_str().unwrap(), manifest.id.as_str());
        assert_eq!(
            parsed["version"].as_str().unwrap(),
            manifest.version.to_string()
        );
        let provides = parsed["provides"].as_table().unwrap();
        assert_eq!(provides["fs"].as_str().unwrap(), "1.0.0");
        let caps = parsed["capabilities"].as_array().unwrap();
        let cap_strs: Vec<&str> = caps.iter().filter_map(|v| v.as_str()).collect();
        assert!(cap_strs.contains(&"log"));
        assert!(cap_strs.contains(&"fs:workspace"));
        assert!(!cap_strs.contains(&"fs"));
        let caps_json = serde_json::to_value(caps).unwrap();
        let parsed_caps: BTreeSet<Capability> =
            serde_json::from_value(caps_json).expect("capabilities parse");
        assert_eq!(parsed_caps, manifest.capabilities);
    }

    #[test]
    fn plugin_toml_declares_write_tools_and_routes() {
        let toml_text = include_str!("../plugin.toml");
        let parsed: toml::Value = toml::from_str(toml_text).expect("plugin.toml parses");
        let tool_names: Vec<&str> = TOOLS.iter().map(|tool| tool.name).collect();

        let write_tools: Vec<&str> = parsed["write_tools"]
            .as_array()
            .expect("write_tools is an array")
            .iter()
            .map(|value| value.as_str().expect("write_tools entries are strings"))
            .collect();
        for tool in [
            "fs.write",
            "fs.edit",
            "fs.mkdir",
            "fs.move",
            "fs.copy",
            "fs.delete",
            "fs.export",
            "fs.import",
        ] {
            assert!(write_tools.contains(&tool), "write_tools misses {tool}");
            assert!(tool_names.contains(&tool), "TOOLS misses {tool}");
        }

        let routes: Vec<(&str, &str, &str)> = parsed["routes"]
            .as_array()
            .expect("routes is an array")
            .iter()
            .map(|route| {
                (
                    route["method"].as_str().expect("route method"),
                    route["path"].as_str().expect("route path"),
                    route["tool"].as_str().expect("route tool"),
                )
            })
            .collect();
        for expected in [
            ("GET", "/files", "fs.list"),
            ("GET", "/files/content", "fs.content"),
            ("GET", "/files/search", "fs.search"),
            ("PUT", "/files/content", "fs.write"),
            ("POST", "/files/upload", "fs.write"),
            ("POST", "/files/mkdir", "fs.mkdir"),
            ("POST", "/files/move", "fs.move"),
            ("POST", "/files/copy", "fs.copy"),
            ("POST", "/files/import", "fs.import"),
            ("DELETE", "/files", "fs.delete"),
            ("POST", "/files/export", "fs.export"),
        ] {
            assert!(routes.contains(&expected), "routes misses {expected:?}");
        }
        assert_eq!(routes.len(), 11);
        for (_, _, tool) in routes {
            assert!(
                tool_names.contains(&tool),
                "route tool {tool} is not in TOOLS"
            );
        }
    }
}
