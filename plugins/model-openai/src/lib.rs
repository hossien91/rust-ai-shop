//! # model-openai
//!
//! WASM plugin for the Extism runtime that forwards chat completion requests
//! to one or more OpenAI-compatible providers. It provides the `model` service
//! (version `1.0.0`) that other plugins reach through the host's service
//! bridge and asks for `log`, `kv`, `secrets` and `http:*`.
//!
//! Providers are stored as *profiles* under [`PROFILES_KEY`]: each profile has
//! a name, Base URL, a pool of API-key names (round-robin with failover on
//! 401/402/403/429), the models it offers and a per-profile relay switch. A
//! single global relay URL lives under [`RELAY_URL_KEY`]; relayed requests
//! carry the `x-relay-target` / `x-relay-path` worker contract headers. An
//! install that predates profiles (no [`PROFILES_KEY`], but at least one
//! legacy config key or the legacy `openai_api_key` secret) is presented as
//! one synthetic `default` profile built from those legacy settings. A truly
//! fresh install has no profiles until the operator adds one.
//!
//! `model.chat` takes a [`ChatCompletionRequest`]-shaped JSON object, picks
//! the profile that owns the requested model and returns
//! `{"content": ..., "tool_calls": [...], "usage": {...}}`. `proxy.models`
//! merges the models of every profile, and `model.profiles.list/save/delete`,
//! `model.list_models` and `model.relay.set` back the Providers page.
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

/// KV key holding every configured provider profile as one JSON array.
///
/// Absent means "possibly an old install": when at least one legacy config
/// key ([`BASE_URL_KEY`], [`MODEL_KEY`], [`MODELS_KEY`], …) or the legacy
/// [`API_KEY_SECRET`] exists, a single synthetic profile is built from them
/// so a configuration saved before profiles existed keeps working. With no
/// legacy settings either, the install is fresh and has no profiles. Present
/// but empty means the operator deleted every profile.
pub const PROFILES_KEY: &str = "model:profiles";

/// KV key holding the global relay URL. Empty or absent disables relaying.
pub const RELAY_URL_KEY: &str = "model:relay_url";

/// Prefix of the per-profile round-robin counter, stored as decimal text.
const ROUND_ROBIN_PREFIX: &str = "model:rr:";

/// How many API keys one request tries before giving up — the same cap
/// Router extras puts on a key pool, so a broken pool cannot hammer upstream.
const MAX_KEY_ATTEMPTS: usize = 4;

/// Upstream statuses that mean "this key was rejected or is out of quota":
/// move on to the next key instead of failing the chat.
const RETRYABLE_STATUSES: [u16; 4] = [401, 402, 403, 429];

/// One model provider profile: an OpenAI-compatible endpoint with its own
/// Base URL, API key pool, chosen models and relay switch. Profiles live in
/// [`PROFILES_KEY`]; the identifiers in [`Profile::keys`] are Keystore entry
/// names, never the key values themselves.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    /// Stable id the UI edits and deletes by. The migrated legacy profile
    /// always uses `default`.
    pub id: String,
    /// Display name shown on the Providers page.
    pub name: String,
    /// API root: scheme, host, optional port and path, no trailing slash.
    pub base_url: String,
    /// Keystore entry names to rotate through, in order.
    #[serde(default)]
    pub keys: Vec<String>,
    /// Model ids the operator picked for this profile.
    #[serde(default)]
    pub models: Vec<String>,
    /// Model a chat should use when it names none of this profile's models.
    #[serde(default)]
    pub default_model: String,
    /// Send this profile's requests through the global relay URL.
    #[serde(default)]
    pub relay_enabled: bool,
    /// Default sampling temperature (`0..=2`), when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    /// Default reply-token ceiling, when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
}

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
        "Fetch the model ids an OpenAI-compatible endpoint offers. Optional draft fields (base_url, keys, relay_enabled, relay_url) let the add-profile dialog list models before the profile is saved; omitted fields use the default profile.",
        r#"{"type":"object","properties":{"base_url":{"type":"string","description":"Draft API root; defaults to the default profile."},"keys":{"type":"array","items":{"type":"string"},"description":"Keystore entry names of the API keys to try, in order."},"relay_enabled":{"type":"boolean","description":"Draft relay switch."},"relay_url":{"type":"string","description":"Draft relay URL; defaults to the saved one."},"profile_id":{"type":"string","description":"Existing profile whose settings seed the draft."}}}"#,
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
    Tool::with_schema(
        "model.profiles.list",
        "List the saved model provider profiles and the global relay URL. Secret values are never returned: each profile names its Keystore entries and says whether each one is present.",
        r#"{"type":"object","properties":{}}"#,
    ),
    Tool::with_schema(
        "model.profiles.save",
        "Create or update a model provider profile: name, Base URL, API key secret names (rotation order), selected models, default model and relay switch. Omitted fields on an existing profile are left unchanged. Returns the full profile list and relay URL.",
        r#"{"type":"object","properties":{"id":{"type":"string","description":"Profile id; omit to create a new one."},"name":{"type":"string"},"base_url":{"type":"string","description":"API root, e.g. https://api.openai.com/v1 — no /chat/completions."},"keys":{"type":"array","items":{"type":"string"},"description":"Keystore entry names, in rotation order."},"models":{"type":"array","items":{"type":"string"},"description":"Model ids offered in the chat picker."},"default_model":{"type":"string","description":"Default model id for this profile; defaults to the first selected model."},"relay_enabled":{"type":"boolean","description":"Route this profile's requests through the global relay URL."},"temperature":{"type":"number","description":"0..=2"},"max_tokens":{"type":"integer","description":"Greater than 0"}}}"#,
    ),
    Tool::with_schema(
        "model.profiles.delete",
        "Delete a saved model provider profile by id. Returns the remaining profile list and relay URL.",
        r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
    ),
    Tool::with_schema(
        "model.relay.set",
        "Set or clear the global relay URL that every relay-enabled profile sends its requests through (Cloudflare Worker contract: x-relay-target and x-relay-path headers). An empty url clears it.",
        r#"{"type":"object","properties":{"url":{"type":"string","description":"Relay URL, e.g. https://relay.example.workers.dev — empty to disable."}}}"#,
    ),
];

/// Whether `name` is a Keystore entry name the Android bridge accepts
/// (`^[a-z0-9_.-]{1,128}$`), so a profile can never point at a name the
/// secret store refuses to read.
fn is_valid_secret_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.chars().all(|ch| {
            ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '_' | '.' | '-')
        })
}

/// A profile id only needs to be safe inside a KV key and a JSON document.
fn is_valid_profile_id(id: &str) -> bool {
    is_valid_secret_name(id)
}

