//! Lets the next model take over when the service of one fails or its credit runs out, in an order that the user set.
//!
//! ```no_run
//! # use misan_plugin_failover::{Next, Order}; use misan_harness::{model::Model, session::Config}; use std::sync::Arc;
//! # fn f(mut config: Config, here: Arc<dyn Model>, cloud: Arc<dyn Model>, may_see: fn(&str) -> bool) -> Result<(), String> {
//! // In the order in which the user named them. A model on this computer has no service.
//! let all = vec![Next { model: here, service: None }, Next { model: cloud, service: Some("example.com".into()) }];
//! let order = Order::new(all, may_see)?;
//! // As the model of a session, and as the plugin that tells the user of each switch.
//! config.model = Arc::new(order.clone());
//! config.plugins.push(Arc::new(order));
//! # Ok(()) }
//! ```
//!
//! **One request goes to one model.** If its service fails, the request ends with an error that says at once to ask again, and
//! the next model gets it then. So whoever asks counts each request under the model that had it, as a session does. Outside of
//! a session, use [`Patient`](misan_harness::retry::Patient).
//!
//! **Nobody gets it who may not.** A model behind the first is left out if its service isn't cleared for what was read, or if
//! the switch for local models only is against it. Both are looked at again before each switch, also back to the first one.
//! What goes around each model, such as the clearance and the budget, belongs inside the order, so it still has the last word.
//!
//! **A refusal is no failure.** What the service rejects, or the budget, the clearance or the switch holds back, goes to nobody
//! else: at the first model, whoever asked is told. At one that took over, the work waits for those before it.
//!
//! If none is left, the error is one that may pass, so the work waits and nothing is lost. Which service failed is only kept in
//! memory.

use futures::future::BoxFuture;
use misan_harness::local::LocalOnly;
use misan_harness::model::{ErrorKind, Heard, Model, ModelError, Reply, Request};
use misan_harness::plugin::{Events, Plugin, Registry};
use serde_json::json;
use std::cell::Cell;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::task;
use tokio::time::Instant;

/// How long a service that failed is left alone while there is another. It doubles each time that it fails again, up to the
/// longest.
const REST: Duration = Duration::from_secs(300);
const LONGEST_REST: Duration = Duration::from_secs(3_600);
/// A service that only wants this much time gets it, since going elsewhere costs more: the other one has nothing in its cache.
const SHORT: Duration = Duration::from_secs(60);
/// So often in a row a service may be too busy before that counts as a failure.
const BUSY: u32 = 3;
/// A wait that a session keeps. A longer one would end its turn at once.
const WAITED_FOR: Duration = Duration::from_secs(300);
/// No service rests longer, whatever it asks for.
const DAY: Duration = Duration::from_secs(24 * 3_600);
/// The most bytes of one error in a text about several.
const ERROR: usize = 400;

/// A model of an order.
#[derive(Clone)]
pub struct Next {
    /// With all that goes around it, such as what it costs and what its service is cleared for.
    pub model: Arc<dyn Model>,
    /// The name that its service was cleared under. Nothing for a model on this computer.
    pub service: Option<String>,
}

/// The models of the user, for one session. It is itself a model, and also the plugin that tells the user of each switch.
/// Copies share what they know of the services.
#[derive(Clone)]
pub struct Order(Arc<Inner>);

type May = dyn Fn(&str) -> bool + Send + Sync;

struct Inner {
    /// Different for each order.
    id: u64,
    all: Vec<Next>,
    may: Arc<May>,
    state: Mutex<State>,
    events: Mutex<Option<Events>>,
}

struct State {
    health: Vec<Health>,
    /// The one that gets the requests now.
    active: usize,
    /// The one that had the last request.
    last: usize,
}

#[derive(Clone, Default)]
struct Health {
    rest: Option<Rest>,
    /// In a row.
    fails: u32,
    busy: u32,
}

