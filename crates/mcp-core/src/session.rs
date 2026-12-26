/// Session management struct with url, session_id, protocol_version, last_cursor.
///
/// This struct is kv-agnostic: it only defines the data structure.
/// The actual save/load from KV is handled by the caller (plugin or host).
/// This allows the same type to be used across native, WASM, and different
/// KV stores (Redis, SQLite, embedded, etc.).
use alloc::collections::BTreeMap;
use serde::{Deserialize, Serialize};

use crate::protocol::Session as ProtocolSession;

/// A no_std-compatible session state that can be saved/loaded from any KV store.
///
/// This is a kv-agnostic data structure. The caller is responsible for
/// serializing/deserializing to/from their KV format (JSON, binary, etc.).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    /// The MCP server URL we are connected to.
    pub url: String,
    /// Session id returned by the server, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Negotiated protocol version.
    pub protocol_version: String,
    /// Extra headers the operator configured for this server
    /// (`Authorization`, `Cookie`, ...) and that ride along on every request.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

impl Session {
    /// Create a new session with the given URL and protocol version.
    pub fn new(url: String, protocol_version: String) -> Self {
        Self {
            url,
            session_id: None,
            protocol_version,
            headers: BTreeMap::new(),
        }
    }

    /// Create a new session with all fields.
    pub fn with_fields(
        url: String,
        session_id: Option<String>,
        protocol_version: String,
        headers: BTreeMap<String, String>,
    ) -> Self {
        Self {
            url,
            session_id,
            protocol_version,
            headers,
        }
    }

    /// Get the session ID, if set.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Get the URL.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Get the protocol version.
    pub fn protocol_version(&self) -> &str {
        &self.protocol_version
    }

    /// Get the headers.
    pub fn headers(&self) -> &BTreeMap<String, String> {
        &self.headers
    }

    /// Add a header.
    pub fn add_header(&mut self, key: String, value: String) {
        self.headers.insert(key, value);
    }

    /// Remove a header.
    pub fn remove_header(&mut self, key: &str) -> Option<String> {
        self.headers.remove(key)
    }

    /// Check if connected (has a URL and session ID).
    pub fn is_connected(&self) -> bool {
        !self.url.is_empty() && self.session_id.is_some()
    }

    /// Convert to the protocol Session type.
    pub fn to_protocol(&self) -> ProtocolSession {
        ProtocolSession {
            url: self.url.clone(),
            session_id: self.session_id.clone(),
            protocol_version: self.protocol_version.clone(),
            next_cursor: None,
        }
    }

    /// Load a session from KV data (bytes).
    ///
    /// The caller provides the raw bytes from the KV store. This method
    /// deserializes them into a Session.
    pub fn from_kv_bytes(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }

    /// Save the session to KV bytes.
    ///
    /// Returns the JSON-serialized bytes suitable for storage in a KV store.
    pub fn to_kv_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }
}

impl Default for Session {
    fn default() -> Self {
        Self {
            url: String::new(),
            session_id: None,
            protocol_version: String::new(),
            headers: BTreeMap::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_session_default() {
        let session = Session::default();
        assert!(session.url.is_empty());
        assert!(session.session_id.is_none());
        assert!(session.protocol_version.is_empty());
        assert!(session.headers.is_empty());
    }

    #[test]
    fn test_session_new() {
        let session = Session::new("https://example.com/mcp".to_string(), "2025-11-25".to_string());
        assert_eq!(session.url, "https://example.com/mcp");
        assert_eq!(session.protocol_version, "2025-11-25");
        assert!(session.session_id.is_none());
        assert!(session.headers.is_empty());
    }

    #[test]
    fn test_session_with_fields() {
        let mut headers = BTreeMap::new();
        headers.insert("Authorization".to_string(), "Bearer token".to_string());
        let session = Session::with_fields(
            "https://example.com/mcp".to_string(),
            Some("session-123".to_string()),
            "2025-11-25".to_string(),
            headers,
        );
        assert_eq!(session.url, "https://example.com/mcp");
        assert_eq!(session.session_id, Some("session-123".to_string()));
        assert_eq!(session.protocol_version, "2025-11-25");
        assert_eq!(session.headers.get("Authorization"), Some(&"Bearer token".to_string()));
    }

    #[test]
    fn test_session_serialization() {
        let session = Session {
            url: "https://example.com/mcp".to_string(),
            session_id: Some("session-123".to_string()),
            protocol_version: "2025-11-25".to_string(),
            headers: [("X-Custom".to_string(), "value".to_string())].into(),
        };
        let bytes = session.to_kv_bytes();
        let restored = Session::from_kv_bytes(&bytes).unwrap();
        assert_eq!(session, restored);
    }

    #[test]
    fn test_session_is_connected() {
        let connected = Session::new("https://example.com/mcp".to_string(), "2025-11-25".to_string());
        assert!(connected.is_connected());
        assert!(connected.session_id.is_none()); // but has URL

        let disconnected = Session::default();
        assert!(!disconnected.is_connected());
    }

    #[test]
    fn test_session_to_protocol() {
        let session = Session {
            url: "https://example.com/mcp".to_string(),
            session_id: Some("session-123".to_string()),
            protocol_version: "2025-11-25".to_string(),
            headers: BTreeMap::new(),
        };
        let proto = session.to_protocol();
        assert_eq!(proto.url, "https://example.com/mcp");
        assert_eq!(proto.session_id, Some("session-123".to_string()));
        assert_eq!(proto.protocol_version, "2025-11-25");
        assert_eq!(proto.next_cursor, None);
    }
}