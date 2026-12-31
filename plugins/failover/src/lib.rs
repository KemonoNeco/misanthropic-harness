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
//! **A refusal is no failure.** What the service rejects goes to nobody else. If the budget, the clearance or the switch holds
//! back the first model, whoever asked is told, and nobody takes over. Of those that took over, one that may not see the request
//! is skipped, and one that the budget holds back stops it there, since those behind it may cost more.
//!
//! If none is left, the error is one that may pass, so the work waits and nothing is lost. Those that failed are asked again then,
//! each in its turn. Which service failed is only kept in memory, and orders for several sessions can share it ([`Known`]). An order of one model leaves its errors as they are.

use futures::future::BoxFuture;
use misan_harness::local::LocalOnly;
use misan_harness::model::{ErrorKind, Heard, Model, ModelError, Reply, Request};
use misan_harness::plugin::{Events, Plugin, Registry};
use serde_json::json;
use std::cell::Cell;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
/// If there is no other, one that would only say the same again is asked this often, since the user may have paid by now.
const LOOKS_AGAIN: Duration = Duration::from_secs(60);
/// One that is given up after so long without a word counts as failed. Less than a reviewer waits, or its service could hang for
/// ever. A model on this computer may have to be loaded first.
const SILENCE: Duration = Duration::from_secs(90);
const LOCAL_SILENCE: Duration = Duration::from_secs(300);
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

/// How the services of an order are, for several orders of the same models, such as those of sessions that work beside each other. What one of them
/// found out, the others need not find out again. The second part is the one of which the user heard last that it gets the requests.
#[derive(Clone, Default)]
pub struct Known(Arc<Mutex<(Vec<Health>, u64)>>, Arc<Mutex<usize>>);

/// Tells the user something, with data for the program.
type Tells = dyn Fn(&str, serde_json::Value) + Send + Sync;

/// The state of an order with what is known by all that share it. While this is there, nobody else changes that.
struct Look<'a> {
    state: MutexGuard<'a, State>,
    known: MutexGuard<'a, (Vec<Health>, u64)>,
}

impl Look<'_> {
    fn swap(&mut self) {
        std::mem::swap(&mut self.state.health, &mut self.known.0);
        std::mem::swap(&mut self.state.count, &mut self.known.1);
    }
}

impl Drop for Look<'_> {
    fn drop(&mut self) {
        self.swap();
    }
}

impl std::ops::Deref for Look<'_> {
    type Target = State;
    fn deref(&self) -> &State {
        &self.state
    }
}

impl std::ops::DerefMut for Look<'_> {
    fn deref_mut(&mut self) -> &mut State {
        &mut self.state
    }
}

struct Inner {
    /// Different for each order.
    id: u64,
    all: Vec<Next>,
    may: Arc<May>,
    state: Mutex<State>,
    known: Known,
    events: Mutex<Option<Events>>,
    tells: Option<Arc<Tells>>,
}

struct State {
    health: Vec<Health>,
    /// The one that gets the requests now.
    active: usize,
    /// The one that had the last request.
    last: usize,
    /// Goes up with each request and each failure, to tell which came first.
    count: u64,
}

#[derive(Clone, Default)]
struct Health {
    rest: Option<Rest>,
    /// In a row.
    fails: u32,
    busy: u32,
    /// When the last failure was counted. Requests that were on their way by then fail for the same reason, so they don't count.
    counted: u64,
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
    /// It may not see the request, by what goes around it. Those behind it get the request.
    Held,
    /// Something around it refused the request, such as the budget. Then none behind it gets the request either, who may cost
    /// more. The next request can be a smaller one.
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
        // Up to the first that refused, and with it.
        let end = (0..self.health.len()).find(refused).map_or(self.health.len(), |i| i + 1);
        let within = || (0..end).filter(|i| against[*i].is_none());
        if let Some(at) = within().find(|i| self.rest(*i, now).is_none()) {
            return Some(Pick { at, fresh: true });
        }
        // Else each gets its turn, beginning with the one that was asked longest ago. What was held back costs nothing to try.
        let again = |r: &&Rest| match r.why {
            Why::Failed | Why::Held | Why::Refused => true,
            Why::Lasting => now >= r.since + LOOKS_AGAIN,
            Why::Asked => false,
        };
        let failed = within().filter_map(|i| self.rest(i, now).filter(again).map(|r| (r.since, i)));
        failed.min().map(|(_, at)| Pick { at, fresh: false })
    }

    fn next(&mut self) -> u64 {
        self.count += 1;
        self.count
    }

    /// Lets one rest whose request failed. `began` is the count from when that request went out.
    fn failed(&mut self, at: usize, began: u64, why: Why, asked: Option<Duration>, error: String) {
        let (now, count) = (Instant::now(), self.next());
        let health = &mut self.health[at];
        if began < health.counted && health.rest.is_some() {
            return;
        }
        health.counted = count;
        // One that is asked while it rests, since there is no other, did not fail once more after it had its time.
        if health.rest.as_ref().is_none_or(|r| r.until <= now || matches!(r.why, Why::Held | Why::Refused)) {
            health.fails += 1;
        }
        let rest = REST.saturating_mul(1 << health.fails.saturating_sub(1).min(8)).min(LONGEST_REST);
        let rest = if why == Why::Asked { asked.unwrap_or(rest).min(DAY) } else { rest };
        health.rest = Some(Rest { why, since: now, until: now + rest, error });
    }

    /// How long until the first of those that asked for time can be asked.
    fn wait(&self, against: &[Against], now: Instant) -> Option<Duration> {
        let rests = (0..self.health.len()).filter(|i| against[*i].is_none()).filter_map(|i| self.rest(i, now));
        rests.filter(|r| r.why == Why::Asked).map(|r| r.until - now).min()
    }
}

