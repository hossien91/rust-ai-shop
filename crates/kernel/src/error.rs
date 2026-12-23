use thiserror::Error;

/// Everything the registry can refuse to do.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum KernelError {
    #[error("invalid plugin id `{0}`")]
    InvalidPluginId(String),

    #[error(
        "invalid capability `{0}` (expected log, kv, secrets, process, http:host1,host2 or fs:root)"
    )]
    InvalidCapability(String),

    #[error("service `{name}` is already provided")]
    ServiceAlreadyProvided { name: String },

    #[error("service `{name}` is not provided")]
    ServiceMissing { name: String },

    #[error("service `{name}` is at version {found} but {required} is required")]
    ServiceVersionMismatch {
        name: String,
        found: String,
        required: String,
    },

    #[error("service `{name}` is registered with a different type")]
    ServiceTypeMismatch { name: String },

    #[error("plugin `{plugin}` does not declare service `{service}` at version {version}")]
    ServiceNotDeclared {
        plugin: String,
        service: String,
        version: String,
    },

    #[error("plugin `{0}` is already registered")]
    PluginAlreadyRegistered(String),

    #[error("plugin `{0}` is not registered")]
    PluginNotRegistered(String),

    #[error(
        "plugin `{plugin}` needs `{service}` ({required}) but no registered plugin provides it"
    )]
    UnresolvedDependency {
        plugin: String,
        service: String,
        required: String,
    },

    #[error("dependency cycle between plugins: {plugins:?}")]
    DependencyCycle { plugins: Vec<String> },

    #[error("plugin `{plugin}` is still required by `{by}`")]
    PluginInUse { plugin: String, by: String },

    #[error("plugin `{plugin}` is disabled")]
    PluginDisabled { plugin: String },

    #[error("update of plugin `{plugin}` rejected: {reason}")]
    UpdateRejected { plugin: String, reason: String },

    #[error("plugin `{plugin}` needs `{service}` but its provider is not started")]
    DependencyNotStarted { plugin: String, service: String },

    #[error("plugin `{plugin}` did not request capability `{capability}`")]
    CapabilityNotRequested { plugin: String, capability: String },

    #[error("invalid transition for plugin `{plugin}`: {from} -> {to}")]
    InvalidTransition {
        plugin: String,
        from: String,
        to: String,
    },

    #[error("plugin needs host >= {required} but this host is {host}")]
    HostTooOld { host: String, required: String },
}