/// Normalise and validate an absolute http(s) URL: trimmed, no trailing slash.
fn validate_url(url: &str, tool: &str) -> Result<String, PluginError> {
    let trimmed = url.trim().trim_end_matches('/').to_string();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(PluginError::invalid_input(
            tool,
            format!("url must start with http:// or https://, got {trimmed:?}"),
        ));
    }
    Ok(trimmed)
}

/// A lowercase slug for a profile id derived from its display name.
fn slugify(name: &str) -> String {
    let mut slug = String::new();
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-').chars().take(48).collect::<String>();
    if slug.is_empty() {
        "profile".to_string()
    } else {
        slug
    }
}

/// Read a KV entry as trimmed text, treating a missing or unreadable entry as
/// absent (a missing `Kv` grant must not fail a chat).
fn kv_text<C: Context>(context: &mut C, key: &str) -> Option<String> {
    context
        .kv_get(key)
        .ok()
        .flatten()
        .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Split an absolute URL into `(origin, path+query)`, the two headers the
/// relay contract wants. `None` for anything that is not scheme://host/….
fn split_url(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return None;
    }
    let origin = format!("{scheme}://{authority}");
    let path = if path.is_empty() {
        "/".to_string()
    } else {
        path.to_string()
    };
    Some((origin, path))
}

/// Host part of an absolute URL without port or userinfo.
fn host_of(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split('/').next()?;
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if host_port.starts_with('[') {
        host_port.split(']').next().map(|h| format!("{h}]"))?
    } else {
        host_port.split(':').next()?.to_string()
    };
    Some(host.to_ascii_lowercase())
}

/// Loopback hosts must never be sent through a remote relay.
fn is_local_host(host: &str) -> bool {
    matches!(
        host,
        "localhost" | "127.0.0.1" | "::1" | "[::1]" | "0.0.0.0" | "[::0]"
    ) || host.starts_with("127.")
}

/// Where one upstream request actually goes: the direct URL, or the relay
/// URL plus the `x-relay-target` / `x-relay-path` headers.
struct WireTarget {
    url: String,
    relay: Option<(String, String)>,
}

/// Apply the same bypass rules Router extras uses: relay only when the
/// profile asks for it, a relay URL is saved, the upstream is not loopback
/// and the relay host is not the upstream itself (which would recurse).
fn wire_target(target_url: &str, relay_enabled: bool, relay_url: &str) -> WireTarget {
    let direct = || WireTarget {
        url: target_url.to_string(),
        relay: None,
    };
    if !relay_enabled || relay_url.trim().is_empty() {
        return direct();
    }
    let Some((origin, path)) = split_url(target_url) else {
        return direct();
    };
    let upstream_host = host_of(target_url).unwrap_or_default();
    if is_local_host(&upstream_host) {
        return direct();
    }
    if host_of(relay_url) == Some(upstream_host) {
        return direct();
    }
    WireTarget {
        url: relay_url.trim().trim_end_matches('/').to_string(),
        relay: Some((origin, path)),
    }
}

/// The model ids a profile offers: its chosen list, or its default model when
/// the list is empty so a profile can never advertise nothing.
fn profile_models(profile: &Profile) -> Vec<String> {
    let mut ids: Vec<String> = profile
        .models
        .iter()
        .map(|model| model.trim().to_string())
        .filter(|model| !model.is_empty())
        .collect();
    if ids.is_empty() {
        let fallback = profile.default_model.trim();
        ids.push(if fallback.is_empty() {
            DEFAULT_MODEL.to_string()
        } else {
            fallback.to_string()
        });
    }
    ids
}

