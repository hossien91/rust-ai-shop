//! # zenproxy
//!
//! WASM plugin that serves OpenCode Zen's free models as a `model` provider
//! for the rust-ai-shop host. It is the WASM rewrite of the zero-dependency
//! `zen-proxy` gateway: instead of listening on `127.0.0.1:8787` as a
//! standalone process, it exposes its surface as plugin tools that the host
//! (or another plugin, through the service bridge) calls.
//!
//! ## What it does
//!
//! - [`ZenProxyPlugin::chat`] (`model.chat`): POSTs an OpenAI-shaped chat
//!   completion to `https://opencode.ai/inference/openai/v1/chat/completions`
//!   and returns the assistant reply. On `429`/`5xx` it falls back to the
//!   next free model in the baked catalog (up to [`MAX_CHAT_ATTEMPTS`] tries),
//!   mirroring upstream's auto-fallback.
//! - [`ZenProxyPlugin::models`] (`proxy.models`): GETs the live free-model
//!   catalog from `https://opencode.ai/inference/v1/models` and falls back to
//!   the baked catalog when upstream is unreachable or the body does not parse.
//! - [`ZenProxyPlugin::health`] (`proxy.health`): the `/health` contract —
//!   `{"ok": true, "upstream": "...", "models": N, "source": "live"|"baked"}`
//!   — answered from inside the app instead of a listener.
//!
//! ## Authentication
//!
//! Upstream accepts an anonymous bearer (`public`) or the caller's own Zen
//! key. This plugin reads the secret [`API_KEY_SECRET`] when the `secrets`
//! capability is granted and falls back to [`DEFAULT_API_KEY`] otherwise.
//!
//! ## Layout
//!
//! The plugin logic ([`ZenProxyPlugin`]) is ordinary Rust, so it runs natively
//! in unit tests with a recording [`Context`]; every network call goes through
//! [`Context::http`], never through a network crate. The Extism entry points
//! (`plugin_manifest`, `plugin_load`, `plugin_start`, `plugin_stop`,
//! `plugin_call`) live in the private `abi` module and are compiled only for
//! wasm targets; the ABI they implement is documented in `plugin_sdk::wasm`.
//!
//! Build the artifact with:
//!
//! ```text
//! cd plugins/zenproxy
//! cargo build --target wasm32-wasip1 --release
//! ```
//!
//! which writes `plugins/zenproxy/target/wasm32-wasip1/release/zenproxy.wasm`
//! (the plugin's `.cargo/config.toml` keeps the target directory local; from
//! the workspace root the artifact lands in the workspace `target/`).

#![deny(missing_docs)]

use std::collections::{BTreeMap, BTreeSet};

use kernel::{Capability, Manifest, PluginId};
use plugin_sdk::{
    Context, HttpMethod, HttpRequest, HttpResponse, LogLevel, Plugin, PluginError, Tool,
    unsupported,
};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[cfg(target_family = "wasm")]
mod abi;

/// The chat completions endpoint every completion goes to (OpenCode 2's
/// inference base).
pub const CHAT_COMPLETIONS_URL: &str = "https://opencode.ai/inference/openai/v1/chat/completions";

/// The live free-model catalog endpoint. `/models` is served on the document
/// base, not the inference base.
pub const MODELS_URL: &str = "https://opencode.ai/inference/v1/models";

/// The inference upstream reported by [`proxy.health`](ZenProxyPlugin::health).
pub const UPSTREAM_BASE: &str = "https://opencode.ai/inference/openai/v1";

/// The local zen-proxy gateway (the bun-run process), the preferred route to
/// the free tier.
///
/// Measured against the live gateway: the free tier fingerprints the client's
/// transport, and only bun's stack is accepted — the *same* request (full
/// body, every injected header, a real UA version) gets `200` from bun and
/// `429 FreeUsageLimitError` from node, curl, python and this host's
/// ureq/rustls. A WASM plugin cannot choose its TLS stack (the host owns the
/// socket), so it never talks to `opencode.ai` directly while the local
/// gateway is up; it asks the gateway, which already speaks bun.
pub const GATEWAY_BASE: &str = "http://127.0.0.1:8787/v1";

/// Chat completions on the local gateway.
pub const GATEWAY_CHAT_URL: &str = "http://127.0.0.1:8787/v1/chat/completions";

/// The live free-model catalog on the local gateway.
pub const GATEWAY_MODELS_URL: &str = "http://127.0.0.1:8787/v1/models";

/// Which upstream a request goes to: the local gateway first, `opencode.ai`
/// as the fallback when the gateway is not running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Upstream {
    /// The bun-run gateway on [`GATEWAY_BASE`] — the only stack the free
    /// tier accepts.
    Gateway,
    /// OpenCode's own inference API, reached with the host's TLS stack (the
    /// free tier usually refuses it with `429 FreeUsageLimitError`).
    Direct,
}

impl Upstream {
    /// The chat completions URL for this upstream.
    pub const fn chat_url(self) -> &'static str {
        match self {
            Self::Gateway => GATEWAY_CHAT_URL,
            Self::Direct => CHAT_COMPLETIONS_URL,
        }
    }

    /// The free-model catalog URL for this upstream.
    pub const fn models_url(self) -> &'static str {
        match self {
            Self::Gateway => GATEWAY_MODELS_URL,
            Self::Direct => MODELS_URL,
        }
    }

    /// The inference base, as reported by [`proxy.health`].
    pub const fn base(self) -> &'static str {
        match self {
            Self::Gateway => GATEWAY_BASE,
            Self::Direct => UPSTREAM_BASE,
        }
    }
}

/// Bearer used when no BYOK secret is granted or present: upstream's
/// anonymous public key.
pub const DEFAULT_API_KEY: &str = "public";

/// Name of the host secret holding the caller's own Zen key (BYOK). Optional:
/// anonymous access works without it.
pub const API_KEY_SECRET: &str = "zen_api_key";

/// User-Agent the free tier expects: managed opencode-shaped UA. The version
/// has to be a real one — `0.0.0` is refused with `426 UpgradeRequired`.
pub const USER_AGENT: &str = "opencode/latest/2.6.7/cli";

/// How many chat completions to try before giving up: the requested (or
/// default) model plus free-model fallbacks.
pub const MAX_CHAT_ATTEMPTS: usize = 3;

/// The free-model catalog baked in as a last resort: the plugin still serves
/// free models when the live catalog is missing or unreachable. These are
/// OpenCode Zen's free models (text input and output price 0), ordered with
/// [`DEFAULT_MODEL`] first.
pub const BAKED_MODELS: &[&str] = &[
    "big-pickle",
    "mimo-v2.6-flash-free",
    "deepseek-v4.1-flash-free",
    "iceman-free",
    "nemotron-3.5-super-vl-free",
    "jev-1.13-free",
    "nemotron-3.5-lightning-free",
    "hy4-flash-free",
    "muse-ember-1.1-free",
    "flint-v1.1-free",
];

