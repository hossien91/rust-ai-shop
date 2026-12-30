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
//! kind = "text"                         # interpreted by the editable UI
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
//! The host is deliberately only a conduit for this block: `kind` is an open
//! string, `default` may be any TOML value and every unrecognised field
//! attribute is forwarded unchanged through `GET /plugins`. The editable UI
//! therefore owns the widget vocabulary; a new widget (`select`, `textarea`,
//! …) needs only `ui/app.js` and the plugin manifest, not a new native host.
//!
//! Secret fields never travel over the local bridge: the phone shell stores
//! them in the Keystore under their `key`, which is the same name the plugin
//! reads with `secrets`.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

/// The settings block of one plugin: which tool saves it and which inputs the
/// form shows, in order.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct PluginConfig {
    /// Tool that receives the non-secret fields as one JSON object.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Optional read-only tool that returns the current values as a JSON
    /// object keyed like [`fields`](Self::fields).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_tool: Option<String>,
    /// The form fields, in display order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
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
    /// Unknown keys (the rest of the manifest) are ignored. A field's `kind`
    /// and any extra attributes are kept verbatim. Only an entry that could
    /// never be rendered — an empty or duplicate `key`, or a wrongly typed
    /// core attribute — is refused; callers treat that as a best-effort
    /// fallback rather than failing the plugin itself.
    pub fn from_manifest_text(text: &str) -> Result<Self, String> {
        let root: toml::Table =
            toml::from_str(text).map_err(|error| format!("parsing the settings block: {error}"))?;

        let tool = optional_string(&root, "config_tool")?;
        let read_tool = optional_string(&root, "config_read_tool")?;
        let entries = match root.get("config") {
            None => Vec::new(),
            Some(toml::Value::Array(entries)) => entries.clone(),
            Some(_) => {
                return Err("`config` must be an array of tables ([[config]])".to_string());
            }
        };

        let mut fields = Vec::with_capacity(entries.len());
        let mut seen = BTreeSet::new();
        for (index, entry) in entries.into_iter().enumerate() {
            let table = match entry {
                toml::Value::Table(table) => table,
                _ => {
                    return Err(format!("[[config]] entry #{} must be a table", index + 1));
                }
            };
            let field = ConfigField::from_table(table)
                .map_err(|error| format!("[[config]] entry #{}: {error}", index + 1))?;
            if !seen.insert(field.key.clone()) {
                return Err(format!("duplicate [[config]] key `{}`", field.key));
            }
            fields.push(field);
        }

        Ok(Self {
            tool,
            read_tool,
            fields,
        })
    }
}

fn optional_string(root: &toml::Table, name: &str) -> Result<Option<String>, String> {
    match root.get(name) {
        None => Ok(None),
        Some(toml::Value::String(value)) if value.trim().is_empty() => Ok(None),
        Some(toml::Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(format!("`{name}` must be a string")),
    }
}

fn default_kind() -> String {
    "text".to_string()
}

/// One field of a plugin's settings form.
///
/// The typed attributes are the minimal contract shared by every widget;
/// `kind` stays open and anything else in the `[[config]]` table lands in
/// [`extra`](Self::extra) and is serialised alongside them.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConfigField {
    /// For a text/number/boolean field: the key in the configure tool's input
    /// object. For a secret field: the host secret name the plugin reads.
    pub key: String,
    /// What the operator sees above the input; defaults to `key` when absent.
    pub label: String,
    /// Which widget to render (open string; the UI decides what it supports).
    pub kind: String,
    /// Whether saving refuses an empty value for this field.
    pub required: bool,
    /// Pre-filled value for a fresh install; absent means empty. Kept as the
    /// declared TOML value so booleans, numbers and future widget defaults
    /// survive the trip to the UI unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<toml::Value>,
    /// One line of help under the input.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// Extra attributes for widget kinds the host does not know about.
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

impl ConfigField {
    fn from_table(mut table: toml::Table) -> Result<Self, String> {
        let key = match table.remove("key") {
            Some(toml::Value::String(key)) => key.trim().to_string(),
            Some(_) => return Err("`key` must be a string".to_string()),
            None => return Err("a [[config]] entry is missing `key`".to_string()),
        };
        if key.is_empty() {
            return Err("a [[config]] entry has an empty `key`".to_string());
        }

        let label = match table.remove("label") {
            Some(toml::Value::String(label)) if !label.trim().is_empty() => label,
            Some(toml::Value::String(_)) | None => key.clone(),
            Some(_) => return Err(format!("`{key}.label` must be a string")),
        };
        let kind = match table.remove("kind") {
            Some(toml::Value::String(kind)) if !kind.trim().is_empty() => kind,
            Some(toml::Value::String(_)) | None => default_kind(),
            Some(_) => return Err(format!("`{key}.kind` must be a string")),
        };
        let required = match table.remove("required") {
            Some(toml::Value::Boolean(required)) => required,
            None => false,
            Some(_) => return Err(format!("`{key}.required` must be a boolean")),
        };
        let default = table.remove("default");
        let hint = match table.remove("hint") {
            Some(toml::Value::String(hint)) if !hint.trim().is_empty() => Some(hint),
            Some(toml::Value::String(_)) | None => None,
            Some(_) => return Err(format!("`{key}.hint` must be a string")),
        };

        Ok(Self {
            key,
            label,
            kind,
            required,
            default,
            hint,
            extra: table.into_iter().collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::{ConfigField, PluginConfig};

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
                    kind: "text".to_string(),
                    required: true,
                    default: Some(toml::Value::String(
                        "https://api.example.com/v1".to_string()
                    )),
                    hint: Some("no trailing slash".to_string()),
                    extra: BTreeMap::new(),
                },
                ConfigField {
                    key: "sample_api_key".to_string(),
                    label: "API key".to_string(),
                    kind: "secret".to_string(),
                    required: false,
                    default: None,
                    hint: None,
                    extra: BTreeMap::new(),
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
    fn unknown_kinds_and_extra_attributes_pass_through_unchanged() {
        let future = r#"
[[config]]
key = "mode"
label = "Mode"
kind = "select"
options = [
  { value = "fast", label = "Fast" },
  { value = "accurate", label = "Accurate" },
]
placeholder = "pick one"

[[config]]
key = "enabled"
default = true
"#;
        let config = PluginConfig::from_manifest_text(future).expect("parse");
        assert_eq!(config.fields[0].kind, "select");
        assert_eq!(config.fields[1].kind, "text");
        assert_eq!(config.fields[1].label, "enabled");

        let value = serde_json::to_value(&config).expect("serialize");
        assert_eq!(
            value,
            json!({
                "fields": [
                    {
                        "key": "mode",
                        "label": "Mode",
                        "kind": "select",
                        "required": false,
                        "options": [
                            { "value": "fast", "label": "Fast" },
                            { "value": "accurate", "label": "Accurate" }
                        ],
                        "placeholder": "pick one"
                    },
                    {
                        "key": "enabled",
                        "label": "enabled",
                        "kind": "text",
                        "required": false,
                        "default": true
                    }
                ]
            })
        );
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
