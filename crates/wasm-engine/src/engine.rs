//! The extism-compatible wasm plugin runtime.
//!
//! [`PluginEngine`] is a unit handle over one process-wide wasmtime
//! [`Engine`]. Each instantiated plugin gets its own [`Store`] holding the
//! WASI preview 1 context, the host services, the sandbox grants and a handle
//! to the linked extism kernel.
//!
//! Every exported call follows the same sequence as extism's `raw_call`:
//!
//! 1. reject modules that do not export the requested function with the
//!    expected `() -> i32` shape;
//! 2. refill the fuel budget and arm the epoch deadline;
//! 3. clear input/output/error state in the kernel and publish the input
//!    buffer there;
//! 4. call the export;
//! 5. surface a fuel exhaustion, an error-slot message from the guest, a WASI
//!    exit, a timeout trap, or the output buffer in that order.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use plugin_sdk::{Module, PluginError, PluginInstance, PluginRuntime, RuntimeServices, Sandbox};
use wasmtime::{
    Config, Engine, FuncType, Instance, Linker, Module as WasmModule, Store, Val, ValType,
};
use wasmtime_wasi::WasiCtxBuilder;

use crate::abi::KERNEL_WASM;
use crate::kernel::Kernel as ExtismKernel;
use crate::timer::Deadline;

/// Budget used when the sandbox does not set one: large enough that no real
/// plugin hits it, small enough that it never overflows wasmtime's counters.
const DEFAULT_FUEL: u64 = u64::MAX / 2;

/// A deadline far enough away that epoch interruption effectively never fires.
const NO_EPOCH_DEADLINE: u64 = u64::MAX / 2;

/// State stored inside every plugin's [`Store`].
pub(crate) struct HostState {
    /// Host services the imports forward to.
    pub(crate) services: Arc<dyn RuntimeServices>,
    /// The sandbox grants checked before every host operation.
    pub(crate) capabilities: Arc<Vec<kernel::Capability>>,
    /// WASI preview 1 context (preopened `/project` when configured).
    pub(crate) wasi: wasmtime_wasi::p1::WasiP1Ctx,
    /// Handles to the linked extism kernel; set right before instantiation.
    pub(crate) kernel: Option<ExtismKernel>,
}

/// The wasmtime-backed runtime for [`Module::Wasm`] plugins.
#[derive(Debug, Clone, Copy, Default)]
pub struct PluginEngine;

impl PluginEngine {
    /// Create a handle to the shared wasm engine.
    ///
    /// Compiling the engine is process-wide and lazy, so calling this is
    /// cheap after the first plugin.
    pub fn new() -> Self {
        Self
    }
}

impl PluginRuntime for PluginEngine {
    fn name(&self) -> &'static str {
        "wasm"
    }

    fn supports(&self, module: &Module) -> bool {
        matches!(module, Module::Wasm(_))
    }

    fn instantiate(
        &self,
        module: Module,
        sandbox: Sandbox,
        services: Arc<dyn RuntimeServices>,
    ) -> Result<Box<dyn PluginInstance>, PluginError> {
        let Module::Wasm(bytes) = module else {
            return Err(host_error(
                "instantiate",
                "the wasm engine only supports `Module::Wasm`",
            ));
        };
        Ok(Box::new(WasmPlugin::new(&bytes, sandbox, services)?))
    }
}

fn shared_engine() -> Result<&'static Engine, PluginError> {
    static ENGINE: OnceLock<Result<Engine, String>> = OnceLock::new();
    let engine = ENGINE.get_or_init(|| {
        let mut config = Config::new();
        config.consume_fuel(true);
        config.epoch_interruption(true);
        Engine::new(&config).map_err(|error| error.to_string())
    });
    engine.as_ref().map_err(|message| {
        host_error(
            "instantiate",
            format!("unable to create the wasm engine: {message}"),
        )
    })
}

pub(crate) fn host_error(operation: &'static str, message: impl Into<String>) -> PluginError {
    PluginError::Host {
        operation,
        message: message.into(),
    }
}

fn status_error(
    operation: &'static str,
    tool: Option<&str>,
    code: i32,
    message: String,
) -> PluginError {
    match code {
        2 => PluginError::PermissionDenied {
            // A guest typically reports `PluginError::PermissionDenied`'s
            // `Display` text ("capability `http:x` was not granted") as its
            // error message. Keep the capability spelling so formatting the
            // host error does not wrap it a second time.
            capability: message
                .strip_prefix("capability `")
                .and_then(|rest| rest.strip_suffix("` was not granted"))
                .unwrap_or(&message)
                .to_string(),
        },
        3 => PluginError::UnsupportedTool {
            tool: tool.unwrap_or_default().to_string(),
        },
        4 => PluginError::InvalidInput {
            tool: tool.unwrap_or(operation).to_string(),
            reason: message,
        },
        5 => PluginError::ApprovalDenied { action: message },
        _ => PluginError::Host { operation, message },
    }
}

