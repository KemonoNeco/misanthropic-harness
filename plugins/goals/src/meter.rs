//! Keeps a task within its budget: it counts the rounds, the tokens of all models that its sessions ask, and the time that they work.
//!
//! - **One pot for all.** Each program that works on a task has a [`Meter`], and all agents of its sessions draw from that one. What each meter took is
//!   in the database as a sum of its own, so that programs add up and none undoes what another one wrote. The time of two programs that work side
//!   by side counts twice, and that of two agents in one program once.
//! - **Before a request goes out**, it has to fit into what all of them left, with the longest reply that it lets the model give. Room for
//!   it is taken in the same step in which that is looked up, so two can't take the same. Neither a crash nor a stop by another program makes
//!   a request look free.
//! - **At the end of the budget** there is one small sum of its own for the wrap-up, and nothing after that.
//! - **Time** runs while the agents work. It stands still while a question waits for the user and no agent does anything else.

use crate::graph::seconds;
use crate::pool::{placed, sends, Here, Slot, Using};
use crate::types::*;
use crate::{lock, mark, Error, Task};
use misan_database::Work;
use futures::future::BoxFuture;
use misan_harness::agent::wrap_up_time;
use misan_harness::decisions::Decider;
use misan_harness::guard::{decided_by, Answer, Approver, Case, Choice, Question, Secret, SecretAsk, Reviewer, Verdict, Why};
use misan_harness::model::{ErrorKind, Heard, Message, Model, ModelError, Reply, Request};
use misan_harness::tools::cut;
use misan_harness::used::{self, Used};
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

/// After this time without a word of a meter, its program is taken to be gone.
const LEASE: Duration = Duration::from_secs(60);
/// How often it is looked whether another program left some room.
const LOOKS: Duration = Duration::from_secs(1);

/// What one or several meters took.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Sum {
    rounds: u64,
    tokens: u64,
    time: Duration,
    /// Of requests that are under way: the most that they may take, and what is counted for them if nobody hears of them again.
    held: u64,
    foreseen: u64,
}

/// What a meter wants with a save.
#[derive(Clone, Copy)]
enum Want {
    Nothing,
    Round,
    /// Room for a request with this much input, a reply of at least this length, and the longest one that it names itself.
    Request { input: u64, least: u64, named: Option<u64>, is_last: bool },
}

#[derive(Clone, Copy)]
enum Got {
    Nothing,
    Round,
    /// It may take this at most, this is counted for it until it is over, and its reply gets this limit.
    Request { whole: u64, foreseen: u64, max_output: Option<u32> },
    /// There is no room now, but what is under way may leave some.
    Waits,
    UsedUp,
}

/// What the database says about a task that is worked on.
struct Kept {
    state: TaskState,
    budget: Budget,
    /// The budget was another one in the database, and nobody said so. It is put back.
    was_changed: bool,
    others: Sum,
    got: Got,
}

/// Who may write what was used, such as whoever has the task.
pub(crate) type Right = Box<dyn Fn(&mut Work) -> Result<(), Error> + Send + Sync>;

/// What all meters of a task took but this one.
fn others(w: &mut Work, task: TaskId, mine: &str) -> Result<Sum, Error> {
    let sql = "SELECT coalesce(sum(rounds), 0)::bigint, coalesce(sum(tokens), 0)::bigint, coalesce(sum(ms), 0)::bigint,
                   coalesce(sum(held), 0)::bigint, coalesce(sum(foreseen), 0)::bigint FROM goal_meters WHERE task = $1 AND id <> $2";
    let r = &w.rows(sql, &[&task.0, &mine])?[0];
    let n = |at: usize| r.get::<_, i64>(at).unsigned_abs();
    Ok(Sum { rounds: n(0), tokens: n(1), time: Duration::from_millis(n(2)), held: n(3), foreseen: n(4) })
}

