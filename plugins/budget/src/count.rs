//! What the models cost this month, in one text in the database for all programs of a home. The highest price of a request is
//! taken before it goes out and put right after it. If the program dies in between, the highest price stays.
//!
//! Earlier versions kept the count in the file `budget.json`. It is taken over once and stays as it is. If one of them counts
//! there later, neither count is whole any more, so nothing goes out until the user has moved that file away. What it had then is added.

use crate::price::{Money, Price};
use crate::purpose::{is_stuck, of_month, spent, text_name, News, Purpose, Purse};
use misan_database::{Database, Error, Shared};
use misan_harness::layers;
use misan_harness::model::Usage;
use misan_harness::settings::display;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The name of the count in the database.
const NAME: &str = "budget";
/// Where earlier versions kept it.
const OLD: &str = "budget.json";
/// How long to wait for an earlier version that uses the old file, which takes only a moment.
const PATIENCE: Duration = Duration::from_secs(2);
/// How long whoever gives up a request waits for the count. After that, it is put right beside them.
const GIVES_BACK: Duration = Duration::from_secs(2);
const DAY: u64 = 24 * 60 * 60;
/// How many months stay in the count.
const MONTHS: usize = 24;
/// At which share of the limit the user hears of it, in hundredths.
const WARN: u64 = 80;

type Clock = dyn Fn() -> SystemTime + Send + Sync;

/// The limit of a month and what was used of it. Programs that share a database share the count.
#[derive(Clone)]
pub struct Budget(Arc<Inner>);

struct Inner {
    db: Database,
    count: OnceLock<Shared>,
    /// The folder of the old file.
    old: PathBuf,
    limit: Money,
    utc_offset: i32,
    clock: Box<Clock>,
}

/// What one model did in a month.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Used {
    /// The service it is at.
    pub at: String,
    /// Requests whose tokens the service told, and what they cost.
    pub requests: u64,
    pub usage: Usage,
    /// The service said for one of them how much came from its cache. Older builds wrote a 0 there also if it never did, and don't write
    /// this.
    pub cache_told: bool,
    pub cost: Money,
    /// Requests that failed, were cut or are still open, so that nobody knows what they cost. They count at their highest
    /// price.
    pub unknown: u64,
    pub at_most: Money,
}

/// What the models did in a month, by their names.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Month {
    /// Such as 2026-12.
    pub month: String,
    pub limit: Money,
    pub models: BTreeMap<String, Used>,
    /// Why this is not all. Then nothing goes out that costs money.
    pub missing: Option<String>,
}

impl Month {
    /// What counts against the limit.
    pub fn spent(&self) -> Money {
        spent(&self.models)
    }
}

impl fmt::Display for Month {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}: {} of {}", self.month, self.spent(), self.limit)?;
        list(&self.models, f)?;
        self.missing.iter().try_for_each(|why| write!(f, "\n{why}"))
    }
}

