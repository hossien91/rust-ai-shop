//! Typed configuration for the host CLI.
//!
//! Re--exports the shared [`config`] crate implementation.
//!
//! The host reads one optional TOML file — `config.toml` in the working
//! directory by default, or the path given with `--config FILE` — and turns
//! it into a typed [`Config`]:
//!
//! ```toml
//! [storage]
//! backend = "sqlite"     # "sqlite" (default); "jsonl" is a legacy alias
//!
//! [secrets]
//! source = "unavailable" # "unavailable" (default) or "env"
//! ```
//!
//! The file is optional: [`load_or_default`] yields [`Config::default()`]
//! when it does not exist, while [`load`] requires it. What *is* in the file
//! is taken strictly. Unknown keys and tables are rejected
//! (`deny_unknown_fields`) so a typo like `backed` fails loudly instead of
//! silently keeping the default behaviour, while missing tables and keys
//! fall back to defaults so a file only states what differs from them.
//!
//! Re-export the shared config crate implementation.
pub use config::{
    Config, ConfigError, DEFAULT_CONFIG_FILE, SecretsSection, SecretsSource, StorageBackend, load,
    load_or_default,
};
