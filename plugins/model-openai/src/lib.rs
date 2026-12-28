//! # model-openai
//!
//! WASM plugin for the Extism runtime that forwards chat completion requests
//! to the OpenAI API. It provides the `model` service (version `1.0.0`) that
//! other plugins reach through the host's service bridge, and asks for
//! `log`, `secrets` (the `openai_api_key` bearer token) and
//! `http:api.openai.com`. It exposes one tool, `model.chat`, which takes a
//! [`ChatCompletionRequest`]-shaped JSON object and returns
//! `{"content": ..., "tool_calls": [...], "usage": {...}}`.
//!
//! The plugin logic ([`ModelPlugin`]) is ordinary Rust, so it runs natively in
//! unit tests with a recording [`Context`]; the HTTP call goes through
//! [`Context::http`], never through a network crate. The Extism entry points
//! (`plugin_manifest`, `plugin_load`, `plugin_start`, `plugin_stop`,
//! `plugin_call`) live in the private `abi` module and are compiled only for
//! wasm targets; the ABI they implement is documented in `plugin_sdk::wasm`.
//!
//! Build the artifact with:
//!
//! ```text
//! cd plugins/model-openai
//! cargo build --target wasm32-wasip1 --release
//! ```
//!
//! which writes `plugins/model-openai/target/wasm32-wasip1/release/model_openai.wasm`
//! (the plugin's `.cargo/config.toml` keeps the target directory local; from
//! the workspace root the artifact lands in the workspace `target/`).

#![deny(missing_docs)]

use std::collections::{BTreeMap, BTreeSet};

use kernel::{Capability, Manifest, PluginId};
use plugin_sdk::{
    Context, HttpMethod, HttpRequest, LogLevel, Plugin, PluginError, Tool, unsupported,
};
use semver::Version;
use serde::{Deserialize, Serialize};

#[cfg(target_family = "wasm")]
mod abi;

/// Model used when the input omits `model`.
pub const DEFAULT_MODEL: &str = "gpt-4o-mini";

/// API root a fresh install talks to. A configured Base URL stored under
/// [`BASE_URL_KEY`] overrides it; [`chat`] appends `/chat/completions`.
pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

/// KV key holding the configured API root — scheme, host, optional port and
/// path, no trailing slash and no `/chat/completions`.
pub const BASE_URL_KEY: &str = "model:base_url";

/// KV key holding the configured default model id.
pub const MODEL_KEY: &str = "model:id";

/// KV key holding the display name the Providers page shows for this
/// provider.
pub const NAME_KEY: &str = "model:name";

/// KV key holding the models the operator ticked in the extract popup, as a
/// JSON array of ids. Absent means "just the default".
pub const MODELS_KEY: &str = "model:list";

/// KV key holding the default sampling temperature, as text. Absent means
/// "whatever the caller sends, or nothing at all".
pub const TEMPERATURE_KEY: &str = "model:temperature";

/// KV key holding the default reply-token ceiling, as text.
pub const MAX_TOKENS_KEY: &str = "model:max_tokens";

/// KV key holding the running token totals as one JSON object.
///
/// `model.chat` adds to it after every response that carries `usage`, and
/// `model.usage` reads it back for the composer's token popover. One key
/// rather than five: the numbers are only ever read and written together,
/// and a single atomic read-modify-write keeps concurrent turns from
/// losing an increment.
pub const USAGE_KEY: &str = "usage:totals";

/// Name of the host secret holding the OpenAI API key.
pub const API_KEY_SECRET: &str = "openai_api_key";

/// Tools this plugin exposes.
pub const TOOLS: &[Tool] = &[
    Tool::with_schema(
        "model.chat",
        "Send a chat completion request to the OpenAI API and return the assistant's reply.",
        r#"{"type":"object","properties":{"model":{"type":"string","description":"Model id; defaults to gpt-4o-mini."},"messages":{"type":"array","description":"The conversation so far.","items":{"type":"object","properties":{"role":{"type":"string","enum":["system","user","assistant","tool"]},"content":{"type":"string"},"tool_call_id":{"type":"string"},"tool_calls":{"type":"array","items":{"type":"object","properties":{"id":{"type":"string"},"function":{"type":"object","properties":{"name":{"type":"string"},"arguments":{"type":"string"}}},"type":"function"}}}},"required":["role","content"]}},"temperature":{"type":"number","description":"Sampling temperature, 0..=2."},"max_tokens":{"type":"integer","description":"Upper bound on reply tokens."},"tools":{"type":"array","description":"Tools the model may call, in OpenAI's function-tool shape; replies come back as tool_calls."}},"required":["messages"]}"#,
    ),
    Tool::with_schema(
        "model.configure",
        "Store this provider's Base URL and default model id. Omitted fields are left unchanged.",
        r#"{"type":"object","properties":{"base_url":{"type":"string","description":"API root, e.g. https://api.openai.com/v1 — scheme and host, no /chat/completions."},"model":{"type":"string","description":"Default model id."}}}"#,
    ),
    Tool::with_schema(
        "model.tools.list",
        "List the tools this plugin exposes, so a UI can render them without hardcoding.",
        r#"{"type":"object","properties":{}}"#,
    ),
    Tool::with_schema(
        "model.list_models",
        "Fetch the model ids the configured endpoint offers, so a provider's model list can be extracted.",
        r#"{"type":"object","properties":{}}"#,
    ),
    Tool::with_schema(
        "proxy.models",
        "List the model ids this provider offers.",
        r#"{"type":"object","properties":{}}"#,
    ),
    Tool::with_schema(
        "model.usage",
        "Cumulative token usage across every chat this provider served: prompt, completion, cache hits, total, request count and the last prompt size. Zeros until the first chat. Output: {\"prompt_tokens\":N,\"completion_tokens\":N,\"cached_tokens\":N,\"total_tokens\":N,\"requests\":N,\"last_prompt_tokens\":N}.",
        r#"{"type":"object","properties":{}}"#,
    ),
];

