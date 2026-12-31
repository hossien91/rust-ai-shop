//! # agent
//!
//! The agent-loop plugin: one `agent.run` turn drives the `model` service
//! round by round, executes the tool calls the model asks for and returns
//! the final answer together with a step log.
//!
//! - The conversation lives in `messages` and, when the input carries a
//!   `session_id`, is persisted after every round under the
//!   `agent:session:<id>` kv key, so the next run resumes where the
//!   previous one stopped.
//! - The model may call `memory_set` and `memory_get`, the v1 tool
//!   registry ([`BuiltinTool`]), which read and write
//!   `agent:mem:<session>:<key>`.
//! - Everything outside the plugin goes through [`Context`]: `kv` for the
//!   session and the memory, `call_service("model", "model.chat", ...)`
//!   for the model. No network crate, no filesystem, no sleeps.
//!
//! The plugin logic ([`AgentPlugin`]) is ordinary Rust, so it runs natively
//! in unit tests with a recording [`Context`]; the Extism entry points
//! (`plugin_manifest`, `plugin_load`, `plugin_start`, `plugin_stop`,
//! `plugin_call`) live in the private `abi` module and are compiled only
//! for wasm targets; the ABI they implement is documented in
//! `plugin_sdk::wasm`.
//!
//! Build the artifact with:
//!
//! ```text
//! cd plugins/agent
//! cargo build --target wasm32-wasip1 --release
//! ```
//!
//! which writes `plugins/agent/target/wasm32-wasip1/release/agent.wasm`
//! (the plugin's `.cargo/config.toml` keeps the target directory local).

#![deny(missing_docs)]

use std::collections::{BTreeMap, BTreeSet};

use kernel::{Capability, Manifest, PluginId};
use plugin_sdk::{Context, LogLevel, Plugin, PluginError, Tool, unsupported};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[cfg(target_family = "wasm")]
mod abi;

/// The system prompt every conversation starts with.
pub const SYSTEM_PROMPT: &str = "You are an agent running inside a plugin host. Use the tools when they help; otherwise answer the task directly. When the task is complete, reply with the final answer as plain text and no tool calls.";

/// kv key prefix under which a session's message array is persisted:
/// `agent:session:<session_id>`.
pub const SESSION_KEY_PREFIX: &str = "agent:session:";

/// kv key prefix of one value inside the session memory:
/// `agent:mem:<session_id>:<key>`.
pub const MEMORY_KEY_PREFIX: &str = "agent:mem:";

/// Session namespace used when a run does not name one.
pub const DEFAULT_SESSION: &str = "default";

/// Model rounds one turn runs before it gives up, when the input omits
/// `max_steps`.
pub const DEFAULT_MAX_STEPS: u32 = 8;

/// Hard upper bound on the model rounds of one turn.
pub const MAX_STEPS: u32 = 32;

/// Tools this plugin exposes to its caller.
pub const TOOLS: &[Tool] = &[
    Tool::with_schema(
        "agent.run",
        "Run one agent turn: loop against the model, execute its tool calls, and return the final answer with a step log.",
        r#"{"type":"object","properties":{"task":{"type":"string","description":"What the user wants done."},"session_id":{"type":"string","description":"Persist and resume the conversation under this key."},"max_steps":{"type":"integer","description":"Upper bound on model rounds; default 8, clamped to 1..=32."},"model":{"type":"string","description":"Model id to forward to the model provider on every round; omit it to use the provider's own selection."}},"required":["task"]}"#,
    ),
    Tool::new("agent.tools.list", "List this plugin's tools."),
];

/// The `agent.run` input.
#[derive(Debug, Clone, Deserialize)]
struct RunInput {
    /// What the user wants done.
    task: String,
    /// Session to resume and persist under; the memory tools use it as
    /// their namespace too.
    #[serde(default)]
    session_id: Option<String>,
    /// Upper bound on model rounds; defaults to [`DEFAULT_MAX_STEPS`] and
    /// is clamped to `1..=`[`MAX_STEPS`].
    #[serde(default)]
    max_steps: Option<u32>,
    /// Model id forwarded to the `model` service on every round; omitted
    /// means the provider keeps its own default or configured selection.
    #[serde(default)]
    model: Option<String>,
}

/// Why the turn loop stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// The model answered directly: no tool calls were pending.
    Done,
    /// The step budget ran out while the model still asked for tools.
    MaxSteps,
}

/// One tool call the model made, with its parsed arguments.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecordedToolCall {
    /// The id echoed back to the model in the tool result.
    pub id: String,
    /// The registry name the model chose.
    pub name: String,
    /// `function.arguments` parsed as JSON; `null` when the model sent
    /// something that did not parse.
    pub arguments: Value,
}

/// One model round that asked for tool calls.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Step {
    /// The calls the model made, in order.
    pub tool_calls: Vec<RecordedToolCall>,
    /// What each call returned, in the same order.
    pub results: Vec<Value>,
}

/// What one `agent.run` produced.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunOutput {
    /// The session the turn was persisted under, `null` without one.
    pub session_id: Option<String>,
    /// The final answer: the last assistant `content`, `null` when the
    /// model returned none.
    pub answer: Option<Value>,
    /// Why the loop stopped.
    pub stopped: StopReason,
    /// One entry per round that made tool calls.
    pub steps: Vec<Step>,
}

/// One tool the model may call in a turn.
///
/// The v1 registry is deliberately trivial: add a variant, an arm in
/// [`BuiltinTool::definitions`] and an arm in [`BuiltinTool::execute`]
/// and the model can call it from the next turn on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinTool {
    /// `memory_set`: store a value under the session namespace.
    MemorySet,
    /// `memory_get`: read a value back from the session namespace.
    MemoryGet,
    /// `tool_call`: run any tool of any service the bridge publishes —
    /// the shop, the filesystem, the shell, the logs, the model.
    ToolCall,
    /// `tool_list`: the live catalog of services and their tools.
    ToolList,
}

