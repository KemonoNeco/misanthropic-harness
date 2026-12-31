//! Runs a task with a planner and workers: a change in the graph wakes the planner, an open item starts a worker, and when nothing is left to do the
//! proofs are looked for.
//!
//! - **Each round of the planner is a fresh session** that begins with a short overview of the graph and what changed. Changes close together make
//!   one round. While nothing happens, it costs one request in a long while.
//! - **A worker** does one item in a session of its own, with a model of its own, and ends. The program sets the states, not the model.
//! - **A goal closes** as in goal mode: by its proof, and by another agent that judges the work ([`proof`](crate::proof)). Neither this nor the planner
//!   nor a worker can do that. The planner that adds no work while a goal is open is sent back once with what is missing. Then the user is asked.
//! - **One budget holds for all** ([`meter`](crate::meter)). At its end the planner gets one short round to save where it stands.
//! - **It allows nothing.** Each question reaches the user with the name of who asks, one at a time. What one session was refused, the next is too.
//! - **After a restart nothing begins** until the user says to go on. Items go on in the saved sessions in which they were begun.

use crate::care::{aside, both, finish, Care, Tells};
use crate::claims::Claim;
use crate::graph::CHANNEL;
use crate::meter::{is_no_room, locked, questions, short, wrap_up_most, Asks, Meter, Metered, Missed, Reviews, Waits};
use crate::assess::No;
use crate::manager::{HandedIn, Verdict};
use crate::planner::{Planned, Round};
use crate::pool::{Held, Here, Taking, Pool, Post, Slot, WorkerInfo};
use crate::proof::Wanted;
use crate::types::*;
use crate::worker::Worked;
use crate::{mode, Error, Goals, Looked, Proofs, Proves, Report, Running, Task, Tools};
use futures::future::BoxFuture;
use futures::stream::{FuturesUnordered, StreamExt};
use misan_database::Woken;
use misan_harness::agent::{Agent, Ended};
use misan_plugin_failover::{Known, Next, Order};
use misan_harness::features::Feature;
use misan_harness::guard::{Answer, Approver, Choice, Question, Refusals, Secret, SecretAsk};
use misan_harness::decisions::PartOf;
use misan_harness::local::Reach;
use misan_harness::model::{ErrorKind, Giver, Heard, Model, ModelError, Reply, Request};
use misan_harness::plugin::{Called, Ending, Hooks, Look, Plugin, Registry, Then};
use misan_harness::record::CountsAs;
use misan_harness::review::Review;
use misan_harness::session::{self, Config};
use misan_harness::steer::{Address, Steer};
use misan_harness::tools::jobs::Notices;
use misan_harness::tools::Access;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, Notify};
use tokio::time::Instant;

/// Once something changed, this long without another change, or this long in all, and the planner begins.
const SETTLES: Duration = Duration::from_secs(1);
const AT_MOST: Duration = Duration::from_secs(3);
/// How often it is looked whether the user stopped the task in another program, and whether a claim ran out.
const LOOKS: Duration = Duration::from_secs(5);
/// After this many looks that failed with nothing changed in between, or with the same words, the task is blocked.
const FAILURES: u32 = 3;
const FAILURES_ALL_THE_SAME: u32 = 6;
/// Bytes of a reason, and of the last words that are kept.
const WHY: usize = 1_500;
const SAID: usize = 20_000;

/// What the user wants, in this program.
#[derive(Clone, Copy, PartialEq)]
enum Wish {
    Stop,
    Pause,
}

/// Why a session could not do its part.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Fault {
    /// The model can't be asked just now. It may work later.
    Away(String),
    /// It can't be asked at all, such as without a key.
    Broken(String),
    /// The budget has no room for it, or the task doesn't run any more.
    NoRoom,
    /// The session can't be made with this model.
    Kept(String),
    /// This work is not for this model, such as since it read something that its service may not see. Another one may do it.
    NotForIt(String),
    /// It was stopped from here.
    Stopped,
    /// The item isn't the worker's any more, since the user or the plan changed it.
    Taken,
}

impl Fault {
    /// With the name of the model that it is about.
    pub fn of(self, name: &str) -> Fault {
        match self {
            Fault::Away(why) => Fault::Away(format!("{name}: {why}")),
            Fault::Broken(why) => Fault::Broken(format!("{name}: {why}")),
            Fault::NotForIt(why) => Fault::NotForIt(format!("{name}: {why}")),
            f => f,
        }
    }
}

/// What all sessions of a task have in common.
pub(crate) struct Hall {
    pub goals: Goals,
    pub run: Arc<Running>,
    pub crew: Crew,
    pub meter: Arc<Meter>,
    pub missed: Arc<Missed>,
    pub care: Arc<Care>,
    /// What the user set, from before any agent of this program could change it.
    wanted: Arc<Mutex<Wanted>>,
    /// What the looks at the proofs told the user.
    pub told: Mutex<HashSet<String>>,
    /// How the services of each order of models are.
    known: Mutex<HashMap<String, Known>>,
    refused: Mutex<Refusals>,
    /// One question at a time, whoever asks.
    turn: Arc<tokio::sync::Mutex<()>>,
    pub pool: Arc<Pool>,
    /// The planner was told of all changes up to this one. What it did not come to the end of is told again.
    pub given: AtomicI64,
    steers: Mutex<BTreeMap<u64, Steer>>,
    /// The sessions that run, and the files that any of them wrote. Each has to know what another one put into a script.
    addresses: Mutex<BTreeMap<u64, Address>>,
    wrote: Mutex<BTreeSet<PathBuf>>,
    /// The sessions of the workers, by their items.
    at_items: Mutex<BTreeMap<NodeId, (u64, Address, Tools)>>,
    next: AtomicU64,
    wish: Mutex<Option<Wish>>,
    wished: Notify,
    /// What still waits for its place must not begin any more.
    is_over: AtomicBool,
}

/// A session that is ready, with its way to stop it. It is taken off the list when this goes.
pub(crate) struct Seat {
    pub agent: Agent,
    pub notices: Notices,
    pub settings: Arc<misan_harness::settings::Settings>,
    tools: Option<Tools>,
    hall: Arc<Hall>,
    id: u64,
    slot: Arc<Slot>,
}

impl Seat {
    /// A text of this session, with where it can come from.
    pub fn words(&self, text: String) -> Words {
        let folders = self.tools.as_ref().map(Tools::read).unwrap_or_default();
        Words { text, from_others: self.agent.address().heard_others(), folders }
    }
}

impl Seat {
    /// From now on the planner can write to it as the worker of this item.
    pub fn is_at(&self, item: NodeId) {
        if let Some(tools) = &self.tools {
            locked(&self.hall.at_items).insert(item, (self.id, self.agent.address(), tools.clone()));
        }
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        locked(&self.hall.steers).remove(&self.id);
        self.slot.ends(&self.hall.meter.clock);
        locked(&self.hall.addresses).remove(&self.id);
        locked(&self.hall.at_items).retain(|_, (id, ..)| *id != self.id);
    }
}

/// A session as the program made it, with what the engine has to know of its model.
pub(crate) struct Ready {
    pub prepared: Prepared,
    /// The one that is asked, with those that can take over.
    pub model: Arc<dyn Model>,
    /// Whether it runs on this computer, as far as that can be told now.
    pub is_here: bool,
    pub here: Here,
    pub slot: Arc<Slot>,
}

/// Who sits there, and with what.
pub(crate) struct Place<'a> {
    /// For the user, and for the model `Hand::name` stands behind it.
    pub who: String,
    /// What its tokens count as.
    pub counts: CountsAs,
    pub tools: Option<Tools>,
    pub resume: Option<String>,
    /// Looks for the proofs when its turn ends.
    pub looks: Option<Arc<AtLook>>,
    pub change: Box<dyn FnOnce(&mut Config) + Send + 'a>,
    pub ready: Ready,
}

impl Hall {
    pub fn task(&self) -> &Task {
        self.run.task()
    }

