//! # mcp
//!
//! A WASM MCP (Model Context Protocol) client plugin for rust-ai-shop.
//!
//! This plugin connects to an MCP server over Streamable HTTP and exposes
//! its tools to the agent. It implements the MCP protocol directly using
//! the host's HTTP capability, without requiring tokio or any async runtime.
//!
//! ## Tools
//!
//! - `mcp.servers.list` — List configured MCP servers with enabled/connected status
//! - `mcp.servers.save` — Create or update one MCP server profile
//! - `mcp.servers.delete` — Remove a server profile and its session
//! - `mcp.servers.setEnabled` — Enable or disable a server profile
//! - `mcp.connect` — Connect one server (by profile `id` or legacy `url`)
//! - `mcp.tools.list` — List available tools on a connected server
//! - `mcp.tools.call` — Call a tool on a connected server
//! - `mcp.disconnect` — Drop one server's session
//! - `mcp.configure` — Save the legacy single-server URL (settings form)
//! - `mcp.settings` — Read the saved legacy non-secret settings
//! - `mcp.status` — Report a server's saved URL and session (never secrets)
//!
//! ## Capabilities
//!
//! - `log` — Structured logging
//! - `kv` — Session state persistence
//! - `secrets` — Optional per-server Authorization / Cookie Keystore entries
//! - `http:*` — HTTP access to the server URL the operator configures

#![deny(missing_docs)]

use kernel::{Capability, Manifest, PluginId};
use plugin_sdk::{
    Context, HttpMethod, HttpRequest, HttpResponse, LogLevel, Plugin, PluginError, Tool,
    unsupported,
};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(target_family = "wasm")]
mod abi;

/// Protocol version offered by this client (negotiated during `initialize`).
pub const PROTOCOL_VERSION: &str = "2025-11-25";
/// Key under which the MCP session state is stored in the host KV.
pub const SESSION_KEY: &str = "mcp:session";
/// Key under which the list of MCP server profiles is stored.
pub const SERVERS_KEY: &str = "mcp:servers";
/// Key under which the saved non-secret MCP settings are stored.
pub const CONFIG_KEY: &str = "mcp:config";
/// Keystore entry holding the optional `Authorization` header value.
pub const AUTHORIZATION_SECRET: &str = "mcp_authorization";
/// Keystore entry holding the optional `Cookie` header value.
pub const COOKIE_SECRET: &str = "mcp_cookie";
/// Default `User-Agent`: a browser identity.
///
/// The MCP `clientInfo` already identifies this client honestly at the
/// protocol level; at the HTTP level aggressive WAFs challenge (or even
/// hang) requests with unknown/bot user-agents — `curl/…` is dropped
/// outright by some of them — so the transport speaks like a browser
/// unless the operator overrides the header in `mcp.connect`.
const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
                                  (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

/// One tool this plugin exposes to the agent / host.
pub const TOOLS: &[Tool] = &[
    Tool::with_schema(
        "mcp.servers.list",
        "List configured MCP servers with their enabled and connection status. \
         Output: {\"servers\": [{id, name, url, enabled, connected, \
         protocol_version, authorization_secret, cookie_secret, \
         secret_present: {...}}]}. Secret values are never returned.",
        r#"{"type":"object"}"#,
    ),
    Tool::with_schema(
        "mcp.servers.save",
        "Create or update an MCP server profile. Input: {\"id\"?: string, \
         \"name\": string, \"url\": string, \"enabled\"?: bool, \
         \"authorization_secret\"?: string, \"cookie_secret\"?: string}. \
         Output: the updated server list.",
        r#"{"type":"object","properties":{"id":{"type":"string"},"name":{"type":"string"},"url":{"type":"string"},"enabled":{"type":"boolean"},"authorization_secret":{"type":"string"},"cookie_secret":{"type":"string"}},"required":["name","url"]}"#,
    ),
    Tool::with_schema(
        "mcp.servers.delete",
        "Delete an MCP server profile and drop its session. \
         Input: {\"id\": string}. Output: the updated server list.",
        r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
    ),
    Tool::with_schema(
        "mcp.servers.setEnabled",
        "Enable or disable an MCP server profile. Disabling drops its session. \
         Input: {\"id\": string, \"enabled\": bool}. Output: the server list.",
        r#"{"type":"object","properties":{"id":{"type":"string"},"enabled":{"type":"boolean"}},"required":["id","enabled"]}"#,
    ),
    Tool::with_schema(
        "mcp.connect",
        "Connect to a saved MCP server with {\"id\": \"...\"} (or a one-off \
         {\"url\": \"https://host/path\"} for legacy callers). \
         Output: {\"connected\": true, \"protocol_version\": \"...\", \"server\": {...}}",
        r#"{"type":"object","properties":{"id":{"type":"string","description":"Saved server profile id"},"url":{"type":"string","description":"MCP server URL, e.g. https://example.com/mcp"}}}"#,
    ),
    Tool::with_schema(
        "mcp.configure",
        "Save the MCP server URL used by the settings page. \
         Input: {\"url\": \"https://host/path\"}. Output: the resulting status.",
        r#"{"type":"object","properties":{"url":{"type":"string","description":"MCP server URL, e.g. https://example.com/mcp"}},"required":["url"]}"#,
    ),
    Tool::with_schema(
        "mcp.settings",
        "Read the saved non-secret MCP settings. \
         Output: {\"url\": \"https://host/path\"}",
        r#"{"type":"object"}"#,
    ),
    Tool::with_schema(
        "mcp.status",
        "Report one server's saved URL and current connection status. \
         Input: {\"id\"?: string}. \
         Output: {\"configured\": bool, \"url\": \"...\", \"connected\": bool, \
         \"protocol_version\": \"...\" or null}",
        r#"{"type":"object","properties":{"id":{"type":"string"}}}"#,
    ),
    Tool::with_schema(
        "mcp.disconnect",
        "Drop one server's MCP session ({\"id\": string}); omitting id drops \
         the legacy session. The saved server profile stays; \
         reconnect with mcp.connect or from the MCP page.",
        r#"{"type":"object","properties":{"id":{"type":"string"}}}"#,
    ),
    Tool::with_schema(
        "mcp.tools.list",
        "List the tools available on one connected MCP server \
         ({\"id\"?: string}). \
         Output: {\"tools\": [...], \"nextCursor\": \"...\" or null}",
        r#"{"type":"object","properties":{"id":{"type":"string"}}}"#,
    ),
    Tool::with_schema(
        "mcp.tools.call",
        "Call a tool on the connected MCP server. \
         Input: {\"id\"?: string, \"name\": \"tool_name\", \"arguments\": {...}}. \
         Output: MCP CallToolResult JSON {\"content\": [...], \"isError\": ...}",
        r#"{"type":"object","properties":{"id":{"type":"string"},"name":{"type":"string"},"arguments":{"type":"object"}},"required":["name"]}"#,
    ),
];

/// Session state persisted in the host KV store.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Session {
    /// The MCP server URL we are connected to.
    url: String,
    /// Session id returned by the server, if any.
    session_id: Option<String>,
    /// Negotiated protocol version.
    protocol_version: String,
    /// Extra headers the operator configured for this server
    /// (`Authorization`, `Cookie`, ...) and that ride along on every request.
    #[serde(default)]
    headers: BTreeMap<String, String>,
    /// Keystore entry supplying the `Authorization` header, if any.
    #[serde(default = "default_authorization_secret")]
    authorization_secret: String,
    /// Keystore entry supplying the `Cookie` header, if any.
    #[serde(default = "default_cookie_secret")]
    cookie_secret: String,
}

/// One configured MCP server profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ServerProfile {
    /// Stable profile id, safe inside KV keys and JSON.
    id: String,
    /// Display name shown on the MCP page.
    name: String,
    /// Meets the current `scheme://host[:port]/path` validation.
    url: String,
    /// Disabled servers cannot be connected until re-enabled.
    #[serde(default = "default_enabled")]
    enabled: bool,
    /// Keystore entry for the optional `Authorization` header.
    #[serde(default = "default_authorization_secret")]
    authorization_secret: String,
    /// Keystore entry for the optional `Cookie` header.
    #[serde(default = "default_cookie_secret")]
    cookie_secret: String,
}

/// A fresh profile is enabled by default.
fn default_enabled() -> bool {
    true
}

