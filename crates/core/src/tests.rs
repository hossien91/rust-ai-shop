use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

use crate::host::{CoreHost, HostError, HostResult};
use crate::{AbiResponse, Core, CoreConfig, UI_CSP};

type HttpReply = (u16, Vec<(String, String)>, Vec<u8>);

#[derive(Debug, Default)]
struct FakeState {
    tools: Vec<Value>,
    write_tools: Vec<String>,
    routes: Vec<Value>,
    calls: Vec<(Option<String>, String, Vec<u8>)>,
    outputs: HashMap<String, Vec<u8>>,
    /// Per-plugin tool outputs, consulted before `outputs` so one suite can
    /// give `zenproxy` and `model-openai` different `proxy.models` catalogs.
    plugin_outputs: HashMap<(String, String), Vec<u8>>,
    /// Override for the host's `providers` reply; `None` keeps the old empty
    /// selection/roles shape the legacy tests rely on.
    providers: Option<Value>,
    call_error: Option<String>,
    data_files: HashMap<String, Vec<u8>>,
    ui_files: HashMap<String, Vec<u8>>,
    ui_status: Value,
    ui_reloads: u64,
    http_reply: Option<(u16, Vec<u8>)>,
    http_queue: VecDeque<HttpReply>,
    http_urls: Vec<String>,
    admin_error: Option<String>,
    selected_providers: HashMap<String, String>,
    now_ms: u64,
}

struct FakeHost {
    state: Arc<Mutex<FakeState>>,
}

impl CoreHost for FakeHost {
    fn http(&self, request: &[u8]) -> HostResult<Vec<u8>> {
        let value: Value = serde_json::from_slice(request)
            .map_err(|error| HostError::InvalidInput(error.to_string()))?;
        let url = value.get("url").and_then(Value::as_str).unwrap_or_default();
        if !url.starts_with("https://") {
            return Err(HostError::InvalidInput("url must use https".to_string()));
        }
        let (status, headers, body) = {
            let mut state = self.state.lock().unwrap();
            state.http_urls.push(url.to_string());
            if let Some(reply) = state.http_queue.pop_front() {
                reply
            } else {
                let Some((status, body)) = state.http_reply.clone() else {
                    return Err(HostError::Error("no http reply configured".to_string()));
                };
                (
                    status,
                    vec![("content-type".to_string(), "application/json".to_string())],
                    body,
                )
            }
        };
        let headers: Vec<[String; 2]> = headers
            .into_iter()
            .map(|(name, value)| [name, value])
            .collect();
        let reply = json!({
            "status": status,
            "headers": headers,
            "body_b64": STANDARD.encode(body),
        });
        Ok(serde_json::to_vec(&reply).unwrap())
    }

    fn fs(&self, request: &[u8]) -> HostResult<Vec<u8>> {
        let value: Value = serde_json::from_slice(request)
            .map_err(|error| HostError::InvalidInput(error.to_string()))?;
        let op = value.get("op").and_then(Value::as_str).unwrap_or_default();
        let path = value
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mut state = self.state.lock().unwrap();
        match op {
            "read" => state
                .data_files
                .get(path)
                .cloned()
                .ok_or_else(|| HostError::Error(format!("{path} not found"))),
            "write" => {
                let encoded = value
                    .get("content_b64")
                    .and_then(Value::as_str)
                    .ok_or_else(|| HostError::InvalidInput("missing content_b64".to_string()))?;
                let bytes = STANDARD
                    .decode(encoded)
                    .map_err(|error| HostError::InvalidInput(error.to_string()))?;
                state.data_files.insert(path.to_string(), bytes);
                Ok(b"{}".to_vec())
            }
            _ => Err(HostError::InvalidInput(format!("unsupported fs op {op}"))),
        }
    }

    fn clock(&self, _request: &[u8]) -> HostResult<Vec<u8>> {
        let now_ms = self.state.lock().unwrap().now_ms;
        Ok(serde_json::to_vec(&json!({
            "now_ms": now_ms,
            "monotonic_ms": now_ms,
        }))
        .unwrap())
    }

    fn ui(&self, request: &[u8]) -> HostResult<Vec<u8>> {
        let value: Value = serde_json::from_slice(request)
            .map_err(|error| HostError::InvalidInput(error.to_string()))?;
        let op = value.get("op").and_then(Value::as_str).unwrap_or_default();
        let mut state = self.state.lock().unwrap();
        match op {
            "status" => Ok(serde_json::to_vec(&state.ui_status).unwrap()),
            "reload" => {
                state.ui_reloads += 1;
                Ok(serde_json::to_vec(&json!({ "ok": true, "reload": state.ui_reloads })).unwrap())
            }
            "read" => {
                let path = value
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if path.is_empty() || path.starts_with('/') || path.contains("..") {
                    return Err(HostError::InvalidInput("invalid ui path".to_string()));
                }
                state
                    .ui_files
                    .get(path)
                    .cloned()
                    .ok_or_else(|| HostError::Error(format!("{path} not found")))
            }
            _ => Err(HostError::InvalidInput(format!("unsupported ui op {op}"))),
        }
    }

