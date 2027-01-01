//! # tool-curl
//!
//! WASM plugin that provides HTTP tools through the host's [`Context::http`]
//! seam. It asks for `log`, `http:*` and `fs:workspace`, provides the `http`
//! service (version `1.0.0`), and exposes `http.request`, `http.get`,
//! `http.post`, `http.download` and `http.tools.list`. It never opens a socket
//! or spawns a process: every request goes through `host_http` on the host,
//! and the single write tool (`http.download`) saves its body through
//! [`Context::fs_request`] under the workspace root.
//!
//! The plugin logic is ordinary Rust, so it runs natively in unit tests with
//! a recording [`Context`]. The Extism entry points live in the private `abi`
//! module and are compiled only for wasm targets; the ABI they implement is
//! documented in `plugin_sdk::wasm`.
//!
//! Build the artifact with:
//!
//! ```text
//! cd plugins/tool-curl
//! cargo build --target wasm32-wasip1 --release
//! ```
//!
//! which writes `plugins/tool-curl/target/wasm32-wasip1/release/tool_curl.wasm`
//! (the plugin's `.cargo/config.toml` keeps the target directory local; from
//! the workspace root the artifact lands in the workspace `target/`).

#![deny(missing_docs)]

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use kernel::{Capability, Manifest, PluginId};
use plugin_sdk::{
    Context, HttpMethod, HttpRequest, HttpResponse, Plugin, PluginError, Tool, unsupported,
};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(target_family = "wasm")]
mod abi;

/// Tools this plugin exposes.
pub const TOOLS: &[Tool] = &[
    Tool::with_schema(
        "http.request",
        "Send an HTTP request and return status, headers and the body (UTF-8 text or base64).",
        r#"{"type":"object","properties":{"url":{"type":"string","description":"Absolute http(s) URL."},"method":{"type":"string","description":"HTTP method: GET, POST, PUT, PATCH or DELETE. Defaults to GET."},"headers":{"type":"object","description":"Request headers as a string map.","additionalProperties":{"type":"string"}},"body":{"type":"string","description":"UTF-8 request body."},"body_base64":{"type":"string","description":"Base64 request body for binary data; takes precedence over `body`."}},"required":["url"]}"#,
    ),
    Tool::with_schema(
        "http.get",
        "Send an HTTP GET request and return status, headers and the body.",
        r#"{"type":"object","properties":{"url":{"type":"string","description":"Absolute http(s) URL."},"headers":{"type":"object","description":"Request headers as a string map.","additionalProperties":{"type":"string"}}},"required":["url"]}"#,
    ),
    Tool::with_schema(
        "http.post",
        "Send an HTTP POST request and return status, headers and the body.",
        r#"{"type":"object","properties":{"url":{"type":"string","description":"Absolute http(s) URL."},"headers":{"type":"object","description":"Request headers as a string map.","additionalProperties":{"type":"string"}},"body":{"type":"string","description":"UTF-8 request body."},"body_base64":{"type":"string","description":"Base64 request body for binary data; takes precedence over `body`."}},"required":["url"]}"#,
    ),
    Tool::with_schema(
        "http.download",
        "Fetch a 2xx HTTP response body and write it to a file in the workspace.",
        r#"{"type":"object","properties":{"url":{"type":"string","description":"Absolute http(s) URL to download."},"path":{"type":"string","description":"Destination path relative to the workspace root."},"headers":{"type":"object","description":"Request headers as a string map.","additionalProperties":{"type":"string"}}},"required":["url","path"]}"#,
    ),
    Tool::new("http.tools.list", "List this plugin's tools."),
];

/// The HTTP tools plugin: dispatches every tool through [`Context::http`] and,
/// for `http.download`, [`Context::fs_request`].
pub struct ToolCurlPlugin<C: Context> {
    context: C,
}