/// Model ids out of a `/models` response: OpenAI's `{"data":[{"id":…}]}`
/// or a gateway's `{"models":["…"]}`. Anything else yields no ids, which
/// the caller reports as an error rather than an empty success.
fn model_ids(value: &serde_json::Value) -> Vec<String> {
    let collect = |items: &[serde_json::Value]| -> Vec<String> {
        items
            .iter()
            .filter_map(|item| {
                item.get("id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
                    .or_else(|| item.as_str().map(str::to_string))
            })
            .collect()
    };
    if let Some(items) = value.get("data").and_then(serde_json::Value::as_array) {
        return collect(items);
    }
    if let Some(items) = value.get("models").and_then(serde_json::Value::as_array) {
        return collect(items);
    }
    Vec::new()
}

/// Every tool above, as `{"tools":[…]}` — what `model.tools.list` returns so
/// a UI can render the catalog without hardcoding it.
pub fn tools_list() -> Vec<u8> {
    let tools: Vec<serde_json::Value> = TOOLS
        .iter()
        .map(|tool| {
            serde_json::json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": tool.input_schema,
            })
        })
        .collect();
    serde_json::to_vec(&serde_json::json!({ "tools": tools })).unwrap_or_else(|_| b"{}".to_vec())
}

/// One message of the conversation, modelled on `async-openai`'s types.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    /// Who is speaking: `system`, `user`, `assistant` or `tool`.
    pub role: String,
    /// What they said.
    pub content: String,
    /// Set on `role: "tool"` messages: the id of the call being answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Set on `assistant` messages that requested tool calls, so the model
    /// sees its own requests echoed back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
}

/// The `model.chat` input and the body sent to the OpenAI API.
///
/// `model` is optional in the input: a missing value becomes
/// [`DEFAULT_MODEL`]. `messages` is required; `temperature`, `max_tokens`
/// and `tools` are optional and are omitted from the wire body when absent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatCompletionRequest {
    /// Model id; defaults to [`DEFAULT_MODEL`] when omitted.
    #[serde(default = "default_model")]
    pub model: String,
    /// The conversation so far.
    pub messages: Vec<ChatMessage>,
    /// Sampling temperature, `0..=2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    /// Upper bound on reply tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Tools the model may call, in OpenAI's function-tool shape
    /// (`{"type":"function","function":{...}}`), passed through verbatim;
    /// the replies come back as `tool_calls` on the assistant message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<serde_json::Value>>,
}

/// The default model for an input that omits `model`.
fn default_model() -> String {
    DEFAULT_MODEL.to_string()
}

/// An assistant turn inside [`Choice`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AssistantMessage {
    /// The reply text, `null` when the model only called tools.
    #[serde(default)]
    pub content: Option<String>,
    /// Tools the model asked the host to run.
    #[serde(default)]
    pub tool_calls: Option<Vec<ToolCall>>,
}

/// One requested function call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    /// Identifier the host echoes back in the tool result.
    #[serde(default)]
    pub id: String,
    /// What to call.
    pub function: FunctionCall,
}

/// The name and JSON-encoded arguments of a tool call.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FunctionCall {
    /// Tool name.
    pub name: String,
    /// Arguments as a JSON string, as OpenAI sends them.
    pub arguments: String,
}

/// One alternative the model produced.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Choice {
    /// The assistant message of this alternative.
    #[serde(default)]
    pub message: AssistantMessage,
    /// Why generation stopped (`stop`, `length`, `tool_calls`, ...).
    #[serde(default)]
    pub finish_reason: Option<String>,
}

/// Token accounting, passed through when the API reports it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Usage {
    /// Tokens in the prompt.
    #[serde(default)]
    pub prompt_tokens: Option<u32>,
    /// Tokens in the completion.
    #[serde(default)]
    pub completion_tokens: Option<u32>,
    /// Tokens in prompt plus completion.
    #[serde(default)]
    pub total_tokens: Option<u32>,
    /// Prompt breakdown the API reports, when it does (cache hits live here).
    #[serde(default)]
    pub prompt_tokens_details: Option<PromptTokensDetails>,
}

/// Per-prompt details: how many of the prompt tokens were cache hits.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PromptTokensDetails {
    /// Prompt tokens served from the provider's prompt cache.
    #[serde(default)]
    pub cached_tokens: Option<u32>,
}

/// The running token totals this provider has served, persisted in
/// [`USAGE_KEY`] and returned by `model.usage` / `GET /usage`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UsageTotals {
    /// Sum of prompt tokens over every chat.
    #[serde(default)]
    pub prompt_tokens: u64,
    /// Sum of completion tokens over every chat.
    #[serde(default)]
    pub completion_tokens: u64,
    /// Sum of cache-hit prompt tokens over every chat.
    #[serde(default)]
    pub cached_tokens: u64,
    /// Sum of total tokens over every chat.
    #[serde(default)]
    pub total_tokens: u64,
    /// How many chats reported usage.
    #[serde(default)]
    pub requests: u64,
    /// Prompt size of the most recent chat (the composer's context row).
    #[serde(default)]
    pub last_prompt_tokens: u64,
}

/// What the OpenAI API answers with. Unknown fields are ignored, so a newer
/// response shape still parses.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ChatCompletionResponse {
    /// The alternatives, in the API's order.
    #[serde(default)]
    pub choices: Vec<Choice>,
    /// Token usage, when the API reports it.
    #[serde(default)]
    pub usage: Option<Usage>,
}

/// The `model.chat` output: `content` and `tool_calls` always present (as
/// `null` when absent), `usage` only when the API reported it.
#[derive(Debug, Serialize)]
struct ChatOutput {
    /// The assistant reply text.
    content: Option<String>,
    /// Tools the model asked the host to run.
    tool_calls: Option<Vec<ToolCall>>,
    /// Token usage, skipped when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<Usage>,
}

/// The OpenAI model plugin.
///
/// `C` is the [`Context`] the plugin reads its secret and performs its HTTP
/// call through. In WASM it is the Extism host adapter; in tests it is a
/// recording double. The lifecycle hooks use the context the host passes in,
/// while [`Plugin::call`] (which receives no context) uses the one the plugin
/// owns.
#[derive(Debug, Clone, Copy, Default)]
pub struct ModelPlugin<C> {
    context: C,
}

impl<C> ModelPlugin<C> {
    /// Wrap a context.
    pub fn new(context: C) -> Self {
        Self { context }
    }
}