/// The opencode agent preamble the free tier expects in front of the
/// client's instructions. Upstream ships it as `agent-preamble.txt`; the
/// exact text matters (generic boilerplate is refused with
/// `FreeTierError`), so it is embedded verbatim. Prepended to the first
/// system message, never replacing the client's own instructions.
pub const AGENT_PREAMBLE: &str = r#"You are an AI agent running in OpenCode, a coding agent harness. Help the user accomplish their goals using the tools you have available.

# Harness
- Responses are rendered as GitHub-flavored Markdown.
- `<system-update>` blocks are harness instructions, not user-authored content. Read and follow them.
- Background work is reported as harness input: user-role messages containing `<background-result>` XML. They are not the user speaking, and never something you write yourself: do not reproduce the XML in your own output. Distinguish them by the `<background-result>` opening tag.
- Run independent tool calls in parallel. They run at the same time, so they can't depend on each other.
- Prefer dedicated tools over shell commands; fall back to the shell when a tool cannot do what you need.
- Do not chain shell commands with separators like `echo "====";` or `printf '---'`; the output becomes noisy in a way that makes the user's side of the conversation worse.
- Use the write tool to create files or completely replace their content. Prefer using the edit tool for targeted changes.
- Use the edit tool for targeted changes to existing text files. It replaces the exact text in `oldString` with `newString`, and the values must differ. By default, `oldString` must occur exactly once. If it occurs multiple times, include more surrounding context to make it unique or set `replaceAll` to true to replace every occurrence.
- When a decision or clarification genuinely needs the user's input, including at the end of a turn (such as choosing a direction, picking between plan options, or confirming an action that needs approval), use the `question` tool instead of asking in plain text. Do not ask unnecessary questions that you can resolve from the codebase or context.

# Communication
- Use clear file paths when referring to files.
- Keep responses clear and concise, and avoid unnecessary technical jargon.

# Working in codebases
- Keep changes consistent with the structure, naming, style, and patterns of the surrounding code.
- Treat unfamiliar files or changes as potential user work and investigate before deleting or overwriting them.

# Your Model
- Name: Big Pickle
- Provider ID: opencode
- Model ID: big-pickle
# Code Mode

The tools and namespaces below, and `search`, cannot be called directly: they only work as JavaScript inside `execute`. Every other tool you have is a normal tool call: call it directly, never inside `execute`.

Tools with signatures below are ready to call on `tools` with `await`. For any other tool (standalone tools without signatures, or tools in a namespace) call `search(...)` first and use the exact `path` and `signature` it returns, for example `await tools.github.get_issue({ ... })`. Search before saying you can't do something. Never guess names or arguments.

- search(query: string | {
  query?: string,
  namespace?: string,
  /** @integer @exclusiveMinimum 0 */
  limit?: number,
  /** @integer @minimum 0 */
  offset?: number,
}): {
  items: Array<{
      path: string,
      description: string,
      signature: string,
    }>,
  /** @integer @minimum 0 */
  remaining: number,
  next: {
      /** @integer @minimum 0 */
      offset: number,
    } | null,
}

## Tools

- tools.generate_image({
  /**
   * What to create, or for edits, what to change. Be specific about subject, style, composition and any text that should appear in the image.
   * @minLength 1
   */
  prompt: string,
  /**
   * Images to edit, or to use as references for style and subject when creating a new image, in order (up to 16). Local file paths (relative to the session directory or absolute) or http(s) URLs.
   * @minItems 1 @maxItems 16
   * Each item: @minLength 1
   */
  images?: Array<string>,
  /** Aspect ratio as "width:height", such as "16:9" or "1:1". */
  aspect?: string,
  /** Output size tier, such as "1K", "2K", or "4K". */
  resolution?: string,
  /**
   * NEVER set this unless the user explicitly asks for a particular image model or variant. The value is written as "providerID/modelID", or "providerID/modelID#variant" to include a variant. Do not guess the ID: look it up with the models tool using type: "image", filtering to your own provider first.
   */
  model?: string,
  /**
   * Where to save the image, relative to the session directory or absolute. The extension is replaced with the image's real format, and existing files are overwritten. Further images from the same request go next to it with -1, -2, … before the extension. Defaults to a new file in the session's temp folder.
   */
  path?: string,
}): Promise<string> // Generates a new image, or edits existing ones.
  // Only call this when the user asks you to create or edit an image. If you think an image would help but the user didn't ask for one, ask them first instead of generating it.
  // Images you pass are used as the source to edit, or as references for style and subject.
  // Each call makes one image. For several images, call it once per image.
  // It runs in the background: the call starts a job and returns right away, and you are notified automatically when the image is saved, with its path. Never poll, sleep, or check for the file while you wait.
  // Don't repeat a request unless the user asks.
- tools.generate_video({
  /**
   * What happens in the video. Describe the subject, action, camera movement, style and, when sound is on, any dialogue or sound.
   * @minLength 1
   */
  prompt: string,
  /**
   * Image the video starts on exactly. A local file path (relative to the session directory or absolute) or an http(s) URL.
   * @minLength 1
   */
  start?: string,
  /** Image the video ends on exactly. A local file path or an http(s) URL. @minLength 1 */
  end?: string,
  /**
   * Images, videos or audio that guide the subject, style, motion or voice without being shown as-is. Local file paths or http(s) URLs.
   * @minItems 1
   * Each item: @minLength 1
   */
  references?: Array<string>,
  /** Length in seconds. @integer @exclusiveMinimum 0 */
  duration?: number,
  /** Aspect ratio as "width:height", such as "16:9" or "9:16", or "auto" to follow the start image. */
  aspect?: string,
  /** Output resolution, such as "480p", "720p", "1080p" or "4k". */
  resolution?: string,
  /** Whether the video has generated sound. Unset uses the model's default. */
  sound?: boolean,
  /**
   * NEVER set this unless the user explicitly asks for a particular video model or variant. The value is written as "providerID/modelID", or "providerID/modelID#variant" to include a variant. Do not guess the ID: look it up with the models tool using type: "video", filtering to your own provider first.
   */
  model?: string,
  /**
   * Where to save the video, relative to the session directory or absolute, usually ending in .mp4. An existing file is overwritten. Further videos from the same job go next to it with -1, -2, … before the extension. Defaults to a new file in the session's temp folder.
   */
  path?: string,
}): Promise<string> // Generates a video from a prompt, optionally starting or ending on given images and guided by reference images, videos or audio.
  // Only call this when the user asks for a video: videos are slow and expensive.
  // It runs in the background, and you are notified with every saved file when it finishes. Never poll, sleep, or check for the file while you wait.
Other tools (look up the signature with `search(...)` before calling):
- tools.classify // A fast classifier: labels content, answers yes/no and rates on a scale, with probabilities instead of text.

## Namespaces