    /// What the program makes of a session for this model, before anything of the task is in it. It may wait for the database.
    pub fn made(self: &Arc<Self>, hand: &Hand, folders: &[PathBuf], post: Option<Arc<Post>>) -> Result<Ready, String> {
        // Without a clearance, only a model here may see what lies outside of the project. So for such an item, an order is one of those that are here.
        let is_outside = folders.iter().any(|f| !f.starts_with(self.care.project()));
        if is_outside && !hand.then.is_empty() && [hand].into_iter().chain(&hand.then).any(|h| !h.local) {
            let prepared = (hand.prepare)((self.crew.make)(hand.model.clone())?, folders)?;
            if prepared.shows.is_none() {
                if let Some(here) = hand.only(|h| h.local) {
                    return self.made(&here, folders, post);
                }
            }
        }
        let slot = Slot::new(&self.pool, post);
        let mut plugins = vec![];
        let mut limited = |h: &Hand| match h.money.as_ref().or(self.crew.money.as_ref()) {
            Some(money) if h.paid => {
                let (model, plugin) = money.around(h.model.clone());
                plugins.extend(plugin);
                model
            }
            _ => h.model.clone(),
        };
        if hand.then.is_empty() {
            let mut prepared = (hand.prepare)((self.crew.make)(limited(hand))?, folders)?;
            prepared.config.plugins.extend(plugins);
            return Ok(Ready { prepared, model: hand.model.clone(), is_here: hand.local, here: if hand.local { Here::Yes } else { Here::AsItSays }, slot });
        }
        // What goes around each model belongs inside of the order, so that it has the last word about that one.
        let mut placed = |h: &Hand| Arc::new(Taking(limited(h), h.local, Arc::downgrade(&slot))) as Arc<dyn Model>;
        let mut prepared = (hand.prepare)((self.crew.make)(placed(hand))?, folders)?;
        let others = prepared.others.clone();
        let mut all = vec![Next { model: prepared.config.model.clone(), service: hand.service.clone() }];
        for h in &hand.then {
            let model = placed(h);
            let model = others.as_ref().map_or(model.clone(), |o| (o.around)(model, h.service.as_deref()));
            all.push(Next { model, service: h.service.clone() });
        }
        let (of, project) = (Arc::downgrade(&slot), self.care.project().to_path_buf());
        let may = move |service: &str| match &others {
            Some(o) => (o.may_see)(service),
            None => of.upgrade().and_then(|s| Some(s.reads.get()?().iter().all(|f| f.starts_with(&project)))).unwrap_or(false),
        };
        // What one session found out about a service, the next need not find out again.
        let names: Vec<_> = [hand].into_iter().chain(&hand.then).map(|h| h.name.as_str()).collect();
        let known = locked(&self.known).entry(names.join("\n")).or_default().clone();
        let me = Arc::downgrade(self);
        let tells = move |text: &str, data| if let Some(hall) = me.upgrade() {
            hall.care.tell(text, data);
        };
        let order: Arc<dyn Model> = Arc::new(Order::new(all, may)?.shares(&known).tells(tells));
        prepared.config.model = order.clone();
        prepared.config.plugins.extend(plugins);
        Ok(Ready { prepared, is_here: order.is_local(), here: Here::Each, model: order, slot })
    }

    /// The same from async code.
    pub async fn ready(self: &Arc<Self>, hand: &Hand) -> Result<Ready, Fault> {
        self.ready_for(hand, vec![]).await
    }

    /// The same for a session that gets a text from these folders.
    async fn ready_for(self: &Arc<Self>, hand: &Hand, folders: Vec<PathBuf>) -> Result<Ready, Fault> {
        let (me, hand) = (self.clone(), hand.clone());
        let made = tokio::task::spawn_blocking(move || me.made(&hand, &folders, None));
        made.await.unwrap_or_else(|_| Err("Making the session stopped unexpectedly.".into())).map_err(Fault::Kept)
    }

    /// Starts a session whose models draw from the budget of the task, and whose questions reach the user under its name.
    pub async fn seat(self: &Arc<Self>, p: Place<'_>) -> Result<Seat, Fault> {
        if self.is_over() {
            return Err(Fault::Stopped);
        }
        let Ready { prepared, here, slot, .. } = p.ready;
        let mut c = prepared.config;
        c.refused = both(&c.refused, &locked(&self.refused));
        // The next one can run what another wrote, such as the check.
        let me = self.clone();
        let written = aside(move || me.task().written(me.care.project())).await;
        c.written.extend(written.map_err(crate::planner::fault)?);
        // Of its own, since the others of the task have the same configuration.
        c.part_of = PartOf::new(&crate::work(self.task().id()), &p.who);
        c.approver = Arc::new(Named { user: c.approver, who: p.who.clone(), turn: self.turn.clone(), slot: Some(slot.clone()) });
        (p.change)(&mut c);
        (c.resume, c.counts_as) = (p.resume, p.counts);
        let mut c = metered(c, &self.meter, &self.missed, &slot, here);
        let given = Arc::new(Mutex::new(None));
        c.plugins.push(Arc::new(Sits { hall: self.clone(), tools: p.tools.clone(), looks: p.looks, given: given.clone(), slot: slot.clone() }));
        let agent = session::start(c).await.map_err(|e| Fault::Kept(format!("The session could not start: {e}")))?;
        let (notices, settings) = locked(&given).take().ok_or_else(|| Fault::Kept("The session began without its part.".into()))?;
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let _ = slot.steer.set(agent.steer());
        locked(&self.steers).insert(id, agent.steer());
        // First that it hears of new ones, then those from before.
        locked(&self.addresses).insert(id, agent.address());
        agent.address().knows_written(&locked(&self.wrote).iter().cloned().collect::<Vec<_>>());
        // It can have ended while this started.
        if self.is_over() {
            agent.steer().stop();
        }
        Ok(Seat { agent, notices, settings, tools: p.tools, hall: self.clone(), id, slot })
    }

    /// Hands what this call says to the worker at an item. It stays the word of another agent there.
    pub fn tells(&self, item: NodeId, folders: &[PathBuf], job: &misan_harness::guard::Job) -> Result<(), String> {
        let at = locked(&self.at_items).get(&item).map(|(_, a, t)| (a.clone(), t.clone()));
        let (address, tools) = at.ok_or_else(|| format!("Nobody is at #{item} right now."))?;
        if !tools.may_see(folders) {
            return Err(format!("The worker at #{item} may not see all that you read, so nothing was sent."));
        }
        address.deliver(job, misan_harness::steer::When::Now).map(|_| ())
    }

    /// One turn of a session. The answer, or what the user should know if it has none.
    pub async fn turn(&self, seat: &mut Seat) -> Result<Ended, Fault> {
        // A stop between two turns is forgotten by the next.
        if self.is_over() || seat.slot.is_stopped() {
            return Err(Fault::Stopped);
        }
        match seat.agent.go_on(&mut |_| {}).await {
            Ok(Ended::Stopped) => Err(Fault::Stopped),
            Ok(ended) => Ok(ended),
            Err(e) => Err(self.fault(e).await),
        }
    }

    /// What it means for the work that a model gave this error.
    pub async fn fault(&self, e: ModelError) -> Fault {
        match e {
            e if is_no_room(&e) => Fault::NoRoom,
            // A limit in money says no in this way. Whether it is used up is looked up with a save.
            e if matches!(e.kind, ErrorKind::NotAllowed | ErrorKind::Rejected) && self.crew.money.is_some() => {
                self.meter.hears(&e);
                let _ = self.meter.save().await;
                if self.meter.has_no_money() {
                    Fault::NoRoom
                } else if e.kind == ErrorKind::NotAllowed {
                    Fault::NotForIt(e.to_string())
                } else {
                    Fault::Broken(e.to_string())
                }
            }
            e if e.may_pass() => Fault::Away(e.to_string()),
            e if e.kind == ErrorKind::NotAllowed => Fault::NotForIt(e.to_string()),
            e => Fault::Broken(e.to_string()),
        }
    }