/// Arm the store's epoch deadline for one call, starting the timer thread
/// when the sandbox sets a timeout.
fn arm_deadline(store: &mut Store<HostState>, timeout: Option<Duration>) -> Option<Deadline> {
    match timeout {
        Some(timeout) => {
            store.set_epoch_deadline(1);
            Some(Deadline::start(store.engine().clone(), timeout))
        }
        None => {
            store.set_epoch_deadline(NO_EPOCH_DEADLINE);
            None
        }
    }
}

fn read_kernel_bytes(
    store: &Store<HostState>,
    kernel: &ExtismKernel,
    offset: i64,
    length: i64,
) -> Result<Vec<u8>, String> {
    let offset = u64::try_from(offset).map_err(|_| format!("negative guest offset {offset}"))?;
    let length = u64::try_from(length).map_err(|_| format!("negative guest length {length}"))?;
    let start = usize::try_from(offset).map_err(|_| format!("invalid guest offset {offset}"))?;
    let len = usize::try_from(length).map_err(|_| format!("guest length {length} is too large"))?;
    let data = kernel.memory.data(store);
    let end = start
        .checked_add(len)
        .ok_or_else(|| "guest buffer overflows memory".to_string())?;
    let bytes = data
        .get(start..end)
        .ok_or_else(|| format!("guest buffer at {offset} of {len} bytes is outside memory"))?;
    Ok(bytes.to_vec())
}

/// One instantiated extism-compatible wasm plugin.
struct WasmPlugin {
    store: Store<HostState>,
    instance: Instance,
    kernel: ExtismKernel,
    /// Per-call fuel budget (or [`DEFAULT_FUEL`] when unlimited).
    budget: u64,
    /// Per-call wall-clock timeout, if the sandbox sets one.
    timeout: Option<Duration>,
    manifest: Option<kernel::Manifest>,
}

impl WasmPlugin {
    fn new(
        bytes: &[u8],
        sandbox: Sandbox,
        services: Arc<dyn RuntimeServices>,
    ) -> Result<Self, PluginError> {
        let engine = shared_engine()?;
        let module = WasmModule::new(engine, bytes).map_err(|error| {
            host_error(
                "instantiate",
                format!("unable to compile the wasm module: {error}"),
            )
        })?;
        let kernel_module = WasmModule::new(engine, KERNEL_WASM).map_err(|error| {
            host_error(
                "instantiate",
                format!("unable to compile the extism kernel: {error}"),
            )
        })?;

        let mut wasi_builder = WasiCtxBuilder::new();
        if !sandbox.project_root.is_empty() {
            wasi_builder
                .preopened_dir(
                    &sandbox.project_root,
                    "/project",
                    wasmtime_wasi::FsPerms::ReadOnly,
                )
                .map_err(|error| {
                    host_error(
                        "instantiate",
                        format!("unable to preopen `{}`: {error}", sandbox.project_root),
                    )
                })?;
        }
        let wasi = wasi_builder.build_p1();
        // Withhold `process` unless this host can actually execute commands
        // (no execution manager wired, or on Android no PRoot rootfs/tracer):
        // exec, spawn and require then refuse the grant consistently.
        let mut capabilities = sandbox.capabilities.clone();
        if !services.exec_available() {
            capabilities.retain(|capability| !matches!(capability, kernel::Capability::Process));
        }
        let capabilities = Arc::new(capabilities);
        let budget = sandbox.fuel.unwrap_or(DEFAULT_FUEL);
        let timeout = sandbox.timeout;

        let mut store = Store::new(
            engine,
            HostState {
                services,
                capabilities,
                wasi,
                kernel: None,
            },
        );
        store.set_fuel(budget).map_err(|error| {
            host_error(
                "instantiate",
                format!("unable to set the fuel budget: {error}"),
            )
        })?;
        store.set_epoch_deadline(NO_EPOCH_DEADLINE);

        let mut linker: Linker<HostState> = Linker::new(engine);
        linker.allow_shadowing(true);
        crate::host::register(&mut linker, engine).map_err(instantiate_error)?;
        let kernel = ExtismKernel::link(&mut linker, &mut store, &kernel_module)
            .map_err(instantiate_error)?;
        wasmtime_wasi::p1::add_to_linker_sync(&mut linker, |state: &mut HostState| &mut state.wasi)
            .map_err(instantiate_error)?;
        store.data_mut().kernel = Some(kernel.clone());
        let instance = linker
            .instantiate(&mut store, &module)
            .map_err(instantiate_error)?;

        // Run the guest's WASI reactor/ctors initializer, if it has one.
        let init = instance
            .get_func(&mut store, "__wasm_call_ctors")
            .or_else(|| instance.get_func(&mut store, "_initialize"));
        if let Some(init) = init {
            let ty: FuncType = init.ty(&store);
            if ty.params().next().is_none() && ty.results().next().is_none() {
                store.set_fuel(budget).map_err(instantiate_error)?;
                let deadline = arm_deadline(&mut store, timeout);
                init.call(&mut store, &[], &mut [])
                    .map_err(instantiate_error)?;
                drop(deadline);
            }
        }

        Ok(Self {
            store,
            instance,
            kernel,
            budget,
            timeout,
            manifest: None,
        })
    }