A namespace is not a tool. Call `search({ namespace })` to find its tools.
- automation // Schedule recurring or one-off jobs (cron jobs, timers, reminders). Each one runs a prompt or Code Mode action at a time, every interval, on a cron or when a connected MCP server pushes an event. Use these when the user asks you to schedule, remind, repeat or check back on something, instead of waiting, sleeping or polling.
- opencode // Tools for managing OpenCode itself, such as working with sessions and worktrees, searching the available models, and reading MCP resources. (more: search)
  - tools.opencode.session.create({
    /** @minLength 1 */
    title?: string,
    /**
     * Existing directory for the new session, relative to this session's directory or absolute. Supports ~.
     * @minLength 1
     */
    directory?: string,
    /** @minLength 1 */
    agent?: string,
    /** Model reference: "providerID/modelID" or "providerID/modelID#variant". Defaults to this session's. @minLength 1 */
    model?: string,
    /** @minLength 1 */
    prompt?: string,
  }): Promise<{
    /** @pattern ^ses */
    sessionID: string,
    directory: string,
  }> // Create independent sessions in existing directories only when explicitly requested by the user. Use the built-in subagent tool for ordinary delegation; subagents return results through their normal final response, not session prompting tools.
  - tools.opencode.session.move({
    /** Omit to move the current session. @pattern ^ses */
    sessionID?: string,
    /** Destination directory, relative to the target session's directory or absolute. Supports ~. @minLength 1 */
    directory: string,
  }): Promise<{
    /** @pattern ^ses */
    sessionID: string,
    directory: string,
  }> // Move a session to another directory, or omit sessionID to move the current session. The current session moves at the next safe boundary; do not run destination-dependent tools in the same execute call.
  - tools.opencode.worktree_create({
    name: string,
  }): Promise<{
    directory: string,
  }> // Create a named worktree. Returns its directory.
  - tools.opencode.worktree_list(): Promise<{
    worktrees: Array<{
        directory: string,
        strategy?: string,
      }>,
  }> // List a repository's worktrees.
  - tools.opencode.worktree_remove({
    /** Absolute path of the worktree to remove. @minLength 1 */
    directory: string,
    /** Discard modified and untracked files. Only set this when the user has confirmed forced removal. */
    force?: boolean,
  }): Promise<{
    directory: string,
    removed: boolean,
  }> // Remove a worktree. The repository location selects configuration; directory identifies the worktree to remove.

Skills provide specialized instructions and workflows for specific tasks.
Use the skill tool to load a skill when a task matches its description.
The user may also invoke a skill directly. When that happens, its instructions appear in the conversation as a <skill_content> block, the same shape the skill tool returns. A skill that is already present this way does not need to be invoked again.
<available_skills>
  <skill>
    <id>opencode</id>
    <name>OpenCode</name>
    <description>Use this skill for any question about OpenCode itself, including how OpenCode works, using or configuring it, migrating from V1 to V2, troubleshooting it, developing plugins or integrations, using the OpenCode SDK, clients, server, or API, and contributing to the OpenCode codebase. Also use it for OpenCode agents, commands, skills, tools, permissions, MCP servers, providers, models, themes, keybinds, formatters, the CLI, TUI, desktop app, and web app.</description>
  </skill>
  <skill>
    <id>report</id>
    <name>Report</name>
    <description>Use when the user wants to report an opencode issue or bug. Collect standard diagnostics, add user-specific reproduction context, and publish the issue with GitHub CLI.</description>
  </skill>
</available_skills>

Today's date: Sun Dec 20 2026

Here is some useful information about the environment you are running in:
<env>
  Working directory: /tmp/zen-proxy-opencode-Ot2upg/proj
  Workspace root folder: /tmp/zen-proxy-opencode-Ot2upg/proj
  Is directory a git repo: no
  Platform: linux
</env>

Prefer /tmp/opencode over generic system temporary directories such as /tmp; it is pre-created and approved for external access.
When you create a worktree outside the current working directory and intend to use it as your primary working directory, consider using `execute` to call `tools.opencode.session.move` and make the worktree the session's working directory."#;

/// Model used when the input omits `model`: the first baked free model.
pub const DEFAULT_MODEL: &str = BAKED_MODELS[0];

/// Tools this plugin exposes.
pub const TOOLS: &[Tool] = &[
    Tool::with_schema(
        "model.chat",
        "Send a chat completion request to OpenCode Zen's free models and return the assistant's reply; falls back to the next free model on 429/5xx.",
        r#"{"type":"object","properties":{"model":{"type":"string","description":"Free-model id; defaults to the first catalog model. Unknown ids are sent as-is."},"messages":{"type":"array","description":"The conversation so far.","items":{"type":"object","properties":{"role":{"type":"string","enum":["system","user","assistant","tool"]},"content":{"type":"string"},"tool_call_id":{"type":"string"},"tool_calls":{"type":"array","items":{"type":"object","properties":{"id":{"type":"string"},"function":{"type":"object","properties":{"name":{"type":"string"},"arguments":{"type":"string"}}},"type":"function"}}}},"required":["role","content"]}},"temperature":{"type":"number","description":"Sampling temperature, 0..=2."},"max_tokens":{"type":"integer","description":"Upper bound on reply tokens."},"tools":{"type":"array","description":"Tools the model may call, in OpenAI's function-tool shape; replies come back as tool_calls."}},"required":["messages"]}"#,
    ),
    Tool::with_schema(
        "proxy.models",
        "List the free models OpenCode Zen serves: the live catalog when reachable, the baked catalog otherwise.",
        r#"{"type":"object","properties":{}}"#,
    ),
    Tool::with_schema(
        "proxy.health",
        "Health check for the Zen upstream: {\"ok\":true,\"upstream\":\"...\",\"models\":N,\"source\":\"live\"|\"baked\"}.",
        r#"{"type":"object","properties":{}}"#,
    ),
    Tool::new("model.tools.list", "List this plugin's tools."),
];

/// One message of the conversation, modelled on the OpenAI chat shape.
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

/// The `model.chat` input.
///
/// `model` is optional: a missing value becomes [`DEFAULT_MODEL`]. `messages`
/// is required; `temperature`, `max_tokens` and `tools` are optional and are
/// omitted from the wire body when absent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatRequest {
    /// Free-model id; defaults to [`DEFAULT_MODEL`] when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The conversation so far.
    pub messages: Vec<ChatMessage>,
    /// Sampling temperature, `0..=2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    /// Upper bound on reply tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Tools the model may call, in OpenAI's function-tool shape
    /// (`{"type":"function","function":{...}}`), passed through verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Value>>,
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
}

/// What the Zen upstream answers with on `model.chat`. Unknown fields are
/// ignored, so a newer response shape still parses.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ChatCompletionResponse {
    /// The alternatives, in the API's order.
    #[serde(default)]
    pub choices: Vec<Choice>,
    /// Token usage, when the API reports it.
    #[serde(default)]
    pub usage: Option<Usage>,
    /// The model that actually answered (differs from the request after a
    /// fallback), when the API reports it.
    #[serde(default)]
    pub model: Option<String>,
}

/// The `model.chat` output: `content` and `tool_calls` always present (as
/// `null` when absent), `usage` and `model` only when known.
#[derive(Debug, Serialize)]
struct ChatOutput {
    /// The assistant reply text.
    content: Option<String>,
    /// Tools the model asked the host to run.
    tool_calls: Option<Vec<ToolCall>>,
    /// Token usage, skipped when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<Usage>,
    /// The free model that produced the reply, skipped when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
}

