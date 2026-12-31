//! Native loader and driver for the updatable core (`core.wasm`).
//!
//! The core is compiled for `wasm32-wasip1` and speaks the ABI frozen in
//! `docs/CORE-ABI-fa.md`: it exports `core_abi_version`, `core_alloc`,
//! `core_reset`, `core_init` and `handle_http`, imports WASI preview 1, and
//! reaches the native host through the `raishop` module. This file supplies
//! those imports on top of a [`CoreHost`] and routes HTTP requests through
//! [`CoreEngine::handle`].
//!
//! The `raishop` buffer convention differs from the extism kernel's: the core
//! allocates the output buffer itself and passes `(out, out_cap)`; the host
//! writes the answer straight into core linear memory and returns the byte
//! count, or `-needed` when the buffer is too small, or `-status` with a
//! NUL-terminated message on failure.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use raishop_core::host::{CoreHost, HostResult};
use serde_json::Value;
use wasmtime::{
    Caller, Config, Engine, FuncType, Instance, Linker, Memory, Module, Store, TypedFunc, Val,
    ValType, WasmParams, WasmResults,
};
use wasmtime_wasi::WasiCtxBuilder;
use wasmtime_wasi::p1::WasiP1Ctx;

use crate::abi::{STATUS_ERROR, STATUS_INVALID_INPUT};
use crate::timer::Deadline;

/// Module name the core imports its host functions from.
const CORE_IMPORT_MODULE: &str = "raishop";

/// Default per-call fuel budget: generous enough for routing, bounded.
const DEFAULT_FUEL: u64 = 500_000_000;

/// Default per-call wall-clock timeout.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// An error raised while loading, initialising or driving `core.wasm`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreError {
    message: String,
}

impl CoreError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for CoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CoreError {}

/// One HTTP response produced by the core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreResponse {
    /// HTTP status code.
    pub status: u16,
    /// Route-specific response headers, in order.
    pub headers: Vec<(String, String)>,
    /// Response body bytes (already base64-decoded).
    pub body: Vec<u8>,
}

/// State stored inside the core's wasmtime [`Store`].
struct CoreState {
    host: Arc<dyn CoreHost>,
    wasi: WasiP1Ctx,
    memory: Option<Memory>,
}

/// Which host bridge one `raishop::host_*` import calls.
#[derive(Debug, Clone, Copy)]
enum CoreOp {
    Http,
    KvGet,
    KvSet,
    Fs,
    Secret,
    Clock,
    Ui,
    Plugin,
    Info,
    CoreControl,
}

impl CoreOp {
    fn invoke(self, host: &dyn CoreHost, request: &[u8]) -> HostResult<Vec<u8>> {
        match self {
            Self::Http => host.http(request),
            Self::KvGet => host.kv_get(request),
            Self::KvSet => host.kv_set(request),
            Self::Fs => host.fs(request),
            Self::Secret => host.secret(request),
            Self::Clock => host.clock(request),
            Self::Ui => host.ui(request),
            Self::Plugin => host.plugin(request),
            Self::Info => host.info(request),
            Self::CoreControl => host.core_control(request),
        }
    }
}

/// Runs the updatable core module inside wasmtime.
pub struct CoreEngine {
    store: Store<CoreState>,
    instance: Instance,
    memory: Memory,
    fuel: u64,
    timeout: Duration,
}

impl CoreEngine {
    /// Compile and instantiate `core.wasm` on top of `host`.
    ///
    /// The module's ABI version is checked against the version this host
    /// implements (`1`).
    pub fn new(bytes: &[u8], host: Arc<dyn CoreHost>) -> Result<Self, CoreError> {
        Self::with_limits(bytes, host, DEFAULT_FUEL, DEFAULT_TIMEOUT)
    }

