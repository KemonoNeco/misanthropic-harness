//! The workers of a task: who is free, who is at which item, and who the user paused or stopped.
//!
//! - **A paused worker** stops before its next call or request, keeps its item, and goes on in the middle of its session. Nothing is cut off, so
//!   nothing runs twice.
//! - **A stopped worker** ends at once. Its item is open again, and whoever takes it goes on in the same session if they may see it.
//! - **Models on this computer** share its graphics card, so only so many sessions have a place there. One that waits for the user, or is paused,
//!   gives its place to others and takes one again before its next request.
//! - **A model that can't be asked** rests alone, and its item goes to others. Only when none is left does the work wait or end for that.

use crate::meter::{locked, Clock, Meter, Waits};
use crate::types::*;
use futures::future::BoxFuture;
use misan_harness::model::{Heard, Model, ModelError, Reply, Request};
use misan_harness::steer::Steer;
use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

/// So many items in a row that the program keeps from a model, and it gets no more.
const KEPT: u32 = 3;

/// A question that waits this long takes the place of its worker away. A quick answer shouldn't cost it, since the next one keeps it for an item.
const PATIENCE: Duration = Duration::from_secs(10);

/// What the user wants of one worker.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Held {
    Paused,
    Stopped,
}

/// What the user wants of the workers of each task, by their numbers and names. In memory, so that it outlives a pause of the goal.
pub(crate) type HeldWorkers = Arc<Mutex<HashMap<TaskId, HashMap<(usize, String), Held>>>>;

/// A worker, as the user sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkerInfo {
    /// From 1 on, as long as the crew is the same.
    pub number: usize,
    pub name: String,
    pub local: bool,
    pub state: WorkerState,
    /// What it is at, also while it is paused.
    pub item: Option<NodeId>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum WorkerState {
    /// It takes the next item that it may do.
    Free,
    Works,
    /// A question of it waits for the user.
    Asks,
    /// Its model can't be asked, for this reason. With a time, it is tried again then. Else only once the user lets it go on.
    Rests(String, Option<Duration>),
    Paused,
    Stopped,
}

impl std::fmt::Display for WorkerInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}. {}: ", self.number, self.name)?;
        match &self.state {
            WorkerState::Free => write!(f, "free"),
            WorkerState::Works => write!(f, "works"),
            WorkerState::Asks => write!(f, "waits for your answer"),
            WorkerState::Rests(why, Some(time)) => write!(f, "tried again in {}, since its model can't be asked: {why}", in_words(*time)),
            WorkerState::Rests(why, None) => write!(f, "gets no more items until you let it go on: {why}"),
            WorkerState::Paused => write!(f, "paused by you"),
            WorkerState::Stopped => write!(f, "stopped by you"),
        }?;
        self.item.map_or(Ok(()), |i| write!(f, " (item {i})"))
    }
}

#[derive(Default)]
struct Places {
    most: usize,
    used: usize,
    /// Those that go before others wait for one.
    first: usize,
}

/// The places for models on this computer.
pub(crate) struct Local {
    places: Mutex<Places>,
    freed: Notify,
}

/// One place. It is free again when this goes.
pub(crate) struct Taken(Arc<Local>);

impl Drop for Taken {
    fn drop(&mut self) {
        locked(&self.0.places).used -= 1;
        self.0.freed.notify_waiters();
    }
}

/// Somebody waits who goes before others.
struct First<'a>(&'a Local);

impl Drop for First<'_> {
    fn drop(&mut self) {
        locked(&self.0.places).first -= 1;
        self.0.freed.notify_waiters();
    }
}

impl Local {
    pub fn new(most: usize) -> Arc<Local> {
        Arc::new(Local { places: Mutex::new(Places { most, ..Places::default() }), freed: Notify::new() })
    }

    /// Whoever has a place keeps it, also if there are fewer now.
    pub fn set(&self, most: usize) {
        locked(&self.places).most = most;
        self.freed.notify_waiters();
    }

