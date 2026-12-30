//! What is kept between looks: the counts of the day and what failed. One small file, and locks for those who use it.

use crate::{Due, Item, Now, SetAside, Waits, FAILURES};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Write};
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

const STATE: &str = "upkeep.json";
const HOUR: i64 = 60 * 60;
const DAY: i64 = 24 * HOUR;
/// How long to wait after the first failure, and after the second. A lost connection should not use up all tries at once.
const WAITS: [i64; 2] = [HOUR / 2, 4 * HOUR];
/// A failure this old does not count any more.
const OLD: i64 = 30 * DAY;
/// How long to wait for another program that changes the state, which takes only a moment.
const PATIENCE: Duration = Duration::from_secs(2);

/// Times are seconds since 1970 in UTC.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct State {
    /// The day of the counts on the user's calendar, as days since 1970, and when it began.
    day: i64,
    since: i64,
    jobs: BTreeMap<String, OfJob>,
    /// Still there when a program begins to work: the last one crashed.
    running: Option<Running>,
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
    job: String,
    key: String,
    #[serde(default)]
    since: i64,
    /// Counted in advance.
    tokens: u64,
}

pub(crate) enum End {
    /// Whether that is true is only known after [`State::check`].
    Done,
    /// It counts neither as a run nor as a failure.
    Stopped,
    Failed(String),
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
                job.trouble.retain(|_, t| t.failures >= FAILURES || at - t.at < OLD);
            }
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
        let running = Running { job: job.into(), key: due.key.clone(), since: moment(due.since), tokens: limits.for_a_run };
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
        let spent = running.tokens;
        self.end(&running, spent, End::Failed("the program ended in the middle of it".into()), now);
        true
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

    pub fn forgive(&mut self, item: &Item) -> bool {
        self.jobs.get_mut(&item.job).is_some_and(|of| of.trouble.remove(&item.key).is_some())
    }
}

/// A file that is locked until this is dropped.
pub(crate) struct Held(pub File);

impl Drop for Held {
    fn drop(&mut self) {
        // To close the file is not enough: a program that is being started right now has it too for a moment.
        let _ = self.0.unlock();
    }
}

/// The folder with the state. The system lets go of each lock if a program ends, however it does.
pub(crate) struct Files {
    pub folder: PathBuf,
}

impl Files {
    pub fn open(folder: &Path) -> io::Result<Files> {
        let mut new = std::fs::DirBuilder::new();
        new.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut new, 0o700);
        new.create(folder)?;
        Ok(Files { folder: std::path::absolute(folder)? })
    }

    /// Locked by every program in which the user waits for an answer.
    pub fn busy(&self) -> PathBuf {
        self.folder.join("busy.lock")
    }

    /// The right to do jobs, for as long as this is kept. Nothing if another program has it.
    pub fn work(&self) -> Result<Option<Held>, String> {
        let file = lock_file(&self.folder.join("work.lock")).map_err(cant)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Held(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(cant(e)),
        }
    }

    /// Reads the state, changes it and saves it if it is another one then. No other program can do so in between.
    pub fn change<T>(&self, change: impl FnOnce(&mut State) -> T) -> Result<T, String> {
        let _alone = self.hold()?;
        let path = self.folder.join(STATE);
        let before = match std::fs::read(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
            Err(e) => return Err(cant(e)),
        };
        let mut state = match serde_json::from_slice(&before) {
            Ok(state) => state,
            Err(_) if before.is_empty() => State::default(),
            // Only a damaged disk or a hand does that. Without a new start, nothing would be done ever again.
            Err(_) => {
                std::fs::rename(&path, self.folder.join("upkeep.broken.json")).map_err(cant)?;
                State::default()
            }
        };
        let done = change(&mut state);
        let after = serde_json::to_vec_pretty(&state).map_err(|e| cant(e.into()))?;
        if after != before {
            // It is there whole or not at all, whatever happens meanwhile.
            let mut new = tempfile::NamedTempFile::new_in(&self.folder).map_err(cant)?;
            new.write_all(&after).and_then(|()| new.as_file().sync_all()).map_err(cant)?;
            new.persist(&path).map_err(|e| cant(e.error))?;
        }
        Ok(done)
    }

    fn hold(&self) -> Result<Held, String> {
        let file = lock_file(&self.folder.join("state.lock")).map_err(cant)?;
        let since = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Held(file)),
                Err(TryLockError::Error(e)) => return Err(cant(e)),
                Err(TryLockError::WouldBlock) if since.elapsed() > PATIENCE => {
                    return Err("Another program is changing the state of the upkeep and does not finish.".into());
                }
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }
}

pub(crate) fn lock_file(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).truncate(false).write(true).open(path)
}

fn cant(e: io::Error) -> String {
    format!("Can't use the state of the upkeep: {e}.")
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

    #[test]
    fn a_state_that_can_not_be_read_is_put_aside() {
        let dir = tempfile::tempdir().unwrap();
        let files = Files::open(dir.path()).unwrap();
        std::fs::write(dir.path().join(STATE), "{\"day\": ").unwrap();
        assert_eq!(files.change(|s| s.day).unwrap(), 0);
        assert!(dir.path().join("upkeep.broken.json").exists());
        files.change(|s| s.day = 7).unwrap();
        assert_eq!(files.change(|s| s.day).unwrap(), 7);
    }
}