/// One line for each model.
pub(crate) fn list(models: &BTreeMap<String, Used>, f: &mut fmt::Formatter) -> fmt::Result {
    for (name, u) in models {
        write!(f, "\n- {name} ({}): {} for {} requests, ", u.at, u.cost, u.requests)?;
        match u.usage.cached.filter(|c| *c > 0 || u.cache_told).map(|c| c.min(u.usage.input)) {
            Some(cached) => write!(f, "{} tokens in, {cached} from the cache", u.usage.input - cached)?,
            None => write!(f, "{} tokens in, not known how many from the cache", u.usage.input)?,
        }
        write!(f, ", {} out", u.usage.output)?;
        if u.unknown > 0 {
            write!(f, ". At most {} more for {} requests whose cost is not known", u.at_most, u.unknown)?;
        }
    }
    Ok(())
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct State {
    /// By month, and then by model.
    months: BTreeMap<String, OfMonth>,
    /// Requests that went out, or are about to.
    open: BTreeMap<u64, Open>,
    next: u64,
    /// The SHA-256 of the old file as far as it is in this count, if there was one.
    old: Option<String>,
    /// What it had then. Nothing if it was gone since, as another one that comes in its place begins anew.
    known: Seen,
    /// What an earlier version made of it later, when that was last looked at. It is not in this count yet.
    later: Option<(String, Seen)>,
}

/// What an old file had.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
struct Seen {
    /// Grows with each request.
    next: u64,
    /// With the requests that were open.
    months: BTreeMap<String, BTreeMap<String, Used>>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct OfMonth {
    models: BTreeMap<String, Used>,
    /// The user heard that most of it is used up.
    told: bool,
    /// For which limit that was. Nothing if an earlier version said it.
    #[serde(skip_serializing_if = "Option::is_none")]
    told_for: Option<Money>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Open {
    month: String,
    pub model: String,
    pub at: String,
    pub price: Money,
    pub since: u64,
}

pub(crate) fn used<'a>(models: &'a mut BTreeMap<String, Used>, model: &str, at: &str) -> &'a mut Used {
    let used = models.entry(model.into()).or_default();
    if used.at != at {
        used.at = at.into();
    }
    used
}

/// Counts a request at its highest price for good.
pub(crate) fn keep(used: &mut Used, price: Money) {
    used.unknown += 1;
    used.at_most = used.at_most.plus(price);
}

impl Used {
    /// What came on top of this. Something that was open and cost less in the end counts for more here, which is the safe side.
    fn since(&self, before: &Used) -> Used {
        let less = u64::saturating_sub;
        let (is, was) = (self.usage, before.usage);
        let cached = is.cached.map(|c| less(c, was.cached.unwrap_or(0)));
        Used {
            at: self.at.clone(),
            requests: less(self.requests, before.requests),
            usage: Usage { input: less(is.input, was.input), cached, output: less(is.output, was.output) },
            cache_told: self.cache_told,
            cost: self.cost.minus(before.cost),
            unknown: less(self.unknown, before.unknown),
            at_most: self.at_most.minus(before.at_most),
        }
    }
}

impl Seen {
    /// What came on top of what was known.
    fn since(&self, before: &Seen) -> Vec<(&String, &String, Used)> {
        let (mut all, none) = (vec![], Used::default());
        for (month, models) in &self.months {
            let was = before.months.get(month);
            all.extend(models.iter().map(|(model, used)| (month, model, used.since(was.and_then(|m| m.get(model)).unwrap_or(&none)))));
        }
        all
    }
}

impl State {
    /// All that it has, for later.
    fn seen(&self) -> Seen {
        let names = self.months.keys().chain(self.open.values().map(|o| &o.month));
        Seen { next: self.next, months: names.map(|m| (m.clone(), self.month(m, Money::default()).models)).collect() }
    }

    /// Adds what an earlier version counted later.
    fn add_later(&mut self) {
        let Some((sum, later)) = self.later.take() else { return };
        for (month, model, more) in later.since(&std::mem::take(&mut self.known)) {
            let used = used(&mut self.months.entry(month.clone()).or_default().models, model, &more.at);
            used.requests = used.requests.saturating_add(more.requests);
            used.usage.input = used.usage.input.saturating_add(more.usage.input);
            used.usage.output = used.usage.output.saturating_add(more.usage.output);
            if let Some(cached) = more.usage.cached {
                used.usage.cached = Some(used.usage.cached.unwrap_or(0).saturating_add(cached));
            }
            used.cache_told |= more.cache_told;
            used.unknown = used.unknown.saturating_add(more.unknown);
            (used.cost, used.at_most) = (used.cost.plus(more.cost), used.at_most.plus(more.at_most));
        }
        (self.old, self.known) = (Some(sum), later);
    }

    fn used(&mut self, o: &Open) -> &mut Used {
        used(&mut self.months.entry(o.month.clone()).or_default().models, &o.model, &o.at)
    }

    /// A text for the user if most of the limit is used up, once a month. Open requests don't count yet, since most of them will
    /// cost far less than what was taken for them.
    fn warning(&mut self, month: &str, limit: Money, hears: bool) -> Option<String> {
        let of = self.months.get_mut(month)?;
        let sum = |price: fn(&Used) -> Money| of.models.values().map(price).sum::<Money>();
        let (spent, guessed) = (sum(|u| u.cost.plus(u.at_most)), sum(|u| u.at_most));
        // A higher limit is another one, and most of that can be used up later.
        // Told is only what somebody hears.
        if !hears || !spent.reaches(WARN, limit) || of.told && of.told_for.is_none_or(|l| limit <= l) {
            return None;
        }
        (of.told, of.told_for) = (true, Some(limit));
        let guess = match guessed.is_zero() {
            true => String::new(),
            false => format!(" {guessed} of that is the highest price of requests whose cost is not known."),
        };
        Some(format!("{spent} of the {limit} for {month} are used up.{guess} At {limit}, no request goes out that costs money."))
    }

    fn month(&self, month: &str, limit: Money) -> Month {
        let mut models = self.months.get(month).map(|m| m.models.clone()).unwrap_or_default();
        for o in self.open.values().filter(|o| o.month == month) {
            keep(used(&mut models, &o.model, &o.at), o.price);
        }
        Month { month: month.into(), limit, models, missing: None }
    }
}

/// Why no price could be taken, so that the request must not go out.
#[derive(Debug, Deserialize, PartialEq, Serialize)]
pub(crate) enum No {
    /// It could cost this much, and only so much is left.
    Limit { price: Money, left: Money },
    /// Too little is left for its purpose or of the month.
    Out { why: String, news: News },
    /// The same, but only until requests end that are under way.
    Busy(String),
    Failed(String),
}

impl Budget {
    /// `old` is the folder in which earlier versions kept the count. It must not lie in a project, and neither must the database.
    /// `utc_offset` says how many minutes the user's clock is ahead of UTC, since a month ends when it does for the user.
    ///
    /// If the count can't be read or taken over, that is no error here. Then nothing goes out that costs money, and each request
    /// tries again.
    pub fn open(db: &Database, old: &Path, limit: Money, utc_offset: i32) -> io::Result<Budget> {
        Budget::with_clock(db, old, limit, utc_offset, SystemTime::now)
    }

    /// With a clock of its own, for tests.
    pub fn with_clock(
        db: &Database,
        old: &Path,
        limit: Money,
        utc_offset: i32,
        clock: impl Fn() -> SystemTime + Send + Sync + 'static,
    ) -> io::Result<Budget> {
        let (db, old) = (db.clone(), std::path::absolute(old)?);
        let inner = Inner { db, count: OnceLock::new(), old, limit, utc_offset, clock: Box::new(clock) };
        // So early that an earlier version that counts from now on is noticed. Why it fails, the first request tells.
        let _ = inner.count();
        Ok(Budget(Arc::new(inner)))
    }

    /// The limit that is proposed to the user.
    pub const DEFAULT: Money = Money::dollars(50);

    /// Where earlier versions kept the count. It may not be there.
    pub fn old_folder(&self) -> &Path {
        &self.0.old
    }

    /// Where our own server keeps it.
    pub fn server(&self) -> Option<&Path> {
        self.0.db.folder()
    }

    pub fn limit(&self) -> Money {
        self.0.limit
    }

    /// What each model cost this month.
    pub fn this_month(&self) -> Result<Month, String> {
        self.month(&self.now())
    }

    /// The same for another month, such as 2026-11.
    pub fn month(&self, month: &str) -> Result<Month, String> {
        // First, since what is missing can be in the count after it.
        let missing = self.0.change(None, |s, _| self.0.look(s, month))?;
        let state = state(&self.0.count().and_then(Shared::read).map_err(cant)?).map_err(cant)?;
        Ok(Month { missing, ..state.month(month, self.0.limit) })
    }

    /// The month in which the user is.
    fn now(&self) -> String {
        let mut day = layers::day((self.0.clock)(), self.0.utc_offset);
        day.truncate(7);
        day
    }

    /// Sets how much may be spent for a purpose, such as a goal. What was spent for it so far stays. The limit of the month holds too, and
    /// with `None` it is the only one. As long as nothing was set, nothing goes out for the purpose, so that none is without a limit by
    /// mistake. This is for the user to say, never for an agent. It waits for the database.
    pub fn limit_for(&self, purpose: &str, limit: impl Into<Option<Money>>) -> Result<(), String> {
        let (name, limit) = (text_name(purpose)?, limit.into());
        let set = |before: &str| {
            let mut purse = Purse::read(before)?;
            purse.set(limit);
            let after = purse.text()?;
            Ok(((after != before).then_some(after), String::new()))
        };
        let count = self.0.db.shared(&name, || Purse::new(limit).text());
        count.and_then(|c| c.change(set)).map(|_| ()).map_err(cant)
    }

    /// What was spent for a purpose, or nothing if it never had a limit. It waits for the database.
    pub fn purpose(&self, purpose: &str) -> Result<Option<Purpose>, String> {
        let mut is_there = true;
        let none = || {
            is_there = false;
            Err(Error::Other("It has no limit.".into()))
        };
        let purse = self.0.db.shared(&text_name(purpose)?, none).and_then(|c| c.read());
        // If the line broke, another program can have set it before the second try.
        if !is_there && purse.is_err() {
            return Ok(None);
        }
        let month = of_month(&self.now(), self.0.limit);
        purse.and_then(|t| Purse::read(&t)).map(|p| Some(p.show(purpose, &month))).map_err(cant)
    }

    /// Sets the limit for one purpose, and counts for it what was spent for another, such as for a goal what was asked before there was one. Both
    /// happens or nothing, and until then nothing goes out for the first. The other one can spend nothing after that. The month has it all the same, and what is still under way stays at its highest price. Twice is
    /// the same as once. It waits for the database.
    pub fn moves(&self, from: &str, to: &str, limit: impl Into<Option<Money>>) -> Result<(), String> {
        let limit = limit.into();
        let (first, other) = (text_name(from)?, text_name(to)?);
        let none = || Err(Error::Other(format!("Nothing is counted for {from}.")));
        let step = |before: &str, its: Option<&str>| {
            let missing = || Error::Other(format!("No limit is set for {to}."));
            let (mut old, mut new) = (Purse::read(before)?, Purse::read(its.ok_or_else(missing)?)?);
            new.takes(&mut old);
            new.set(limit);
            Ok((Some(old.text()?), Some(new.text()?), String::new()))
        };
        let old = self.0.db.shared(&first, none).map_err(cant)?;
        if first == other {
            return Err(format!("What was spent for {to} counts for it already."));
        }
        // It has to be there for that step, and may not spend before.
        self.0.db.shared(&other, || Purse::new(Some(Money::default())).text()).map_err(cant)?;
        Ok(old).and_then(|c| c.change_two(&other, step)).map(|_| ()).map_err(cant)
    }

    /// Takes the highest price of a request. It goes back if the request does not go out after all. Also gives a text for the user
    /// if most of the limit is used up by what went before.
    pub(crate) fn reserve(&self, hears: bool, model: &str, at: &str, price: Money) -> (Option<String>, Result<Reserved, No>) {
        self.take(None, hears, model, at, price)
    }

    /// The same for a purpose, from its limit and that of the month in one step. `hears` says whether the user can be told something.
    pub(crate) fn reserve_for(
        &self, purpose: &str, hears: bool, model: &str, at: &str, price: Money,
    ) -> (Option<String>, Result<Reserved, No>) {
        self.take(Some(purpose), hears, model, at, price)
    }

    fn take(
        &self, purpose: Option<&str>, hears: bool, model: &str, at: &str, price: Money,
    ) -> (Option<String>, Result<Reserved, No>) {
        let (month, now, limit) = (self.now(), seconds((self.0.clock)()), self.0.limit);
        let taken = self.0.change(purpose, |s, mut purse| {
            if let Some(why) = self.0.look(s, &month) {
                return (None, Err(No::Failed(why)));
            }
            // No request takes a day. The program that sent these is gone, or the turn was stopped.
            let before = now.saturating_sub(DAY);
            let old: Vec<_> = s.open.iter().filter(|(_, o)| o.since < before).map(|(id, _)| *id).collect();
            old.iter().filter_map(|id| s.open.remove(id)).collect::<Vec<_>>().into_iter().for_each(|o| keep(s.used(&o), o.price));
            if let Some(p) = &mut purse {
                p.close_old(before);
            }
            while s.months.len() > MONTHS {
                s.months.pop_first();
            }
            let warning = s.warning(&month, limit, hears);
            let left = limit.minus(s.month(&month, limit).spent());
            if let Some(name) = purpose {
                let Some(p) = &mut purse else {
                    let why = format!("no limit is set for {name}, so nothing is sent for it that costs money.");
                    return (warning, Err(No::Out { why, news: News::Nothing }));
                };
                // Without what is under way, since most of that will cost far less than what was taken for it.
                let stuck = |o: &&Open| is_stuck(o.since, now);
                let of_this = |o: &&Open| o.month == month;
                let stuck_month: Money = s.open.values().filter(of_this).filter(stuck).map(|o| o.price).sum();
                let left_month = limit.minus(s.months.get(&month).map(|m| spent(&m.models)).unwrap_or_default()).minus(stuck_month);
                let own = p.limit.map(|l| (l.minus(spent(&p.models)).minus(p.open.values().filter(stuck).map(|o| o.price).sum()), l));
                let open: Money = p.open.values().filter(|o| !stuck(o)).map(|o| o.price).sum();
                let out = if let Some((left, limit)) = own.filter(|(left, limit)| limit.is_zero() || price > *left) {
                    Some((None, left, limit, name))
                } else if price > left_month {
                    Some((Some(of_month(&month, limit)), left_month, limit, month.as_str()))
                } else {
                    None
                };
                if let Some((which, left, limit, of)) = out {
                    let why = format!("the next request for {name} can cost {price}, and {left} are left of the {limit} for {of}.");
                    return (warning, Err(No::Out { why, news: p.is_out(price, which, hears) }));
                }
                if own.is_some_and(|(own, _)| price > own.minus(open)) || price > left {
                    let why = format!("this request can cost {price}, and requests that are still under way could use up what is left for {name}.");
                    return (warning, Err(No::Busy(why)));
                }
                p.goes_out(price);
                // In both counts it is the same number, and here none is used again.
                s.next = s.next.max(p.last);
                p.last = s.next + 1;
            }
            if price > left {
                return (warning, Err(No::Limit { price, left }));
            }
            s.next += 1;
            let open = || Open { month: month.clone(), model: model.into(), at: at.into(), price, since: now };
            s.open.insert(s.next, open());
            if let Some(p) = purse {
                p.open.insert(s.next, open());
            }
            (warning, Ok(s.next))
        });
        // If the answer got lost, the price can be taken all the same, which is the safe side.
        let (warning, id) = taken.unwrap_or_else(|why| (None, Err(No::Failed(why))));
        (warning, id.map(|id| Reserved { budget: self.clone(), purpose: purpose.map(String::from), id, sent: false, over: false }))
    }
}

fn add(used: &mut Used, usage: Usage, cost: Money) {
    used.requests += 1;
    used.usage.input = used.usage.input.saturating_add(usage.input);
    // What is known to come from the cache. The rest was charged as new. It stays not known until the service says a number.
    if let Some(cached) = usage.cached {
        used.usage.cached = Some(used.usage.cached.unwrap_or(0).saturating_add(cached));
        used.cache_told = true;
    }
    used.usage.output = used.usage.output.saturating_add(usage.output);
    used.cost = used.cost.plus(cost);
}

/// Adds all that another count has.
pub(crate) fn add_all(used: &mut Used, more: &Used) {
    used.requests = used.requests.saturating_add(more.requests);
    used.usage.input = used.usage.input.saturating_add(more.usage.input);
    used.usage.output = used.usage.output.saturating_add(more.usage.output);
    if let Some(cached) = more.usage.cached {
        used.usage.cached = Some(used.usage.cached.unwrap_or(0).saturating_add(cached));
    }
    used.cache_told |= more.cache_told;
    used.unknown = used.unknown.saturating_add(more.unknown);
    (used.cost, used.at_most) = (used.cost.plus(more.cost), used.at_most.plus(more.at_most));
}

/// The highest price of one request, taken from the budget. If this goes before the request was sent, the price goes back.
/// If it goes after that without [`Reserved::settle`], the price stays taken.
pub(crate) struct Reserved {
    budget: Budget,
    purpose: Option<String>,
    id: u64,
    sent: bool,
    /// The count is right already.
    over: bool,
}

impl Reserved {
    /// From here on, the service may charge for it.
    pub fn sent(&mut self) {
        self.sent = true;
    }

    /// The service turned it away before it did anything, so the price goes back.
    pub fn free(mut self) {
        self.sent = false;
    }

    /// Puts the price right. Gives a text for the user if most of the limit is used up now, once a month.
    pub fn settle(self, hears: bool, price: &Price, usage: Usage) -> Result<Option<String>, String> {
        self.close(hears, |used, _| add(used, usage, price.of(usage)))
    }

    /// Nobody knows what it cost, so it counts at its highest price for good. Gives the same text.
    pub fn lost(self, hears: bool) -> Result<Option<String>, String> {
        self.close(hears, keep)
    }

    fn close(mut self, hears: bool, count: impl Fn(&mut Used, Money)) -> Result<Option<String>, String> {
        let limit = self.budget.0.limit;
        let told = self.budget.0.change(self.purpose.as_deref(), |s, purse| {
            // Else it took longer than a day, and stays at its highest price.
            let o = s.open.remove(&self.id)?;
            count(s.used(&o), o.price);
            if let Some((p, o)) = purse.and_then(|p| p.open.remove(&self.id).map(|o| (p, o))) {
                count(p.used(&o), o.price);
            }
            s.warning(&o.month, limit, hears)
        });
        self.over = told.is_ok();
        told
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        if self.over {
            return;
        }
        let (budget, purpose, id, sent) = (self.budget.clone(), self.purpose.take(), self.id, self.sent);
        let (tell, done) = std::sync::mpsc::channel();
        // Mostly this is async work that was given up, which can't wait for a database that doesn't answer.
        let beside = move || {
            // If that fails, the highest price stays, which is the safe side. If it was cut off, the next request tells the user
            // when most is used up.
            let _ = budget.0.change(purpose.as_deref(), |s, purse| {
                if let (Some(o), true) = (s.open.remove(&id), sent) {
                    keep(s.used(&o), o.price);
                }
                if let Some((p, o)) = purse.and_then(|p| p.open.remove(&id).map(|o| (p, o))).filter(|_| sent) {
                    keep(p.used(&o), o.price);
                }
            });
            // Before anyone hears of it, since the last one to go stops the server.
            drop(budget);
            let _ = tell.send(());
        };
        if std::thread::Builder::new().name("budget".into()).spawn(beside).is_ok() {
            let _ = done.recv_timeout(GIVES_BACK);
        }
    }
}

impl Inner {
    fn count(&self) -> Result<&Shared, Error> {
        if let Some(count) = self.count.get() {
            return Ok(count);
        }
        let count = self.db.shared(NAME, || self.take_over())?;
        Ok(self.count.get_or_init(|| count))
    }

    /// The first count: that of the old file, if there is one.
    fn take_over(&self) -> Result<String, Error> {
        let _alone = self.hold().map_err(Error::Other)?;
        let first = match self.old_file().map_err(Error::Other)? {
            None => State::default(),
            Some(text) => {
                // A new start would give the whole limit once more.
                let old: State = serde_json::from_slice(&text).map_err(|e| {
                    Error::Other(format!("Can't read what the models cost this month: {e}. The file is {}. \
                                          If it is moved away, the count begins at $0.00.", display(&self.old.join(OLD))))
                })?;
                State { old: Some(sum(&text)), known: old.seen(), ..old }
            }
        };
        json(&first)
    }

    fn old_file(&self) -> Result<Option<Vec<u8>>, String> {
        let path = self.old.join(OLD);
        match std::fs::read(&path) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("Can't read the old count in {}: {e}.", display(&path))),
        }
    }

    /// Whether an earlier version counted in the old file after that was taken over. Neither of the two knows then what the other
    /// one spends, so together they could pass the limit. What it counted is noted, since the user is told to move the file away, and is
    /// added once that is done.
    fn look(&self, state: &mut State, month: &str) -> Option<String> {
        let text = match self.old_file() {
            Ok(None) => {
                state.add_later();
                state.known = Seen::default();
                return None;
            }
            Ok(Some(text)) => text,
            Err(why) => return Some(why),
        };
        let (now, read) = (sum(&text), serde_json::from_slice::<State>(&text));
        if state.old.as_ref() == Some(&now) {
            state.add_later();
            if let (Ok(back), true) = (read, state.known == Seen::default()) {
                state.known = back.seen();
            }
            return None;
        }
        let file = display(&self.old.join(OLD));
        let end = "Close it and don't use it any more. Until that file is moved away, no request goes out that costs money.";
        let seen = match read {
            Ok(old) => old.seen(),
            Err(e) => {
                return Some(format!(
                    "An earlier version of this program spent money too, but {file} can't be read: {e}. {end} What it counted since \
                     somebody last looked there stays missing in this count."
                ));
            }
        };
        // It began a new file, and the one before is gone.
        if state.later.as_ref().is_some_and(|(_, l)| seen.next < l.next) {
            state.add_later();
        }
        if seen.next < state.known.next {
            state.known = Seen::default();
        }
        let more: Money = seen.since(&state.known).iter().filter(|(m, _, _)| *m == month).map(|(_, _, u)| u.cost.plus(u.at_most)).sum();
        state.later = Some((now, seen));
        Some(format!(
            "An earlier version of this program spent money too, {more} in {month}, and that is missing in this count. What it counted is \
             in {file}. {end} Then what it had is added here."
        ))
    }

    /// Reads the state, changes it and saves it if it is another one then. No other program can do so in between. If the line to
    /// the database breaks off, `change` can run again, but it counts once. With a purpose, it also gets the count for that, unless
    /// there is none. Both are saved in one step.
    fn change<T: DeserializeOwned + Serialize>(
        &self, purpose: Option<&str>, mut change: impl FnMut(&mut State, Option<&mut Purse>) -> T,
    ) -> Result<T, String> {
        let mut step = |before: &str, its: Option<&str>| {
            let (mut state, mut purse) = (state(before)?, its.map(Purse::read).transpose()?);
            let done = change(&mut state, purse.as_mut());
            let (after, its_after) = (json(&state)?, purse.map(|p| p.text()).transpose()?);
            Ok(((after != before).then_some(after), its_after.filter(|t| Some(t.as_str()) != its), json(&done)?))
        };
        let name = purpose.map(text_name).transpose()?;
        let done = self.count().and_then(|c| match &name {
            Some(name) => c.change_two(name, step),
            None => c.change(|before| step(before, None).map(|(new, _, done)| (new, done))),
        });
        let done = done.map_err(cant)?;
        serde_json::from_str(&done).map_err(|e| cant(Error::Other(e.to_string())))
    }

    /// Keeps earlier versions from the old file. The system lets go of the lock if the program ends, however it does.
    fn hold(&self) -> Result<Option<File>, String> {
        let path = self.old.join("budget.lock");
        let cant = |e: io::Error| format!("Can't use the old count in {}: {e}.", display(&self.old));
        let file = match File::options().write(true).open(path) {
            Ok(file) => file,
            // Then none of them ever counted.
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(cant(e)),
        };
        let since = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Some(file)),
                Err(TryLockError::Error(e)) => return Err(cant(e)),
                Err(TryLockError::WouldBlock) if since.elapsed() > PATIENCE => {
                    return Err("An earlier version of this program is changing the old count and does not finish.".into());
                }
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }
}