    pub fn most(&self) -> usize {
        locked(&self.places).most
    }

    pub fn is_free(&self) -> bool {
        let p = locked(&self.places);
        p.used < p.most
    }

    async fn take(self: &Arc<Local>, is_first: bool) -> Taken {
        let _first = is_first.then(|| {
            locked(&self.places).first += 1;
            First(self)
        });
        loop {
            let freed = self.freed.notified();
            tokio::pin!(freed);
            // From here on nothing that ends is missed.
            freed.as_mut().enable();
            {
                let mut p = locked(&self.places);
                if p.used < p.most && (is_first || p.first == 0) {
                    p.used += 1;
                    return Taken(self.clone());
                }
            }
            freed.await;
        }
    }
}

struct Now {
    item: Option<NodeId>,
    steer: Option<Steer>,
    held: Option<Held>,
    /// Questions that wait for the user.
    asks: usize,
    /// It gave its place on this computer to others.
    is_aside: bool,
}

/// One worker.
pub(crate) struct Post {
    pub number: usize,
    /// Which of [`Crew::workers`] it is.
    pub hand: usize,
    now: Mutex<Now>,
    changed: Notify,
}

impl Post {
    pub fn held(&self) -> Option<Held> {
        locked(&self.now).held
    }

    /// Returns once this is so. It is looked at each time that something changes.
    async fn once(&self, is: impl Fn(&Now) -> bool) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if is(&locked(&self.now)) {
                return;
            }
            changed.await;
        }
    }

    fn change(&self, how: impl FnOnce(&mut Now)) {
        how(&mut locked(&self.now));
        self.changed.notify_waiters();
    }

    /// It has a session now, which a stop has to reach.
    pub fn sits(&self, steer: Steer) {
        self.change(|n| {
            if n.held == Some(Held::Stopped) {
                steer.stop();
            }
            n.steer = Some(steer);
        });
    }

    /// Returns if the user stops it while it has no session yet, such as while it waits for its place.
    pub async fn is_stopped_early(&self) {
        self.once(|n| n.held == Some(Held::Stopped) && n.steer.is_none()).await;
    }
}

/// Why a model gets no items for now.
#[derive(Clone, Default)]
struct Rest {
    tries: usize,
    until: Option<Instant>,
    /// It can't be asked at all, or was tried often enough.
    is_out: bool,
    /// Items in a row that the program kept from it.
    kept: u32,
    why: String,
}

/// What follows from a model that can't be asked.
pub(crate) enum Then {
    /// It is tried again after this time. `is_new` if the user didn't hear of it yet.
    Waits { wait: Duration, is_new: bool },
    Out,
    /// Another worker with the same model said so already.
    Known,
}

pub(crate) struct Pool {
    posts: Vec<Arc<Post>>,
    hands: Vec<(String, bool)>,
    rests: Mutex<Vec<Rest>>,
    pub local: Arc<Local>,
    at_once: usize,
    /// How many items were given out, so that the workers take turns.
    given: Mutex<usize>,
    task: TaskId,
    remembers: HeldWorkers,
    /// Something changed that the engine should look at.
    pub changed: Notify,
}

impl Pool {
    /// One worker for each hand. If more can work at once than there are, some hands stand for several.
    pub fn new(crew: &Crew, task: TaskId, remembers: HeldWorkers) -> Arc<Pool> {
        let hands: Vec<_> = crew.workers.iter().map(|h| (h.name.clone(), h.local)).collect();
        let before = locked(&remembers).get(&task).cloned().unwrap_or_default();
        let post = |i: usize| {
            let (number, hand) = (i + 1, i % hands.len());
            let held = before.get(&(number, hands[hand].0.clone())).copied();
            Arc::new(Post { number, hand, now: Mutex::new(Now { item: None, steer: None, held, asks: 0, is_aside: false }), changed: Notify::new() })
        };
        let posts = (0..hands.len().max(crew.at_once)).map(post).collect();
        let (rests, local) = (Mutex::new(vec![Rest::default(); hands.len()]), Local::new(crew.local_at_once));
        Arc::new(Pool { posts, hands, rests, local, at_once: crew.at_once, given: Mutex::new(0), task, remembers, changed: Notify::new() })
    }