impl BuiltinTool {
    /// The registry entry for `name`, when the registry knows it.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "memory_set" => Some(Self::MemorySet),
            "memory_get" => Some(Self::MemoryGet),
            "tool_call" => Some(Self::ToolCall),
            "tool_list" => Some(Self::ToolList),
            _ => None,
        }
    }

    /// This tool as one OpenAI function-tool definition.
    pub fn definitions(&self) -> Value {
        match self {
            Self::MemorySet => function_tool(
                "memory_set",
                "Store a value in the session memory.",
                json!({
                    "type": "object",
                    "properties": {
                        "key": {"type": "string"},
                        "value": {"type": "string"},
                    },
                    "required": ["key", "value"],
                }),
            ),
            Self::MemoryGet => function_tool(
                "memory_get",
                "Read a value from the session memory.",
                json!({
                    "type": "object",
                    "properties": {"key": {"type": "string"}},
                    "required": ["key"],
                }),
            ),
            Self::ToolCall => function_tool(
                "tool_call",
                "Run a tool of another plugin through the host's service bridge: the shop, files, shell, logs, system info. Returns the tool's own JSON answer; a refusal or failure comes back as {\"error\": ...} so you can adapt.",
                json!({
                    "type": "object",
                    "properties": {
                        "service": {"type": "string", "description": "The service role the tool belongs to: store, fs, shell, logs, system, model, storage, ... (see tool_list)."},
                        "tool": {"type": "string", "description": "The full tool name, e.g. store.products.create or logs.read."},
                        "input": {"type": "object", "description": "The JSON arguments that tool expects."},
                    },
                    "required": ["service", "tool"],
                }),
            ),
            Self::ToolList => function_tool(
                "tool_list",
                "List every service the host publishes and the tools each one offers — the catalog tool_call is built from.",
                json!({"type": "object", "properties": {}}),
            ),
        }
    }

    /// Run this tool against `ctx`, namespaced by `namespace`.
    ///
    /// A bad *argument* is a result the model can read and correct
    /// (`{"error": ...}`), never a failed turn; a failed host operation
    /// (a refused `kv_set`) propagates as [`PluginError`] so the turn
    /// stops instead of hiding it.
    pub fn execute(
        &self,
        ctx: &mut dyn Context,
        namespace: &str,
        args: &Value,
    ) -> Result<Value, PluginError> {
        match self {
            Self::MemorySet => {
                let Some(key) = args
                    .get("key")
                    .and_then(Value::as_str)
                    .filter(|key| !key.is_empty())
                else {
                    return Ok(json!({"error": "key must not be empty"}));
                };
                let Some(value) = args.get("value").and_then(Value::as_str) else {
                    return Ok(json!({"error": "value must be a string"}));
                };
                ctx.kv_set(&memory_key(namespace, key), value.as_bytes())?;
                Ok(json!({"ok": true}))
            }
            Self::MemoryGet => {
                let Some(key) = args
                    .get("key")
                    .and_then(Value::as_str)
                    .filter(|key| !key.is_empty())
                else {
                    return Ok(json!({"error": "key must not be empty"}));
                };
                let stored = ctx.kv_get(&memory_key(namespace, key))?;
                let value = stored.map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
                Ok(json!({"value": value}))
            }
            Self::ToolCall => {
                let Some(service) = args
                    .get("service")
                    .and_then(Value::as_str)
                    .filter(|service| !service.is_empty())
                else {
                    return Ok(json!({"error": "service must not be empty"}));
                };
                let Some(tool) = args
                    .get("tool")
                    .and_then(Value::as_str)
                    .filter(|tool| !tool.is_empty())
                else {
                    return Ok(json!({"error": "tool must not be empty"}));
                };
                let input: Vec<u8> = match args.get("input") {
                    Some(value) if !value.is_null() => {
                        serde_json::to_vec(value).map_err(|error| PluginError::Internal {
                            message: format!("encoding the `{tool}` input: {error}"),
                        })?
                    }
                    _ => Vec::new(),
                };
                match ctx.call_service(service, tool, &input) {
                    // The provider's own JSON, verbatim. A failure is a
                    // result the model reads and recovers from in the same
                    // turn — the rule an unknown tool already follows.
                    Ok(output) => Ok(serde_json::from_slice(&output).unwrap_or_else(
                        |_| json!({"raw": String::from_utf8_lossy(&output).into_owned()}),
                    )),
                    Err(error) => Ok(json!({"error": error.to_string()})),
                }
            }
            Self::ToolList => {
                let services = match ctx.list_services() {
                    Ok(services) => services,
                    Err(error) => return Ok(json!({"error": error.to_string()})),
                };
                let mut catalog = serde_json::Map::new();
                for service in services {
                    let tools = service_tools(ctx, &service);
                    catalog.insert(service, json!(tools));
                }
                Ok(json!({"services": catalog}))
            }
        }
    }
}

/// One OpenAI function-tool definition.
fn function_tool(name: &str, description: &str, parameters: Value) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": name,
            "description": description,
            "parameters": parameters,
        },
    })
}

/// The tool definitions the model is offered on every round.
pub fn tool_definitions() -> Value {
    Value::Array(
        [
            BuiltinTool::MemorySet,
            BuiltinTool::MemoryGet,
            BuiltinTool::ToolCall,
            BuiltinTool::ToolList,
        ]
        .into_iter()
        .map(|tool| tool.definitions())
        .collect(),
    )
}

/// Run the registry's `name`.
///
/// An unknown name is an error *result*, not an error: the model reads it
/// and can recover inside the same turn. Failures inside a known tool
/// propagate so the caller sees them.
pub fn run_tool(
    ctx: &mut dyn Context,
    namespace: &str,
    name: &str,
    args: &Value,
) -> Result<Value, PluginError> {
    match BuiltinTool::from_name(name) {
        Some(tool) => tool.execute(ctx, namespace, args),
        None => Ok(json!({"error": format!("unknown tool `{name}`")})),
    }
}

/// The assistant turn of a model service reply. The host's `model.chat`
/// contract (both `zenproxy` and `model-openai`) is
/// `{"content": ..., "tool_calls": [...], "usage": ...}`; a raw OpenAI
/// `choices[0].message` payload is accepted too so chained proxies and older
/// mocks still work.
fn assistant_message(response: &Value) -> Value {
    if let Some(message) = response
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .filter(|message| message.is_object())
    {
        return message.clone();
    }
    json!({
        "role": "assistant",
        "content": response.get("content").cloned().unwrap_or(Value::Null),
        "tool_calls": response.get("tool_calls").cloned().unwrap_or(Value::Null),
    })
}