fn state(text: &str) -> Result<State, Error> {
    serde_json::from_str(text).map_err(|e| Error::Other(format!("What the database has as the count can't be read: {e}.")))
}

pub(crate) fn json(what: &impl Serialize) -> Result<String, Error> {
    serde_json::to_string(what).map_err(|e| Error::Other(e.to_string()))
}

fn sum(text: &[u8]) -> String {
    Sha256::digest(text).iter().map(|b| format!("{b:02x}")).collect()
}

fn seconds(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn cant(e: Error) -> String {
    format!("Without the count of what the models cost, none goes out that costs money. {e}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use misan_database::testing;
    use serde_json::json;

    const TOKEN: Price = Price { input: 1_000_000, cached: 100_000, output: 1_000_000 };
    /// 2026-12-31, 23:00 in UTC.
    const EVE: u64 = 1_798_758_000;

    /// Each time on a line of its own, like another program.
    fn at(dir: &Path, seconds: u64, utc_offset: i32) -> Budget {
        let clock = move || UNIX_EPOCH + Duration::from_secs(seconds);
        let db = Database::open(testing::place(dir)).unwrap();
        Budget::with_clock(&db, dir, Money::dollars(10), utc_offset, clock).unwrap()
    }

    /// What an earlier version left: `spent` this month, in dollars.
    fn old(dir: &Path, spent: u64) -> String {
        let used = json!({"at": "s", "requests": 2, "cost": Money::dollars(spent)});
        let text = json!({"months": {"2026-12": {"models": {"m": used}, "told": false}}, "open": {}, "next": 2});
        let text = serde_json::to_string_pretty(&text).unwrap();
        std::fs::write(dir.join(OLD), &text).unwrap();
        text
    }

    fn take(b: &Budget, dollars: u64) -> Result<Reserved, No> {
        b.reserve(true, "m", "s", Money::dollars(dollars)).1
    }

    fn used(input: u64) -> Usage {
        Usage { input, ..Usage::default() }
    }

    #[test]
    fn a_price_goes_back_if_the_request_did_not_go_out_and_stays_if_it_did() {
        let dir = tempfile::tempdir().unwrap();
        let b = at(dir.path(), EVE, 0);
        let first = take(&b, 6).ok().unwrap();
        assert_eq!(take(&b, 6).err(), Some(No::Limit { price: Money::dollars(6), left: Money::dollars(4) }));
        drop(first);
        let mut sent = take(&b, 6).ok().unwrap();
        sent.sent();
        drop(sent);
        assert!(take(&b, 6).is_err());
        let month = b.this_month().unwrap();
        assert_eq!((month.spent(), month.models["m"].unknown), (Money::dollars(6), 1));
        // What is known costs what it costs, and all of the limit can be used.
        let mut sent = take(&b, 4).ok().unwrap();
        sent.sent();
        assert_eq!(sent.settle(true, &TOKEN, used(1_000_000)), Ok(None));
        assert_eq!(b.this_month().unwrap().spent(), Money::dollars(7));
        assert!(take(&b, 3).is_ok());
    }

    #[test]
    fn a_program_that_dies_leaves_the_highest_price() {
        let dir = tempfile::tempdir().unwrap();
        let first = at(dir.path(), EVE - 3 * DAY, 0);
        let mut sent = take(&first, 7).ok().unwrap();
        sent.sent();
        // Nothing of it runs any more, not even what tidies up.
        std::mem::forget(sent);
        drop(first);
        for later in [EVE - 3 * DAY, EVE - DAY] {
            let next = at(dir.path(), later, 0);
            assert!(take(&next, 4).is_err());
            assert!(take(&next, 3).is_ok());
            assert_eq!(next.this_month().unwrap().spent(), Money::dollars(7));
        }
    }

    #[test]
    fn a_purpose_gets_back_what_did_not_go_out_and_does_not_wait_long_for_a_program_that_died() {
        let dir = tempfile::tempdir().unwrap();
        let hour = 60 * 60;
        let first = at(dir.path(), EVE - 3 * DAY, 0);
        first.limit_for("g", Money::dollars(5)).unwrap();
        let take = |b: &Budget| b.reserve_for("g", true, "m", "s", Money::dollars(5)).1;
        drop(take(&first).ok().unwrap());
        let mut sent = take(&first).ok().unwrap();
        sent.sent();
        assert!(matches!(take(&first), Err(No::Busy(_))));
        // Nothing of it runs any more, not even what tidies up.
        std::mem::forget(sent);
        // Also if its clock was wrong.
        for later in [EVE - 3 * DAY + 2 * hour, EVE - DAY, EVE - 9 * DAY] {
            assert!(matches!(take(&at(dir.path(), later, 0)), Err(No::Out { .. })), "{later}");
        }
        let next = at(dir.path(), EVE, 0);
        assert!(take(&next).is_err());
        assert_eq!(next.purpose("g").unwrap().unwrap().spent(), Money::dollars(5));
        // It is closed for good.
        let text = next.0.db.shared("budget for g", || unreachable!()).unwrap().read().unwrap();
        assert!(Purse::read(&text).unwrap().open.is_empty(), "{text}");
    }

    #[test]
    fn a_month_that_ran_out_is_over_in_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let b = at(dir.path(), EVE, 0);
        b.limit_for("g", Money::dollars(100)).unwrap();
        let take = |b: &Budget, dollars| b.reserve_for("g", true, "m", "s", Money::dollars(dollars)).1;
        let mut sent = take(&b, 10).ok().unwrap();
        sent.sent();
        sent.lost(true).unwrap();
        assert!(take(&b, 1).is_err() && b.purpose("g").unwrap().unwrap().ran_out);
        let next = at(dir.path(), EVE + DAY, 0);
        assert!(!next.purpose("g").unwrap().unwrap().ran_out);
        assert!(take(&next, 1).is_ok());
    }

    #[test]
    fn a_month_begins_when_it_does_for_the_user() {
        let dir = tempfile::tempdir().unwrap();
        take(&at(dir.path(), EVE, 0), 9).ok().unwrap().sent();
        assert!(take(&at(dir.path(), EVE, 0), 9).is_err());
        assert!(take(&at(dir.path(), EVE, 59), 9).is_err());
        // Two hours ahead it is January already, and going back there does not empty December.
        assert!(take(&at(dir.path(), EVE, 120), 9).is_ok());
        assert!(take(&at(dir.path(), EVE, 0), 9).is_err());
    }

    #[test]
    fn the_user_hears_once_that_most_is_used_up() {
        let dir = tempfile::tempdir().unwrap();
        let b = at(dir.path(), EVE, 0);
        let mut told = vec![];
        for _ in 0..9 {
            let mut r = take(&b, 1).ok().unwrap();
            r.sent();
            told.push(r.settle(true, &TOKEN, used(1_000_000)).unwrap().is_some());
        }
        assert_eq!(told, [false, false, false, false, false, false, false, true, false]);
    }

    #[test]
    fn the_user_hears_it_again_for_a_higher_limit() {
        let dir = tempfile::tempdir().unwrap();
        at(dir.path(), EVE, 0);
        let with = |dollars| {
            let db = Database::open(testing::place(dir.path())).unwrap();
            Budget::with_clock(&db, dir.path(), Money::dollars(dollars), 0, || UNIX_EPOCH + Duration::from_secs(EVE)).unwrap()
        };
        let tells = |b: &Budget| {
            let mut r = take(b, 1).ok().unwrap();
            r.sent();
            r.settle(true, &TOKEN, used(1_000_000)).unwrap().is_some()
        };
        let b = with(10);
        assert_eq!((0..9).filter(|_| tells(&b)).count(), 1);
        let b = with(20);
        assert_eq!((0..9).map(|_| tells(&b)).collect::<Vec<_>>(), [false, false, false, false, false, false, true, false, false]);
        // Back at a lower one, there is nothing new.
        assert!(!tells(&with(19)));
    }

    #[test]
    fn the_user_hears_that_most_is_used_up_also_by_requests_of_which_nobody_knows_the_cost() {
        let dir = tempfile::tempdir().unwrap();
        let b = at(dir.path(), EVE, 0);
        let mut told = vec![];
        for _ in 0..9 {
            let mut r = take(&b, 1).ok().unwrap();
            r.sent();
            told.push(r.lost(true).unwrap());
        }
        assert_eq!(told.iter().map(Option::is_some).collect::<Vec<_>>(), [false, false, false, false, false, false, false, true, false]);
        let text = told[7].as_ref().unwrap();
        assert!(text.starts_with("$8.00 of the $10.00") && text.contains("$8.00 of that is the highest price"), "{text}");
        // Of one that was cut off, the next request tells.
        let dir = tempfile::tempdir().unwrap();
        let b = at(dir.path(), EVE, 0);
        take(&b, 9).ok().unwrap().sent();
        let next = |dollars| b.reserve(true, "m", "s", Money::dollars(dollars));
        let (text, taken) = next(5);
        assert!(text.is_some() && taken.is_err());
        assert!(next(1).0.is_none());
    }

    #[test]
    fn requests_that_are_still_open_give_no_warning_too_early() {
        let dir = tempfile::tempdir().unwrap();
        let b = at(dir.path(), EVE, 0);
        let mut open = take(&b, 8).ok().unwrap();
        open.sent();
        let mut small = take(&b, 1).ok().unwrap();
        small.sent();
        assert_eq!(small.settle(true, &TOKEN, used(1_000)), Ok(None));
        assert_eq!(open.settle(true, &TOKEN, used(1_000)), Ok(None));
        // It comes when it is true.
        let mut large = take(&b, 9).ok().unwrap();
        large.sent();
        assert!(large.settle(true, &TOKEN, used(8_500_000)).unwrap().is_some());
    }

    #[test]
    fn a_count_that_can_not_be_read_stops_the_spending() {
        let dir = tempfile::tempdir().unwrap();
        let b = at(dir.path(), EVE, 0);
        drop(take(&b, 1));
        let good = b.0.count().unwrap().read().unwrap();
        let set = |text: &str| {
            b.0.count().unwrap().change(|_| Ok((Some(text.into()), String::new()))).unwrap();
        };
        set("{\"months\": ");
        assert!(matches!(take(&b, 1), Err(No::Failed(why)) if why.contains("can't be read")));
        assert!(b.this_month().is_err());
        set(&good);
        assert!(take(&b, 1).is_ok());
    }

    #[test]
    fn an_old_count_that_can_not_be_read_stops_the_spending() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(OLD), "{\"months\": ").unwrap();
        let b = at(dir.path(), EVE, 0);
        assert!(matches!(take(&b, 1), Err(No::Failed(why)) if why.contains(OLD)));
        assert!(b.this_month().is_err());
        std::fs::remove_file(dir.path().join(OLD)).unwrap();
        assert!(take(&b, 1).is_ok());
    }

    #[test]
    fn the_old_count_is_taken_over_once_and_stays_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let text = old(dir.path(), 6);
        assert_eq!(at(dir.path(), EVE, 0).this_month().unwrap().spent(), Money::dollars(6));
        let b = at(dir.path(), EVE, 0);
        assert!(take(&b, 5).is_err());
        let mut sent = take(&b, 4).ok().unwrap();
        sent.sent();
        sent.lost(true).unwrap();
        // Not a second time, neither by another program nor after the file is gone.
        let next = at(dir.path(), EVE, 0);
        assert_eq!(next.this_month().unwrap().spent(), Money::dollars(10));
        assert_eq!(std::fs::read_to_string(dir.path().join(OLD)).unwrap(), text);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "something was added to the old folder");
        std::fs::remove_file(dir.path().join(OLD)).unwrap();
        assert_eq!(at(dir.path(), EVE, 0).this_month().unwrap().spent(), Money::dollars(10));
    }

    #[test]
    fn an_earlier_version_that_counts_afterwards_stops_the_spending() {
        // Whether it had a count before or not.
        for before in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            if before {
                old(dir.path(), 1);
            }
            let b = at(dir.path(), EVE, 0);
            let mut under_way = take(&b, 1).ok().unwrap();
            under_way.sent();
            old(dir.path(), 2);
            assert!(matches!(take(&b, 1), Err(No::Failed(why)) if why.contains("earlier version") && why.contains(OLD)), "{before}");
            assert!(take(&at(dir.path(), EVE, 0), 1).is_err(), "{before}");
            // What was under way still counts, and the user sees that this is not all.
            under_way.settle(true, &TOKEN, used(1_000_000)).unwrap();
            let month = b.this_month().unwrap();
            assert_eq!(month.spent(), Money::dollars(1 + u64::from(before)));
            assert!(month.to_string().contains("missing in this count"), "{month}");
            // The user has seen to it.
            std::fs::rename(dir.path().join(OLD), dir.path().join("seen.json")).unwrap();
            assert!(take(&b, 1).is_ok() && b.this_month().unwrap().missing.is_none(), "{before}");
        }
    }

    /// The user hears to move the file away. What it counted must not go with it.
    #[test]
    fn what_an_earlier_version_counted_afterwards_is_added_once_its_file_is_gone() {
        for before in [0, 1] {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join(OLD);
            if before > 0 {
                old(dir.path(), before);
            }
            let b = at(dir.path(), EVE, 0);
            let mut own = take(&b, 1).ok().unwrap();
            own.sent();
            own.settle(true, &TOKEN, used(1_000_000)).unwrap();
            // It counts, and once more after somebody looked.
            for spent in [3, 5] {
                old(dir.path(), before + spent);
                let month = b.this_month().unwrap();
                assert_eq!(month.spent(), Money::dollars(before + 1));
                let missing = month.missing.unwrap();
                assert!(missing.contains(&format!("${spent}.00")) && missing.contains("added"), "{missing}");
            }
            assert!(take(&b, 1).is_err());
            let text = std::fs::read(&file).unwrap();
            std::fs::remove_file(&file).unwrap();
            // Another program sees the same, and it is added once.
            for c in [&b, &at(dir.path(), EVE, 0)] {
                let month = c.this_month().unwrap();
                assert_eq!((month.spent(), month.missing), (Money::dollars(before + 6), None));
                assert!(matches!(take(c, 5 - before), Err(No::Limit { left, .. }) if left == Money::dollars(4 - before)));
                assert!(take(c, 4 - before).is_ok());
            }
            // The user puts it back. That is known already, but what is counted there later is not.
            std::fs::write(&file, text).unwrap();
            assert_eq!(b.this_month().unwrap().spent(), Money::dollars(before + 6));
            assert!(take(&b, 1).is_ok());
            old(dir.path(), before + 6);
            assert!(take(&b, 1).is_err());
            // One that can't be read any more says nothing about what it had last, so that stays.
            std::fs::write(&file, "{").unwrap();
            assert!(matches!(take(&b, 1), Err(No::Failed(why)) if why.contains("can't be read")));
            std::fs::remove_file(&file).unwrap();
            assert_eq!(b.this_month().unwrap().spent(), Money::dollars(before + 7));
        }
    }

    #[test]
    fn an_earlier_version_that_is_at_the_old_count_is_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        old(dir.path(), 1);
        let file = File::create(dir.path().join("budget.lock")).unwrap();
        file.lock().unwrap();
        std::thread::scope(|s| {
            let b = s.spawn(|| at(dir.path(), EVE, 0).this_month().unwrap().spent());
            std::thread::sleep(Duration::from_millis(300));
            old(dir.path(), 3);
            drop(file);
            assert_eq!(b.join().unwrap(), Money::dollars(3));
        });
    }

    #[test]
    fn without_the_database_no_price_is_taken_and_giving_up_waits_for_nobody() {
        let mut own = testing::Own::new("budget-gone");
        let dir = tempfile::tempdir().unwrap();
        let b = Budget::open(&Database::open(own.place()).unwrap(), dir.path(), Money::dollars(10), 0).unwrap();
        let mut sent = take(&b, 3).ok().unwrap();
        sent.sent();
        // It can't be started again without its files.
        let away = own.folder.with_extension("away");
        own.kill();
        std::fs::rename(own.folder.join("data"), &away).unwrap();
        // The process that has our line still answers for a moment.
        while b.this_month().is_ok() {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(matches!(take(&b, 1), Err(No::Failed(_))));
        assert!(b.this_month().is_err());
        assert!(sent.settle(true, &TOKEN, used(1_000_000)).is_err());
        // Once it is back, that one counts at its highest price.
        std::fs::rename(&away, own.folder.join("data")).unwrap();
        assert_eq!(b.this_month().unwrap().spent(), Money::dollars(3));
        assert!(take(&b, 8).is_err() && take(&b, 7).is_ok());
        drop(b);
        own.stop();
    }
}