    fn plugin(&self, request: &[u8]) -> HostResult<Vec<u8>> {
        let value: Value = serde_json::from_slice(request)
            .map_err(|error| HostError::InvalidInput(error.to_string()))?;
        let op = value.get("op").and_then(Value::as_str).unwrap_or_default();
        let mut state = self.state.lock().unwrap();
        let reply = match op {
            "tools" => json!({ "tools": state.tools }),
            "is_write" => {
                let tool = value
                    .get("tool")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                json!({ "write": state.write_tools.iter().any(|name| name == tool) })
            }
            "routes" => json!({ "routes": state.routes }),
            "call" | "call_from" => {
                let tool = value
                    .get("tool")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let plugin = value
                    .get("plugin")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let input = value
                    .get("input_b64")
                    .and_then(Value::as_str)
                    .map(|encoded| STANDARD.decode(encoded).unwrap_or_default())
                    .unwrap_or_default();
                state.calls.push((plugin.clone(), tool.clone(), input));
                if let Some(error) = &state.call_error {
                    return Err(HostError::Error(error.clone()));
                }
                let output = plugin
                    .as_ref()
                    .and_then(|plugin| {
                        state
                            .plugin_outputs
                            .get(&(plugin.clone(), tool.clone()))
                            .cloned()
                    })
                    .or_else(|| state.outputs.get(&tool).cloned())
                    .ok_or_else(|| HostError::Error(format!("unknown tool `{tool}`")))?;
                json!({ "output_b64": STANDARD.encode(output) })
            }
            "providers" => state
                .providers
                .clone()
                .unwrap_or_else(|| json!({ "selection": {}, "roles": {} })),
            "select_provider" => {
                let role = value
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let plugin = value
                    .get("plugin")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                state.selected_providers.insert(role, plugin);
                json!({ "selection": { "model": "zenproxy" }, "roles": {} })
            }
            "plugins" => json!({ "plugins": [{ "id": "demo" }] }),
            "install" => {
                if let Some(error) = &state.admin_error {
                    return Err(HostError::Error(error.clone()));
                }
                json!({ "installed": value.get("request").cloned().unwrap_or(Value::Null) })
            }
            "uninstall" => {
                if let Some(error) = &state.admin_error {
                    return Err(HostError::Error(error.clone()));
                }
                json!({ "removed": value.get("id").cloned().unwrap_or(Value::Null) })
            }
            "enable" | "disable" => {
                if let Some(error) = &state.admin_error {
                    return Err(HostError::Error(error.clone()));
                }
                json!({
                    "id": value.get("id").cloned().unwrap_or(Value::Null),
                    "enabled": op == "enable",
                })
            }
            "reload" => {
                if let Some(error) = &state.admin_error {
                    return Err(HostError::Error(error.clone()));
                }
                json!({ "reloaded": true })
            }
            _ => return Err(HostError::InvalidInput(format!("unsupported op {op}"))),
        };
        Ok(serde_json::to_vec(&reply).unwrap())
    }

    fn core_control(&self, request: &[u8]) -> HostResult<Vec<u8>> {
        let value: Value = serde_json::from_slice(request)
            .map_err(|error| HostError::InvalidInput(error.to_string()))?;
        let op = value.get("op").and_then(Value::as_str).unwrap_or_default();
        match op {
            "set_catalog_url" => {
                let url = value
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if !url.starts_with("https://") {
                    return Err(HostError::InvalidInput(
                        "catalog url must use https://".to_string(),
                    ));
                }
                Ok(serde_json::to_vec(&json!({ "ok": true, "catalog_url": url })).unwrap())
            }
            other => Err(HostError::InvalidInput(format!(
                "unsupported core control op {other}"
            ))),
        }
    }

    fn log(&self, _level: i32, _message: &str) {}
}

fn setup() -> (Core, Arc<Mutex<FakeState>>) {
    let state = Arc::new(Mutex::new(FakeState::default()));
    let core = Core::new(
        CoreConfig {
            token: "secret".to_string(),
            catalog_url: "https://example.test/catalog-v2.json".to_string(),
            ..CoreConfig::default()
        },
        Box::new(FakeHost {
            state: Arc::clone(&state),
        }),
    );
    (core, state)
}

fn auth() -> Vec<(String, String)> {
    vec![("authorization".to_string(), "Bearer secret".to_string())]
}

fn call(core: &Core, method: &str, path: &str, body: &[u8]) -> (u16, Value) {
    let response = core.handle(method, path, &auth(), body);
    let value = serde_json::from_slice(&response.body)
        .unwrap_or_else(|error| panic!("body is not JSON ({error}): {:?}", response.body));
    (response.status, value)
}

/// Run a gated route the way the UI does: the first call only mints an
/// approval token; the same request resent with that token runs once.
fn call_approved(core: &Core, method: &str, path: &str, body: &[u8]) -> (u16, Value) {
    let (status, first) = call(core, method, path, body);
    if first.get("requires_approval").and_then(Value::as_bool) != Some(true) {
        return (status, first);
    }
    let approval = first["approval"]
        .as_str()
        .expect("an approval token")
        .to_string();
    let mut request: Value = if body.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        serde_json::from_slice(body).unwrap_or_else(|_| json!({}))
    };
    if let Some(object) = request.as_object_mut() {
        object.insert("approval".to_string(), json!(approval));
    } else {
        request = json!({ "approval": approval });
    }
    let body = serde_json::to_vec(&request).expect("encode approval request");
    call(core, method, path, &body)
}

fn body_json(response: &AbiResponse) -> Value {
    serde_json::from_slice(&response.body).unwrap()
}

fn header<'a>(response: &'a AbiResponse, name: &str) -> Option<&'a str> {
    response
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

