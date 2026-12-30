//! Per-call timeout based on wasmtime epoch interruption.
//!
//! With `Config::epoch_interruption(true)` a store traps with
//! [`wasmtime::Trap::Interrupt`] as soon as the engine's epoch counter passes
//! the store's deadline. The store's deadline is armed to one tick before the
//! guest starts, and a helper thread increments the epoch when the timeout
//! expires. Dropping the deadline cancels (and joins) the thread so a late
//! timer can never interrupt a later call.

use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use wasmtime::Engine;

/// A running timeout thread; cancel it by dropping this value.
pub(crate) struct Deadline {
    cancel: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Deadline {
    /// Start a timer that bumps `engine`'s epoch after `timeout`.
    ///
    /// The caller must arm the store with `set_epoch_deadline(1)` before
    /// calling this, otherwise the epoch bump has no effect on the store.
    pub(crate) fn start(engine: Engine, timeout: Duration) -> Self {
        let (cancel, receiver) = mpsc::channel::<()>();
        let thread = thread::Builder::new()
            .name("wasm-engine-deadline".to_string())
            .spawn(move || {
                if matches!(
                    receiver.recv_timeout(timeout),
                    Err(RecvTimeoutError::Timeout)
                ) {
                    engine.increment_epoch();
                }
            })
            .ok();
        Self {
            cancel: Some(cancel),
            thread,
        }
    }
}

impl Drop for Deadline {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
