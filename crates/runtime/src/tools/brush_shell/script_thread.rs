//! Threads for the embedded shell.
//!
//! Its builtins read and write pipes synchronously, so a script and each of its
//! subshells need a thread of their own: one that waits for another must not keep
//! it from running. Tokio's blocking pool is shared with the rest of the program
//! and bounded, so a script could fill it.

use brush_core::limits::note_stack_size;
use std::{future::Future, sync::LazyLock};
use tokio::{runtime::Runtime, sync::oneshot};

/// Recursion fails with an error before it uses this up. Only touched pages cost memory.
const SCRIPT_STACK: usize = if SMALL_ADDRESS_SPACE { 16 } else { 64 } * 1024 * 1024;
/// A script may have many subshells alive, so each reserves less.
const SUBSHELL_STACK: usize = if SMALL_ADDRESS_SPACE { 6 } else { 16 } * 1024 * 1024;
const SMALL_ADDRESS_SPACE: bool = cfg!(target_pointer_width = "32");

/// Drives I/O, timers and child processes for every script. Nothing that blocks runs
/// on it, and it outlives background jobs a finished script leaves behind.
static RUNTIME: LazyLock<std::io::Result<Runtime>> = LazyLock::new(|| {
    if let Some(memory) = crate::services::resource_monitor::sample_memory() {
        brush_core::limits::set_device_memory(memory.total_bytes);
    }
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("dcl-brush-io")
        .enable_all()
        .build()
});

/// Runs a script on a new thread. The receiver fails if the thread cannot start or panics.
pub(super) fn run<F>(script: F) -> oneshot::Receiver<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    spawn(script, SCRIPT_STACK)
}

/// Runs a subshell on a new thread, as [`run`] does a script.
pub(super) fn run_subshell<F>(subshell: F) -> oneshot::Receiver<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    spawn(subshell, SUBSHELL_STACK)
}

fn spawn<F>(future: F, stack: usize) -> oneshot::Receiver<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let (done, receiver) = oneshot::channel();
    let Ok(runtime) = RUNTIME.as_ref() else {
        return receiver;
    };
    let thread = std::thread::Builder::new()
        .name("dcl-brush".into())
        .stack_size(stack)
        .spawn(move || {
            note_stack_size(stack);
            let _ = done.send(runtime.block_on(future));
        });
    if let Err(error) = thread {
        tracing::warn!("cannot start a shell thread: {error}");
    }
    receiver
}

/// Runs a future that never blocks alongside the scripts.
pub(super) fn watch(future: impl Future<Output = ()> + Send + 'static) {
    if let Ok(runtime) = RUNTIME.as_ref() {
        runtime.spawn(future);
    }
}
