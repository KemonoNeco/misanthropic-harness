//! Keeps a task within its budget: it counts the tokens of all models that its sessions ask, and the time that they work.
//!
//! - **Before a request goes out**, it has to fit into what is left, with the longest reply that it lets the model give. What
//!   it may take is saved first, so neither a crash nor a stop by another program makes a request look free.
//! - **At the end of the budget** there is one small sum of its own for the wrap-up, and nothing after that.
//! - **Time** runs while the agent works. It stands still while a question waits for the user and no agent does anything else.

use crate::graph::seconds;
use crate::types::*;
use crate::{lock, Error, Running};
use futures::future::BoxFuture;
use misan_harness::agent::wrap_up_time;
use misan_harness::guard::{Answer, Approver, Case, Choice, Question, Reviewer, Verdict, Why};
use misan_harness::model::{ErrorKind, Heard, Message, Model, ModelError, Reply, Request};
use misan_harness::tools::cut;
use misan_harness::used::Used;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

/// How a text is counted before the service did, on the high side for most.
const BYTES_PER_TOKEN: u64 = 3;
const PICTURE: u64 = 1_500;
/// A request goes out if there is room for a reply of this many tokens. A reply that names no limit gets this one once little
/// is left.
const REPLY: u64 = 8_192;
/// The same in the wrap-up.
const LAST_REPLY: u64 = 2_000;
/// As long as no limit is named, a reply is taken to be no longer than this.
const LONGEST_REPLY: u64 = 128_000;
/// Questions that are told, and how much of each.
const QUESTIONS: usize = 10;
const QUESTION: usize = 500;

pub(crate) fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The tokens that the wrap-up may take on top of a budget: a tenth of it, but enough for a short one.
pub fn wrap_up_tokens(budget: &Budget) -> u64 {
    (budget.tokens / 10).max(20_000)
}

/// The same for its time.
pub fn wrap_up_most(budget: &Budget) -> Duration {
    wrap_up_time(budget.time)
}

/// What the database says about a task that is worked on.
pub(crate) struct Kept {
    pub state: TaskState,
    pub budget: Budget,
    /// The budget was another one in the database, and nobody said so. It is put back.
    pub was_changed: bool,
}

impl Running {
    /// Saves what was used, and whether the wrap-up was given. The numbers are whole sums, so saying it twice changes nothing.
    /// Of a task that has ended, nothing can change any more. Fails if the task isn't ours.
    ///
    /// `ours` is the budget as it was known last. Each change by the user is noted, so one that isn't was made past the program, such as by a
    /// command that gets at the database.
    pub(crate) fn spend(&self, used: &Budget, wrapped: bool, ours: &Budget) -> Result<Kept, Error> {
        let whole = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
        self.task().db().work(|w| {
            self.held.check(w)?;
            let state = lock(w, self.task().id())?;
            if !state.has_ended() {
                let sql = "UPDATE goal_tasks SET rounds = $2, tokens = $3, seconds = $4, wrapped = $5 WHERE id = $1";
                w.run(sql, &[&self.task().id().0, &i64::from(used.rounds), &whole(used.tokens), &seconds(used.time), &wrapped])?;
            }
            let sql = "SELECT budget_rounds, budget_tokens, budget_seconds FROM goal_tasks WHERE id = $1";
            let r = &w.rows(sql, &[&self.task().id().0])?[0];
            let budget = Budget {
                rounds: r.get::<_, i64>(0).try_into().unwrap_or(u32::MAX),
                tokens: r.get::<_, i64>(1).unsigned_abs(),
                time: Duration::from_secs(r.get::<_, i64>(2).unsigned_abs()),
            };
            let sql = "SELECT words FROM goal_events WHERE task = $1 AND what = 'budget' ORDER BY id DESC LIMIT 1";
            let is_said = |r: &misan_database::Row| r.get::<_, &str>(0) == budget.to_string();
            if budget == *ours || w.rows(sql, &[&self.task().id().0])?.first().is_some_and(is_said) {
                return Ok(Kept { state, budget, was_changed: false });
            }
            if !state.has_ended() {
                let sql = "UPDATE goal_tasks SET budget_rounds = $2, budget_tokens = $3, budget_seconds = $4 WHERE id = $1";
                w.run(sql, &[&self.task().id().0, &i64::from(ours.rounds), &whole(ours.tokens), &seconds(ours.time)])?;
            }
            Ok(Kept { state, budget: *ours, was_changed: true })
        })
    }
}