thread_local! {
    /// Which model of which order had the request that ended last on this thread, and in which task.
    static HAD: Cell<Option<(u64, Option<task::Id>, usize)>> = const { Cell::new(None) };
}

/// A request on its way. Once it ends, also if it is dropped, those who ask for the name get that of the model that had it.
/// Several agents can share an order, so each has to be told its own: they look right after the end, before anything else can
/// run on the thread.
struct Had<'a> {
    inner: &'a Inner,
    at: usize,
    began: u64,
    since: Instant,
    /// Whether nothing of a reply came yet.
    silent: &'a AtomicBool,
    /// Whether it still runs.
    open: bool,
}

impl Drop for Had<'_> {
    fn drop(&mut self) {
        let mut state = self.inner.state();
        state.last = self.at;
        HAD.set(Some((self.inner.id, task::try_id(), self.at)));
        // Whoever asked gave it up. Soon after the start, that says nothing about the service.
        let limit = if self.inner.all[self.at].model.is_local() { LOCAL_SILENCE } else { SILENCE };
        let took = self.since.elapsed();
        if self.open && self.silent.load(Ordering::Relaxed) && took >= limit && self.inner.all.len() > 1 {
            let why = format!("it was given up after {} seconds without a word", took.as_secs());
            state.failed(self.at, self.began, Why::Failed, None, why);
        }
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

/// Whether something around the model held the request back, and what that means for those behind it. Those say this, and what a
/// service says stands behind its status. The clearance gives its reason after a comma. For anything else, such as the budget,
/// nobody behind it is asked.
fn held_back(e: &ModelError) -> Option<Why> {
    match e.kind {
        // The budget puts its reason after a colon.
        ErrorKind::NotAllowed if e.message.starts_with("Nothing was sent: ") => Some(Why::Refused),
        ErrorKind::NotAllowed => Some(Why::Held),
        ErrorKind::Rejected if e.message.starts_with("Nothing was sent, since ") => Some(Why::Held),
        ErrorKind::Rejected if e.message.starts_with("Nothing was sent") => Some(Why::Refused),
        _ => None,
    }
}

impl Inner {
    fn state(&self) -> Look<'_> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut look = Look { state, known: self.known.0.lock().unwrap_or_else(PoisonError::into_inner) };
        look.swap();
        look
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
        if let Some(tells) = &self.tells {
            // That an earlier one is tried again says nothing yet: see `is_back`.
            let was = {
                let mut told = self.known.1.lock().unwrap_or_else(PoisonError::into_inner);
                if at > *told { Some(std::mem::replace(&mut *told, at)) } else { None }
            };
            if let Some(was) = was {
                let why = if was == before { why } else { self.reasons(&self.state(), &against, Instant::now()) };
                let text = format!("Requests now go to {}, not to {}. {why}.", self.name(at), self.name(was));
                tells(&text, json!({"from": self.name(was), "to": self.name(at), "why": why}));
            }
        } else if at != before {
            let text = format!("Requests now go to {}, not to {}. {why}.", self.name(at), self.name(before));
            let to = self.events.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let data = json!({"from": self.name(before), "to": self.name(at), "why": why});
            if let Some(to) = to {
                to.tell(&text, data);
            }
        }
        Ok(at)
    }

    /// This one answered. If the user heard last that one behind it gets the requests, they hear that it is back.
    fn is_back(&self, at: usize) {
        let Some(tells) = &self.tells else { return };
        let was = {
            let mut told = self.known.1.lock().unwrap_or_else(PoisonError::into_inner);
            if at < *told { std::mem::replace(&mut *told, at) } else { return }
        };
        let text = format!("Requests now go to {} again, not to {}.", self.name(at), self.name(was));
        tells(&text, json!({"from": self.name(was), "to": self.name(at), "why": "it answers again"}));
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
        let wait = state.wait(against, now).filter(|w| *w <= WAITED_FOR);
        let text = format!("Nothing was sent, since no model of the order can be asked now. {}.", self.reasons(state, against, now));
        ModelError { retry_after: wait, unread: true, ..ModelError::new(ErrorKind::Service, text) }
    }

    /// Notes what came of a request, and turns an error into one that says how to go on. `began` is the count from its start.
    async fn ended(&self, at: usize, began: u64, e: ModelError) -> ModelError {
        // Without another, it is as if there was no order.
        if self.all.len() == 1 {
            return e;
        }
        {
            let mut state = self.state();
            let (as_chosen, count) = (state.is_as_chosen(), state.next());
            let health = &mut state.health[at];
            let error = cut(&e.to_string());
            match (held_back(&e), e.kind) {
                // The user has to hear why the model of their choice was not asked.
                (Some(Why::Refused), _) if at == 0 => return e,
                (Some(_), _) if at == 0 && as_chosen => return e,
                (Some(why), _) => {
                    let now = Instant::now();
                    health.rest = Some(Rest { why, since: now, until: now + REST, error });
                }
                // The request is wrong, whoever gets it.
                (None, ErrorKind::Rejected | ErrorKind::NotAllowed) => return e,
                (None, ErrorKind::RateLimit) => {
                    if e.retry_after.is_some_and(|w| w > SHORT) {
                        state.failed(at, began, Why::Asked, e.retry_after, error);
                    } else {
                        let mut from = began;
                        if began > health.counted {
                            (health.busy, health.counted) = (health.busy + 1, count);
                            from = count;
                        }
                        if health.busy < BUSY {
                            return e;
                        }
                        state.failed(at, from, Why::Failed, None, error);
                    }
                }
                (None, ErrorKind::Auth | ErrorKind::Credit) => state.failed(at, began, Why::Lasting, None, error),
                (None, ErrorKind::Connection | ErrorKind::Service) => state.failed(at, began, Why::Failed, None, error),
            }
        }
        let against = self.against().await;
        let (state, now) = (self.state(), Instant::now());
        // Nobody read it if it was held back or turned away.
        let unread = e.unread || held_back(&e).is_some() || matches!(e.kind, ErrorKind::Auth | ErrorKind::Credit | ErrorKind::RateLimit);
        // One that does not pass would end the work, though another model or some time can help.
        let kind = if e.may_pass() { e.kind } else { ErrorKind::Service };
        match state.pick(&against, now) {
            Some(Pick { fresh: true, .. }) => {
                let message = format!("{} The next one in the order is asked.", e.message);
                ModelError { kind, message, retry_after: Some(Duration::ZERO), unread }
            }
            pick => {
                // The wait that this one asked for is no reason to keep another waiting.
                let retry_after = match pick {
                    Some(next) if next.at == at => e.retry_after,
                    Some(_) => None,
                    None => state.wait(&against, now),
                };
                let message = format!("{} No other model can be asked now. {}.", e.message, self.reasons(&state, &against, now));
                ModelError { kind, message, unread, retry_after }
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
        let state = State { health: vec![], active: 0, last: 0, count: 0 };
        let known = Known(Arc::new(Mutex::new((vec![Health::default(); all.len()], 0))), Arc::default());
        let id = NUMBER.fetch_add(1, Ordering::Relaxed);
        Ok(Order(Arc::new(Inner { id, all, may: Arc::new(may), state: Mutex::new(state), known, events: Mutex::default(), tells: None })))
    }

    /// Shares what is known of the services with others. Only for orders of the same models in the same order.
    pub fn shares(self, known: &Known) -> Order {
        {
            let mut all = known.0.lock().unwrap_or_else(PoisonError::into_inner);
            all.0.resize_with(self.0.all.len(), Health::default);
        }
        self.with(|i| i.known = known.clone())
    }

    /// Tells the user of each switch in this way, for a program that doesn't listen to the events of the session.
    pub fn tells(self, tells: impl Fn(&str, serde_json::Value) + Send + Sync + 'static) -> Order {
        self.with(|i| i.tells = Some(Arc::new(tells)))
    }

    /// Before the first copy of it is made.
    fn with(mut self, change: impl FnOnce(&mut Inner)) -> Order {
        if let Some(inner) = Arc::get_mut(&mut self.0) {
            change(inner);
        }
        self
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
            let (silent, began) = (AtomicBool::new(true), inner.state().next());
            let mut had = Had { inner, at, began, since: Instant::now(), silent: &silent, open: true };
            let model = inner.all[at].model.clone();
            // What let the request through to here spoke for the order. So each model of it is held to the switch once more.
            let model = LocalOnly::now().map_or(model.clone(), |l| l.model(model));
            let mut hear = |t: &str| {
                silent.store(false, Ordering::Relaxed);
                heard(t);
            };
            let result = model.reply(r, &mut hear).await;
            had.open = false;
            let result = match result {
                Ok(reply) => {
                    let health = &mut inner.state().health[at];
                    *health = Health { counted: health.counted, ..Health::default() };
                    inner.is_back(at);
                    Ok(reply.given_by(&*model))
                }
                Err(e) => Err(inner.ended(at, began, e).await),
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