    /// Call one exported function with `input` and return its output bytes.
    fn invoke(
        &mut self,
        export: &'static str,
        input: &[u8],
        tool: Option<&str>,
    ) -> Result<Vec<u8>, PluginError> {
        let instance = self.instance;
        let Some(func) = instance.get_func(&mut self.store, export).filter(|func| {
            let ty = func.ty(&self.store);
            ty.params().next().is_none()
                && match ty.results().len() {
                    0 => true,
                    1 => matches!(ty.results().next(), Some(ValType::I32)),
                    _ => false,
                }
        }) else {
            return Err(host_error(
                export,
                format!("plugin does not export `{export}`"),
            ));
        };
        let result_count = func.ty(&self.store).results().len();
        if result_count > 1 {
            return Err(host_error(
                export,
                format!("Function {export} has {result_count} results, expected 0 or 1"),
            ));
        }

        // Fresh fuel budget for this call.
        self.store.set_fuel(self.budget).map_err(|error| {
            host_error(export, format!("unable to set the fuel budget: {error}"))
        })?;

        // Clear the previous call's error, input and output state.
        let kernel = self.kernel.clone();
        kernel
            .error_set
            .call(&mut self.store, 0)
            .map_err(|error| host_error(export, format!("extism error_set failed: {error}")))?;
        kernel
            .reset
            .call(&mut self.store, ())
            .map_err(|error| host_error(export, format!("extism reset failed: {error}")))?;

        // Publish this call's input in kernel memory.
        if input.is_empty() {
            kernel
                .input_set
                .call(&mut self.store, (0, 0))
                .map_err(|error| {
                    host_error(export, format!("unable to set extism input: {error}"))
                })?;
        } else {
            let length = i64::try_from(input.len())
                .map_err(|_| host_error(export, "plugin input is too large"))?;
            let offset = kernel
                .alloc
                .call(&mut self.store, length)
                .map_err(|error| {
                    host_error(export, format!("failed to allocate extism memory: {error}"))
                })?;
            if offset == 0 {
                return Err(host_error(export, "plugin out of memory"));
            }
            {
                let data = kernel.memory.data_mut(&mut self.store);
                let start = usize::try_from(offset)
                    .map_err(|_| host_error(export, "invalid extism allocation offset"))?;
                let end = start
                    .checked_add(input.len())
                    .ok_or_else(|| host_error(export, "extism allocation overflows memory"))?;
                let slot = data
                    .get_mut(start..end)
                    .ok_or_else(|| host_error(export, "extism allocation is outside memory"))?;
                slot.copy_from_slice(input);
            }
            kernel
                .input_set
                .call(&mut self.store, (offset, length))
                .map_err(|error| {
                    host_error(export, format!("unable to set extism input: {error}"))
                })?;
        }

        let deadline = arm_deadline(&mut self.store, self.timeout);
        let mut results = vec![Val::I32(0); result_count];
        let call_result = func.call(&mut self.store, &[], &mut results);
        drop(deadline);

        if self.store.get_fuel().is_ok_and(|fuel| fuel == 0) {
            return Err(host_error(export, "plugin ran out of fuel"));
        }

        // A guest error message takes priority over a non-zero return code,
        // but a *successful* call may still carry an old message in the
        // error slot: a plugin is allowed to probe a host call, catch the
        // failure (e.g. "is this secret present?") and continue normally.
        let error_offset = kernel.error_get.call(&mut self.store, ()).unwrap_or(0);
        let code = match &call_result {
            Ok(()) if !results.is_empty() => results.first().and_then(Val::i32).unwrap_or(-1),
            Ok(()) => 0,
            Err(_) => -1,
        };
        let succeeded = matches!(&call_result, Ok(()))
            && if results.is_empty() {
                error_offset == 0
            } else {
                code == 0
            };
        if !succeeded && error_offset != 0 {
            let error_length = kernel
                .length
                .call(&mut self.store, error_offset)
                .unwrap_or(0);
            let message = match read_kernel_bytes(&self.store, &kernel, error_offset, error_length)
            {
                Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                Err(error) => format!("unable to load error message from memory: {error}"),
            };
            return Err(status_error(export, tool, code, message));
        }

        if let Err(error) = &call_result {
            if let Some(exit) = error.downcast_ref::<wasmtime_wasi::I32Exit>() {
                if exit.0 == 0 {
                    return Ok(Vec::new());
                }
                return Err(host_error(
                    export,
                    format!("plugin exited with code {}", exit.0),
                ));
            }
            if let Some(wasmtime::Trap::Interrupt) = error.downcast_ref::<wasmtime::Trap>() {
                return Err(host_error(export, "timeout"));
            }
            return Err(host_error(export, error.to_string()));
        }

        let output_offset = kernel
            .output_offset
            .call(&mut self.store, ())
            .map_err(|error| {
                host_error(
                    export,
                    format!("unable to read plugin output offset: {error}"),
                )
            })?;
        let output_length = kernel
            .output_length
            .call(&mut self.store, ())
            .map_err(|error| {
                host_error(
                    export,
                    format!("unable to read plugin output length: {error}"),
                )
            })?;
        if output_length == 0 {
            return Ok(Vec::new());
        }
        read_kernel_bytes(&self.store, &kernel, output_offset, output_length)
            .map_err(|error| host_error(export, format!("invalid plugin output: {error}")))
    }
}

