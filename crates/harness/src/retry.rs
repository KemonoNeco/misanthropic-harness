//! Asks a model again when a reply breaks off or the service is busy.

use crate::local;
use crate::model::{Heard, Model, ModelError, Reply, Request};
use crate::record::Open;
use crate::store::Saver;
use crate::used::Way;
use futures::future::BoxFuture;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A service that wants more time than this is not waited for: the user should hear of it instead.
const LONGEST: Duration = Duration::from_secs(300);

/// When to ask again. Only what may pass is tried again, such as a lost connection, not a wrong key.
#[derive(Clone, Debug, PartialEq)]
pub struct Retries {
    /// How long to wait before each new try, unless the service says how long. There are as many as this without any text
    /// in between.
    pub waits: Vec<Duration>,
    /// New tries in one turn, also if each brought some text before it broke off.
    pub in_turn: u32,
}

impl Default for Retries {
    fn default() -> Retries {
        Retries { waits: [2, 4, 8, 16, 30].map(Duration::from_secs).into(), in_turn: 10 }
    }
}

impl Retries {
    pub fn none() -> Retries {
        Retries { waits: vec![], in_turn: 0 }
    }
}

/// What was tried so far in a turn.
#[derive(Default)]
pub(crate) struct Tries {
    in_turn: u32,
    /// In a row, without any text.
    empty: usize,
}

impl Tries {
    /// How long to wait before asking again. Nothing if that is of no use.
    fn wait(&mut self, plan: &Retries, e: &ModelError, some_text: bool) -> Option<Duration> {
        if some_text {
            self.empty = 0;
        }
        if !e.may_pass() || self.in_turn >= plan.in_turn {
            return None;
        }
        let wait = e.retry_after.unwrap_or(*plan.waits.get(self.empty)?);
        self.in_turn += 1;
        self.empty += 1;
        (wait <= LONGEST).then_some(wait)
    }
}

/// One try, also one that is dropped.
pub(crate) struct Try<'a> {
    pub result: &'a Result<Reply, ModelError>,
    pub took: Duration,
    /// How many bytes of the reply arrived.
    pub heard: usize,
    /// How long the wait is until the next one, if there is one.
    pub wait: Option<Duration>,
}

/// Told of each try.
pub(crate) type Each<'a> = dyn FnMut(Try<'_>) + Send + 'a;

/// Asks until there is a whole reply, or trying again is of no use. Dropping this ends it at once. All requests of a session
/// come through here, and each first waits until what comes of it could be saved. The switch for [local models only](local) holds here.
pub(crate) async fn ask(
    saver: Option<&Saver>,
    model: &dyn Model,
    r: Request<'_>,
    plan: &Retries,
    tries: &mut Tries,
    heard: &mut Heard<'_>,
    each: &mut Each<'_>,
) -> Result<Reply, ModelError> {
    loop {
        if let Some(s) = saver {
            s.ready().await?;
        }
        let (start, bytes) = (Instant::now(), AtomicUsize::new(0));
        let mut hear = |t: &str| {
            bytes.fetch_add(t.len(), Ordering::Relaxed);
            heard(t);
        };
        let mut tell = |result: &Result<Reply, ModelError>, wait| {
            each(Try { result, took: start.elapsed(), heard: bytes.load(Ordering::Relaxed), wait });
        };
        let way = Way::default();
        let mut open = Open(Some(|r: &Result<Reply, ModelError>| match r {
            Err(e) if way.still_waits() => tell(&Err(ModelError { unread: true, ..e.clone() }), None),
            r => tell(r, None),
        }));
        let result = way.follows(local::ask(model, r, &mut hear)).await.map(|reply| reply.given_by(model));
        // From here on it is told below.
        open.0 = None;
        drop(open);
        let wait = result.as_ref().err().and_then(|e| tries.wait(plan, e, bytes.load(Ordering::Relaxed) > 0));
        tell(&result, wait);
        match wait {
            Some(wait) => tokio::time::sleep(wait).await,
            None => {
                tries.empty = 0;
                return result;
            }
        }
    }
}

/// A model that is asked again by itself. For use outside an agent, which does this on its own. The listener may hear
/// the start of a reply more than once.
pub struct Patient {
    model: Arc<dyn Model>,
    plan: Retries,
}

impl Patient {
    pub fn new(model: Arc<dyn Model>, plan: Retries) -> Patient {
        Patient { model, plan }
    }
}

impl Model for Patient {
    fn name(&self) -> &str {
        self.model.name()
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
            let mut tries = Tries::default();
            ask(None, self.model.as_ref(), r, &self.plan, &mut tries, &mut |t: &str| heard(t), &mut |_| {}).await
        })
    }
}