    pub fn all(&self) -> Vec<WorkerInfo> {
        let (rests, time) = (locked(&self.rests).clone(), Instant::now());
        let one = |p: &Arc<Post>| {
            let (now, rest) = (locked(&p.now), &rests[p.hand]);
            let state = match (now.held, now.item) {
                (Some(Held::Paused), _) => WorkerState::Paused,
                (Some(Held::Stopped), _) => WorkerState::Stopped,
                (None, Some(_)) if now.asks > 0 => WorkerState::Asks,
                (None, Some(_)) => WorkerState::Works,
                (None, None) if rest.is_out => WorkerState::Rests(rest.why.clone(), None),
                (None, None) => match rest.until.filter(|u| *u > time) {
                    Some(until) => WorkerState::Rests(rest.why.clone(), Some(until - time)),
                    None => WorkerState::Free,
                },
            };
            let (name, local) = self.hands[p.hand].clone();
            WorkerInfo { number: p.number, name, local, state, item: now.item }
        };
        self.posts.iter().map(one).collect()
    }

    /// The user pauses, stops, or with nothing lets a worker go on. A model that was given up is asked again then.
    pub fn hold(&self, number: usize, held: Option<Held>) -> Result<WorkerInfo, String> {
        let post = number.checked_sub(1).and_then(|i| self.posts.get(i));
        let post = post.ok_or_else(|| format!("There is no worker {number}, only 1 to {}.", self.posts.len()))?;
        {
            let mut all = locked(&self.remembers);
            let (of, key) = (all.entry(self.task).or_default(), (number, self.hands[post.hand].0.clone()));
            match held {
                Some(held) => drop(of.insert(key, held)),
                None => drop(of.remove(&key)),
            }
        }
        if held.is_none() {
            locked(&self.rests)[post.hand] = Rest::default();
        }
        post.change(|n| {
            n.held = held;
            if let (Some(Held::Stopped), Some(steer)) = (held, &n.steer) {
                steer.stop();
            }
        });
        self.changed.notify_one();
        Ok(self.all().swap_remove(number - 1))
    }

    /// Those who can take an item now, whoever's turn it is first. If there are workers elsewhere, one on this computer only takes an item if it
    /// has a place too: whoever is elsewhere can do it meanwhile.
    pub fn free(&self) -> Vec<Arc<Post>> {
        let (all, given) = (self.all(), *locked(&self.given));
        let at_work = |w: &&WorkerInfo| w.item.is_some() && w.state != WorkerState::Paused;
        if all.iter().filter(at_work).count() >= self.at_once {
            return vec![];
        }
        let takes_place = |p: &&Arc<Post>| self.hands[p.hand].1 && matches!(&*locked(&p.now), Now { item: Some(_), is_aside: false, .. });
        let has_place = self.posts.iter().filter(takes_place).count() < self.local.most();
        let is_there = |w: &WorkerInfo| !w.local && !matches!(w.state, WorkerState::Rests(_, None) | WorkerState::Paused | WorkerState::Stopped);
        let is_elsewhere = all.iter().any(is_there);
        let is_free = |i: &usize| all[*i].state == WorkerState::Free && all[*i].item.is_none() && (!all[*i].local || has_place || !is_elsewhere);
        let n = self.posts.len();
        (0..n).map(|i| (given + i) % n).filter(is_free).map(|i| self.posts[i].clone()).collect()
    }