    /// Like [`Self::new`], with an explicit per-call fuel budget and timeout.
    ///
    /// The boot probe uses a small timeout and fuel budget so a broken core
    /// fails fast instead of stalling startup.
    pub fn with_limits(
        bytes: &[u8],
        host: Arc<dyn CoreHost>,
        fuel: u64,
        timeout: Duration,
    ) -> Result<Self, CoreError> {
        let mut config = Config::new();
        config.consume_fuel(true);
        config.epoch_interruption(true);
        let engine = Engine::new(&config).map_err(|error| {
            CoreError::new(format!("unable to create the core engine: {error}"))
        })?;
        let module = Module::new(&engine, bytes)
            .map_err(|error| CoreError::new(format!("unable to compile core.wasm: {error}")))?;
        let wasi = WasiCtxBuilder::new().build_p1();
        let mut store = Store::new(
            &engine,
            CoreState {
                host,
                wasi,
                memory: None,
            },
        );
        store.set_fuel(fuel).map_err(|error| {
            CoreError::new(format!("unable to set the core fuel budget: {error}"))
        })?;
        store.set_epoch_deadline(NO_EPOCH_DEADLINE);
        let mut linker: Linker<CoreState> = Linker::new(&engine);
        linker.allow_shadowing(true);
        register_core_imports(&mut linker, &engine)?;
        wasmtime_wasi::p1::add_to_linker_sync(&mut linker, |state: &mut CoreState| &mut state.wasi)
            .map_err(|error| {
                CoreError::new(format!("unable to link WASI for the core: {error}"))
            })?;
        let instance = linker
            .instantiate(&mut store, &module)
            .map_err(|error| CoreError::new(format!("unable to instantiate core.wasm: {error}")))?;
        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or_else(|| CoreError::new("core.wasm does not export `memory`"))?;
        store.data_mut().memory = Some(memory);
        let mut core = Self {
            store,
            instance,
            memory,
            fuel,
            timeout,
        };
        let _deadline = core.begin_call()?;
        let version = core.call::<(), i32>("core_abi_version", ())?;
        if version != 1 {
            return Err(CoreError::new(format!(
                "core.wasm reports ABI version {version}, expected 1"
            )));
        }
        Ok(core)
    }

    /// Initialise the core with a JSON config (see `docs/CORE-ABI-fa.md`).
    pub fn init(&mut self, config: &[u8]) -> Result<(), CoreError> {
        let _deadline = self.begin_call()?;
        self.call::<(), ()>("core_reset", ())?;
        let (ptr, len) = self.write_input(config)?;
        let code = self.call::<(i32, i32), i32>("core_init", (ptr, len))?;
        if code == 0 {
            Ok(())
        } else {
            Err(CoreError::new(format!("core_init failed with code {code}")))
        }
    }

    /// Route one HTTP request through the core and decode its response.
    pub fn handle(
        &mut self,
        method: &str,
        path: &str,
        headers: &[(String, String)],
        body: &[u8],
    ) -> Result<CoreResponse, CoreError> {
        self.handle_with_timeout(method, path, headers, body, self.timeout)
    }

    /// Route one HTTP request through the core with a per-request timeout.
    ///
    /// The timeout used to construct the engine stays the default for later
    /// calls; this only overrides the deadline of this one call. Long-running
    /// routes (an agent turn with several model requests) use it so the
    /// engine's short default does not interrupt them between steps.
    pub fn handle_with_timeout(
        &mut self,
        method: &str,
        path: &str,
        headers: &[(String, String)],
        body: &[u8],
        timeout: Duration,
    ) -> Result<CoreResponse, CoreError> {
        let _deadline = self.begin_call_with_timeout(timeout)?;
        self.call::<(), ()>("core_reset", ())?;
        let (method_ptr, method_len) = self.write_input(method.as_bytes())?;
        let (path_ptr, path_len) = self.write_input(path.as_bytes())?;
        let headers_json = serde_json::to_vec(headers).map_err(|error| {
            CoreError::new(format!("unable to encode the request headers: {error}"))
        })?;
        let (headers_ptr, headers_len) = self.write_input(&headers_json)?;
        let (body_ptr, body_len) = self.write_input(body)?;
        let packed = self.call::<(i32, i32, i32, i32, i32, i32, i32, i32), i64>(
            "handle_http",
            (
                method_ptr,
                method_len,
                path_ptr,
                path_len,
                headers_ptr,
                headers_len,
                body_ptr,
                body_len,
            ),
        )?;
        if packed == 0 {
            return Err(CoreError::new("core did not produce a response"));
        }
        let bits = packed as u64;
        let ptr = (bits >> 32) as u32 as i32;
        let len = bits as u32 as i32;
        let raw = self.read_memory(ptr, len)?;
        decode_response(&raw)
    }

