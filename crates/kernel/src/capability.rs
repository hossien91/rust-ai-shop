use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::KernelError;

/// A permission a plugin can ask for in its manifest and be granted at
/// runtime. The kernel only stores grants; the host functions that enforce
/// them live in the plugin runtime.
///
/// Manifests write capabilities as strings: `"log"`, `"kv"`, `"process"`,
/// `"http:api.example.com,cdn.example.com"`, `"fs:/data/workspace"` or
/// `"listen:127.0.0.1:8080"`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Capability {
    /// Write to the structured log.
    Log,
    /// Keep small values in the host key-value store.
    Kv,
    /// Read and write durable records through the host storage API (Phase
    /// 18); `kv` grants remain accepted as the legacy spelling.
    Storage,
    /// Talk HTTP to the listed hosts only.
    Http(Vec<String>),
    /// Read and write files under the listed roots only.
    Fs(Vec<String>),
    /// Serve HTTP routes on the listed local endpoints only. The host owns
    /// the sockets; the plugin registers routes and answers requests — a
    /// WASM guest never binds a port itself.
    Listen(Vec<String>),
    /// Read named secrets (API keys, tokens) from the host secret store. The
    /// values themselves never enter the plugin's memory beyond the call.
    Secrets,
    /// Spawn processes (always behind a user approval).
    Process,
    /// Call tools on another plugin through the host's service bridge,
    /// naming the provided service (`"service:model"`).
    Service(String),
    /// Read and edit the editable UI through the host's UI store
    /// (`filesDir/ui`). The host confines every operation to that directory.
    Ui,
}

impl Capability {
    fn parse(text: &str) -> Result<Self, KernelError> {
        let (kind, rest) = text
            .split_once(':')
            .map_or((text, ""), |(kind, rest)| (kind, rest));
        let list = || -> Vec<String> {
            rest.split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_owned)
                .collect()
        };
        match (kind.trim(), rest.is_empty()) {
            ("log", _) => Ok(Self::Log),
            ("kv", _) => Ok(Self::Kv),
            ("storage", _) => Ok(Self::Storage),
            ("secrets", _) => Ok(Self::Secrets),
            ("process", _) => Ok(Self::Process),
            ("http", false) => Ok(Self::Http(list())),
            ("fs", false) => Ok(Self::Fs(list())),
            ("listen", false) => Ok(Self::Listen(list())),
            ("service", false) => Ok(Self::Service(rest.trim().to_owned())),
            ("ui", _) => Ok(Self::Ui),
            _ => Err(KernelError::InvalidCapability(text.to_owned())),
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Log => f.write_str("log"),
            Self::Kv => f.write_str("kv"),
            Self::Storage => f.write_str("storage"),
            Self::Http(hosts) => write!(f, "http:{}", hosts.join(",")),
            Self::Fs(roots) => write!(f, "fs:{}", roots.join(",")),
            Self::Listen(endpoints) => write!(f, "listen:{}", endpoints.join(",")),
            Self::Secrets => f.write_str("secrets"),
            Self::Process => f.write_str("process"),
            Self::Service(name) => write!(f, "service:{name}"),
            Self::Ui => f.write_str("ui"),
        }
    }
}

impl Serialize for Capability {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Capability {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::Capability;

    #[test]
    fn ui_capability_round_trips_through_text() {
        let capability: Capability = serde_json::from_str("\"ui\"").unwrap();
        assert_eq!(capability, Capability::Ui);
        assert_eq!(capability.to_string(), "ui");
        assert_eq!(serde_json::to_string(&capability).unwrap(), "\"ui\"");
    }
}
