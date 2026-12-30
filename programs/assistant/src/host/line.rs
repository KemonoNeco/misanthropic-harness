//! The line in which all conversations wait for the model.

use futures::future::BoxFuture;
use misan_harness::model::ollama::Line;
use misan_harness::model::{Asker, Heard, Model, ModelError, Reply, Request};
use misan_plugin_gpu_pause::Pause;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long a model may take to load.
const LOADING: Duration = Duration::from_secs(10 * 60);

/// Keeps the number of requests at the same time in bounds. A conversation that waits for the owner holds none of them up.
pub(super) struct Shared {
    pub model: Arc<dyn Model>,
    pub line: Arc<Line>,
    /// How many may be asked at the same time.
    pub most: usize,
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
                // Whoever waits for an answer goes before what is done in the background.
                let one = self.line.wait(self.most, Asker::now().is_some_and(|a| a.urgent)).await;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::sync::Semaphore;

    /// Answers once it may, and notes in which order it was asked.
    struct Gated(Semaphore, Mutex<Vec<String>>);

    impl Model for Gated {
        fn name(&self) -> &str {
            "gated"
        }
        fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            self.1.lock().unwrap().push(r.system.into());
            Box::pin(async {
                self.0.acquire().await.unwrap().forget();
                Ok(Reply::default())
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn whoever_waits_goes_before_what_is_done_in_the_background() {
        let gated = Arc::new(Gated(Semaphore::new(0), Mutex::default()));
        let shared = Arc::new(Shared { model: gated.clone(), line: Arc::default(), most: 2, pause: Pause::default() });
        let mut all = vec![];
        for (name, urgent) in [("a", false), ("b", false), ("c", false), ("waits", true)] {
            let s = shared.clone();
            let ask = async move { s.reply(Request { system: name, tools: &[], messages: &[], max_output: None }, &mut |_| {}).await.unwrap() };
            all.push(tokio::spawn(Asker { urgent, ..Asker::default() }.asks(ask)));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(*gated.1.lock().unwrap(), ["a", "b"]);
        gated.0.add_permits(1);
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(*gated.1.lock().unwrap(), ["a", "b", "waits"]);
        gated.0.add_permits(3);
        for one in all {
            one.await.unwrap();
        }
    }
}