    /// Whether anyone could take an item now or later, without the user.
    pub fn is_any_left(&self) -> bool {
        let is_left = |w: &WorkerInfo| !matches!(w.state, WorkerState::Rests(_, None) | WorkerState::Paused | WorkerState::Stopped);
        self.all().iter().any(is_left)
    }

    /// Whether this model can still be asked, now or later.
    pub fn is_in(&self, hand: usize) -> bool {
        !locked(&self.rests)[hand].is_out
    }

    /// Whether somebody elsewhere goes on while this computer has no place.
    pub fn has_elsewhere(&self) -> bool {
        self.all().iter().any(|w| !w.local && matches!(w.state, WorkerState::Free | WorkerState::Works | WorkerState::Asks))
    }

    pub fn takes(&self, post: &Post, item: NodeId) {
        *locked(&self.given) += 1;
        post.change(|n| n.item = Some(item));
    }

    pub fn leaves(&self, post: &Post) {
        post.change(|n| (n.item, n.steer, n.is_aside) = (None, None, false));
    }

    /// Its model answered, and did an item to its end.
    pub fn is_well(&self, hand: usize) {
        locked(&self.rests)[hand] = Rest::default();
    }

    /// The next moment at which one is tried again.
    pub fn next(&self, after: Instant) -> Option<Instant> {
        locked(&self.rests).iter().filter(|r| !r.is_out).filter_map(|r| r.until).filter(|u| *u > after).min()
    }

    /// Its model can't be asked now. `waits` is how long to wait before each new try.
    pub fn is_away(&self, hand: usize, why: &str, waits: &[Duration]) -> Then {
        let mut all = locked(&self.rests);
        let rest = &mut all[hand];
        let now = Instant::now();
        if rest.is_out || rest.until.is_some_and(|u| u > now) {
            return Then::Known;
        }
        rest.why = why.into();
        let Some(wait) = waits.get(rest.tries).copied() else {
            rest.is_out = true;
            return Then::Out;
        };
        rest.tries += 1;
        rest.until = Some(now + wait);
        Then::Waits { wait, is_new: rest.tries == 1 }
    }

    /// It can't be asked at all. False if that is known already.
    pub fn is_out(&self, hand: usize, why: &str) -> bool {
        let mut all = locked(&self.rests);
        let was = std::mem::replace(&mut all[hand].is_out, true);
        if !was {
            all[hand].why = why.into();
        }
        !was
    }

    /// The program kept an item from it. If that goes on, it gets no more.
    pub fn is_kept(&self, hand: usize, why: &str) {
        let mut all = locked(&self.rests);
        let rest = &mut all[hand];
        rest.kept += 1;
        if rest.kept >= KEPT {
            (rest.is_out, rest.why) = (true, why.into());
        }
    }
}

/// The folders that a session had to do with so far.
pub(crate) type Reads = Box<dyn Fn() -> Vec<PathBuf> + Send + Sync>;

/// What a session has of this: its place on this computer, and whether the user holds it.
pub(crate) struct Slot {
    pool: Arc<Pool>,
    /// The planner goes before workers.
    is_first: bool,
    place: tokio::sync::Mutex<Option<Taken>>,
    post: Option<Arc<Post>>,
    /// Where the session read, once it has its tools.
    pub reads: OnceLock<Reads>,
    /// The agents of the session of which a call runs.
    busy: Mutex<BTreeSet<u64>>,
}

/// While a question of a worker waits.
struct Asking<'a>(&'a Slot);

impl Drop for Asking<'_> {
    fn drop(&mut self) {
        self.0.asks(-1);
    }
}

impl Slot {
    pub fn new(pool: &Arc<Pool>, post: Option<Arc<Post>>) -> Arc<Slot> {
        Arc::new(Slot { pool: pool.clone(), is_first: post.is_none(), place: tokio::sync::Mutex::default(), post, reads: OnceLock::new(), busy: Mutex::default() })
    }