/// The requests of these programs are over, though nobody says what they took. So what was foreseen counts. With `all`, of those too that
/// may still be there.
pub(crate) fn settle(w: &mut Work, task: TaskId, all: bool) -> Result<(), Error> {
    let sql = "UPDATE goal_meters SET tokens = tokens + foreseen, foreseen = 0, held = 0
               WHERE task = $1 AND held > 0 AND ($2 OR until < clock_timestamp())";
    w.run(sql, &[&task.0, &all]).map(drop)
}

/// The place that this gets in a budget of which all took this much.
fn grant(want: Want, budget: &Budget, all: Sum) -> Got {
    match want {
        Want::Nothing => Got::Nothing,
        Want::Round if all.rounds < u64::from(budget.rounds) => Got::Round,
        Want::Round => Got::UsedUp,
        Want::Request { input, least, named, is_last } => {
            let limit = if is_last { budget.tokens.saturating_add(wrap_up_tokens(budget)) } else { budget.tokens };
            let free = limit.saturating_sub(all.tokens).saturating_sub(all.held);
            if free < input.saturating_add(least) {
                return if all.held > 0 { Got::Waits } else { Got::UsedUp };
            }
            let longest = named.unwrap_or(LONGEST_REPLY);
            let (most, max_output) = if longest <= free - input {
                (longest, named.map(|n| u32::try_from(n).unwrap_or(u32::MAX)))
            } else {
                let most = named.unwrap_or(REPLY).min(free - input);
                (most, Some(u32::try_from(most).unwrap_or(u32::MAX)))
            };
            Got::Request { whole: input.saturating_add(most), foreseen: input.saturating_add(least), max_output }
        }
    }
}

/// Saves what a meter took, and gives it what it wants if there is room. The numbers are whole sums, so saying it twice changes nothing.
/// Of a task that has ended, nothing can change any more. Fails if the task isn't ours.
///
/// `ours` is the budget as it was known last. Each change by the user is noted, so one that isn't was made past the program, such as by a
/// command that gets at the database. `known` is what the others took at least, for the same reason.
fn spend(me: &Meter, mine: Sum, (wrapped, unwraps): (bool, bool), want: Want, ours: &Budget, known: Sum) -> Result<Kept, Error> {
    let (task, right, id) = (&me.task, &me.right, me.id.as_str());
    let whole = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
    task.db().work(|w| {
        right(w)?;
        let state = lock(w, task.id())?;
        if !state.has_ended() {
            settle(w, task.id(), false)?;
        }
        let now = others(w, task.id(), id)?;
        let others = Sum { rounds: now.rounds.max(known.rounds), tokens: now.tokens.max(known.tokens), time: now.time.max(known.time), ..now };
        let r = &w.rows("SELECT budget_rounds, budget_tokens, budget_seconds FROM goal_tasks WHERE id = $1", &[&task.id().0])?[0];
        let mut budget = Budget {
            rounds: r.get::<_, i64>(0).try_into().unwrap_or(u32::MAX),
            tokens: r.get::<_, i64>(1).unsigned_abs(),
            time: Duration::from_secs(r.get::<_, i64>(2).unsigned_abs()),
        };
        let sql = "SELECT words FROM goal_events WHERE task = $1 AND what = 'budget' ORDER BY id DESC LIMIT 1";
        let is_said = |r: &misan_database::Row| r.get::<_, &str>(0) == budget.to_string();
        let was_changed = budget != *ours && !w.rows(sql, &[&task.id().0])?.first().is_some_and(is_said);
        if was_changed {
            budget = *ours;
        }
        if state.has_ended() {
            return Ok(Kept { state, budget, was_changed, others, got: Got::Nothing });
        }
        if was_changed {
            let sql = "UPDATE goal_tasks SET budget_rounds = $2, budget_tokens = $3, budget_seconds = $4 WHERE id = $1";
            w.run(sql, &[&task.id().0, &i64::from(ours.rounds), &whole(ours.tokens), &seconds(ours.time)])?;
        }
        let all = Sum {
            rounds: others.rounds + mine.rounds,
            tokens: others.tokens.saturating_add(mine.tokens),
            time: others.time + mine.time,
            held: others.held.saturating_add(mine.held),
            foreseen: 0,
        };
        let got = if state == TaskState::Running { grant(want, &budget, all) } else { Got::Nothing };
        let mut mine = mine;
        match got {
            Got::Round => mine.rounds += 1,
            Got::Request { whole, foreseen, .. } => (mine.held, mine.foreseen) = (mine.held.saturating_add(whole), mine.foreseen.saturating_add(foreseen)),
            Got::Nothing | Got::Waits | Got::UsedUp => {}
        }
        let sql = "INSERT INTO goal_meters(id, task, rounds, tokens, ms, foreseen, held, until)
                   VALUES($1, $2, $3, $4, $5, $6, $7, clock_timestamp() + $8 * INTERVAL '1 second')
                   ON CONFLICT (id) DO UPDATE SET rounds = excluded.rounds, tokens = excluded.tokens, ms = excluded.ms,
                       foreseen = excluded.foreseen, held = excluded.held, until = excluded.until";
        let ms = i64::try_from(mine.time.as_millis()).unwrap_or(i64::MAX);
        w.run(sql, &[&id, &task.id().0, &whole(mine.rounds), &whole(mine.tokens), &ms, &whole(mine.foreseen), &whole(mine.held), &LEASE.as_secs_f64()])?;
        let tokens = others.tokens.saturating_add(others.foreseen).saturating_add(mine.tokens).saturating_add(mine.foreseen);
        let sql = "UPDATE goal_tasks SET rounds = $2, tokens = $3, seconds = $4, wrapped = (wrapped AND NOT $6) OR $5 WHERE id = $1";
        w.run(sql, &[&task.id().0, &whole(others.rounds + mine.rounds), &whole(tokens), &seconds(others.time + mine.time), &wrapped, &unwraps])?;
        Ok(Kept { state, budget, was_changed, others, got })
    })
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
pub(crate) struct Waits<'a>(&'a Clock, bool);