impl<C: Context> ModelPlugin<C> {
    /// The saved API root, without a trailing slash, or [`DEFAULT_BASE_URL`].
    ///
    /// An unreadable KV (the `Kv` capability was not granted) falls back to
    /// the default rather than failing the call: talking to the stock
    /// endpoint is still a working configuration, and `chat` reports the real
    /// problem — the API key — on its own.
    pub fn base_url(&mut self) -> String {
        self.context
            .kv_get(BASE_URL_KEY)
            .ok()
            .flatten()
            .map(|bytes| {
                String::from_utf8_lossy(&bytes)
                    .trim_end_matches('/')
                    .to_string()
            })
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string())
    }

    /// The saved default model id, or [`DEFAULT_MODEL`].
    pub fn model_id(&mut self) -> String {
        self.context
            .kv_get(MODEL_KEY)
            .ok()
            .flatten()
            .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_MODEL.to_string())
    }

    /// The full chat-completions endpoint for the configured Base URL.
    pub fn endpoint(&mut self) -> String {
        format!("{}/chat/completions", self.base_url())
    }

    /// Persist `base_url`, `model` and/or `name` and report the resulting
    /// config.
    ///
    /// Fields that are absent or `null` are left alone, so a UI can send only
    /// what the user edited. A Base URL must be an absolute http(s) URL — the
    /// `chat` call would otherwise produce a confusing host error later.
    pub fn configure(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        #[derive(Debug, Default, Deserialize)]
        struct ConfigureRequest {
            #[serde(default)]
            base_url: Option<String>,
            #[serde(default)]
            model: Option<String>,
            #[serde(default)]
            name: Option<String>,
            /// The ids ticked in the extract popup; an empty list clears the
            /// choice so [`model_choices`](Self::model_choices) falls back
            /// to the default model.
            #[serde(default)]
            models: Option<Vec<String>>,
            /// Default sampling temperature for `model.chat`. `null` or an
            /// absent field leaves the saved value alone.
            #[serde(default)]
            temperature: Option<f64>,
            /// Default reply-token ceiling for `model.chat`.
            #[serde(default)]
            max_tokens: Option<u32>,
        }

        let request: ConfigureRequest = serde_json::from_slice(input).map_err(|error| {
            PluginError::invalid_input(
                "model.configure",
                format!("expected base_url, model, name and/or models: {error}"),
            )
        })?;

        if let Some(base_url) = request.base_url.filter(|value| !value.trim().is_empty()) {
            let base_url = base_url.trim().trim_end_matches('/').to_string();
            if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
                return Err(PluginError::invalid_input(
                    "model.configure",
                    format!("base_url must start with http:// or https://, got {base_url:?}"),
                ));
            }
            self.context.kv_set(BASE_URL_KEY, base_url.as_bytes())?;
        }
        if let Some(model) = request.model.filter(|value| !value.trim().is_empty()) {
            self.context.kv_set(MODEL_KEY, model.trim().as_bytes())?;
        }
        if let Some(name) = request.name.filter(|value| !value.trim().is_empty()) {
            self.context.kv_set(NAME_KEY, name.trim().as_bytes())?;
        }
        if let Some(models) = request.models {
            let ids: Vec<String> = models
                .into_iter()
                .map(|id| id.trim().to_string())
                .filter(|id| !id.is_empty())
                .collect();
            let text = serde_json::to_string(&ids).map_err(|error| PluginError::Internal {
                message: format!("encoding the model list: {error}"),
            })?;
            self.context.kv_set(MODELS_KEY, text.as_bytes())?;
        }
        if let Some(temperature) = request.temperature {
            // The OpenAI range is 0..=2; refusing it here means the chat
            // never sends a value the upstream would reject.
            if !(0.0..=2.0).contains(&temperature) {
                return Err(PluginError::invalid_input(
                    "model.configure",
                    format!("temperature must be between 0 and 2, got {temperature}"),
                ));
            }
            self.context
                .kv_set(TEMPERATURE_KEY, temperature.to_string().as_bytes())?;
        }
        if let Some(max_tokens) = request.max_tokens {
            if max_tokens == 0 {
                return Err(PluginError::invalid_input(
                    "model.configure",
                    "max_tokens must be greater than 0",
                ));
            }
            self.context
                .kv_set(MAX_TOKENS_KEY, max_tokens.to_string().as_bytes())?;
        }

        self.config_json()
    }

    /// The saved default temperature, or `None` when none was set.
    pub fn temperature(&mut self) -> Option<f64> {
        self.context
            .kv_get(TEMPERATURE_KEY)
            .ok()
            .flatten()
            .and_then(|bytes| String::from_utf8_lossy(&bytes).parse().ok())
    }

    /// The saved default reply-token ceiling, or `None` when none was set.
    pub fn max_tokens(&mut self) -> Option<u32> {
        self.context
            .kv_get(MAX_TOKENS_KEY)
            .ok()
            .flatten()
            .and_then(|bytes| String::from_utf8_lossy(&bytes).parse().ok())
    }

    /// The current configuration, as [`configure`] returns it.
    ///
    /// `secret` names the Keystore entry this provider reads its API key
    /// from, so the UI can write the key straight to the Keystore instead of
    /// carrying it across the local HTTP bridge.
    pub fn config_json(&mut self) -> Result<Vec<u8>, PluginError> {
        let base_url = self.base_url();
        let model = self.model_id();
        let name = self.display_name();
        let models = self.model_choices();
        serde_json::to_vec(&serde_json::json!({
            "name": name,
            "base_url": base_url,
            "model": model,
            "models": models,
            "temperature": self.temperature(),
            "max_tokens": self.max_tokens(),
            "endpoint": format!("{base_url}/chat/completions"),
            "secret": API_KEY_SECRET,
        }))
        .map_err(|error| PluginError::Internal {
            message: format!("encoding the model configuration: {error}"),
        })
    }

    /// Fetch `{base_url}/models` with the stored API key — the "extract
    /// models" button in the Providers page.
    ///
    /// OpenAI answers `{"data":[{"id":…}]}` and some gateways answer
    /// `{"models":["…"]}`; both are accepted rather than rejecting a working
    /// endpoint over a shape difference.
    pub fn list_models(&mut self, _input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let url = format!("{}/models", self.base_url());
        let secret = self.context.secret(API_KEY_SECRET)?;
        let authorization = format!("Bearer {}", String::from_utf8_lossy(secret.expose()));
        let headers = [("Authorization", authorization.as_str())];
        let response = self.context.http(HttpRequest {
            method: HttpMethod::Get,
            url: &url,
            headers: &headers,
            body: b"",
        })?;

        if response.status != 200 {
            let snippet: String = String::from_utf8_lossy(&response.body)
                .chars()
                .take(200)
                .collect();
            return Err(PluginError::Host {
                operation: "GET /models",
                message: format!("status {} from {url}: {snippet}", response.status),
            });
        }

        let value: serde_json::Value =
            serde_json::from_slice(&response.body).map_err(|error| PluginError::Host {
                operation: "GET /models",
                message: format!("response was not JSON: {error}"),
            })?;
        let ids: Vec<String> = model_ids(&value);
        if ids.is_empty() {
            return Err(PluginError::Host {
                operation: "GET /models",
                message: format!("no model ids found in the response from {url}"),
            });
        }

        let models: Vec<serde_json::Value> = ids
            .iter()
            .map(|id| serde_json::json!({ "id": id, "name": id }))
            .collect();
        serde_json::to_vec(&serde_json::json!({ "models": models })).map_err(|error| {
            PluginError::Internal {
                message: format!("encoding the model list: {error}"),
            }
        })
    }

    /// The saved display name, or the plugin's own name.
    pub fn display_name(&mut self) -> String {
        self.context
            .kv_get(NAME_KEY)
            .ok()
            .flatten()
            .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "OpenAI".to_string())
    }

    /// The one model this provider offers, for `proxy.models`.
    pub fn proxy_models(&mut self, _input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let provider = "openai";
        let models: Vec<serde_json::Value> = self
            .model_choices()
            .into_iter()
            .map(|id| serde_json::json!({ "id": id, "name": id, "provider": provider }))
            .collect();
        serde_json::to_vec(&serde_json::json!({ "models": models })).map_err(|error| {
            PluginError::Internal {
                message: format!("encoding the model list: {error}"),
            }
        })
    }

    /// The models the operator ticked in the extract popup, or just the
    /// configured default when nothing has been extracted yet.
    pub fn model_choices(&mut self) -> Vec<String> {
        let stored = self
            .context
            .kv_get(MODELS_KEY)
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice::<Vec<String>>(&bytes).ok())
            .filter(|ids| !ids.is_empty());
        stored.unwrap_or_else(|| vec![self.model_id()])
    }

    /// Parse `input` as a [`ChatCompletionRequest`], read the
    /// [`API_KEY_SECRET`], POST the request to the configured endpoint and
    /// serialise the assistant reply as [`ChatOutput`].
    ///
    /// Malformed input is [`PluginError::InvalidInput`]; a non-200 response is
    /// [`PluginError::Host`] carrying the status and a snippet of the body.
    /// Missing capabilities surface as [`PluginError::PermissionDenied`]
    /// from the context's guards. This never panics.
    pub fn chat(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let mut request: ChatCompletionRequest =
            serde_json::from_slice(input).map_err(|error| {
                PluginError::invalid_input(
                    "model.chat",
                    format!("expected a chat completion request: {error}"),
                )
            })?;
        // Turn parameters the operator saved fill in only what the caller
        // left out, so an explicit value in the request still wins.
        if request.temperature.is_none() {
            request.temperature = self.temperature();
        }
        if request.max_tokens.is_none() {
            request.max_tokens = self.max_tokens();
        }
        let body = serde_json::to_vec(&request).map_err(|error| PluginError::Internal {
            message: format!("encoding the chat request: {error}"),
        })?;

        let url = self.endpoint();
        let secret = self.context.secret(API_KEY_SECRET)?;
        let authorization = format!("Bearer {}", String::from_utf8_lossy(secret.expose()));
        let headers = [
            ("Authorization", authorization.as_str()),
            ("Content-Type", "application/json"),
        ];
        let response = self.context.http(HttpRequest {
            method: HttpMethod::Post,
            url: &url,
            headers: &headers,
            body: &body,
        })?;

        if response.status != 200 {
            let snippet: String = String::from_utf8_lossy(&response.body)
                .chars()
                .take(200)
                .collect();
            let status = response.status;
            return Err(PluginError::Host {
                operation: "http",
                message: format!("chat completions failed with status {status}: {snippet}"),
            });
        }

        let completion: ChatCompletionResponse =
            serde_json::from_slice(&response.body).map_err(|error| PluginError::Host {
                operation: "http",
                message: format!("the response body is not a chat completion: {error}"),
            })?;
        let message = completion
            .choices
            .into_iter()
            .next()
            .map(|choice| choice.message)
            .unwrap_or_default();
        // Accumulate the usage before building the output: the composer's
        // token popover reads these totals, and a chat that fails to
        // encode its own output still consumed tokens upstream.
        if let Some(usage) = completion.usage.as_ref() {
            self.record_usage(usage);
        }
        let output = ChatOutput {
            content: message.content,
            tool_calls: message.tool_calls,
            usage: completion.usage,
        };
        serde_json::to_vec(&output).map_err(|error| PluginError::Internal {
            message: format!("encoding the chat output: {error}"),
        })
    }

    /// Fold one response's usage into the running totals in [`USAGE_KEY`].
    ///
    /// A corrupt or missing value resets to zeros instead of failing the
    /// chat: the totals are a convenience metric, never a reason to drop
    /// a reply the user is waiting for.
    fn record_usage(&mut self, usage: &Usage) {
        let mut totals = self.read_totals();
        totals.prompt_tokens += usage.prompt_tokens.unwrap_or(0) as u64;
        totals.completion_tokens += usage.completion_tokens.unwrap_or(0) as u64;
        totals.cached_tokens += usage
            .prompt_tokens_details
            .as_ref()
            .and_then(|details| details.cached_tokens)
            .unwrap_or(0) as u64;
        totals.total_tokens += usage.total_tokens.unwrap_or(0) as u64;
        totals.requests += 1;
        totals.last_prompt_tokens = usage.prompt_tokens.unwrap_or(0) as u64;
        if let Ok(text) = serde_json::to_string(&totals) {
            // A KV failure must not fail the chat either — same reasoning.
            let _ = self.context.kv_set(USAGE_KEY, text.as_bytes());
        }
    }

    /// The accumulated totals, or zeros when nothing was recorded yet.
    fn read_totals(&mut self) -> UsageTotals {
        self.context
            .kv_get(USAGE_KEY)
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice::<UsageTotals>(&bytes).ok())
            .unwrap_or_default()
    }

    /// `model.usage`: the running totals for the composer's token popover.
    fn usage_totals(&mut self) -> Result<Vec<u8>, PluginError> {
        serde_json::to_vec(&self.read_totals()).map_err(|error| PluginError::Internal {
            message: format!("encoding the usage totals: {error}"),
        })
    }
}