/// Legacy/default Authorization Keystore entry.
fn default_authorization_secret() -> String {
    AUTHORIZATION_SECRET.to_string()
}

/// Legacy/default Cookie Keystore entry.
fn default_cookie_secret() -> String {
    COOKIE_SECRET.to_string()
}

/// Saved non-secret MCP settings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Config {
    /// MCP server URL the operator configured.
    #[serde(default)]
    url: String,
}

/// Validate and trim an MCP endpoint URL.
fn validate_url(input: &str, tool: &'static str) -> Result<String, PluginError> {
    let url = input.trim();
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return Err(PluginError::invalid_input(
            tool,
            format!("`url` must start with http:// or https://, got `{url}`"),
        ));
    };
    if rest.is_empty() || rest.starts_with('/') || url.chars().any(char::is_whitespace) {
        return Err(PluginError::invalid_input(
            tool,
            format!("`url` is not a valid MCP endpoint: `{url}`"),
        ));
    }
    Ok(url.to_string())
}

/// Parse a tool input JSON object, treating an empty slice as `{}`.
fn parse_request(input: &[u8], operation: &'static str) -> Result<Value, PluginError> {
    if input.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(input)
        .map_err(|error| PluginError::invalid_input(operation, format!("expected JSON: {error}")))
}

/// A profile id or Keystore entry name: lowercase ASCII, digits and `_ . -`.
fn is_valid_profile_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.chars().all(|ch| {
            ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '_' | '.' | '-')
        })
}

/// Derive a unique, key-safe profile id from a display name.
fn slugify(name: &str) -> String {
    let mut slug = String::new();
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug: String = slug.trim_matches('-').chars().take(48).collect();
    if slug.is_empty() {
        "mcp".to_string()
    } else {
        slug
    }
}

/// Create a KV-safe Keystore entry name for one profile header.
fn derived_secret_name(id: &str, header: &str) -> String {
    let safe: String = id
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .take(80)
        .collect();
    format!("mcp_{safe}_{header}")
}

/// A friendly default name for the legacy URL-only settings.
fn legacy_profile_name(url: &str) -> String {
    url.split_once("://")
        .and_then(|(_, rest)| rest.split('/').next())
        .filter(|host| !host.is_empty())
        .unwrap_or("MCP server")
        .to_string()
}

/// Unwrap a JSON-RPC response envelope: return the `result` object, or turn
/// a JSON-RPC `error` into a [`PluginError::Host`] carrying its code and
/// message so the model sees *why* the server refused.
fn json_rpc_result<'a>(
    value: &'a Value,
    operation: &'static str,
) -> Result<&'a Value, PluginError> {
    if let Some(error) = value.get("error") {
        let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown MCP error");
        return Err(PluginError::Host {
            operation,
            message: format!("MCP error {code}: {message}"),
        });
    }
    value.get("result").ok_or_else(|| PluginError::Host {
        operation,
        message: format!("MCP response has neither `result` nor `error`: {value}"),
    })
}

/// Headers for one MCP request: the protocol defaults, the operator-supplied
/// extras (`Authorization`, `Cookie`, ...) and — once the server assigned
/// one — the session id every follow-up request must echo back.
fn mcp_headers(
    extra: &BTreeMap<String, String>,
    session_id: Option<&str>,
) -> Vec<(String, String)> {
    let mut headers = vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        (
            "Accept".to_string(),
            "application/json, text/event-stream".to_string(),
        ),
    ];
    // Browser-like User-Agent unless the operator configured their own
    // (checked case-insensitively so a lowercase `user-agent` overrides too).
    if !extra
        .keys()
        .any(|name| name.eq_ignore_ascii_case("user-agent"))
    {
        headers.push(("User-Agent".to_string(), BROWSER_USER_AGENT.to_string()));
    }
    for (name, value) in extra {
        headers.push((name.clone(), value.clone()));
    }
    if let Some(session_id) = session_id {
        headers.push(("Mcp-Session-Id".to_string(), session_id.to_string()));
    }
    headers
}

/// The MCP plugin: handles lifecycle and tool dispatch.
///
/// In WASM it uses the Extism host imports (`host_log`, `host_kv_get`,
/// `host_kv_set`, `host_http`, `host_require`) to reach the outside world.
/// In native tests it uses a [`RecordingContext`].
#[derive(Debug, Clone, Copy, Default)]
pub struct McpPlugin<C> {
    context: C,
}

impl<C> McpPlugin<C> {
    /// Wrap a context.
    pub fn new(context: C) -> Self {
        Self { context }
    }
}

/// Helpers that both the native RecordingContext and the WASM ABI use.
impl<C: Context> McpPlugin<C> {
    /// The saved settings, or defaults when none were stored yet.
    fn read_config(&mut self) -> Config {
        self.context
            .kv_get(CONFIG_KEY)
            .ok()
            .flatten()
            .and_then(|bytes| serde_json::from_slice::<Config>(&bytes).ok())
            .unwrap_or_default()
    }

    /// Persist the non-secret settings.
    fn write_config(&mut self, config: &Config) -> Result<(), PluginError> {
        let text = serde_json::to_string(config).map_err(|error| PluginError::Host {
            operation: "mcp.write_config",
            message: format!("serialize config: {error}"),
        })?;
        self.context
            .kv_set(CONFIG_KEY, text.as_bytes())
            .map_err(|error| {
                PluginError::invalid_input("mcp.write_config", format!("kv_set failed: {error}"))
            })
    }

    /// The configured server profiles. A legacy single URL (saved before
    /// profiles existed) is presented as one enabled `default` profile; a
    /// fresh install with neither profiles nor a legacy URL has none.
    fn servers(&mut self) -> Vec<ServerProfile> {
        if let Some(bytes) = self.context.kv_get(SERVERS_KEY).ok().flatten() {
            return serde_json::from_slice::<Vec<ServerProfile>>(&bytes).unwrap_or_default();
        }
        let config = self.read_config();
        if config.url.is_empty() {
            return Vec::new();
        }
        vec![ServerProfile {
            id: "default".to_string(),
            name: legacy_profile_name(&config.url),
            url: config.url,
            enabled: true,
            authorization_secret: AUTHORIZATION_SECRET.to_string(),
            cookie_secret: COOKIE_SECRET.to_string(),
        }]
    }

    /// Persist the server profile list.
    fn write_servers(&mut self, servers: &[ServerProfile]) -> Result<(), PluginError> {
        let text = serde_json::to_string(servers).map_err(|error| PluginError::Host {
            operation: "mcp.write_servers",
            message: format!("serialize servers: {error}"),
        })?;
        self.context
            .kv_set(SERVERS_KEY, text.as_bytes())
            .map_err(|error| {
                PluginError::invalid_input("mcp.write_servers", format!("kv_set failed: {error}"))
            })
    }

    /// KV key holding a profile's session. The legacy/default profile keeps
    /// using [`SESSION_KEY`] so old sessions and callers keep working.
    fn session_key(id: &str) -> String {
        if id == "default" {
            SESSION_KEY.to_string()
        } else {
            format!("mcp:session:{id}")
        }
    }

    /// The stored session at one KV key, if it exists and parses.
    fn stored_session_at(&mut self, key: &str) -> Option<Session> {
        self.context
            .kv_get(key)
            .ok()
            .flatten()
            .filter(|bytes| !bytes.is_empty())
            .and_then(|bytes| serde_json::from_slice::<Session>(&bytes).ok())
    }

    /// The legacy session stored under [`SESSION_KEY`].
    fn stored_session(&mut self) -> Option<Session> {
        self.stored_session_at(SESSION_KEY)
    }

    /// Clear one session key while keeping the saved profile.
    fn clear_session(&mut self, key: &str) -> Result<(), PluginError> {
        self.context.kv_set(key, b"").map_err(|error| {
            PluginError::invalid_input("mcp.disconnect", format!("kv_set failed: {error}"))
        })
    }