/// Measures how long the agent works.
#[derive(Default)]
pub(crate) struct Clock(Mutex<Times>);

#[derive(Default)]
struct Times {
    is_on: bool,
    /// Questions that wait for the user.
    waits: usize,
    /// Those of them about a call that ran already, whose agent counts as busy with it.
    waits_in_call: usize,
    /// Requests to models that are under way.
    requests: usize,
    /// The agents whose last call runs.
    busy: HashSet<u64>,
    since: Option<Instant>,
    sum: Duration,
}

impl Clock {
    fn change(&self, how: impl FnOnce(&mut Times)) {
        let mut t = locked(&self.0);
        if let Some(since) = t.since.take() {
            t.sum += since.elapsed();
        }
        how(&mut t);
        // One agent can have a question open while another one works.
        let works = t.waits == 0 || t.requests > 0 || t.busy.len() > t.waits_in_call;
        t.since = (t.is_on && works).then(Instant::now);
    }

    /// This agent has a call that runs, or none any more. One that got lost without a word counts on, so at worst a question takes
    /// time of the budget.
    pub fn is_busy(&self, agent: u64, is_busy: bool) {
        self.change(|t| {
            if is_busy { t.busy.insert(agent) } else { t.busy.remove(&agent) };
        });
    }

    /// No agent has a call that runs.
    pub fn all_rest(&self) {
        self.change(|t| t.busy.clear());
    }

    pub fn runs(&self, is_on: bool) {
        self.change(|t| t.is_on = is_on);
    }

    pub fn worked(&self) -> Duration {
        let t = locked(&self.0);
        t.sum + t.since.map_or(Duration::ZERO, |s| s.elapsed())
    }

    /// Returns once this was worked in all. The limit can change meanwhile.
    pub async fn reaches(&self, limit: impl Fn() -> Duration) {
        loop {
            let left = limit().saturating_sub(self.worked());
            if left.is_zero() {
                return;
            }
            tokio::time::sleep(left.min(Duration::from_secs(1))).await;
        }
    }
}

/// While a question waits. The second says whether it is about a call that ran.
struct Waits<'a>(&'a Clock, bool);

impl<'a> Waits<'a> {
    fn new(clock: &'a Clock, in_call: bool) -> Waits<'a> {
        clock.change(|t| (t.waits, t.waits_in_call) = (t.waits + 1, t.waits_in_call + usize::from(in_call)));
        Waits(clock, in_call)
    }
}

impl Drop for Waits<'_> {
    fn drop(&mut self) {
        self.0.change(|t| (t.waits, t.waits_in_call) = (t.waits - 1, t.waits_in_call - usize::from(self.1)));
    }
}

/// While a model is asked.
struct Requests<'a>(&'a Clock);