/// The tools one service lists through its `<service>.tools.list`
/// convention — empty when the service has no list tool (a disabled or
/// older bundle): discovery must never fail a turn.
fn service_tools(ctx: &mut dyn Context, service: &str) -> Vec<String> {
    let Ok(output) = ctx.call_service(service, &format!("{service}.tools.list"), b"{}") else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_slice::<Value>(&output) else {
        return Vec::new();
    };
    parsed
        .get("tools")
        .and_then(Value::as_array)
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool.get("name").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Every service the bridge publishes with the tools it lists — what
/// `tool_call` is documented against and the system prompt carries.
///
/// A host without `host_list_services` answers an error here and gets an
/// empty catalog: the plain prompt, exactly as before.
fn build_catalog(ctx: &mut dyn Context) -> Vec<(String, Vec<String>)> {
    let Ok(services) = ctx.list_services() else {
        return Vec::new();
    };
    services
        .into_iter()
        .map(|service| {
            let tools = service_tools(ctx, &service);
            (service, tools)
        })
        .collect()
}

/// [`SYSTEM_PROMPT`] plus the live catalog; the plain prompt when the
/// catalog is empty.
fn system_prompt(catalog: &[(String, Vec<String>)]) -> String {
    if catalog.is_empty() {
        return SYSTEM_PROMPT.to_string();
    }
    let mut text = String::from(SYSTEM_PROMPT);
    text.push_str("\n\nTools you can run with `tool_call` (service, tool, input):");
    for (service, tools) in catalog {
        if tools.is_empty() {
            text.push_str(&format!("\n- {service}: (no tools listed)"));
        } else {
            text.push_str(&format!("\n- {service}: {}", tools.join(", ")));
        }
    }
    text
}

/// The kv key a session's message array lives under.
fn session_key(session_id: &str) -> String {
    format!("{SESSION_KEY_PREFIX}{session_id}")
}

/// The kv key one memory value lives under.
fn memory_key(namespace: &str, key: &str) -> String {
    format!("{MEMORY_KEY_PREFIX}{namespace}:{key}")
}

/// The agent loop plugin.
///
/// `C` is the [`Context`] the session store and the model bridge are
/// reached through: the Extism host adapter in WASM, a recording double in
/// tests. The lifecycle hooks use the context the host passes in, while
/// [`Plugin::call`] (which receives no context) uses the one the plugin
/// owns.
#[derive(Debug, Clone, Copy, Default)]
pub struct AgentPlugin<C> {
    context: C,
}

impl<C> AgentPlugin<C> {
    /// Wrap a context.
    pub fn new(context: C) -> Self {
        Self { context }
    }
}

impl<C: Context> AgentPlugin<C> {
    /// List this plugin's tools (`agent.tools.list`).
    ///
    /// The host's bridge discovers a plugin's tools by calling
    /// `<role>.tools.list` — `agent` here, since the manifest provides no
    /// role — so without this entry the plugin loads but contributes no
    /// tools and `agent.run` is unreachable over `POST /call`.
    fn tools_list(&mut self) -> Result<Vec<u8>, PluginError> {
        let tools: Vec<serde_json::Value> = TOOLS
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

    /// Run one agent turn.
    ///
    /// Parses the `{task, session_id?, max_steps?, model?}` input, resumes
    /// the persisted conversation when `session_id` names one, then loops up
    /// to `max_steps` rounds against the `model` service: every round
    /// forwards `model` when given, offers the tool registry, echoes the
    /// assistant message back and
    /// answers its tool calls with `role: "tool"` messages. The full
    /// message array is persisted after each round when `session_id` is
    /// present, and kv failures are propagated, never swallowed.
    ///
    /// Malformed input is [`PluginError::InvalidInput`]; a failing model
    /// bridge or kv store surfaces its own error unchanged. This never
    /// panics.
    pub fn run(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let RunInput {
            task,
            session_id,
            max_steps,
            model,
        } = serde_json::from_slice(input).map_err(|error| {
            PluginError::invalid_input(
                "agent.run",
                format!("expected {{\"task\":\"...\"}}: {error}"),
            )
        })?;
        let max_steps = max_steps.unwrap_or(DEFAULT_MAX_STEPS).clamp(1, MAX_STEPS);
        let model = model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_owned);
        let namespace = session_id.as_deref().unwrap_or(DEFAULT_SESSION);

        // The catalog is rebuilt every run: a fresh prompt carries it and
        // a resumed conversation gets its stored system line replaced, so
        // a plugin installed later shows up without starting a new session.
        let system = system_prompt(&build_catalog(&mut self.context));
        // Resume the persisted conversation, or open a fresh one with the
        // system prompt; either way the new user turn goes last.
        let mut messages: Vec<Value> = match &session_id {
            Some(session_id) => match self.context.kv_get(&session_key(session_id))? {
                Some(bytes) => {
                    let mut persisted: Vec<Value> =
                        serde_json::from_slice(&bytes).map_err(|error| {
                            PluginError::invalid_input(
                                "agent.run",
                                format!(
                                    "the persisted session `{session_id}` is not a message array: {error}"
                                ),
                            )
                        })?;
                    let system_line = json!({"role": "system", "content": system});
                    if persisted.first().is_some_and(|message| {
                        message.get("role").and_then(Value::as_str) == Some("system")
                    }) {
                        persisted[0] = system_line;
                    } else {
                        persisted.insert(0, system_line);
                    }
                    persisted
                }
                None => vec![json!({"role": "system", "content": system})],
            },
            None => vec![json!({"role": "system", "content": system})],
        };
        messages.push(json!({"role": "user", "content": task}));

        let mut steps: Vec<Step> = Vec::new();
        let mut answer: Option<Value> = None;
        let mut stopped = StopReason::MaxSteps;
        for _ in 0..max_steps {
            // a. every round offers the whole registry, so the model can
            // pick a tool again after seeing one run.
            let mut request = json!({
                "messages": messages,
                "tools": tool_definitions(),
            });
            if let Some(model) = &model {
                request["model"] = json!(model);
            }
            let body = serde_json::to_vec(&request).map_err(|error| PluginError::Internal {
                message: format!("encoding the model request: {error}"),
            })?;

            // b. a failing bridge stops the turn; its error is not ours
            // to translate.
            let response = self.context.call_service("model", "model.chat", &body)?;
            let response: Value =
                serde_json::from_slice(&response).map_err(|error| PluginError::Host {
                    operation: "model",
                    message: format!(
                        "the model service returned a malformed chat completion: {error}"
                    ),
                })?;
            let message = assistant_message(&response);

            // c. echo the assistant round exactly as the model sent it,
            // tool_calls included, so the model sees its own request.
            messages.push(message.clone());
            answer = message
                .get("content")
                .filter(|content| !content.is_null())
                .cloned();

            // d. no (or empty) tool calls means the model is done.
            let tool_calls = message
                .get("tool_calls")
                .and_then(Value::as_array)
                .filter(|calls| !calls.is_empty());
            let done = match tool_calls {
                // e. execute every call in order and answer it with a
                // `role: "tool"` message whose content is a JSON string.
                Some(tool_calls) => {
                    steps.push(self.execute_round(&mut messages, namespace, tool_calls)?);
                    false
                }
                None => {
                    stopped = StopReason::Done;
                    true
                }
            };

            // f. persist after every round, tool results included; a kv
            // failure stops the turn instead of losing the conversation.
            self.persist(session_id.as_deref(), &messages)?;
            if done {
                break;
            }
        }

        let output = RunOutput {
            session_id,
            answer,
            stopped,
            steps,
        };
        serde_json::to_vec(&output).map_err(|error| PluginError::Internal {
            message: format!("encoding the agent output: {error}"),
        })
    }

    /// Run one round of tool calls: execute each call in order, echo the
    /// result back to the model and record what happened.
    fn execute_round(
        &mut self,
        messages: &mut Vec<Value>,
        namespace: &str,
        tool_calls: &[Value],
    ) -> Result<Step, PluginError> {
        let mut recorded = Vec::new();
        let mut results = Vec::new();
        for call in tool_calls {
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let name = call
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            // `function.arguments` is a JSON *string* on the wire; a call
            // that does not parse becomes `null` arguments and an error
            // result, so one malformed call cannot kill the turn.
            let parsed = call
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .map(serde_json::from_str::<Value>);
            let arguments = match &parsed {
                Some(Ok(value)) => value.clone(),
                _ => Value::Null,
            };
            let result = match &parsed {
                Some(Ok(_)) => run_tool(&mut self.context, namespace, &name, &arguments)?,
                _ => json!({"error": "tool arguments are not valid JSON"}),
            };
            let content =
                serde_json::to_string(&result).map_err(|error| PluginError::Internal {
                    message: format!("encoding the tool result: {error}"),
                })?;
            messages.push(json!({
                "role": "tool",
                "tool_call_id": &id,
                "content": content,
            }));
            recorded.push(RecordedToolCall {
                id,
                name,
                arguments,
            });
            results.push(result);
        }
        Ok(Step {
            tool_calls: recorded,
            results,
        })
    }

    /// Persist the conversation when the run is session-scoped; a run
    /// without a `session_id` keeps everything in memory only.
    fn persist(&mut self, session_id: Option<&str>, messages: &[Value]) -> Result<(), PluginError> {
        let Some(session_id) = session_id else {
            return Ok(());
        };
        let bytes = serde_json::to_vec(messages).map_err(|error| PluginError::Internal {
            message: format!("encoding the session messages: {error}"),
        })?;
        self.context.kv_set(&session_key(session_id), &bytes)
    }
}

impl<C: Context> Plugin for AgentPlugin<C> {
    fn manifest() -> Manifest {
        Manifest {
            id: PluginId::new("agent").expect("`agent` is a valid plugin id"),
            name: "Agent loop".to_string(),
            version: "0.1.2".parse().expect("`0.1.2` is a valid version"),
            // The agent provides nothing: it is a caller, not a role
            // other plugins bridge to.
            provides: BTreeMap::new(),
            requires: [
                (
                    "storage".to_owned(),
                    "^1".parse().expect("static requirement"),
                ),
                (
                    "model".to_owned(),
                    "^1".parse().expect("static requirement"),
                ),
            ]
            .into(),
            capabilities: BTreeSet::from([
                Capability::Log,
                Capability::Kv,
                Capability::Service("*".to_owned()),
            ]),
            signature: None,
            host_min: None,
            sidecar: None,
        }
    }

    fn tools(&self) -> &'static [Tool] {
        TOOLS
    }

    fn on_load(&mut self, ctx: &mut dyn Context) -> Result<(), PluginError> {
        ctx.log(LogLevel::Info, "agent plugin loaded")
    }

    fn on_start(&mut self, ctx: &mut dyn Context) -> Result<(), PluginError> {
        ctx.log(LogLevel::Info, "agent plugin started")
    }

    fn on_stop(&mut self, ctx: &mut dyn Context) -> Result<(), PluginError> {
        ctx.log(LogLevel::Info, "agent plugin stopped")
    }

    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        match tool {
            "agent.run" => {
                let output = self.run(input)?;
                self.context
                    .log(LogLevel::Info, "agent.run finished a turn")?;
                Ok(output)
            }
            "agent.tools.list" => self.tools_list(),
            other => Err(unsupported(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet, VecDeque};

    use kernel::{Capability, Manifest};
    use plugin_sdk::{
        Context, HttpRequest, HttpResponse, LogLevel, Plugin, PluginError, Secret, SpawnRequest,
        SpawnResult,
    };
    use serde_json::{Value, json};

    use super::{AgentPlugin, SYSTEM_PROMPT, TOOLS, run_tool};

    /// A context that records log lines, kv entries and model requests,
    /// enforces its capability set and replays one canned model reply per
    /// call.
    #[derive(Debug)]
    struct RecordingContext {
        capabilities: Vec<Capability>,
        logs: Vec<(LogLevel, String)>,
        kv: BTreeMap<String, Vec<u8>>,
        requests: Vec<Value>,
        model_replies: VecDeque<Value>,
        model_error: Option<PluginError>,
        kv_set_error: Option<PluginError>,
        /// Roles `list_services` publishes — the host's catalog answer.
        service_names: Vec<String>,
        /// Every non-model bridge call, as `(service, tool)`.
        service_calls: Vec<(String, String)>,
    }

    impl RecordingContext {
        /// A context granted everything the agent manifest asks for,
        /// ready to replay `replies` — one per expected model call.
        fn granted(replies: Vec<Value>) -> Self {
            Self {
                capabilities: vec![
                    Capability::Log,
                    Capability::Kv,
                    Capability::Service("*".to_owned()),
                ],
                logs: Vec::new(),
                kv: BTreeMap::new(),
                requests: Vec::new(),
                model_replies: replies.into(),
                model_error: None,
                kv_set_error: None,
                service_names: Vec::new(),
                service_calls: Vec::new(),
            }
        }

        /// Fail every `call_service` with `error`.
        fn with_model_error(mut self, error: PluginError) -> Self {
            self.model_error = Some(error);
            self
        }

        /// Fail every `kv_set` with `error`.
        fn with_kv_set_error(mut self, error: PluginError) -> Self {
            self.kv_set_error = Some(error);
            self
        }

        /// Publish `names` from `list_services` (the host's catalog).
        fn with_services(mut self, names: &[&str]) -> Self {
            self.service_names = names.iter().map(|name| name.to_string()).collect();
            self
        }
    }

    impl Context for RecordingContext {
        fn capabilities(&self) -> &[Capability] {
            &self.capabilities
        }

        fn log(&mut self, level: LogLevel, message: &str) -> Result<(), PluginError> {
            self.require(&Capability::Log)?;
            self.logs.push((level, message.to_string()));
            Ok(())
        }

        fn kv_get(&mut self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
            self.require(&Capability::Kv)?;
            Ok(self.kv.get(key).cloned())
        }

        fn kv_set(&mut self, key: &str, value: &[u8]) -> Result<(), PluginError> {
            self.require(&Capability::Kv)?;
            if let Some(error) = &self.kv_set_error {
                return Err(error.clone());
            }
            self.kv.insert(key.to_string(), value.to_vec());
            Ok(())
        }

        fn call_service(
            &mut self,
            service: &str,
            tool: &str,
            input: &[u8],
        ) -> Result<Vec<u8>, PluginError> {
            if service != "model" || tool != "model.chat" {
                // Every other service is `tool_call`'s target: record it,
                // fail it when the test asked for one, answer the
                // `*.tools.list` convention from the canned catalog, and
                // otherwise echo the call so assertions can read it back.
                self.service_calls
                    .push((service.to_string(), tool.to_string()));
                if let Some(error) = &self.model_error {
                    return Err(error.clone());
                }
                if tool.ends_with(".tools.list") {
                    return Ok(serde_json::to_vec(&json!({
                        "tools": [{"name": "demo.read", "description": "canned"}]
                    }))
                    .expect("encoding the canned tool list"));
                }
                let input_value: Value = if input.is_empty() {
                    Value::Null
                } else {
                    serde_json::from_slice(input).unwrap_or(Value::Null)
                };
                return Ok(serde_json::to_vec(&json!({
                    "service": service,
                    "tool": tool,
                    "input": input_value,
                }))
                .expect("encoding the canned service answer"));
            }
            let request: Value =
                serde_json::from_slice(input).map_err(|error| PluginError::Host {
                    operation: "call_service",
                    message: format!("the model request is not JSON: {error}"),
                })?;
            self.requests.push(request);
            if let Some(error) = &self.model_error {
                return Err(error.clone());
            }
            let reply = self
                .model_replies
                .pop_front()
                .expect("unexpected extra model call");
            serde_json::to_vec(&reply).map_err(|error| PluginError::Host {
                operation: "call_service",
                message: format!("encoding the canned reply: {error}"),
            })
        }

        fn list_services(&mut self) -> Result<Vec<String>, PluginError> {
            Ok(self.service_names.clone())
        }

        fn http(&mut self, _request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
            Err(PluginError::PermissionDenied {
                capability: "http".to_string(),
            })
        }

        fn secret(&mut self, _name: &str) -> Result<Secret, PluginError> {
            Err(PluginError::PermissionDenied {
                capability: "secrets".to_string(),
            })
        }

        fn spawn(&mut self, request: SpawnRequest<'_>) -> Result<SpawnResult, PluginError> {
            Err(PluginError::ApprovalDenied {
                action: request.program.to_string(),
            })
        }
    }

    /// A plugin whose context replays `replies`, one per model call.
    fn plugin(replies: Vec<Value>) -> AgentPlugin<RecordingContext> {
        AgentPlugin::new(RecordingContext::granted(replies))
    }

    /// A direct answer as the model would send it.
    fn direct_answer(content: &str) -> Value {
        json!({"choices": [{"message": {"role": "assistant", "content": content}}]})
    }

    /// An assistant round that asks for `name(arguments)`.
    fn tool_call_round(id: &str, name: &str, arguments: &str) -> Value {
        json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
            {"id": id, "type": "function", "function": {"name": name, "arguments": arguments}}
        ]}}]})
    }

    #[test]
    fn a_direct_answer_stops_after_one_model_round() {
        let mut plugin = plugin(vec![direct_answer("Hello!")]);
        let output = plugin
            .call("agent.run", br#"{"task":"greet me"}"#)
            .expect("run");
        let value: Value = serde_json::from_slice(&output).expect("output json");
        assert_eq!(value["answer"], json!("Hello!"));
        assert_eq!(value["stopped"], json!("done"));
        assert_eq!(value["steps"], json!([]));
        assert_eq!(value["session_id"], Value::Null);
        assert_eq!(plugin.context.requests.len(), 1);
        assert_eq!(
            plugin.context.requests[0]["messages"][0]["content"],
            json!(SYSTEM_PROMPT)
        );
        assert_eq!(
            plugin.context.requests[0]["messages"][1]["content"],
            json!("greet me")
        );
        assert!(
            plugin.context.requests[0].get("model").is_none(),
            "without a selected model the provider keeps its own default"
        );
    }

    #[test]
    fn the_selected_model_is_forwarded_to_every_model_round() {
        let mut plugin = plugin(vec![
            tool_call_round("call_1", "memory_set", r#"{"key":"mood","value":"sunny"}"#),
            direct_answer("sunny"),
        ]);
        let output = plugin
            .call(
                "agent.run",
                br#"{"task":"remember the mood","session_id":"s1","model":"deepseek-v4.1-flash-free"}"#,
            )
            .expect("run");
        let value: Value = serde_json::from_slice(&output).expect("output json");
        assert_eq!(value["answer"], json!("sunny"));
        assert_eq!(plugin.context.requests.len(), 2);
        assert!(
            plugin
                .context
                .requests
                .iter()
                .all(|request| request["model"] == json!("deepseek-v4.1-flash-free")),
            "the selected model reaches every round: {:?}",
            plugin.context.requests
        );
    }

    #[test]
    fn a_direct_answer_in_the_model_service_contract_is_read() {
        // The host's model.chat contract is `{content, tool_calls, ...}`
        // (zenproxy / model-openai), not raw OpenAI `choices[0].message`.
        let mut plugin = plugin(vec![json!({"content": "Hello!", "tool_calls": null})]);
        let output = plugin
            .call("agent.run", br#"{"task":"greet me"}"#)
            .expect("run");
        let value: Value = serde_json::from_slice(&output).expect("output json");
        assert_eq!(value["answer"], json!("Hello!"));
        assert_eq!(value["stopped"], json!("done"));
        assert_eq!(value["steps"], json!([]));
        assert_eq!(plugin.context.requests.len(), 1);
    }

    #[test]
    fn a_tool_call_in_the_model_service_contract_runs_and_echoes() {
        let mut plugin = plugin(vec![
            json!({
                "content": null,
                "tool_calls": [{
                    "id": "call_1",
                    "function": {"name": "memory_set", "arguments": "{\"key\":\"mood\",\"value\":\"sunny\"}"}
                }]
            }),
            json!({"content": "sunny", "tool_calls": null}),
        ]);
        let output = plugin
            .call(
                "agent.run",
                br#"{"task":"remember the mood","session_id":"s1"}"#,
            )
            .expect("run");
        let value: Value = serde_json::from_slice(&output).expect("output json");
        assert_eq!(value["answer"], json!("sunny"));
        assert_eq!(value["stopped"], json!("done"));
        assert_eq!(value["steps"].as_array().expect("steps").len(), 1);
        assert_eq!(value["steps"][0]["results"][0], json!({"ok": true}));
    }

    #[test]
    fn a_tool_round_trip_executes_and_echoes_the_result() {
        let mut plugin = plugin(vec![
            tool_call_round("call_1", "memory_set", r#"{"key":"mood","value":"sunny"}"#),
            direct_answer("sunny"),
        ]);
        let output = plugin
            .call(
                "agent.run",
                br#"{"task":"remember the mood","session_id":"s1"}"#,
            )
            .expect("run");
        let value: Value = serde_json::from_slice(&output).expect("output json");
        assert_eq!(value["answer"], json!("sunny"));
        assert_eq!(value["stopped"], json!("done"));
        assert_eq!(value["steps"].as_array().expect("steps").len(), 1);
        assert_eq!(
            value["steps"][0]["tool_calls"][0]["arguments"],
            json!({"key": "mood", "value": "sunny"})
        );
        assert_eq!(value["steps"][0]["results"][0], json!({"ok": true}));

        // The memory tool wrote into the namespaced kv key.
        assert_eq!(
            plugin
                .context
                .kv
                .get("agent:mem:s1:mood")
                .map(Vec::as_slice),
            Some(b"sunny".as_slice()),
        );

        // The second request echoes the assistant call and answers it.
        assert_eq!(plugin.context.requests.len(), 2);
        let messages = plugin.context.requests[1]["messages"]
            .as_array()
            .expect("messages");
        let assistant = messages
            .iter()
            .find(|message| message["role"] == "assistant" && message["tool_calls"].is_array())
            .expect("an assistant message with tool_calls");
        let tool_message = messages
            .iter()
            .find(|message| message["role"] == "tool")
            .expect("a tool result message");
        assert_eq!(
            tool_message["tool_call_id"],
            assistant["tool_calls"][0]["id"]
        );
        assert!(
            tool_message["content"].is_string(),
            "the tool content is a JSON string"
        );
        let content: Value =
            serde_json::from_str(tool_message["content"].as_str().expect("string content"))
                .expect("result json");
        assert_eq!(content, json!({"ok": true}));

        // The whole conversation was persisted for the next run: system,
        // user, the assistant's tool call, the tool result and finally
        // the assistant's answer (round two persisted it too).
        let session: Value = serde_json::from_slice(
            plugin
                .context
                .kv
                .get("agent:session:s1")
                .expect("persisted session"),
        )
        .expect("session json");
        assert_eq!(session.as_array().expect("messages").len(), 5);
    }

    #[test]
    fn an_unknown_tool_call_is_an_error_result_not_a_crash() {
        let mut plugin = plugin(vec![
            tool_call_round("call_x", "no.such.tool", "{}"),
            direct_answer("fine"),
        ]);
        let output = plugin
            .call("agent.run", br#"{"task":"try something"}"#)
            .expect("run");
        let value: Value = serde_json::from_slice(&output).expect("output json");
        assert_eq!(value["stopped"], json!("done"));
        assert_eq!(value["answer"], json!("fine"));
        assert_eq!(value["steps"].as_array().expect("steps").len(), 1);

        let messages = plugin.context.requests[1]["messages"]
            .as_array()
            .expect("messages");
        let tool_message = messages
            .iter()
            .find(|message| message["role"] == "tool")
            .expect("a tool result message");
        let content = tool_message["content"].as_str().expect("string content");
        assert!(
            content.contains("unknown tool"),
            "the model sees the refusal: {content}"
        );
    }

    #[test]
    fn the_step_budget_stops_a_loop_that_never_answers() {
        let mut plugin = plugin(vec![
            tool_call_round("call_1", "no.such.tool", "{}"),
            tool_call_round("call_2", "no.such.tool", "{}"),
        ]);
        let output = plugin
            .call("agent.run", br#"{"task":"loop forever","max_steps":2}"#)
            .expect("run");
        let value: Value = serde_json::from_slice(&output).expect("output json");
        assert_eq!(value["stopped"], json!("max_steps"));
        assert_eq!(value["answer"], Value::Null);
        assert_eq!(plugin.context.requests.len(), 2);
        assert_eq!(value["steps"].as_array().expect("steps").len(), 2);
    }

    #[test]
    fn a_session_resumes_the_messages_of_the_previous_run() {
        let mut plugin = plugin(vec![
            direct_answer("first answer"),
            direct_answer("second answer"),
        ]);
        let first = plugin
            .call("agent.run", br#"{"task":"first task","session_id":"s1"}"#)
            .expect("first run");
        let first: Value = serde_json::from_slice(&first).expect("first output");
        assert_eq!(first["answer"], json!("first answer"));

        plugin
            .call("agent.run", br#"{"task":"second task","session_id":"s1"}"#)
            .expect("second run");
        assert_eq!(plugin.context.requests.len(), 2);
        let messages = plugin.context.requests[1]["messages"]
            .as_array()
            .expect("messages");
        // The previous run's whole conversation plus the new user turn.
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0]["content"], json!(SYSTEM_PROMPT));
        assert_eq!(messages[1]["content"], json!("first task"));
        assert_eq!(messages[2]["content"], json!("first answer"));
        assert_eq!(messages[3]["role"], json!("user"));
        assert_eq!(messages[3]["content"], json!("second task"));
    }

    #[test]
    fn a_missing_or_non_string_task_is_invalid_input() {
        let mut plugin = plugin(Vec::new());
        let error = plugin
            .call("agent.run", b"{}")
            .expect_err("task is required");
        assert!(
            matches!(error, PluginError::InvalidInput { ref tool, .. } if tool == "agent.run"),
            "got {error:?}"
        );

        let error = plugin
            .call("agent.run", br#"{"task":42}"#)
            .expect_err("task must be a string");
        assert!(
            matches!(error, PluginError::InvalidInput { .. }),
            "got {error:?}"
        );

        let error = plugin
            .call("agent.run", b"not json")
            .expect_err("input must be JSON");
        assert!(
            matches!(error, PluginError::InvalidInput { .. }),
            "got {error:?}"
        );
        assert!(plugin.context.requests.is_empty());
    }

    #[test]
    fn a_model_bridge_error_stops_the_turn() {
        let mut plugin = AgentPlugin::new(RecordingContext::granted(Vec::new()).with_model_error(
            PluginError::Host {
                operation: "call_service",
                message: "the model bridge is down".to_owned(),
            },
        ));
        let error = plugin
            .call("agent.run", br#"{"task":"anything"}"#)
            .expect_err("the error must propagate");
        assert!(
            matches!(
                &error,
                PluginError::Host {
                    operation: "call_service",
                    ..
                }
            ),
            "got {error:?}"
        );
        assert!(
            error.to_string().contains("the model bridge is down"),
            "{error}"
        );
        assert_eq!(plugin.context.requests.len(), 1);
    }

    #[test]
    fn the_manifest_declares_the_agent_identity() {
        let manifest = AgentPlugin::<RecordingContext>::manifest();
        assert_eq!(manifest.id.as_str(), "agent");
        assert_eq!(manifest.name, "Agent loop");
        assert_eq!(manifest.version.to_string(), "0.1.2");
        assert!(manifest.provides.is_empty());
        assert_eq!(manifest.requires.len(), 2);
        assert!(manifest.requires.contains_key("storage"));
        assert!(manifest.requires.contains_key("model"));
        let one = "1.0.0".parse().expect("static version");
        assert!(manifest.requires["storage"].matches(&one));
        assert!(manifest.requires["model"].matches(&one));
        assert_eq!(
            manifest.capabilities,
            [
                Capability::Log,
                Capability::Kv,
                Capability::Service("*".to_owned()),
            ]
            .into_iter()
            .collect::<BTreeSet<_>>()
        );
        assert!(manifest.signature.is_none());
        assert!(manifest.host_min.is_none());
    }

    #[test]
    fn plugin_toml_matches_the_manifest() {
        #[derive(serde::Deserialize)]
        struct PluginToml {
            id: String,
            name: String,
            version: String,
            capabilities: Vec<String>,
            requires: BTreeMap<String, String>,
        }

        let text =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml")).unwrap();
        let file: PluginToml = toml::from_str(&text).unwrap();
        let manifest: Manifest = AgentPlugin::<RecordingContext>::manifest();

        assert_eq!(file.id, manifest.id.as_str());
        assert_eq!(file.name, manifest.name);
        assert_eq!(file.version, manifest.version.to_string());
        // Both sides sorted: `plugin.toml` lists the capabilities in the
        // order the spec writes them, the manifest in `Capability` order.
        let mut from_file = file.capabilities;
        from_file.sort();
        let mut from_manifest: Vec<String> = manifest
            .capabilities
            .iter()
            .map(|capability| capability.to_string())
            .collect();
        from_manifest.sort();
        assert_eq!(from_file, from_manifest);
        let manifest_requires: BTreeMap<String, String> = manifest
            .requires
            .iter()
            .map(|(name, requirement)| (name.clone(), requirement.to_string()))
            .collect();
        assert_eq!(file.requires, manifest_requires);
    }

    #[test]
    fn the_tool_requires_a_task_and_is_namespaced() {
        let names: Vec<&str> = TOOLS.iter().map(|tool| tool.name).collect();
        assert!(
            names.contains(&"agent.run"),
            "agent.run must be exposed, got {names:?}"
        );
        let run = TOOLS
            .iter()
            .find(|tool| tool.name == "agent.run")
            .expect("agent.run");
        let schema: Value =
            serde_json::from_str(run.input_schema.expect("a schema")).expect("schema json");
        assert_eq!(schema["required"], json!(["task"]));
        assert!(schema["properties"]["task"].is_object());
    }

    #[test]
    fn tools_list_returns_every_tool() {
        // The host's bridge builds its routing index from this list: an entry
        // missing here means the tool cannot be reached over POST /call.
        let mut plugin = plugin(vec![direct_answer("ok")]);
        let output = plugin.call("agent.tools.list", b"{}").expect("tools.list");
        let parsed: Value = serde_json::from_slice(&output).expect("json");
        let names: Vec<&str> = parsed["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .map(|tool| tool["name"].as_str().expect("tool name"))
            .collect();
        assert!(names.contains(&"agent.run"));
        assert!(names.contains(&"agent.tools.list"));
    }

    #[test]
    fn the_model_is_offered_the_whole_registry() {
        let mut plugin = plugin(vec![direct_answer("ok")]);
        plugin.call("agent.run", br#"{"task":"hi"}"#).expect("run");
        let tools = plugin.context.requests[0]["tools"]
            .as_array()
            .expect("tools");
        let names: Vec<&str> = tools
            .iter()
            .map(|tool| tool["function"]["name"].as_str().expect("tool name"))
            .collect();
        assert_eq!(
            names,
            ["memory_set", "memory_get", "tool_call", "tool_list"]
        );
    }

    #[test]
    fn a_refused_kv_write_stops_the_turn() {
        let mut plugin = AgentPlugin::new(
            RecordingContext::granted(vec![tool_call_round(
                "call_1",
                "memory_set",
                r#"{"key":"mood","value":"sunny"}"#,
            )])
            .with_kv_set_error(PluginError::Host {
                operation: "kv_set",
                message: "storage is read-only".to_owned(),
            }),
        );
        let error = plugin
            .call("agent.run", br#"{"task":"remember the mood"}"#)
            .expect_err("the kv error must propagate");
        assert!(
            matches!(
                &error,
                PluginError::Host {
                    operation: "kv_set",
                    ..
                }
            ),
            "got {error:?}"
        );
        assert_eq!(plugin.context.requests.len(), 1);
        assert!(plugin.context.kv.is_empty());
    }

    #[test]
    fn the_memory_tools_round_trip_through_the_registry() {
        let mut plugin = plugin(vec![
            tool_call_round("call_1", "memory_set", r#"{"key":"mood","value":"sunny"}"#),
            tool_call_round("call_2", "memory_get", r#"{"key":"mood"}"#),
            direct_answer("sunny"),
        ]);
        let output = plugin
            .call(
                "agent.run",
                br#"{"task":"remember and read back the mood"}"#,
            )
            .expect("run");
        let value: Value = serde_json::from_slice(&output).expect("output json");
        assert_eq!(value["stopped"], json!("done"));
        assert_eq!(value["answer"], json!("sunny"));
        assert_eq!(value["steps"].as_array().expect("steps").len(), 2);
        assert_eq!(value["steps"][1]["results"][0], json!({"value": "sunny"}));
        // No session id, so the memory lives under the default namespace.
        assert!(plugin.context.kv.contains_key("agent:mem:default:mood"));
    }

    #[test]
    fn tool_call_reaches_any_service_and_returns_its_answer() {
        let mut context = RecordingContext::granted(vec![]);
        let value = run_tool(
            &mut context,
            "s1",
            "tool_call",
            &json!({
                "service": "store",
                "tool": "store.products.create",
                "input": {"name": "کاپشن"},
            }),
        )
        .expect("tool_call");
        assert_eq!(value["service"], json!("store"));
        assert_eq!(value["tool"], json!("store.products.create"));
        assert_eq!(value["input"], json!({"name": "کاپشن"}));
        assert_eq!(
            context.service_calls,
            vec![("store".to_string(), "store.products.create".to_string())]
        );
    }

    #[test]
    fn tool_call_turns_a_bridge_failure_into_a_result_the_model_reads() {
        let mut context = RecordingContext::granted(vec![]).with_model_error(PluginError::Host {
            operation: "call_service",
            message: "no installed plugin provides the service `store`".to_string(),
        });
        let value = run_tool(
            &mut context,
            "s1",
            "tool_call",
            &json!({"service": "store", "tool": "store.products.list"}),
        )
        .expect("tool_call");
        assert!(
            value["error"]
                .as_str()
                .expect("error text")
                .contains("no installed plugin provides the service")
        );
    }

    #[test]
    fn tool_call_refuses_a_missing_service_or_tool() {
        let mut context = RecordingContext::granted(vec![]);
        let no_tool = run_tool(
            &mut context,
            "s1",
            "tool_call",
            &json!({"service": "store"}),
        )
        .expect("arg error");
        assert!(no_tool["error"].as_str().expect("error").contains("tool"));
        let no_service = run_tool(
            &mut context,
            "s1",
            "tool_call",
            &json!({"tool": "logs.read"}),
        )
        .expect("arg error");
        assert!(
            no_service["error"]
                .as_str()
                .expect("error")
                .contains("service")
        );
        assert!(context.service_calls.is_empty());
    }

    #[test]
    fn tool_list_reports_the_services_and_their_tools() {
        let mut context = RecordingContext::granted(vec![]).with_services(&["store", "logs"]);
        let value = run_tool(&mut context, "s1", "tool_list", &json!({})).expect("tool_list");
        assert_eq!(value["services"]["store"], json!(["demo.read"]));
        assert_eq!(value["services"]["logs"], json!(["demo.read"]));
        assert_eq!(context.service_calls.len(), 2);
    }

    #[test]
    fn the_system_prompt_carries_the_live_catalog() {
        let mut plugin = plugin(vec![direct_answer("done")]);
        plugin.context.service_names = vec!["store".to_string()];
        let output = plugin
            .call("agent.run", br#"{"task":"inspect"}"#)
            .expect("run");
        let value: Value = serde_json::from_slice(&output).expect("output json");
        assert_eq!(value["answer"], json!("done"));
        let system = plugin.context.requests[0]["messages"][0]["content"]
            .as_str()
            .expect("system text");
        assert!(system.contains("tool_call"));
        assert!(system.contains("- store: demo.read"));
        // The catalog line came from the bridge, not a hardcode.
        assert!(
            plugin
                .context
                .service_calls
                .contains(&("store".to_string(), "store.tools.list".to_string()))
        );
    }

    #[test]
    fn a_resumed_session_gets_its_stored_prompt_replaced_by_the_fresh_catalog() {
        let mut plugin = plugin(vec![direct_answer("one"), direct_answer("two")]);
        plugin.context.service_names = vec!["store".to_string()];
        plugin
            .call("agent.run", br#"{"task":"first","session_id":"s1"}"#)
            .expect("first run");
        plugin.context.service_names = vec!["fs".to_string()];
        plugin
            .call("agent.run", br#"{"task":"second","session_id":"s1"}"#)
            .expect("second run");
        let messages = plugin.context.requests[1]["messages"]
            .as_array()
            .expect("messages");
        let systems: Vec<&str> = messages
            .iter()
            .filter(|message| message["role"] == "system")
            .filter_map(|message| message["content"].as_str())
            .collect();
        // Exactly one system line — replaced, never stacked.
        assert_eq!(systems.len(), 1);
        assert!(systems[0].contains("- fs: demo.read"));
        assert!(!systems[0].contains("- store:"));
    }
}
