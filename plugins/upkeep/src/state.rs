//! What is kept between looks: the counts of the day and what failed. One small text in the database, for all programs.

use crate::{Due, Item, Now, SetAside, Waits, FAILURES};
use misan_database::{random, Database, Error, Held, Shared};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The most that a job may do in a day, in all programs together.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    pub runs: u32,
    pub tokens: u64,
    /// What one run may need. A run only starts if this much is left, and a run that ended in a crash counts as this much.
    pub for_a_run: u64,
}

/// The name of the state in the database, and of the right to do jobs.
const NAME: &str = "upkeep";
const WORK: &str = "upkeep work";
/// Where earlier versions kept the state.
const OLD: &str = "upkeep.json";
/// Where a state goes that can't be read.
const BROKEN: &str = "upkeep.broken.json";
const HOUR: i64 = 60 * 60;
const DAY: i64 = 24 * HOUR;
/// How long to wait after the first failure, and after the second. A lost connection should not use up all tries at once.
const WAITS: [i64; 2] = [HOUR / 2, 4 * HOUR];
/// A failure this old does not count any more.
const FORGOTTEN: i64 = 30 * DAY;
const CRASHED: &str = "the program ended in the middle of it";
/// How long to wait for an earlier version that uses its files.
const PATIENCE: Duration = Duration::from_secs(2);

