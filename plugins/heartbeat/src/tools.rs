//! The tools of a conversation: the user agrees to a task, and the agent keeps it up to date.

use crate::state::{is_name, seconds, Status, Task};
use crate::Heartbeat;
use futures::future::BoxFuture;
use misan_harness::guard::Job;
use misan_harness::place::{Place, BEFORE};
use misan_harness::plugin::Registry;
use misan_harness::tools::jobs::Notices;
use misan_harness::settings::{display, Below, Settings};
use misan_harness::tools::{args, blocking, Access, Output, Paths, Plan, Spec, Tool};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

/// Tasks that are open at the same time.
const MOST: usize = 20;
/// Files and folders that are looked through for keys before the user is asked.
const LOOKS_AT: usize = 20_000;

pub(crate) fn all(of: &Heartbeat, to: &mut Registry) {
    let start = json!({
        "type": "object",
        "properties": {
            "name": {"type": "string", "description": "Short, with a to z, 0 to 9 and hyphens. That of a task that is there changes it"},
            "goal": {"type": "string", "description": "What should come of it, so that it can be understood without this conversation"},
            "done_when": {"type": "string", "description": "How to tell that it is done, or when to stop"},
            "next": {"type": "string", "description": "The first step, small enough for one round"},
            "folder": {"type": "string", "description": "The whole path of the one folder in which the rounds may change files. Leave it out if reading is enough"},
            "web": {"type": "boolean", "description": "Whether the rounds may read web pages. They can't use your memory then, so put all that they need into the goal"},
            "every_hours": {"type": "integer", "minimum": 1, "maximum": 720, "description": "The least hours between two rounds. Default: 1"},
            "due": {"type": "string", "description": "The day by which it should be done, such as 2026-12-24"}
        },
        "required": ["name", "goal", "done_when", "next"],
        "additionalProperties": false
    });
    let update = json!({
        "type": "object",
        "properties": {
            "name": {"type": "string"},
            "status": {"enum": ["open", "waiting", "done", "stopped"], "description": "waiting: until the user did or said something. A stopped one needs LongTask to begin again"},
            "next": {"type": "string", "description": "The next step"},
            "note": {"type": "string", "description": "For the log, such as what the user decided"}
        },
        "required": ["name"],
        "additionalProperties": false
    });
    let read = json!({
        "type": "object",
        "properties": {"name": {"type": "string", "description": "Leave it out for a list of all, also of those that ended"}},
        "additionalProperties": false
    });
    let about = "Sets up a task that you work on by yourself while nobody is there, one step in a round, until it is done. The user is asked first.";
    let settings = to.settings().clone();
    let one = |which, spec| LongTasks { which, spec, of: of.clone(), settings: settings.clone(), utc_offset: to.utc_offset(), others: to.notices(), place: to.place().cloned() };
    let tools = [
        one(Which::Start, Spec::new("LongTask", about, start)),
        one(Which::Update, Spec::new("LongTaskUpdate", "Changes where a long task stands.", update)),
        one(Which::Read, Spec::new("LongTaskRead", "Shows a long task with its log, or all of them.", read)),
    ];
    tools.into_iter().for_each(|t| to.main_tool(t));
}

#[derive(Clone, Copy)]
enum Which {
    Start,
    Update,
    Read,
}

struct LongTasks {
    which: Which,
    spec: Spec,
    of: Heartbeat,
    settings: Arc<Settings>,
    utc_offset: i32,
    /// For what can hold text by others.
    others: Notices,
    place: Option<Place>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    name: String,
    goal: String,
    done_when: String,
    next: String,
    folder: Option<String>,
    #[serde(default)]
    web: bool,
    every_hours: Option<u32>,
    due: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    name: String,
    status: Option<Status>,
    next: Option<String>,
    note: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    name: Option<String>,
}

fn is_day(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 10 && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
}

/// The real path of a folder that the rounds may change files in, and whether all of it could be looked at.
fn folder(settings: &Settings, given: &str) -> Result<(PathBuf, bool), String> {
    let given = Path::new(given);
    if !given.is_absolute() {
        return Err("Give the whole path of the folder.".into());
    }
    let inside = Paths::of(settings.project(), given.to_str()).ok().filter(|p| p.real().iter().all(|r| settings.in_project(r)));
    let real = match inside {
        Some(p) if settings.may_change(&p) => given.canonicalize().map_err(|e| format!("{} can't be opened: {e}.", display(given)))?,
        Some(_) => return Err(format!("{} is protected.", display(given))),
        None => settings.may_grant(given)?,
    };
    if !real.is_dir() {
        return Err(format!("{} is not a folder.", display(&real)));
    }
    match settings.keys_below(&real, LOOKS_AT) {
        Below::Nothing => Ok((real, true)),
        Below::NotAll => Ok((real, false)),
        Below::Keys(file) => Err(format!("{} holds keys or passwords, in {}. Take the folder in it that you need.", display(&real), display(&file))),
    }
}