    fn is_over(&self) -> bool {
        self.is_over.load(Ordering::SeqCst) || locked(&self.wish).is_some()
    }

    fn stop_all(&self) {
        locked(&self.steers).values().for_each(Steer::stop);
    }

    fn reason(&self, why: &str) -> String {
        short(why.trim(), WHY)
    }
}

/// The configuration with all its models counted for the budget, and the time of the user's answers left out.
fn metered(mut c: Config, meter: &Arc<Meter>, missed: &Arc<Missed>, slot: &Arc<Slot>, here: Here) -> Config {
    let placed = |m, here| Arc::new(Metered(m, meter.clone(), Some((slot.clone(), here)))) as Arc<dyn Model>;
    let counts = |m| placed(m, Here::AsItSays);
    // Where no model answers, nothing is taken.
    if !matches!(c.counts_as, CountsAs::Judge(_)) {
        c.model = placed(c.model, here);
    }
    c.models = c.models.into_iter().map(|(name, m)| (name, counts(m))).collect();
    c.page_reader = c.page_reader.map(counts);
    c.judge = c.judge.map(counts);
    c.summaries = c.summaries.map(|mut s| {
        s.model = counts(s.model);
        s
    });
    c.review = c.review.map(|r| match r {
        Review::By(m) => Review::By(counts(m)),
        Review::BySession => r,
    });
    c.reviewer = c.reviewer.map(|r| Arc::new(Reviews(r, meter.clone())) as _);
    c.approver = Arc::new(Asks { user: c.approver, meter: meter.clone(), missed: missed.clone() });
    c
}

/// Puts the questions of a session to the user, one at a time among all sessions, with the name of who asks.
pub(crate) struct Named {
    pub user: Arc<dyn Approver>,
    pub who: String,
    pub turn: Arc<tokio::sync::Mutex<()>>,
    /// Its place on this computer, which it gives while the user is asked. One agent alone has none.
    pub slot: Option<Arc<Slot>>,
}

impl Named {
    async fn waits_for<T>(&self, asks: impl std::future::Future<Output = T>) -> T {
        match &self.slot {
            Some(s) => s.waits_for(asks).await,
            None => asks.await,
        }
    }
}

impl Approver for Named {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(self.waits_for(async move {
            let _turn = self.turn.lock().await;
            self.user.ask(&Question { by: Some(self.who.clone()), ..q.clone() }).await
        }))
    }

    fn choose<'a>(&'a self, all: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(self.waits_for(async move {
            let _turn = self.turn.lock().await;
            let named: Vec<_> = all.iter().map(|c| Choice { question: format!("{} asks: {}", self.who, c.question), by: Some(self.who.clone()), ..c.clone() }).collect();
            self.user.choose(&named).await
        }))
    }

    fn secret<'a>(&'a self, ask: &'a SecretAsk) -> BoxFuture<'a, Option<Secret>> {
        Box::pin(self.waits_for(async move {
            let _turn = self.turn.lock().await;
            // The user has to know whose program asks.
            self.user.secret(&SecretAsk { what: format!("{} asks: {}", self.who, ask.what), ..ask.clone() }).await
        }))
    }
}

type Given = Option<(Notices, Arc<misan_harness::settings::Settings>)>;

/// What each session of a task has: its tools, the calls that are saved, the limits, and the clock.
struct Sits {
    hall: Arc<Hall>,
    tools: Option<Tools>,
    looks: Option<Arc<AtLook>>,
    given: Arc<Mutex<Given>>,
    slot: Arc<Slot>,
}

impl Plugin for Sits {
    fn name(&self) -> &str {
        "goal engine"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        self.hall.meter.counts(to.used());
        let mut proofs: Proofs = self.hall.goals.proofs(self.hall.task().id()).map_err(io::Error::other)?;
        let hall = self.hall.clone();
        // Each look is a session of its own, and what one of them told is not told again by the next.
        proofs = proofs.wants(self.hall.wanted.clone()).tells(Arc::new(move |text, data| {
            if locked(&hall.told).insert(text.to_string()) {
                hall.care.tell(text, data);
            }
        }));
        if let Some(looks) = &self.looks {
            proofs = proofs.runs_in(self.hall.crew.inside.as_ref().map(|i| i.run.clone()));
            proofs = looks.shows.clone().into_iter().fold(proofs, Proofs::shows);
        }
        let prover = Arc::new(proofs.watch(to)?);
        if let Some(looks) = &self.looks {
            prover.hears(&looks.said);
            // What the prover has leads to the slot again, so this must not keep it.
            let prover = Arc::downgrade(&prover);
            let _ = self.slot.reads.set(Box::new(move || prover.upgrade().map_or(vec![crate::graph::ANYWHERE.into()], |p| p.read())));
        }
        if let Some(tools) = &self.tools {
            tools.register(to)?;
        }
        *locked(&self.given) = Some((to.notices(), to.settings().clone()));
        to.hooks(Watch { hall: self.hall.clone(), address: to.address(), slot: self.slot.clone(), looks: self.looks.clone().map(|l| (l, prover)) });
        let (hall, slot) = (self.hall.clone(), self.slot.clone());
        to.rule(move |call| {
            slot.is_busy(&hall.meter.clock, call.agent.id, false);
            None
        });
        Ok(())
    }
}

/// Where the look at the proofs puts what it found.
pub(crate) struct AtLook {
    /// What the planner says that it needs from the user.
    needs: Option<String>,
    /// It is about this item and not about the goals.
    item: Option<HandedIn>,
    /// What the planner said, for where that is from.
    said: Words,
    shows: Option<Shows>,
    found: Mutex<Option<Looked>>,
    /// With the model that gave it.
    verdict: Mutex<Option<Result<(Verdict, Option<String>), No>>>,
}

impl AtLook {
    fn new(shows: Option<Shows>) -> AtLook {
        AtLook { needs: None, item: None, said: Words::default(), shows, found: Mutex::default(), verdict: Mutex::default() }
    }
}

struct Watch {
    hall: Arc<Hall>,
    address: Address,
    slot: Arc<Slot>,
    looks: Option<(Arc<AtLook>, Arc<crate::Prover>)>,
}

impl Hooks for Watch {
    fn before_run<'a>(&'a self, call: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        // Before it is written, so that nobody runs it unasked in between.
        if let Access::Change(files) = call.access {
            let files = files.real().to_vec();
            locked(&self.hall.wrote).extend(files.iter().cloned());
            locked(&self.hall.addresses).values().for_each(|a| a.knows_written(&files));
        }
        let (is_work, agent) = (!matches!(call.access, Access::Own), call.agent.id);
        Box::pin(async move {
            self.slot.passes(&self.hall.meter.clock).await;
            if is_work {
                self.slot.is_busy(&self.hall.meter.clock, agent, true);
            }
            Ok(())
        })
    }

    fn after_call<'a>(&'a self, call: &'a Called<'a>) -> BoxFuture<'a, Then> {
        self.slot.is_busy(&self.hall.meter.clock, call.agent.id, false);
        let refusals = (!call.ran).then(|| self.address.refusals());
        let is_new = call.tool == "GoalSuggest" && call.ran && !call.error;
        Box::pin(async move {
            if let Some(refusals) = refusals {
                // For the sessions that begin from now on, and those after a restart.
                {
                    let mut all = locked(&self.hall.refused);
                    *all = both(&all, &refusals);
                }
                let hall = self.hall.clone();
                if let Err(e) = aside(move || hall.task().add_refused(&refusals)).await {
                    self.hall.care.tell(&format!("What was refused could not be kept for later sessions of this goal: {e}"), json!({}));
                }
            }
            if is_new {
                self.hall.care.offers_limits(false).await;
            }
            Then::GoOn
        })
    }

    fn turn_ending<'a>(&'a self, turn: &'a Ending<'a>) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let (looks, prover) = self.looks.as_ref().filter(|_| turn.agent.name.is_none())?;
            if let Some(item) = &looks.item {
                let verdict = prover.checks(item.clone()).await;
                *locked(&looks.verdict) = Some(verdict);
                return None;
            }
            let found = match &looks.needs {
                Some(needs) => prover.looks_at_need(self.hall.task(), turn, needs).await,
                None => prover.looks(self.hall.task(), turn).await,
            };
            *locked(&looks.found) = Some(found);
            None
        })
    }

    /// A check asks the user like any other call if they did not agree to it before, and they may think for long.
    fn time_limit(&self) -> Duration {
        crate::Prover::TIME
    }
}