impl<'a> Requests<'a> {
    fn new(clock: &'a Clock) -> Requests<'a> {
        clock.change(|t| t.requests += 1);
        Requests(clock)
    }
}

impl Drop for Requests<'_> {
    fn drop(&mut self) {
        self.0.change(|t| t.requests -= 1);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Room {
    Work,
    /// Only what the wrap-up may take on top.
    WrapUp,
    /// The task has ended, waits, or isn't ours any more.
    Closed,
}

struct Now {
    room: Room,
    budget: Budget,
    /// What was used before this program went on with the task.
    before: Budget,
    rounds: u32,
    wrapped: bool,
    /// Of all requests that came through here and are over.
    counted: u64,
    /// What the sessions counted themselves. It has requests that don't come through here, such as those of a reviewer with a
    /// model of its own, but each a moment later.
    sessions: Vec<Used>,
    /// The most that the requests may take which are under way, and what is saved for them.
    under_way: u64,
    foreseen: u64,
    /// How many times more tokens a service counted than were estimated.
    ratio: f64,
    is_used_up: bool,
}

impl Now {
    fn tokens(&self) -> u64 {
        let theirs = self.sessions.iter().fold(0, |all: u64, u| all.saturating_add(u.total()));
        self.before.tokens.saturating_add(theirs.max(self.counted))
    }
}

pub(crate) struct Meter {
    run: Arc<Running>,
    pub clock: Clock,
    now: Mutex<Now>,
    /// Saves are written one after another, each with what is so then. So no older number follows a newer one.
    saving: Mutex<()>,
    freed: Notify,
    /// Somebody changed the budget past the program, and the user hasn't heard of it.
    was_changed: AtomicBool,
}

impl Meter {
    pub fn new(run: Arc<Running>, info: &TaskInfo) -> Meter {
        let now = Now {
            room: Room::Closed,
            budget: info.budget,
            before: info.used,
            rounds: info.used.rounds,
            wrapped: info.wrapped,
            counted: 0,
            sessions: vec![],
            under_way: 0,
            foreseen: 0,
            ratio: 1.0,
            is_used_up: false,
        };
        Meter { run, clock: Clock::default(), now: Mutex::new(now), saving: Mutex::default(), freed: Notify::new(), was_changed: AtomicBool::new(false) }
    }

    /// One more session works on the task. All of them share the budget.
    pub fn counts(&self, session: Used) {
        locked(&self.now).sessions.push(session);
    }

    /// Requests go out from now on.
    pub fn opens(&self) {
        locked(&self.now).room = Room::Work;
    }

    /// From now on, there is only what the wrap-up may take.
    pub fn wraps_up(&self) {
        let mut now = locked(&self.now);
        (now.room, now.wrapped) = (Room::WrapUp, true);
    }

    /// No request goes out any more.
    pub fn closes(&self) {
        locked(&self.now).room = Room::Closed;
    }

    pub fn begins_round(&self) {
        let mut now = locked(&self.now);
        now.rounds = now.rounds.saturating_add(1);
    }

    pub fn budget(&self) -> Budget {
        locked(&self.now).budget
    }

    pub fn has_wrapped(&self) -> bool {
        locked(&self.now).wrapped
    }

    /// What was used in all, without what is under way.
    pub fn used(&self) -> Budget {
        let now = locked(&self.now);
        Budget { rounds: now.rounds, tokens: now.tokens(), time: now.before.time + self.clock.worked() }
    }

    /// Whether somebody changed the budget past the program since this was asked last.
    pub fn was_changed(&self) -> bool {
        self.was_changed.swap(false, Ordering::SeqCst)
    }

    /// Whether nothing more can be done but to wrap up. A request can have found no room though a few tokens are left.
    pub fn is_used_up(&self) -> bool {
        let used = self.used();
        let now = locked(&self.now);
        now.is_used_up || used.rounds >= now.budget.rounds || used.tokens >= now.budget.tokens || used.time >= now.budget.time
    }

    /// Returns once the time is over.
    pub async fn time_is_over(&self) {
        self.clock.reaches(|| {
            let now = locked(&self.now);
            now.budget.time.saturating_sub(now.before.time)
        }).await;
    }

    /// Saves what was used so far, with what is under way, and hears whether the budget or the state is another one now. No
    /// request goes out any more once the task isn't ours or doesn't run.
    pub async fn save(self: &Arc<Self>) -> Result<TaskState, Error> {
        let me = self.clone();
        let save = move || {
            let _alone = locked(&me.saving);
            let (mut used, (wrapped, foreseen, ours)) = (me.used(), {
                let now = locked(&me.now);
                (now.wrapped, now.foreseen, now.budget)
            });
            used.tokens = used.tokens.saturating_add(foreseen);
            let kept = me.run.spend(&used, wrapped, &ours);
            match &kept {
                Ok(k) => {
                    me.was_changed.fetch_or(k.was_changed, Ordering::SeqCst);
                    let mut now = locked(&me.now);
                    // More was allowed meanwhile.
                    now.is_used_up &= k.budget.tokens <= now.budget.tokens;
                    now.budget = k.budget;
                    if k.state != TaskState::Running {
                        now.room = Room::Closed;
                    }
                }
                Err(Error::Away(_) | Error::Busy(_)) => {}
                Err(_) => me.closes(),
            }
            kept.map(|k| k.state)
        };
        tokio::task::spawn_blocking(save).await.unwrap_or_else(|_| Err(Error::Other("What was used could not be saved.".into())))
    }

    /// A place for this request, if there is one, and the longest reply that it may have.
    fn take(self: &Arc<Self>, r: &Request) -> Take {
        let mut now = locked(&self.now);
        let bytes = of(r);
        let input = (bytes as f64 * now.ratio) as u64;
        let (limit, least) = match now.room {
            Room::Work => (now.budget.tokens, REPLY),
            Room::WrapUp => (now.budget.tokens.saturating_add(wrap_up_tokens(&now.budget)), LAST_REPLY),
            Room::Closed => return Take::No("The work on this goal is over or waits for the user, so nothing was sent."),
        };
        let named = r.max_output.map(u64::from);
        let least = named.unwrap_or(least).min(least);
        let free = limit.saturating_sub(now.tokens()).saturating_sub(now.under_way);
        if free < input.saturating_add(least) {
            if now.under_way > 0 {
                return Take::Waits;
            }
            now.is_used_up = true;
            return Take::No("The tokens for this goal are used up, so nothing was sent.");
        }
        let longest = named.unwrap_or(LONGEST_REPLY);
        let (most, max_output) = if longest <= free - input {
            (longest, r.max_output)
        } else {
            let most = named.unwrap_or(REPLY).min(free - input);
            (most, Some(u32::try_from(most).unwrap_or(u32::MAX)))
        };
        let (whole, foreseen) = (input.saturating_add(most), input.saturating_add(least));
        now.under_way = now.under_way.saturating_add(whole);
        now.foreseen = now.foreseen.saturating_add(foreseen);
        let (meter, heard) = (self.clone(), AtomicUsize::new(0));
        Take::Has(Place { meter, estimated: bytes, input, whole, foreseen, heard, took: None }, max_output)
    }
}

enum Take {
    Has(Place, Option<u32>),
    /// Something else is under way, and may leave enough.
    Waits,
    No(&'static str),
}

/// A request that is under way. If it is dropped, it counts as read, with what was heard of the reply.
struct Place {
    meter: Arc<Meter>,
    estimated: u64,
    input: u64,
    whole: u64,
    foreseen: u64,
    heard: AtomicUsize,
    took: Option<u64>,
}

impl Place {
    fn ends(&mut self, how: &Result<Reply, ModelError>) {
        self.took = match how {
            Ok(r) => {
                if r.usage.input > self.estimated && self.estimated > 0 {
                    // Never more than a token for each byte.
                    let ratio = (r.usage.input as f64 / self.estimated as f64).min(BYTES_PER_TOKEN as f64);
                    let mut now = locked(&self.meter.now);
                    now.ratio = now.ratio.max(ratio);
                }
                // Services that don't count leave zeros.
                let input = if r.usage.input > 0 { r.usage.input } else { self.input };
                Some(input.saturating_add(if r.usage.output > 0 { r.usage.output } else { tokens(said(r)) }))
            }
            Err(e) => {
                let is_unread = e.unread || !e.may_pass() || e.kind == ErrorKind::RateLimit;
                (is_unread && self.heard.load(Ordering::Relaxed) == 0).then_some(0)
            }
        };
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let took = self.took.unwrap_or_else(|| self.input.saturating_add(tokens(self.heard.load(Ordering::Relaxed))));
        let mut now = locked(&self.meter.now);
        now.under_way -= self.whole;
        now.foreseen -= self.foreseen;
        now.counted = now.counted.saturating_add(took);
        drop(now);
        self.meter.freed.notify_waiters();
    }
}

fn tokens(bytes: usize) -> u64 {
    (bytes as u64).div_ceil(BYTES_PER_TOKEN)
}

fn said(r: &Reply) -> usize {
    r.text.len() + r.calls.iter().map(|c| c.name.len() + c.input.to_string().len()).sum::<usize>()
}

/// About how many tokens a request has.
fn of(r: &Request) -> u64 {
    let tools: usize = r.tools.iter().map(|t| t.name.len() + t.description.len() + t.schema.to_string().len()).sum();
    let mut pictures = 0;
    let of_one = |m: &Message| match m {
        Message::User(t) | Message::Note(t) => t.len(),
        // What the service gets back in its own form can hold more, such as what the model thought.
        Message::Assistant(r) => said(r).max(r.native.as_ref().map_or(0, |n| n.value.to_string().len())),
        Message::Results(all) => {
            pictures += all.iter().map(|r| r.images.len() as u64).sum::<u64>();
            all.iter().map(|r| r.text.len()).sum()
        }
    };
    let bytes = r.system.len() + tools + r.messages.iter().map(of_one).sum::<usize>();
    tokens(bytes) + pictures * PICTURE
}

/// A model whose requests count for a task.
pub(crate) struct Metered(pub Arc<dyn Model>, pub Arc<Meter>);

impl Model for Metered {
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
        let no = |kind, why: &str| Err(ModelError { unread: true, ..ModelError::new(kind, why) });
        Box::pin(async move {
            let (mut place, max_output) = loop {
                let freed = self.1.freed.notified();
                tokio::pin!(freed);
                // From here on nothing that ends is missed.
                freed.as_mut().enable();
                match self.1.take(&r) {
                    Take::Has(place, most) => break (place, most),
                    Take::Waits => freed.await,
                    // No other kind would do: trying again, or a shorter conversation, is of no use.
                    Take::No(why) => return no(ErrorKind::NotAllowed, why),
                }
            };
            let saved = self.1.save().await;
            if !matches!(saved, Ok(TaskState::Running)) {
                place.took = Some(0);
            }
            match saved {
                Ok(TaskState::Running) => {}
                Ok(state) => return no(ErrorKind::NotAllowed, &format!("The goal doesn't run any more ({state}), so nothing was sent.")),
                Err(e @ (Error::Away(_) | Error::Busy(_))) => {
                    return no(ErrorKind::Connection, &format!("What this request takes can't be saved, so it was not sent. {e}"));
                }
                Err(e) => return no(ErrorKind::NotAllowed, &format!("Nothing was sent. {e}")),
            }
            let bytes = &place.heard;
            let mut hear = |t: &str| {
                bytes.fetch_add(t.len(), Ordering::Relaxed);
                heard(t);
            };
            let _works = Requests::new(&self.1.clock);
            let reply = self.0.reply(Request { max_output, ..r }, &mut hear).await;
            place.ends(&reply);
            reply
        })
    }
}

/// A reviewer of the program's own. What it asks is counted by the session, but only here it is kept from asking more.
pub(crate) struct Reviews(pub Arc<dyn Reviewer>, pub Arc<Meter>);

impl Reviewer for Reviews {
    fn model(&self) -> String {
        self.0.model()
    }
    fn review<'a>(&'a self, case: &'a Case) -> BoxFuture<'a, Option<Verdict>> {
        let is_over = {
            let now = locked(&self.1.now);
            now.room != Room::Work || now.tokens() >= now.budget.tokens
        };
        if is_over {
            return Box::pin(async { Some(Verdict::Failed("The budget of the goal has no room for a review.".into())) });
        }
        self.0.review(case)
    }
}

/// The way to the user. It stops the clock while they think and nobody works, and remembers what nobody answered.
pub(crate) struct Asks {
    pub user: Arc<dyn Approver>,
    pub meter: Arc<Meter>,
    pub missed: Arc<Missed>,
}

/// What the user was asked and didn't answer.
#[derive(Default)]
pub(crate) struct Missed(Mutex<(Vec<String>, usize)>, AtomicBool);

impl Missed {
    pub fn all(&self) -> Vec<String> {
        let all = locked(&self.0);
        let more = (all.1 > 0).then(|| format!("[{} questions before these are left out]", all.1));
        more.into_iter().chain(all.0.iter().cloned()).collect()
    }
    pub fn clear(&self) {
        *locked(&self.0) = Default::default();
    }
    /// Whether there is one more since this was asked last.
    pub fn is_new(&self) -> bool {
        self.1.swap(false, Ordering::SeqCst)
    }
    fn add(&self, what: String) {
        self.1.store(true, Ordering::SeqCst);
        let mut all = locked(&self.0);
        all.0.retain(|q| *q != what);
        if all.0.len() == QUESTIONS {
            all.0.remove(0);
            all.1 += 1;
        }
        all.0.push(what);
    }
}

/// One question. Unless it was answered, it counts as missed, also if it was broken off.
struct Asked<'a>(&'a Missed, Option<String>);

impl Asked<'_> {
    fn answered(&mut self) {
        self.1 = None;
        // The user is there again.
        self.0.clear();
    }
}