impl<C: Context> Plugin for ToolCurlPlugin<C> {
    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        match tool {
            "http.request" => self.request(input, None),
            "http.get" => self.request(input, Some(HttpMethod::Get)),
            "http.post" => self.request(input, Some(HttpMethod::Post)),
            "http.download" => self.download(input),
            "http.tools.list" => self.tools_list(),
            _ => Err(unsupported(tool)),
        }
    }

    fn manifest() -> Manifest {
        Manifest {
            id: PluginId::new("tool-curl").expect("static id is valid"),
            name: "HTTP tools".to_string(),
            version: "0.1.0".parse().expect("static version is valid"),
            provides: [(
                "http".to_owned(),
                "1.0.0".parse().expect("static version is valid"),
            )]
            .into(),
            requires: BTreeMap::new(),
            capabilities: BTreeSet::from([
                Capability::Log,
                Capability::Http(vec!["*".to_string()]),
                Capability::Fs(vec!["workspace".to_string()]),
            ]),
            signature: None,
            host_min: None,
            sidecar: None,
        }
    }
}

impl<C: Context> ToolCurlPlugin<C> {
    /// Create a new instance with the given context.
    pub fn new(context: C) -> Self {
        Self { context }
    }

    /// Run `http.request`, `http.get` or `http.post`. `fixed_method` is set
    /// for the verb-specific tools and `None` for the generic one.
    fn request(
        &mut self,
        input: &[u8],
        fixed_method: Option<HttpMethod>,
    ) -> Result<Vec<u8>, PluginError> {
        let tool = match fixed_method {
            Some(HttpMethod::Get) => "http.get",
            Some(HttpMethod::Post) => "http.post",
            _ => "http.request",
        };
        let object = parse_object(tool, input)?;
        let url = required_str(tool, &object, "url")?;
        validate_url(tool, &url)?;
        let method = match fixed_method {
            Some(method) => method,
            None => parse_method(tool, &object)?,
        };
        let headers = parse_headers(tool, &object)?;
        let body = parse_body(tool, &object)?;
        if method == HttpMethod::Get && !body.is_empty() {
            return Err(PluginError::invalid_input(
                tool,
                "GET requests cannot carry a body; use POST, PUT or PATCH",
            ));
        }
        let header_refs: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let response = self.context.http(HttpRequest {
            method,
            url: &url,
            headers: &header_refs,
            body: &body,
        })?;
        response_json(response)
    }

    /// `http.download`: fetch a 2xx response and write its raw body as a
    /// workspace-relative file through the host's `fs` operation.
    fn download(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let tool = "http.download";
        let object = parse_object(tool, input)?;
        let url = required_str(tool, &object, "url")?;
        validate_url(tool, &url)?;
        let path = required_str(tool, &object, "path")?;
        if path.trim().is_empty() {
            return Err(PluginError::invalid_input(tool, "`path` must not be empty"));
        }
        let headers = parse_headers(tool, &object)?;
        let header_refs: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let response = self.context.http(HttpRequest {
            method: HttpMethod::Get,
            url: &url,
            headers: &header_refs,
            body: &[],
        })?;
        if !(200..300).contains(&response.status) {
            return Err(PluginError::Host {
                operation: "http",
                message: format!(
                    "download failed with HTTP status {}; nothing was written",
                    response.status
                ),
            });
        }
        let bytes = response.body.len();
        let request = serde_json::json!({
            "op": "write",
            "path": path,
            "content_b64": STANDARD.encode(&response.body),
        });
        let payload = serde_json::to_vec(&request).map_err(|error| PluginError::Internal {
            message: format!("encoding the fs request: {error}"),
        })?;
        let saved = self.context.fs_request(&payload)?;
        let saved: Value = serde_json::from_slice(&saved).map_err(|error| PluginError::Host {
            operation: "fs",
            message: format!("workspace write returned malformed JSON: {error}"),
        })?;
        let output = serde_json::json!({
            "status": response.status,
            "headers": headers_to_value(response.headers),
            "path": path,
            "bytes": bytes,
            "saved": saved,
        });
        serde_json::to_vec(&output).map_err(|error| PluginError::Internal {
            message: format!("encoding the download result: {error}"),
        })
    }