#[derive(Clone)]
struct Rest {
    why: Why,
    since: Instant,
    until: Instant,
    /// What it said.
    error: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Why {
    /// It may be back at any time, so it is asked sooner if there is no other.
    Failed,
    /// It would only say the same again, such as one without credit.
    Lasting,
    /// It asked for the time.
    Asked,
    /// Something around it refused the request, such as the budget. Then none behind it gets the request either, who may cost
    /// more.
    Refused,
}

/// Why a model may not be asked now, apart from how its service is.
type Against = Option<String>;

struct Pick {
    at: usize,
    /// It did not fail lately, so there is no need to wait.
    fresh: bool,
}

impl State {
    fn rest(&self, i: usize, now: Instant) -> Option<&Rest> {
        self.health[i].rest.as_ref().filter(|r| r.until > now)
    }

    /// The first is what the user chose. As long as it did not fail, it is asked without a look at who may be. If it may not
    /// be, what goes around it says so, and the user hears it.
    fn is_as_chosen(&self) -> bool {
        self.active == 0 && self.health[0].rest.is_none()
    }

    fn pick(&self, against: &[Against], now: Instant) -> Option<Pick> {
        if self.is_as_chosen() {
            return Some(Pick { at: 0, fresh: true });
        }
        let refused = |i: &usize| self.rest(*i, now).is_some_and(|r| r.why == Why::Refused);
        let within = || (0..self.health.len()).take_while(|i| !refused(i)).filter(|i| against[*i].is_none());
        if let Some(at) = within().find(|i| self.rest(*i, now).is_none()) {
            return Some(Pick { at, fresh: true });
        }
        // Else each gets its turn, beginning with the one that failed longest ago.
        let failed = within().filter_map(|i| self.rest(i, now).filter(|r| r.why == Why::Failed).map(|r| (r.since, i)));
        failed.min().map(|(_, at)| Pick { at, fresh: false })
    }
}

thread_local! {
    /// Which model of which order had the request that ended last on this thread, and in which task.
    static HAD: Cell<Option<(u64, Option<task::Id>, usize)>> = const { Cell::new(None) };
}

/// A request on its way. Once it ends, also if it is dropped, those who ask for the name get that of the model that had it.
/// Several agents can share an order, so each has to be told its own: they look right after the end, before anything else can
/// run on the thread.
struct Had<'a>(&'a Inner, usize);

impl Drop for Had<'_> {
    fn drop(&mut self) {
        self.0.state().last = self.1;
        HAD.set(Some((self.0.id, task::try_id(), self.1)));
    }
}

/// The start of a text by a service. It ends behind a whole word, since half of a key is not recognised as one and so not hidden.
fn cut(text: &str) -> String {
    if text.len() <= ERROR {
        return text.into();
    }
    let start = &text[..text.floor_char_boundary(ERROR)];
    format!("{} [...]", start.rfind(char::is_whitespace).map_or("", |i| &start[..i]))
}