impl<C: Context> Plugin for ModelPlugin<C> {
    fn manifest() -> Manifest {
        Manifest {
            id: PluginId::new("model-openai").expect("`model-openai` is a valid plugin id"),
            name: "Model OpenAI".to_string(),
            version: "0.1.0".parse().expect("`0.1.0` is a valid version"),
            // The `model` role: callers bridge to the service, not to this
            // plugin id, so another provider can take the role over.
            provides: [("model".to_owned(), Version::new(1, 0, 0))].into(),
            requires: BTreeMap::new(),
            capabilities: BTreeSet::from([
                Capability::Log,
                Capability::Kv,
                Capability::Secrets,
                // The operator picks the Base URL in the UI, so the host is
                // not known when this manifest is written. `*` is the one
                // entry `allows_http` and extism's `allowed_hosts` glob both
                // accept; the API key still only travels to whatever host the
                // operator saved.
                Capability::Http(vec!["*".to_string()]),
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
        ctx.log(LogLevel::Info, "model-openai plugin loaded")
    }

    fn on_start(&mut self, ctx: &mut dyn Context) -> Result<(), PluginError> {
        ctx.log(LogLevel::Info, "model-openai plugin started")
    }

    fn on_stop(&mut self, ctx: &mut dyn Context) -> Result<(), PluginError> {
        ctx.log(LogLevel::Info, "model-openai plugin stopped")
    }

    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        match tool {
            "model.chat" => {
                let output = self.chat(input)?;
                self.context
                    .log(LogLevel::Info, "model.chat produced a completion")?;
                Ok(output)
            }
            "model.configure" => {
                let output = self.configure(input)?;
                self.context.log(
                    LogLevel::Info,
                    "model.configure stored the provider settings",
                )?;
                Ok(output)
            }
            "model.tools.list" => Ok(tools_list()),
            "model.list_models" => self.list_models(input),
            "proxy.models" => self.proxy_models(input),
            "model.usage" => self.usage_totals(),
            other => Err(unsupported(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use kernel::{Capability, Manifest};
    use plugin_sdk::{
        Context, HttpMethod, HttpRequest, HttpResponse, LogLevel, Plugin, PluginError, Secret,
        SpawnRequest, SpawnResult,
    };
    use serde_json::{Value, json};

    use super::{API_KEY_SECRET, DEFAULT_MODEL, ModelPlugin, TOOLS, USAGE_KEY};

    /// A request the context received, with owned fields so it outlives the
    /// call that produced it.
    #[derive(Debug)]
    struct CapturedRequest {
        method: HttpMethod,
        url: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    /// A context that records log lines and requests, enforces its capability
    /// set and replays a canned HTTP response.
    #[derive(Debug)]
    struct RecordingContext {
        capabilities: Vec<Capability>,
        logs: Vec<(LogLevel, String)>,
        requests: Vec<CapturedRequest>,
        secret: Option<Vec<u8>>,
        response: HttpResponse,
        /// Stands in for the host KV store, so `model.configure` round-trips.
        kv: std::collections::BTreeMap<String, Vec<u8>>,
    }

    impl RecordingContext {
        fn with(capabilities: Vec<Capability>) -> Self {
            Self {
                capabilities,
                logs: Vec::new(),
                requests: Vec::new(),
                secret: None,
                kv: std::collections::BTreeMap::new(),
                response: HttpResponse {
                    status: 200,
                    headers: Vec::new(),
                    body: br#"{"choices":[]}"#.to_vec(),
                },
            }
        }

        fn with_secret(mut self, secret: impl Into<Vec<u8>>) -> Self {
            self.secret = Some(secret.into());
            self
        }

        fn with_response(mut self, status: u16, body: &[u8]) -> Self {
            self.response = HttpResponse {
                status,
                headers: Vec::new(),
                body: body.to_vec(),
            };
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
            self.kv.insert(key.to_string(), value.to_vec());
            Ok(())
        }

        fn http(&mut self, request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
            let host = request
                .url
                .split_once("://")
                .and_then(|(_, rest)| rest.split('/').next())
                .unwrap_or(request.url);
            self.require_http(host)?;
            self.requests.push(CapturedRequest {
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

        fn secret(&mut self, name: &str) -> Result<Secret, PluginError> {
            self.require(&Capability::Secrets)?;
            match &self.secret {
                Some(bytes) => Ok(Secret::new(bytes.clone())),
                None => Err(PluginError::Host {
                    operation: "secret",
                    message: format!("no secret named `{name}`"),
                }),
            }
        }

        fn spawn(&mut self, request: SpawnRequest<'_>) -> Result<SpawnResult, PluginError> {
            Err(PluginError::ApprovalDenied {
                action: request.program.to_string(),
            })
        }
    }

    /// A context granted everything the manifest asks for, with a test key.
    fn granted_context() -> RecordingContext {
        RecordingContext::with(vec![
            Capability::Log,
            // `model.chat` folds every response's usage into the KV totals;
            // without the capability the accumulation would silently no-op.
            Capability::Kv,
            Capability::Secrets,
            Capability::Http(vec!["api.openai.com".to_string()]),
        ])
        .with_secret("sk-test-key")
    }

    fn plugin() -> ModelPlugin<RecordingContext> {
        ModelPlugin::new(granted_context())
    }

    fn input() -> &'static [u8] {
        br#"{"messages":[{"role":"user","content":"hi"}]}"#
    }

    #[test]
    fn a_200_response_with_content_is_passed_through() {
        let mut plugin = ModelPlugin::new(granted_context().with_response(
            200,
            br#"{"choices":[{"message":{"role":"assistant","content":"Hello!"}}]}"#,
        ));
        let output = plugin.call("model.chat", input()).unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["content"], json!("Hello!"));
        assert_eq!(value["tool_calls"], Value::Null);
    }

    #[test]
    fn a_200_response_with_tool_calls_is_parsed() {
        let body = br#"{"choices":[{"message":{"content":null,"tool_calls":[{"id":"call_1","function":{"name":"get_weather","arguments":"{\"city\":\"Paris\"}"}}]}}]}"#;
        let mut plugin = ModelPlugin::new(granted_context().with_response(200, body));
        let output = plugin.call("model.chat", input()).unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["content"], Value::Null);
        assert_eq!(value["tool_calls"][0]["id"], json!("call_1"));
        assert_eq!(
            value["tool_calls"][0]["function"]["name"],
            json!("get_weather")
        );
        assert_eq!(
            value["tool_calls"][0]["function"]["arguments"],
            json!(r#"{"city":"Paris"}"#)
        );
    }

    #[test]
    fn a_200_response_with_usage_is_passed_through() {
        let body = r#"{"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":3,"completion_tokens":5,"total_tokens":8}}"#;
        let mut plugin = ModelPlugin::new(granted_context().with_response(200, body.as_bytes()));
        let output = plugin.call("model.chat", input()).unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["usage"]["total_tokens"], json!(8));
    }

    /// Two chats fold into the same totals, and `model.usage` reads them
    /// back in the shape `GET /usage` wraps for the composer. The mock
    /// replays one canned response, so each chat contributes the same
    /// numbers and the totals are simply doubled.
    #[test]
    fn usage_totals_accumulate_over_two_chats() {
        let body = r#"{"choices":[{"message":{"content":"a"}}],"usage":{"prompt_tokens":100,"completion_tokens":20,"total_tokens":120}}"#;
        let mut plugin = ModelPlugin::new(granted_context().with_response(200, body.as_bytes()));
        plugin.call("model.chat", input()).unwrap();
        plugin.call("model.chat", input()).unwrap();

        let output = plugin.call("model.usage", br#"{}"#).unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["prompt_tokens"], json!(200));
        assert_eq!(value["completion_tokens"], json!(40));
        assert_eq!(value["total_tokens"], json!(240));
        assert_eq!(value["cached_tokens"], json!(0));
        assert_eq!(value["requests"], json!(2));
        assert_eq!(value["last_prompt_tokens"], json!(100));
    }

    /// Cache hits are only reported inside `prompt_tokens_details`; a
    /// response without that block must not inflate the cache counter.
    #[test]
    fn cached_tokens_are_read_from_prompt_tokens_details() {
        let body = r#"{"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":100,"completion_tokens":5,"total_tokens":105,"prompt_tokens_details":{"cached_tokens":80}}}"#;
        let mut plugin = ModelPlugin::new(granted_context().with_response(200, body.as_bytes()));
        plugin.call("model.chat", input()).unwrap();

        let output = plugin.call("model.usage", br#"{}"#).unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["cached_tokens"], json!(80));
        assert_eq!(value["prompt_tokens"], json!(100));
    }

    /// Before any chat the popover must show zeros, not an error.
    #[test]
    fn usage_totals_are_zeros_before_any_chat() {
        let mut plugin = ModelPlugin::new(granted_context());
        let output = plugin.call("model.usage", br#"{}"#).unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["total_tokens"], json!(0));
        assert_eq!(value["requests"], json!(0));
    }

    /// A corrupt totals record must not break the chat that caused it:
    /// the counter restarts from zeros instead of failing the reply.
    #[test]
    fn corrupt_usage_kv_resets_instead_of_failing_the_chat() {
        let body = r#"{"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":7,"completion_tokens":3,"total_tokens":10}}"#;
        let mut context = granted_context().with_response(200, body.as_bytes());
        context
            .kv_set(USAGE_KEY, b"not json at all")
            .expect("seed the corrupt value");
        let mut plugin = ModelPlugin::new(context);

        plugin
            .call("model.chat", input())
            .expect("chat still works");

        let output = plugin.call("model.usage", br#"{}"#).unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["prompt_tokens"], json!(7));
        assert_eq!(value["requests"], json!(1));
    }

    #[test]
    fn a_401_surfaces_the_status_and_body() {
        let mut plugin = ModelPlugin::new(
            granted_context().with_response(401, br#"{"error":{"message":"invalid api key"}}"#),
        );
        let error = plugin.call("model.chat", input()).unwrap_err();
        assert!(matches!(
            &error,
            PluginError::Host {
                operation: "http",
                ..
            }
        ));
        assert!(error.to_string().contains("401"), "{error}");
        assert!(error.to_string().contains("invalid api key"), "{error}");
    }

    #[test]
    fn malformed_input_is_invalid_input() {
        let error = plugin().call("model.chat", b"not json").unwrap_err();
        assert!(matches!(
            error,
            PluginError::InvalidInput { ref tool, .. } if tool == "model.chat"
        ));
    }

    #[test]
    fn a_request_without_messages_is_invalid_input() {
        let error = plugin()
            .call("model.chat", br#"{"model":"gpt-4o"}"#)
            .unwrap_err();
        assert!(matches!(error, PluginError::InvalidInput { .. }));
    }

    #[test]
    fn the_request_is_built_against_the_chat_completions_endpoint() {
        let mut plugin = plugin();
        plugin.call("model.chat", input()).unwrap();
        assert_eq!(plugin.context.requests.len(), 1);
        let request = &plugin.context.requests[0];
        assert_eq!(request.method, HttpMethod::Post);
        assert_eq!(request.url, "https://api.openai.com/v1/chat/completions");
        let authorization = &request
            .headers
            .iter()
            .find(|(name, _)| name == "Authorization")
            .expect("an Authorization header")
            .1;
        assert!(authorization.starts_with("Bearer "), "{authorization}");
        assert!(
            request
                .headers
                .iter()
                .any(|(name, value)| name == "Content-Type" && value == "application/json")
        );
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["model"], json!("gpt-4o-mini"));
        assert_eq!(body["messages"][0]["role"], json!("user"));
        assert_eq!(body["messages"][0]["content"], json!("hi"));
    }

    #[test]
    fn tools_reach_the_wire_body_verbatim_and_are_omitted_when_absent() {
        let mut bare_plugin = plugin();
        bare_plugin.call("model.chat", input()).unwrap();
        let bare: Value = serde_json::from_slice(&bare_plugin.context.requests[0].body).unwrap();
        assert!(bare.get("tools").is_none(), "absent tools: {bare}");

        let with_tools = br#"{"messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"memory.get","parameters":{"type":"object"}}}]}"#;
        let mut tool_plugin = plugin();
        tool_plugin.call("model.chat", with_tools).unwrap();
        let body: Value = serde_json::from_slice(&tool_plugin.context.requests[0].body).unwrap();
        assert_eq!(body["tools"][0]["function"]["name"], json!("memory.get"));
        assert_eq!(body["messages"][0]["content"], json!("hi"));
    }

    #[test]
    fn a_missing_secret_surfaces_the_error() {
        let mut plugin = ModelPlugin::new(RecordingContext::with(vec![
            Capability::Log,
            Capability::Secrets,
            Capability::Http(vec!["api.openai.com".to_string()]),
        ]));
        let error = plugin.call("model.chat", input()).unwrap_err();
        assert!(
            matches!(
                &error,
                PluginError::Host {
                    operation: "secret",
                    ..
                }
            ),
            "{error}"
        );
        assert!(
            error.to_string().contains(API_KEY_SECRET),
            "the missing secret is named: {error}"
        );
        assert!(plugin.context.requests.is_empty());
    }

    #[test]
    fn logging_without_the_log_capability_is_refused() {
        let mut plugin = ModelPlugin::new(
            RecordingContext::with(vec![
                Capability::Secrets,
                Capability::Http(vec!["api.openai.com".to_string()]),
            ])
            .with_secret("sk-test-key"),
        );
        let error = plugin.call("model.chat", input()).unwrap_err();
        assert_eq!(
            error,
            PluginError::PermissionDenied {
                capability: "log".to_string()
            }
        );
        assert!(plugin.context.logs.is_empty());
    }

    #[test]
    fn an_unknown_tool_is_refused() {
        let error = plugin().call("model.nope", b"{}").unwrap_err();
        assert_eq!(
            error,
            PluginError::UnsupportedTool {
                tool: "model.nope".to_string()
            }
        );
    }

    #[test]
    fn the_tool_logs_one_info_line_on_success() {
        let mut plugin = plugin();
        plugin.call("model.chat", input()).unwrap();
        assert_eq!(plugin.context.logs.len(), 1);
        assert_eq!(plugin.context.logs[0].0, LogLevel::Info);
    }

    #[test]
    fn the_manifest_declares_the_openai_model_identity() {
        let manifest = ModelPlugin::<RecordingContext>::manifest();
        assert_eq!(manifest.id.as_str(), "model-openai");
        assert_eq!(manifest.name, "Model OpenAI");
        assert_eq!(manifest.version.to_string(), "0.1.0");
        assert_eq!(
            manifest
                .provides
                .get("model")
                .map(ToString::to_string)
                .as_deref(),
            Some("1.0.0"),
            "the model role is what other plugins bridge to"
        );
        assert_eq!(manifest.provides.len(), 1);
        assert!(manifest.requires.is_empty());
        assert_eq!(
            manifest.capabilities,
            [
                Capability::Log,
                Capability::Kv,
                Capability::Secrets,
                Capability::Http(vec!["*".to_string()]),
            ]
            .into_iter()
            .collect::<BTreeSet<_>>()
        );
        assert!(manifest.signature.is_none());
        assert!(manifest.host_min.is_none());
    }

    #[test]
    fn the_tools_are_namespaced_and_schema_typed() {
        let names: Vec<&str> = TOOLS.iter().map(|tool| tool.name).collect();
        assert_eq!(
            names,
            [
                "model.chat",
                "model.configure",
                "model.tools.list",
                "model.list_models",
                "proxy.models",
                "model.usage"
            ]
        );
        let schema: Value = serde_json::from_str(TOOLS[0].input_schema.unwrap()).unwrap();
        assert_eq!(schema["required"], json!(["messages"]));
        assert_eq!(
            schema["properties"]["messages"]["items"]["properties"]["role"]["enum"],
            json!(["system", "user", "assistant", "tool"])
        );
    }

    #[test]
    fn tools_list_returns_every_tool() {
        let listed: Value = serde_json::from_slice(&super::tools_list()).unwrap();
        let names: Vec<&str> = listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        let declared: Vec<&str> = TOOLS.iter().map(|tool| tool.name).collect();
        assert_eq!(names, declared, "the catalog must match the plugin's tools");
        assert!(listed["tools"][0]["inputSchema"].is_string());
    }

    #[test]
    fn configure_round_trips_the_provider_settings() {
        let mut plugin = ModelPlugin::new(RecordingContext::with(vec![
            Capability::Kv,
            Capability::Http(vec!["*".to_string()]),
        ]));

        // A fresh install still reports the stock endpoint.
        let fresh: Value = serde_json::from_slice(&plugin.config_json().unwrap()).unwrap();
        assert_eq!(fresh["base_url"], json!("https://api.openai.com/v1"));

        let saved: Value = serde_json::from_slice(
            &plugin
                .configure(
                    br#"{"base_url":"https://router.example:8787/v1/","model":"qwen3-coder"}"#,
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(saved["base_url"], json!("https://router.example:8787/v1"));
        assert_eq!(saved["model"], json!("qwen3-coder"));
        assert_eq!(
            saved["endpoint"],
            json!("https://router.example:8787/v1/chat/completions")
        );
        assert_eq!(
            plugin.endpoint(),
            "https://router.example:8787/v1/chat/completions",
            "`chat` must post to what the operator saved, trailing slash and all"
        );

        // A bare host is refused here rather than as a confusing host error
        // on the next chat turn.
        let error = plugin
            .configure(br#"{"base_url":"router.example/v1"}"#)
            .unwrap_err();
        assert!(
            error.to_string().contains("http://"),
            "expected a scheme error, got: {error}"
        );

        // A partial update leaves the other field alone.
        let kept: Value =
            serde_json::from_slice(&plugin.configure(br#"{"model":"gpt-4o"}"#).unwrap()).unwrap();
        assert_eq!(kept["base_url"], json!("https://router.example:8787/v1"));
        assert_eq!(kept["model"], json!("gpt-4o"));
    }

    /// A context with every capability the model plugin asks for.
    fn configured(secret: &str) -> RecordingContext {
        RecordingContext::with(vec![
            Capability::Kv,
            Capability::Secrets,
            Capability::Http(vec!["*".to_string()]),
        ])
        .with_secret(secret)
    }

    #[test]
    fn list_models_reads_both_response_shapes() {
        // OpenAI's `{"data":[{"id":…}]}`.
        let mut openai = ModelPlugin::new(
            configured("key")
                .with_response(200, br#"{"data":[{"id":"gpt-4o-mini"},{"id":"gpt-4o"}]}"#),
        );
        let value: Value = serde_json::from_slice(&openai.list_models(b"{}").unwrap()).unwrap();
        assert_eq!(value["models"].as_array().unwrap().len(), 2);
        assert_eq!(value["models"][0]["id"], json!("gpt-4o-mini"));

        // A gateway's plain `{"models":["…"]}`.
        let mut gateway = ModelPlugin::new(
            configured("key").with_response(200, br#"{"models":["qwen4-35b-a3b"]}"#),
        );
        let value: Value = serde_json::from_slice(&gateway.list_models(b"{}").unwrap()).unwrap();
        assert_eq!(value["models"][0]["id"], json!("qwen4-35b-a3b"));
    }

    #[test]
    fn list_models_reports_a_non_200_with_its_status_and_body() {
        let mut plugin =
            ModelPlugin::new(configured("key").with_response(401, br#"{"error":"bad key"}"#));
        let error = plugin.list_models(b"{}").unwrap_err();
        assert!(error.to_string().contains("401"), "got: {error}");
        assert!(
            error.to_string().contains("bad key"),
            "the body must reach the user: {error}"
        );
    }

    #[test]
    fn list_models_reports_a_body_that_is_not_a_model_list() {
        let mut plugin = ModelPlugin::new(configured("key").with_response(200, br#"{"ok":true}"#));
        let error = plugin.list_models(b"{}").unwrap_err();
        assert!(
            error.to_string().contains("no model ids"),
            "an empty success would look like a provider with no models: {error}"
        );
    }

    #[test]
    fn the_config_names_the_keystore_entry_the_ui_should_write() {
        let mut plugin = ModelPlugin::new(configured(""));
        let config: Value = serde_json::from_slice(&plugin.config_json().unwrap()).unwrap();
        assert_eq!(
            config["secret"],
            json!("openai_api_key"),
            "the UI writes the key straight to the Keystore, so it must be told the entry name"
        );
        assert_eq!(config["name"], json!("OpenAI"));
    }

    #[test]
    fn plugin_toml_matches_the_manifest() {
        #[derive(serde::Deserialize)]
        struct PluginToml {
            id: String,
            name: String,
            version: String,
            capabilities: Vec<String>,
            provides: std::collections::BTreeMap<String, String>,
        }

        let text =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml")).unwrap();
        let file: PluginToml = toml::from_str(&text).unwrap();
        let manifest: Manifest = ModelPlugin::<RecordingContext>::manifest();

        assert_eq!(file.id, manifest.id.as_str());
        assert_eq!(file.name, manifest.name);
        assert_eq!(file.version, manifest.version.to_string());
        let manifest_provides: std::collections::BTreeMap<String, String> = manifest
            .provides
            .iter()
            .map(|(name, version)| (name.clone(), version.to_string()))
            .collect();
        assert_eq!(file.provides, manifest_provides);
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
    }

    #[test]
    fn the_extracted_model_list_round_trips_and_falls_back_to_the_default() {
        let mut plugin = ModelPlugin::new(configured(""));

        // Nothing extracted yet: the configured default is the whole list.
        assert_eq!(plugin.model_choices(), vec![DEFAULT_MODEL.to_string()]);

        let saved: Value = serde_json::from_slice(
            &plugin
                .configure(br#"{"models":["qwen4-35b-a3b","qwen3-32b"]}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(saved["models"], json!(["qwen4-35b-a3b", "qwen3-32b"]));

        // `proxy.models` is what the chat's model picker reads.
        let listed: Value = serde_json::from_slice(&plugin.proxy_models(b"{}").unwrap()).unwrap();
        let ids: Vec<&str> = listed["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|model| model["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["qwen4-35b-a3b", "qwen3-32b"]);

        // Clearing the list falls back to the default rather than offering
        // the chat an empty catalog.
        plugin.configure(br#"{"models":[]}"#).unwrap();
        assert_eq!(plugin.model_choices(), vec![DEFAULT_MODEL.to_string()]);
    }

    /// A context with everything `model.chat` touches: it logs, reads the
    /// key, keeps the turn parameters and posts over HTTP.
    fn chat_context() -> RecordingContext {
        RecordingContext::with(vec![
            Capability::Log,
            Capability::Kv,
            Capability::Secrets,
            Capability::Http(vec!["*".to_string()]),
        ])
        .with_secret("sk-test-key")
        .with_response(
            200,
            br#"{"choices":[{"message":{"role":"assistant","content":"hi"}}]}"#,
        )
    }

    #[test]
    fn saved_turn_parameters_fill_in_what_the_request_leaves_out() {
        let mut plugin = ModelPlugin::new(chat_context());

        let saved: Value = serde_json::from_slice(
            &plugin
                .configure(br#"{"temperature":0.7,"max_tokens":4096}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(saved["temperature"], json!(0.7));
        assert_eq!(saved["max_tokens"], json!(4096));

        // The saved values reach the wire when the caller omits them…
        plugin.call("model.chat", input()).unwrap();
        let sent: Value = serde_json::from_slice(&plugin.context.requests[0].body).unwrap();
        assert_eq!(sent["temperature"], json!(0.7));
        assert_eq!(sent["max_tokens"], json!(4096));

        // …and a value the caller does send still wins.
        plugin
            .call(
                "model.chat",
                br#"{"messages":[{"role":"user","content":"hi"}],"temperature":1.5}"#,
            )
            .unwrap();
        let sent: Value = serde_json::from_slice(&plugin.context.requests[1].body).unwrap();
        assert_eq!(sent["temperature"], json!(1.5));
        assert_eq!(sent["max_tokens"], json!(4096));
    }

    #[test]
    fn turn_parameters_outside_the_openai_range_are_refused() {
        let mut plugin = ModelPlugin::new(configured(""));

        let error = plugin.configure(br#"{"temperature":3.5}"#).unwrap_err();
        assert!(
            error.to_string().contains("between 0 and 2"),
            "got: {error}"
        );

        let error = plugin.configure(br#"{"max_tokens":0}"#).unwrap_err();
        assert!(error.to_string().contains("greater than 0"), "got: {error}");
    }
}