impl PluginInstance for WasmPlugin {
    fn manifest(&mut self) -> Result<kernel::Manifest, PluginError> {
        if let Some(manifest) = &self.manifest {
            return Ok(manifest.clone());
        }
        let bytes = self.invoke("plugin_manifest", &[], None)?;
        let text = String::from_utf8(bytes).map_err(|error| PluginError::Host {
            operation: "plugin_manifest",
            message: format!("manifest is not valid UTF-8: {error}"),
        })?;
        let manifest: kernel::Manifest =
            serde_json::from_str(&text).map_err(|error| PluginError::Host {
                operation: "plugin_manifest",
                message: format!("invalid manifest JSON: {error}"),
            })?;
        self.manifest = Some(manifest.clone());
        Ok(manifest)
    }

    fn load(&mut self) -> Result<(), PluginError> {
        self.invoke("plugin_load", &[], None)?;
        Ok(())
    }

    fn start(&mut self) -> Result<(), PluginError> {
        self.invoke("plugin_start", &[], None)?;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), PluginError> {
        self.invoke("plugin_stop", &[], None)?;
        Ok(())
    }

    fn call(&mut self, tool: &str, input: &[u8]) -> Result<Vec<u8>, PluginError> {
        // The guest envelope carries the input as JSON when it parses as
        // JSON (the common case: tool arguments are JSON), and as a string
        // otherwise, so binary-ish input still reaches the guest intact as
        // text instead of being mangled by a lossy conversion.
        let input_value = if input.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_slice::<serde_json::Value>(input).unwrap_or_else(|_| {
                serde_json::Value::String(String::from_utf8_lossy(input).into_owned())
            })
        };
        let envelope = serde_json::json!({ "tool": tool, "input": input_value }).to_string();
        self.invoke("plugin_call", envelope.as_bytes(), Some(tool))
    }
}

fn instantiate_error(error: wasmtime::Error) -> PluginError {
    host_error("instantiate", error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_status_does_not_double_wrap_the_guest_message() {
        let formatted = status_error(
            "plugin_call",
            Some("model.list_models"),
            2,
            "capability `http:api.inferway.ai` was not granted".to_string(),
        );
        assert!(
            matches!(
                &formatted,
                PluginError::PermissionDenied { capability }
                    if capability == "http:api.inferway.ai"
            ),
            "unexpected error: {formatted:?}"
        );
        assert_eq!(
            formatted.to_string(),
            "capability `http:api.inferway.ai` was not granted"
        );

        let bare = status_error("plugin_call", None, 2, "kv".to_string());
        assert_eq!(bare.to_string(), "capability `kv` was not granted");
    }
}