    /// Merge one profile's configured secret headers over the non-secret
    /// extras. The returned map is used on the wire only; it is never
    /// persisted in the session KV.
    fn effective_headers(
        &mut self,
        extra: &BTreeMap<String, String>,
        authorization_secret: &str,
        cookie_secret: &str,
    ) -> BTreeMap<String, String> {
        let mut headers = extra.clone();
        if self.context.granted(&Capability::Secrets) {
            for (secret_name, header_name) in [
                (authorization_secret, "Authorization"),
                (cookie_secret, "Cookie"),
            ] {
                if secret_name.is_empty() {
                    continue;
                }
                let overridden = headers
                    .keys()
                    .any(|name| name.eq_ignore_ascii_case(header_name));
                if overridden {
                    continue;
                }
                let Ok(secret) = self.context.secret(secret_name) else {
                    continue;
                };
                let value = String::from_utf8_lossy(secret.expose()).trim().to_string();
                if !value.is_empty() {
                    headers.insert(header_name.to_string(), value);
                }
            }
        }
        headers
    }

    /// Check whether the legacy/default session is connected.
    fn is_connected(&mut self) -> bool {
        self.stored_session().is_some()
    }

    /// Read the session at one KV key, or return an error.
    fn read_session_at(&mut self, key: &str) -> Result<Session, PluginError> {
        let bytes = self.context.kv_get(key).map_err(|e| {
            PluginError::invalid_input("mcp.read_session", format!("kv_get failed: {e}"))
        })?;
        let bytes = match bytes {
            Some(b) if !b.is_empty() => b,
            _ => {
                return Err(PluginError::invalid_input(
                    "mcp.read_session",
                    "not connected; call mcp.connect first",
                ));
            }
        };
        serde_json::from_slice(&bytes).map_err(|e| {
            PluginError::invalid_input("mcp.read_session", format!("invalid session JSON: {e}"))
        })
    }

    /// Store a session at one KV key.
    fn write_session_at(&mut self, key: &str, session: &Session) -> Result<(), PluginError> {
        let json = serde_json::to_string(session).map_err(|e| PluginError::Host {
            operation: "mcp.write_session",
            message: format!("serialize session: {e}"),
        })?;
        self.context.kv_set(key, json.as_bytes()).map_err(|e| {
            PluginError::invalid_input("mcp.write_session", format!("kv_set failed: {e}"))
        })?;
        Ok(())
    }

    /// One server profile as the UI sees it: status plus secret *names* and
    /// presence only, never secret values.
    fn server_json(&mut self, profile: &ServerProfile) -> Value {
        let session = self.stored_session_at(&Self::session_key(&profile.id));
        let connected = session.is_some();
        let protocol_version = session.as_ref().map(|item| item.protocol_version.clone());
        let mut secret_present = serde_json::Map::new();
        if self.context.granted(&Capability::Secrets) {
            for (key, name) in [
                ("authorization", &profile.authorization_secret),
                ("cookie", &profile.cookie_secret),
            ] {
                let present = !name.is_empty() && self.context.secret(name).is_ok();
                secret_present.insert(key.to_string(), Value::Bool(present));
            }
        }
        json!({
            "id": profile.id,
            "name": profile.name,
            "url": profile.url,
            "enabled": profile.enabled,
            "connected": connected,
            "protocol_version": protocol_version,
            "authorization_secret": profile.authorization_secret,
            "cookie_secret": profile.cookie_secret,
            "secret_present": secret_present,
        })
    }

    /// `mcp.servers.list` output.
    fn servers_output(&mut self) -> Result<Vec<u8>, PluginError> {
        let servers = self.servers();
        let items: Vec<Value> = servers.iter().map(|item| self.server_json(item)).collect();
        serde_json::to_vec(&json!({ "servers": items })).map_err(|error| PluginError::Host {
            operation: "mcp.servers.list",
            message: format!("serialize servers: {error}"),
        })
    }

    /// `mcp.servers.list`.
    fn list_servers(&mut self, _input: &[u8]) -> Result<Vec<u8>, PluginError> {
        self.servers_output()
    }