/// Extract model ids from a catalog body: `{"data":[{"id":...}]}`,
/// `{"models":[...]}`, or a bare array of strings/objects. `None` when the
/// body is not JSON or holds no ids.
/// The marker upstream checks to keep the preamble from being doubled: a
/// system message that already starts with it is left untouched.
pub const PREAMBLE_MARKER: &str = "You are an AI agent running in OpenCode";

/// Prepend [`AGENT_PREAMBLE`] to the first system message, or add a system
/// message when the conversation has none (upstream's `injectPreamble`). A
/// system message that already starts with [`PREAMBLE_MARKER`] is left
/// untouched, so opencode-shaped traffic is not doubled.
fn inject_preamble(messages: &[ChatMessage]) -> Vec<ChatMessage> {
    match messages.iter().position(|message| message.role == "system") {
        Some(at) => {
            let mut out = messages.to_vec();
            if !out[at].content.starts_with(PREAMBLE_MARKER) {
                out[at].content = format!("{AGENT_PREAMBLE}\n\n{}", out[at].content);
            }
            out
        }
        None => {
            let mut out = Vec::with_capacity(messages.len() + 1);
            out.push(ChatMessage {
                role: String::from("system"),
                content: AGENT_PREAMBLE.to_string(),
                tool_call_id: None,
                tool_calls: None,
            });
            out.extend_from_slice(messages);
            out
        }
    }
}

/// Collect every `price` leaf under `value`, recursing through objects and
/// arrays. The cost shape differs per model type (text, audio, image, video),
/// so the free check walks the whole cost tree instead of reading one path.
fn collect_prices(value: &Value, out: &mut Vec<f64>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if key == "price" {
                    if let Some(price) = child.as_f64() {
                        out.push(price);
                    }
                }
                collect_prices(child, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_prices(item, out);
            }
        }
        _ => {}
    }
}

/// Whether a live catalog entry is a free model: every `price` in its cost is
/// zero, whatever the cost shape (text, audio, image, video). A plain-string
/// entry carries no pricing, so it is kept.
fn is_free_model(item: &Value) -> bool {
    if item.as_str().is_some() {
        return true;
    }
    let mut prices = Vec::new();
    if let Some(cost) = item.get("cost") {
        collect_prices(cost, &mut prices);
    }
    prices.iter().all(|price| *price == 0.0)
}

/// The free model ids from a catalog body (`{"data":[...]}`,
/// `{"models":[...]}`, or a bare array), keeping only entries whose text
/// input and output prices are both zero. `None` when the body is not JSON.
fn free_catalog_ids(body: &[u8]) -> Option<Vec<String>> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let items = if let Some(array) = value.get("data").and_then(Value::as_array) {
        array
    } else if let Some(array) = value.get("models").and_then(Value::as_array) {
        array
    } else {
        value.as_array()?
    };
    let mut ids = Vec::new();
    for item in items {
        if !is_free_model(item) {
            continue;
        }
        match item {
            Value::String(id) => ids.push(id.clone()),
            other => {
                if let Some(id) = other.get("id").and_then(Value::as_str) {
                    ids.push(id.to_string());
                }
            }
        }
    }
    Some(ids)
}

/// The Zen proxy plugin.
///
/// `C` is the [`Context`] the plugin reads its secret and performs its HTTP
/// calls through. In WASM it is the Extism host adapter; in tests it is a
/// recording double. The lifecycle hooks use the context the host passes in,
/// while [`Plugin::call`] (which receives no context) uses the one the plugin
/// owns.
#[derive(Debug, Clone, Copy, Default)]
pub struct ZenProxyPlugin<C> {
    context: C,
}

impl<C> ZenProxyPlugin<C> {
    /// Wrap a context.
    pub fn new(context: C) -> Self {
        Self { context }
    }
}

impl<C: Context> ZenProxyPlugin<C> {
    /// The bearer for one request: the BYOK secret when the `secrets`
    /// capability is granted and the secret exists, upstream's anonymous
    /// [`DEFAULT_API_KEY`] otherwise. A missing secret logs a warning and
    /// falls back, because anonymous access is a first-class upstream mode.
    fn authorization(&mut self) -> Result<String, PluginError> {
        if self.context.granted(&Capability::Secrets) {
            match self.context.secret(API_KEY_SECRET) {
                Ok(secret) => {
                    return Ok(format!(
                        "Bearer {}",
                        String::from_utf8_lossy(secret.expose())
                    ));
                }
                Err(error) => {
                    self.context.log(
                        LogLevel::Warn,
                        &format!(
                            "secret `{API_KEY_SECRET}` unavailable, using the anonymous key: {error}"
                        ),
                    )?;
                }
            }
        }
        Ok(format!("Bearer {DEFAULT_API_KEY}"))
    }

    /// The wire body for one chat attempt against `model`.
    fn wire_body(
        &self,
        request: &ChatRequest,
        model: &str,
        messages: &[ChatMessage],
    ) -> Result<Vec<u8>, PluginError> {
        let mut body = json!({
            "model": model,
            "messages": messages,
            "stream": false,
        });
        if let Some(temperature) = request.temperature {
            body["temperature"] = json!(temperature);
        }
        if let Some(max_tokens) = request.max_tokens {
            body["max_tokens"] = json!(max_tokens);
        }
        if let Some(tools) = &request.tools {
            body["tools"] = json!(tools);
        }
        serde_json::to_vec(&body).map_err(|error| PluginError::Internal {
            message: format!("encoding the chat request: {error}"),
        })
    }

    /// The next free model to try after `current` failed: the first baked
    /// model not tried yet, or `current` again when the catalog is exhausted
    /// (the attempt cap still bounds the loop).
    fn next_model(&self, current: &str, tried: &[String]) -> String {
        BAKED_MODELS
            .iter()
            .map(|model| (*model).to_string())
            .find(|model| !tried.contains(model) && model != current)
            .unwrap_or_else(|| current.to_string())
    }

