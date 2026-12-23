//! The task list of a session. All its agents share it.

use super::*;
use crate::plugin::{Hooks, Who};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::MutexGuard;

const TASKS: usize = 200;
const SUBJECT: usize = 200;
const DESCRIPTION: usize = 10_000;
/// Blocking tasks named in a line of TaskList.
const NAMED: usize = 5;

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Pending,
    InProgress,
    Completed,
    Deleted,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::InProgress => "in_progress",
            Status::Completed => "completed",
            Status::Deleted => "deleted",
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Task {
    subject: String,
    description: String,
    active_form: Option<String>,
    status: Status,
    owner: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
struct List {
    tasks: BTreeMap<u64, Task>,
    /// Pairs of a task and one that has to wait for it.
    blocks: BTreeSet<(u64, u64)>,
    last: u64,
}

impl List {
    fn has(&self, id: u64) -> Result<(), String> {
        if self.tasks.contains_key(&id) {
            return Ok(());
        }
        Err(format!("There is no task {id}. TaskList shows the tasks there are."))
    }

    /// The tasks that this one waits for. Completed ones no longer hold it up.
    fn blockers(&self, id: u64) -> Vec<u64> {
        let open = |t: &u64| self.tasks.get(t).is_some_and(|t| t.status != Status::Completed);
        self.blocks.iter().filter(|(_, b)| *b == id).map(|(a, _)| *a).filter(open).collect()
    }

    fn blocked(&self, id: u64) -> Vec<u64> {
        self.blocks.range((id, 0)..=(id, u64::MAX)).map(|(_, b)| *b).collect()
    }

    fn line(&self, id: u64, t: &Task) -> String {
        let mut out = format!("#{id} [{}] {}", t.status.name(), t.subject);
        if let Some(o) = &t.owner {
            let _ = write!(out, " ({o})");
        }
        let waits = self.blockers(id);
        if !waits.is_empty() && t.status != Status::Completed {
            let more = waits.len().saturating_sub(NAMED);
            let more = if more > 0 { format!(" and {more} more") } else { String::new() };
            let _ = write!(out, " [blocked by {}{more}]", numbers(&waits[..waits.len().min(NAMED)]));
        }
        out
    }

    fn update(&mut self, a: UpdateArgs) -> Result<String, String> {
        let id = number(&a.task_id)?;
        self.has(id)?;
        if a.status == Some(Status::Deleted) {
            self.tasks.remove(&id);
            self.blocks.retain(|(x, y)| *x != id && *y != id);
            return Ok(format!("Deleted task #{id}."));
        }
        // Nothing is changed unless all of it can be.
        let mut blocks = self.blocks.clone();
        let after = a.add_blocks.iter().map(|t| number(t).map(|t| (id, t)));
        let before = a.add_blocked_by.iter().map(|t| number(t).map(|t| (t, id)));
        for pair in after.chain(before) {
            let (x, y) = pair?;
            self.has(x).and(self.has(y))?;
            if x == y {
                return Err(format!("Task {id} can't block itself."));
            }
            if blocks.contains(&(x, y)) {
                continue;
            }
            if reaches(&blocks, y, x) {
                return Err(format!("Task {x} can't block task {y}: a circle, since {y} already blocks {x}."));
            }
            blocks.insert((x, y));
        }
        self.blocks = blocks;
        let Some(t) = self.tasks.get_mut(&id) else { return Err(format!("There is no task {id}.")) };
        t.status = a.status.unwrap_or(t.status);
        t.subject = a.subject.unwrap_or(std::mem::take(&mut t.subject));
        t.description = a.description.unwrap_or(std::mem::take(&mut t.description));
        t.active_form = a.active_form.or(t.active_form.take());
        t.owner = a.owner.or(t.owner.take());
        let t = &self.tasks[&id];
        Ok(self.line(id, t))
    }
}

/// Whether `to` has to wait for `from`, also through others.
fn reaches(blocks: &BTreeSet<(u64, u64)>, from: u64, to: u64) -> bool {
    let (mut seen, mut next) = (BTreeSet::from([from]), vec![from]);
    while let Some(t) = next.pop() {
        if t == to {
            return true;
        }
        next.extend(blocks.range((t, 0)..=(t, u64::MAX)).map(|(_, b)| *b).filter(|b| seen.insert(*b)));
    }
    false
}

fn numbers(ids: &[u64]) -> String {
    ids.iter().map(|id| format!("#{id}")).collect::<Vec<_>>().join(", ")
}

fn number(id: &str) -> Result<u64, String> {
    let id = id.trim();
    id.strip_prefix('#').unwrap_or(id).parse().map_err(|_| {
        format!("{id:?} is not the number of a task, such as \"1\". TaskList shows the numbers.")
    })
}

/// Checks the texts of a task that a call sets.
fn check(subject: Option<&str>, description: Option<&str>, others: [Option<&str>; 2]) -> Result<(), String> {
    if subject.is_some_and(|s| s.trim().is_empty()) {
        return Err("subject is empty.".into());
    }
    if subject.into_iter().chain(others.into_iter().flatten()).any(|s| s.len() > SUBJECT || s.contains(['\n', '\r'])) {
        let most = format!("one line of at most {SUBJECT} bytes each");
        return Err(format!("subject, activeForm and owner are {most}. Put more into description."));
    }
    if description.is_some_and(|d| d.len() > DESCRIPTION) {
        return Err(format!("description can have {DESCRIPTION} bytes at most. Put more into a file and name it here."));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CreateArgs {
    subject: String,
    description: String,
    active_form: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct GetArgs {
    task_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct UpdateArgs {
    task_id: String,
    status: Option<Status>,
    subject: Option<String>,
    description: Option<String>,
    active_form: Option<String>,
    owner: Option<String>,
    #[serde(default)]
    add_blocks: Vec<String>,
    #[serde(default)]
    add_blocked_by: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {}

/// What a call asks for, with its texts checked.
enum Ask {
    Create(CreateArgs),
    Get(u64),
    Update(UpdateArgs),
    List,
}

#[derive(Clone, Copy)]
enum Which {
    Create,
    Get,
    Update,
    List,
}

pub struct TaskTool(Spec, Which, Arc<Mutex<List>>);

/// TaskCreate, TaskGet, TaskUpdate and TaskList for one new list.
pub fn all() -> Vec<Arc<dyn Tool>> {
    tools(&Tasks::default())
}

/// Under this name the list goes through summaries.
pub(crate) const NAME: &str = "task list";

/// A task list. All copies are the same one.
#[derive(Clone, Default)]
pub(crate) struct Tasks(Arc<Mutex<List>>);

/// The list as a summary has it, in at most `most` bytes and a line about the rest. It is cut at its end and between
/// tasks, so that open ones go first.
pub(crate) fn fit(list: &str, most: usize) -> String {
    if list.len() <= most {
        return list.into();
    }
    let (head, tail) = list.split_at(list.floor_char_boundary(most));
    // The task before may end just here.
    let kept = if tail.starts_with('\n') { head.len() } else { head.rfind('\n').unwrap_or(0) };
    let left = list[kept..].trim_start().lines().count();
    format!("{}\n[{left} more tasks were left out here]", &list[..kept])
}

/// Brings the task list through a summary.
impl Hooks for Tasks {
    fn carries(&self, _: &Who) -> Option<String> {
        let list = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (done, open): (Vec<_>, Vec<_>) = list.tasks.iter().partition(|(_, t)| t.status == Status::Completed);
        let line = |(id, t): &(&u64, &Task)| list.line(**id, t);
        // The open ones first, in case there are too many.
        let lines: Vec<_> = open.iter().chain(&done).map(line).collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}

impl Tasks {
    /// The list for saving it.
    pub fn saved(&self) -> String {
        serde_json::to_string(&*self.0.lock().unwrap_or_else(PoisonError::into_inner)).unwrap_or_default()
    }

    pub fn restore(&self, old: &Value) -> serde_json::Result<()> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = List::deserialize(old)?;
        Ok(())
    }
}

/// The tools for this list.
pub(crate) fn tools(tasks: &Tasks) -> Vec<Arc<dyn Tool>> {
    let object = |properties: Value, required: Value| {
        json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
    };
    let text = || json!({"type": "string"});
    let ids = |what: &str| json!({"type": "array", "items": {"type": "string"}, "description": what});
    let active = json!({"type": "string", "description": "Shown while it is worked on, such as \"Running tests\""});
    let list = &tasks.0;
    let tool = |name: &str, about: &str, schema, which| {
        Arc::new(TaskTool(Spec::new(name, about, schema), which, list.clone())) as Arc<dyn Tool>
    };
    vec![
        tool(
            "TaskCreate",
            "Adds a task to your list. Use the list for work of 3 or more steps, not for less.",
            object(
                json!({
                    "subject": {"type": "string", "description": "What to do, in a few words"},
                    "description": {"type": "string", "description": "What is needed for it to be done"},
                    "activeForm": active
                }),
                json!(["subject", "description"]),
            ),
            Which::Create,
        ),
        tool("TaskGet", "Shows one task in full.", object(json!({"taskId": text()}), json!(["taskId"])), Which::Get),
        tool(
            "TaskUpdate",
            "Changes a task. Set in_progress when you start on it, and completed only when it is wholly done.",
            object(
                json!({
                    "taskId": text(),
                    "status": {"type": "string", "enum": ["pending", "in_progress", "completed", "deleted"]},
                    "subject": text(),
                    "description": text(),
                    "activeForm": text(),
                    "owner": {"type": "string", "description": "The agent that does it"},
                    "addBlocks": ids("Tasks that wait for this one"),
                    "addBlockedBy": ids("Tasks that this one waits for")
                }),
                json!(["taskId"]),
            ),
            Which::Update,
        ),
        tool("TaskList", "Lists all tasks with their status.", object(json!({}), json!([])), Which::List),
    ]
}

impl TaskTool {
    fn ask(&self, input: &Value) -> Result<Ask, String> {
        let name = &self.0.name;
        Ok(match self.1 {
            Which::Create => {
                let a: CreateArgs = args(name, input)?;
                check(Some(&a.subject), Some(&a.description), [a.active_form.as_deref(), None])?;
                Ask::Create(a)
            }
            Which::Get => Ask::Get(number(&args::<GetArgs>(name, input)?.task_id)?),
            Which::Update => {
                if input.as_object().is_some_and(|o| o.len() == 1 && o.contains_key("taskId")) {
                    return Err("Nothing to change was given. Set status or another field.".into());
                }
                let a: UpdateArgs = args(name, input)?;
                check(a.subject.as_deref(), a.description.as_deref(), [a.active_form.as_deref(), a.owner.as_deref()])?;
                Ask::Update(a)
            }
            Which::List => {
                args::<ListArgs>(name, input)?;
                Ask::List
            }
        })
    }

    fn list(&self) -> MutexGuard<'_, List> {
        self.2.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn answer(&self, ask: Ask) -> Result<String, String> {
        let mut list = self.list();
        match ask {
            Ask::Create(a) => {
                if list.tasks.len() >= TASKS {
                    return Err(format!("The list is full with {TASKS} tasks. Set done ones to deleted."));
                }
                list.last += 1;
                let id = list.last;
                let said = format!("Created task #{id}: {}", a.subject);
                let (subject, description, active_form) = (a.subject, a.description, a.active_form);
                list.tasks.insert(id, Task { subject, description, active_form, status: Status::Pending, owner: None });
                Ok(said)
            }
            Ask::Get(id) => {
                list.has(id)?;
                let t = &list.tasks[&id];
                let mut out = format!("#{id} {}\nStatus: {}\n", t.subject, t.status.name());
                let (before, after) = (numbers(&list.blockers(id)), numbers(&list.blocked(id)));
                let owner = t.owner.as_deref().unwrap_or("");
                let active = t.active_form.as_deref().unwrap_or("");
                let parts = [("Owner", owner), ("Shown as", active), ("Blocked by", &before), ("Blocks", &after)];
                for (what, text) in parts {
                    if !text.is_empty() {
                        let _ = writeln!(out, "{what}: {text}");
                    }
                }
                Ok(format!("{out}\n{}", t.description))
            }
            Ask::Update(a) => list.update(a),
            Ask::List if list.tasks.is_empty() => Ok("No tasks.".into()),
            Ask::List => Ok(list.tasks.iter().map(|(id, t)| list.line(*id, t) + "\n").collect()),
        }
    }
}

impl Tool for TaskTool {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        self.ask(input)?;
        Ok(Access::Own.into())
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let done = self.ask(job.input()).and_then(|ask| self.answer(ask));
        Box::pin(async move { done.into() })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_list_is_cut_after_the_last_whole_task_that_fits_in_any_script() {
        for tasks in [["#1 a", "#2 bc", "#3 d"], ["#1 é", "#2 日本語", "#3 🦀🦀"], ["задача", "ещё одна", "третья"]] {
            let list = tasks.join("\n");
            for most in 0..list.len() {
                let whole = (0..tasks.len()).rev().find(|n| tasks[..*n].join("\n").len() <= most).unwrap();
                let end = format!("\n[{} more tasks were left out here]", tasks.len() - whole);
                assert_eq!(super::fit(&list, most), tasks[..whole].join("\n") + &end, "{most} of {list:?}");
            }
            assert_eq!(super::fit(&list, list.len()), list);
        }
    }
}
