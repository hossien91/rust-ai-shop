//! Typed handles to the exports of the vendored extism kernel.
//!
//! The kernel keeps its own linear memory: inputs, outputs and error
//! messages live there, and the guest reads them through `load_u8`/`store_u8`
//! style imports rather than through its own memory. The host therefore
//! allocates, fills and reads kernel memory directly, exactly like extism's
//! `CurrentPlugin` does.

use wasmtime::{Extern, Linker, Memory, Module, Store, TypedFunc};

use crate::abi::KERNEL_NAMESPACE;

/// The kernel functions this host calls, resolved once after linking.
#[derive(Clone)]
pub(crate) struct Kernel {
    /// The kernel's linear memory.
    pub(crate) memory: Memory,
    /// Allocate `len` bytes in kernel memory, returning their offset.
    pub(crate) alloc: TypedFunc<i64, i64>,
    /// Length of the allocation starting at an offset.
    pub(crate) length: TypedFunc<i64, i64>,
    /// Publish the input buffer: `(offset, length)`.
    pub(crate) input_set: TypedFunc<(i64, i64), ()>,
    /// Offset of the output buffer the guest published.
    pub(crate) output_offset: TypedFunc<(), i64>,
    /// Length of the output buffer the guest published.
    pub(crate) output_length: TypedFunc<(), i64>,
    /// Clear input, output and error state.
    pub(crate) reset: TypedFunc<(), ()>,
    /// Point the error slot at `offset` (0 clears it).
    pub(crate) error_set: TypedFunc<i64, ()>,
    /// Offset of the current error message (0 when unset).
    pub(crate) error_get: TypedFunc<(), i64>,
}

impl Kernel {
    /// Instantiate `kernel_module` into `store` under `extism:host/env`.
    pub(crate) fn link<T: 'static>(
        linker: &mut Linker<T>,
        store: &mut Store<T>,
        kernel_module: &Module,
    ) -> wasmtime::Result<Self> {
        linker.module(&mut *store, KERNEL_NAMESPACE, kernel_module)?;
        let memory = linker
            .get(&mut *store, KERNEL_NAMESPACE, "memory")?
            .into_memory()
            .ok_or_else(|| wasmtime::Error::msg("extism kernel does not export `memory`"))?;
        Ok(Self {
            memory,
            alloc: func(linker, &mut *store, "alloc")?.typed::<i64, i64>(&*store)?,
            length: func(linker, &mut *store, "length")?.typed::<i64, i64>(&*store)?,
            input_set: func(linker, &mut *store, "input_set")?.typed::<(i64, i64), ()>(&*store)?,
            output_offset: func(linker, &mut *store, "output_offset")?.typed::<(), i64>(&*store)?,
            output_length: func(linker, &mut *store, "output_length")?.typed::<(), i64>(&*store)?,
            reset: func(linker, &mut *store, "reset")?.typed::<(), ()>(&*store)?,
            error_set: func(linker, &mut *store, "error_set")?.typed::<i64, ()>(&*store)?,
            error_get: func(linker, &mut *store, "error_get")?.typed::<(), i64>(&*store)?,
        })
    }
}

fn func<T: 'static>(
    linker: &Linker<T>,
    store: &mut Store<T>,
    name: &str,
) -> wasmtime::Result<wasmtime::Func> {
    let value: Extern = linker.get(&mut *store, KERNEL_NAMESPACE, name)?;
    value.into_func().ok_or_else(|| {
        wasmtime::Error::msg(format!("extism kernel export `{name}` is not a function"))
    })
}
