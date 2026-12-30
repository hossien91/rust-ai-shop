//! Per-plugin settings schema declared in `plugin.toml`.
//!
//! A plugin that has settings describes its form in its manifest:
//!
//! ```toml
//! config_tool = "model.configure"       # tool that stores the non-secret fields
//! config_read_tool = "model.configure"  # optional: tool returning current values
//!
//! [[config]]
//! key = "base_url"                      # input key for the configure tool
//! label = "API root"
//! kind = "text"                         # text | number | boolean | secret
//! required = true
//! default = "https://api.openai.com/v1"
//! hint = "scheme and host, no /chat/completions"
//!
//! [[config]]
//! key = "openai_api_key"                # the host secret name
//! label = "API key"
//! kind = "secret"
//! ```
//!
//! The host only parses and forwards this block through `GET /plugins`; the
//! editable UI renders one form per plugin from it. Secret fields never travel
//! over the local bridge: the phone shell stores them in the Keystore under
//! their `key`, which is the same name the plugin reads with `secrets`.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// The settings block of one plugin: which tool saves it and which inputs the
/// form shows, in order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginConfig {
    /// Tool that receives the non-secret fields as one JSON object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Optional read-only tool that returns the current values as a JSON
    /// object keyed like [`fields`](Self::fields).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_tool: Option<String>,
    /// The form fields, in display order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<ConfigField>,
}

impl PluginConfig {
    /// True when the plugin declares neither a tool nor any field, so the
    /// plugins page has no settings screen to open.
    pub fn is_empty(&self) -> bool {
        self.tool.is_none() && self.read_tool.is_none() && self.fields.is_empty()
    }

    /// Parse the settings block out of a `plugin.toml` text.
    ///
    /// Unknown keys (the rest of the manifest) are ignored. An entry with an
    /// empty or duplicate `key` is refused instead of rendering a form that
    /// could never save.
    pub fn from_manifest_text(text: &str) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct Doc {
            #[serde(default)]
            config_tool: Option<String>,
            #[serde(default)]
            config_read_tool: Option<String>,
            #[serde(default)]
            config: Vec<ConfigField>,
        }

        let doc: Doc =
            toml::from_str(text).map_err(|error| format!("parsing the settings block: {error}"))?;

        let mut seen = BTreeSet::new();
        for field in &doc.config {
            if field.key.trim().is_empty() {
                return Err("a [[config]] entry has an empty `key`".to_string());
            }
            if !seen.insert(field.key.as_str()) {
                return Err(format!("duplicate [[config]] key `{}`", field.key));
            }
        }

        Ok(Self {
            tool: doc.config_tool,
            read_tool: doc.config_read_tool,
            fields: doc.config,
        })
    }
}

/// One field of a plugin's settings form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigField {
    /// For a text/number/boolean field: the key in the configure tool's input
    /// object. For a secret field: the host secret name the plugin reads.
    pub key: String,
    /// What the operator sees above the input.
    pub label: String,
    /// Which widget to render.
    #[serde(default)]
    pub kind: ConfigKind,
    /// Whether saving refuses an empty value for this field.
    #[serde(default)]
    pub required: bool,
    /// Pre-filled value for a fresh install; absent means empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// One line of help under the input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// The input widget a [`ConfigField`] renders as.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfigKind {
    /// Single-line text.
    #[default]
    Text,
    /// A number input.
    Number,
    /// A checkbox.
    Boolean,
    /// A password input written to the host secret store.
    Secret,
}

#[cfg(test)]
mod tests {
    use super::{ConfigField, ConfigKind, PluginConfig};

    const SAMPLE: &str = r#"
id = "sample"
name = "Sample"
version = "0.1.0"
capabilities = ["kv", "secrets"]

config_tool = "sample.configure"
config_read_tool = "sample.settings"

[[config]]
key = "base_url"
label = "API root"
kind = "text"
required = true
default = "https://api.example.com/v1"
hint = "no trailing slash"

[[config]]
key = "sample_api_key"
label = "API key"
kind = "secret"
"#;

    #[test]
    fn parses_tool_and_fields_in_order() {
        let config = PluginConfig::from_manifest_text(SAMPLE).expect("parse");
        assert_eq!(config.tool.as_deref(), Some("sample.configure"));
        assert_eq!(config.read_tool.as_deref(), Some("sample.settings"));
        assert_eq!(
            config.fields,
            vec![
                ConfigField {
                    key: "base_url".to_string(),
                    label: "API root".to_string(),
                    kind: ConfigKind::Text,
                    required: true,
                    default: Some("https://api.example.com/v1".to_string()),
                    hint: Some("no trailing slash".to_string()),
                },
                ConfigField {
                    key: "sample_api_key".to_string(),
                    label: "API key".to_string(),
                    kind: ConfigKind::Secret,
                    required: false,
                    default: None,
                    hint: None,
                },
            ]
        );
    }

    #[test]
    fn a_manifest_without_a_settings_block_is_empty() {
        let config = PluginConfig::from_manifest_text(
            "id = \"plain\"\nname = \"Plain\"\nversion = \"0.1.0\"\n",
        )
        .expect("parse");
        assert!(config.is_empty(), "{config:?}");
    }

    #[test]
    fn rejects_empty_and_duplicate_keys() {
        let empty = "[[config]]\nkey = \"\"\nlabel = \"x\"\n";
        assert!(PluginConfig::from_manifest_text(empty).is_err());

        let duplicate =
            "[[config]]\nkey = \"a\"\nlabel = \"x\"\n[[config]]\nkey = \"a\"\nlabel = \"y\"\n";
        let error = PluginConfig::from_manifest_text(duplicate).expect_err("duplicate");
        assert!(error.contains("duplicate"), "{error}");
    }

    #[test]
    fn a_plugin_with_only_a_secret_field_still_has_a_form() {
        let only_secret = "[[config]]\nkey = \"zen_api_key\"\nlabel = \"key\"\nkind = \"secret\"\n";
        let config = PluginConfig::from_manifest_text(only_secret).expect("parse");
        assert!(!config.is_empty());
        assert!(config.tool.is_none());
        assert_eq!(config.fields.len(), 1);
    }

    #[test]
    fn the_shipped_plugins_declare_their_settings_forms() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for relative in [
            "plugins/model-openai/plugin.toml",
            "plugins/zenproxy/plugin.toml",
            "plugins/store-woo/plugin.toml",
        ] {
            let path = root.join(relative);
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("reading {}: {error}", path.display()));
            let config = PluginConfig::from_manifest_text(&text)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            assert!(
                !config.fields.is_empty(),
                "{} declares no [[config]] fields",
                path.display()
            );
        }
    }
}