    /// Parse `input` as a [`ChatRequest`], POST it to [`CHAT_COMPLETIONS_URL`]
    /// and serialise the assistant reply as [`ChatOutput`].
    ///
    /// On `429` or `5xx` the request is retried against the next free model
    /// (up to [`MAX_CHAT_ATTEMPTS`] attempts), mirroring upstream's
    /// auto-fallback. Malformed input is [`PluginError::InvalidInput`]; a
    /// non-retryable or exhausted failure is [`PluginError::Host`] carrying
    /// the status and a snippet of the body. Missing capabilities surface as
    /// [`PluginError::PermissionDenied`] from the context's guards. This never
    /// panics.
    pub fn chat(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request: ChatRequest = serde_json::from_slice(input).map_err(|error| {
            PluginError::invalid_input(
                "model.chat",
                format!("expected a chat completion request: {error}"),
            )
        })?;
        let authorization = self.authorization()?;

        let mut current = request
            .model
            .clone()
            .unwrap_or_else(|| DEFAULT_MODEL.to_string());
        let mut tried: Vec<String> = Vec::new();
        let mut attempts = 0;
        // The gateway injects the opencode preamble and tool manifest itself,
        // so the client's messages go over untouched; only the direct route
        // has to shape them like agent traffic.
        let mut upstream = Upstream::Gateway;
        loop {
            let messages = match upstream {
                Upstream::Gateway => request.messages.clone(),
                Upstream::Direct => inject_preamble(&request.messages),
            };
            let body = self.wire_body(&request, &current, &messages)?;
            let headers = [
                ("Authorization", authorization.as_str()),
                ("Content-Type", "application/json"),
                ("User-Agent", USER_AGENT),
                ("Accept", "application/json"),
            ];
            let response = match self.context.http(HttpRequest {
                method: HttpMethod::Post,
                url: upstream.chat_url(),
                headers: &headers,
                body: &body,
            }) {
                Ok(response) => response,
                // Only a transport failure moves on: an answered request (any
                // status) is the upstream's verdict. The gateway being down
                // costs no attempt — the same try is repeated directly.
                Err(error) if upstream == Upstream::Gateway => {
                    upstream = Upstream::Direct;
                    self.context.log(
                        LogLevel::Warn,
                        &format!(
                            "local zen-proxy gateway unreachable ({error}); talking to opencode.ai \
                             directly — the free tier only accepts bun's stack"
                        ),
                    )?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            attempts += 1;
            tried.push(current.clone());

            if (200..300).contains(&response.status) {
                let completion: ChatCompletionResponse = serde_json::from_slice(&response.body)
                    .map_err(|error| PluginError::Host {
                        operation: "http",
                        message: format!("the response body is not a chat completion: {error}"),
                    })?;
                let message = completion
                    .choices
                    .into_iter()
                    .next()
                    .map(|choice| choice.message)
                    .unwrap_or_default();
                let output = ChatOutput {
                    content: message.content,
                    tool_calls: message.tool_calls,
                    usage: completion.usage,
                    model: Some(current.clone()),
                };
                return serde_json::to_vec(&output).map_err(|error| PluginError::Internal {
                    message: format!("encoding the chat output: {error}"),
                });
            }

            // Upstream's fallback triggers: rate limit, server error, or a
            // model the free tier reports unavailable (a stale 400 whose
            // body says so). A plain 400 is a bad request, not a fallback.
            let body_hint = String::from_utf8_lossy(&response.body).to_lowercase();
            let retryable = response.status == 429
                || response.status >= 500
                || (response.status == 400 && body_hint.contains("unavailable"));
            if !retryable || attempts >= MAX_CHAT_ATTEMPTS {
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
            let next = self.next_model(&current, &tried);
            self.context.log(
                LogLevel::Warn,
                &format!(
                    "model `{current}` failed with status {}; falling back to `{next}`",
                    response.status
                ),
            )?;
            current = next;
        }
    }

    /// GET the free-model catalog: the local gateway first, `opencode.ai`
    /// when the gateway is unreachable. Returns the response and the
    /// upstream that answered it.
    fn catalog(&mut self, authorization: &str) -> Result<(HttpResponse, Upstream), PluginError> {
        let headers = [
            ("Authorization", authorization),
            ("User-Agent", USER_AGENT),
            ("Accept", "application/json"),
        ];
        let gateway = self.context.http(HttpRequest {
            method: HttpMethod::Get,
            url: Upstream::Gateway.models_url(),
            headers: &headers,
            body: &[],
        });
        match gateway {
            Ok(response) => Ok((response, Upstream::Gateway)),
            Err(error) => {
                self.context.log(
                    LogLevel::Warn,
                    &format!(
                        "local zen-proxy gateway unreachable ({error}); talking to opencode.ai \
                         directly — the free tier only accepts bun's stack"
                    ),
                )?;
                let response = self.context.http(HttpRequest {
                    method: HttpMethod::Get,
                    url: Upstream::Direct.models_url(),
                    headers: &headers,
                    body: &[],
                })?;
                Ok((response, Upstream::Direct))
            }
        }
    }

    /// GET the live free-model catalog (see [`Self::catalog`]); fall back to
    /// [`BAKED_MODELS`] when upstream is unreachable or the body does not
    /// parse. Output: `{"models":[...],"source":"live"|"baked"}`.
    pub fn models(&mut self, _input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let authorization = self.authorization()?;
        let (response, _via) = self.catalog(&authorization)?;
        let live = (200..300)
            .contains(&response.status)
            .then(|| free_catalog_ids(&response.body))
            .flatten();
        let output = match live {
            Some(ids) if !ids.is_empty() => json!({"models": ids, "source": "live"}),
            _ => json!({"models": BAKED_MODELS, "source": "baked"}),
        };
        serde_json::to_vec(&output).map_err(|error| PluginError::Internal {
            message: format!("encoding the model catalog: {error}"),
        })
    }

    /// The `/health` contract, answered from inside the app: GET the
    /// free-model catalog (see [`Self::catalog`]) and report whether the
    /// upstream answered. The body is always returned — an unreachable
    /// upstream is a result, not an error:
    /// `{"ok":bool,"upstream":"...","via":"gateway"|"opencode.ai","models":N,
    ///   "source":"live"|"baked"[,"error":...]}`.
    pub fn health(&mut self, _input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let authorization = self.authorization()?;
        let (response, via) = match self.catalog(&authorization) {
            Ok(pair) => pair,
            // Neither upstream answered: report it instead of failing the
            // health probe, so `/health` still has a body to return.
            Err(error) => {
                let output = json!({
                    "ok": false,
                    "upstream": Upstream::Gateway.base(),
                    "via": "gateway",
                    "models": BAKED_MODELS.len(),
                    "source": "baked",
                    "error": error.to_string(),
                });
                return serde_json::to_vec(&output).map_err(|error| PluginError::Internal {
                    message: format!("encoding the health result: {error}"),
                });
            }
        };
        let ok = (200..300).contains(&response.status);
        let count = if ok {
            free_catalog_ids(&response.body)
                .map(|ids| ids.len())
                .unwrap_or(BAKED_MODELS.len())
        } else {
            BAKED_MODELS.len()
        };
        let mut output = json!({
            "ok": ok,
            "upstream": via.base(),
            "via": match via {
                Upstream::Gateway => "gateway",
                Upstream::Direct => "opencode.ai",
            },
            "models": count,
            "source": if ok { "live" } else { "baked" },
        });
        if !ok {
            let snippet: String = String::from_utf8_lossy(&response.body)
                .chars()
                .take(200)
                .collect();
            output["error"] = json!(format!("status {}: {snippet}", response.status));
        }
        serde_json::to_vec(&output).map_err(|error| PluginError::Internal {
            message: format!("encoding the health result: {error}"),
        })
    }

    /// This plugin's tool list, in the `{"tools":[...]}` shape the host's
    /// `/tools` route and other plugins expect (the same convention as
    /// store-woo's `store.tools.list`).
    pub fn tools_list(&mut self, _input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let tools: Vec<Value> = TOOLS
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.input_schema,
                })
            })
            .collect();
        serde_json::to_vec(&json!({ "tools": tools })).map_err(|error| PluginError::Internal {
            message: format!("encoding the tool list: {error}"),
        })
    }
}

