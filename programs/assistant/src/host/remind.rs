//! Reminders that the agent keeps for the people in a conversation, and tasks that it sets itself for a time. They come on time, or once
//! the program runs again.

use super::line;
use futures::future::BoxFuture;
use jiff::{civil::DateTime, tz::TimeZone, Span, Timestamp, ZonedDateTime};
use misan_harness::guard::Job;
use misan_harness::tools::{Access, Output, Plan, Spec, Tool};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Open reminders for each thread. Someone could else fill it with them.
const MOST: usize = 20;
const LONGEST: usize = 500;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Every {
    Day,
    Week,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Reminder {
    pub id: u64,
    pub thread: u64,
    /// Who asked for it, and is pinged. It is 0 if the agent set it while nobody asked, and then it is for the owner.
    pub who: u64,
    pub at: Timestamp,
    pub text: String,
    pub every: Option<Every>,
    /// The agent gets the text as a task, and it is not posted.
    #[serde(default)]
    pub task: bool,
    /// What the owner wrote when they asked for the task. The text above is by the agent.
    #[serde(default)]
    pub asked: Option<String>,
    /// The day and time that were meant, in local time, for one that repeats. `at` can be another, such as on a day that skips this time or
    /// after the time zone changed.
    #[serde(default)]
    pub local: Option<DateTime>,
    /// Who caused the turn in which a task was set, for the limit of questions. That can be someone else than `who`, if the owner wrote in the
    /// middle of it.
    #[serde(default)]
    pub cause: Option<u64>,
}

/// When one is to come. `meant` is the local time that was asked for, which a day can skip.
#[derive(Debug, PartialEq)]
struct When {
    at: Timestamp,
    meant: Option<DateTime>,
}

impl From<Timestamp> for When {
    fn from(at: Timestamp) -> When {
        When { at, meant: None }
    }
}

#[derive(Default, Deserialize, Serialize)]
struct All {
    last: u64,
    open: Vec<Reminder>,
}

pub struct Reminders {
    file: PathBuf,
    all: Mutex<All>,
    zone: TimeZone,
}

impl Reminders {
    pub fn open(file: PathBuf) -> io::Result<Reminders> {
        let all = match std::fs::read(&file) {
            Ok(b) => serde_json::from_slice(&b)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => All::default(),
            Err(e) => return Err(e),
        };
        Ok(Reminders { file, all: Mutex::new(all), zone: TimeZone::system() })
    }

    fn all(&self) -> MutexGuard<'_, All> {
        self.all.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn save(&self, all: &All) -> io::Result<()> {
        let new = self.file.with_extension("new");
        std::fs::write(&new, serde_json::to_vec(all)?)?;
        std::fs::rename(new, &self.file)
    }

    fn local(&self, at: Timestamp) -> String {
        at.to_zoned_datetime(self.zone.clone()).strftime("%A %Y-%m-%d %H:%M").to_string()
    }

    #[allow(clippy::too_many_arguments)]
    fn add(&self, thread: u64, who: u64, when: impl Into<When>, text: &str, every: Option<Every>, task: bool, asked: Option<(String, u64)>) -> Result<String, String> {
        let When { at, meant } = when.into();
        let (asked, cause) = asked.unzip();
        let mut all = self.all();
        if all.open.iter().filter(|r| r.thread == thread).count() >= MOST {
            return Err(format!("There are {MOST} open reminders here already. Take one back first, with its number in `cancel`: {}.", all.open.iter().filter(|r| r.thread == thread).map(|r| r.id.to_string()).collect::<Vec<_>>().join(", ")));
        }
        if let Some(same) = all.open.iter().find(|r| (r.thread, r.at, &r.every, r.task, r.text.as_str()) == (thread, at, &every, task, text)) {
            return Err(format!("This is set already, as reminder {}. To take it back, give its number in `cancel`.", same.id));
        }
        all.last += 1;
        let id = all.last;
        let local = every.is_some().then(|| meant.unwrap_or_else(|| at.to_zoned_datetime(self.zone.clone()).datetime()));
        all.open.push(Reminder { id, thread, who, at, text: text.into(), every, task, asked, local, cause });
        if let Err(e) = self.save(&all) {
            all.open.pop();
            return Err(format!("It could not be saved: {e}"));
        }
        Ok(format!("Reminder {id} is set for {}. It is {} now. Reminders with cancel={id} takes it back.", self.local(at), self.local(Timestamp::now())))
    }

    /// Only the person who asked for one can take it back, or the owner.
    fn cancel(&self, thread: u64, id: u64, by: u64, owner: u64) -> Result<String, String> {
        let mut all = self.all();
        let at = all.open.iter().position(|r| r.id == id && r.thread == thread).ok_or("There is no such reminder in this thread.")?;
        if by != owner && by != all.open[at].who {
            return Err("Someone else asked for this one. Only they or your owner can have it cancelled.".into());
        }
        let old = all.open.remove(at);
        if let Err(e) = self.save(&all) {
            all.open.insert(at, old);
            return Err(format!("It could not be saved: {e}"));
        }
        Ok(format!("Reminder {id} is cancelled."))
    }

    fn list(&self, thread: u64) -> String {
        let all = self.all();
        let mut text = format!("It is {} now.", self.local(Timestamp::now()));
        for r in all.open.iter().filter(|r| r.thread == thread) {
            let every = match r.every {
                Some(Every::Day) => ", every day",
                Some(Every::Week) => ", every week",
                None => "",
            };
            text += &format!("\n{}{}: {}{every}: {}", r.id, if r.task { " (task)" } else { "" }, self.local(r.at), line(&r.text, 100));
        }
        text
    }

    /// Those that are due.
    pub fn due(&self, now: Timestamp) -> Vec<Reminder> {
        self.all().open.iter().filter(|r| r.at <= now).cloned().collect()
    }

    /// One was posted. What repeats is set for the next time that is still to come.
    pub fn done(&self, id: u64, now: Timestamp) -> io::Result<()> {
        let mut all = self.all();
        let Some(at) = all.open.iter().position(|r| r.id == id) else { return Ok(()) };
        let step = match all.open[at].every {
            Some(Every::Day) => Some(Span::new().days(1)),
            Some(Every::Week) => Some(Span::new().weeks(1)),
            None => None,
        };
        // In local time, so that 9:00 stays 9:00 when the clocks change.
        let mut local = all.open[at].local.unwrap_or_else(|| all.open[at].at.to_zoned_datetime(self.zone.clone()).datetime());
        let next = step.and_then(|step| {
            loop {
                local = local.checked_add(step).ok()?;
                let next = local.to_zoned_datetime(self.zone.clone()).ok()?.timestamp();
                if next > now {
                    return Some((next, local));
                }
            }
        });
        match next {
            Some((next, local)) => (all.open[at].at, all.open[at].local) = (next, Some(local)),
            None => drop(all.open.remove(at)),
        }
        self.save(&all)
    }

    /// When it is to be, from what the model gave.
    fn time(&self, input: &Value, now: &ZonedDateTime) -> Result<When, String> {
        let mut meant = None;
        let at = match (input["in_minutes"].as_u64(), input["at"].as_str()) {
            (Some(m), None) => now.checked_add(Span::new().try_minutes(m as i64).map_err(|_| "That is too far away.")?),
            (None, Some(t)) => {
                let t: DateTime = t.trim().replace(' ', "T").parse().map_err(|_| "Write `at` like 2026-01-31T09:00, in local time.")?;
                meant = Some(t);
                t.to_zoned_datetime(self.zone.clone())
            }
            _ => return Err("Give either in_minutes or at.".into()),
        };
        let at = at.map_err(|_| "That is no time that can be used.")?;
        if at <= *now {
            return Err(format!("That is over already: it is {} now.", self.local(now.timestamp())));
        }
        Ok(When { at: at.timestamp(), meant })
    }
}

/// Sets a reminder, or shows and cancels those of a thread.
pub(super) struct RemindTool {
    spec: Spec,
    sets: bool,
    /// Whether the agent has tools to do a task.
    works: bool,
    thread: u64,
    owner: u64,
    who: Who,
    all: Arc<Reminders>,
}

/// Whose message is being answered, what it says if it is by the owner, and who caused the turn.
pub(super) type Who = Arc<dyn Fn() -> (u64, Option<String>, u64) + Send + Sync>;

pub(super) fn tools(thread: u64, works: bool, owner: u64, who: Who, all: &Arc<Reminders>) -> [RemindTool; 2] {
    let set = json!({
        "type": "object",
        "properties": {
            "text": {"type": "string", "description": "What to post then, as a message to the person"},
            "in_minutes": {"type": "integer", "minimum": 1},
            "at": {"type": "string", "description": "Local time instead of in_minutes, such as 2026-01-31T09:00"},
            "every": {"type": "string", "enum": ["day", "week"], "description": "Repeats it"},
            "task": {"type": "boolean", "description": "Nothing is posted. You get the text at that time, and work on it. Only for your owner"},
            "cancel": {"type": "integer", "description": "Takes back the reminder with this number, and sets none. Then leave out all else"}
        },
        "additionalProperties": false
    });
    let show = json!({
        "type": "object",
        "properties": {"cancel": {"type": "integer", "description": "The number of one to cancel"}},
        "additionalProperties": false
    });
    let about = "Posts a message here at a later time, and pings the person who asked, or gives you a task then. For a date, call Reminders first: it tells the time now. To take one back, give only its number in `cancel`. Reminders shows the numbers.";
    let one = |sets, spec| RemindTool { spec, sets, works, thread, owner, who: who.clone(), all: all.clone() };
    [
        one(true, Spec::new("Remind", about, set)),
        one(false, Spec::new("Reminders", "Tells the time now, and shows the reminders of this thread. With `cancel`, takes one back, also a task or a daily one.", show)),
    ]
}

/// The reminder to take back. None has the number 0.
fn cancels(input: &Value) -> Option<u64> {
    input["cancel"].as_u64().filter(|id| *id > 0)
}

impl Tool for RemindTool {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        if !input["cancel"].is_null() && !input["cancel"].is_u64() {
            return Err("`cancel` is the number of one reminder. Reminders shows the numbers.".into());
        }
        // Models fill in fields that they don't need.
        let has_text = ["text", "at"].iter().any(|f| input[*f].as_str().is_some_and(|t| !t.trim().is_empty()));
        if self.sets && cancels(input).is_some() && (has_text || input["in_minutes"].as_u64().is_some_and(|m| m > 0)) {
            return Err("One call either takes a reminder back or sets one, so nothing was done. To move one, take it back with `cancel` alone, and then set the new one without `cancel`.".into());
        }
        if self.sets && cancels(input).is_none() {
            let text = input["text"].as_str().unwrap_or_default().trim();
            if text.is_empty() || text.chars().count() > LONGEST {
                return Err(format!("Remind needs a text of at most {LONGEST} characters."));
            }
        }
        if input["task"] == true && cancels(input).is_none() && !self.works {
            return Err("You have no tools here to do a task. Leave out `task`.".into());
        }
        // Each one is work for the model, which no limit for messages counts.
        if input["task"] == true && (self.who)().0 != self.owner {
            return Err("Only your owner can have you do tasks later. Leave out `task` to set a reminder.".into());
        }
        Ok(Access::Own.into())
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let input = job.input();
        let (who, asked, cause) = (self.who)();
        // Models give it to either tool.
        let result = if let Some(id) = cancels(input) {
            self.all.cancel(self.thread, id, who, self.owner)
        } else if self.sets {
            let is_task = input["task"] == true;
            let every = match input["every"].as_str() {
                Some("day") => Some(Every::Day),
                Some("week") => Some(Every::Week),
                _ => None,
            };
            let at = self.all.time(input, &ZonedDateTime::now().with_time_zone(self.all.zone.clone()));
            at.and_then(|at| self.all.add(self.thread, who, at, input["text"].as_str().unwrap_or_default().trim(), every, is_task, asked.filter(|_| is_task).map(|a| (a, cause))))
        } else {
            Ok(self.all.list(self.thread))
        };
        Box::pin(async move { result.into() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn open(dir: &tempfile::TempDir) -> Reminders {
        Reminders { zone: TimeZone::get("Europe/Berlin").unwrap(), ..Reminders::open(dir.path().join("reminders.json")).unwrap() }
    }

    #[test]
    fn one_is_kept_over_a_restart_and_goes_once_it_was_posted() {
        let dir = tempfile::tempdir().unwrap();
        open(&dir).add(1, 7, at("2026-01-10T08:00:00Z"), "tea", None, false, None).unwrap();
        let r = open(&dir);
        assert!(r.due(at("2026-01-10T07:59:00Z")).is_empty());
        let now = at("2026-01-10T08:00:00Z");
        let due = r.due(now);
        assert!(due.len() == 1 && due[0].who == 7 && due[0].text == "tea");
        r.done(due[0].id, now).unwrap();
        assert!(open(&dir).due(at("2030-01-01T00:00:00Z")).is_empty());
    }

    #[test]
    fn a_daily_one_keeps_its_hour_and_does_not_catch_up() {
        let dir = tempfile::tempdir().unwrap();
        let r = open(&dir);
        // 9:00 in Berlin, before the clocks change on 29 March 2026.
        r.add(1, 7, at("2026-03-27T08:00:00Z"), "tea", Some(Every::Day), false, None).unwrap();
        // The computer was off for three days.
        let now = at("2026-03-30T10:00:00Z");
        r.done(1, now).unwrap();
        assert!(r.due(at("2026-03-31T06:59:00Z")).is_empty());
        assert_eq!(r.due(at("2026-03-31T07:00:00Z")).len(), 1);
    }

    #[test]
    fn a_time_that_one_day_skips_is_back_on_the_next() {
        let dir = tempfile::tempdir().unwrap();
        // 2:30 in Berlin, which 29 March 2026 does not have.
        open(&dir).add(1, 7, at("2026-03-28T01:30:00Z"), "tea", Some(Every::Day), false, None).unwrap();
        for (now, next) in [("2026-03-28T01:30:00Z", "2026-03-29T01:30:00Z"), ("2026-03-29T01:30:00Z", "2026-03-30T00:30:00Z")] {
            // Also over a restart.
            open(&dir).done(1, at(now)).unwrap();
            assert_eq!(open(&dir).due(at("2030-01-01T00:00:00Z"))[0].at, at(next));
        }
    }

    #[test]
    fn one_that_begins_on_a_day_without_its_time_has_it_from_the_next_on() {
        let dir = tempfile::tempdir().unwrap();
        let r = open(&dir);
        let first = r.time(&json!({"at": "2026-03-29T02:30"}), &at("2026-03-28T12:00:00Z").to_zoned_datetime(r.zone.clone())).unwrap();
        r.add(1, 7, first, "tea", Some(Every::Day), false, None).unwrap();
        r.done(1, at("2026-03-29T01:30:00Z")).unwrap();
        assert_eq!(r.due(at("2030-01-01T00:00:00Z"))[0].at, at("2026-03-30T00:30:00Z"));
    }

    #[test]
    fn a_weekly_one_keeps_its_day_in_another_time_zone() {
        let dir = tempfile::tempdir().unwrap();
        let there = |zone: &str| Reminders { zone: TimeZone::get(zone).unwrap(), ..open(&dir) };
        // Monday at 22:00 in New York, which is Tuesday in Berlin.
        there("America/New_York").add(1, 7, at("2026-06-02T02:00:00Z"), "tea", Some(Every::Week), false, None).unwrap();
        for (zone, now, next) in [
            ("Europe/Berlin", "2026-06-02T02:00:00Z", "2026-06-08T20:00:00Z"),
            ("America/New_York", "2026-06-08T20:00:00Z", "2026-06-16T02:00:00Z"),
        ] {
            there(zone).done(1, at(now)).unwrap();
            assert_eq!(open(&dir).due(at("2030-01-01T00:00:00Z"))[0].at, at(next), "{zone}");
        }
    }

    #[test]
    fn a_thread_only_reaches_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let r = open(&dir);
        r.add(1, 7, at("2030-01-01T00:00:00Z"), "secret", None, false, None).unwrap();
        assert!(r.cancel(2, 1, 1, 1).is_err() && !r.list(2).contains("secret") && r.list(1).contains("secret"));
        // Not by someone else, but by whoever asked and by the owner.
        assert!(r.cancel(1, 1, 8, 9).is_err());
        r.cancel(1, 1, 7, 9).unwrap();
        for i in 0..MOST {
            r.add(1, 7, at("2030-01-01T00:00:00Z"), &format!("x{i}"), None, false, None).unwrap();
        }
        let full = r.add(1, 7, at("2030-01-01T00:00:00Z"), "x", None, false, None).unwrap_err();
        assert!(full.contains("`cancel`: 2, 3, "), "{full}");
        r.cancel(1, 2, 9, 9).unwrap();
        assert!(r.add(1, 7, at("2030-01-01T00:00:00Z"), "x1", None, false, None).unwrap_err().contains("already, as reminder 3"));
        r.add(1, 7, at("2030-01-01T00:00:00Z"), "x", None, false, None).unwrap();
        assert!(r.add(1, 7, at("2030-01-01T00:00:00Z"), "x", None, false, None).is_err() && r.add(2, 7, at("2030-01-01T00:00:00Z"), "x", None, false, None).is_ok());
    }

    #[test]
    fn times_are_local_and_still_to_come() {
        let dir = tempfile::tempdir().unwrap();
        let r = open(&dir);
        let now = at("2026-01-10T08:00:00Z").to_zoned_datetime(r.zone.clone());
        assert_eq!(r.time(&json!({"at": "2026-01-10T10:30"}), &now).map(|w| w.at), Ok(at("2026-01-10T09:30:00Z")));
        assert_eq!(r.time(&json!({"at": "2026-01-10 10:30"}), &now).map(|w| w.at), Ok(at("2026-01-10T09:30:00Z")));
        assert_eq!(r.time(&json!({"in_minutes": 5}), &now).map(|w| w.at), Ok(at("2026-01-10T08:05:00Z")));
        for wrong in [json!({}), json!({"at": "2026-01-10T09:00"}), json!({"at": "soon"}), json!({"in_minutes": 0}), json!({"in_minutes": 5, "at": "2026-01-11T09:00"})] {
            assert!(r.time(&wrong, &now).is_err(), "{wrong}");
        }
        assert!(r.time(&json!({"in_minutes": u64::MAX}), &now).is_err());
    }
}