    /// Refill fuel and arm the epoch timer for one exported call.
    fn begin_call(&mut self) -> Result<Deadline, CoreError> {
        self.begin_call_with_timeout(self.timeout)
    }

    /// Refill fuel and arm the epoch timer for one exported call with an
    /// explicit wall-clock deadline.
    fn begin_call_with_timeout(&mut self, timeout: Duration) -> Result<Deadline, CoreError> {
        self.store.set_fuel(self.fuel).map_err(|error| {
            CoreError::new(format!("unable to reset the core fuel budget: {error}"))
        })?;
        self.store.set_epoch_deadline(1);
        Ok(Deadline::start(self.store.engine().clone(), timeout))
    }

    fn export<I, O>(&mut self, name: &'static str) -> Result<TypedFunc<I, O>, CoreError>
    where
        I: WasmParams,
        O: WasmResults,
    {
        let func = self
            .instance
            .get_func(&mut self.store, name)
            .ok_or_else(|| CoreError::new(format!("core.wasm does not export `{name}`")))?;
        func.typed::<I, O>(&self.store).map_err(|error| {
            CoreError::new(format!(
                "core export `{name}` has the wrong signature: {error}"
            ))
        })
    }

    fn call<I, O>(&mut self, name: &'static str, params: I) -> Result<O, CoreError>
    where
        I: WasmParams,
        O: WasmResults,
    {
        let func = self.export::<I, O>(name)?;
        match func.call(&mut self.store, params) {
            Ok(result) => Ok(result),
            Err(error)
                if matches!(
                    error.downcast_ref::<wasmtime::Trap>(),
                    Some(wasmtime::Trap::Interrupt)
                ) =>
            {
                Err(CoreError::new(format!("core export `{name}` timed out")))
            }
            Err(error) => Err(CoreError::new(format!(
                "core export `{name}` failed: {error:#}"
            ))),
        }
    }

    /// Allocate a core buffer and copy `bytes` into it.
    fn write_input(&mut self, bytes: &[u8]) -> Result<(i32, i32), CoreError> {
        if bytes.is_empty() {
            return Ok((0, 0));
        }
        let len =
            i32::try_from(bytes.len()).map_err(|_| CoreError::new("core input is too large"))?;
        let ptr = self.call::<(i32,), i32>("core_alloc", (len,))?;
        if ptr == 0 {
            return Err(CoreError::new("core_alloc failed"));
        }
        self.write_memory(ptr, bytes)?;
        Ok((ptr, len))
    }

    fn write_memory(&mut self, ptr: i32, bytes: &[u8]) -> Result<(), CoreError> {
        if bytes.is_empty() {
            return Ok(());
        }
        if ptr <= 0 {
            return Err(CoreError::new("core returned a null buffer pointer"));
        }
        let start = ptr as u32 as usize;
        let end = start
            .checked_add(bytes.len())
            .ok_or_else(|| CoreError::new("core buffer overflows memory"))?;
        let memory = self.memory;
        let data = memory.data_mut(&mut self.store);
        let slot = data
            .get_mut(start..end)
            .ok_or_else(|| CoreError::new("core buffer is outside memory"))?;
        slot.copy_from_slice(bytes);
        Ok(())
    }

    fn read_memory(&self, ptr: i32, len: i32) -> Result<Vec<u8>, CoreError> {
        let len =
            usize::try_from(len).map_err(|_| CoreError::new("core returned a negative length"))?;
        if len == 0 {
            return Ok(Vec::new());
        }
        if ptr <= 0 {
            return Err(CoreError::new(
                "core returned a null pointer with a non-zero length",
            ));
        }
        let start = ptr as u32 as usize;
        let end = start
            .checked_add(len)
            .ok_or_else(|| CoreError::new("core response overflows memory"))?;
        let data = self.memory.data(&self.store);
        data.get(start..end)
            .map(|bytes| bytes.to_vec())
            .ok_or_else(|| CoreError::new("core response is outside memory"))
    }
}

const NO_EPOCH_DEADLINE: u64 = u64::MAX / 2;

fn decode_response(raw: &[u8]) -> Result<CoreResponse, CoreError> {
    let value: Value = serde_json::from_slice(raw)
        .map_err(|error| CoreError::new(format!("core response is not valid JSON: {error}")))?;
    let status = value
        .get("status")
        .and_then(Value::as_u64)
        .and_then(|status| u16::try_from(status).ok())
        .ok_or_else(|| CoreError::new("core response is missing a valid `status`"))?;
    let headers = match value.get("headers") {
        Some(Value::Array(items)) => {
            let mut headers = Vec::with_capacity(items.len());
            for item in items {
                let Some(pair) = item.as_array() else {
                    return Err(CoreError::new("core response header is not a pair"));
                };
                let (Some(name), Some(header_value)) = (
                    pair.first().and_then(Value::as_str),
                    pair.get(1).and_then(Value::as_str),
                ) else {
                    return Err(CoreError::new("core response header is not a string pair"));
                };
                headers.push((name.to_string(), header_value.to_string()));
            }
            headers
        }
        Some(_) => {
            return Err(CoreError::new("core response `headers` is not an array"));
        }
        None => Vec::new(),
    };
    let body_b64 = value
        .get("body_b64")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let body = STANDARD.decode(body_b64).map_err(|error| {
        CoreError::new(format!("core response body is not valid base64: {error}"))
    })?;
    Ok(CoreResponse {
        status,
        headers,
        body,
    })
}

fn arg_i32(args: &[Val], index: usize) -> i32 {
    args.get(index).and_then(Val::i32).unwrap_or(0)
}

fn register_core_imports(linker: &mut Linker<CoreState>, engine: &Engine) -> Result<(), CoreError> {
    let log_ty = FuncType::new(
        engine,
        [ValType::I32, ValType::I32, ValType::I32],
        [ValType::I32],
    );
    linker
        .func_new(
            CORE_IMPORT_MODULE,
            "host_log",
            log_ty,
            |mut caller, args, results| {
                results[0] = Val::I32(host_log_import(&mut caller, args));
                Ok(())
            },
        )
        .map_err(|error| CoreError::new(format!("unable to define `host_log`: {error}")))?;
    let calls = [
        ("host_http", CoreOp::Http),
        ("host_kv_get", CoreOp::KvGet),
        ("host_kv_set", CoreOp::KvSet),
        ("host_fs", CoreOp::Fs),
        ("host_secret", CoreOp::Secret),
        ("host_clock", CoreOp::Clock),
        ("host_ui", CoreOp::Ui),
        ("host_plugin", CoreOp::Plugin),
        ("host_info", CoreOp::Info),
        ("host_core", CoreOp::CoreControl),
    ];
    for (name, op) in calls {
        let ty = FuncType::new(
            engine,
            [ValType::I32, ValType::I32, ValType::I32, ValType::I32],
            [ValType::I64],
        );
        linker
            .func_new(
                CORE_IMPORT_MODULE,
                name,
                ty,
                move |mut caller, args, results| {
                    results[0] = Val::I64(core_call_import(&mut caller, args, op));
                    Ok(())
                },
            )
            .map_err(|error| CoreError::new(format!("unable to define `{name}`: {error}")))?;
    }
    Ok(())
}

fn host_log_import(caller: &mut Caller<'_, CoreState>, args: &[Val]) -> i32 {
    let level = arg_i32(args, 0);
    let ptr = arg_i32(args, 1);
    let len = arg_i32(args, 2);
    let Some(memory) = caller.data().memory else {
        return STATUS_ERROR;
    };
    let bytes = match read_core_bytes(caller, memory, ptr, len) {
        Ok(bytes) => bytes,
        Err(_) => return STATUS_INVALID_INPUT,
    };
    let message = String::from_utf8_lossy(&bytes);
    let host = caller.data().host.clone();
    host.log(level, &message);
    0
}

fn core_call_import(caller: &mut Caller<'_, CoreState>, args: &[Val], op: CoreOp) -> i64 {
    let req_ptr = arg_i32(args, 0);
    let req_len = arg_i32(args, 1);
    let out_ptr = arg_i32(args, 2);
    let out_cap = arg_i32(args, 3);
    let Some(memory) = caller.data().memory else {
        return -1;
    };
    let request = match read_core_bytes(caller, memory, req_ptr, req_len) {
        Ok(request) => request,
        Err(message) => {
            write_core_error(caller, memory, out_ptr, out_cap, &message);
            return -(STATUS_INVALID_INPUT as i64);
        }
    };
    let host = caller.data().host.clone();
    match op.invoke(host.as_ref(), &request) {
        Ok(payload) => deliver_result(caller, memory, out_ptr, out_cap, &payload),
        Err(error) => {
            let status = error.status_code();
            write_core_error(caller, memory, out_ptr, out_cap, error.message());
            -(status as i64)
        }
    }
}

/// Read a core `(ptr, len)` input buffer.
fn read_core_bytes(
    caller: &Caller<'_, CoreState>,
    memory: Memory,
    ptr: i32,
    len: i32,
) -> Result<Vec<u8>, String> {
    let len = usize::try_from(len).map_err(|_| "negative guest length".to_string())?;
    if len == 0 {
        return Ok(Vec::new());
    }
    if ptr <= 0 {
        return Err("null guest pointer with a non-zero length".to_string());
    }
    let start = ptr as u32 as usize;
    let end = start
        .checked_add(len)
        .ok_or_else(|| "guest buffer overflows memory".to_string())?;
    let data = memory.data(caller);
    data.get(start..end)
        .map(|bytes| bytes.to_vec())
        .ok_or_else(|| "guest buffer is outside memory".to_string())
}

/// Write to core linear memory, bounds-checked.
fn write_core_bytes(
    caller: &mut Caller<'_, CoreState>,
    memory: Memory,
    ptr: i32,
    bytes: &[u8],
) -> Result<(), String> {
    if bytes.is_empty() {
        return Ok(());
    }
    if ptr <= 0 {
        return Err("null guest pointer with a non-zero length".to_string());
    }
    let start = ptr as u32 as usize;
    let end = start
        .checked_add(bytes.len())
        .ok_or_else(|| "guest buffer overflows memory".to_string())?;
    let data = memory.data_mut(caller);
    let slot = data
        .get_mut(start..end)
        .ok_or_else(|| "guest buffer is outside memory".to_string())?;
    slot.copy_from_slice(bytes);
    Ok(())
}

/// Deliver a successful host result using the core buffer convention.
fn deliver_result(
    caller: &mut Caller<'_, CoreState>,
    memory: Memory,
    out_ptr: i32,
    out_cap: i32,
    payload: &[u8],
) -> i64 {
    let capacity = usize::try_from(out_cap).unwrap_or(0);
    if payload.len() > capacity {
        return -(payload.len() as i64);
    }
    if payload.is_empty() {
        return 0;
    }
    match write_core_bytes(caller, memory, out_ptr, payload) {
        Ok(()) => payload.len() as i64,
        Err(_) => -(STATUS_ERROR as i64),
    }
}

/// Write a NUL-terminated error message into the core's output buffer.
fn write_core_error(
    caller: &mut Caller<'_, CoreState>,
    memory: Memory,
    out_ptr: i32,
    out_cap: i32,
    message: &str,
) {
    let capacity = usize::try_from(out_cap).unwrap_or(0);
    if capacity == 0 {
        return;
    }
    let bytes = message.as_bytes();
    let take = bytes.len().min(capacity - 1);
    let mut buffer = Vec::with_capacity(take + 1);
    buffer.extend_from_slice(&bytes[..take]);
    buffer.push(0);
    let _ = write_core_bytes(caller, memory, out_ptr, &buffer);
}