impl<'a> Waits<'a> {
    pub fn new(clock: &'a Clock, in_call: bool) -> Waits<'a> {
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
    /// What the other meters took, such as in other programs and before this one went on with the task.
    others: Sum,
    rounds: u64,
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
    /// The wrap-up counts for nothing, since the user allowed more after it.
    unwraps: bool,
}

impl Now {
    /// What came through here.
    fn own(&self) -> u64 {
        self.sessions.iter().fold(0, |all: u64, u| all.saturating_add(u.total())).max(self.counted)
    }

    fn tokens(&self) -> u64 {
        self.others.tokens.saturating_add(self.own())
    }
}

pub(crate) struct Meter {
    task: Task,
    right: Right,
    /// Of this one meter, in the database.
    id: String,
    pub clock: Clock,
    now: Mutex<Now>,
    /// Saves are written one after another, each with what is so then. So no older number follows a newer one.
    saving: Mutex<()>,
    freed: Notify,
    /// Somebody changed the budget past the program, and the user hasn't heard of it.
    was_changed: AtomicBool,
    /// The fourth part of the budget, if a model of this task costs money, and whether it is used up, as of the last save.
    money: Mutex<Option<Arc<dyn Money>>>,
    no_money: AtomicBool,
    /// What a request was told that the limit didn't let out.
    refused: Mutex<String>,
}

impl Meter {
    /// One for all sessions of a program that work on this task.
    pub fn new(task: Task, right: Right) -> Result<Meter, Error> {
        let (info, id) = (task.view().info()?, mark()?);
        let others = task.db().look(|w| others(w, task.id(), &id))?;
        let now = Now {
            room: Room::Closed,
            budget: info.budget,
            others,
            rounds: 0,
            wrapped: info.wrapped,
            counted: 0,
            sessions: vec![],
            under_way: 0,
            foreseen: 0,
            ratio: 1.0,
            is_used_up: false,
            unwraps: false,
        };
        let (clock, now, saving, freed) = (Clock::default(), Mutex::new(now), Mutex::default(), Notify::new());
        Ok(Meter { task, right, id, clock, now, saving, freed, was_changed: AtomicBool::new(false), money: Mutex::default(), no_money: AtomicBool::new(false), refused: Mutex::default() })
    }

    pub fn draws_from(&self, money: Arc<dyn Money>) {
        *locked(&self.money) = Some(money);
    }

    /// A session came to its end with this. If the limit in money kept its request back, the work is over, though a smaller one may still fit:
    /// else the same is tried again and again.
    pub fn hears(&self, e: &ModelError) {
        if locked(&self.money).is_some() && matches!(e.kind, ErrorKind::Rejected | ErrorKind::NotAllowed) && e.message.starts_with("Nothing was sent: ") {
            *locked(&self.refused) = e.message.clone();
            self.no_money.store(true, Ordering::SeqCst);
        }
    }

    /// Whether no request that costs money goes out any more, as of the last save.
    pub fn has_no_money(&self) -> bool {
        self.no_money.load(Ordering::SeqCst)
    }

    /// What more the user should know about this end, with the money first if that ended the work. It waits for the database.
    pub fn with_money(&self, end: &Option<End>, more: String) -> String {
        let is_it = *end == Some(End::OutOfBudget) && self.has_no_money();
        let money = locked(&self.money).clone().filter(|_| is_it).map(|m| format!("{NO_MONEY} {}. {}", m.say(), locked(&self.refused)).trim_end().to_string());
        money.into_iter().chain([more]).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n")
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

    /// After a wrap-up: whether the user allowed more meanwhile. Then the work goes on, and there is a new end of it to be summed up.
    pub async fn goes_on(self: &Arc<Self>) -> Result<bool, Error> {
        if self.save().await? != TaskState::Running || self.is_used_up() {
            return Ok(false);
        }
        {
            let mut now = locked(&self.now);
            (now.room, now.wrapped, now.unwraps) = (Room::Work, false, true);
        }
        let done = self.save().await;
        locked(&self.now).unwraps = false;
        Ok(done? == TaskState::Running)
    }

    /// No request goes out any more.
    pub fn closes(&self) {
        locked(&self.now).room = Room::Closed;
    }

    /// Takes one of the rounds. False if none is left. While the database is away it counts all the same, and is saved later.
    pub async fn begins_round(self: &Arc<Self>) -> Result<bool, Error> {
        match self.spends(Want::Round).await {
            Ok((_, Got::Round)) => Ok(true),
            Ok(_) => Ok(false),
            Err(Error::Away(_) | Error::Busy(_)) => {
                locked(&self.now).rounds += 1;
                Ok(true)
            }
            Err(e) => Err(e),
        }
    }

    pub fn budget(&self) -> Budget {
        locked(&self.now).budget
    }

    pub fn has_wrapped(&self) -> bool {
        locked(&self.now).wrapped
    }

    /// What all used, without what is under way.
    pub fn used(&self) -> Budget {
        let now = locked(&self.now);
        let rounds = u32::try_from(now.others.rounds.saturating_add(now.rounds)).unwrap_or(u32::MAX);
        Budget { rounds, tokens: now.tokens(), time: now.others.time + self.clock.worked() }
    }

    /// Whether somebody changed the budget past the program since this was asked last.
    pub fn was_changed(&self) -> bool {
        self.was_changed.swap(false, Ordering::SeqCst)
    }

    /// Whether nothing more can be done but to wrap up. A request can have found no room though a few tokens are left.
    pub fn is_used_up(&self) -> bool {
        let used = self.used();
        let now = locked(&self.now);
        now.is_used_up || self.has_no_money() || used.rounds >= now.budget.rounds || used.tokens >= now.budget.tokens || used.time >= now.budget.time
    }

    /// Whether only rounds are used up. Then what has begun can come to its end.
    pub fn lacks_only_rounds(&self) -> bool {
        let used = self.used();
        let now = locked(&self.now);
        !now.is_used_up && !self.has_no_money() && used.rounds >= now.budget.rounds && used.tokens < now.budget.tokens && used.time < now.budget.time
    }

    /// Returns once the time is over.
    pub async fn time_is_over(&self) {
        self.clock.reaches(|| {
            let now = locked(&self.now);
            now.budget.time.saturating_sub(now.others.time)
        }).await;
    }

    /// Saves what was used so far, with what is under way, and hears whether the budget or the state is another one now. No
    /// request goes out any more once the task isn't ours or doesn't run.
    pub async fn save(self: &Arc<Self>) -> Result<TaskState, Error> {
        Ok(self.spends(Want::Nothing).await?.0)
    }

    async fn spends(self: &Arc<Self>, want: Want) -> Result<(TaskState, Got), Error> {
        let me = self.clone();
        let save = move || {
            let _alone = locked(&me.saving);
            let money = locked(&me.money).clone().filter(|_| matches!(want, Want::Nothing));
            money.iter().for_each(|m| _ = me.no_money.fetch_or(m.is_used_up(), Ordering::SeqCst));
            let (mine, wrapped, ours, known) = {
                let now = locked(&me.now);
                let time = me.clock.worked();
                let mine = Sum { rounds: now.rounds, tokens: now.own(), time, held: now.under_way, foreseen: now.foreseen };
                (mine, (now.wrapped, now.unwraps), now.budget, now.others)
            };
            let kept = spend(&me, mine, wrapped, want, &ours, known);
            match &kept {
                Ok(k) => {
                    me.was_changed.fetch_or(k.was_changed, Ordering::SeqCst);
                    let mut now = locked(&me.now);
                    // More was allowed meanwhile.
                    now.is_used_up &= k.budget.tokens <= now.budget.tokens;
                    (now.budget, now.others) = (k.budget, k.others);
                    match k.got {
                        Got::Round => now.rounds += 1,
                        Got::Request { whole, foreseen, .. } => {
                            now.under_way = now.under_way.saturating_add(whole);
                            now.foreseen = now.foreseen.saturating_add(foreseen);
                        }
                        Got::UsedUp if matches!(want, Want::Request { .. }) => now.is_used_up = true,
                        Got::Nothing | Got::Waits | Got::UsedUp => {}
                    }
                    if k.state != TaskState::Running {
                        now.room = Room::Closed;
                    }
                }
                Err(Error::Away(_) | Error::Busy(_)) => {}
                Err(_) => me.closes(),
            }
            kept.map(|k| (k.state, k.got))
        };
        tokio::task::spawn_blocking(save).await.unwrap_or_else(|_| Err(Error::Other("What was used could not be saved.".into())))
    }

    /// A place for this request once there is one, and the longest reply that it may have. As long as others have the tokens, `slot` gives its place on
    /// this computer away with `here`. One of them can wait for just that.
    async fn take(self: &Arc<Self>, r: &Request<'_>, slot: Option<&Slot>, here: &mut Option<Using>) -> Result<(Place, Option<u32>), ModelError> {
        let no = |kind, why: &str| Err(ModelError { unread: true, ..ModelError::new(kind, why) });
        let estimated = of(r);
        loop {
            let freed = self.freed.notified();
            tokio::pin!(freed);
            // From here on nothing that ends is missed.
            freed.as_mut().enable();
            let (room, input) = {
                let now = locked(&self.now);
                (now.room, (estimated as f64 * now.ratio) as u64)
            };
            let least = match room {
                Room::Work => REPLY,
                Room::WrapUp => LAST_REPLY,
                // No other kind would do: trying again, or a shorter conversation, is of no use.
                Room::Closed => return no(ErrorKind::NotAllowed, "The work on this goal is over or waits for the user, so nothing was sent."),
            };
            let named = r.max_output.map(u64::from);
            let want = Want::Request { input, least: named.unwrap_or(least).min(least), named, is_last: room == Room::WrapUp };
            // On its own, so that whoever drops this while the database answers leaves nothing taken: the place is there to give it back.
            let me = self.clone();
            let taken = tokio::spawn(async move {
                let got = me.spends(want).await;
                got.map(|(state, got)| match got {
                    Got::Request { whole, foreseen, max_output } => {
                        let heard = AtomicUsize::new(0);
                        (state, got, Some((Place { meter: me, estimated, input, whole, foreseen, heard, took: Some(0) }, max_output)))
                    }
                    got => (state, got, None),
                })
            });
            match taken.await.unwrap_or_else(|_| Err(Error::Other("What was used could not be saved.".into()))) {
                Ok((_, _, Some(both))) => return Ok(both),
                Ok((_, Got::Waits, _)) => {
                    *here = None;
                    let _gives = slot.map(Slot::gives_place);
                    // What another program has under way says nothing here once it is over.
                    let _ = tokio::time::timeout(LOOKS, freed).await;
                }
                Ok((TaskState::Running, ..)) => return no(ErrorKind::NotAllowed, "The tokens for this goal are used up, so nothing was sent."),
                Ok((state, ..)) => return no(ErrorKind::NotAllowed, &format!("The goal doesn't run any more ({state}), so nothing was sent.")),
                Err(e @ (Error::Away(_) | Error::Busy(_))) => {
                    return no(ErrorKind::Connection, &format!("What this request takes can't be saved, so it was not sent. {e}"));
                }
                Err(e) => return no(ErrorKind::NotAllowed, &format!("Nothing was sent. {e}")),
            }
        }
    }
}

/// How the reason begins if the money ended the work.
pub(crate) const NO_MONEY: &str = "The money for this goal is used up:";

/// Whether this meter sent nothing, and not the model, a limit in money or the switch for local models, which say no in the same way.
pub(crate) fn is_no_room(e: &ModelError) -> bool {
    let own = ["The work on this goal is over", "The tokens for this goal are used up", "The goal doesn't run any more", "Nothing was sent. "];
    e.kind == ErrorKind::NotAllowed && own.iter().any(|t| e.message.starts_with(t))
}

/// A request that is under way. If it is dropped after it was sent, it counts as read, with what was heard of the reply.
struct Place {
    meter: Arc<Meter>,
    estimated: u64,
    input: u64,
    whole: u64,
    foreseen: u64,
    heard: AtomicUsize,
    /// What is known of what it took. Nothing before it was sent.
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
        now.under_way = now.under_way.saturating_sub(self.whole);
        now.foreseen = now.foreseen.saturating_sub(self.foreseen);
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

/// A model whose requests count for a task. A session of the engine has a slot too: none goes out while the user holds it, and one to a model on this
/// computer needs a place there.
pub(crate) struct Metered(pub Arc<dyn Model>, pub Arc<Meter>, pub Option<(Arc<Slot>, Here)>);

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
        Box::pin(async move {
            // Until it goes out, the session has nothing to count.
            used::waits();
            loop {
                let mut here = None;
                let (mut place, max_output) = match &self.2 {
                    None => self.1.take(&r, None, &mut here).await?,
                    Some((slot, is_here)) => {
                        slot.passes(&self.1.clock).await;
                        // The place on the computer first, so that nothing of the budget is taken for a request that waits for one. An order takes its
                        // place later, since only then it is known who is asked.
                        let is_here = *is_here == Here::Yes || (*is_here == Here::AsItSays && self.0.is_local());
                        if is_here {
                            here = Some(slot.uses().await);
                        }
                        if slot.is_held() {
                            continue;
                        }
                        let taken = tokio::select! {
                            taken = self.1.take(&r, Some(slot), &mut here) => taken?,
                            () = slot.is_held_now() => continue,
                        };
                        // Somebody else had it meanwhile. Whoever has one waits for no tokens, so it comes back.
                        if is_here && here.is_none() {
                            tokio::select! {
                                using = slot.uses() => here = Some(using),
                                () = slot.is_held_now() => continue,
                            }
                        }
                        // What was not sent takes nothing.
                        if slot.is_held() {
                            continue;
                        }
                        taken
                    }
                };
                // It goes out now.
                place.took = None;
                let is_order = matches!(&self.2, Some((_, Here::Each)));
                if !is_order {
                    used::goes_out();
                }
                let is_sent = Arc::new(AtomicBool::new(!is_order));
                let reply = {
                    let bytes = &place.heard;
                    let mut hear = |t: &str| {
                        bytes.fetch_add(t.len(), Ordering::Relaxed);
                        heard(t);
                    };
                    let _works = Requests::new(&self.1.clock);
                    let ask = self.0.reply(Request { max_output, ..r }, &mut hear);
                    let ask = sends(is_sent.clone(), async { if here.is_some() { placed(ask).await } else { ask.await } });
                    // The user can hold the worker while one of an order still waits for its place.
                    let is_held = async {
                        match &self.2 {
                            Some((slot, Here::Each)) => slot.is_held_now().await,
                            _ => std::future::pending().await,
                        }
                        if is_sent.load(Ordering::SeqCst) {
                            std::future::pending::<()>().await;
                        }
                    };
                    tokio::select! {
                        reply = ask => Some(reply),
                        () = is_held => None,
                    }
                };
                let Some(reply) = reply else {
                    place.took = Some(0);
                    continue;
                };
                place.ends(&reply);
                return reply;
            }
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
            decided_by(Decider::Rule, "budget of the goal");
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

/// One question. It counts as missed if nobody was there to answer. One that was taken back before is none: the user may have been about to.
struct Asked<'a>(&'a Missed, Option<String>);

impl Asked<'_> {
    fn answered(&mut self) {
        self.1 = None;
        // The user is there again.
        self.0.clear();
    }

    fn is_missed(&mut self) {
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
            if matches!(answer, Answer::Nobody) { asked.is_missed() } else { asked.answered() }
            answer
        })
    }

    fn choose<'a>(&'a self, all: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async move {
            let _waits = Waits::new(&self.meter.clock, false);
            let what = all.iter().map(|c| c.question.as_str()).collect::<Vec<_>>().join(" / ");
            let mut asked = Asked(&self.missed, Some(what));
            let answer = self.user.choose(all).await;
            if answer.is_none() { asked.is_missed() } else { asked.answered() }
            answer
        })
    }