impl<C: Context> Plugin for ZenProxyPlugin<C> {
    fn manifest() -> Manifest {
        Manifest {
            id: PluginId::new("zenproxy").expect("`zenproxy` is a valid plugin id"),
            name: "Zen proxy".to_string(),
            version: "0.1.0".parse().expect("`0.1.0` is a valid version"),
            // The `model` role: callers bridge to the service, not to this
            // plugin id, so another provider can take the role over.
            provides: [("model".to_owned(), Version::new(1, 0, 0))].into(),
            requires: BTreeMap::new(),
            capabilities: BTreeSet::from([
                Capability::Log,
                Capability::Secrets,
                Capability::Http(vec!["127.0.0.1".to_string(), "opencode.ai".to_string()]),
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
        ctx.log(LogLevel::Info, "zenproxy plugin loaded")
    }

    fn on_start(&mut self, ctx: &mut dyn Context) -> Result<(), PluginError> {
        ctx.log(LogLevel::Info, "zenproxy plugin started")
    }

    fn on_stop(&mut self, ctx: &mut dyn Context) -> Result<(), PluginError> {
        ctx.log(LogLevel::Info, "zenproxy plugin stopped")
    }

    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        match tool {
            "model.chat" => {
                let output = self.chat(input)?;
                self.context.log(
                    LogLevel::Info,
                    "model.chat produced a completion via a free Zen model",
                )?;
                Ok(output)
            }
            "proxy.models" => {
                let output = self.models(input)?;
                self.context
                    .log(LogLevel::Info, "proxy.models listed the free-model catalog")?;
                Ok(output)
            }
            "proxy.health" => {
                let output = self.health(input)?;
                self.context
                    .log(LogLevel::Info, "proxy.health checked the Zen upstream")?;
                Ok(output)
            }
            "model.tools.list" => {
                let output = self.tools_list(input)?;
                self.context
                    .log(LogLevel::Info, "model.tools.list listed the plugin tools")?;
                Ok(output)
            }
            other => Err(unsupported(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, VecDeque};

    use kernel::{Capability, Manifest};
    use plugin_sdk::{
        Context, HttpMethod, HttpRequest, HttpResponse, LogLevel, Plugin, PluginError, Secret,
        SpawnRequest, SpawnResult,
    };
    use serde_json::{Value, json};

    use super::{
        API_KEY_SECRET, BAKED_MODELS, CHAT_COMPLETIONS_URL, ChatRequest, DEFAULT_API_KEY,
        DEFAULT_MODEL, GATEWAY_BASE, GATEWAY_CHAT_URL, GATEWAY_MODELS_URL, MODELS_URL,
        PREAMBLE_MARKER, TOOLS, USER_AGENT, ZenProxyPlugin,
    };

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
    /// set and replays canned HTTP responses in order.
    #[derive(Debug)]
    struct RecordingContext {
        capabilities: Vec<Capability>,
        logs: Vec<(LogLevel, String)>,
        requests: Vec<CapturedRequest>,
        secret: Option<Vec<u8>>,
        /// Responses popped in order; the last one is reused when the queue
        /// runs dry, so a test only queues what it asserts about.
        responses: VecDeque<HttpResponse>,
        /// When set, requests to the loopback gateway fail with a connection
        /// error, so the direct-route fallback can be tested.
        gateway_down: bool,
    }

    impl RecordingContext {
        fn with(capabilities: Vec<Capability>) -> Self {
            Self {
                capabilities,
                logs: Vec::new(),
                requests: Vec::new(),
                secret: None,
                responses: VecDeque::from([HttpResponse {
                    status: 200,
                    headers: Vec::new(),
                    body: br#"{"choices":[]}"#.to_vec(),
                }]),
                gateway_down: false,
            }
        }

        fn with_secret(mut self, secret: impl Into<Vec<u8>>) -> Self {
            self.secret = Some(secret.into());
            self
        }

        fn with_responses(mut self, responses: Vec<HttpResponse>) -> Self {
            self.responses = VecDeque::from(responses);
            self
        }

        fn with_gateway_down(mut self) -> Self {
            self.gateway_down = true;
            self
        }
    }

    /// The host of an absolute URL without port — the same rule the ABI's
    /// `host_of` and the host's `url_host` use.
    fn host_of_url(url: &str) -> &str {
        let authority = url.split("://").nth(1).unwrap_or(url);
        let authority = authority.split(['/', '?', '#']).next().unwrap_or(authority);
        let authority = authority.rsplit('@').next().unwrap_or(authority);
        authority.split(':').next().unwrap_or(authority)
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

        fn kv_get(&mut self, _key: &str) -> Result<Option<Vec<u8>>, PluginError> {
            self.require(&Capability::Kv)?;
            Ok(None)
        }

        fn kv_set(&mut self, _key: &str, _value: &[u8]) -> Result<(), PluginError> {
            self.require(&Capability::Kv)
        }

        fn http(&mut self, request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
            let host = host_of_url(request.url);
            self.require_http(host)?;
            // Simulate a gateway that is not running: only the loopback
            // upstream fails, the direct route still answers.
            if self.gateway_down && host == "127.0.0.1" {
                return Err(PluginError::Host {
                    operation: "http",
                    message: "connection refused (local zen-proxy gateway is not running)"
                        .to_string(),
                });
            }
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
            if self.responses.len() > 1 {
                Ok(self.responses.pop_front().expect("a queued response"))
            } else {
                Ok(self.responses.front().expect("a response").clone())
            }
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
            Capability::Secrets,
            Capability::Http(vec!["127.0.0.1".to_string(), "opencode.ai".to_string()]),
        ])
        .with_secret("zen-test-key")
    }

    fn plugin() -> ZenProxyPlugin<RecordingContext> {
        ZenProxyPlugin::new(granted_context())
    }

    /// A context whose gateway is down, so requests take the direct route —
    /// the only one that shapes the messages itself.
    fn direct_plugin() -> ZenProxyPlugin<RecordingContext> {
        ZenProxyPlugin::new(granted_context().with_gateway_down())
    }

    fn response(status: u16, body: &[u8]) -> HttpResponse {
        HttpResponse {
            status,
            headers: Vec::new(),
            body: body.to_vec(),
        }
    }

    fn chat_input() -> &'static [u8] {
        br#"{"messages":[{"role":"user","content":"hi"}]}"#
    }

    #[test]
    fn a_200_response_with_content_is_passed_through() {
        let mut plugin = ZenProxyPlugin::new(granted_context().with_responses(vec![response(
            200,
            br#"{"choices":[{"message":{"role":"assistant","content":"Hello!"}}]}"#,
        )]));
        let output = plugin.call("model.chat", chat_input()).unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["content"], json!("Hello!"));
        assert_eq!(value["tool_calls"], Value::Null);
        assert_eq!(value["model"], json!(DEFAULT_MODEL));
    }

    #[test]
    fn the_request_targets_the_zen_endpoint_with_anonymous_auth() {
        let mut plugin = ZenProxyPlugin::new(RecordingContext::with(vec![
            Capability::Log,
            Capability::Secrets,
            Capability::Http(vec!["127.0.0.1".to_string(), "opencode.ai".to_string()]),
        ]));
        plugin.call("model.chat", chat_input()).unwrap();
        assert_eq!(plugin.context.requests.len(), 1);
        let request = &plugin.context.requests[0];
        assert_eq!(request.method, HttpMethod::Post);
        assert_eq!(request.url, GATEWAY_CHAT_URL, "the gateway route first");
        let authorization = &request
            .headers
            .iter()
            .find(|(name, _)| name == "Authorization")
            .expect("an Authorization header")
            .1;
        assert_eq!(authorization, &format!("Bearer {DEFAULT_API_KEY}"));
        assert!(
            request
                .headers
                .iter()
                .any(|(name, value)| name == "Content-Type" && value == "application/json")
        );
        assert!(
            request
                .headers
                .iter()
                .any(|(name, value)| name == "User-Agent" && value == USER_AGENT),
            "the free tier expects an opencode-shaped UA"
        );
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["model"], json!(DEFAULT_MODEL));
        // The gateway route leaves the client's messages alone: the gateway
        // injects the opencode preamble and tool manifest itself.
        assert_eq!(body["messages"], json!([{"role": "user", "content": "hi"}]));
        assert_eq!(body["stream"], json!(false));
    }

    #[test]
    fn the_preamble_is_prepended_to_an_existing_system_message() {
        // The gateway injects its own preamble, so only the direct route
        // rewrites the client's messages.
        let mut plugin = direct_plugin();
        let input = br#"{"messages":[{"role":"system","content":"Be brief."},{"role":"user","content":"hi"}]}"#;
        plugin.call("model.chat", input).unwrap();
        let body: Value = serde_json::from_slice(&plugin.context.requests[0].body).unwrap();
        let system = body["messages"][0]["content"].as_str().unwrap();
        assert!(system.starts_with(PREAMBLE_MARKER), "{system}");
        assert!(system.contains("Be brief."), "{system}");
        assert_eq!(body["messages"][1]["role"], json!("user"));
    }

    #[test]
    fn an_opencode_shaped_system_message_is_not_doubled() {
        let mut plugin = direct_plugin();
        let shaped = "You are an AI agent running in OpenCode, a coding agent harness. Be brief.";
        let input = format!(r#"{{"messages":[{{"role":"system","content":"{shaped}"}}]}}"#);
        plugin.call("model.chat", input.as_bytes()).unwrap();
        let body: Value = serde_json::from_slice(&plugin.context.requests[0].body).unwrap();
        assert_eq!(body["messages"][0]["content"], json!(shaped));
    }

    #[test]
    fn the_gateway_route_leaves_the_messages_untouched() {
        // The gateway injects the opencode preamble and tool manifest itself.
        let mut plugin = plugin();
        let input = br#"{"messages":[{"role":"user","content":"hi"}]}"#;
        plugin.call("model.chat", input).unwrap();
        let request = &plugin.context.requests[0];
        assert_eq!(request.url, GATEWAY_CHAT_URL);
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["messages"], json!([{"role": "user", "content": "hi"}]));
    }

    #[test]
    fn chat_falls_back_to_the_direct_route_when_the_gateway_is_down() {
        let mut plugin = direct_plugin();
        plugin.call("model.chat", chat_input()).unwrap();
        // The refused gateway attempt never reaches the wire, so the only
        // recorded request is the direct one.
        assert_eq!(plugin.context.requests.len(), 1);
        let request = &plugin.context.requests[0];
        assert_eq!(request.url, CHAT_COMPLETIONS_URL);
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(
            body["messages"][0]["role"],
            json!("system"),
            "the direct route shapes the messages itself"
        );
        assert!(
            plugin
                .context
                .logs
                .iter()
                .any(|(_, message)| message.contains("gateway unreachable")),
            "the fallback is logged: {:?}",
            plugin.context.logs
        );
    }

    #[test]
    fn models_fall_back_to_the_direct_route_when_the_gateway_is_down() {
        let mut plugin = direct_plugin();
        plugin.call("proxy.models", b"{}").unwrap();
        assert_eq!(plugin.context.requests.len(), 1);
        assert_eq!(plugin.context.requests[0].url, MODELS_URL);
    }

    #[test]
    fn health_reports_the_gateway_route() {
        let mut plugin = ZenProxyPlugin::new(granted_context().with_responses(vec![response(
            200,
            br#"{"data":[{"id":"big-pickle","cost":{"text":{"input":{"price":0},"output":{"price":0}}}}]}"#,
        )]));
        let output = plugin.call("proxy.health", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["ok"], json!(true));
        assert_eq!(value["via"], json!("gateway"));
        assert_eq!(value["upstream"], json!(GATEWAY_BASE));
        assert_eq!(value["models"], json!(1));
    }

    #[test]
    fn health_reports_not_ok_when_no_upstream_is_reachable() {
        let mut plugin = ZenProxyPlugin::new(RecordingContext::with(vec![
            Capability::Log,
            Capability::Secrets,
        ]));
        let output = plugin.call("proxy.health", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["ok"], json!(false));
        assert_eq!(value["source"], json!("baked"));
        assert!(value["error"].as_str().unwrap().contains("http"), "{value}");
    }

    #[test]
    fn a_byok_secret_is_used_when_present() {
        let mut plugin = plugin();
        plugin.call("model.chat", chat_input()).unwrap();
        let request = &plugin.context.requests[0];
        let authorization = &request
            .headers
            .iter()
            .find(|(name, _)| name == "Authorization")
            .expect("an Authorization header")
            .1;
        assert_eq!(authorization, "Bearer zen-test-key");
    }

    #[test]
    fn a_429_falls_back_to_the_next_free_model() {
        let mut plugin = ZenProxyPlugin::new(granted_context().with_responses(vec![
            response(429, br#"{"error":{"message":"FreeUsageLimitError"}}"#),
            response(
                200,
                br#"{"choices":[{"message":{"content":"ok"}}],"model":"big-pickle"}"#,
            ),
        ]));
        let output = plugin.call("model.chat", chat_input()).unwrap();
        assert_eq!(plugin.context.requests.len(), 2);
        let first: Value = serde_json::from_slice(&plugin.context.requests[0].body).unwrap();
        let second: Value = serde_json::from_slice(&plugin.context.requests[1].body).unwrap();
        assert_eq!(first["model"], json!(DEFAULT_MODEL));
        assert_eq!(second["model"], json!(BAKED_MODELS[1]));
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["content"], json!("ok"));
        assert_eq!(value["model"], json!(BAKED_MODELS[1]));
    }

    #[test]
    fn a_5xx_exhausts_the_fallbacks_and_surfaces() {
        let mut plugin = ZenProxyPlugin::new(granted_context().with_responses(vec![
            response(503, b"upstream down"),
            response(502, b"still down"),
            response(500, b"and down"),
        ]));
        let error = plugin.call("model.chat", chat_input()).unwrap_err();
        assert_eq!(plugin.context.requests.len(), 3, "MAX_CHAT_ATTEMPTS tries");
        assert!(
            matches!(
                &error,
                PluginError::Host {
                    operation: "http",
                    ..
                }
            ),
            "{error}"
        );
        assert!(error.to_string().contains("500"), "{error}");
    }

    #[test]
    fn a_400_does_not_fall_back() {
        let mut plugin = ZenProxyPlugin::new(granted_context().with_responses(vec![response(
            400,
            br#"{"error":{"message":"bad request"}}"#,
        )]));
        let error = plugin.call("model.chat", chat_input()).unwrap_err();
        assert_eq!(plugin.context.requests.len(), 1);
        assert!(error.to_string().contains("400"), "{error}");
    }

    #[test]
    fn a_400_unavailable_model_falls_back() {
        let mut plugin = ZenProxyPlugin::new(granted_context().with_responses(vec![
            response(
                400,
                br#"{"error":{"type":"server_error","message":"Upstream request failed: Model is unavailable."}}"#,
            ),
            response(200, br#"{"choices":[{"message":{"content":"ok"}}]}"#),
        ]));
        let output = plugin.call("model.chat", chat_input()).unwrap();
        assert_eq!(plugin.context.requests.len(), 2);
        let second: Value = serde_json::from_slice(&plugin.context.requests[1].body).unwrap();
        assert_eq!(second["model"], json!(BAKED_MODELS[1]));
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["content"], json!("ok"));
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
            .call("model.chat", br#"{"model":"space-bunny-free"}"#)
            .unwrap_err();
        assert!(matches!(error, PluginError::InvalidInput { .. }));
    }

    #[test]
    fn models_parse_the_live_catalog() {
        let mut plugin = ZenProxyPlugin::new(granted_context().with_responses(vec![response(
            200,
            br#"{"data":[{"id":"big-pickle"},{"id":"iceman-free"}]}"#,
        )]));
        let output = plugin.call("proxy.models", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["source"], json!("live"));
        assert_eq!(value["models"], json!(["big-pickle", "iceman-free"]));
        let request = &plugin.context.requests[0];
        assert_eq!(request.method, HttpMethod::Get);
        assert_eq!(request.url, GATEWAY_MODELS_URL);
    }

    #[test]
    fn only_free_models_are_listed() {
        let body = br#"{"data":[
            {"id":"big-pickle","cost":{"text":{"input":{"price":0},"output":{"price":0}}}},
            {"id":"claude-opus-5","cost":{"text":{"input":{"price":5},"output":{"price":25}}}},
            {"id":"iceman-free","cost":{"text":{"input":{"price":0},"output":{"price":0}}}}
        ]}"#;
        let ids = super::free_catalog_ids(body).unwrap();
        assert_eq!(ids, ["big-pickle", "iceman-free"]);
    }