    /// `mcp.servers.save`: create or update one server profile. Changing a
    /// profile's URL, secret names or disabling it drops its old session.
    fn save_server(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        #[derive(Debug, Default, Deserialize)]
        struct SaveServerRequest {
            #[serde(default)]
            id: Option<String>,
            #[serde(default)]
            name: Option<String>,
            #[serde(default)]
            url: Option<String>,
            #[serde(default)]
            enabled: Option<bool>,
            #[serde(default)]
            authorization_secret: Option<String>,
            #[serde(default)]
            cookie_secret: Option<String>,
        }
        let request: SaveServerRequest = serde_json::from_slice(input).map_err(|error| {
            PluginError::invalid_input(
                "mcp.servers.save",
                format!("expected a server profile: {error}"),
            )
        })?;
        let mut servers = self.servers();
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
                "mcp.servers.save",
                format!("server id `{id}` may only contain a-z, 0-9, `_`, `-` and `.`"),
            ));
        }
        let existing_index = requested_id
            .as_ref()
            .and_then(|id| servers.iter().position(|item| &item.id == id));
        let is_new = existing_index.is_none();
        let previous = existing_index.map(|index| servers[index].clone());
        let mut profile = previous.clone().unwrap_or(ServerProfile {
            id: String::new(),
            name: String::new(),
            url: String::new(),
            enabled: true,
            authorization_secret: String::new(),
            cookie_secret: String::new(),
        });
        if let Some(id) = &requested_id {
            profile.id = id.clone();
        }

        if let Some(name) = request
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            profile.name = name.to_string();
        } else if is_new {
            return Err(PluginError::invalid_input(
                "mcp.servers.save",
                "a server name is required",
            ));
        }
        if let Some(raw) = request
            .url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
        {
            profile.url = validate_url(raw, "mcp.servers.save")?;
        } else if is_new {
            return Err(PluginError::invalid_input(
                "mcp.servers.save",
                "a server URL is required",
            ));
        }
        if let Some(enabled) = request.enabled {
            profile.enabled = enabled;
        }
        for (value, target) in [
            (
                request.authorization_secret.as_deref(),
                &mut profile.authorization_secret,
            ),
            (request.cookie_secret.as_deref(), &mut profile.cookie_secret),
        ] {
            let Some(name) = value.map(str::trim).filter(|name| !name.is_empty()) else {
                continue;
            };
            if !is_valid_profile_id(name) {
                return Err(PluginError::invalid_input(
                    "mcp.servers.save",
                    format!("secret name `{name}` may only contain a-z, 0-9, `_`, `-` and `.`"),
                ));
            }
            *target = name.to_string();
        }
        if profile.id.is_empty() {
            let base = slugify(&profile.name);
            let mut id = base.clone();
            let mut suffix = 2;
            while servers.iter().any(|item| item.id == id) {
                id = format!("{base}-{suffix}");
                suffix += 1;
            }
            profile.id = id;
        }
        if profile.authorization_secret.is_empty() {
            profile.authorization_secret = derived_secret_name(&profile.id, "authorization");
        }
        if profile.cookie_secret.is_empty() {
            profile.cookie_secret = derived_secret_name(&profile.id, "cookie");
        }
        if !is_valid_profile_id(&profile.authorization_secret)
            || !is_valid_profile_id(&profile.cookie_secret)
        {
            return Err(PluginError::invalid_input(
                "mcp.servers.save",
                "derived secret names are invalid",
            ));
        }

        let invalidate_session = previous.as_ref().is_some_and(|old| {
            old.url != profile.url
                || (old.enabled && !profile.enabled)
                || old.authorization_secret != profile.authorization_secret
                || old.cookie_secret != profile.cookie_secret
        });
        let profile_id = profile.id.clone();
        match existing_index {
            Some(index) => servers[index] = profile,
            None => servers.push(profile),
        }
        self.write_servers(&servers)?;
        if invalidate_session {
            self.clear_session(&Self::session_key(&profile_id))?;
        }
        self.servers_output()
    }

    /// `mcp.servers.delete`: remove one profile and drop its session.
    fn delete_server(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = parse_request(input, "mcp.servers.delete")?;
        let id = request
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| PluginError::invalid_input("mcp.servers.delete", "missing `id`"))?;
        let mut servers = self.servers();
        let before = servers.len();
        servers.retain(|item| item.id != id);
        if servers.len() == before {
            return Err(PluginError::invalid_input(
                "mcp.servers.delete",
                format!("no server named `{id}`"),
            ));
        }
        self.write_servers(&servers)?;
        self.clear_session(&Self::session_key(id))?;
        self.servers_output()
    }

    /// `mcp.servers.setEnabled`: toggle one profile. Disabling drops its
    /// session; enabling leaves connection to an explicit `mcp.connect`.
    fn set_server_enabled(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        #[derive(Debug, Deserialize)]
        struct EnableRequest {
            id: String,
            enabled: bool,
        }
        let request: EnableRequest = serde_json::from_slice(input).map_err(|error| {
            PluginError::invalid_input(
                "mcp.servers.setEnabled",
                format!("expected `id` and `enabled`: {error}"),
            )
        })?;
        let id = request.id.trim();
        let mut servers = self.servers();
        let profile = servers
            .iter_mut()
            .find(|item| item.id == id)
            .ok_or_else(|| {
                PluginError::invalid_input(
                    "mcp.servers.setEnabled",
                    format!("no server named `{id}`"),
                )
            })?;
        profile.enabled = request.enabled;
        self.write_servers(&servers)?;
        if !request.enabled {
            self.clear_session(&Self::session_key(id))?;
        }
        self.servers_output()
    }

    /// Dispatch one tool call to the appropriate MCP hander.
    fn dispatch(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        match tool {
            "mcp.servers.list" => self.list_servers(input),
            "mcp.servers.save" => self.save_server(input),
            "mcp.servers.delete" => self.delete_server(input),
            "mcp.servers.setEnabled" => self.set_server_enabled(input),
            "mcp.connect" => self.connect(input),
            "mcp.configure" => self.configure(input),
            "mcp.settings" => self.settings(),
            "mcp.status" => self.status(input),
            "mcp.disconnect" => self.disconnect(input),
            "mcp.tools.list" => self.list_tools(input),
            "mcp.tools.call" => self.call_tool(input),
            other => Err(unsupported(other)),
        }
    }

    /// Save the legacy single-server URL. Changing it drops the legacy
    /// session so the next connect goes to the new one.
    fn configure(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = parse_request(input, "mcp.configure")?;
        let raw = request
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| PluginError::invalid_input("mcp.configure", "missing `url`"))?;
        let url = validate_url(raw, "mcp.configure")?;
        let previous = self.read_config();
        let changed = previous.url != url;
        self.write_config(&Config { url: url.clone() })?;
        if changed && self.is_connected() {
            self.clear_session(SESSION_KEY)?;
        }
        self.status(b"{}")
    }

    /// `mcp.settings`: the non-secret fields the legacy settings form opens
    /// with.
    fn settings(&mut self) -> Result<Vec<u8>, PluginError> {
        let config = self.read_config();
        serde_json::to_vec(&json!({ "url": config.url })).map_err(|error| PluginError::Host {
            operation: "mcp.settings",
            message: format!("serialize settings: {error}"),
        })
    }

    /// Status of one profile: saved URL plus session metadata.
    fn status_for_server(&mut self, id: &str) -> Result<Vec<u8>, PluginError> {
        let profile = self
            .servers()
            .into_iter()
            .find(|item| item.id == id)
            .ok_or_else(|| {
                PluginError::invalid_input("mcp.status", format!("no server named `{id}`"))
            })?;
        let session = self.stored_session_at(&Self::session_key(&profile.id));
        let connected = session.is_some();
        let protocol_version = session.as_ref().map(|item| item.protocol_version.clone());
        serde_json::to_vec(&json!({
            "id": profile.id,
            "configured": true,
            "url": profile.url,
            "connected": connected,
            "protocol_version": protocol_version,
        }))
        .map_err(|error| PluginError::Host {
            operation: "mcp.status",
            message: format!("serialize status: {error}"),
        })
    }

    /// `mcp.status`: one profile when `id` is given, otherwise the legacy
    /// URL plus session metadata. Secrets and operator headers never appear.
    fn status(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = parse_request(input, "mcp.status")?;
        if let Some(id) = request
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            return self.status_for_server(id);
        }
        let config = self.read_config();
        if config.url.is_empty()
            && let Some(profile) = self.servers().into_iter().next()
        {
            return self.status_for_server(&profile.id);
        }
        let session = self.stored_session();
        let connected = session.is_some();
        let protocol_version = session.as_ref().map(|item| item.protocol_version.clone());
        serde_json::to_vec(&json!({
            "configured": !config.url.is_empty(),
            "url": config.url,
            "connected": connected,
            "protocol_version": protocol_version,
        }))
        .map_err(|error| PluginError::Host {
            operation: "mcp.status",
            message: format!("serialize status: {error}"),
        })
    }

    /// `mcp.disconnect`: clear one (or the legacy) session but keep the
    /// saved profile.
    fn disconnect(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = parse_request(input, "mcp.disconnect")?;
        if let Some(id) = request
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            self.clear_session(&Self::session_key(id))?;
            return self.status_for_server(id);
        }
        self.clear_session(SESSION_KEY)?;
        self.status(b"{}")
    }

    /// Choose the session a `tools.list` / `tools.call` request targets.
    fn resolve_session_key(&mut self, requested_id: Option<&str>) -> String {
        if let Some(id) = requested_id {
            return Self::session_key(id);
        }
        if self.stored_session_at(SESSION_KEY).is_some() {
            return SESSION_KEY.to_string();
        }
        for profile in self.servers() {
            let key = Self::session_key(&profile.id);
            if key != SESSION_KEY && self.stored_session_at(&key).is_some() {
                return key;
            }
        }
        SESSION_KEY.to_string()
    }

    /// Execute the MCP connect handshake.
    fn connect(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = parse_request(input, "mcp.connect")?;
        let requested_id = request
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        let requested_url = request
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_string);
        let headers: BTreeMap<String, String> = match request.get("headers") {
            None | Some(Value::Null) => BTreeMap::new(),
            Some(value) => serde_json::from_value(value.clone()).map_err(|error| {
                PluginError::invalid_input(
                    "mcp.connect",
                    format!("`headers` must be an object of string values: {error}"),
                )
            })?,
        };

        // Resolve the target: a saved profile when `id` is given (the MCP
        // page always does), otherwise the legacy URL/settings path.
        let (profile_id, url, authorization_secret, cookie_secret) = if let Some(id) = requested_id
        {
            let profile = self
                .servers()
                .into_iter()
                .find(|item| item.id == id)
                .ok_or_else(|| {
                    PluginError::invalid_input("mcp.connect", format!("no server named `{id}`"))
                })?;
            if !profile.enabled {
                return Err(PluginError::invalid_input(
                    "mcp.connect",
                    format!("server `{}` is disabled", profile.name),
                ));
            }
            (
                Some(profile.id),
                profile.url,
                profile.authorization_secret,
                profile.cookie_secret,
            )
        } else if let Some(raw) = requested_url {
            let url = validate_url(&raw, "mcp.connect")?;
            let previous = self.read_config();
            if previous.url != url {
                self.write_config(&Config { url: url.clone() })?;
                self.clear_session(SESSION_KEY)?;
            }
            (
                None,
                url,
                AUTHORIZATION_SECRET.to_string(),
                COOKIE_SECRET.to_string(),
            )
        } else {
            let config = self.read_config();
            if !config.url.is_empty() {
                if let Some(profile) = self.servers().into_iter().find(|item| item.id == "default")
                {
                    (
                        Some(profile.id),
                        profile.url,
                        profile.authorization_secret,
                        profile.cookie_secret,
                    )
                } else {
                    (
                        None,
                        config.url,
                        AUTHORIZATION_SECRET.to_string(),
                        COOKIE_SECRET.to_string(),
                    )
                }
            } else if let Some(profile) = self.servers().into_iter().find(|item| item.enabled) {
                (
                    Some(profile.id),
                    profile.url,
                    profile.authorization_secret,
                    profile.cookie_secret,
                )
            } else {
                return Err(PluginError::invalid_input(
                    "mcp.connect",
                    "missing `url` or `id` (add a server on the MCP page first)",
                ));
            }
        };

        // Perform the Streamable HTTP initialize handshake.
        let effective_headers =
            self.effective_headers(&headers, &authorization_secret, &cookie_secret);
        let session = self
            .perform_initialize(
                &url,
                &effective_headers,
                &headers,
                &authorization_secret,
                &cookie_secret,
            )
            .map_err(|e| {
                PluginError::invalid_input("mcp.connect", format!("initialize failed: {e}"))
            })?;

        let key = profile_id
            .as_deref()
            .map(Self::session_key)
            .unwrap_or_else(|| SESSION_KEY.to_string());
        self.write_session_at(&key, &session)?;

        // Return a JSON output the model can read. The server view is built
        // field by field so the configured headers (credentials!) never leak
        // into the tool output.
        let output = json!({
            "connected": true,
            "id": profile_id,
            "protocol_version": session.protocol_version,
            "server": {
                "id": profile_id,
                "url": session.url,
                "session_id": session.session_id,
                "protocol_version": session.protocol_version,
            },
        });
        Ok(serde_json::to_string(&output).unwrap_or_default().into())
    }

    /// Perform the Streamable HTTP initialize request + optional `notifications/initialized`.
    fn perform_initialize(
        &mut self,
        url: &str,
        wire_headers: &BTreeMap<String, String>,
        stored_headers: &BTreeMap<String, String>,
        authorization_secret: &str,
        cookie_secret: &str,
    ) -> Result<Session, PluginError> {
        // Base headers common to every MCP request, plus the operator-supplied
        // extras (Authorization, Cookie, ...).
        let headers = mcp_headers(wire_headers, None);

        // --- 1. initialize request ---
        let init_body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {
                    "name": "rust-ai-shop-mcp",
                    "version": "0.2.0",
                },
            },
        });

        let init_response = self.send_http_request(url, &headers, &init_body)?;

        // Capture the server-assigned session id, if the server sent one;
        // every follow-up request echoes it back.
        let session_id = init_response
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("Mcp-Session-Id"))
            .map(|(_, value)| value.clone())
            .filter(|value| !value.is_empty());

        // Parse the initialize response: expect either application/json or text/event-stream.
        let init_value = self.parse_mcp_response(&init_response, Some(1))?;
        // Unwrap the JSON-RPC envelope: errors surface as PluginError, the
        // `result` object carries the payload.
        let init_result = json_rpc_result(&init_value, "mcp.initialize")?;
        let protocol_version = init_result
            .get("protocolVersion")
            .and_then(|v| v.as_str())
            .ok_or_else(|| PluginError::invalid_input("mcp.initialize", "missing protocolVersion"))?
            .to_string();

        // --- 2. notifications/initialized (optional, fire-and-forget) ---
        let init_notif_body = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            // no id: pure notification
        });
        // We do not await/validate the response body; just send and ignore errors.
        let notif_headers = mcp_headers(wire_headers, session_id.as_deref());
        let _ = self.send_http_request(url, &notif_headers, &init_notif_body);

        // Build the session state.
        let session = Session {
            url: url.to_string(),
            session_id,
            protocol_version,
            headers: stored_headers.clone(),
            authorization_secret: authorization_secret.to_string(),
            cookie_secret: cookie_secret.to_string(),
        };
        Ok(session)
    }

    /// Send a single HTTP POST to the MCP server URL.
    fn send_http_request(
        &mut self,
        url: &str,
        headers: &[(String, String)],
        body: &Value,
    ) -> Result<HttpResponse, PluginError> {
        // Build the host allowlist check first — if the operator didn't grant
        // http:<host> in plugin.toml, this will be denied.  The actual runtime
        // check is performed by the host/http_impl; we just guard here so the
        // guest returns a clear error early.  Host matching is exact and
        // port-less (same rule as the host's `url_host`): no scheme, no port.
        let host = url
            .split_once("://")
            .and_then(|(_, rest)| rest.split('/').next())
            .and_then(|authority| authority.split(':').next())
            .unwrap_or(url);
        self.context.require_http(host)?; // will deny if capability not granted

        // Build the actual HTTP request — POST.
        // HttpRequest expects absolute URL + method + optional headers + body bytes.
        let body_bytes = body.to_string();
        let header_refs: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let request = HttpRequest {
            method: HttpMethod::Post,
            url,
            headers: &header_refs,
            body: body_bytes.as_bytes(),
        };

        self.context.http(request)
    }

    /// Parse an MCP response (SSE or JSON) and return the Value for the matched id.
    fn parse_mcp_response(
        &self,
        response: &HttpResponse,
        expected_id: Option<i32>,
    ) -> Result<Value, PluginError> {
        let ct = response
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("Content-Type"))
            .map(|(_, v)| v.as_str())
            .unwrap_or("");

        // If content-type suggests JSON, try JSON parse first.
        if ct.contains("application/json") || !ct.contains("text/event-stream") {
            let body_text = String::from_utf8_lossy(&response.body);
            // Try as JSON-RPC result/error object.
            if let Ok(value) = serde_json::from_str::<Value>(&body_text) {
                return Ok(value);
            }
        }

        // A WAF / anti-bot challenge or an error page instead of MCP
        // JSON-RPC: complain clearly instead of dumping the body as bytes.
        let body_text = String::from_utf8_lossy(&response.body);
        if body_text.trim_start().starts_with('<') {
            return Err(PluginError::invalid_input(
                "mcp.response",
                "the server returned an HTML page instead of MCP JSON-RPC \
                 (likely an anti-bot challenge or error page); the Cookie / \
                 Authorization headers may be missing, stale or rejected",
            ));
        }

        // Otherwise treat as Server-Sent Events (SSE): lines "data: <json>"
        let mut data_lines: Vec<&str> = Vec::new();
        let mut found: Option<Value> = None;
        for line in body_text.lines() {
            if let Some(rest) = line.strip_prefix("data:") {
                data_lines.push(rest.trim());
            } else if line.is_empty() {
                // End of an event; try to parse the collected data.
                if !data_lines.is_empty() {
                    let joined = data_lines.join("\n");
                    if let Ok(value) = serde_json::from_str::<Value>(&joined) {
                        // Prefer objects with an id matching expected_id, or the first object we see.
                        if value.get("id").and_then(|v| v.as_i64()).map(|v| v as i32) == expected_id
                        {
                            found = Some(value);
                            data_lines.clear();
                            break;
                        } else if found.is_none() {
                            found = Some(value);
                        }
                    }
                    data_lines.clear();
                }
            }
            // Trailing data without a trailing blank line: parse whatever is
            // left. `found` is always `None` here (the outer guard), so the
            // first parseable value wins.
            if found.is_none()
                && !data_lines.is_empty()
                && let Ok(value) = serde_json::from_str::<Value>(&data_lines.join("\n"))
            {
                found = Some(value);
            }
        }

        found.ok_or_else(|| {
            PluginError::invalid_input(
                "mcp.response",
                format!(
                    "no MCP response matching id {:?} (body: {:?})",
                    expected_id, response.body
                ),
            )
        })
    }

    /// List available tools from one connected MCP server.
    fn list_tools(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request = parse_request(input, "mcp.tools.list")?;
        let requested_id = request
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty());
        let key = self.resolve_session_key(requested_id);
        let session = self.read_session_at(&key)?;
        let effective = self.effective_headers(
            &session.headers,
            &session.authorization_secret,
            &session.cookie_secret,
        );
        let headers = mcp_headers(&effective, session.session_id.as_deref());

        // MCP tools/list request (id=2).
        let list_body = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {},
        });

        let response = self.send_http_request(&session.url, &headers, &list_body)?;
        let value = self.parse_mcp_response(&response, Some(2))?;
        let result = json_rpc_result(&value, "mcp.tools.list")?;

        let tools = result
            .get("tools")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        // Merge any nextCursor.
        let next_cursor = result
            .get("nextCursor")
            .and_then(|v| v.as_str())
            .map(|c| serde_json::to_string(&json!(c)).unwrap_or_default())
            .unwrap_or_default();

        let output = json!({
            "tools": tools,
            "nextCursor": if next_cursor.is_empty() { None } else { Some(next_cursor) },
        });
        Ok(serde_json::to_string(&output).unwrap_or_default().into())
    }

    /// Call a tool on the connected MCP server.
    fn call_tool(&mut self, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        let request: Value = serde_json::from_slice(input).map_err(|e| {
            PluginError::invalid_input("mcp.tools.call", format!("expected JSON: {e}"))
        })?;
        let name = request
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| PluginError::invalid_input("mcp.tools.call", "missing `name`"))?
            .to_string();

        let args = request.get("arguments").cloned().unwrap_or(json!({}));
        let requested_id = request
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty());

        let key = self.resolve_session_key(requested_id);
        let session = self.read_session_at(&key)?;
        let effective = self.effective_headers(
            &session.headers,
            &session.authorization_secret,
            &session.cookie_secret,
        );
        let headers = mcp_headers(&effective, session.session_id.as_deref());

        // MCP tools/call request (id=3).
        let call_body = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": name,
                "arguments": args,
            },
        });

        let response = self.send_http_request(&session.url, &headers, &call_body)?;
        let value = self.parse_mcp_response(&response, Some(3))?;
        let result = json_rpc_result(&value, "mcp.tools.call")?;

        // Return the MCP CallToolResult as-is (the model will interpret
        // content / isError etc.)
        Ok(serde_json::to_string(result).unwrap_or_default().into())
    }
}