    /// List this plugin's tools (`http.tools.list`).
    ///
    /// The host's bridge discovers a plugin's tools by calling
    /// `<role>.tools.list` — `http` here.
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

/// Accept only absolute `http://` or `https://` URLs with a non-empty host.
fn validate_url(tool: &str, url: &str) -> Result<(), PluginError> {
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(PluginError::invalid_input(
            tool,
            "`url` must be an absolute http(s) URL",
        ));
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(PluginError::invalid_input(
            tool,
            "`url` must use http:// or https://",
        ));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() {
        return Err(PluginError::invalid_input(
            tool,
            "`url` must include a host",
        ));
    }
    Ok(())
}

/// Parse the optional HTTP method; the generic tool defaults to `GET`.
fn parse_method(tool: &str, object: &Map<String, Value>) -> Result<HttpMethod, PluginError> {
    let Some(raw) = optional_str(tool, object, "method")? else {
        return Ok(HttpMethod::Get);
    };
    match raw.to_ascii_uppercase().as_str() {
        "GET" => Ok(HttpMethod::Get),
        "POST" => Ok(HttpMethod::Post),
        "PUT" => Ok(HttpMethod::Put),
        "PATCH" => Ok(HttpMethod::Patch),
        "DELETE" => Ok(HttpMethod::Delete),
        other => Err(PluginError::invalid_input(
            tool,
            format!("unsupported method `{other}`; use GET, POST, PUT, PATCH or DELETE"),
        )),
    }
}

/// Decode `body_base64` (which wins) or `body` (UTF-8) into raw bytes.
fn parse_body(tool: &str, object: &Map<String, Value>) -> Result<Vec<u8>, PluginError> {
    if let Some(encoded) = optional_str(tool, object, "body_base64")? {
        return STANDARD.decode(encoded.trim()).map_err(|error| {
            PluginError::invalid_input(tool, format!("`body_base64` is not valid base64: {error}"))
        });
    }
    match optional_str(tool, object, "body")? {
        Some(text) => Ok(text.into_bytes()),
        None => Ok(Vec::new()),
    }
}

/// Parse the optional `headers` object into ordered name/value pairs.
fn parse_headers(
    tool: &str,
    object: &Map<String, Value>,
) -> Result<Vec<(String, String)>, PluginError> {
    let Some(value) = object.get("headers") else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let Some(map) = value.as_object() else {
        return Err(PluginError::invalid_input(
            tool,
            "`headers` must be an object mapping header names to strings",
        ));
    };
    let mut headers = Vec::with_capacity(map.len());
    for (name, value) in map {
        let Value::String(value) = value else {
            return Err(PluginError::invalid_input(
                tool,
                format!("header `{name}` must have a string value"),
            ));
        };
        headers.push((name.clone(), value.clone()));
    }
    Ok(headers)
}

/// Response headers as a JSON object.
fn headers_to_value(headers: Vec<(String, String)>) -> Value {
    Value::Object(
        headers
            .into_iter()
            .map(|(name, value)| (name, Value::String(value)))
            .collect(),
    )
}

/// Encode an [`HttpResponse`] as JSON: always `status` and `headers`, plus
/// either `body` (UTF-8, `body_encoding: "utf8"`) or `body_base64`
/// (`body_encoding: "base64"`).
fn response_json(response: HttpResponse) -> Result<Vec<u8>, PluginError> {
    let mut object = Map::new();
    object.insert(
        "status".to_string(),
        Value::from(u64::from(response.status)),
    );
    object.insert("headers".to_string(), headers_to_value(response.headers));
    match String::from_utf8(response.body) {
        Ok(text) => {
            object.insert("body".to_string(), Value::String(text));
            object.insert(
                "body_encoding".to_string(),
                Value::String("utf8".to_string()),
            );
        }
        Err(error) => {
            object.insert(
                "body_base64".to_string(),
                Value::String(STANDARD.encode(error.into_bytes())),
            );
            object.insert(
                "body_encoding".to_string(),
                Value::String("base64".to_string()),
            );
        }
    }
    serde_json::to_vec(&Value::Object(object)).map_err(|error| PluginError::Internal {
        message: format!("encoding the HTTP result: {error}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use plugin_sdk::{LogLevel, Secret, SpawnRequest, SpawnResult};
    use std::collections::BTreeSet;

    struct RecordedRequest {
        method: HttpMethod,
        url: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    struct RecordingContext {
        requests: Vec<RecordedRequest>,
        response: HttpResponse,
        fs_requests: Vec<Value>,
        fs_response: Vec<u8>,
    }

    impl RecordingContext {
        fn new() -> Self {
            Self {
                requests: Vec::new(),
                response: HttpResponse {
                    status: 200,
                    headers: Vec::new(),
                    body: Vec::new(),
                },
                fs_requests: Vec::new(),
                fs_response: br#"{"ok":true,"path":"out.bin","size":5}"#.to_vec(),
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

        fn http(&mut self, request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
            self.requests.push(RecordedRequest {
                method: request.method,
                url: request.url.to_string(),
                headers: request
                    .headers
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.to_string()))
                    .collect(),
                body: request.body.to_vec(),
            });
            Ok(self.response.clone())
        }

        fn secret(&mut self, _name: &str) -> Result<Secret, PluginError> {
            Err(PluginError::Host {
                operation: "secret",
                message: "not available".to_string(),
            })
        }

        fn spawn(&mut self, _request: SpawnRequest<'_>) -> Result<SpawnResult, PluginError> {
            Err(PluginError::Host {
                operation: "spawn",
                message: "not available".to_string(),
            })
        }

        fn fs_request(&mut self, request: &[u8]) -> Result<Vec<u8>, PluginError> {
            let value: Value = serde_json::from_slice(request).expect("fs request is JSON");
            self.fs_requests.push(value);
            Ok(self.fs_response.clone())
        }
    }

    #[test]
    fn tools_list_names_every_tool() {
        let mut plugin = ToolCurlPlugin::new(RecordingContext::new());
        let output = plugin.call("http.tools.list", b"").unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        let names: Vec<&str> = value["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            vec![
                "http.request",
                "http.get",
                "http.post",
                "http.download",
                "http.tools.list"
            ]
        );
    }

    #[test]
    fn manifest_declares_http_service_and_capabilities() {
        let manifest = ToolCurlPlugin::<RecordingContext>::manifest();
        assert_eq!(manifest.id.as_str(), "tool-curl");
        assert_eq!(manifest.name, "HTTP tools");
        assert_eq!(manifest.version.to_string(), "0.1.0");
        assert_eq!(
            manifest
                .provides
                .get("http")
                .map(ToString::to_string)
                .as_deref(),
            Some("1.0.0")
        );
        assert!(manifest.capabilities.contains(&Capability::Log));
        assert!(
            manifest
                .capabilities
                .contains(&Capability::Http(vec!["*".to_string()]))
        );
        assert!(
            manifest
                .capabilities
                .contains(&Capability::Fs(vec!["workspace".to_string()]))
        );
        assert!(manifest.requires.is_empty());
    }

    #[test]
    fn plugin_toml_matches_the_manifest_and_write_tools() {
        let toml_text = include_str!("../plugin.toml");
        let parsed: toml::Value = toml::from_str(toml_text).expect("plugin.toml parses");
        let manifest = ToolCurlPlugin::<RecordingContext>::manifest();
        assert_eq!(parsed["id"].as_str().unwrap(), manifest.id.as_str());
        assert_eq!(parsed["name"].as_str().unwrap(), manifest.name);
        assert_eq!(
            parsed["version"].as_str().unwrap(),
            manifest.version.to_string()
        );
        let provides = parsed["provides"].as_table().unwrap();
        assert_eq!(provides["http"].as_str().unwrap(), "1.0.0");

        let cap_strs: Vec<&str> = parsed["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect();
        assert!(cap_strs.contains(&"log"));
        assert!(cap_strs.contains(&"http:*"));
        assert!(cap_strs.contains(&"fs:workspace"));
        let caps_json = serde_json::to_value(parsed["capabilities"].clone()).unwrap();
        let parsed_caps: BTreeSet<Capability> =
            serde_json::from_value(caps_json).expect("capabilities parse");
        assert_eq!(parsed_caps, manifest.capabilities);

        let tool_names: Vec<&str> = TOOLS.iter().map(|tool| tool.name).collect();
        let write_tools: Vec<&str> = parsed["write_tools"]
            .as_array()
            .expect("write_tools is an array")
            .iter()
            .map(|value| value.as_str().expect("write_tools entries are strings"))
            .collect();
        assert!(write_tools.contains(&"http.download"));
        for tool in &write_tools {
            assert!(tool_names.contains(tool), "TOOLS misses {tool}");
        }
    }

    #[test]
    fn get_sends_headers_and_decodes_a_text_response() {
        let mut ctx = RecordingContext::new();
        ctx.response = HttpResponse {
            status: 200,
            headers: vec![("content-type".to_string(), "text/plain".to_string())],
            body: b"hello".to_vec(),
        };
        let mut plugin = ToolCurlPlugin::new(ctx);
        let output = plugin
            .call(
                "http.get",
                br#"{"url":"https://example.com/hello","headers":{"X-Token":"abc"}}"#,
            )
            .unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["status"], 200);
        assert_eq!(value["body"], "hello");
        assert_eq!(value["body_encoding"], "utf8");
        assert_eq!(value["headers"]["content-type"], "text/plain");
        assert_eq!(plugin.context.requests.len(), 1);
        let request = &plugin.context.requests[0];
        assert_eq!(request.method, HttpMethod::Get);
        assert_eq!(request.url, "https://example.com/hello");
        assert_eq!(
            request.headers,
            vec![("X-Token".to_string(), "abc".to_string())]
        );
        assert!(request.body.is_empty());
    }

    #[test]
    fn request_decodes_base64_body_and_prefers_it_over_body_text() {
        let mut ctx = RecordingContext::new();
        ctx.response = HttpResponse {
            status: 201,
            headers: Vec::new(),
            body: vec![0xff, 0x00, 0x01],
        };
        let mut plugin = ToolCurlPlugin::new(ctx);
        let output = plugin
            .call(
                "http.request",
                br#"{"url":"https://example.com/items","method":"post","headers":{"Content-Type":"application/octet-stream"},"body":"ignored","body_base64":"aGVsbG8="}"#,
            )
            .unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["status"], 201);
        assert_eq!(value["body_encoding"], "base64");
        assert_eq!(value["body_base64"], "/wAB");
        assert!(value.get("body").is_none());
        let request = &plugin.context.requests[0];
        assert_eq!(request.method, HttpMethod::Post);
        assert_eq!(request.body, b"hello");
    }

    #[test]
    fn request_defaults_to_get_and_accepts_known_methods() {
        let mut plugin = ToolCurlPlugin::new(RecordingContext::new());
        plugin
            .call("http.request", br#"{"url":"http://example.com/a"}"#)
            .unwrap();
        assert_eq!(plugin.context.requests[0].method, HttpMethod::Get);
        for (raw, expected) in [
            ("PUT", HttpMethod::Put),
            ("patch", HttpMethod::Patch),
            ("DELETE", HttpMethod::Delete),
        ] {
            let input = format!(r#"{{"url":"https://example.com/a","method":"{raw}"}}"#);
            plugin.call("http.request", input.as_bytes()).unwrap();
            assert_eq!(plugin.context.requests.last().unwrap().method, expected);
        }
    }

    #[test]
    fn post_tool_always_uses_post() {
        let mut plugin = ToolCurlPlugin::new(RecordingContext::new());
        plugin
            .call(
                "http.post",
                br#"{"url":"https://example.com/a","method":"GET","body":"hi"}"#,
            )
            .unwrap();
        let request = &plugin.context.requests[0];
        assert_eq!(request.method, HttpMethod::Post);
        assert_eq!(request.body, b"hi");
    }

    #[test]
    fn download_writes_the_response_bytes_through_the_fs_host_function() {
        let mut ctx = RecordingContext::new();
        ctx.response = HttpResponse {
            status: 200,
            headers: vec![(
                "content-type".to_string(),
                "application/octet-stream".to_string(),
            )],
            body: b"hello".to_vec(),
        };
        ctx.fs_response = br#"{"ok":true,"path":"downloads/a.txt","size":5}"#.to_vec();
        let mut plugin = ToolCurlPlugin::new(ctx);
        let output = plugin
            .call(
                "http.download",
                br#"{"url":"https://example.com/a.txt","path":"downloads/a.txt","headers":{"Authorization":"Bearer t"}}"#,
            )
            .unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["status"], 200);
        assert_eq!(value["path"], "downloads/a.txt");
        assert_eq!(value["bytes"], 5);
        assert_eq!(
            value["saved"],
            serde_json::json!({"ok":true,"path":"downloads/a.txt","size":5})
        );
        assert_eq!(plugin.context.requests.len(), 1);
        assert_eq!(plugin.context.requests[0].method, HttpMethod::Get);
        assert_eq!(plugin.context.requests[0].url, "https://example.com/a.txt");
        assert_eq!(
            plugin.context.requests[0].headers,
            vec![("Authorization".to_string(), "Bearer t".to_string())]
        );
        assert_eq!(
            plugin.context.fs_requests,
            vec![serde_json::json!({
                "op": "write",
                "path": "downloads/a.txt",
                "content_b64": "aGVsbG8=",
            })]
        );
    }

    #[test]
    fn download_refuses_non_2xx_without_writing() {
        let mut ctx = RecordingContext::new();
        ctx.response = HttpResponse {
            status: 404,
            headers: Vec::new(),
            body: b"missing".to_vec(),
        };
        let mut plugin = ToolCurlPlugin::new(ctx);
        let error = plugin
            .call(
                "http.download",
                br#"{"url":"https://example.com/a.txt","path":"a.txt"}"#,
            )
            .unwrap_err();
        match error {
            PluginError::Host { operation, message } => {
                assert_eq!(operation, "http");
                assert!(message.contains("404"), "{message}");
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert!(plugin.context.fs_requests.is_empty());
    }

    #[test]
    fn invalid_inputs_are_rejected_before_any_host_call() {
        let mut plugin = ToolCurlPlugin::new(RecordingContext::new());
        for (tool, input, needle) in [
            ("http.get", r#"{}"#, "missing `url`"),
            ("http.get", r#"{"url":"ftp://example.com/a"}"#, "http://"),
            ("http.get", r#"{"url":"https:///a"}"#, "host"),
            (
                "http.request",
                r#"{"url":"https://example.com","method":"TRACE"}"#,
                "unsupported method",
            ),
            (
                "http.request",
                r#"{"url":"https://example.com","method":"GET","body":"x"}"#,
                "GET requests cannot carry a body",
            ),
            (
                "http.post",
                r#"{"url":"https://example.com","body_base64":"%%%"}"#,
                "base64",
            ),
            (
                "http.get",
                r#"{"url":"https://example.com","headers":[]}"#,
                "headers",
            ),
            (
                "http.get",
                r#"{"url":"https://example.com","headers":{"X":1}}"#,
                "header `X`",
            ),
            (
                "http.download",
                r#"{"url":"https://example.com"}"#,
                "missing `path`",
            ),
            (
                "http.download",
                r#"{"url":"https://example.com","path":"  "}"#,
                "must not be empty",
            ),
        ] {
            let error = plugin.call(tool, input.as_bytes()).unwrap_err();
            match error {
                PluginError::InvalidInput { reason, .. } => {
                    assert!(reason.contains(needle), "{tool}: {reason}")
                }
                other => panic!("{tool}: unexpected error: {other:?}"),
            }
        }
        assert!(plugin.context.requests.is_empty());
        assert!(plugin.context.fs_requests.is_empty());
    }

    #[test]
    fn unknown_tool_is_unsupported() {
        let mut plugin = ToolCurlPlugin::new(RecordingContext::new());
        let error = plugin.call("http.nope", b"{}").unwrap_err();
        assert!(matches!(error, PluginError::UnsupportedTool { tool } if tool == "http.nope"));
    }
}