    fn secret<'a>(&'a self, ask: &'a SecretAsk) -> BoxFuture<'a, Option<Secret>> {
        Box::pin(async move {
            // The terminal runs meanwhile.
            let _waits = Waits::new(&self.meter.clock, true);
            let mut asked = Asked(&self.missed, Some(format!("A password for {}: {}", ask.program, ask.what)));
            let answer = self.user.secret(ask).await;
            if answer.is_none() { asked.is_missed() } else { asked.answered() }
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

    /// Gives back what it says that it took, after a moment in which others ask too.
    struct Takes(u64);
    impl Model for Takes {
        fn name(&self) -> &str {
            "takes"
        }
        fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            let output = r.max_output.map_or(self.0, |m| self.0.min(m.into()));
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                Ok(Reply { usage: misan_harness::model::Usage { input: 100, output, cached: None }, ..Reply::default() })
            })
        }
    }

    fn task(place: &misan_database::Place, budget: Budget) -> (crate::Goals, TaskId) {
        let goals = crate::Goals::open(&misan_database::Database::open(place.clone()).unwrap()).unwrap();
        let new = NewTask {
            by: "a".into(), project: "/p".into(), title: "a".into(), goals: vec![("g".into(), Proof::Judged)], criteria: vec![], frozen: vec![], budget, reads: vec![], alone: false, outside: false, network: false,
        };
        (goals.clone(), goals.add(&new).unwrap())
    }