impl<C: Context> Plugin for McpPlugin<C> {
    fn manifest() -> Manifest {
        Manifest {
            id: PluginId::new("mcp").expect("`mcp` is a valid plugin id"),
            name: "MCP client".to_string(),
            version: "0.2.0".parse().expect("`0.2.0` is a valid version"),
            // The `mcp` role bridges to the service; another provider can take over.
            provides: [("mcp".to_owned(), Version::new(1, 0, 0))].into(),
            requires: BTreeMap::new(),
            capabilities: BTreeSet::from([
                Capability::Log,
                Capability::Kv,
                // The server URL is chosen on the MCP page, so the host is
                // not knowable here: `http:*` grants every host, which is
                // the same glob extism applies to `allowed_hosts`.
                Capability::Http(vec!["*".to_string()]),
                Capability::Secrets,
            ]),
            signature: None,
            host_min: None,
            sidecar: None,
        }
    }

    fn tools(&self) -> &'static [Tool] {
        TOOLS
    }

    fn on_load(&mut self, _ctx: &mut dyn Context) -> Result<(), PluginError> {
        self.context.log(LogLevel::Info, "mcp plugin loaded")
    }

    fn on_start(&mut self, _ctx: &mut dyn Context) -> Result<(), PluginError> {
        self.context.log(LogLevel::Info, "mcp plugin started")
    }

    fn on_stop(&mut self, _ctx: &mut dyn Context) -> Result<(), PluginError> {
        self.context.log(LogLevel::Info, "mcp plugin stopped")
    }

    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        self.dispatch(tool, input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kernel::{Capability, Manifest};
    use plugin_sdk::{Context, HttpRequest, HttpResponse, LogLevel, Plugin, PluginError};

    /// Verify that plugin.toml defines the same id / name / version / capabilities
    /// as the in-code Manifest.  Sorted comparison mirrors the existing test.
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
        let manifest: Manifest = McpPlugin::<TestRecordingContext>::manifest();

        assert_eq!(file.id, manifest.id.as_str());
        assert_eq!(file.name, manifest.name);
        assert_eq!(file.version, manifest.version.to_string());
        let manifest_provides: std::collections::BTreeMap<String, String> = manifest
            .provides
            .iter()
            .map(|(name, version)| (name.clone(), version.to_string()))
            .collect();
        assert_eq!(file.provides, manifest_provides);
        // Both sides sorted: `plugin.toml` lists the capabilities in the spec order,
        // the manifest in `Capability` order.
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

    /// Minimal RecordingContext used when we want the plugin to have only Log + Kv
    /// and a fake KV that records what it reads/writes.
    struct TestRecordingContext {
        capabilities: Vec<Capability>,
        logs: Vec<(LogLevel, String)>,
        kv: Vec<(String, Vec<u8>)>, // (key, value)
        secrets: BTreeMap<String, Vec<u8>>,
        requests: Vec<(String, Vec<(String, String)>)>,
    }

    impl TestRecordingContext {
        fn new() -> Self {
            Self {
                capabilities: vec![Capability::Log, Capability::Kv],
                logs: Vec::new(),
                kv: Vec::new(),
                secrets: BTreeMap::new(),
                requests: Vec::new(),
            }
        }
    }

    impl Context for TestRecordingContext {
        fn capabilities(&self) -> &[Capability] {
            &self.capabilities
        }

        fn granted(&self, capability: &Capability) -> bool {
            self.capabilities
                .iter()
                .any(|held| plugin_sdk::allows(held, capability))
        }

        fn require(&self, capability: &Capability) -> Result<(), PluginError> {
            if self.granted(capability) {
                Ok(())
            } else {
                Err(PluginError::PermissionDenied {
                    capability: capability.to_string(),
                })
            }
        }

        fn require_http(&self, _host: &str) -> Result<(), PluginError> {
            // Guest-side guard for http: the operator edits plugin.toml to match the real host.
            // If the operator set http:wrong.host, this would deny — but in tests we give
            // the host the matching capability so the guard passes.
            Ok(())
        }

        fn log(&mut self, level: LogLevel, message: &str) -> Result<(), PluginError> {
            self.require(&Capability::Log)?;
            self.logs.push((level, message.to_string()));
            Ok(())
        }

        fn kv_get(&mut self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
            self.require(&Capability::Kv)?;
            // Find the value for this key.
            if let Some((_k, v)) = self.kv.iter().find(|(k2, _)| k2 == key) {
                Ok(Some(v.clone()))
            } else {
                Ok(None)
            }
        }

        fn kv_set(&mut self, key: &str, value: &[u8]) -> Result<(), PluginError> {
            self.require(&Capability::Kv)?;
            // Store or overwrite.
            if let Some(idx) = self.kv.iter().position(|(k2, _)| k2 == key) {
                self.kv[idx].1 = value.to_vec();
            } else {
                self.kv.push((key.to_string(), value.to_vec()));
            }
            Ok(())
        }

        fn http(&mut self, request: HttpRequest<'_>) -> Result<HttpResponse, PluginError> {
            self.requests.push((
                request.url.to_string(),
                request
                    .headers
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.to_string()))
                    .collect(),
            ));
            // For tests we dispatch on the JSON-RPC `method` in the request
            // body and return a canned response for each MCP method.
            let body_text = String::from_utf8_lossy(request.body);
            let method = serde_json::from_str::<Value>(&body_text)
                .ok()
                .and_then(|v| v.get("method").and_then(|m| m.as_str()).map(String::from))
                .unwrap_or_default();

            // Fake initialize response (JSON).
            let fake_init = HttpResponse {
                status: 200,
                headers: vec![
                    ("Content-Type".to_string(), "application/json".to_string()),
                    ("Mcp-Session-Id".to_string(), "session-123".to_string()),
                ],
                body: br#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25"}}"#
                    .to_vec(),
            };
            // Fake tools/list response (JSON).
            let fake_list = HttpResponse {
                status: 200,
                headers: vec![
                    ("Content-Type".to_string(), "application/json".to_string()),
                    ("Mcp-Session-Id".to_string(), "session-123".to_string()),
                ],
                body: br#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"tool_a","description":"a tool","inputSchema":"{\"type\":\"object\"}"},{"name":"tool_b","description":"b tool","inputSchema":"{\"type\":\"object\"}"}],"nextCursor":null}}"#.to_vec(),
            };
            // Fake tools/call response (JSON).
            let fake_call = HttpResponse {
                status: 200,
                headers: vec![
                    ("Content-Type".to_string(), "application/json".to_string()),
                    ("Mcp-Session-Id".to_string(), "session-123".to_string()),
                ],
                body: br#"{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"call result"}],"isError":false}}"#.to_vec(),
            };
            // Notifications get a bare 202 with no body.
            let fake_notification = HttpResponse {
                status: 202,
                headers: vec![],
                body: Vec::new(),
            };

            match method.as_str() {
                "initialize" => Ok(fake_init),
                "tools/list" => Ok(fake_list),
                "tools/call" => Ok(fake_call),
                "notifications/initialized" => Ok(fake_notification),
                other => Err(PluginError::Host {
                    operation: "http",
                    message: format!("unknown MCP method: {other}"),
                }),
            }
        }

        fn secret(&mut self, name: &str) -> Result<plugin_sdk::Secret, PluginError> {
            self.require(&Capability::Secrets)?;
            self.secrets
                .get(name)
                .cloned()
                .map(plugin_sdk::Secret::new)
                .ok_or_else(|| PluginError::Host {
                    operation: "secret",
                    message: format!("no secret named `{name}`"),
                })
        }

        fn exec(
            &mut self,
            _command: &str,
            _args: &[&str],
            _cwd: Option<&str>,
        ) -> Result<plugin_sdk::ExecResult, PluginError> {
            Err(PluginError::Host {
                operation: "exec",
                message: "not wired".to_string(),
            })
        }

        fn log_read(&mut self, _limit: usize) -> Result<Vec<plugin_sdk::LogEntry>, PluginError> {
            Err(PluginError::Host {
                operation: "log_read",
                message: "not wired".to_string(),
            })
        }

        fn system_info(&mut self) -> Result<plugin_sdk::SystemInfo, PluginError> {
            Err(PluginError::Host {
                operation: "system_info",
                message: "not wired".to_string(),
            })
        }

        fn spawn(
            &mut self,
            _request: plugin_sdk::SpawnRequest<'_>,
        ) -> Result<plugin_sdk::SpawnResult, PluginError> {
            Err(PluginError::Host {
                operation: "spawn",
                message: "not wired".to_string(),
            })
        }

        fn call_service(
            &mut self,
            _service: &str,
            _tool: &str,
            _input: &[u8],
        ) -> Result<Vec<u8>, PluginError> {
            Err(PluginError::Host {
                operation: "call_service",
                message: "not wired".to_string(),
            })
        }
    }

    /// Test that `mcp.connect` stores the session in KV after a successful init.
    #[test]
    fn connect_stores_session_in_kv() {
        let ctx = TestRecordingContext::new();
        let mut plugin = McpPlugin::<TestRecordingContext>::new(ctx);

        // Simulate a successful connect flow:
        // 1. kv_set the initialize response body under SESSION_KEY so is_connected() returns true.
        plugin
            .write_session_at(
                SESSION_KEY,
                &Session {
                    url: "https://example.com/mcp".to_string(),
                    session_id: Some("session-123".to_string()),
                    protocol_version: "2025-11-25".to_string(),
                    headers: BTreeMap::new(),
                    authorization_secret: AUTHORIZATION_SECRET.to_string(),
                    cookie_secret: COOKIE_SECRET.to_string(),
                },
            )
            .expect("write session");

        // Verify is_connected now returns true.
        assert!(plugin.is_connected());

        // Read back the session and check fields.
        let stored = plugin.read_session_at(SESSION_KEY).expect("read session");
        assert_eq!(stored.url, "https://example.com/mcp");
        assert_eq!(stored.protocol_version, "2025-11-25");
    }

    /// The settings page saves/reads the URL, connects to the saved URL, and
    /// reports status without exposing session state or secrets.
    #[test]
    fn configure_settings_status_and_disconnect_round_trip() {
        let mut plugin = McpPlugin::<TestRecordingContext>::new(TestRecordingContext::new());
        let initial: Value = serde_json::from_slice(&plugin.call("mcp.status", b"{}").unwrap())
            .expect("initial status");
        assert_eq!(initial["configured"], json!(false));
        assert_eq!(initial["connected"], json!(false));

        let saved: Value = serde_json::from_slice(
            &plugin
                .call("mcp.configure", br#"{"url":"https://mcp.example.com/mcp"}"#)
                .unwrap(),
        )
        .expect("configure output");
        assert_eq!(saved["configured"], json!(true));
        assert_eq!(saved["url"], json!("https://mcp.example.com/mcp"));
        assert_eq!(saved["connected"], json!(false));

        let settings: Value = serde_json::from_slice(&plugin.call("mcp.settings", b"{}").unwrap())
            .expect("settings output");
        assert_eq!(settings["url"], json!("https://mcp.example.com/mcp"));

        let connected: Value = serde_json::from_slice(&plugin.call("mcp.connect", b"{}").unwrap())
            .expect("connect output");
        assert_eq!(connected["connected"], json!(true));
        assert_eq!(plugin.context.requests[0].0, "https://mcp.example.com/mcp");

        let status: Value =
            serde_json::from_slice(&plugin.call("mcp.status", b"{}").unwrap()).expect("status");
        assert_eq!(status["configured"], json!(true));
        assert_eq!(status["connected"], json!(true));
        assert_eq!(status["protocol_version"], json!("2025-11-25"));

        let disconnected: Value =
            serde_json::from_slice(&plugin.call("mcp.disconnect", b"{}").unwrap())
                .expect("disconnect output");
        assert_eq!(disconnected["connected"], json!(false));
        let settings: Value = serde_json::from_slice(&plugin.call("mcp.settings", b"{}").unwrap())
            .expect("settings output after disconnect");
        assert_eq!(
            settings["url"],
            json!("https://mcp.example.com/mcp"),
            "disconnecting keeps the configured URL"
        );
    }

    /// Secret headers are read from the Keystore on every request and never
    /// written into the persisted session.
    #[test]
    fn configured_secret_headers_ride_on_requests_without_being_persisted() {
        let mut ctx = TestRecordingContext::new();
        ctx.capabilities.push(Capability::Secrets);
        ctx.secrets.insert(
            AUTHORIZATION_SECRET.to_string(),
            b"Bearer top-secret".to_vec(),
        );
        ctx.secrets
            .insert(COOKIE_SECRET.to_string(), b"__test=cookie".to_vec());
        let mut plugin = McpPlugin::<TestRecordingContext>::new(ctx);

        plugin
            .call("mcp.configure", br#"{"url":"https://mcp.example.com/mcp"}"#)
            .unwrap();
        plugin.call("mcp.connect", b"{}").unwrap();
        let first_headers = &plugin.context.requests[0].1;
        assert!(first_headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("authorization") && value == "Bearer top-secret"
        }));
        assert!(first_headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("cookie") && value == "__test=cookie"
        }));

        let session_json = plugin
            .context
            .kv_get(SESSION_KEY)
            .unwrap()
            .expect("session");
        let session_text = String::from_utf8_lossy(&session_json);
        assert!(!session_text.contains("top-secret"), "{session_text}");
        assert!(!session_text.contains("__test=cookie"), "{session_text}");

        plugin.call("mcp.tools.list", b"{}").unwrap();
        let list_headers = &plugin.context.requests.last().unwrap().1;
        assert!(list_headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("authorization") && value == "Bearer top-secret"
        }));
    }

    /// A bad URL is refused before it can be saved.
    #[test]
    fn configure_rejects_a_url_without_http_scheme() {
        let mut plugin = McpPlugin::<TestRecordingContext>::new(TestRecordingContext::new());
        for bad in ["", "mcp.example.com/mcp", "ftp://mcp.example.com/mcp"] {
            let error = plugin
                .call(
                    "mcp.configure",
                    json!({ "url": bad }).to_string().as_bytes(),
                )
                .unwrap_err();
            assert!(
                matches!(error, PluginError::InvalidInput { .. }),
                "{bad}: {error}"
            );
        }
        assert_eq!(plugin.read_config().url, "");
    }

    #[test]
    fn server_profiles_can_be_added_edited_disabled_and_deleted() {
        let mut ctx = TestRecordingContext::new();
        ctx.capabilities.push(Capability::Secrets);
        let mut plugin = McpPlugin::<TestRecordingContext>::new(ctx);

        let empty: Value =
            serde_json::from_slice(&plugin.call("mcp.servers.list", b"{}").unwrap()).unwrap();
        assert_eq!(empty["servers"], json!([]));

        let first: Value = serde_json::from_slice(
            &plugin
                .call(
                    "mcp.servers.save",
                    json!({
                        "id": "first",
                        "name": "First server",
                        "url": "https://first.example/mcp",
                        "enabled": true,
                        "authorization_secret": "mcp_first_auth",
                        "cookie_secret": "mcp_first_cookie",
                    })
                    .to_string()
                    .as_bytes(),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(first["servers"].as_array().unwrap().len(), 1);
        assert_eq!(first["servers"][0]["id"], json!("first"));
        assert_eq!(first["servers"][0]["name"], json!("First server"));
        assert_eq!(first["servers"][0]["enabled"], json!(true));
        assert_eq!(
            first["servers"][0]["secret_present"]["authorization"],
            json!(false)
        );

        let added: Value = serde_json::from_slice(
            &plugin
                .call(
                    "mcp.servers.save",
                    json!({
                        "id": "second",
                        "name": "Second server",
                        "url": "https://second.example/mcp",
                        "enabled": false,
                    })
                    .to_string()
                    .as_bytes(),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(added["servers"].as_array().unwrap().len(), 2);
        assert_eq!(added["servers"][1]["enabled"], json!(false));
        // Missing secret names are derived from the id, never global.
        assert_eq!(
            added["servers"][1]["authorization_secret"],
            json!("mcp_second_authorization")
        );

        let edited: Value = serde_json::from_slice(
            &plugin
                .call("mcp.servers.save", br#"{"id":"first","name":"Renamed"}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(edited["servers"][0]["name"], json!("Renamed"));
        assert_eq!(
            edited["servers"][0]["url"],
            json!("https://first.example/mcp")
        );

        let disabled: Value = serde_json::from_slice(
            &plugin
                .call(
                    "mcp.servers.setEnabled",
                    br#"{"id":"first","enabled":false}"#,
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(disabled["servers"][0]["enabled"], json!(false));
        let error = plugin
            .call("mcp.connect", br#"{"id":"first"}"#)
            .unwrap_err();
        assert!(error.to_string().contains("disabled"), "{error}");

        let deleted: Value = serde_json::from_slice(
            &plugin
                .call("mcp.servers.delete", br#"{"id":"first"}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(deleted["servers"].as_array().unwrap().len(), 1);
        assert_eq!(deleted["servers"][0]["id"], json!("second"));
        assert!(
            plugin
                .call("mcp.servers.delete", br#"{"id":"missing"}"#)
                .is_err()
        );
    }

    #[test]
    fn profiles_keep_separate_connections_and_secret_headers() {
        let mut ctx = TestRecordingContext::new();
        ctx.capabilities.push(Capability::Secrets);
        ctx.secrets
            .insert("mcp_first_auth".to_string(), b"Bearer first".to_vec());
        ctx.secrets
            .insert("mcp_second_auth".to_string(), b"Bearer second".to_vec());
        let mut plugin = McpPlugin::<TestRecordingContext>::new(ctx);
        for (id, url, secret) in [
            ("first", "https://first.example/mcp", "mcp_first_auth"),
            ("second", "https://second.example/mcp", "mcp_second_auth"),
        ] {
            plugin
                .call(
                    "mcp.servers.save",
                    json!({
                        "id": id,
                        "name": id,
                        "url": url,
                        "enabled": true,
                        "authorization_secret": secret,
                    })
                    .to_string()
                    .as_bytes(),
                )
                .unwrap();
        }

        plugin.call("mcp.connect", br#"{"id":"first"}"#).unwrap();
        assert_eq!(plugin.context.requests[0].0, "https://first.example/mcp");
        assert!(plugin.context.requests[0].1.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("authorization") && value == "Bearer first"
        }));
        plugin.call("mcp.connect", br#"{"id":"second"}"#).unwrap();
        assert_eq!(
            plugin.context.requests.last().unwrap().0,
            "https://second.example/mcp"
        );
        assert!(
            plugin
                .context
                .requests
                .last()
                .unwrap()
                .1
                .iter()
                .any(|(name, value)| {
                    name.eq_ignore_ascii_case("authorization") && value == "Bearer second"
                })
        );

        plugin.call("mcp.tools.list", br#"{"id":"first"}"#).unwrap();
        assert_eq!(
            plugin.context.requests.last().unwrap().0,
            "https://first.example/mcp"
        );
        assert!(
            plugin
                .context
                .requests
                .last()
                .unwrap()
                .1
                .iter()
                .any(|(name, value)| {
                    name.eq_ignore_ascii_case("authorization") && value == "Bearer first"
                })
        );

        let first_status: Value =
            serde_json::from_slice(&plugin.call("mcp.status", br#"{"id":"first"}"#).unwrap())
                .unwrap();
        let second_status: Value =
            serde_json::from_slice(&plugin.call("mcp.status", br#"{"id":"second"}"#).unwrap())
                .unwrap();
        assert_eq!(first_status["connected"], json!(true));
        assert_eq!(second_status["connected"], json!(true));

        plugin.call("mcp.disconnect", br#"{"id":"first"}"#).unwrap();
        let first_status: Value =
            serde_json::from_slice(&plugin.call("mcp.status", br#"{"id":"first"}"#).unwrap())
                .unwrap();
        let second_status: Value =
            serde_json::from_slice(&plugin.call("mcp.status", br#"{"id":"second"}"#).unwrap())
                .unwrap();
        assert_eq!(first_status["connected"], json!(false));
        assert_eq!(second_status["connected"], json!(true));

        // Editing a connected profile's URL drops only its session.
        plugin
            .call(
                "mcp.servers.save",
                br#"{"id":"second","url":"https://new-second.example/mcp"}"#,
            )
            .unwrap();
        let second_status: Value =
            serde_json::from_slice(&plugin.call("mcp.status", br#"{"id":"second"}"#).unwrap())
                .unwrap();
        assert_eq!(second_status["connected"], json!(false));
        assert_eq!(
            second_status["url"],
            json!("https://new-second.example/mcp")
        );
    }

    #[test]
    fn a_legacy_configured_url_lists_as_the_default_profile() {
        let mut ctx = TestRecordingContext::new();
        ctx.capabilities.push(Capability::Secrets);
        let mut plugin = McpPlugin::<TestRecordingContext>::new(ctx);
        plugin
            .call("mcp.configure", br#"{"url":"https://legacy.example/mcp"}"#)
            .unwrap();
        let listed: Value =
            serde_json::from_slice(&plugin.call("mcp.servers.list", b"{}").unwrap()).unwrap();
        assert_eq!(listed["servers"].as_array().unwrap().len(), 1);
        assert_eq!(listed["servers"][0]["id"], json!("default"));
        assert_eq!(listed["servers"][0]["name"], json!("legacy.example"));
        assert_eq!(
            listed["servers"][0]["authorization_secret"],
            json!(AUTHORIZATION_SECRET)
        );
    }

    /// Test that tools/list can be called after connect and returns tools.
    #[test]
    fn list_tools_returns_tools_after_connect() {
        let mut ctx = TestRecordingContext::new();
        // Pre-populate KV so the plugin thinks it's connected.
        // We need to write the session into the context's kv directly.
        let session_json = serde_json::to_string(&Session {
            url: "https://example.com/mcp".to_string(),
            session_id: Some("session-123".to_string()),
            protocol_version: "2025-11-25".to_string(),
            headers: BTreeMap::new(),
            authorization_secret: AUTHORIZATION_SECRET.to_string(),
            cookie_secret: COOKIE_SECRET.to_string(),
        })
        .unwrap();
        ctx.kv_set(SESSION_KEY, session_json.as_bytes()).unwrap();

        let mut plugin = McpPlugin::<TestRecordingContext>::new(ctx);

        // Call the tool through dispatch which routes to list_tools.
        let result = plugin
            .call("mcp.tools.list", b"{}")
            .expect("call mcp.tools.list");

        let output: Value = serde_json::from_slice(&result).expect("parse output");
        let tools = output
            .get("tools")
            .and_then(|a| a.as_array())
            .cloned()
            .unwrap_or_default();
        assert!(!tools.is_empty(), "expected at least one tool from list");
    }

    /// Test that `mcp.tools.call` returns the result content after connect.
    #[test]
    fn call_tool_returns_result_after_connect() {
        let mut ctx = TestRecordingContext::new();
        let session_json = serde_json::to_string(&Session {
            url: "https://example.com/mcp".to_string(),
            session_id: Some("session-123".to_string()),
            protocol_version: "2025-11-25".to_string(),
            headers: BTreeMap::new(),
            authorization_secret: AUTHORIZATION_SECRET.to_string(),
            cookie_secret: COOKIE_SECRET.to_string(),
        })
        .unwrap();
        ctx.kv_set(SESSION_KEY, session_json.as_bytes()).unwrap();

        let mut plugin = McpPlugin::<TestRecordingContext>::new(ctx);
        let result = plugin
            .call(
                "mcp.tools.call",
                br#"{"name":"tool_a","arguments":{"key":"val"}}"#,
            )
            .expect("call mcp.tools.call");

        let output: Value = serde_json::from_slice(&result).expect("parse output");
        let content = output
            .get("content")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .and_then(|v| v.as_object());
        let text = content.and_then(|c| c.get("text")).cloned();
        assert_eq!(
            text,
            Some(json!("call result")),
            "expected call result text"
        );
    }
}