/// Times are seconds since 1970 in UTC.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct State {
    /// The day of the counts on the user's calendar, as days since 1970, and when it began.
    day: i64,
    since: i64,
    jobs: BTreeMap<String, OfJob>,
    /// Still there when a program begins to work: the last one crashed, or it lost the right to work.
    running: Option<Running>,
    /// Those of the last day that counted as crashed. Their program can still say that it was alive.
    crashed: Vec<Crashed>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct OfJob {
    runs: u32,
    tokens: u64,
    trouble: BTreeMap<String, Trouble>,
    /// What was done last, and since when it was due, until a look shows that it is not due any more.
    unchecked: Option<(String, i64)>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Trouble {
    failures: u32,
    at: i64,
    /// Since when it was due then, as in [`moment`].
    since: i64,
    why: String,
    /// The user heard that it was set aside.
    told: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Running {
    /// Tells this run from all others.
    #[serde(default)]
    id: String,
    job: String,
    key: String,
    #[serde(default)]
    since: i64,
    /// Counted in advance.
    tokens: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct Crashed {
    running: Running,
    at: i64,
    /// The day that it counts for.
    day: i64,
    /// What was known of its item before.
    before: Option<Trouble>,
}

#[derive(Clone, Debug)]
pub(crate) enum End {
    /// Whether that is true is only known after [`State::check`].
    Done,
    /// It counts neither as a run nor as a failure.
    Stopped,
    Failed(String),
}

/// How a run ended, if that could not be saved in time, since the database was away or another program works now. Else it would
/// count as a crash later.
#[derive(Clone, Debug)]
pub(crate) struct Unsaved {
    pub running: Running,
    pub spent: u64,
    pub end: End,
    pub now: Now,
}

impl OfJob {
    fn fail(&mut self, key: &str, since: i64, why: String, now: Now) {
        let t = self.trouble.entry(key.into()).or_default();
        // One that was set aside and tried again for something new is news again.
        *t = Trouble { failures: t.failures + 1, at: seconds(now.at), since, why, told: false };
    }
}

fn seconds(at: SystemTime) -> i64 {
    at.duration_since(UNIX_EPOCH).map_or_else(|e| -(e.duration().as_secs() as i64), |d| d.as_secs() as i64)
}

/// Exact enough to tell two times of the same item apart: nanoseconds since 1970.
fn moment(at: SystemTime) -> i64 {
    let whole = |d: Duration| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX);
    at.duration_since(UNIX_EPOCH).map_or_else(|e| -whole(e.duration()), whole)
}

impl State {
    /// Begins a new count if the user's calendar shows a later day. That happens at most once in 20 hours, so that neither a
    /// journey nor a clock that is set back and forth gives a day two counts.
    pub fn new_day(&mut self, now: Now) {
        let (at, ahead) = (seconds(now.at), i64::from(now.utc_offset) * 60);
        let day = (at + ahead).div_euclid(DAY);
        if at + DAY < self.since {
            // The clock was far ahead before. Without this, the old count would last until that day.
            (self.day, self.since) = (day, at);
        } else if day > self.day && at - self.since >= 20 * HOUR {
            (self.day, self.since) = (day, day * DAY - ahead);
            for job in self.jobs.values_mut() {
                (job.runs, job.tokens) = (0, 0);
                job.trouble.retain(|_, t| t.failures >= FAILURES || at - t.at < FORGOTTEN);
            }
            self.crashed.retain(|c| at - c.at < DAY);
        }
    }

    pub fn may(&self, job: &str, due: &Due, limits: Limits, now: Now) -> Result<(), Waits> {
        let Some(of) = self.jobs.get(job) else {
            return if limits.runs > 0 && limits.for_a_run <= limits.tokens { Ok(()) } else { Err(Waits::Limit) };
        };
        if let Some(t) = of.trouble.get(&due.key) {
            // Something new about it is worth another try.
            if t.failures >= FAILURES && moment(due.since) <= t.since {
                return Err(Waits::SetAside);
            }
            let (past, wait) = (seconds(now.at) - t.at, WAITS[(t.failures.max(1) as usize - 1).min(1)]);
            // If the clock was set back, nobody knows how long ago it was.
            if (0..wait).contains(&past) {
                return Err(Waits::Failed);
            }
        }
        let no_tokens = of.tokens.saturating_add(limits.for_a_run) > limits.tokens;
        if of.runs >= limits.runs || no_tokens { Err(Waits::Limit) } else { Ok(()) }
    }

    /// Counts a run before it starts, so that a crash can't hide it. Also gives the tokens that are left for it.
    pub fn begin(&mut self, job: &str, due: &Due, limits: Limits) -> (Running, u64) {
        let of = self.jobs.entry(job.into()).or_default();
        let left = limits.tokens.saturating_sub(of.tokens);
        of.runs += 1;
        of.tokens += limits.for_a_run;
        let (key, since) = (due.key.clone(), moment(due.since));
        let running = Running { id: random(), job: job.into(), key, since, tokens: limits.for_a_run };
        self.running = Some(running.clone());
        (running, left)
    }

    pub fn end(&mut self, running: &Running, spent: u64, end: End, now: Now) {
        self.running = None;
        let of = self.jobs.entry(running.job.clone()).or_default();
        of.tokens = of.tokens.saturating_sub(running.tokens).saturating_add(spent);
        match end {
            End::Done => of.unchecked = Some((running.key.clone(), running.since)),
            End::Stopped => of.runs = of.runs.saturating_sub(1),
            End::Failed(why) => of.fail(&running.key, running.since, why, now),
        }
    }

    /// Looks whether what was done last is still among what is due. Then it has failed, and this gives its key.
    pub fn check(&mut self, job: &str, due: &[Due], why: &str, now: Now) -> Option<String> {
        let of = self.jobs.get_mut(job)?;
        let (key, since) = of.unchecked.take()?;
        if due.iter().any(|d| d.key == key && moment(d.since) == since) {
            of.fail(&key, since, why.into(), now);
            return Some(key);
        }
        of.trouble.remove(&key);
        None
    }

    /// If the last program crashed during a job, that counts as a failure, since the job may be the reason. True if so.
    pub fn after_a_crash(&mut self, now: Now) -> bool {
        let Some(running) = self.running.take() else { return false };
        let before = self.jobs.get(&running.job).and_then(|of| of.trouble.get(&running.key)).cloned();
        self.end(&running, running.tokens, End::Failed(CRASHED.into()), now);
        self.crashed.push(Crashed { running, at: seconds(now.at), day: self.day, before });
        true
    }

    /// Counts how a run ended that seems to go on here, or that counted as a crash since its program lost the right to work.
    pub fn mend(&mut self, late: &Unsaved) {
        if self.running.as_ref().is_some_and(|r| r.id == late.running.id) {
            return self.end(&late.running, late.spent, late.end.clone(), late.now);
        }
        let Some(i) = self.crashed.iter().position(|c| c.running.id == late.running.id) else { return };
        let Crashed { running, at, day, before } = self.crashed.remove(i);
        let of = self.jobs.entry(running.job.clone()).or_default();
        // On another day, the count is a new one that this run is not part of.
        if self.day == day {
            of.tokens = of.tokens.saturating_sub(running.tokens).saturating_add(late.spent);
            of.runs -= u32::from(matches!(late.end, End::Stopped) && of.runs > 0);
        }
        // If it was tried again or forgiven since, that is newer.
        let failures = before.as_ref().map_or(0, |t| t.failures) + 1;
        if !of.trouble.get(&running.key).is_some_and(|t| t.at == at && t.failures == failures && t.why == CRASHED) {
            return;
        }
        of.trouble.remove(&running.key);
        if let Some(before) = before {
            of.trouble.insert(running.key.clone(), before);
        }
        match &late.end {
            // The other program may have asked what is due before this was done. So it still waits, but not for a failure.
            End::Done => drop(of.trouble.insert(running.key, Trouble { at, since: running.since, ..Trouble::default() })),
            End::Stopped => {}
            End::Failed(why) => of.fail(&running.key, running.since, why.clone(), late.now),
        }
    }

    fn all_aside(&mut self) -> impl Iterator<Item = (SetAside, &mut bool)> {
        self.jobs.iter_mut().flat_map(|(job, of)| {
            of.trouble.iter_mut().filter(|(_, t)| t.failures >= FAILURES).map(move |(key, t)| {
                (SetAside { item: Item { job: job.clone(), key: key.clone() }, why: t.why.clone() }, &mut t.told)
            })
        })
    }

    pub fn aside(&mut self) -> Vec<SetAside> {
        self.all_aside().map(|(a, _)| a).collect()
    }

    /// Those that the user did not hear about. They count as told from now on.
    pub fn take_untold(&mut self) -> Vec<SetAside> {
        self.all_aside().filter_map(|(a, told)| (!std::mem::replace(told, true)).then_some(a)).collect()
    }

    /// These could not be told after all.
    pub fn not_told(&mut self, those: &[SetAside]) {
        self.all_aside().filter(|(a, _)| those.contains(a)).for_each(|(_, told)| *told = false);
    }

    pub fn forgive(&mut self, item: &Item) -> bool {
        self.jobs.get_mut(&item.job).is_some_and(|of| of.trouble.remove(&item.key).is_some())
    }
}

/// The state in the database, and the folder in which earlier versions kept it.
pub(crate) struct Kept {
    pub db: Database,
    pub folder: PathBuf,
    state: Shared,
}

impl Kept {
    /// Takes over what an earlier version left in the folder, once. Its file stays as it is.
    pub fn open(db: &Database, folder: &Path) -> io::Result<Kept> {
        let mut new = std::fs::DirBuilder::new();
        new.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut new, 0o700);
        new.create(folder)?;
        let folder = std::path::absolute(folder)?;
        // Kept until all is saved, so that an earlier version changes nothing meanwhile.
        let (mut locks, mut is_open) = (vec![], false);
        let state = db.shared(NAME, || {
            // If the line broke off, this runs again, and those of the first time would be in its way.
            locks.clear();
            for name in ["state.lock", "work.lock"] {
                let lock = earlier(&folder.join(name));
                is_open = lock.is_err();
                locks.push(lock?);
            }
            take_over(&folder)
        });
        let state = state.map_err(|e| if is_open { io::Error::new(io::ErrorKind::WouldBlock, e) } else { e.into() })?;
        Ok(Kept { db: db.clone(), folder, state })
    }

    /// The right to do jobs, for as long as this is kept. Nothing if another program has it.
    pub fn work(&self) -> Result<Option<Held>, Error> {
        self.db.hold(WORK)
    }

    /// Whether that right is still ours. Another program can have it if the line to the database broke off.
    pub fn still_ours(&self, work: &Held) -> Result<(), Error> {
        self.db.look(|w| work.check(w))
    }

    /// Reads the state, changes it and saves it if it is another one then. No other program can do so in between. With `work`, only
    /// as long as that is ours. If the line breaks off, `change` can run again, but it counts once.
    pub fn change<T>(&self, work: Option<&Held>, mut change: impl FnMut(&mut State) -> T) -> Result<T, Error> {
        let mut done = None;
        let step = |before: &str| {
            let mut state = match serde_json::from_str(before) {
                Ok(state) => state,
                // Only a hand or another version does that. Without a new start, nothing would be done ever again.
                Err(_) => {
                    put_aside(&self.folder, before.as_bytes())?;
                    State::default()
                }
            };
            done = Some(change(&mut state));
            let after = json(&state)?;
            // What was done is not given as the answer, since the database keeps those for a day.
            Ok(((after != before).then_some(after), String::new()))
        };
        match work {
            Some(work) => self.state.change_while(work, step)?,
            None => self.state.change(step)?,
        };
        done.ok_or_else(|| Error::Other("Nothing was changed.".into()))
    }
}

/// The first state: that of the old file, if there is one.
fn take_over(folder: &Path) -> Result<String, Error> {
    let state = match std::fs::read(folder.join(OLD)) {
        Ok(text) => match serde_json::from_slice(&text) {
            Ok(state) => state,
            Err(_) => {
                put_aside(folder, &text)?;
                State::default()
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => State::default(),
        Err(e) => return Err(file(e)),
    };
    json(&state)
}

fn put_aside(folder: &Path, text: &[u8]) -> Result<(), Error> {
    std::fs::write(folder.join(BROKEN), text).map_err(file)
}

fn json(state: &State) -> Result<String, Error> {
    serde_json::to_string(state).map_err(|e| file(e.into()))
}

/// The lock of an earlier version. Nothing if there never was one.
fn earlier(path: &Path) -> Result<Option<File>, Error> {
    let lock = match OpenOptions::new().write(true).open(path) {
        Ok(lock) => lock,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(file(e)),
    };
    let since = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(Some(lock)),
            Err(TryLockError::Error(e)) => return Err(file(e)),
            Err(TryLockError::WouldBlock) if since.elapsed() > PATIENCE => {
                return Err(Error::Other("An earlier version of this program does its upkeep just now. Close it, or wait until it \
                                         is done."
                    .into()));
            }
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

fn file(e: io::Error) -> Error {
    Error::Other(format!("Can't use the old state of the upkeep: {e}."))
}

pub(crate) fn cant(e: Error) -> String {
    format!("Can't use the state of the upkeep. {e}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits { runs: 1, tokens: 100, for_a_run: 10 };

    /// Seconds after the start of a day in 2026, in UTC.
    fn at(seconds: i64, utc_offset: i32) -> Now {
        Now { at: UNIX_EPOCH + Duration::from_secs((20_600 * DAY + seconds) as u64), utc_offset }
    }

    fn due(key: &str, since: u64) -> Due {
        Due { key: key.into(), since: UNIX_EPOCH + Duration::from_secs(since) }
    }

    /// Whether a run is left at this time. If so, it is used up.
    fn runs(state: &mut State, now: Now) -> bool {
        state.new_day(now);
        let may = state.may("j", &due("k", 1), LIMITS, now).is_ok();
        if may {
            let (running, _) = state.begin("j", &due("k", 1), LIMITS);
            state.end(&running, 1, End::Done, now);
        }
        may
    }

    #[test]
    fn a_day_has_one_count_and_ends_at_midnight_where_the_user_is() {
        let mut s = State::default();
        // Late in the evening, two hours ahead of UTC.
        assert!(runs(&mut s, at(21 * HOUR, 120)));
        assert!(!runs(&mut s, at(22 * HOUR - 1, 120)));
        assert!(runs(&mut s, at(22 * HOUR, 120)));
        assert!(!runs(&mut s, at(DAY, 120)));
        // A week with the computer off gives one day's worth, not seven.
        assert!(runs(&mut s, at(8 * DAY, 120)));
        assert!(!runs(&mut s, at(8 * DAY + HOUR, 120)));
    }

    #[test]
    fn a_change_of_the_time_zone_gives_no_day_twice() {
        let mut s = State::default();
        assert!(runs(&mut s, at(10 * HOUR, -720)));
        // Around the world and back within an hour, over two borders between days. That can only bring the next day early.
        let hour = [(1, 840), (5, -720), (10, 840), (20, 0), (25, 840), (30, 0)];
        let more = hour.iter().filter(|(minutes, offset)| runs(&mut s, at(10 * HOUR + minutes * 60, *offset))).count();
        assert_eq!(more, 1);
        // It goes on two days later at the latest.
        assert!((0..48).any(|h| runs(&mut s, at(11 * HOUR + h * HOUR, 0))));
        // The change to summer time makes a day of 23 hours, which still counts as one.
        let mut s = State::default();
        assert!(runs(&mut s, at(0, 0)));
        assert!(runs(&mut s, at(23 * HOUR, 60)));
    }

    #[test]
    fn a_clock_that_was_wrong_neither_gives_a_day_twice_nor_stops_the_work_for_long() {
        let mut s = State::default();
        assert!(runs(&mut s, at(12 * HOUR, 0)));
        // A day ahead, and back, and ahead again.
        assert!(runs(&mut s, at(36 * HOUR, 0)));
        assert!(!runs(&mut s, at(13 * HOUR, 0)));
        assert!(!runs(&mut s, at(36 * HOUR, 0)));
        assert!(runs(&mut s, at(48 * HOUR, 0)));
        // Years ahead, and back.
        assert!(runs(&mut s, at(2_000 * DAY, 0)));
        assert!(!runs(&mut s, at(49 * HOUR, 0)));
        assert!(!runs(&mut s, at(60 * HOUR, 0)));
        assert!(runs(&mut s, at(72 * HOUR, 0)));
        assert!(!runs(&mut s, at(73 * HOUR, 0)));
    }

    #[test]
    fn a_failure_waits_before_the_next_try_unless_the_clock_was_set_back() {
        let limits = Limits { runs: 9, tokens: 0, for_a_run: 0 };
        let (mut s, item) = (State::default(), Item { job: "j".into(), key: "k".into() });
        let fail = |s: &mut State, now| {
            let (running, _) = s.begin("j", &due("k", 1), limits);
            s.end(&running, 0, End::Failed("no".into()), now);
        };
        // A job that needs no tokens can run without any.
        assert_eq!(s.may("j", &due("k", 1), limits, at(0, 0)), Ok(()));
        let limits = Limits { tokens: 1, ..limits };
        fail(&mut s, at(12 * HOUR, 0));
        assert_eq!(s.may("j", &due("k", 1), limits, at(12 * HOUR + 60, 0)), Err(Waits::Failed));
        assert_eq!(s.may("j", &due("other", 1), limits, at(12 * HOUR + 60, 0)), Ok(()));
        assert_eq!(s.may("j", &due("k", 1), limits, at(11 * HOUR, 0)), Ok(()));
        assert_eq!(s.may("j", &due("k", 1), limits, at(13 * HOUR, 0)), Ok(()));
        fail(&mut s, at(13 * HOUR, 0));
        assert_eq!(s.may("j", &due("k", 1), limits, at(16 * HOUR, 0)), Err(Waits::Failed));
        assert_eq!(s.may("j", &due("k", 1), limits, at(17 * HOUR, 0)), Ok(()));
        fail(&mut s, at(17 * HOUR, 0));
        assert_eq!(s.may("j", &due("k", 1), limits, at(90 * DAY, 0)), Err(Waits::SetAside));
        // What is new about it gets one try at a time.
        assert_eq!(s.may("j", &due("k", 2), limits, at(18 * HOUR, 0)), Err(Waits::Failed));
        assert_eq!(s.may("j", &due("k", 2), limits, at(21 * HOUR, 0)), Ok(()));
        assert_eq!((s.take_untold().len(), s.take_untold().len(), s.aside().len()), (1, 0, 1));
        let (running, _) = s.begin("j", &due("k", 2), limits);
        s.end(&running, 0, End::Failed("no".into()), at(21 * HOUR, 0));
        assert_eq!(s.may("j", &due("k", 2), limits, at(90 * DAY, 0)), Err(Waits::SetAside));
        assert_eq!((s.take_untold().len(), s.aside().len()), (1, 1));
        assert!(s.forgive(&item) && !s.forgive(&item));
        assert_eq!(s.may("j", &due("k", 1), limits, at(17 * HOUR, 0)), Ok(()));
    }

    fn open(folder: &Path) -> io::Result<Kept> {
        Kept::open(&Database::open(misan_database::testing::place(folder)).unwrap(), folder)
    }

    #[test]
    fn a_state_that_can_not_be_read_is_put_aside() {
        let (dir, broken) = (tempfile::tempdir().unwrap(), "{\"day\": ");
        let kept = open(dir.path()).unwrap();
        kept.state.change(|_| Ok((Some(broken.into()), String::new()))).unwrap();
        assert_eq!(kept.change(None, |s| s.day).unwrap(), 0);
        assert_eq!(std::fs::read_to_string(dir.path().join(BROKEN)).unwrap(), broken);
        kept.change(None, |s| s.day = 7).unwrap();
        assert_eq!(kept.change(None, |s| s.day).unwrap(), 7);
    }

    #[test]
    fn an_old_state_that_can_not_be_read_stays_and_the_count_begins_anew() {
        let (dir, broken) = (tempfile::tempdir().unwrap(), "{\"day\": ");
        std::fs::write(dir.path().join(OLD), broken).unwrap();
        let kept = open(dir.path()).unwrap();
        assert_eq!(kept.change(None, |s| s.day).unwrap(), 0);
        for name in [OLD, BROKEN] {
            assert_eq!(std::fs::read_to_string(dir.path().join(name)).unwrap(), broken);
        }
    }

    #[test]
    fn what_an_earlier_version_left_is_taken_over_once_and_not_while_that_works() {
        let dir = tempfile::tempdir().unwrap();
        let old = |day: i64| {
            let text = format!("{{\"day\": {day}, \"jobs\": {{\"j\": {{\"runs\": 3}}}}}}");
            std::fs::write(dir.path().join(OLD), &text).unwrap();
            text
        };
        old(1);
        let lock = File::create(dir.path().join("work.lock")).unwrap();
        lock.lock().unwrap();
        assert_eq!(open(dir.path()).err().unwrap().kind(), io::ErrorKind::WouldBlock);
        drop(lock);
        let lock = File::create(dir.path().join("state.lock")).unwrap();
        lock.lock().unwrap();
        assert_eq!(open(dir.path()).err().unwrap().kind(), io::ErrorKind::WouldBlock);
        let text = old(2);
        drop(lock);
        let kept = open(dir.path()).unwrap();
        assert_eq!(kept.change(None, |s| (std::mem::replace(&mut s.day, 5), s.jobs["j"].runs)).unwrap(), (2, 3));
        assert_eq!(std::fs::read_to_string(dir.path().join(OLD)).unwrap(), text);
        assert_eq!(open(dir.path()).unwrap().change(None, |s| s.day).unwrap(), 5);
    }

    #[test]
    fn a_line_that_breaks_while_the_old_state_is_taken_over_blocks_nobody() {
        let dir = tempfile::tempdir().unwrap();
        for lock in ["state.lock", "work.lock"] {
            File::create(dir.path().join(lock)).unwrap();
        }
        std::fs::write(dir.path().join(OLD), "{\"day\": 7}").unwrap();
        let place = misan_database::testing::place(dir.path());
        let db = Database::open(place.clone()).unwrap();
        // Makes the table, which the next lines need.
        db.shared("other", || Ok(String::new())).unwrap();
        let slow = std::thread::spawn({
            let place = place.clone();
            // The new state can't be saved meanwhile, and the line that waits for that ends.
            let sql = "DO $$ BEGIN LOCK TABLE misan.shared IN SHARE MODE;
                       LOOP
                           PERFORM pg_terminate_backend(pid) FROM pg_locks WHERE relation = 'misan.shared'::regclass AND NOT granted;
                           EXIT WHEN FOUND;
                           PERFORM pg_sleep(0.01);
                       END LOOP; END $$";
            move || misan_database::testing::beside(&place, sql)
        });
        // Once it has the table.
        let locked = "SELECT 'yes' FROM pg_locks WHERE relation = 'misan.shared'::regclass AND mode = 'ShareLock' AND granted";
        while misan_database::testing::ask(&place, locked).is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let kept = Kept::open(&db, dir.path());
        slow.join().unwrap();
        assert_eq!(kept.unwrap().change(None, |s| s.day).unwrap(), 7);
    }

    #[test]
    fn a_run_whose_end_was_saved_late_is_no_crash_and_only_that_run() {
        let limits = Limits { runs: 9, tokens: 100, for_a_run: 10 };
        let mut s = State::default();
        let late = |s: &mut State, end| {
            let running = s.begin("j", &due("k", 1), limits).0;
            Unsaved { running, spent: 4, end, now: at(0, 0) }
        };
        let first = late(&mut s, End::Stopped);
        let counts = |s: &State| (s.jobs["j"].runs, s.jobs["j"].tokens, s.jobs["j"].trouble.len());
        s.mend(&first);
        assert_eq!(counts(&s), (0, 4, 0));
        s.mend(&first);
        assert!(!s.after_a_crash(at(0, 0)));
        assert_eq!(counts(&s), (0, 4, 0));
        // Another program began one since.
        let _other = late(&mut s, End::Done);
        s.mend(&first);
        assert!(s.after_a_crash(at(0, 0)));
        assert_eq!(counts(&s), (1, 14, 1));
    }

    #[test]
    fn a_run_that_counted_as_a_crash_counts_as_its_program_says_if_that_was_alive() {
        let limits = Limits { runs: 9, tokens: 100, for_a_run: 10 };
        // One failure before, and then a run that another program takes for crashed.
        let crashed = || {
            let mut s = State::default();
            s.new_day(at(0, 0));
            let running = s.begin("j", &due("k", 1), limits).0;
            s.end(&running, 1, End::Failed("no".into()), at(0, 0));
            let running = s.begin("j", &due("k", 1), limits).0;
            assert!(s.after_a_crash(at(HOUR, 0)));
            (s, move |end| Unsaved { running: running.clone(), spent: 4, end, now: at(2 * HOUR, 0) })
        };
        let of = |s: &State| {
            let of = &s.jobs["j"];
            (of.runs, of.tokens, of.trouble.get("k").map(|t| (t.failures, t.at - 20_600 * DAY, t.why.clone())))
        };
        let (s, _) = crashed();
        assert_eq!(of(&s), (2, 11, Some((2, HOUR, CRASHED.into()))));
        let (mut s, late) = crashed();
        s.mend(&late(End::Stopped));
        assert_eq!(of(&s), (1, 5, Some((1, 0, "no".into()))));
        // Once is enough.
        s.mend(&late(End::Stopped));
        assert_eq!(of(&s), (1, 5, Some((1, 0, "no".into()))));
        let (mut s, late) = crashed();
        s.mend(&late(End::Failed("really".into())));
        assert_eq!(of(&s), (2, 5, Some((2, 2 * HOUR, "really".into()))));
        // Whoever asked what is due before it was done does not do it again right away.
        let (mut s, late) = crashed();
        s.mend(&late(End::Done));
        assert_eq!(of(&s), (2, 5, Some((0, HOUR, String::new()))));
        assert_eq!(s.may("j", &due("k", 1), limits, at(HOUR + 60, 0)), Err(Waits::Failed));
        assert!(s.aside().is_empty());
        // What came since stays: that the user forgave it, and the count of a new day.
        let (mut s, late) = crashed();
        s.forgive(&Item { job: "j".into(), key: "k".into() });
        s.new_day(at(DAY, 0));
        let _other = s.begin("j", &due("k", 1), limits);
        s.mend(&late(End::Failed("really".into())));
        assert_eq!(of(&s), (1, 10, None));
        assert!(s.running.is_some());
        // After a day, nobody comes back any more.
        let (mut s, _) = crashed();
        s.new_day(at(3 * DAY, 0));
        assert!(s.crashed.is_empty());
    }
}
