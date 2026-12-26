//! Work of models beside the session. It has threads and a runtime of its own, so that not even a model that blocks its
//! thread can slow the agent down.

use futures::future::FutureExt;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::runtime::{Builder, Handle, Runtime};

/// One for the whole program and never dropped: connections of a model that a session also uses live in the runtime that
/// opened them, and would break for the session if that went away.
fn runtime() -> Option<&'static Handle> {
    static RUNTIME: OnceLock<Option<Runtime>> = OnceLock::new();
    let make = || Builder::new_multi_thread().worker_threads(1).thread_name("outcomes").enable_all().build().ok();
    RUNTIME.get_or_init(make).as_ref().map(Runtime::handle)
}

/// Waits here for the work, or says why there is nothing. Not for a thread on which other tasks run.
pub(crate) fn within<T>(limit: Duration, work: impl Future<Output = T>) -> Result<T, String> {
    let runtime = runtime().ok_or("there is no thread for it")?;
    let timed = async { tokio::time::timeout(limit, AssertUnwindSafe(work).catch_unwind()).await };
    match runtime.block_on(timed) {
        Ok(Ok(done)) => Ok(done),
        Ok(Err(_)) => Err("it stopped unexpectedly".into()),
        Err(_) => Err(format!("it took longer than {} seconds", limit.as_secs_f32())),
    }
}

/// Does this on a thread of its own, and doesn't wait for it.
pub(crate) fn beside(work: impl FnOnce() + Send + 'static) -> bool {
    runtime().map(|r| drop(r.spawn_blocking(work))).is_some()
}