/// The model a profile defaults to: its `default_model`, or the first offered
/// model when that is empty.
fn profile_default_model(profile: &Profile) -> String {
    let default = profile.default_model.trim();
    if !default.is_empty() {
        return default.to_string();
    }
    profile_models(profile)
        .first()
        .cloned()
        .unwrap_or_else(|| DEFAULT_MODEL.to_string())
}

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
    /// The stored profiles, or one synthetic legacy profile built from the
    /// old single-provider settings when nothing has been saved under
    /// [`PROFILES_KEY`] yet and those settings exist. A fresh install with
    /// neither returns an empty list.
    pub fn profiles(&mut self) -> Vec<Profile> {
        if let Some(profiles) = self.stored_profiles() {
            return profiles;
        }
        self.legacy_profile().into_iter().collect()
    }

    /// The stored profile list, `None` when the key is absent or unreadable.
    fn stored_profiles(&mut self) -> Option<Vec<Profile>> {
        self.context
            .kv_get(PROFILES_KEY)
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice::<Vec<Profile>>(&bytes).ok())
    }

    /// Whether any pre-profile setting survived from an old install.
    fn has_legacy_config(&mut self) -> bool {
        let has_key = [
            BASE_URL_KEY,
            MODEL_KEY,
            NAME_KEY,
            MODELS_KEY,
            TEMPERATURE_KEY,
            MAX_TOKENS_KEY,
        ]
        .iter()
        .any(|key| self.context.kv_get(key).ok().flatten().is_some());
        has_key
            || (self.context.granted(&Capability::Secrets)
                && self.context.secret(API_KEY_SECRET).is_ok())
    }

    /// The single provider an old install had, expressed as a profile.
    ///
    /// `None` on a fresh install: without a pre-profile KV key or the
    /// legacy Keystore secret there is nothing to migrate, and inventing an
    /// `OpenAI` profile would make a new install look preconfigured.
    fn legacy_profile(&mut self) -> Option<Profile> {
        if !self.has_legacy_config() {
            return None;
        }
        let base_url = kv_text(&mut self.context, BASE_URL_KEY)
            .map(|url| url.trim_end_matches('/').to_string())
            .filter(|url| !url.is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        let default_model =
            kv_text(&mut self.context, MODEL_KEY).unwrap_or_else(|| DEFAULT_MODEL.to_string());
        let name = kv_text(&mut self.context, NAME_KEY).unwrap_or_else(|| "OpenAI".to_string());
        let models: Vec<String> = self
            .context
            .kv_get(MODELS_KEY)
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice::<Vec<String>>(&bytes).ok())
            .map(|ids| {
                ids.into_iter()
                    .map(|id| id.trim().to_string())
                    .filter(|id| !id.is_empty())
                    .collect()
            })
            .filter(|ids: &Vec<String>| !ids.is_empty())
            .unwrap_or_else(|| vec![default_model.clone()]);
        let temperature =
            kv_text(&mut self.context, TEMPERATURE_KEY).and_then(|value| value.parse::<f64>().ok());
        let max_tokens =
            kv_text(&mut self.context, MAX_TOKENS_KEY).and_then(|value| value.parse::<u32>().ok());
        Some(Profile {
            id: "default".to_string(),
            name,
            base_url,
            keys: vec![API_KEY_SECRET.to_string()],
            models,
            default_model,
            relay_enabled: false,
            temperature,
            max_tokens,
        })
    }

    /// Persist `profiles` under [`PROFILES_KEY`]. An empty slice is stored as
    /// `[]` (all profiles deleted), which is distinct from an absent key.
    pub fn save_profiles(&mut self, profiles: &[Profile]) -> Result<(), PluginError> {
        let text = serde_json::to_string(profiles).map_err(|error| PluginError::Internal {
            message: format!("encoding the provider profiles: {error}"),
        })?;
        self.context.kv_set(PROFILES_KEY, text.as_bytes())
    }

    /// Index of the profile a bare "the provider" reference means: the
    /// synthetic `default` profile when present, otherwise the first one.
    fn default_profile_index(profiles: &[Profile]) -> usize {
        profiles
            .iter()
            .position(|profile| profile.id == "default")
            .unwrap_or(0)
    }

    /// The saved API root of the default profile, without a trailing slash,
    /// or [`DEFAULT_BASE_URL`].
    pub fn base_url(&mut self) -> String {
        let profiles = self.profiles();
        profiles
            .get(Self::default_profile_index(&profiles))
            .map(|profile| profile.base_url.trim_end_matches('/').to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string())
    }

    /// The saved default model id of the default profile, or [`DEFAULT_MODEL`].
    pub fn model_id(&mut self) -> String {
        let profiles = self.profiles();
        profiles
            .get(Self::default_profile_index(&profiles))
            .map(profile_default_model)
            .unwrap_or_else(|| DEFAULT_MODEL.to_string())
    }

    /// The full chat-completions endpoint for the default profile's Base URL.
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

        // Validate everything before writing anything, so a rejected value
        // never leaves half of an edit behind.
        let base_url = match request
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(url) => Some(validate_url(url, "model.configure")?),
            None => None,
        };
        let model = request
            .model
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let name = request
            .name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let models: Option<Vec<String>> = request.models.map(|models| {
            models
                .into_iter()
                .map(|id| id.trim().to_string())
                .filter(|id| !id.is_empty())
                .collect()
        });
        if let Some(temperature) = request.temperature {
            // The OpenAI range is 0..=2; refusing it here means the chat
            // never sends a value the upstream would reject.
            if !(0.0..=2.0).contains(&temperature) {
                return Err(PluginError::invalid_input(
                    "model.configure",
                    format!("temperature must be between 0 and 2, got {temperature}"),
                ));
            }
        }
        if let Some(max_tokens) = request.max_tokens {
            if max_tokens == 0 {
                return Err(PluginError::invalid_input(
                    "model.configure",
                    "max_tokens must be greater than 0",
                ));
            }
        }

        // Legacy keys stay written for old UI builds and the single-profile
        // readers below; when profiles exist the default profile is updated
        // as well so both views agree.
        if let Some(url) = &base_url {
            self.context.kv_set(BASE_URL_KEY, url.as_bytes())?;
        }
        if let Some(model) = &model {
            self.context.kv_set(MODEL_KEY, model.as_bytes())?;
        }
        if let Some(name) = &name {
            self.context.kv_set(NAME_KEY, name.as_bytes())?;
        }
        if let Some(ids) = &models {
            let text = serde_json::to_string(ids).map_err(|error| PluginError::Internal {
                message: format!("encoding the model list: {error}"),
            })?;
            self.context.kv_set(MODELS_KEY, text.as_bytes())?;
        }
        if let Some(temperature) = request.temperature {
            self.context
                .kv_set(TEMPERATURE_KEY, temperature.to_string().as_bytes())?;
        }
        if let Some(max_tokens) = request.max_tokens {
            self.context
                .kv_set(MAX_TOKENS_KEY, max_tokens.to_string().as_bytes())?;
        }

        if let Some(mut profiles) = self.stored_profiles() {
            let index = Self::default_profile_index(&profiles);
            if let Some(profile) = profiles.get_mut(index) {
                if let Some(url) = base_url {
                    profile.base_url = url;
                }
                if let Some(model) = model {
                    profile.default_model = model;
                }
                if let Some(name) = name {
                    profile.name = name;
                }
                if let Some(ids) = models {
                    profile.models = ids;
                }
                if let Some(temperature) = request.temperature {
                    profile.temperature = Some(temperature);
                }
                if let Some(max_tokens) = request.max_tokens {
                    profile.max_tokens = Some(max_tokens);
                }
            }
            self.save_profiles(&profiles)?;
        }

        self.config_json()
    }

    /// The saved default temperature of the default profile.
    pub fn temperature(&mut self) -> Option<f64> {
        let profiles = self.profiles();
        profiles
            .get(Self::default_profile_index(&profiles))
            .and_then(|profile| profile.temperature)
    }

    /// The saved default reply-token ceiling of the default profile.
    pub fn max_tokens(&mut self) -> Option<u32> {
        let profiles = self.profiles();
        profiles
            .get(Self::default_profile_index(&profiles))
            .and_then(|profile| profile.max_tokens)
    }

    /// The current configuration, as [`configure`] returns it.
    ///
    /// The top-level fields describe the default profile (the same names an
    /// old UI expects); `profiles` and `relay_url` are the full multi-profile
    /// view. `secret` names the Keystore entry the legacy UI should write,
    /// so the key still goes straight to the Keystore instead of over the
    /// local HTTP bridge.
    pub fn config_json(&mut self) -> Result<Vec<u8>, PluginError> {
        let profiles = self.profiles();
        let default = profiles
            .get(Self::default_profile_index(&profiles))
            .cloned()
            .unwrap_or_else(|| Profile {
                id: "default".to_string(),
                name: "OpenAI".to_string(),
                base_url: DEFAULT_BASE_URL.to_string(),
                keys: vec![API_KEY_SECRET.to_string()],
                models: vec![DEFAULT_MODEL.to_string()],
                default_model: DEFAULT_MODEL.to_string(),
                relay_enabled: false,
                temperature: None,
                max_tokens: None,
            });
        let base_url = if default.base_url.trim().is_empty() {
            DEFAULT_BASE_URL.to_string()
        } else {
            default.base_url.trim_end_matches('/').to_string()
        };
        let profile_items: Vec<serde_json::Value> = profiles
            .iter()
            .map(|profile| self.profile_json(profile))
            .collect();
        let relay_url = self.relay_url();
        serde_json::to_vec(&serde_json::json!({
            "name": if default.name.trim().is_empty() { "OpenAI".to_string() } else { default.name.clone() },
            "base_url": base_url,
            "model": profile_default_model(&default),
            "models": profile_models(&default),
            "temperature": default.temperature,
            "max_tokens": default.max_tokens,
            "endpoint": format!("{base_url}/chat/completions"),
            "secret": API_KEY_SECRET,
            "relay_url": relay_url,
            "profiles": profile_items,
        }))
        .map_err(|error| PluginError::Internal {
            message: format!("encoding the model configuration: {error}"),
        })
    }

    /// The global relay URL, or an empty string when relaying is off.
    pub fn relay_url(&mut self) -> String {
        kv_text(&mut self.context, RELAY_URL_KEY)
            .map(|url| url.trim_end_matches('/').to_string())
            .unwrap_or_default()
    }

    /// `model.relay.set`: store or clear the global relay URL.
    pub fn set_relay(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        #[derive(Debug, Default, Deserialize)]
        struct RelayRequest {
            #[serde(default)]
            url: Option<String>,
            #[serde(default)]
            relay_url: Option<String>,
        }
        let request: RelayRequest = serde_json::from_slice(input).map_err(|error| {
            PluginError::invalid_input("model.relay.set", format!("expected a relay url: {error}"))
        })?;
        let raw = request.url.or(request.relay_url).unwrap_or_default();
        let trimmed = raw.trim();
        let normalized = if trimmed.is_empty() {
            String::new()
        } else {
            validate_url(trimmed, "model.relay.set")?
        };
        self.context.kv_set(RELAY_URL_KEY, normalized.as_bytes())?;
        serde_json::to_vec(&serde_json::json!({ "relay_url": normalized })).map_err(|error| {
            PluginError::Internal {
                message: format!("encoding the relay URL: {error}"),
            }
        })
    }

    /// One profile as the UI sees it: secret *names* and whether each is
    /// present, never a secret value.
    fn profile_json(&mut self, profile: &Profile) -> serde_json::Value {
        let mut key_present = serde_json::Map::new();
        if self.context.granted(&Capability::Secrets) {
            for key in &profile.keys {
                let present = self.context.secret(key).is_ok();
                key_present.insert(key.clone(), serde_json::Value::Bool(present));
            }
        }
        serde_json::json!({
            "id": profile.id,
            "name": profile.name,
            "base_url": profile.base_url,
            "keys": profile.keys,
            "key_present": key_present,
            "models": profile_models(profile),
            "default_model": profile_default_model(profile),
            "relay_enabled": profile.relay_enabled,
            "temperature": profile.temperature,
            "max_tokens": profile.max_tokens,
        })
    }

    /// `{profiles:[…], relay_url:"…"}` — what the Providers page loads.
    fn profiles_output(&mut self) -> Result<Vec<u8>, PluginError> {
        let profiles = self.profiles();
        let items: Vec<serde_json::Value> = profiles
            .iter()
            .map(|profile| self.profile_json(profile))
            .collect();
        let relay_url = self.relay_url();
        serde_json::to_vec(&serde_json::json!({
            "profiles": items,
            "relay_url": relay_url,
        }))
        .map_err(|error| PluginError::Internal {
            message: format!("encoding the provider profiles: {error}"),
        })
    }

    /// `model.profiles.list`.
    pub fn list_profiles(&mut self, _input: &[u8]) -> Result<Vec<u8>, PluginError> {
        self.profiles_output()
    }

    /// `model.profiles.save`: create or update one profile.
    pub fn save_profile(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        #[derive(Debug, Default, Deserialize)]
        struct SaveProfileRequest {
            #[serde(default)]
            id: Option<String>,
            #[serde(default)]
            name: Option<String>,
            #[serde(default)]
            base_url: Option<String>,
            #[serde(default)]
            keys: Option<Vec<String>>,
            #[serde(default)]
            models: Option<Vec<String>>,
            #[serde(default)]
            default_model: Option<String>,
            #[serde(default)]
            relay_enabled: Option<bool>,
            #[serde(default)]
            temperature: Option<f64>,
            #[serde(default)]
            max_tokens: Option<u32>,
        }

        let request: SaveProfileRequest = serde_json::from_slice(input).map_err(|error| {
            PluginError::invalid_input(
                "model.profiles.save",
                format!("expected a profile object: {error}"),
            )
        })?;

        let mut profiles = self.profiles();
        let requested_id = request
            .id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        if let Some(id) = &requested_id
            && !is_valid_profile_id(id)
        {
            return Err(PluginError::invalid_input(
                "model.profiles.save",
                format!("profile id `{id}` may only contain a-z, 0-9, `_`, `-` and `.`"),
            ));
        }
        let existing_index = requested_id
            .as_ref()
            .and_then(|id| profiles.iter().position(|profile| &profile.id == id));
        let mut profile = match existing_index {
            Some(index) => profiles[index].clone(),
            None => Profile {
                id: String::new(),
                name: "OpenAI".to_string(),
                base_url: DEFAULT_BASE_URL.to_string(),
                keys: Vec::new(),
                models: Vec::new(),
                default_model: String::new(),
                relay_enabled: false,
                temperature: None,
                max_tokens: None,
            },
        };

        if let Some(name) = request
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            profile.name = name.to_string();
        }
        if let Some(base_url) = request
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
        {
            profile.base_url = validate_url(base_url, "model.profiles.save")?;
        } else if existing_index.is_none() {
            return Err(PluginError::invalid_input(
                "model.profiles.save",
                "base_url is required for a new profile",
            ));
        }

        if let Some(keys) = request.keys {
            let mut seen = BTreeSet::new();
            let mut clean = Vec::new();
            for key in keys {
                let name = key.trim().to_string();
                if name.is_empty() {
                    continue;
                }
                if !is_valid_secret_name(&name) {
                    return Err(PluginError::invalid_input(
                        "model.profiles.save",
                        format!("`{name}` is not a valid secret name"),
                    ));
                }
                if seen.insert(name.clone()) {
                    clean.push(name);
                }
            }
            if clean.is_empty() {
                return Err(PluginError::invalid_input(
                    "model.profiles.save",
                    "at least one API key is required",
                ));
            }
            profile.keys = clean;
        } else if existing_index.is_none() {
            return Err(PluginError::invalid_input(
                "model.profiles.save",
                "at least one API key is required",
            ));
        }

        if let Some(models) = request.models {
            let mut seen = BTreeSet::new();
            let clean: Vec<String> = models
                .into_iter()
                .map(|model| model.trim().to_string())
                .filter(|model| !model.is_empty())
                .filter(|model| seen.insert(model.clone()))
                .collect();
            if clean.is_empty() {
                return Err(PluginError::invalid_input(
                    "model.profiles.save",
                    "at least one model must be selected",
                ));
            }
            profile.models = clean;
        } else if existing_index.is_none() {
            return Err(PluginError::invalid_input(
                "model.profiles.save",
                "at least one model must be selected",
            ));
        }

        if let Some(default_model) = request
            .default_model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty())
        {
            profile.default_model = default_model.to_string();
        }
        if profile.default_model.trim().is_empty() {
            profile.default_model = profile
                .models
                .first()
                .cloned()
                .unwrap_or_else(|| DEFAULT_MODEL.to_string());
        }
        if !profile.models.is_empty() && !profile.models.contains(&profile.default_model) {
            // Keep the default inside the offered list: the chat picker can
            // then actually select it.
            profile.models.insert(0, profile.default_model.clone());
        }
        if let Some(relay_enabled) = request.relay_enabled {
            profile.relay_enabled = relay_enabled;
        }
        if let Some(temperature) = request.temperature {
            if !(0.0..=2.0).contains(&temperature) {
                return Err(PluginError::invalid_input(
                    "model.profiles.save",
                    format!("temperature must be between 0 and 2, got {temperature}"),
                ));
            }
            profile.temperature = Some(temperature);
        }
        if let Some(max_tokens) = request.max_tokens {
            if max_tokens == 0 {
                return Err(PluginError::invalid_input(
                    "model.profiles.save",
                    "max_tokens must be greater than 0",
                ));
            }
            profile.max_tokens = Some(max_tokens);
        }

        if profile.id.is_empty() {
            let base = slugify(&profile.name);
            let mut id = base.clone();
            let mut suffix = 2;
            while profiles.iter().any(|item| item.id == id) {
                id = format!("{base}-{suffix}");
                suffix += 1;
            }
            profile.id = id;
        }

        match existing_index {
            Some(index) => profiles[index] = profile,
            None => profiles.push(profile),
        }
        self.save_profiles(&profiles)?;
        self.profiles_output()
    }

    /// `model.profiles.delete`: remove one profile by id.
    pub fn delete_profile(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        #[derive(Debug, Deserialize)]
        struct DeleteProfileRequest {
            id: String,
        }
        let request: DeleteProfileRequest = serde_json::from_slice(input).map_err(|error| {
            PluginError::invalid_input(
                "model.profiles.delete",
                format!("expected a profile id: {error}"),
            )
        })?;
        let id = request.id.trim();
        let mut profiles = self.profiles();
        let before = profiles.len();
        profiles.retain(|profile| profile.id != id);
        if profiles.len() == before {
            return Err(PluginError::invalid_input(
                "model.profiles.delete",
                format!("no profile named `{id}`"),
            ));
        }
        self.save_profiles(&profiles)?;
        self.profiles_output()
    }

    /// Fetch `{base_url}/models` — the "load models" button in the add-profile
    /// dialog. Optional draft fields let that dialog list a provider before
    /// the profile (or the relay URL) has been saved. Keys are tried in order
    /// with the same failover rule as chat.
    ///
    /// OpenAI answers `{"data":[{"id":…}]}` and some gateways answer
    /// `{"models":["…"]}`; both are accepted rather than rejecting a working
    /// endpoint over a shape difference.
    pub fn list_models(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        #[derive(Debug, Default, Deserialize)]
        struct ListModelsRequest {
            #[serde(default)]
            base_url: Option<String>,
            #[serde(default)]
            keys: Option<Vec<String>>,
            #[serde(default)]
            relay_enabled: Option<bool>,
            #[serde(default)]
            relay_url: Option<String>,
            #[serde(default)]
            profile_id: Option<String>,
        }
        let request: ListModelsRequest = serde_json::from_slice(input).map_err(|error| {
            PluginError::invalid_input(
                "model.list_models",
                format!("expected optional draft fields: {error}"),
            )
        })?;
        let profiles = self.profiles();
        let seed = request
            .profile_id
            .as_deref()
            .and_then(|id| profiles.iter().find(|profile| profile.id == id))
            .or_else(|| profiles.get(Self::default_profile_index(&profiles)))
            .cloned()
            .unwrap_or_else(|| Profile {
                id: "default".to_string(),
                name: "OpenAI".to_string(),
                base_url: DEFAULT_BASE_URL.to_string(),
                keys: vec![API_KEY_SECRET.to_string()],
                models: vec![DEFAULT_MODEL.to_string()],
                default_model: DEFAULT_MODEL.to_string(),
                relay_enabled: false,
                temperature: None,
                max_tokens: None,
            });
        let base_url = match request
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
        {
            Some(url) => validate_url(url, "model.list_models")?,
            None => seed.base_url.trim_end_matches('/').to_string(),
        };
        let keys: Vec<String> = request
            .keys
            .map(|keys| {
                keys.into_iter()
                    .map(|key| key.trim().to_string())
                    .filter(|key| !key.is_empty())
                    .collect()
            })
            .unwrap_or_else(|| seed.keys.clone());
        let relay_enabled = request.relay_enabled.unwrap_or(seed.relay_enabled);
        let relay_url = request
            .relay_url
            .as_deref()
            .map(|url| url.trim().trim_end_matches('/').to_string())
            .unwrap_or_else(|| self.relay_url());
        if keys.is_empty() {
            return Err(PluginError::Host {
                operation: "secret",
                message: format!("no API key is configured for provider `{}`", seed.name),
            });
        }

        let url = format!("{base_url}/models");
        let target = wire_target(&url, relay_enabled, &relay_url);
        let attempts = keys.len().min(MAX_KEY_ATTEMPTS);
        let mut last_error: Option<PluginError> = None;
        for key_name in keys.iter().take(attempts) {
            let secret = match self.context.secret(key_name) {
                Ok(secret) => secret,
                Err(error) => {
                    last_error = Some(error);
                    continue;
                }
            };
            let authorization = format!("Bearer {}", String::from_utf8_lossy(secret.expose()));
            let mut headers: Vec<(&str, &str)> = Vec::new();
            if let Some((origin, path)) = target.relay.as_ref() {
                headers.push(("x-relay-target", origin.as_str()));
                headers.push(("x-relay-path", path.as_str()));
            }
            headers.push(("Authorization", authorization.as_str()));
            let response = self.context.http(HttpRequest {
                method: HttpMethod::Get,
                url: &target.url,
                headers: &headers,
                body: b"",
            })?;

            if response.status == 200 {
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
                return serde_json::to_vec(&serde_json::json!({ "models": models })).map_err(
                    |error| PluginError::Internal {
                        message: format!("encoding the model list: {error}"),
                    },
                );
            }

            let snippet: String = String::from_utf8_lossy(&response.body)
                .chars()
                .take(200)
                .collect();
            let status = response.status;
            let error = PluginError::Host {
                operation: "GET /models",
                message: format!("status {status} from {url}: {snippet}"),
            };
            if RETRYABLE_STATUSES.contains(&status) {
                // Logging is best-effort here: a missing `log` grant must
                // not turn a retryable key failure into a hard stop.
                let _ = self.context.log(
                    LogLevel::Warn,
                    &format!(
                        "key `{key_name}` was rejected with status {status}; trying the next key"
                    ),
                );
                last_error = Some(error);
                continue;
            }
            return Err(error);
        }
        Err(last_error.unwrap_or_else(|| PluginError::Host {
            operation: "secret",
            message: format!("no API key is configured for provider `{}`", seed.name),
        }))
    }

    /// The saved display name of the default profile, or the plugin's own name.
    pub fn display_name(&mut self) -> String {
        let profiles = self.profiles();
        profiles
            .get(Self::default_profile_index(&profiles))
            .map(|profile| profile.name.trim().to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "OpenAI".to_string())
    }

    /// Every model across every profile, deduplicated in profile order, for
    /// `proxy.models`. Each entry carries the profile name so a UI can group
    /// or label where a model came from.
    pub fn proxy_models(&mut self, _input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let provider = "openai";
        let profiles = self.profiles();
        let mut seen = BTreeSet::new();
        let mut models: Vec<serde_json::Value> = Vec::new();
        for profile in &profiles {
            for id in profile_models(profile) {
                if seen.insert(id.clone()) {
                    models.push(serde_json::json!({
                        "id": id,
                        "name": id,
                        "provider": provider,
                        "profile": profile.name,
                    }));
                }
            }
        }
        serde_json::to_vec(&serde_json::json!({ "models": models })).map_err(|error| {
            PluginError::Internal {
                message: format!("encoding the model list: {error}"),
            }
        })
    }

    /// The models the default profile offers: the operator's ticked ids, or
    /// just the configured default when the list is empty.
    pub fn model_choices(&mut self) -> Vec<String> {
        let profiles = self.profiles();
        profiles
            .get(Self::default_profile_index(&profiles))
            .map(profile_models)
            .unwrap_or_else(|| vec![DEFAULT_MODEL.to_string()])
    }

    /// Pick the profile a chat request belongs to: the first one that offers
    /// the requested model, otherwise the default profile.
    fn profile_index_for_model(profiles: &[Profile], model: &str) -> usize {
        profiles
            .iter()
            .position(|profile| profile_models(profile).iter().any(|id| id == model))
            .unwrap_or_else(|| Self::default_profile_index(profiles))
    }

    /// Advance one profile's round-robin counter and return the key index
    /// the next request should start from.
    fn next_round_robin(&mut self, profile_id: &str, key_count: usize) -> usize {
        if key_count == 0 {
            return 0;
        }
        let kv_key = format!("{ROUND_ROBIN_PREFIX}{profile_id}");
        let counter = kv_text(&mut self.context, &kv_key)
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        let start = (counter % key_count as u64) as usize;
        // A KV failure only means the rotation restarts next time; it must
        // never drop the chat.
        let _ = self
            .context
            .kv_set(&kv_key, counter.wrapping_add(1).to_string().as_bytes());
        start
    }

    /// Parse `input` as a [`ChatCompletionRequest`], resolve the profile that
    /// owns the requested model, rotate through its API keys (trying the next
    /// key on 401/402/403/429), route through the relay when the profile
    /// enables it, POST to `{base_url}/chat/completions` and serialise the
    /// assistant reply as [`ChatOutput`].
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
        let profiles = self.profiles();
        let Some(profile) = profiles
            .get(Self::profile_index_for_model(&profiles, &request.model))
            .cloned()
        else {
            return Err(PluginError::Host {
                operation: "model.chat",
                message: "no model provider profile is configured".to_string(),
            });
        };
        // Turn parameters the operator saved fill in only what the caller
        // left out, so an explicit value in the request still wins.
        if request.temperature.is_none() {
            request.temperature = profile.temperature;
        }
        if request.max_tokens.is_none() {
            request.max_tokens = profile.max_tokens;
        }
        let body = serde_json::to_vec(&request).map_err(|error| PluginError::Internal {
            message: format!("encoding the chat request: {error}"),
        })?;

        if profile.keys.is_empty() {
            return Err(PluginError::Host {
                operation: "secret",
                message: format!("no API key is configured for provider `{}`", profile.name),
            });
        }
        let base_url = profile.base_url.trim_end_matches('/');
        let endpoint = format!("{base_url}/chat/completions");
        let relay_url = self.relay_url();
        let target = wire_target(&endpoint, profile.relay_enabled, &relay_url);
        let start = self.next_round_robin(&profile.id, profile.keys.len());
        let attempts = profile.keys.len().min(MAX_KEY_ATTEMPTS);
        let mut last_error: Option<PluginError> = None;

        for attempt in 0..attempts {
            let key_name = &profile.keys[(start + attempt) % profile.keys.len()];
            let secret = match self.context.secret(key_name) {
                Ok(secret) => secret,
                Err(error) => {
                    last_error = Some(error);
                    continue;
                }
            };
            let authorization = format!("Bearer {}", String::from_utf8_lossy(secret.expose()));
            let mut headers: Vec<(&str, &str)> = Vec::new();
            if let Some((origin, path)) = target.relay.as_ref() {
                headers.push(("x-relay-target", origin.as_str()));
                headers.push(("x-relay-path", path.as_str()));
            }
            headers.push(("Authorization", authorization.as_str()));
            headers.push(("Content-Type", "application/json"));
            let response = self.context.http(HttpRequest {
                method: HttpMethod::Post,
                url: &target.url,
                headers: &headers,
                body: &body,
            })?;

            if response.status == 200 {
                return self.complete_chat(&response.body);
            }

            let snippet: String = String::from_utf8_lossy(&response.body)
                .chars()
                .take(200)
                .collect();
            let status = response.status;
            let error = PluginError::Host {
                operation: "http",
                message: format!("chat completions failed with status {status}: {snippet}"),
            };
            if RETRYABLE_STATUSES.contains(&status) {
                // Logging is best-effort here: a missing `log` grant must
                // not turn a retryable key failure into a hard stop.
                let _ = self.context.log(
                    LogLevel::Warn,
                    &format!(
                        "key `{key_name}` was rejected with status {status}; trying the next key"
                    ),
                );
                last_error = Some(error);
                continue;
            }
            return Err(error);
        }
        Err(last_error.unwrap_or_else(|| PluginError::Host {
            operation: "secret",
            message: format!("no API key is configured for provider `{}`", profile.name),
        }))
    }

    /// Turn a 200 chat-completions body into [`ChatOutput`] and fold its
    /// usage into the running totals.
    fn complete_chat(&mut self, body: &[u8]) -> Result<Vec<u8>, PluginError> {
        let completion: ChatCompletionResponse =
            serde_json::from_slice(body).map_err(|error| PluginError::Host {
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
            version: "0.2.3".parse().expect("`0.2.3` is a valid version"),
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
            "model.profiles.list" => self.list_profiles(input),
            "model.profiles.save" => {
                let output = self.save_profile(input)?;
                self.context.log(
                    LogLevel::Info,
                    "model.profiles.save stored a provider profile",
                )?;
                Ok(output)
            }
            "model.profiles.delete" => {
                let output = self.delete_profile(input)?;
                self.context.log(
                    LogLevel::Info,
                    "model.profiles.delete removed a provider profile",
                )?;
                Ok(output)
            }
            "model.relay.set" => {
                let output = self.set_relay(input)?;
                self.context
                    .log(LogLevel::Info, "model.relay.set stored the relay URL")?;
                Ok(output)
            }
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
        /// Named secrets, checked before the single fallback `secret`.
        secrets: std::collections::BTreeMap<String, Vec<u8>>,
        /// Canned responses consumed in order before falling back to `response`.
        responses: std::collections::VecDeque<HttpResponse>,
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
                secrets: std::collections::BTreeMap::new(),
                responses: std::collections::VecDeque::new(),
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

        fn with_named_secret(mut self, name: &str, value: &str) -> Self {
            self.secrets
                .insert(name.to_string(), value.as_bytes().to_vec());
            self
        }

        fn with_responses(mut self, responses: Vec<(u16, &[u8])>) -> Self {
            for (status, body) in responses {
                self.responses.push_back(HttpResponse {
                    status,
                    headers: Vec::new(),
                    body: body.to_vec(),
                });
            }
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
            Ok(self
                .responses
                .pop_front()
                .unwrap_or_else(|| self.response.clone()))
        }

        fn secret(&mut self, name: &str) -> Result<Secret, PluginError> {
            self.require(&Capability::Secrets)?;
            if let Some(bytes) = self.secrets.get(name) {
                return Ok(Secret::new(bytes.clone()));
            }
            if name != API_KEY_SECRET {
                return Err(PluginError::Host {
                    operation: "secret",
                    message: format!("no secret named `{name}`"),
                });
            }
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
        let mut context = RecordingContext::with(vec![
            Capability::Log,
            Capability::Kv,
            Capability::Secrets,
            Capability::Http(vec!["api.openai.com".to_string()]),
        ]);
        // A configured legacy endpoint without its Keystore key: the chat
        // must reach the missing secret and name it.
        context.kv.insert(
            "model:base_url".to_string(),
            b"https://api.openai.com/v1".to_vec(),
        );
        let mut plugin = ModelPlugin::new(context);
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
        assert_eq!(manifest.version.to_string(), "0.2.3");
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
                "model.usage",
                "model.profiles.list",
                "model.profiles.save",
                "model.profiles.delete",
                "model.relay.set"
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

    /// A reinstall with no legacy settings must not show a canned OpenAI
    /// profile; only a profile the operator adds exists, and deleting the
    /// last one stays empty.
    #[test]
    fn fresh_install_lists_no_profiles_and_deleting_the_last_keeps_it_empty() {
        let mut plugin = ModelPlugin::new(RecordingContext::with(vec![
            Capability::Kv,
            Capability::Secrets,
            Capability::Http(vec!["*".to_string()]),
        ]));

        let listed: Value = serde_json::from_slice(&plugin.list_profiles(b"{}").unwrap()).unwrap();
        assert_eq!(listed["profiles"], json!([]));
        let config: Value = serde_json::from_slice(&plugin.config_json().unwrap()).unwrap();
        assert_eq!(config["profiles"], json!([]));

        let error = plugin
            .chat(br#"{"model":"gpt-4o-mini","messages":[{"role":"user","content":"hi"}]}"#)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("no model provider profile is configured"),
            "got: {error}"
        );

        let added: Value = serde_json::from_slice(
            &plugin
                .save_profile(
                    br#"{"name":"Custom","base_url":"https://one.example/v1","keys":["k1"],"models":["m1"]}"#,
                )
                .unwrap(),
        )
        .unwrap();
        let id = added["profiles"][0]["id"].as_str().unwrap().to_string();
        let removed: Value = serde_json::from_slice(
            &plugin
                .delete_profile(
                    serde_json::to_string(&json!({ "id": id }))
                        .unwrap()
                        .as_bytes(),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(removed["profiles"], json!([]));

        let listed: Value = serde_json::from_slice(&plugin.list_profiles(b"{}").unwrap()).unwrap();
        assert_eq!(
            listed["profiles"],
            json!([]),
            "a stored empty list must not resurrect the legacy default"
        );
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

    /// Two profiles merge into one chat catalog, deduplicated in profile
    /// order, and the legacy single-provider settings become profile #1.
    #[test]
    fn profiles_save_round_trip_and_merge_models() {
        let mut plugin = ModelPlugin::new(configured("legacy-key"));
        let listed: Value = serde_json::from_slice(&plugin.list_profiles(b"{}").unwrap()).unwrap();
        assert_eq!(listed["profiles"].as_array().unwrap().len(), 1);
        assert_eq!(listed["profiles"][0]["id"], json!("default"));
        assert_eq!(listed["profiles"][0]["keys"], json!(["openai_api_key"]));
        assert_eq!(
            listed["profiles"][0]["base_url"],
            json!("https://api.openai.com/v1")
        );
        assert_eq!(
            listed["profiles"][0]["key_present"]["openai_api_key"],
            json!(true)
        );
        assert_eq!(listed["profiles"][0]["name"], json!("OpenAI"));

        let saved: Value = serde_json::from_slice(
            &plugin
                .save_profile(
                    br#"{"name":"Vercel AI","base_url":"https://api.example.com/v1/","keys":["vercel_key_1","vercel_key_2"],"models":["gpt-4o","gpt-4o-mini"],"relay_enabled":true}"#,
                )
                .unwrap(),
        )
        .unwrap();
        let profiles = saved["profiles"].as_array().unwrap();
        assert_eq!(profiles.len(), 2);
        let vercel = &profiles[1];
        assert_eq!(vercel["id"], json!("vercel-ai"));
        assert_eq!(vercel["base_url"], json!("https://api.example.com/v1"));
        assert_eq!(vercel["keys"], json!(["vercel_key_1", "vercel_key_2"]));
        assert_eq!(vercel["relay_enabled"], json!(true));
        assert_eq!(vercel["default_model"], json!("gpt-4o"));
        assert_eq!(vercel["key_present"]["vercel_key_1"], json!(false));

        let merged: Value = serde_json::from_slice(&plugin.proxy_models(b"{}").unwrap()).unwrap();
        let ids: Vec<&str> = merged["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|model| model["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["gpt-4o-mini", "gpt-4o"]);
    }

    /// A quota answer on one key must move on to the next key, and each chat
    /// starts one key further along than the last.
    #[test]
    fn keys_round_robin_and_fail_over_on_quota_errors() {
        let context = configured("")
            .with_named_secret("k1", "key-one")
            .with_named_secret("k2", "key-two")
            .with_named_secret("k3", "key-three")
            .with_responses(vec![
                (429, br#"{"error":"quota for key one"}"#),
                (
                    200,
                    br#"{"choices":[{"message":{"role":"assistant","content":"from two"}}]}"#,
                ),
                (
                    200,
                    br#"{"choices":[{"message":{"role":"assistant","content":"from two"}}]}"#,
                ),
                (
                    200,
                    br#"{"choices":[{"message":{"role":"assistant","content":"from three"}}]}"#,
                ),
            ]);
        let mut plugin = ModelPlugin::new(context);
        plugin
            .save_profile(
                br#"{"name":"Pool","base_url":"https://pool.example/v1","keys":["k1","k2","k3"],"models":["pool-model"],"default_model":"pool-model"}"#,
            )
            .unwrap();
        let request = br#"{"model":"pool-model","messages":[{"role":"user","content":"hi"}]}"#;

        let output: Value = serde_json::from_slice(&plugin.chat(request).unwrap()).unwrap();
        assert_eq!(output["content"], json!("from two"));
        let requests = &plugin.context.requests;
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].url, "https://pool.example/v1/chat/completions");
        let auth = |request: &CapturedRequest| {
            request
                .headers
                .iter()
                .find(|(name, _)| name == "Authorization")
                .map(|(_, value)| value.clone())
        };
        assert_eq!(auth(&requests[0]).as_deref(), Some("Bearer key-one"));
        assert_eq!(auth(&requests[1]).as_deref(), Some("Bearer key-two"));

        // Second chat starts at the next key in the rotation; third moves on.
        plugin.chat(request).unwrap();
        assert_eq!(
            auth(plugin.context.requests.last().unwrap()).as_deref(),
            Some("Bearer key-two")
        );
        plugin.chat(request).unwrap();
        assert_eq!(
            auth(plugin.context.requests.last().unwrap()).as_deref(),
            Some("Bearer key-three")
        );
    }

    /// A relay-enabled profile posts to the relay URL with the Worker
    /// contract headers; switching the profile off goes direct again.
    #[test]
    fn relay_enabled_profile_sends_the_worker_contract_headers() {
        let context = RecordingContext::with(vec![
            Capability::Log,
            Capability::Kv,
            Capability::Secrets,
            Capability::Http(vec!["*".to_string()]),
        ])
        .with_named_secret("relay_key", "sk-relay");
        let mut plugin = ModelPlugin::new(context);
        let saved: Value = serde_json::from_slice(
            &plugin
                .set_relay(br#"{"url":"https://relay.example.workers.dev/"}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            saved["relay_url"],
            json!("https://relay.example.workers.dev")
        );
        plugin
            .save_profile(
                br#"{"name":"Relayed","base_url":"https://upstream.example/v1","keys":["relay_key"],"models":["m-relay"],"relay_enabled":true}"#,
            )
            .unwrap();
        let request = br#"{"model":"m-relay","messages":[{"role":"user","content":"hi"}]}"#;
        plugin.chat(request).unwrap();
        let sent = plugin.context.requests.last().unwrap();
        assert_eq!(sent.url, "https://relay.example.workers.dev");
        let header = |name: &str| {
            sent.headers
                .iter()
                .find(|(header, _)| header == name)
                .map(|(_, value)| value.clone())
        };
        assert_eq!(
            header("x-relay-target").as_deref(),
            Some("https://upstream.example")
        );
        assert_eq!(
            header("x-relay-path").as_deref(),
            Some("/v1/chat/completions")
        );
        assert_eq!(header("Authorization").as_deref(), Some("Bearer sk-relay"));

        plugin
            .save_profile(br#"{"id":"relayed","relay_enabled":false}"#)
            .unwrap();
        plugin.chat(request).unwrap();
        assert_eq!(
            plugin.context.requests.last().unwrap().url,
            "https://upstream.example/v1/chat/completions"
        );
    }

    /// The add-profile dialog can list a draft endpoint's models before the
    /// profile exists, using keys already written to the Keystore.
    #[test]
    fn load_models_uses_the_draft_profile_and_its_keys() {
        let context = configured("")
            .with_named_secret("draft_key", "sk-draft")
            .with_response(200, br#"{"data":[{"id":"m-a"},{"id":"m-b"}]}"#);
        let mut plugin = ModelPlugin::new(context);
        let listed: Value = serde_json::from_slice(
            &plugin
                .list_models(br#"{"base_url":"https://draft.example/v1/","keys":["draft_key"]}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(listed["models"][0]["id"], json!("m-a"));
        let sent = &plugin.context.requests[0];
        assert_eq!(sent.url, "https://draft.example/v1/models");
        assert_eq!(
            sent.headers
                .iter()
                .find(|(name, _)| name == "Authorization")
                .map(|(_, value)| value.as_str()),
            Some("Bearer sk-draft")
        );
    }

    /// Saving refuses a non-http Base URL, a missing key pool and an empty
    /// model list rather than storing a profile that cannot work.
    #[test]
    fn profile_saves_reject_bad_input_and_delete_returns_the_rest() {
        let mut plugin = ModelPlugin::new(configured(""));
        for bad in [
            r#"{"name":"No scheme","base_url":"router.example/v1","keys":["k1"],"models":["m"]}"#,
            r#"{"name":"No keys","base_url":"https://x.example/v1","keys":[],"models":["m"]}"#,
            r#"{"name":"No models","base_url":"https://x.example/v1","keys":["k1"],"models":[]}"#,
            r#"{"name":"Bad key name","base_url":"https://x.example/v1","keys":["Bad Key"],"models":["m"]}"#,
        ] {
            let error = plugin.save_profile(bad.as_bytes()).unwrap_err();
            assert!(
                matches!(error, PluginError::InvalidInput { .. }),
                "{bad}: {error}"
            );
        }
        let added: Value = serde_json::from_slice(
            &plugin
                .save_profile(
                    br#"{"name":"One","base_url":"https://one.example/v1","keys":["k1"],"models":["m1"]}"#,
                )
                .unwrap(),
        )
        .unwrap();
        let id = added["profiles"][1]["id"].as_str().unwrap().to_string();
        let after: Value = serde_json::from_slice(
            &plugin
                .delete_profile(
                    serde_json::to_string(&json!({ "id": id }))
                        .unwrap()
                        .as_bytes(),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(after["profiles"].as_array().unwrap().len(), 1);
        assert!(plugin.delete_profile(br#"{"id":"missing"}"#).is_err());
    }
}
