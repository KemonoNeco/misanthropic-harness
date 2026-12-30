//! The line in which all conversations wait for the model.

use futures::future::BoxFuture;
use misan_harness::model::{Heard, Model, ModelError, Reply, Request};
use misan_plugin_gpu_pause::Pause;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

/// How long a model may take to load.
const LOADING: Duration = Duration::from_secs(10 * 60);

/// Keeps the number of requests at the same time in bounds. A conversation that waits for the owner holds none of them up.
pub(super) struct Shared {
    pub model: Arc<dyn Model>,
    pub free: Arc<Semaphore>,
    pub pause: Pause,
}

impl Model for Shared {
    fn name(&self) -> &str {
        self.model.name()
    }
    fn behind(&self) -> String {
        self.model.behind()
    }
    fn window(&self) -> Option<u64> {
        self.model.window()
    }
    fn is_local(&self) -> bool {
        self.model.is_local()
    }
    fn address(&self) -> Option<String> {
        self.model.address()
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(async move {
            // The first error since the last pause. Time in line or at work does not count.
            let (mut failing, mut paused) = (None::<Instant>, false);
            loop {
                if self.pause.wait().await {
                    (failing, paused) = (None, true);
                }
                let one = self.free.acquire().await;
                let mut some_text = false;
                let done = self.model.reply(Request { ..r }, &mut |t: &str| {
                    some_text |= !t.is_empty();
                    heard(t);
                }).await;
                drop(one);
                let Err(e) = &done else { return done };
                // A server that just started says so. That takes longer than the harness goes on trying.
                let loads = e.message.contains("Loading model");
                // It was stopped for the pause, or is about to be started after it.
                let is_gone = e.may_pass() && (paused || self.pause.is_on());
                // With text, the harness has to know that it is void. It asks again by itself.
                if some_text || !(loads || is_gone) || failing.get_or_insert_with(Instant::now).elapsed() >= LOADING {
                    return done;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        })
    }
}
