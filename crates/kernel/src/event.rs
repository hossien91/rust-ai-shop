use semver::Version;
use serde::{Deserialize, Serialize};

use crate::{Capability, PluginId};

/// What happened to a plugin, in order. The host forwards these to logs and
/// to the UI; the kernel keeps them in a queue until they are drained.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "event")]
pub enum LifecycleEvent {
    Registered {
        plugin: PluginId,
    },
    Granted {
        plugin: PluginId,
        capability: Capability,
    },
    Loaded {
        plugin: PluginId,
    },
    Started {
        plugin: PluginId,
    },
    Stopped {
        plugin: PluginId,
    },
    Failed {
        plugin: PluginId,
        reason: String,
    },
    ServiceProvided {
        plugin: PluginId,
        service: String,
        version: Version,
    },
}