/// Answers with what the planner said, for a session that only looks for the proofs. No service is asked, and no model gave it.
struct Repeats(String);

impl Model for Repeats {
    fn name(&self) -> &str {
        "none"
    }
    fn is_local(&self) -> bool {
        true
    }
    fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        // An empty answer would not end the turn.
        let text = if self.0.trim().is_empty() { "The planner said nothing.".into() } else { self.0.clone() };
        Box::pin(async { Ok(Reply { text, by: Some(Giver::default()), ..Reply::default() }) })
    }
}

/// A task that is worked on by a planner and workers. Copies are the same. The task stays with this program until the last one is gone.
#[derive(Clone)]
pub struct Engine(Arc<Hall>);

impl Goals {
    /// Lets this crew work on a task that this program runs. `tells` is the way to the user for what no session says.
    pub fn engine(&self, run: Running, mut crew: Crew, tells: Tells) -> Result<Engine, Error> {
        crew.is_allowed()?;
        // Said now, and not by each worker when its turn comes. One that takes over is left out.
        let made = (crew.make)(crew.planner.model.clone()).map_err(Error::Other)?;
        if let Some(Reach::LocalOnly(local)) = made.reach {
            let is_out = |h: &&Hand| [*h].into_iter().chain(&h.then).all(|h| local.may_ask(h.model.as_ref()).is_err());
            if let Some(h) = [&crew.planner].into_iter().chain(&crew.workers).chain(&crew.judge).find(is_out) {
                return crate::wrong(format!("{} is not on this computer, and you allow only models that are.", h.name));
            }
            // An order would ask its first one all the same, and that is refused.
            for h in [&mut crew.planner].into_iter().chain(&mut crew.workers).chain(&mut crew.judge) {
                if let Some(left) = h.only(|h| local.may_ask(h.model.as_ref()).is_ok()) {
                    *h = left;
                }
            }
        }
        let info = run.task().view().info()?;
        let crew = crew.of(&info);
        if crew.no_containers {
            self.forgets_yes(info.id);
        }
        let (project, run) = (PathBuf::from(info.project), Arc::new(run));
        let project = project.canonicalize().unwrap_or(project);
        let has = run.clone();
        let meter = Arc::new(Meter::new(run.task().clone(), Box::new(move |w| has.held.check(w)))?);
        // Nobody else can be at an item, since this program has the task. Those who were are gone.
        run.task().free_left_behind()?;
        // One that was handed in just before the program was gone counts as well. A manager still looks at it.
        let all = if crew.manager { vec![] } else { run.task().view().own_graph()?.nodes };
        for n in all.into_iter().filter(|n| n.state == State::Reported && n.kind == Kind::Item) {
            run.task().set(n.id, State::Done, Words { text: n.why, from_others: n.from_others, folders: n.folders })?;
        }
        crew.money.iter().for_each(|m| meter.draws_from(m.clone()));
        let wanted = Arc::new(Mutex::new(Wanted::of(run.task().view())?));
        Ok(Engine(Arc::new(Hall {
            wanted,
            told: Mutex::default(),
            known: Mutex::default(),
            care: Care::new(run.task().clone(), project, tells),
            refused: Mutex::new(run.task().refused()?),
            pool: Pool::new(&crew, run.task().id(), self.held.clone()),
            given: AtomicI64::new(0),
            goals: self.clone(),
            run,
            crew,
            meter,
            missed: Arc::default(),
            turn: Arc::default(),
            steers: Mutex::default(),
            addresses: Mutex::default(),
            at_items: Mutex::default(),
            wrote: Mutex::default(),
            next: AtomicU64::new(0),
            wish: Mutex::default(),
            wished: Notify::new(),
            is_over: AtomicBool::new(false),
        })))
    }
}

/// What came to its end.
enum Came {
    Planned(Round, Result<Planned, Fault>),
    Worked(Arc<Post>, NodeId, Result<Worked, Fault>),
    Looked(Looked),
    Checked(NodeId, Result<Option<Verdict>, Fault>),
}

/// Hears of changes from a thread of its own, since the line to the database blocks.
struct Ears {
    heard: mpsc::UnboundedReceiver<()>,
    ends: Arc<AtomicBool>,
}

impl Ears {
    fn new(task: &Task) -> Result<Ears, Error> {
        let (tell, heard) = mpsc::unbounded_channel();
        let (mut listener, id, ends) = (task.db().listen(CHANNEL)?, task.id().to_string(), Arc::new(AtomicBool::new(false)));
        let is_over = ends.clone();
        std::thread::spawn(move || {
            while !is_over.load(Ordering::SeqCst) {
                let is_ours = match listener.wait(Duration::from_secs(1)) {
                    Ok(Woken::By(which)) => which == id,
                    // What was said meanwhile is lost, so it is looked up.
                    Ok(Woken::Missed) => true,
                    Ok(Woken::Quiet) => false,
                    Err(_) => {
                        std::thread::sleep(Duration::from_secs(1));
                        false
                    }
                };
                if is_ours && tell.send(()).is_err() {
                    return;
                }
            }
        });
        Ok(Ears { heard, ends })
    }
}

impl Drop for Ears {
    fn drop(&mut self) {
        self.ends.store(true, Ordering::SeqCst);
    }
}

/// How often looks failed in the same way.
#[derive(Default)]
struct Brake {
    failed: String,
    times: u32,
    without_change: u32,
    unknown: u32,
}

/// How the work stands, for the loop.
struct Now {
    /// What the last look found missing, for the next round of the planner. And whether a round knows it already.
    missing: Option<Words>,
    is_told: bool,
    /// The items without a decision that the planner heard of last.
    stuck: Vec<(NodeId, String)>,
    /// What the planner said last.
    said: Words,
    brake: Brake,
    /// Which workers may not do an item, and why.
    kept: Kept,
    /// How often the model of the planner was away, and until when it waits.
    planner: (usize, Option<Instant>),
    /// How often the manager gave no clear answer about an item.
    unclear: HashMap<NodeId, u32>,
    /// The user heard that no worker is left without them.
    is_nobody_told: bool,
    /// A change that the planner doesn't know: the first and the last of them.
    changed: Option<(Instant, Instant)>,
    quiet_since: Instant,
    /// An item was done since the last look at the proofs.
    is_unlooked: bool,
}

/// For each item the workers that may not do it, by their place in [`Crew::workers`], with the reason.
pub(crate) type Kept = HashMap<NodeId, BTreeMap<usize, String>>;

/// When the work ends in whatever way, nothing of it goes on.
struct Closes(Arc<Hall>);

impl Drop for Closes {
    fn drop(&mut self) {
        self.0.stop_all();
        self.0.meter.closes();
        self.0.meter.clock.runs(false);
    }
}

impl Engine {
    pub fn task(&self) -> &Task {
        self.0.task()
    }

    /// The user ends the work. In another program, [`Task::stop`] does it, which is noticed within seconds.
    pub fn stop(&self) {
        self.wish(Wish::Stop);
    }

    /// The user wants a break. Each worker stops before its next call, and its item goes on in the same session later.
    pub fn pause(&self) {
        self.wish(Wish::Pause);
    }

    /// All workers, with what each does now.
    pub fn workers(&self) -> Vec<WorkerInfo> {
        self.0.pool.all()
    }

    /// The user wants this worker to take a break. A reply that is under way is broken off, and a call that runs already comes to its end. It keeps its
    /// item, and begins nothing more until they let it [go on](Self::resume_worker). The others work on.
    pub fn pause_worker(&self, number: usize) -> Result<WorkerInfo, String> {
        self.0.pool.hold(number, Some(Held::Paused))
    }