/// Whether something around the model held the request back. Those say this, and what a service says stands behind its status.
fn is_refusal(e: &ModelError) -> bool {
    e.kind == ErrorKind::NotAllowed || (e.kind == ErrorKind::Rejected && e.message.starts_with("Nothing was sent"))
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The model that had the last request, of this task if that is known. The first at the beginning.
    fn last(&self) -> &Next {
        let own = HAD.get().filter(|(id, task, _)| *id == self.id && *task == task::try_id()).map(|(.., i)| i);
        &self.all[own.unwrap_or_else(|| self.state().last)]
    }

    /// The model that would get a request now, as far as that can be told without the lists of what is cleared, which takes time.
    fn now(&self) -> &Next {
        let local = LocalOnly::now();
        let against: Vec<Against> = self.all.iter().map(|n| local.as_ref()?.may_ask(n.model.as_ref()).err()).collect();
        let at = self.state().pick(&against, Instant::now()).map(|p| p.at);
        // If all of them rest, it is still one of those that may be asked.
        &self.all[at.or_else(|| against.iter().position(Option::is_none)).unwrap_or(0)]
    }

    fn name(&self, i: usize) -> String {
        let Next { model, service } = &self.all[i];
        match service {
            Some(s) if *s != model.behind() => format!("{} at {s}", model.behind()),
            Some(_) => model.behind(),
            None => format!("{} on this computer", model.behind()),
        }
    }

    /// What speaks against each of them now. Without a clear yes, a service is not cleared.
    async fn against(&self) -> Vec<Against> {
        let services: Vec<_> = self.all.iter().map(|n| n.service.clone()).collect();
        let (may, count) = (self.may.clone(), services.len());
        // It may ask a database, which no async work can wait for.
        let asks = move || services.iter().map(|s| s.as_ref().is_none_or(|s| may(s))).collect::<Vec<_>>();
        // If it panics, nothing is known of any.
        let known = task::spawn_blocking(asks).await;
        let cleared = known.unwrap_or_else(|_| (0..count).map(|i| self.all[i].service.is_none()).collect());
        let local = LocalOnly::now();
        let one = |(n, cleared): (&Next, bool)| match local.as_ref().map(|l| l.may_ask(n.model.as_ref())) {
            Some(Err(_)) => Some("only local models may be used".into()),
            _ if !cleared => Some("its service is not cleared for what this conversation read, or that can't be told".into()),
            _ => None,
        };
        self.all.iter().zip(cleared).map(one).collect()
    }

    /// Chooses who gets a request, and says so if that is another one than before. Else says why it is nobody.
    async fn choose(&self) -> Result<usize, ModelError> {
        // Mostly all is well, and then nothing has to be looked up.
        if self.state().is_as_chosen() {
            return Ok(0);
        }
        let against = self.against().await;
        let (at, before, why) = {
            let (mut state, now) = (self.state(), Instant::now());
            let Some(Pick { at, .. }) = state.pick(&against, now) else { return Err(self.none_left(&state, &against, now)) };
            let before = std::mem::replace(&mut state.active, at);
            let mut why = vec![];
            match state.rest(before, now) {
                Some(rest) => why.push(format!("{}: {}", self.name(before), rest.error)),
                None if at < before => why.push(format!("{} gets another try, as the first of the order that may be asked", self.name(at))),
                None => {}
            }
            // Those that would have had their turn, but may not be asked.
            let skipped = |(i, a): (usize, &Against)| Some(format!("{} is left out, since {}", self.name(i), a.as_ref()?));
            why.extend(against.iter().enumerate().take(at.max(before + 1)).filter_map(skipped));
            (at, before, why.join(". "))
        };
        if at != before {
            let text = format!("Requests now go to {}, not to {}. {why}.", self.name(at), self.name(before));
            let to = self.events.lock().unwrap_or_else(PoisonError::into_inner).clone();
            if let Some(to) = to {
                to.tell(&text, json!({"from": self.name(before), "to": self.name(at), "why": why}));
            }
        }
        Ok(at)
    }

    /// What is wrong with each of them.
    fn reasons(&self, state: &State, against: &[Against], now: Instant) -> String {
        let one = |i: usize| {
            let why = against[i].clone().or_else(|| state.rest(i, now).map(|r| r.error.clone()));
            format!("{}: {}", self.name(i), why.unwrap_or_else(|| "it may cost more than the one before it".into()))
        };
        (0..self.all.len()).map(one).collect::<Vec<_>>().join("; ")
    }

    fn none_left(&self, state: &State, against: &[Against], now: Instant) -> ModelError {
        // If one of them said when to come back, that is worth more than a guess.
        let rests = (0..self.all.len()).filter(|i| against[*i].is_none()).filter_map(|i| state.rest(i, now));
        let asked = rests.filter(|r| r.why == Why::Asked);
        let wait = asked.map(|r| r.until - now).min().filter(|w| *w <= WAITED_FOR);
        let text = format!("Nothing was sent, since no model of the order can be asked now. {}.", self.reasons(state, against, now));
        ModelError { retry_after: wait, unread: true, ..ModelError::new(ErrorKind::Service, text) }
    }

    /// Notes what came of a request, and turns an error into one that says how to go on.
    async fn ended(&self, at: usize, e: ModelError) -> ModelError {
        {
            let now = Instant::now();
            let mut state = self.state();
            let health = &mut state.health[at];
            let why = match e.kind {
                _ if is_refusal(&e) && at > 0 => Why::Refused,
                // The request is wrong, whoever gets it, or the user has to hear why the model of their choice was not asked.
                ErrorKind::Rejected | ErrorKind::NotAllowed => return e,
                ErrorKind::RateLimit => {
                    health.busy += 1;
                    match e.retry_after {
                        Some(wait) if wait > SHORT => Why::Asked,
                        _ if health.busy >= BUSY => Why::Failed,
                        _ => return e,
                    }
                }
                ErrorKind::Auth | ErrorKind::Credit => Why::Lasting,
                ErrorKind::Connection | ErrorKind::Service => Why::Failed,
            };
            let rest = REST.saturating_mul(1 << health.fails.min(8)).min(LONGEST_REST);
            let rest = if why == Why::Asked { e.retry_after.unwrap_or(rest).min(DAY) } else { rest };
            // Requests of several agents that were on their way together are one failure.
            if health.rest.as_ref().is_none_or(|r| r.until <= now) {
                health.fails += 1;
            }
            health.rest = Some(Rest { why, since: now, until: now + rest, error: cut(&e.to_string()) });
        }
        let against = self.against().await;
        let (state, now) = (self.state(), Instant::now());
        // Nobody read it if it was held back or turned away.
        let unread = e.unread || is_refusal(&e) || matches!(e.kind, ErrorKind::Auth | ErrorKind::Credit | ErrorKind::RateLimit);
        // One that does not pass would end the work, though another model or some time can help.
        let kind = if e.may_pass() { e.kind } else { ErrorKind::Service };
        match state.pick(&against, now) {
            Some(Pick { fresh: true, .. }) => {
                let message = format!("{} The next one in the order is asked.", e.message);
                ModelError { kind, message, retry_after: Some(Duration::ZERO), unread }
            }
            _ if self.all.len() == 1 => ModelError { kind, unread, ..e },
            _ => {
                let message = format!("{} No other model can be asked now. {}.", e.message, self.reasons(&state, &against, now));
                ModelError { kind, message, unread, retry_after: e.retry_after }
            }
        }
    }
}