impl LongTasks {
    /// The task that the user is asked about, and the question.
    fn task(&self, a: &Start, by_others: bool) -> Result<(Task, String), String> {
        if !is_name(&a.name) {
            return Err("A name has only a to z, 0 to 9 and hyphens, and up to 60 of them.".into());
        }
        if [&a.goal, &a.done_when, &a.next].iter().any(|t| t.trim().is_empty() || t.len() > 4_000) {
            return Err("goal, done_when and next each need a text of up to 4,000 bytes.".into());
        }
        if let Some(d) = a.due.as_ref().filter(|d| !is_day(d)) {
            return Err(format!("due must be a day such as 2026-12-24, not {d:?}."));
        }
        let all = self.of.tasks()?;
        let old = all.iter().find(|t| t.name == a.name);
        if all.iter().filter(|t| t.is_open() && t.name != a.name).count() >= MOST {
            return Err(format!("There are {MOST} open long tasks already. End one first."));
        }
        let place = a.folder.as_deref().map(|f| folder(&self.settings, f)).transpose()?;
        let every_hours = a.every_hours.unwrap_or(1).clamp(1, 720);
        let what = if old.is_some() { "change the long task" } else { "work alone on the long task" };
        let mut says = format!("Let the agent {what} {:?}, also while you are away, at most once in {every_hours} h?\nGoal: {}\nDone when: {}", a.name, a.goal.trim(), a.done_when.trim());
        says += &match &place {
            Some((f, all)) => format!(
                "\nIt may change files in {} and all folders in it without asking.{}",
                display(f),
                if *all { "" } else { " Not all in it could be looked at, so there may be files with keys or passwords." }
            ),
            None => "\nIt changes no files.".into(),
        };
        if a.web {
            says += "\nIt may read any web page without asking. A page could try to get at what it reads on this computer meanwhile.";
        }
        let task = Task {
            name: a.name.clone(),
            goal: a.goal.trim().into(),
            done_when: a.done_when.trim().into(),
            folder: place.map(|(f, _)| f),
            web: a.web,
            every_hours,
            due: a.due.clone(),
            next: a.next.trim().into(),
            log: old.map(|t| t.log.clone()).unwrap_or_default(),
            had_web: a.web || by_others || old.is_some_and(Task::by_others),
            next_at: seconds(SystemTime::now()),
            ..Task::default()
        };
        Ok((task, says))
    }

    fn update(&self, a: Update, by_others: bool) -> Result<String, String> {
        self.of.files.change_task(&a.name, |t| {
            if t.status == Status::Stopped {
                return Err("It is stopped. Only LongTask can begin it again, since the user has to agree.".into());
            }
            let now = seconds(SystemTime::now());
            if let Some(s) = a.status {
                // Whoever opens it wants it to go on now.
                if s == Status::Open {
                    (t.failures, t.next_at) = (0, now);
                }
                t.status = s;
            }
            // Someone else may have asked for these words.
            t.had_web |= by_others && (a.next.is_some() || a.note.is_some());
            a.next.iter().for_each(|n| t.next = n.trim().into());
            a.note.iter().for_each(|n| t.note(now, n));
            Ok(if self.is_shared() { "Saved.".into() } else { format!("Saved.\n{}", t.line(!t.by_others())) })
        })
    }

    fn is_shared(&self) -> bool {
        self.place.as_ref().is_some_and(Place::is_shared)
    }

    /// Where others read, the tasks count as something from elsewhere.
    fn tells(&self, text: String) -> String {
        match &self.place {
            Some(p) if p.is_shared() => p.tells(&[BEFORE.to_string()], text),
            _ => text,
        }
    }

    /// `by_others` says whether the conversation held text by others.
    fn call(&self, input: &Value, says: Option<&String>, by_others: bool) -> Result<String, String> {
        match self.which {
            Which::Start => {
                // Again, since the folder may lead somewhere else by now, or hold something else.
                let (task, now) = self.task(&args("LongTask", input)?, by_others)?;
                if says != Some(&now) {
                    return Err("The folder or the task changed meanwhile, so nothing was set up.".into());
                }
                self.of.files.put(&task)?;
                Ok(format!("The long task {} is set up. Its first round comes within about an hour, outside of quiet hours.", task.name))
            }
            Which::Update => self.update(args("LongTaskUpdate", input)?, by_others),
            Which::Read => {
                self.place.iter().try_for_each(Place::may_look_elsewhere)?;
                match args::<Read>("LongTaskRead", input)?.name {
                Some(name) => {
                    let t = self.of.task(&name)?;
                    let whole = t.whole(50, self.utc_offset);
                    if !t.by_others() {
                        return Ok(self.tells(whole));
                    }
                    // Not as the result, which would count as the harness's own words.
                    self.others.send_by_others(&format!("The long task {name}. Its rounds read web pages, or others were heard where it was changed, so the log and the next step can hold what they said."), &self.tells(whole));
                    Ok("It comes in the next message.".into())
                }
                None => {
                    let all: Vec<_> = self.of.tasks()?.iter().map(|t| t.line(!t.by_others())).collect();
                    Ok(if all.is_empty() { "There are no long tasks.".into() } else { self.tells(all.join("\n")) })
                }
                }
            }
        }
    }
}

impl Tool for LongTasks {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        match self.which {
            Which::Start => {
                let (_, says) = self.task(&args("LongTask", input)?, false)?;
                Ok(Plan { always_ask: true, says: Some(says), own_text: true, ..Access::Outside.into() })
            }
            Which::Update => args::<Update>("LongTaskUpdate", input).map(|_| Access::Own.into()),
            Which::Read => args::<Read>("LongTaskRead", input).map(|_| Access::Own.into()),
        }
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let me = LongTasks { which: self.which, spec: self.spec.clone(), of: self.of.clone(), settings: self.settings.clone(), utc_offset: self.utc_offset, others: self.others.clone(), place: self.place.clone() };
        blocking(move || me.call(job.input(), job.says().map(|s| s.to_string()).as_ref(), job.heard_others()).into())
    }
}