impl Drop for Asked<'_> {
    fn drop(&mut self) {
        self.1.take().into_iter().for_each(|q| self.0.add(q));
    }
}

pub(crate) fn short(text: &str, most: usize) -> String {
    let kept = cut(text, most);
    if kept.len() == text.len() { text.into() } else { format!("{kept} [{} more bytes]", text.len() - kept.len()) }
}

impl Approver for Asks {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async move {
            let _waits = Waits::new(&self.meter.clock, q.why == Why::TextByOthers);
            let mut asked = Asked(&self.missed, Some(q.to_string()));
            let answer = self.user.ask(q).await;
            if !matches!(answer, Answer::Nobody) {
                asked.answered();
            }
            answer
        })
    }

    fn choose<'a>(&'a self, all: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async move {
            let _waits = Waits::new(&self.meter.clock, false);
            let what = all.iter().map(|c| c.question.as_str()).collect::<Vec<_>>().join(" / ");
            let mut asked = Asked(&self.missed, Some(what));
            let answer = self.user.choose(all).await;
            if answer.is_some() {
                asked.answered();
            }
            answer
        })
    }
}

/// These questions, as they are told. Keys are hidden before a text is cut, since a part of one is not recognised.
pub(crate) fn questions(all: &[String], hide: impl Fn(&str) -> String) -> String {
    all.iter().map(|q| format!("- {}", short(&hide(q), QUESTION))).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_stands_still_only_while_a_question_waits_and_nobody_works() {
        let clock = Clock::default();
        let runs = || {
            let before = clock.worked();
            std::thread::sleep(Duration::from_millis(5));
            clock.worked() > before
        };
        assert!(!runs());
        clock.runs(true);
        assert!(runs());
        let asks = Waits::new(&clock, false);
        assert!(!runs());
        let request = Requests::new(&clock);
        assert!(runs());
        drop(request);
        assert!(!runs());
        clock.is_busy(1, true);
        assert!(runs());
        clock.is_busy(1, false);
        assert!(!runs());
        drop(asks);
        // What the call of agent 1 brought is held back until the user has seen it, so that agent waits as well.
        clock.is_busy(1, true);
        let shows = Waits::new(&clock, true);
        assert!(!runs());
        clock.is_busy(2, true);
        assert!(runs());
        clock.all_rest();
        assert!(!runs());
        drop(shows);
        assert!(runs());
        clock.runs(false);
        assert!(!runs());
    }
}