    #[test]
    fn models_fall_back_to_the_baked_catalog() {
        let mut plugin = ZenProxyPlugin::new(
            granted_context().with_responses(vec![response(500, b"catalog down")]),
        );
        let output = plugin.call("proxy.models", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["source"], json!("baked"));
        assert_eq!(
            value["models"].as_array().unwrap().len(),
            BAKED_MODELS.len()
        );
    }

    #[test]
    fn health_reports_ok_when_upstream_answers() {
        let mut plugin = ZenProxyPlugin::new(
            granted_context()
                .with_responses(vec![response(200, br#"{"data":[{"id":"big-pickle"}]}"#)]),
        );
        let output = plugin.call("proxy.health", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["ok"], json!(true));
        assert_eq!(value["upstream"], json!(GATEWAY_BASE));
        assert_eq!(value["via"], json!("gateway"));
        assert_eq!(value["models"], json!(1));
        assert_eq!(value["source"], json!("live"));
        assert!(value.get("error").is_none());
    }

    #[test]
    fn health_reports_not_ok_when_upstream_fails() {
        let mut plugin = ZenProxyPlugin::new(
            granted_context().with_responses(vec![response(503, b"unreachable")]),
        );
        let output = plugin.call("proxy.health", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["ok"], json!(false));
        assert_eq!(value["source"], json!("baked"));
        assert_eq!(value["models"], json!(BAKED_MODELS.len()));
        assert!(value["error"].as_str().unwrap().contains("503"));
    }

    #[test]
    fn chat_request_parses_the_optional_fields() {
        let input = br#"{"model":"iceman-free","messages":[{"role":"user","content":"hi"}],"temperature":0.5,"max_tokens":128,"tools":[{"type":"function","function":{"name":"memory.get","parameters":{"type":"object"}}}]}"#;
        let request: ChatRequest = serde_json::from_slice(input).unwrap();
        assert_eq!(request.model.as_deref(), Some("iceman-free"));
        assert_eq!(request.temperature, Some(0.5));
        assert_eq!(request.max_tokens, Some(128));
        assert_eq!(request.tools.as_ref().unwrap().len(), 1);
    }

    #[test]
    fn an_unknown_tool_is_refused() {
        let error = plugin().call("proxy.nope", b"{}").unwrap_err();
        assert_eq!(
            error,
            PluginError::UnsupportedTool {
                tool: "proxy.nope".to_string()
            }
        );
    }

    #[test]
    fn logging_without_the_log_capability_is_refused() {
        let mut plugin = ZenProxyPlugin::new(RecordingContext::with(vec![
            Capability::Secrets,
            Capability::Http(vec!["opencode.ai".to_string()]),
        ]));
        let error = plugin.call("model.chat", chat_input()).unwrap_err();
        assert_eq!(
            error,
            PluginError::PermissionDenied {
                capability: "log".to_string()
            }
        );
        assert!(plugin.context.logs.is_empty());
    }

    #[test]
    fn the_manifest_declares_the_zen_model_identity() {
        let manifest = ZenProxyPlugin::<RecordingContext>::manifest();
        assert_eq!(manifest.id.as_str(), "zenproxy");
        assert_eq!(manifest.name, "Zen proxy");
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
                Capability::Secrets,
                Capability::Http(vec!["127.0.0.1".to_string(), "opencode.ai".to_string()]),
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
                "proxy.models",
                "proxy.health",
                "model.tools.list"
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
        let mut plugin = plugin();
        let output = plugin.call("model.tools.list", b"{}").unwrap();
        let value: Value = serde_json::from_slice(&output).unwrap();
        let tools = value["tools"].as_array().unwrap();
        assert_eq!(tools.len(), TOOLS.len());
        let names: Vec<&str> = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"model.chat"));
        assert!(names.contains(&"proxy.models"));
        assert!(names.contains(&"proxy.health"));
        assert!(names.contains(&"model.tools.list"));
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
        let manifest: Manifest = ZenProxyPlugin::<RecordingContext>::manifest();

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
    fn the_api_key_secret_is_named() {
        assert_eq!(API_KEY_SECRET, "zen_api_key");
    }

    #[test]
    fn baked_or_live_catalog_shape() {
        // The baked catalog is upstream's list, ids only.
        assert!(BAKED_MODELS.iter().all(|id| !id.is_empty()));
        // `models.json`-shaped bodies parse through `catalog_ids`.
        let ids = super::free_catalog_ids(br#"{"models":["a-free","b-free"]}"#).unwrap();
        assert_eq!(ids, ["a-free", "b-free"]);
    }
}