    /// A call of this agent runs, or none any more.
    pub fn is_busy(&self, clock: &Clock, agent: u64, is_busy: bool) {
        let mut busy = locked(&self.busy);
        if is_busy { busy.insert(agent) } else { busy.remove(&agent) };
        clock.is_busy(agent, is_busy);
    }

    /// The session is over. A call that was cut off says no word of its end, and must not count as one that runs.
    pub fn ends(&self, clock: &Clock) {
        std::mem::take(&mut *locked(&self.busy)).into_iter().for_each(|agent| clock.is_busy(agent, false));
    }

    /// Waits for a place on this computer, unless the session has one.
    pub async fn has_place(&self) {
        let mut place = self.place.lock().await;
        if place.is_none() {
            *place = Some(self.pool.local.take(self.is_first).await);
            self.is_aside(false);
        }
    }

    fn gives_place(&self) {
        // If somebody holds this, such as a helper of the same session, they still wait for a place, so there is none to give.
        if let Ok(mut place) = self.place.try_lock() {
            *place = None;
        }
        self.is_aside(true);
    }

    fn is_aside(&self, is: bool) {
        if let Some(post) = &self.post {
            post.change(|n| n.is_aside = is);
            self.pool.changed.notify_one();
        }
    }

    fn asks(&self, by: isize) {
        if let Some(post) = &self.post {
            post.change(|n| n.asks = n.asks.saturating_add_signed(by));
            self.pool.changed.notify_one();
        }
    }

    /// Waits for the answer of the user. If that takes long, others get the place meanwhile.
    pub async fn waits_for<T>(&self, answer: impl Future<Output = T>) -> T {
        self.asks(1);
        let _asking = Asking(self);
        tokio::pin!(answer);
        tokio::select! {
            answer = &mut answer => return answer,
            () = tokio::time::sleep(PATIENCE) => {}
        }
        self.gives_place();
        answer.await
    }

    fn is_paused(&self) -> bool {
        self.post.as_ref().is_some_and(|p| p.held() == Some(Held::Paused))
    }

    /// Waits as long as the user has this worker paused. No time of the budget goes by for it meanwhile.
    pub async fn passes(&self, clock: &Clock) {
        let Some(post) = self.post.as_ref().filter(|_| self.is_paused()) else { return };
        let _waits = Waits::new(clock, false);
        self.gives_place();
        post.once(|n| n.held != Some(Held::Paused)).await;
    }
}

/// A model of an order, of which only those that are here need a place. While another one is asked, the place is free. What the session has holds the
/// order too, so this must not keep the place itself.
pub(crate) struct Taking(pub Arc<dyn Model>, pub bool, pub Weak<Slot>);

impl Model for Taking {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn behind(&self) -> String {
        self.0.behind()
    }
    fn window(&self) -> Option<u64> {
        self.0.window()
    }
    fn is_local(&self) -> bool {
        self.0.is_local()
    }
    fn address(&self) -> Option<String> {
        self.0.address()
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(async move {
            match self.2.upgrade() {
                Some(slot) if self.1 => slot.has_place().await,
                Some(slot) => slot.gives_place(),
                None => {}
            }
            self.0.reply(r, heard).await
        })
    }
}

/// A model as a session of this task asks it: not while the worker is paused, and only with a place if it runs on this computer.
pub(crate) struct Placed {
    pub model: Arc<dyn Model>,
    /// The program says that it runs here, whatever the model says of itself.
    pub is_here: bool,
    pub slot: Arc<Slot>,
    pub meter: Arc<Meter>,
}

impl Model for Placed {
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
            loop {
                self.slot.passes(&self.meter.clock).await;
                if !self.is_here && !self.model.is_local() {
                    break;
                }
                self.slot.has_place().await;
                // The user can have paused it while it waited for that.
                if !self.slot.is_paused() {
                    break;
                }
            }
            self.model.reply(r, heard).await
        })
    }
}