    /// The user wants no more of this worker. It ends at once, and its item goes to another one. It stays so until they let it go on, also if the
    /// goal is paused in between.
    pub fn stop_worker(&self, number: usize) -> Result<WorkerInfo, String> {
        self.0.pool.hold(number, Some(Held::Stopped))
    }

    /// The user lets a worker go on. One whose model could not be asked is tried again.
    pub fn resume_worker(&self, number: usize) -> Result<WorkerInfo, String> {
        self.0.pool.hold(number, None)
    }

    /// How many models on this computer work at once from now on. None that works already is stopped.
    pub fn set_local_at_once(&self, most: usize) {
        self.0.pool.local.set(most.max(1));
        self.0.pool.changed.notify_one();
    }

    fn wish(&self, wish: Wish) {
        {
            let mut now = locked(&self.0.wish);
            // A break doesn't take an end back.
            if *now != Some(Wish::Stop) {
                *now = Some(wish);
            }
        }
        self.0.pool.is_over(true);
        self.0.stop_all();
        self.0.wished.notify_waiters();
    }

    /// Works until the task ends, is paused, or isn't ours any more, and gives the report.
    ///
    /// If this is dropped, or fails since the database is away, the task counts as left behind, and waits for the user like after a crash.
    pub async fn work(&self) -> Result<Report, Error> {
        let hall = &self.0;
        let _closes = Closes(hall.clone());
        hall.meter.opens();
        hall.meter.clock.runs(true);
        let h = hall.clone();
        let mut ears = aside(move || Ears::new(h.task())).await?;
        hall.care.offers_limits(true).await;
        hall.care.looks_over().await;
        let now = Instant::now();
        let mut now = Now {
            stuck: vec![],
            missing: None,
            is_told: false,
            said: Words::default(),
            brake: Brake::default(),
            kept: Kept::new(),
            planner: (0, None),
            unclear: HashMap::new(),
            is_nobody_told: false,
            // The first round looks at all.
            changed: Some((now, now)),
            quiet_since: now,
            is_unlooked: false,
        };
        let mut work: FuturesUnordered<BoxFuture<'static, Came>> = FuturesUnordered::new();
        let end = loop {
            let end = self.runs(&mut now, &mut work, &mut ears).await;
            // What still runs is stopped in order, and what it has is saved.
            hall.is_over.store(true, Ordering::SeqCst);
            hall.pool.is_over(true);
            hall.stop_all();
            while work.next().await.is_some() {}
            let end = end?;
            if end != Some(End::OutOfBudget) || hall.meter.has_wrapped() || locked(&hall.wish).is_some() {
                break end;
            }
            hall.is_over.store(false, Ordering::SeqCst);
            hall.pool.is_over(false);
            let end = self.wraps_up(&mut now).await?;
            // The user can have looked at the goals meanwhile, or allowed more.
            if let Some(end) = self.at().await?.and_then(|at| at.end) {
                break Some(end);
            }
            if end != Some(End::OutOfBudget) || !hall.meter.goes_on().await? {
                break end;
            }
        };
        hall.meter.closes();
        hall.meter.clock.runs(false);
        self.over(end, &now).await
    }

    /// The loop. It gives how the task ends, or nothing if it goes on elsewhere or later.
    async fn runs(&self, now: &mut Now, work: &mut FuturesUnordered<BoxFuture<'static, Came>>, ears: &mut Ears) -> Result<Option<End>, Error> {
        let hall = &self.0;
        // Who is at work: the planner or a look, of which there is one at a time, and the items.
        let (mut plans, mut items, mut checks) = (false, Vec::<NodeId>::new(), Vec::<NodeId>::new());
        let mut rests = None;
        loop {
            match hall.meter.save().await {
                Ok(TaskState::Running) => {}
                // No model is asked before it is back.
                Err(Error::Away(_) | Error::Busy(_)) => {}
                _ => return Ok(None),
            }
            match *locked(&hall.wish) {
                Some(Wish::Stop) => return Ok(Some(End::Stopped)),
                Some(Wish::Pause) => return Ok(None),
                None => {}
            }
            if hall.meter.was_changed() {
                hall.care.tell("The budget was changed in the database while the agents worked, and not by you. A command can have done it. It was put back, \
                                so look at what they ran.", json!({}));
            }
            let looked = Instant::now();
            let at = self.at().await?;
            if let Some(end) = at.as_ref().and_then(|at| at.end.clone()) {
                return Ok(Some(end));
            }
            // Whoever works in the last round comes to an end, and what they did is looked at.
            let is_last = hall.meter.lacks_only_rounds();
            let looks_yet = at.as_ref().is_none_or(|at| (now.is_unlooked && at.open.is_empty()) || !at.reported.is_empty());
            if hall.meter.is_used_up() && !(is_last && (!work.is_empty() || looks_yet)) {
                return Ok(Some(End::OutOfBudget));
            }
            if let Some(at) = &at {
                let time = Instant::now();
                if at.news && !plans {
                    let last = Instant::now();
                    now.changed.get_or_insert((time, last));
                }
                // The planner first, since it may change what is to be done.
                let settled = now.changed.is_some_and(|(first, last)| time >= last + SETTLES || time >= first + AT_MOST) || (now.changed.is_some() && now.said.text.is_empty() && items.is_empty());
                let is_quiet = time >= now.quiet_since + hall.crew.quiet;
                let is_idle = at.open.is_empty() && items.is_empty() && at.reported.is_empty() && checks.is_empty();
                let may = !plans && now.planner.1.is_none_or(|t| time >= t);
                let waits_for_place = hall.crew.planner.local && !hall.pool.local.is_free() && hall.pool.has_elsewhere() && !items.is_empty();
                let round = match () {
                    _ if !may || is_last => None,
                    // The others go on until there is a place for it.
                    _ if waits_for_place && !is_quiet => None,
                    _ if settled => Some(Round::News),
                    _ if is_idle && now.changed.is_none() && now.missing.is_some() && !now.is_told => Some(Round::Missing),
                    _ if is_quiet && now.changed.is_none() && !is_idle && hall.pool.is_any_at_work() => Some(Round::Quiet),
                    _ => None,
                };
                if let Some(round) = round {
                    if hall.meter.begins_round().await? {
                        (plans, now.changed, now.quiet_since, now.planner.1) = (true, None, time, None);
                        let missing = now.missing.clone();
                        now.is_told |= missing.is_some();
                        let hall = hall.clone();
                        work.push(Box::pin(async move {
                            let done = crate::planner::plans(&hall, round, missing).await;
                            Came::Planned(round, done)
                        }));
                    }
                } else if may && is_idle && (now.changed.is_none() || is_last) {
                    let stuck = if is_last || mode::needs(&now.said.text).is_some() { vec![] } else { at.stuck.clone() };
                    if stuck != now.stuck {
                        // Dropped since, or some that nobody decided about: then it is too early for a look.
                        let all = stuck.iter().map(|(i, waits)| if waits.is_empty() { format!("#{i}") } else { format!("#{i} ({waits})") }).collect::<Vec<_>>().join(", ");
                        let text = format!("These items came to no end: {all}. Open each again with a better text, put another one in its place, or drop it with the reason. \
                                            One that waits can also get another `after` with the action change. Until then the proofs are not looked at.");
                        (now.missing, now.is_told) = ((!stuck.is_empty()).then(|| Words::from(text.as_str())), false);
                        now.stuck = stuck;
                        continue;
                    }
                    // The planner has nothing more in mind, so the proofs are looked for.
                    if now.is_told && !is_last && mode::needs(&now.said.text).is_none() {
                        let missing = now.missing.as_ref().map(|w| w.text.clone()).unwrap_or_default();
                        let text = format!("The planner knows of no more work, but a goal is still open. {}\n{}", short(now.said.text.trim(), WHY), missing);
                        return Ok(Some(End::NeedsUser(hall.reason(&text) + &self.unanswered())));
                    }
                    (plans, now.quiet_since, now.planner.1) = (true, time, None);
                    let (hall, said) = (hall.clone(), now.said.clone());
                    work.push(Box::pin(async move { Came::Looked(looks(&hall, &said).await) }));
                }
                // The manager looks at what was handed in, also while others work. Its own worker has to be gone, or it could still change something.
                if now.planner.1.is_none_or(|t| time >= t) {
                    let new: Vec<_> = at.reported.iter().filter(|i| !checks.contains(i) && !items.contains(i)).copied().take(hall.crew.at_once.saturating_sub(checks.len())).collect();
                    for item in new {
                        checks.push(item);
                        now.quiet_since = time;
                        let hall = hall.clone();
                        work.push(Box::pin(async move { Came::Checked(item, crate::manager::checks(&hall, item).await) }));
                    }
                }
                // Then the workers. While the planner thinks about news, no new item begins that it may be about to change. If it is away,
                // that can take long, and the plan holds. An item that was opened again while a worker is at it waits until that one is gone.
                let is_planned = now.changed.is_none() || waits_for_place || now.planner.1.is_some_and(|t| t > time);
                let may_do = |p: &Arc<Post>, i: &NodeId| !items.contains(i) && !now.kept.get(i).is_some_and(|k| k.contains_key(&p.hand));
                let free: Vec<_> = hall.pool.free().into_iter().filter(|p| at.open.iter().any(|i| may_do(p, i))).collect();
                if !plans && !is_last && is_planned && !free.is_empty() {
                    let open = at.open.iter().filter(|i| !items.contains(i)).copied().collect();
                    match crate::worker::takes(hall, free, open, &mut now.kept).await? {
                        crate::worker::Took::One { post, hand, claim, ready, picked } => {
                            if hall.meter.begins_round().await? {
                                items.push(claim.item());
                                hall.pool.takes(&post, claim.item());
                                now.quiet_since = time;
                                let (hall, item) = (hall.clone(), claim.item());
                                work.push(Box::pin(async move {
                                    crate::worker::notes(&hall, &claim, &hand, picked).await;
                                    let done = crate::worker::works(&hall, &post, &hand, claim.clone(), *ready).await;
                                    crate::worker::notes_end(&hall, &claim, &done).await;
                                    Came::Worked(post, item, done)
                                }));
                            } else {
                                give_back(claim).await?;
                            }
                            // There may be room for one more.
                            continue;
                        }
                        crate::worker::Took::None => {}
                    }
                }
                self.blocks_what_nobody_may_do(at, now).await?;
                let may = |i: &NodeId| hall.pool.is_any_left(|hand| !now.kept.get(i).is_some_and(|k| k.contains_key(&hand)));
                let is_stuck = work.is_empty() && !at.open.is_empty() && !at.open.iter().any(may);
                if is_stuck && !std::mem::replace(&mut now.is_nobody_told, true) {
                    let all: Vec<_> = hall.pool.all().iter().map(|w| w.to_string()).collect();
                    hall.care.tell(&format!("There is work, but no worker goes on without you:\n{}", all.join("\n")), json!({"offers": ["resume_worker"]}));
                }
                now.is_nobody_told &= is_stuck;
            }
            // While nobody works, such as when all models rest, no time goes by.
            rests = work.is_empty().then(|| rests.take().unwrap_or_else(|| Waits::new(&hall.meter.clock, false)));
            let next = self.next_time(now, looked);
            tokio::select! {
                Some(came) = work.next(), if !work.is_empty() => {
                    match &came {
                        Came::Planned(..) | Came::Looked(_) => plans = false,
                        Came::Checked(item, _) => checks.retain(|i| i != item),
                        Came::Worked(post, item, _) => {
                            items.retain(|i| i != item);
                            hall.pool.leaves(post);
                        }
                    }
                    if let Some(end) = self.came(now, came).await? {
                        return Ok(Some(end));
                    }
                }
                heard = ears.heard.recv() => {
                    if heard.is_none() {
                        tokio::time::sleep(SETTLES).await;
                    }
                    let time = Instant::now();
                    // What it was is looked up at the top. Those that came close behind are one with it.
                    if let Some((_, last)) = &mut now.changed {
                        *last = time;
                    }
                    while ears.heard.try_recv().is_ok() {}
                }
                () = hall.wished.notified() => {}
                () = hall.pool.changed.notified() => {}
                // The top says whether it really is, since the user can have given more just now.
                () = hall.meter.time_is_over() => {}
                () = tokio::time::sleep_until(next) => {}
            }
        }
    }