#[test]
fn live_and_health_are_public() {
    let (core, state) = setup();
    let response = core.handle("GET", "/live", &[], b"");
    assert_eq!(response.status, 200);
    assert_eq!(body_json(&response), json!({ "status": "ok" }));

    state
        .lock()
        .unwrap()
        .outputs
        .insert("proxy.health".to_string(), br#"{"ok":true}"#.to_vec());
    let response = core.handle("GET", "/health", &[], b"");
    assert_eq!(response.status, 200);
    assert_eq!(body_json(&response), json!({ "ok": true }));

    state.lock().unwrap().outputs.insert(
        "proxy.health".to_string(),
        br#"{"ok":false,"reason":"down"}"#.to_vec(),
    );
    let response = core.handle("GET", "/health", &[], b"");
    assert_eq!(response.status, 503);
    assert_eq!(body_json(&response)["reason"], "down");

    state.lock().unwrap().outputs.remove("proxy.health");
    let response = core.handle("GET", "/health", &[], b"");
    assert_eq!(response.status, 200);
    assert_eq!(body_json(&response), json!({ "status": "ok" }));
}

#[test]
fn api_routes_require_the_bearer_token() {
    let (core, _state) = setup();
    let response = core.handle("GET", "/tools", &[], b"");
    assert_eq!(response.status, 401);
    assert_eq!(body_json(&response), json!({ "error": "unauthorized" }));

    let wrong = vec![("authorization".to_string(), "Bearer nope".to_string())];
    assert_eq!(core.handle("GET", "/tools", &wrong, b"").status, 401);

    let mixed_case = vec![("AUTHORIZATION".to_string(), "Bearer secret".to_string())];
    assert_eq!(core.handle("GET", "/tools", &mixed_case, b"").status, 200);

    // A core without a token stays open.
    let (open, state) = setup();
    let open = Core::new(
        CoreConfig {
            token: String::new(),
            ..open.config().clone()
        },
        Box::new(FakeHost { state }),
    );
    assert_eq!(open.handle("GET", "/tools", &[], b"").status, 200);
}

#[test]
fn tools_marks_write_tools() {
    let (core, state) = setup();
    {
        let mut state = state.lock().unwrap();
        state.tools = vec![
            json!({ "name": "shop.products.list", "description": "list" }),
            json!({ "name": "shop.products.create", "description": "create" }),
        ];
        state.write_tools = vec!["shop.products.create".to_string()];
    }
    let (status, value) = call(&core, "GET", "/tools", b"");
    assert_eq!(status, 200);
    let tools = value["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    assert!(tools[0].get("writes").is_none());
    assert_eq!(tools[1]["writes"], json!(true));
}

#[test]
fn access_mode_persists_through_host_fs() {
    let (core, state) = setup();
    let (status, value) = call(&core, "GET", "/access", b"");
    assert_eq!(status, 200);
    assert_eq!(value, json!({ "result": { "mode": "ask" } }));
    assert_eq!(core.access_mode(), crate::approvals::AccessMode::Ask);

    let (status, value) = call(&core, "PUT", "/access", br#"{"mode":"full"}"#);
    assert_eq!(status, 200);
    assert_eq!(value, json!({ "result": { "mode": "full" } }));
    let saved = state.lock().unwrap().data_files.get("access.json").cloned();
    let saved: Value = serde_json::from_slice(&saved.unwrap()).unwrap();
    assert_eq!(saved, json!({ "mode": "full" }));

    // A new core reads the persisted mode back.
    let reloaded = Core::new(
        CoreConfig {
            token: "secret".to_string(),
            catalog_url: "https://example.test/catalog-v2.json".to_string(),
            ..CoreConfig::default()
        },
        Box::new(FakeHost {
            state: Arc::clone(&state),
        }),
    );
    assert_eq!(reloaded.access_mode(), crate::approvals::AccessMode::Full);

    let (status, value) = call(&core, "PUT", "/access", br#"{"mode":"bogus"}"#);
    assert_eq!(status, 400);
    assert!(
        value["error"]
            .as_str()
            .unwrap()
            .starts_with("invalid `mode`: ")
    );

    let (status, value) = call(&core, "PUT", "/access", br#"{}"#);
    assert_eq!(status, 400);
    assert_eq!(value, json!({ "error": "missing `mode`" }));
}

#[test]
fn write_call_gate_in_ask_full_and_readonly() {
    let (core, state) = setup();
    {
        let mut state = state.lock().unwrap();
        state.write_tools.push("demo.write".to_string());
        state
            .outputs
            .insert("demo.write".to_string(), br#"{"ok":true}"#.to_vec());
        state
            .outputs
            .insert("demo.read".to_string(), br#"{"value":7}"#.to_vec());
    }

    // ask: the first call mints a token and runs nothing.
    let request = br#"{"tool":"demo.write","input":{"x":1}}"#;
    let (status, value) = call(&core, "POST", "/call", request);
    assert_eq!(status, 200);
    assert_eq!(value["requires_approval"], json!(true));
    assert_eq!(value["tool"], json!("demo.write"));
    assert_eq!(value["input"], json!({ "x": 1 }));
    assert_eq!(value["expires_in"], json!(600));
    let token = value["approval"].as_str().unwrap().to_string();
    assert!(state.lock().unwrap().calls.is_empty());

    // A token bound to different input is refused.
    let wrong = json!({
        "tool": "demo.write",
        "input": { "x": 2 },
        "approval": token,
    });
    let (status, value) = call(
        &core,
        "POST",
        "/call",
        serde_json::to_vec(&wrong).unwrap().as_slice(),
    );
    assert_eq!(status, 403);
    assert_eq!(
        value,
        json!({ "error": "approval token does not match this call" })
    );

    // A fresh token confirms and runs exactly once.
    let (_, value) = call(&core, "POST", "/call", request);
    let token = value["approval"].as_str().unwrap().to_string();
    let confirmed = json!({
        "tool": "demo.write",
        "input": { "x": 1 },
        "approval": token,
    });
    let (status, value) = call(
        &core,
        "POST",
        "/call",
        serde_json::to_vec(&confirmed).unwrap().as_slice(),
    );
    assert_eq!(status, 200);
    assert_eq!(value, json!({ "result": { "ok": true } }));
    assert_eq!(state.lock().unwrap().calls.len(), 1);
    let recorded = state.lock().unwrap().calls[0].clone();
    assert_eq!(recorded.0, None);
    assert_eq!(recorded.1, "demo.write");
    assert_eq!(recorded.2, br#"{"x":1}"#.to_vec());

    // Replaying the consumed token is refused.
    let (status, value) = call(
        &core,
        "POST",
        "/call",
        serde_json::to_vec(&confirmed).unwrap().as_slice(),
    );
    assert_eq!(status, 403);
    assert_eq!(
        value,
        json!({ "error": "approval token is unknown; request approval again" })
    );

    // A non-string approval is a bad request.
    let bad = json!({ "tool": "demo.write", "input": { "x": 1 }, "approval": 5 });
    let (status, value) = call(
        &core,
        "POST",
        "/call",
        serde_json::to_vec(&bad).unwrap().as_slice(),
    );
    assert_eq!(status, 400);
    assert_eq!(
        value,
        json!({ "error": "`approval` must be a string token" })
    );

    // full: writes run without a token.
    assert_eq!(call(&core, "PUT", "/access", br#"{"mode":"full"}"#).0, 200);
    let (status, value) = call(&core, "POST", "/call", request);
    assert_eq!(status, 200);
    assert_eq!(value, json!({ "result": { "ok": true } }));
    assert_eq!(state.lock().unwrap().calls.len(), 2);

    // readonly: writes are refused, reads keep working.
    assert_eq!(
        call(&core, "PUT", "/access", br#"{"mode":"readonly"}"#).0,
        200
    );
    let (status, value) = call(&core, "POST", "/call", request);
    assert_eq!(status, 403);
    assert_eq!(
        value,
        json!({ "error": "read-only mode: `demo.write` was not run" })
    );
    assert_eq!(state.lock().unwrap().calls.len(), 2);

    let (status, value) = call(&core, "POST", "/call", br#"{"tool":"demo.read"}"#);
    assert_eq!(status, 200);
    assert_eq!(value, json!({ "result": { "value": 7 } }));

    // `plugin` selects call_from.
    let (status, _) = call(
        &core,
        "POST",
        "/call",
        br#"{"tool":"demo.read","plugin":"model-openai"}"#,
    );
    assert_eq!(status, 200);
    let recorded = state.lock().unwrap().calls.last().cloned().unwrap();
    assert_eq!(recorded.0.as_deref(), Some("model-openai"));
}

#[test]
fn call_route_reports_bad_requests_and_upstream_failures() {
    let (core, state) = setup();
    let (status, value) = call(&core, "POST", "/call", b"not json");
    assert_eq!(status, 400);
    assert!(
        value["error"]
            .as_str()
            .unwrap()
            .starts_with("invalid JSON body: ")
    );
    let (status, value) = call(&core, "POST", "/call", br#"{"input":{}}"#);
    assert_eq!(status, 400);
    assert_eq!(value, json!({ "error": "missing `tool`" }));

    state.lock().unwrap().call_error = Some("plugin exploded".to_string());
    let (status, value) = call(&core, "POST", "/call", br#"{"tool":"demo.read"}"#);
    assert_eq!(status, 502);
    assert_eq!(value, json!({ "error": "plugin exploded" }));

    let (status, value) = call(&core, "GET", "/does-not-exist", b"");
    assert_eq!(status, 404);
    assert_eq!(
        value,
        json!({ "error": "no route for GET /does-not-exist" })
    );
}

#[test]
fn plugin_registered_route_merges_params_query_and_body() {
    let (core, state) = setup();
    {
        let mut state = state.lock().unwrap();
        state.routes = vec![json!({
            "method": "POST",
            "path": "/products/{id}",
            "tool": "store.products.update",
        })];
        state.outputs.insert(
            "store.products.update".to_string(),
            br#"{"updated":true}"#.to_vec(),
        );
    }
    let (status, value) = call(
        &core,
        "POST",
        "/products/42?force=1",
        br#"{"name":"Widget"}"#,
    );
    assert_eq!(status, 200);
    assert_eq!(value, json!({ "result": { "updated": true } }));
    let recorded = state.lock().unwrap().calls[0].clone();
    assert_eq!(recorded.1, "store.products.update");
    let input: Value = serde_json::from_slice(&recorded.2).unwrap();
    assert_eq!(input, json!({ "id": 42, "force": 1, "name": "Widget" }));

    let (status, _) = call(&core, "GET", "/products/42", b"");
    assert_eq!(status, 404);
}

#[test]
fn plugin_route_write_gate_hides_the_approval_field() {
    let (core, state) = setup();
    {
        let mut state = state.lock().unwrap();
        state.routes = vec![json!({
            "method": "POST",
            "path": "/products/{id}",
            "tool": "store.products.update",
        })];
        state.write_tools.push("store.products.update".to_string());
        state.outputs.insert(
            "store.products.update".to_string(),
            br#"{"updated":true}"#.to_vec(),
        );
    }
    let (status, value) = call(&core, "POST", "/products/7", br#"{"name":"A"}"#);
    assert_eq!(status, 200);
    assert_eq!(value["requires_approval"], json!(true));
    let token = value["approval"].as_str().unwrap().to_string();
    assert!(state.lock().unwrap().calls.is_empty());

    let body = serde_json::to_vec(&json!({ "name": "A", "approval": token })).unwrap();
    let (status, value) = call(&core, "POST", "/products/7", &body);
    assert_eq!(status, 200);
    assert_eq!(value, json!({ "result": { "updated": true } }));
    let recorded = state.lock().unwrap().calls[0].clone();
    let input: Value = serde_json::from_slice(&recorded.2).unwrap();
    assert_eq!(input, json!({ "id": 7, "name": "A", "approval": token }));
}

#[test]
fn plugin_admin_routes_work_and_map_errors() {
    let (core, state) = setup();

    let (status, value) = call_approved(
        &core,
        "POST",
        "/plugins/install",
        br#"{"url":"https://example.test/hello.zip"}"#,
    );
    assert_eq!(status, 200);
    assert_eq!(
        value,
        json!({ "result": { "installed": { "url": "https://example.test/hello.zip" } } })
    );

    let (status, value) = call(&core, "POST", "/plugins/install", b"not json");
    assert_eq!(status, 400);
    assert!(
        value["error"]
            .as_str()
            .unwrap()
            .starts_with("invalid JSON body: ")
    );

    let (status, value) = call_approved(&core, "POST", "/plugins/reload", b"");
    assert_eq!(status, 200);
    assert_eq!(value, json!({ "result": { "reloaded": true } }));

    let (status, value) = call(&core, "DELETE", "/plugins/demo", b"");
    assert_eq!(status, 200);
    assert_eq!(value["requires_approval"], json!(true));
    let token = value["approval"].as_str().unwrap().to_string();
    let body = serde_json::to_vec(&json!({ "approval": token })).unwrap();
    let (status, value) = call(&core, "DELETE", "/plugins/demo", &body);
    assert_eq!(status, 200);
    assert_eq!(value, json!({ "result": { "removed": "demo" } }));

    let (status, value) = call_approved(&core, "POST", "/plugins/demo/disable", b"");
    assert_eq!(status, 200);
    assert_eq!(
        value,
        json!({ "result": { "id": "demo", "enabled": false } })
    );

    let (status, value) = call_approved(&core, "POST", "/plugins/demo/enable", b"");
    assert_eq!(status, 200);
    assert_eq!(
        value,
        json!({ "result": { "id": "demo", "enabled": true } })
    );

    state.lock().unwrap().admin_error = Some("plugin `ghost` is not installed".to_string());
    let (status, value) = call(&core, "DELETE", "/plugins/ghost", b"");
    assert_eq!(status, 200);
    assert_eq!(value["requires_approval"], json!(true));
    let token = value["approval"].as_str().unwrap().to_string();
    let body = serde_json::to_vec(&json!({ "approval": token })).unwrap();
    let (status, value) = call(&core, "DELETE", "/plugins/ghost", &body);
    assert_eq!(status, 404);
    assert_eq!(value, json!({ "error": "plugin `ghost` is not installed" }));

    state.lock().unwrap().admin_error = Some("bundle checksum mismatch".to_string());
    let (status, value) = call_approved(&core, "POST", "/plugins/reload", b"");
    assert_eq!(status, 400);
    assert_eq!(value, json!({ "error": "bundle checksum mismatch" }));

    // `/plugins` lists through the host bridge.
    let (status, value) = call(&core, "GET", "/plugins", b"");
    assert_eq!(status, 200);
    assert_eq!(
        value,
        json!({ "result": { "plugins": [{ "id": "demo" }] } })
    );

    // Unknown plugin paths and malformed admin paths fall through to 404.
    let (status, _) = call(&core, "POST", "/plugins/a/b", b"");
    assert_eq!(status, 404);
    let (status, _) = call(&core, "DELETE", "/plugins/", b"");
    assert_eq!(status, 404);
}

#[test]
fn catalog_route_fetches_and_validates_the_catalog() {
    let (core, state) = setup();
    state.lock().unwrap().http_reply = Some((
        200,
        br#"{"schema":2,"channel":"stable","packages":[]}"#.to_vec(),
    ));

    let (status, value) = call(
        &core,
        "GET",
        "/catalog?url=https%3A%2F%2Fexample.test%2Fcatalog-v2.json",
        b"",
    );
    assert_eq!(status, 200);
    assert_eq!(value["result"]["schema"], json!(2));

    // No `url` uses the configured default.
    let (status, value) = call(&core, "GET", "/catalog", b"");
    assert_eq!(status, 200);
    assert_eq!(value["result"]["channel"], json!("stable"));

    let (status, value) = call(
        &core,
        "GET",
        "/catalog?url=http%3A%2F%2Fexample.test%2Fcatalog-v2.json",
        b"",
    );
    assert_eq!(status, 400);
    assert_eq!(value, json!({ "error": "`url` must use https://" }));

    state.lock().unwrap().http_reply = Some((500, b"oops".to_vec()));
    let (status, _) = call(&core, "GET", "/catalog", b"");
    assert_eq!(status, 502);

    state.lock().unwrap().http_reply = Some((200, b"not json".to_vec()));
    let (status, value) = call(&core, "GET", "/catalog", b"");
    assert_eq!(status, 502);
    assert!(
        value["error"]
            .as_str()
            .unwrap()
            .starts_with("invalid catalog: invalid JSON: ")
    );

    state.lock().unwrap().http_reply = Some((200, br#"{"schema":1,"plugins":[]}"#.to_vec()));
    let (status, value) = call(&core, "GET", "/catalog", b"");
    assert_eq!(status, 502);
    assert_eq!(
        value,
        json!({ "error": "invalid catalog: unsupported schema 1 (expected 2)" })
    );

    state.lock().unwrap().http_reply = None;
    let (status, _) = call(&core, "GET", "/catalog", b"");
    assert_eq!(status, 502);
}

#[test]
fn catalog_route_follows_https_redirects() {
    let (core, state) = setup();
    {
        let mut state = state.lock().unwrap();
        state.http_queue.push_back((
            302,
            vec![(
                "Location".to_string(),
                "https://release-assets.githubusercontent.com/catalog-v2.json".to_string(),
            )],
            Vec::new(),
        ));
        state.http_queue.push_back((
            200,
            vec![("content-type".to_string(), "application/json".to_string())],
            br#"{"schema":2,"channel":"stable","packages":[{"kind":"plugin","id":"zenproxy"}]}"#
                .to_vec(),
        ));
    }
    let (status, value) = call(
        &core,
        "GET",
        "/catalog?url=https%3A%2F%2Fgithub.com%2Fhossien91%2Frust-ai-shop%2Freleases%2Fdownload%2Fplugins%2Fcatalog-v2.json",
        b"",
    );
    assert_eq!(status, 200);
    assert_eq!(value["result"]["packages"][0]["id"], json!("zenproxy"));
    assert_eq!(
        state.lock().unwrap().http_urls,
        vec![
            "https://github.com/hossien91/rust-ai-shop/releases/download/plugins/catalog-v2.json"
                .to_string(),
            "https://release-assets.githubusercontent.com/catalog-v2.json".to_string(),
        ]
    );

    // A root-relative Location resolves against the URL that answered.
    {
        let mut state = state.lock().unwrap();
        state.http_queue.push_back((
            301,
            vec![("location".to_string(), "/cdn/catalog-v2.json".to_string())],
            Vec::new(),
        ));
        state.http_queue.push_back((
            200,
            vec![("content-type".to_string(), "application/json".to_string())],
            br#"{"schema":2,"channel":"stable","packages":[]}"#.to_vec(),
        ));
    }
    let (status, _) = call(
        &core,
        "GET",
        "/catalog?url=https%3A%2F%2Fexample.test%2Fcatalog-v2.json",
        b"",
    );
    assert_eq!(status, 200);
    assert_eq!(
        state.lock().unwrap().http_urls.last().map(String::as_str),
        Some("https://example.test/cdn/catalog-v2.json")
    );

    // Redirecting down to plain HTTP is refused without a second request.
    let before = state.lock().unwrap().http_urls.len();
    state.lock().unwrap().http_queue.push_back((
        302,
        vec![(
            "location".to_string(),
            "http://example.test/catalog-v2.json".to_string(),
        )],
        Vec::new(),
    ));
    let (status, value) = call(&core, "GET", "/catalog", b"");
    assert_eq!(status, 502);
    assert!(
        value["error"].as_str().unwrap().contains("non-https"),
        "unexpected error: {value}"
    );
    assert_eq!(state.lock().unwrap().http_urls.len(), before + 1);
}

#[test]
fn packages_route_persists_channel_and_resolves_the_dev_catalog() {
    let (core, state) = setup();

    let (status, value) = call(&core, "GET", "/packages", b"");
    assert_eq!(status, 200);
    assert_eq!(value["result"]["channel"], json!("stable"));
    assert_eq!(value["result"]["plugins"][0]["id"], json!("demo"));
    assert_eq!(value["result"]["plugins"][0]["state"], json!("installed"));

    let (status, value) = call(
        &core,
        "POST",
        "/packages/core/channel",
        br#"{"channel":"dev"}"#,
    );
    assert_eq!(status, 200);
    assert_eq!(value["requires_approval"], json!(true));
    let token = value["approval"].as_str().unwrap().to_string();
    let body = serde_json::to_vec(&json!({ "channel": "dev", "approval": token })).unwrap();
    let (status, value) = call(&core, "POST", "/packages/core/channel", &body);
    assert_eq!(status, 200);
    assert_eq!(value["result"]["channel"], json!("dev"));
    let saved = state
        .lock()
        .unwrap()
        .data_files
        .get("channel.json")
        .cloned()
        .expect("channel.json written");
    assert_eq!(String::from_utf8(saved).unwrap(), r#"{"channel":"dev"}"#);

    state.lock().unwrap().http_reply = Some((
        200,
        br#"{"schema":2,"channel":"dev","packages":[]}"#.to_vec(),
    ));
    // A core configured with the release catalog URL persists `dev` and
    // resolves the sibling `plugins-dev` release path.
    let dev_core = Core::new(
        CoreConfig {
            token: "secret".to_string(),
            catalog_url: crate::DEFAULT_CATALOG_URL.to_string(),
            ..CoreConfig::default()
        },
        Box::new(FakeHost {
            state: Arc::clone(&state),
        }),
    );
    let (status, value) = call(&dev_core, "GET", "/catalog", b"");
    assert_eq!(status, 200);
    assert_eq!(value["result"]["channel"], json!("dev"));
    let url = state.lock().unwrap().http_urls.last().cloned().unwrap();
    assert!(
        url.ends_with("/plugins-dev/catalog-v2.json"),
        "dev channel must map to the dev catalog: {url}"
    );

    let (status, value) = call(
        &core,
        "POST",
        "/packages/catalog",
        br#"{"url":"https://example.test/custom/catalog.json"}"#,
    );
    assert_eq!(status, 200);
    assert_eq!(value["requires_approval"], json!(true));
    let token = value["approval"].as_str().unwrap().to_string();
    let body = serde_json::to_vec(&json!({
        "url": "https://example.test/custom/catalog.json",
        "approval": token,
    }))
    .unwrap();
    let (status, value) = call(&core, "POST", "/packages/catalog", &body);
    assert_eq!(status, 200);
    assert_eq!(
        value["result"]["catalog_url"],
        json!("https://example.test/custom/catalog.json")
    );
    let saved = state
        .lock()
        .unwrap()
        .data_files
        .get("catalog.json")
        .cloned()
        .expect("catalog.json written");
    assert_eq!(
        String::from_utf8(saved).unwrap(),
        r#"{"url":"https://example.test/custom/catalog.json"}"#
    );
}

#[test]
fn package_plugin_install_requires_approval_and_uses_the_catalog() {
    let (core, state) = setup();
    let catalog = json!({
        "schema": 2,
        "channel": "stable",
        "packages": [{
            "kind": "plugin",
            "id": "demo",
            "version": "1.2.3",
            "url": "https://example.test/demo.zip",
            "sha256": "abc123",
        }],
    });
    state.lock().unwrap().http_reply = Some((200, catalog.to_string().into_bytes()));

    let (status, value) = call(
        &core,
        "POST",
        "/packages/demo/install",
        br#"{"channel":"stable"}"#,
    );
    assert_eq!(status, 200, "{value}");
    assert_eq!(value["requires_approval"], json!(true));
    assert_eq!(value["tool"], json!("package.plugin.install"));
    let approval = value["approval"].as_str().unwrap().to_string();

    // The token is bound to the package id, not only to the shared tool name.
    let body = serde_json::to_vec(&json!({
        "channel": "stable",
        "approval": approval,
    }))
    .unwrap();
    let (status, value) = call(&core, "POST", "/packages/other/install", &body);
    assert_eq!(status, 403, "{value}");

    let (status, value) = call(&core, "POST", "/packages/demo/install", &body);
    assert_eq!(status, 200, "{value}");
    assert_eq!(
        value["result"]["installed"]["url"],
        json!("https://example.test/demo.zip")
    );
    assert_eq!(value["result"]["installed"]["overwrite"], json!(true));
    assert_eq!(value["result"]["installed"]["sha256"], json!("abc123"));
}

#[test]
fn package_plugin_install_rejects_non_wasm_runtime_from_catalog() {
    let (core, state) = setup();
    let catalog = json!({
        "schema": 2,
        "channel": "stable",
        "packages": [{
            "kind": "plugin",
            "id": "sidecar-demo",
            "version": "1.2.3",
            "runtime": "sidecar",
            "url": "https://example.test/sidecar-demo.zip",
            "sha256": "abc123",
        }],
    });
    state.lock().unwrap().http_reply = Some((200, catalog.to_string().into_bytes()));

    let (status, value) = call_approved(
        &core,
        "POST",
        "/packages/sidecar-demo/install",
        br#"{"channel":"stable"}"#,
    );
    assert_eq!(status, 400, "{value}");
    assert!(
        value["error"]
            .as_str()
            .unwrap()
            .contains("unsupported runtime `sidecar`"),
        "{value}"
    );
    assert!(value.get("result").is_none(), "{value}");
}

#[test]
fn static_ui_redirects_and_serves_files_with_csp() {
    let (core, state) = setup();
    {
        let mut state = state.lock().unwrap();
        state
            .ui_files
            .insert("index.html".to_string(), b"<!doctype html>".to_vec());
        state
            .ui_files
            .insert("app.js".to_string(), b"console.log(1)".to_vec());
        state.ui_status = json!({ "version": 3, "state": "ok" });
    }

    let response = core.handle("GET", "/", &[], b"");
    assert_eq!(response.status, 302);
    assert_eq!(header(&response, "location"), Some("/ui/index.html"));
    assert!(response.body.is_empty());

    let response = core.handle("GET", "/ui", &[], b"");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"<!doctype html>");
    assert_eq!(
        header(&response, "content-type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(header(&response, "content-security-policy"), Some(UI_CSP));
    assert_eq!(header(&response, "cache-control"), Some("no-store"));
    assert_eq!(header(&response, "x-content-type-options"), Some("nosniff"));

    let response = core.handle("GET", "/ui/app.js", &[], b"");
    assert_eq!(response.status, 200);
    assert_eq!(
        header(&response, "content-type"),
        Some("text/javascript; charset=utf-8")
    );

    // HEAD carries the headers but no body.
    let response = core.handle("HEAD", "/ui/index.html", &[], b"");
    assert_eq!(response.status, 200);
    assert!(response.body.is_empty());
    assert_eq!(
        header(&response, "content-type"),
        Some("text/html; charset=utf-8")
    );

    let response = core.handle("GET", "/ui/missing.txt", &[], b"");
    assert_eq!(response.status, 404);
    assert_eq!(response.body, b"ui file not found\n");
    assert_eq!(header(&response, "content-security-policy"), Some(UI_CSP));

    let response = core.handle("GET", "/ui/../secret", &[], b"");
    assert_eq!(response.status, 400);
    assert_eq!(response.body, b"invalid ui path\n");

    let response = core.handle("POST", "/ui/index.html", &[], b"");
    assert_eq!(response.status, 405);
    assert_eq!(response.body, b"method not allowed\n");

    // `/ui/status` and `/ui/reload` are API routes, not static files: they
    // need the bearer token.
    let response = core.handle("GET", "/ui/status", &[], b"");
    assert_eq!(response.status, 401);
    let (status, value) = call(&core, "GET", "/ui/status", b"");
    assert_eq!(status, 200);
    assert_eq!(value, json!({ "result": { "version": 3, "state": "ok" } }));

    let (status, value) = call(&core, "POST", "/ui/reload", b"");
    assert_eq!(status, 200);
    assert_eq!(value, json!({ "result": { "ok": true, "reload": 1 } }));
    assert_eq!(state.lock().unwrap().ui_reloads, 1);
}

#[test]
fn models_and_chat_routes_speak_the_openai_shape() {
    let (core, state) = setup();
    state.lock().unwrap().outputs.insert(
        "proxy.models".to_string(),
        br#"{"models":["m1","m2"]}"#.to_vec(),
    );
    let (status, value) = call(&core, "GET", "/v1/models", b"");
    assert_eq!(status, 200);
    assert_eq!(
        value,
        json!({
            "object": "list",
            "data": [
                { "id": "m1", "object": "model", "created": 0, "owned_by": "opencode" },
                { "id": "m2", "object": "model", "created": 0, "owned_by": "opencode" },
            ],
        })
    );

    state.lock().unwrap().outputs.insert(
        "model.chat".to_string(),
        br#"{"content":"hello","tool_calls":[{"id":"t1"}],"usage":{"prompt_tokens":3}}"#.to_vec(),
    );
    let (status, value) = call(
        &core,
        "POST",
        "/v1/chat/completions",
        br#"{"messages":[{"role":"user","content":"hi"}]}"#,
    );
    assert_eq!(status, 200);
    assert_eq!(value["object"], json!("chat.completion"));
    assert_eq!(value["id"], json!("chatcmpl-0"));
    assert_eq!(value["model"], json!("big-pickle"));
    assert_eq!(value["choices"][0]["finish_reason"], json!("tool_calls"));
    assert_eq!(value["choices"][0]["message"]["content"], json!("hello"));
    assert_eq!(
        value["choices"][0]["message"]["tool_calls"],
        json!([{ "id": "t1" }])
    );
    assert_eq!(value["usage"]["prompt_tokens"], json!(3));

    state
        .lock()
        .unwrap()
        .outputs
        .insert("model.chat".to_string(), br#"{"content":"plain"}"#.to_vec());
    let (status, value) = call(
        &core,
        "POST",
        "/v1/chat/completions",
        br#"{"model":"other","messages":[]}"#,
    );
    assert_eq!(status, 200);
    assert_eq!(value["id"], json!("chatcmpl-0"));
    assert_eq!(value["model"], json!("other"));
    assert_eq!(value["choices"][0]["finish_reason"], json!("stop"));

    // The plugin receives the raw request JSON.
    let recorded = state.lock().unwrap().calls.last().cloned().unwrap();
    assert_eq!(recorded.1, "model.chat");
    let sent: Value = serde_json::from_slice(&recorded.2).unwrap();
    assert_eq!(sent, json!({ "model": "other", "messages": [] }));

    let (status, value) = call(&core, "POST", "/v1/chat/completions", br#"{"model":"x"}"#);
    assert_eq!(status, 400);
    assert_eq!(value, json!({ "error": "missing `messages`" }));

    let (status, value) = call(&core, "POST", "/v1/chat/completions", b"nope");
    assert_eq!(status, 400);
    assert!(
        value["error"]
            .as_str()
            .unwrap()
            .starts_with("invalid JSON body: ")
    );

    state.lock().unwrap().outputs.remove("model.chat");
    let (status, _) = call(&core, "POST", "/v1/chat/completions", br#"{"messages":[]}"#);
    assert_eq!(status, 502);

    state.lock().unwrap().outputs.remove("proxy.models");
    let (status, _) = call(&core, "GET", "/v1/models", b"");
    assert_eq!(status, 502);
}

#[test]
fn models_from_every_model_provider_are_merged_and_chat_routes_by_owner() {
    let (core, state) = setup();
    {
        let mut state = state.lock().unwrap();
        state.providers = Some(json!({
            "selection": { "model": "zenproxy" },
            "roles": { "model": ["zenproxy", "model-openai"] }
        }));
        state.plugin_outputs.insert(
            ("zenproxy".to_string(), "proxy.models".to_string()),
            br#"{"models":["big-pickle","shared-model"],"source":"baked"}"#.to_vec(),
        );
        state.plugin_outputs.insert(
            ("model-openai".to_string(), "proxy.models".to_string()),
            br#"{"models":[{"id":"shared-model","name":"shared-model","provider":"openai"},{"id":"gpt-4o","name":"gpt-4o","provider":"openai"}]}"#.to_vec(),
        );
        state
            .outputs
            .insert("model.chat".to_string(), br#"{"content":"hello"}"#.to_vec());
    }

    let (status, value) = call(&core, "GET", "/v1/models", b"");
    assert_eq!(status, 200);
    assert_eq!(
        value["data"],
        json!([
            { "id": "big-pickle", "object": "model", "created": 0, "owned_by": "opencode" },
            { "id": "shared-model", "object": "model", "created": 0, "owned_by": "opencode" },
            { "id": "gpt-4o", "object": "model", "created": 0, "owned_by": "openai" },
        ]),
        "catalogs merge in candidate order and the first owner keeps a shared id"
    );

    // `gpt-4o` belongs to model-openai, so chat routes there even though
    // zenproxy is the selected provider.
    let (status, value) = call(
        &core,
        "POST",
        "/v1/chat/completions",
        br#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}"#,
    );
    assert_eq!(status, 200);
    assert_eq!(value["model"], json!("gpt-4o"));
    let recorded = state.lock().unwrap().calls.last().cloned().unwrap();
    assert_eq!(recorded.0.as_deref(), Some("model-openai"));
    assert_eq!(recorded.1, "model.chat");
    let sent: Value = serde_json::from_slice(&recorded.2).unwrap();
    assert_eq!(sent["model"], json!("gpt-4o"));

    // A zenproxy model still goes to zenproxy, and the merged catalog is
    // served from the cache filled by GET /v1/models (no second listing).
    state
        .lock()
        .unwrap()
        .plugin_outputs
        .remove(&("model-openai".to_string(), "proxy.models".to_string()));
    let (status, _) = call(
        &core,
        "POST",
        "/v1/chat/completions",
        br#"{"model":"big-pickle","messages":[{"role":"user","content":"hi"}]}"#,
    );
    assert_eq!(status, 200);
    let recorded = state.lock().unwrap().calls.last().cloned().unwrap();
    assert_eq!(recorded.0.as_deref(), Some("zenproxy"));
}

#[test]
fn usage_and_providers_routes() {
    let (core, state) = setup();
    state.lock().unwrap().outputs.insert(
        "model.usage".to_string(),
        br#"{"prompt_tokens":5,"requests":2}"#.to_vec(),
    );
    let (status, value) = call(&core, "GET", "/usage", b"");
    assert_eq!(status, 200);
    assert_eq!(
        value,
        json!({ "result": { "prompt_tokens": 5, "requests": 2 } })
    );
    let recorded = state.lock().unwrap().calls.last().cloned().unwrap();
    assert_eq!(recorded.1, "model.usage");
    assert_eq!(recorded.2, b"{}".to_vec());

    let (status, value) = call(&core, "GET", "/providers", b"");
    assert_eq!(status, 200);
    assert_eq!(value, json!({ "result": { "selection": {}, "roles": {} } }));

    let (status, value) = call(
        &core,
        "PUT",
        "/providers",
        br#"{"role":"model","plugin":"zenproxy"}"#,
    );
    assert_eq!(status, 200);
    assert_eq!(value["result"]["selection"]["model"], json!("zenproxy"));
    assert_eq!(
        state.lock().unwrap().selected_providers.get("model"),
        Some(&"zenproxy".to_string())
    );

    let (status, value) = call(&core, "PUT", "/providers", br#"{"role":"model"}"#);
    assert_eq!(status, 400);
    assert_eq!(value, json!({ "error": "missing `role` or `plugin`" }));

    state.lock().unwrap().outputs.remove("model.usage");
    let (status, _) = call(&core, "GET", "/usage", b"");
    assert_eq!(status, 502);
}