impl Order {
    /// `all` stand in the order in which they are asked. Take it from nobody but the user: a model that costs money gets
    /// requests as soon as those before it fail. `may` says whether a service may see all that the session read, such as
    /// `Session::may_see` of the clearance, and whatever else a switch to it needs. It may wait for a database.
    pub fn new(all: Vec<Next>, may: impl Fn(&str) -> bool + Send + Sync + 'static) -> Result<Order, String> {
        static NUMBER: AtomicU64 = AtomicU64::new(0);
        if all.is_empty() {
            return Err("An order of models needs at least one.".into());
        }
        // Else nobody would ask whether it is cleared.
        if let Some(n) = all.iter().find(|n| n.service.is_none() && !n.model.is_local()) {
            let name = n.model.behind();
            return Err(format!("{name} does not say that it runs on this computer, so the order needs the name of its service."));
        }
        let state = State { health: vec![Health::default(); all.len()], active: 0, last: 0 };
        let id = NUMBER.fetch_add(1, Ordering::Relaxed);
        Ok(Order(Arc::new(Inner { id, all, may: Arc::new(may), state: Mutex::new(state), events: Mutex::default() })))
    }
}

impl Model for Order {
    /// Of the one that had the last request.
    fn name(&self) -> &str {
        self.0.last().model.name()
    }

    fn behind(&self) -> String {
        self.0.last().model.behind()
    }

    /// The smallest of all, or a conversation that fits into one would be too long for the next.
    fn window(&self) -> Option<u64> {
        self.0.all.iter().filter_map(|n| n.model.window()).min()
    }

    fn is_local(&self) -> bool {
        self.0.now().model.is_local()
    }

    fn address(&self) -> Option<String> {
        self.0.now().model.address()
    }

    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(async move {
            let inner = &*self.0;
            let at = inner.choose().await?;
            let had = Had(inner, at);
            let model = inner.all[at].model.clone();
            // What let the request through to here spoke for the order. So each model of it is held to the switch once more.
            let model = LocalOnly::now().map_or(model.clone(), |l| l.model(model));
            let result = model.reply(r, heard).await;
            let result = match result {
                Ok(reply) => {
                    inner.state().health[at] = Health::default();
                    Ok(reply)
                }
                Err(e) => Err(inner.ended(at, e).await),
            };
            drop(had);
            result
        })
    }
}

impl Plugin for Order {
    fn name(&self) -> &str {
        "failover"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        *self.0.events.lock().unwrap_or_else(PoisonError::into_inner) = Some(to.events());
        Ok(())
    }
}
