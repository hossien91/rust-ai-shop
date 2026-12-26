//! What a plugin author implements.

use alloc::{string::String, vec::Vec};

use kernel::Manifest;

use crate::{Context, PluginError};

/// One tool a plugin exposes to the agent or to other plugins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tool {
    /// Stable name, namespaced by the plugin, such as `store.products.list`.
    pub name: &'static str,
    /// One line telling the model what the tool does.
    pub description: &'static str,
    /// JSON Schema of the input, if the tool takes structured arguments.
    ///
    /// The SDK has no JSON dependency, so this is an opaque schema string the
    /// host validates. `None` means the tool takes raw bytes.
    pub input_schema: Option<&'static str>,
}

impl Tool {
    /// A tool without an input schema.
    pub const fn new(name: &'static str, description: &'static str) -> Self {
        Self {
            name,
            description,
            input_schema: None,
        }
    }

    /// A tool with a JSON Schema for its input.
    pub const fn with_schema(
        name: &'static str,
        description: &'static str,
        input_schema: &'static str,
    ) -> Self {
        Self {
            name,
            description,
            input_schema: Some(input_schema),
        }
    }
}

/// One HTTP route a plugin registers with the host.
///
/// The host owns the socket; the plugin only declares which (method, path)
/// pairs map to which tool. Path parameters use `{name}` syntax: the host
/// extracts them from the URL and merges them into the tool input along
/// with query parameters and (for POST/PUT) the JSON body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    /// HTTP method: `"GET"`, `"POST"`, `"PUT"`, `"DELETE"`.
    pub method: String,
    /// Path pattern, e.g. `"/products"` or `"/products/{id}"`.
    pub path: String,
    /// The tool to invoke when this route matches.
    pub tool: String,
}

impl Route {
    /// A route mapping `(method, path)` to `tool`.
    pub fn new(
        method: impl Into<String>,
        path: impl Into<String>,
        tool: impl Into<String>,
    ) -> Self {
        Self {
            method: method.into(),
            path: path.into(),
            tool: tool.into(),
        }
    }
}

/// A plugin: metadata, lifecycle hooks and tool calls.
///
/// The host drives the same trait in both worlds. Natively it holds the value
/// in memory and calls the methods directly. In WASM it instantiates the
/// module, calls the exported entry points (see the `wasm` module) and forwards
/// host functions to a [`Context`] implementation on the host side.
///
/// Lifecycle, in order:
///
/// ```text
/// on_load   once, after the manifest is registered and capabilities granted
/// on_start  after every dependency started; may run many times
/// call      zero or more tool calls while started
/// on_stop   before the plugin is stopped or unloaded
/// ```
///
/// Every hook has a default, so a plugin only writes what it needs.
pub trait Plugin {
    /// Static metadata, identical to the `plugin.toml` the host registered.
    fn manifest() -> Manifest
    where
        Self: Sized;

    /// Tools this plugin exposes. Called by the host to build its tool registry.
    fn tools(&self) -> &'static [Tool]
    where
        Self: Sized,
    {
        &[]
    }

    /// HTTP routes this plugin registers on the host's listener.
    ///
    /// The host serves these alongside its built-in routes (`/health`,
    /// `/tools`, `/call`, `/v1/...`). A matching request is dispatched to
    /// the named tool with path parameters, query parameters and the JSON
    /// body merged into the input. Requires the `listen` capability.
    fn routes(&self) -> Vec<Route>
    where
        Self: Sized,
    {
        Vec::new()
    }

    /// Called once after the manifest is registered and grants are decided.
    /// Use it to validate configuration and open resources.
    fn on_load(&mut self, _ctx: &mut dyn Context) -> Result<(), PluginError> {
        Ok(())
    }

    /// Called when the plugin is started. Every required service is available.
    fn on_start(&mut self, _ctx: &mut dyn Context) -> Result<(), PluginError> {
        Ok(())
    }

    /// Called before the plugin is stopped. Flush state here; the plugin must
    /// still be usable if the host later starts it again.
    fn on_stop(&mut self, _ctx: &mut dyn Context) -> Result<(), PluginError> {
        Ok(())
    }

    /// Dispatch one tool call.
    ///
    /// `tool` is one of [`tools`](Plugin::tools) by name; `input` is the raw
    /// argument bytes (JSON when the tool declared a schema). The result is the
    /// raw output bytes. An unknown tool must return
    /// [`PluginError::UnsupportedTool`] and a missing capability must surface
    /// as [`PluginError::PermissionDenied`] from the context.
    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError>;
}

/// Helper for the common "unknown tool" arm of [`Plugin::call`].
pub fn unsupported(tool: &str) -> PluginError {
    PluginError::UnsupportedTool {
        tool: String::from(tool),
    }
}