    /// As another program has one, with a line of its own.
    fn meter(place: &misan_database::Place, id: TaskId) -> Arc<Meter> {
        let goals = crate::Goals::open(&misan_database::Database::open(place.clone()).unwrap()).unwrap();
        let meter = Arc::new(Meter::new(goals.task(id, "m").unwrap().unwrap(), Box::new(|_| Ok(()))).unwrap());
        meter.opens();
        meter
    }

    async fn asks(meter: &Arc<Meter>, takes: u64) -> Result<Reply, ModelError> {
        let messages = [Message::User("x".repeat(300))];
        let request = Request { system: "", tools: &[], messages: &messages, max_output: Some(9_000) };
        Metered(Arc::new(Takes(takes)), meter.clone(), None).reply(request, &mut |_| {}).await
    }

    fn used(goals: &crate::Goals, id: TaskId) -> Budget {
        goals.task(id, "u").unwrap().unwrap().view().info().unwrap().used
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn several_programs_draw_from_one_budget_and_none_passes_it() {
        let dir = tempfile::tempdir().unwrap();
        let place = misan_database::testing::place(&dir.path().join("store"));
        let budget = Budget { rounds: 7, tokens: 100_000, time: Duration::from_secs(600) };
        let (goals, id) = task(&place, budget);
        let _running = goals.start_next(1).unwrap().unwrap();
        let meters: Vec<_> = (0..3).map(|_| meter(&place, id)).collect();
        // Each request fits by itself, and all of them together would take three times as much.
        let all = (0..36).map(|i| {
            let meter = meters[i % 3].clone();
            tokio::spawn(async move { asks(&meter, 9_000).await })
        });
        let done: Vec<_> = futures::future::join_all(all).await.into_iter().map(Result::unwrap).collect();
        let sum: u64 = done.iter().flatten().map(|r| r.usage.input + r.usage.output).sum();
        assert!(sum > 80_000 && sum <= budget.tokens, "{sum}");
        assert!(done.iter().filter_map(|r| r.as_ref().err()).all(|e| e.message.contains("used up")), "{done:?}");
        for m in &meters {
            m.save().await.unwrap();
        }
        assert_eq!(used(&goals, id).tokens, sum);
        // The rounds are of one pot too.
        let rounds = futures::future::join_all((0..12).map(|i| meters[i % 3].begins_round())).await;
        assert_eq!((rounds.into_iter().filter(|r| *r == Ok(true)).count(), used(&goals, id).rounds), (7, 7));
        // One more program begins with what all of these took.
        assert_eq!(meter(&place, id).used().tokens, sum);
    }

    /// A program that is gone in the middle of a request leaves what that may have taken as used, and its room to the others.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_program_that_is_gone_keeps_no_room_and_looks_not_free() {
        let dir = tempfile::tempdir().unwrap();
        let place = misan_database::testing::place(&dir.path().join("store"));
        let (goals, id) = task(&place, Budget { rounds: 9, tokens: 30_000, time: Duration::from_secs(600) });
        let _running = goals.start_next(1).unwrap().unwrap();
        let (gone, other) = (meter(&place, id), meter(&place, id));
        asks(&gone, 1_000).await.unwrap();
        let messages = [Message::User("x".repeat(300))];
        let request = Request { system: "", tools: &[], messages: &messages, max_output: Some(25_000) };
        std::mem::forget(gone.take(&request, None, &mut None).await.unwrap());
        assert_eq!(used(&goals, id).tokens, 1_100 + 100 + REPLY);
        // There is no room beside it as long as it can still be there.
        let waits = tokio::time::timeout(Duration::from_millis(1_500), asks(&other, 1_000)).await;
        assert!(waits.is_err());
        crate::Goals::open(&misan_database::Database::open(place.clone()).unwrap()).unwrap();
        misan_database::testing::beside(&place, "UPDATE goal_meters SET until = now() - INTERVAL '1 second' WHERE held > 0");
        asks(&other, 1_000).await.unwrap();
        other.save().await.unwrap();
        assert_eq!(used(&goals, id).tokens, 1_100 + 100 + REPLY + 1_100);
    }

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
