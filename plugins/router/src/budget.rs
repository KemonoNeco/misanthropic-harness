//! What the models cost this month, in one small file for all programs of a home. The highest price of a request is taken
//! before it goes out and put right after it. If the program dies in between, the highest price stays.

use crate::tiers::{Money, Place, Price};
use misan_harness::layers;
use misan_harness::model::Usage;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const STATE: &str = "budget.json";
const ROUTES: &str = "routes.jsonl";
/// The older half of the list of choices.
const OLDER: &str = "routes.older.jsonl";
/// The size at which the list of choices begins anew.
const ROUTES_BYTES: u64 = 1_000_000;
/// How long to wait for another program that uses the files, which takes only a moment.
const PATIENCE: Duration = Duration::from_secs(2);
const DAY: u64 = 24 * 60 * 60;
/// How many months stay in the file.
const MONTHS: usize = 24;
/// At which share of the limit the user hears of it, in hundredths.
const WARN: u64 = 80;

type Clock = dyn Fn() -> SystemTime + Send + Sync;

/// The limit of a month and what was used of it. Programs that share a folder share the count.
#[derive(Clone)]
pub struct Budget(Arc<Inner>);

struct Inner {
    folder: PathBuf,
    limit: Money,
    utc_offset: i32,
    clock: Box<Clock>,
}

/// What one model did in a month.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Used {
    /// The service it is at, or this computer.
    pub at: String,
    /// Requests whose tokens the service told, and what they cost.
    pub requests: u64,
    pub usage: Usage,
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
}

impl Month {
    /// What counts against the limit.
    pub fn spent(&self) -> Money {
        self.models.values().map(|u| u.cost.plus(u.at_most)).sum()
    }

    /// What the known tokens of all models would have cost at this price, to compare with what they did cost.
    pub fn as_if(&self, price: &Price) -> Money {
        self.models.values().map(|u| price.of(u.usage)).sum()
    }
}