    /// When something is due without anyone saying so. What was due at the last look was dealt with then, or waits for something else.
    fn next_time(&self, now: &Now, looked: Instant) -> Instant {
        let time = Instant::now();
        let settles = now.changed.map(|(first, last)| (last + SETTLES).min(first + AT_MOST));
        let all = self.0.pool.next(looked).into_iter().chain(settles).chain(now.planner.1).chain([now.quiet_since + self.0.crew.quiet, time + LOOKS]);
        // Never at once again and again.
        all.filter(|t| *t > looked).min().unwrap_or(time).max(time + Duration::from_millis(20))
    }

    /// How the graph stands now. Nothing while the database is away.
    async fn at(&self) -> Result<Option<At>, Error> {
        let hall = self.0.clone();
        let looked = aside(move || {
            let task = hall.task();
            task.free_run_out()?;
            let graph = task.view().own_graph()?;
            let goals = || graph.nodes.iter().filter(|n| n.kind == Kind::Goal && n.state != State::Dropped);
            let end = if goals().next().is_none() {
                Some(End::Stopped)
            } else {
                goals().all(|g| g.state == State::Proven).then_some(End::Done)
            };
            let items = |state| graph.nodes.iter().filter(|n| n.kind == Kind::Item && n.state == state).map(|n| n.id).collect::<Vec<_>>();
            // Without a manager they count as soon as their worker is gone.
            let reported = if hall.crew.manager { items(State::Reported) } else { vec![] };
            let is_stuck = |n: &&Node| n.kind == Kind::Item && matches!(n.state, State::Blocked | State::OutOfSteps | State::Stopped);
            let mut stuck: Vec<_> = graph.nodes.iter().filter(is_stuck).map(|n| (n.id, String::new())).collect();
            let (open, waiting): (Vec<_>, Vec<_>) = items(State::Open).into_iter().map(|id| (id, graph.waits(id))).partition(|(_, w)| w.is_none());
            let open = open.into_iter().map(|(id, _)| id).collect();
            stuck.extend(waiting.into_iter().filter_map(|(id, waits)| Some((id, waits?))));
            Ok(At { end, open, reported, stuck, news: crate::planner::has_news(&task.news()?, hall.given.load(Ordering::SeqCst)) })
        });
        match looked.await {
            Ok(at) => Ok(Some(at)),
            Err(Error::Away(_) | Error::Busy(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Questions that nobody answered, for the user.
    fn unanswered(&self) -> String {
        let all = questions(&self.0.missed.all(), |q| q.to_string());
        if all.is_empty() { all } else { format!("\nNobody answered:\n{all}") }
    }

    /// What follows once something came to its end. It can be the end of the task.
    async fn came(&self, now: &mut Now, came: Came) -> Result<Option<End>, Error> {
        let hall = &self.0;
        now.quiet_since = Instant::now();
        match came {
            Came::Planned(round, Ok(planned)) => {
                now.planner = (0, None);
                // It can have changed what an item says.
                now.kept.clear();
                if round != Round::Quiet || !planned.answer.text.trim().is_empty() {
                    now.said = planned.answer;
                }
                if now.said.text.is_empty() {
                    now.said = "The planner said nothing.".into();
                }
            }
            Came::Planned(_, Err(fault)) => {
                // It did not hear what was new.
                now.changed = Some((Instant::now(), Instant::now()));
                now.is_told = false;
                return Ok(self.fails(now, fault));
            }
            Came::Worked(post, item, Ok(worked)) => {
                if worked != (Worked::Over { is_well: false }) {
                    hall.pool.is_well(post.hand);
                }
                now.brake.without_change = 0;
                now.is_unlooked = true;
                // There is something new to look at.
                (now.missing, now.is_told) = (None, false);
                now.stuck.clear();
                if let Worked::Lost = worked {
                    hall.care.tell(&format!("The worker at item {item} stopped, since the item was opened again, or its time ran out while the database was away. Another one goes on with it."), json!({"item": item.0}));
                }
                hall.care.looks_over().await;
            }
            Came::Worked(post, item, Err(fault)) => {
                hall.care.looks_over().await;
                return Ok(self.worker_fails(now, fault, &post, item));
            }
            Came::Looked(looked) => return Ok(self.looked(now, looked)),
            Came::Checked(item, came) => {
                let why = match came {
                    Ok(Some(Verdict::Unclear(why))) => {
                        now.planner = (0, None);
                        let times = now.unclear.entry(item).or_default();
                        *times += 1;
                        if *times < FAILURES {
                            return Ok(None);
                        }
                        format!("The manager gave no clear answer about it {times} times: {}", hall.reason(&why))
                    }
                    Ok(Some(Verdict::MayNotSee)) => "It was handed in, but it rests on folders that the manager may not see, so nobody could look at it. Clear \
                        them for its service, or work without a manager.".into(),
                    // It is about this item, and the others can still be looked at.
                    Err(Fault::NotForIt(why)) => format!("It was handed in, but the manager can't look at it to the end. {}", hall.reason(&why)),
                    Ok(Some(Verdict::Right | Verdict::Wrong(_)) | None) => {
                        now.planner = (0, None);
                        now.unclear.remove(&item);
                        return Ok(None);
                    }
                    Err(fault) => return Ok(self.fails(now, fault)),
                };
                now.unclear.remove(&item);
                let (h, text) = (hall.clone(), why.clone());
                match aside(move || h.task().gives_up(item, &text)).await {
                    Ok(true) => hall.care.tell(&format!("Item {item} doesn't count. {why}"), json!({"item": item.0})),
                    Ok(false) | Err(Error::Away(_) | Error::Busy(_)) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(None)
    }

    /// An item that no worker may do needs another plan. One whose model can't be asked any more counts as one that may not.
    async fn blocks_what_nobody_may_do(&self, at: &At, now: &Now) -> Result<(), Error> {
        let (hall, hands) = (&self.0, 0..self.0.crew.workers.len());
        let is_for_nobody = |k: &BTreeMap<usize, String>| hands.clone().all(|h| k.contains_key(&h) || !hall.pool.is_in(h));
        for (item, kept) in now.kept.iter().filter(|(i, k)| at.open.contains(i) && is_for_nobody(k)) {
            let (item, why) = (*item, kept.values().next_back().cloned().unwrap_or_default());
            let h = hall.clone();
            let done = aside(move || h.task().set(item, State::Blocked, format!("No worker may do this item: {}.", why.trim_end_matches('.'))));
            match done.await {
                // It is looked at again.
                Ok(_) | Err(Error::Away(_) | Error::Busy(_)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// The planner could not do its part. The work waits a while, and at last the user has to help.
    fn fails(&self, now: &mut Now, fault: Fault) -> Option<End> {
        let hall = &self.0;
        match fault {
            // It is noticed at the top.
            Fault::NoRoom | Fault::Stopped | Fault::Taken => None,
            Fault::Broken(why) | Fault::NotForIt(why) => Some(End::Blocked(hall.reason(&format!("The model can't be asked. {why}")))),
            Fault::Kept(why) => Some(End::NeedsUser(hall.reason(&why))),
            // Several that were on their way fail for the same reason, and that is one try.
            Fault::Away(_) if now.planner.1.is_some_and(|t| t > Instant::now()) => None,
            Fault::Away(why) => {
                let tries = now.planner.0;
                let Some(wait) = hall.crew.waits.get(tries).copied() else {
                    return Some(End::Blocked(hall.reason(&format!("The model can't be asked. {why}"))));
                };
                if tries == 0 {
                    let text = format!("A model can't be asked, so the work waits. It is tried again in {}. {}", in_words(wait), hall.reason(&why));
                    hall.care.tell(&text, json!({}));
                }
                now.planner = (tries + 1, Some(Instant::now() + wait));
                None
            }
        }
    }

    /// A worker could not do its part. Its item is open again, and others can do it. Only if none is left, the user has to help.
    fn worker_fails(&self, now: &mut Now, fault: Fault, post: &Post, item: NodeId) -> Option<End> {
        use crate::pool::Then;
        let (hall, hand) = (&self.0, post.hand);
        let others = (0..hall.crew.workers.len()).any(|h| h != hand && hall.pool.is_in(h));
        let (why, is_out, end) = match fault {
            // It is noticed at the top.
            Fault::NoRoom | Fault::Stopped | Fault::Taken => return None,
            Fault::NotForIt(why) => {
                hall.care.tell(&format!("A worker can't go on with item {item}, so it is for others. {}", hall.reason(&why)), json!({"item": item.0}));
                now.kept.entry(item).or_default().insert(hand, why.clone());
                if !hall.pool.is_kept(hand, &why) {
                    return None;
                }
                (why.clone(), true, End::Blocked(format!("No worker may go on. {why}")))
            }
            Fault::Broken(why) => (why.clone(), hall.pool.is_out(hand, &why), End::Blocked(format!("The model can't be asked. {why}"))),
            Fault::Kept(why) => (why.clone(), hall.pool.is_out(hand, &why), End::NeedsUser(why)),
            Fault::Away(why) => match hall.pool.is_away(hand, &why, &hall.crew.waits) {
                Then::Known => return None,
                Then::Waits { wait, is_new } => {
                    if is_new {
                        let what = if others { "its work goes to others" } else { "the work waits" };
                        let text = format!("A model can't be asked, so {what}. It is tried again in {}. {}", in_words(wait), hall.reason(&why));
                        hall.care.tell(&text, json!({"worker": post.number}));
                    }
                    return None;
                }
                Then::Out => (why.clone(), true, End::Blocked(format!("The model can't be asked. {why}"))),
            },
        };
        if !others {
            return Some(match end {
                End::Blocked(why) => End::Blocked(hall.reason(&why)),
                End::NeedsUser(why) => End::NeedsUser(hall.reason(&why)),
                end => end,
            });
        }
        if is_out {
            let text = format!("Worker {} gets no more items until you let it go on, and others do its work. {}", post.number, hall.reason(&why));
            hall.care.tell(&text, json!({"worker": post.number, "offers": ["resume_worker"]}));
        }
        None
    }

    /// What follows from a look at the proofs. That all is proven is seen at the top.
    fn looked(&self, now: &mut Now, looked: Looked) -> Option<End> {
        let hall = &self.0;
        now.is_unlooked &= matches!(looked, Looked::Unknown(_));
        let (words, is_again) = match looked {
            Looked::Reached => (Words::from("The proof ran, but a goal is still open."), true),
            Looked::NeedsUser(what) => {
                let said = mode::needs(&now.said.text).map(|n| hall.reason(n)).filter(|n| *n != what);
                let text = said.into_iter().chain([hall.reason(&what)]).collect::<Vec<_>>().join("\n");
                return Some(End::NeedsUser(text + &self.unanswered()));
            }
            Looked::Unknown(why) => {
                let wait = hall.crew.waits.get(now.brake.unknown as usize).copied();
                now.brake.unknown += 1;
                // The planner has nothing to do with it, so only the look comes again.
                let when = wait.map(|w| format!(" It is tried again in {}.", in_words(w))).unwrap_or_default();
                hall.care.tell(&format!("The proof of the goal could not be looked at: {}{when}", hall.reason(&why)), json!({}));
                let Some(wait) = wait else {
                    let text = format!("The proof could not be looked at {} times in a row, so nobody knows whether the goal is reached: {why}", now.brake.unknown);
                    return Some(End::Blocked(hall.reason(&text)));
                };
                now.planner.1 = Some(Instant::now() + wait);
                return None;
            }
            Looked::Not(words) => (words, false),
            Looked::NotAgain(words) => (words, true),
        };
        let b = &mut now.brake;
        let text = mode::without_times(&words.text);
        let is_same = b.times > 0 && b.failed == text;
        b.times = if is_same { b.times + 1 } else { 1 };
        b.without_change = if is_same || is_again { b.without_change + 1 } else { 1 };
        (b.failed, b.unknown) = (text, 0);
        if b.without_change >= FAILURES || b.times >= FAILURES_ALL_THE_SAME {
            let times = b.times.max(b.without_change);
            return Some(End::Blocked(hall.reason(&format!("The look at the goal failed {times} times in a row in the same way: {}", words.text))));
        }
        (now.missing, now.is_told) = (Some(words), false);
        None
    }

    /// One short round in which the planner saves where the work stands.
    async fn wraps_up(&self, now: &mut Now) -> Result<Option<End>, Error> {
        let hall = &self.0;
        hall.meter.wraps_up();
        match hall.meter.save().await {
            Ok(TaskState::Running) => {}
            Err(e @ (Error::Away(_) | Error::Busy(_))) => return Err(e),
            _ => return Ok(Some(End::OutOfBudget)),
        }
        let most = wrap_up_most(&hall.meter.budget());
        let plans = crate::planner::plans(hall, Round::Last, now.missing.clone());
        tokio::pin!(plans);
        let done = tokio::select! {
            done = &mut plans => Some(done),
            () = tokio::time::sleep(most) => None,
        };
        if done.is_none() {
            hall.stop_all();
        }
        if let Some(Ok(planned)) = done {
            now.said = planned.answer;
        }
        Ok(Some(if *locked(&hall.wish) == Some(Wish::Stop) { End::Stopped } else { End::OutOfBudget }))
    }

    /// Saves how it ended, and reads the report from what was saved.
    async fn over(&self, end: Option<End>, now: &Now) -> Result<Report, Error> {
        let hall = self.0.clone();
        let saved = hall.meter.save().await;
        let is_ours = match &saved {
            Ok(state) => !state.has_ended(),
            Err(Error::Away(_) | Error::Busy(_)) => true,
            Err(_) => false,
        };
        if is_ours {
            hall.care.looks_over().await;
        }
        let (said, wish) = (short(&now.said.text, SAID), *locked(&hall.wish));
        let more = match &end {
            Some(End::OutOfBudget | End::Blocked(_)) if now.is_unlooked => mode::UNLOOKED.into(),
            _ => String::new(),
        };
        aside(move || {
            if !is_ours {
                return hall.task().view().report();
            }
            let stopped = |wish| (wish == Some(Wish::Stop)).then_some(End::Stopped);
            let more = hall.meter.with_money(&end, more);
            let r = finish(&hall.run, &said, end.or(stopped(wish)).as_ref(), &more, wish == Some(Wish::Pause))?;
            // The end can have come while it was being paused.
            match stopped(*locked(&hall.wish)).filter(|_| !r.task.state.has_ended()) {
                Some(end) => finish(&hall.run, "", Some(&end), "", false),
                None => Ok(r),
            }
        })
        .await
    }
}

/// How the graph stands.
struct At {
    end: Option<End>,
    /// What a worker can begin now.
    open: Vec<NodeId>,
    /// Handed in, and the manager has to look at them.
    reported: Vec<NodeId>,
    /// Items that came to no end and that nobody decided about, and those that wait for something, with what for. While others work, that may still come.
    stuck: Vec<(NodeId, String)>,
    /// Something changed that the planner has not seen.
    news: bool,
}

async fn give_back(claim: Arc<Claim>) -> Result<(), Error> {
    aside(move || claim.end(Left::Open, "")).await
}

/// Looks for the proofs in a session of its own, which has the tools for the checks and asks no model but the one that judges. `said` is what the
/// planner said last.
async fn looks(hall: &Arc<Hall>, said: &Words) -> Looked {
    let judge = hall.crew.judge.as_ref().unwrap_or(&hall.crew.planner);
    let ready = match hall.ready(judge).await {
        Ok(ready) => ready,
        Err(fault) => return Looked::Unknown(format!("Who judges can't begin: {fault:?}")),
    };
    let (h, model, shows, folders) = (hall.clone(), ready.model.clone(), ready.prepared.shows.clone(), said.folders.clone());
    let sees = aside(move || {
        let tools = h.goals.tools(h.task().id(), Role::Checks, model)?;
        Ok(shows.into_iter().fold(tools, Tools::shows).may_see(&folders))
    });
    let words = said;
    let said = match sees.await {
        Ok(true) => said.text.clone(),
        // The user hears the words themselves. That it says to need them has to be judged all the same.
        Ok(false) if mode::needs(&said.text).is_some() => "NEEDS THE USER: What for is in a text that you may not see.".into(),
        Ok(false) => "What the planner said is in a text that you may not see.".into(),
        Err(e) => return Looked::Unknown(e.to_string()),
    };
    let said = said.as_str();
    let looks = Arc::new(AtLook { needs: mode::needs(said).map(String::from), said: words.clone(), ..AtLook::new(ready.prepared.shows.clone()) });
    if let Err(fault) = sits(hall, ready, "The look at the goals".into(), said, &looks).await {
        return Looked::Unknown(format!("The look came to no end: {fault:?}"));
    }
    let found = locked(&looks.found).take();
    found.unwrap_or_else(|| Looked::Unknown("The look came to no end.".into()))
}

/// Has the manager look at an item that was handed in, in a session of its own.
pub(crate) async fn looks_at(hall: &Arc<Hall>, item: HandedIn) -> Result<(Verdict, Option<String>), Fault> {
    let hand = &hall.crew.planner;
    let ready = hall.ready_for(hand, item.item.folders.clone()).await?;
    let who = format!("The manager ({}, about item {})", hand.name, item.item.id);
    let looks = Arc::new(AtLook { item: Some(item), ..AtLook::new(ready.prepared.shows.clone()) });
    sits(hall, ready, who, "It was handed in.", &looks).await?;
    let verdict = locked(&looks.verdict).take();
    match verdict {
        Some(Ok(verdict)) => Ok(verdict),
        Some(Err(No::Model(e))) => Err(hall.fault(e).await.of(&hand.name)),
        Some(Err(No::Database(e))) => Err(crate::planner::fault(e)),
        Some(Err(No::Unclear(why))) => Ok((Verdict::Unclear(why), None)),
        None if hall.is_over() => Err(Fault::Stopped),
        // Else it would begin at once again and again.
        None => Ok((Verdict::Unclear("The look ended without an answer.".into()), None)),
    }
}

/// A session that asks no model but the one that judges, and repeats what was `said`.
async fn sits(hall: &Arc<Hall>, ready: Ready, who: String, said: &str, looks: &Arc<AtLook>) -> Result<(), Fault> {
    if ready.is_here {
        ready.slot.has_place().await;
    }
    let said = said.to_string();
    let place = Place {
        who,
        counts: CountsAs::Judge(if looks.item.is_some() { "manager" } else { "judge" }.into()),
        tools: None,
        resume: None,
        looks: Some(looks.clone()),
        change: Box::new(move |c| {
            // The model that was made for it is the one that judges.
            let own = std::mem::replace(&mut c.model, Arc::new(Repeats(said)));
            // It repeats what the planner said, so it can't review a call either.
            if matches!(c.review, Some(Review::BySession)) {
                c.review = Some(Review::By(own.clone()));
            }
            c.judge = Some(own);
            (c.store, c.memory, c.summaries) = (None, None, None);
            c.off.push(Feature::Memory);
            // It runs what the workers wrote.
            c.plugins.extend(hall.crew.inside.as_ref().map(|i| i.checks.clone()));
        }),
        ready,
    };
    let mut seat = hall.seat(place).await?;
    seat.notices.send("Say what was said.");
    match seat.agent.go_on(&mut |_| {}).await {
        Ok(Ended::Stopped) => Err(Fault::Stopped),
        Ok(_) => Ok(()),
        Err(e) => Err(hall.fault(e).await),
    }
}