impl fmt::Display for Month {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}: {} of {}", self.month, self.spent(), self.limit)?;
        for (name, u) in &self.models {
            let (cached, new) = (u.usage.cached.min(u.usage.input), u.usage.input.saturating_sub(u.usage.cached));
            write!(f, "\n- {name} ({}): {} for {} requests", u.at, u.cost, u.requests)?;
            write!(f, ", {new} tokens in, {cached} from the cache, {} out", u.usage.output)?;
            if u.unknown > 0 {
                write!(f, ". At most {} more for {} requests whose cost is not known", u.at_most, u.unknown)?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct State {
    /// By month, and then by model.
    months: BTreeMap<String, OfMonth>,
    /// Requests that went out, or are about to.
    open: BTreeMap<u64, Open>,
    next: u64,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct OfMonth {
    models: BTreeMap<String, Used>,
    /// The user heard that most of it is used up.
    told: bool,
}

#[derive(Debug, Deserialize, Serialize)]
struct Open {
    month: String,
    model: String,
    at: String,
    price: Money,
    since: u64,
}

impl State {
    fn used(&mut self, month: &str, model: &str, at: &str) -> &mut Used {
        let used = self.months.entry(month.into()).or_default().models.entry(model.into()).or_default();
        if used.at != at {
            used.at = at.into();
        }
        used
    }

    /// Counts a request at its highest price for good.
    fn keep(&mut self, o: Open) {
        let used = self.used(&o.month, &o.model, &o.at);
        used.unknown += 1;
        used.at_most = used.at_most.plus(o.price);
    }

    /// A text for the user if most of the limit is used up, once a month. Open requests don't count yet, since most of them will
    /// cost far less than what was taken for them.
    fn warning(&mut self, month: &str, limit: Money) -> Option<String> {
        let of = self.months.get_mut(month)?;
        let sum = |price: fn(&Used) -> Money| of.models.values().map(price).sum::<Money>();
        let (spent, guessed) = (sum(|u| u.cost.plus(u.at_most)), sum(|u| u.at_most));
        if !spent.reaches(WARN, limit) || std::mem::replace(&mut of.told, true) {
            return None;
        }
        let guess = match guessed.is_zero() {
            true => String::new(),
            false => format!(" {guessed} of that is the highest price of requests whose cost is not known."),
        };
        Some(format!("{spent} of the {limit} for {month} are used up.{guess} At {limit}, no request goes out that costs money."))
    }

    fn month(&self, month: &str, limit: Money) -> Month {
        let mut models = self.months.get(month).map(|m| m.models.clone()).unwrap_or_default();
        for o in self.open.values().filter(|o| o.month == month) {
            let used = models.entry(o.model.clone()).or_default();
            used.at.clone_from(&o.at);
            used.unknown += 1;
            used.at_most = used.at_most.plus(o.price);
        }
        Month { month: month.into(), limit, models }
    }
}

/// Why no price could be taken, so that the request must not go out.
#[derive(Debug, PartialEq)]
pub(crate) enum No {
    /// It could cost this much, and only so much is left.
    Limit { price: Money, left: Money },
    Failed(String),
}

impl Budget {
    /// `utc_offset` says how many minutes the user's clock is ahead of UTC, since a month ends when it does for the user. The
    /// folder must not lie in a project.
    pub fn open(folder: &Path, limit: Money, utc_offset: i32) -> io::Result<Budget> {
        Budget::with_clock(folder, limit, utc_offset, SystemTime::now)
    }

    /// With a clock of its own, for tests.
    pub fn with_clock(
        folder: &Path,
        limit: Money,
        utc_offset: i32,
        clock: impl Fn() -> SystemTime + Send + Sync + 'static,
    ) -> io::Result<Budget> {
        let mut new = std::fs::DirBuilder::new();
        new.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut new, 0o700);
        new.create(folder)?;
        Ok(Budget(Arc::new(Inner { folder: std::path::absolute(folder)?, limit, utc_offset, clock: Box::new(clock) })))
    }

    /// The limit that is proposed to the user.
    pub const DEFAULT: Money = Money::dollars(50);

    pub fn folder(&self) -> &Path {
        &self.0.folder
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
        let _alone = self.0.hold()?;
        Ok(self.0.read()?.0.month(month, self.0.limit))
    }

    /// The month in which the user is.
    fn now(&self) -> String {
        let mut day = layers::day((self.0.clock)(), self.0.utc_offset);
        day.truncate(7);
        day
    }

    /// The day and time where the user is.
    pub(crate) fn time(&self) -> String {
        layers::clock((self.0.clock)(), self.0.utc_offset)
    }

    /// How long it takes until the next month begins.
    pub(crate) fn next_month(&self) -> Duration {
        let (now, offset) = ((self.0.clock)(), self.0.utc_offset);
        let this = self.now();
        let local = seconds(now).saturating_add_signed(i64::from(offset) * 60);
        let midnight = Duration::from_secs(DAY - local % DAY);
        let days = (0..31).map(|n| midnight + Duration::from_secs(n * DAY));
        let begins = |wait: &Duration| !layers::day(now + *wait, offset).starts_with(&this);
        days.into_iter().find(begins).unwrap_or(Duration::from_secs(DAY))
    }

    /// Takes the highest price of a request. It goes back if the request does not go out after all. Also gives a text for the user
    /// if most of the limit is used up by what went before.
    pub(crate) fn reserve(&self, model: &str, at: &Place, price: Money) -> (Option<String>, Result<Reserved, No>) {
        let (month, now, limit) = (self.now(), seconds((self.0.clock)()), self.0.limit);
        let taken = self.0.change(|s| {
            // No request takes a day. The program that sent these is gone, or the turn was stopped.
            let old: Vec<_> = s.open.iter().filter(|(_, o)| o.since + DAY < now).map(|(id, _)| *id).collect();
            old.iter().filter_map(|id| s.open.remove(id)).collect::<Vec<_>>().into_iter().for_each(|o| s.keep(o));
            while s.months.len() > MONTHS {
                s.months.pop_first();
            }
            let warning = s.warning(&month, limit);
            let left = limit.minus(s.month(&month, limit).spent());
            if price > left {
                return (warning, Err(No::Limit { price, left }));
            }
            s.next += 1;
            s.open.insert(s.next, Open { month, model: model.into(), at: at.to_string(), price, since: now });
            (warning, Ok(s.next))
        });
        let (warning, id) = taken.unwrap_or_else(|why| (None, Err(No::Failed(why))));
        (warning, id.map(|id| Reserved { budget: self.clone(), id, sent: false, over: false }))
    }

    /// Counts what a model did that costs nothing.
    pub(crate) fn count(&self, model: &str, at: &Place, usage: Usage) -> Result<(), String> {
        let month = self.now();
        self.0.change(|s| add(s.used(&month, model, &at.to_string()), usage, Money::default()))
    }

    /// Adds a line to the list of choices.
    pub(crate) fn note(&self, line: &impl Serialize) -> Result<(), String> {
        let text = serde_json::to_string(line).map_err(|e| cant(e.into()))? + "\n";
        let _alone = self.0.hold()?;
        let path = self.0.folder.join(ROUTES);
        if path.metadata().is_ok_and(|m| m.len() > ROUTES_BYTES) {
            std::fs::rename(&path, self.0.folder.join(OLDER)).map_err(cant)?;
        }
        let mut file = OpenOptions::new().create(true).append(true).open(path).map_err(cant)?;
        file.write_all(text.as_bytes()).map_err(cant)
    }

    /// The lines of the list, oldest first.
    pub(crate) fn notes(&self) -> Result<String, String> {
        let _alone = self.0.hold()?;
        let read = |name| match std::fs::read_to_string(self.0.folder.join(name)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            r => r.map_err(cant),
        };
        Ok(read(OLDER)? + &read(ROUTES)?)
    }
}

fn add(used: &mut Used, usage: Usage, cost: Money) {
    used.requests += 1;
    used.usage.input = used.usage.input.saturating_add(usage.input);
    used.usage.cached = used.usage.cached.saturating_add(usage.cached);
    used.usage.output = used.usage.output.saturating_add(usage.output);
    used.cost = used.cost.plus(cost);
}

/// The highest price of one request, taken from the budget. If this goes before the request was sent, the price goes back.
/// If it goes after that without [`Reserved::settle`], the price stays taken.
pub(crate) struct Reserved {
    budget: Budget,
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

    /// The service turned it away and charges nothing for that, so the price goes back.
    pub fn free(mut self) {
        self.sent = false;
    }

    /// Puts the price right. Gives a text for the user if most of the limit is used up now, once a month.
    pub fn settle(self, price: &Price, usage: Usage) -> Result<Option<String>, String> {
        self.close(|s, o| add(s.used(&o.month, &o.model, &o.at), usage, price.of(usage)))
    }

    /// Nobody knows what it cost, so it counts at its highest price for good. Gives the same text.
    pub fn lost(self) -> Result<Option<String>, String> {
        self.close(State::keep)
    }

    fn close(mut self, count: impl FnOnce(&mut State, Open)) -> Result<Option<String>, String> {
        let limit = self.budget.0.limit;
        let told = self.budget.0.change(|s| {
            // Else it took longer than a day, and stays at its highest price.
            let o = s.open.remove(&self.id)?;
            let month = o.month.clone();
            count(s, o);
            s.warning(&month, limit)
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
        // If that fails, the highest price stays, which is the safe side. If it was cut off, the next request tells the user when
        // most is used up.
        let _ = self.budget.0.change(|s| {
            if let (Some(o), true) = (s.open.remove(&self.id), self.sent) {
                s.keep(o);
            }
        });
    }
}

impl Inner {
    /// The state, and the text it was made from.
    fn read(&self) -> Result<(State, Vec<u8>), String> {
        let path = self.folder.join(STATE);
        let text = match std::fs::read(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Default::default()),
            Err(e) => return Err(cant(e)),
        };
        // A new start would give the whole limit once more.
        let state = serde_json::from_slice(&text).map_err(|e| {
            format!("Can't read what the models cost this month, so none goes out that costs money: {e}. The file is {}. \
                     If it is moved away, the count begins at $0.00.", path.display())
        })?;
        Ok((state, text))
    }

    /// Reads the state, changes it and saves it if it is another one then. No other program can do so in between.
    fn change<T>(&self, change: impl FnOnce(&mut State) -> T) -> Result<T, String> {
        let _alone = self.hold()?;
        let (mut state, before) = self.read()?;
        let done = change(&mut state);
        let after = serde_json::to_vec_pretty(&state).map_err(|e| cant(e.into()))?;
        if after != before {
            // It is there whole or not at all, whatever happens meanwhile.
            let mut new = tempfile::NamedTempFile::new_in(&self.folder).map_err(cant)?;
            new.write_all(&after).and_then(|()| new.as_file().sync_all()).map_err(cant)?;
            new.persist(self.folder.join(STATE)).map_err(|e| cant(e.error))?;
        }
        Ok(done)
    }

    /// The system lets go of the lock if the program ends, however it does.
    fn hold(&self) -> Result<File, String> {
        let path = self.folder.join("budget.lock");
        let file = OpenOptions::new().create(true).truncate(false).write(true).open(path).map_err(cant)?;
        let since = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::Error(e)) => return Err(cant(e)),
                Err(TryLockError::WouldBlock) if since.elapsed() > PATIENCE => {
                    return Err("Another program is changing the budget and does not finish.".into());
                }
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }
}

fn seconds(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn cant(e: io::Error) -> String {
    format!("Can't use the files of the budget: {e}.")
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: Price = Price { input: 1_000_000, cached: 100_000, output: 1_000_000 };
    /// 2026-12-31, 23:00 in UTC.
    const EVE: u64 = 1_798_758_000;

    fn at(dir: &Path, seconds: u64, utc_offset: i32) -> Budget {
        let clock = move || UNIX_EPOCH + Duration::from_secs(seconds);
        Budget::with_clock(dir, Money::dollars(10), utc_offset, clock).unwrap()
    }

    fn take(b: &Budget, dollars: u64) -> Result<Reserved, No> {
        b.reserve("m", &Place::Service("s".into()), Money::dollars(dollars)).1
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
        assert_eq!(sent.settle(&TOKEN, used(1_000_000)), Ok(None));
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
    fn a_month_begins_when_it_does_for_the_user() {
        let dir = tempfile::tempdir().unwrap();
        take(&at(dir.path(), EVE, 0), 9).ok().unwrap().sent();
        assert!(take(&at(dir.path(), EVE, 0), 9).is_err());
        assert!(take(&at(dir.path(), EVE, 59), 9).is_err());
        // Two hours ahead it is January already, and going back there does not empty December.
        assert!(take(&at(dir.path(), EVE, 120), 9).is_ok());
        assert!(take(&at(dir.path(), EVE, 0), 9).is_err());
        assert_eq!(at(dir.path(), EVE, 0).next_month(), Duration::from_secs(3_600));
        assert_eq!(at(dir.path(), EVE - 2 * DAY, 120).next_month(), Duration::from_secs(2 * DAY - 3_600));
    }

    #[test]
    fn the_user_hears_once_that_most_is_used_up() {
        let dir = tempfile::tempdir().unwrap();
        let b = at(dir.path(), EVE, 0);
        let mut told = vec![];
        for _ in 0..9 {
            let mut r = take(&b, 1).ok().unwrap();
            r.sent();
            told.push(r.settle(&TOKEN, used(1_000_000)).unwrap().is_some());
        }
        assert_eq!(told, [false, false, false, false, false, false, false, true, false]);
    }

    #[test]
    fn the_user_hears_that_most_is_used_up_also_by_requests_of_which_nobody_knows_the_cost() {
        let dir = tempfile::tempdir().unwrap();
        let b = at(dir.path(), EVE, 0);
        let mut told = vec![];
        for _ in 0..9 {
            let mut r = take(&b, 1).ok().unwrap();
            r.sent();
            told.push(r.lost().unwrap());
        }
        assert_eq!(told.iter().map(Option::is_some).collect::<Vec<_>>(), [false, false, false, false, false, false, false, true, false]);
        let text = told[7].as_ref().unwrap();
        assert!(text.starts_with("$8.00 of the $10.00") && text.contains("$8.00 of that is the highest price"), "{text}");
        // Of one that was cut off, the next request tells.
        let dir = tempfile::tempdir().unwrap();
        let b = at(dir.path(), EVE, 0);
        take(&b, 9).ok().unwrap().sent();
        let next = |dollars| b.reserve("m", &Place::Here, Money::dollars(dollars));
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
        assert_eq!(small.settle(&TOKEN, used(1_000)), Ok(None));
        assert_eq!(open.settle(&TOKEN, used(1_000)), Ok(None));
        // It comes when it is true.
        let mut large = take(&b, 9).ok().unwrap();
        large.sent();
        assert!(large.settle(&TOKEN, used(8_500_000)).unwrap().is_some());
    }

    #[test]
    fn a_count_that_can_not_be_read_stops_the_spending() {
        let dir = tempfile::tempdir().unwrap();
        let b = at(dir.path(), EVE, 0);
        std::fs::write(dir.path().join(STATE), "{\"months\": ").unwrap();
        assert!(matches!(take(&b, 1), Err(No::Failed(why)) if why.contains(STATE)));
        assert!(b.this_month().is_err());
        std::fs::remove_file(dir.path().join(STATE)).unwrap();
        assert!(take(&b, 1).is_ok());
    }
}
