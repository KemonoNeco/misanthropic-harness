//! How a goal is proven: a check that the harness runs, a number that it counts, the judgement of the planner or of another agent, or the look of the user.
//!
//! - **[`close`] is the only place that proves a goal.** It believes nothing but what the harness saved, and no tool of a model
//!   leads there.
//! - **A goal needs two things**: its own proof with that of each criterion, and that the planner judges it to be reached by a fact, or another agent does ([`assess`](crate::assess)).
//!   Neither stands in for the other. Only the user's own look makes the judgement needless.
//! - **A check gains no right** but the one that the user gave it when they set the goal in person ([`Goals::agree`](crate::Goals::agree)): the guard
//!   doesn't ask about just this command in just this folder. What a rule refuses or always asks about, it still does. A check that did not run,
//!   was cut off or failed is no pass.
//! - **It has to be the newest word.** It counts if it ran after the goal was set and no call that may have changed a file came
//!   since, with the exact command of the user and in the folder of the task, and if all that is frozen was the same before it
//!   and after it. The same goes for a judgement.
//! - **Nothing runs beside it** that a session of the task started, since nobody sees what that changes, and when. That goes for background
//!   tasks and for what a command cut loose, unless the user lets it run ([`Task::let_run`]). The user hears what it is.
//! - **The proof is the one that the user set.** What the session knew of it at its start is compared with the database, since a command can
//!   get at that too.
//! - **A check can change files too**, such as a formatter. Then the goals that were proven before it are looked at again.

use crate::Tells;
use crate::calls::{changed_by_check, shorter, Saved, Seen, Sees};
use crate::frozen::{self, in_one_line};
use crate::measure::{known, Before};
use crate::search::TRIES;
use crate::graph::{change, nodes, Said};
use crate::assess::{self, Judge, Judged, No};
use crate::manager::{HandedIn, Verdict};
use crate::{clean, lock_graph, mark, note, wrong, Error, Goals, Kind, Looked, Looks, Node, NodeId, Proof, Proves, Shows, State, Task};
use crate::{TaskId, TaskState, Try, View, Words};
use futures::future::BoxFuture;
use misan_database::{Row, Work};
use misan_harness::plugin::{Agreed, Ending, Events, Registry};
use misan_harness::settings::display;
use misan_harness::tools::jobs::Jobs;
use misan_harness::tools::shell::{living, Living};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// Bytes of the end of a check's output that the agent gets.
const TAIL: usize = 4000;
/// Bytes of a command that are repeated to the agent.
const COMMAND: usize = 1000;
/// The longest time that a tool lets a command run.
pub(crate) const LONGEST: Duration = Duration::from_secs(600);
/// So often a check runs in one look, if other checks change files after it.
pub(crate) const RUNS: u32 = 2;
/// Bytes of what the proofs of all goals say, and at least of each. What is left out of one is its middle.
const ALL: usize = 9_000;
const EACH: usize = 1_500;

/// Looks after the proofs of a task in one session: it saves the calls, keeps the frozen files as they are, and looks for the
/// proofs. Goal mode has it already ([`Goals::mode`]). A plugin of its own gets it with [`Proofs::watch`]. Never use both in one session,
/// or each check runs twice.
#[derive(Clone)]
pub struct Proofs {
    goals: Goals,
    task: Task,
    shows: Option<Shows>,
    wanted: Option<Arc<Mutex<Wanted>>>,
    tells: Option<Tells>,
    /// The tool that runs the checks elsewhere, such as in a container.
    runs_in: Option<String>,
}

/// Looks for the proofs of the goals when a turn ends. Copies are the same.
#[derive(Clone)]
pub struct Prover {
    seen: Arc<Seen>,
    project: PathBuf,
    jobs: Arc<Jobs>,
    /// For what is up to the user and not to the agent.
    events: Events,
    tells: Option<Tells>,
    runs_in: Option<String>,
    /// What they were told already.
    told: Arc<Mutex<HashSet<String>>>,
    wanted: Arc<Mutex<Wanted>>,
    /// The files of the project that a search found at the start, so that no rule for git hides them later.
    known: Arc<BTreeSet<String>>,
    goals: Goals,
    judge: Judge,
}

/// What the user set, as this session knows it. A command can change the database.
pub(crate) struct Wanted {
    /// Each goal and criterion, with its words.
    aims: BTreeMap<i64, (String, Option<Proof>)>,
    /// What is frozen, with its checksums.
    frozen: String,
    /// The last change to that by the user.
    froze: i64,
}

impl Wanted {
    pub fn of(view: &View) -> Result<Wanted, Error> {
        let aims = view.db().look(|w| nodes(w, view.id(), None))?.into_iter().filter(|n| n.kind.is_aim());
        let (frozen, froze) = view.frozen_sum()?;
        Ok(Wanted { aims: aims.map(|n| (n.id.0, (n.text, n.proof))).collect(), frozen, froze })
    }
}

/// Forgets a check that is broken off.
struct Waits<'a>(&'a Arc<Seen>, u64, bool);

impl Drop for Waits<'_> {
    fn drop(&mut self) {
        if !self.2 {
            self.0.forgets(self.1);
        }
    }
}

/// A goal, and what came of looking for its proof.
#[derive(Clone, Debug, PartialEq)]
pub struct Tried {
    pub goal: NodeId,
    pub came: Came,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Came {
    Proven,
    /// Its own proof is there, but it lacks something else: a criterion failed, or no other agent was asked to judge it since something failed.
    Passed,
    /// The agent has to do something. `why` is for it to read, and can hold the output of a command. `same` says how often in a
    /// row the same came out while nothing was done in between that may have changed a file, with this time. All failures of a check
    /// that ran are the same then, whatever it said.
    Failed { why: String, same: u32 },
    /// The check did not run, such as since the user said no or nobody was there, or only the user can do something about why it
    /// doesn't count. That is not up to the agent. With the reason.
    NotRun(String),
    /// The user has to look ([`Task::looked`]).
    NeedsLook,
    /// Something went wrong on the way, such as with the database, so nobody knows. Tell the user. With the reason.
    Unknown(String),
}

/// Why nothing can count now.
enum Kept {
    /// With what the agent has to do first.
    Back(String),
    /// It is not up to the agent.
    ByOthers(String),
}

/// Whether only the user can bring it on, as another agent sees it, with its reason.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Need {
    pub is_real: bool,
    pub why: String,
}

/// Something that was looked at, before it is saved.
struct Outcome {
    call: Option<(Value, String, bool, bool)>,
    when: When,
    passed: bool,
    said: String,
    /// What the check changed in the project, for the other goals.
    changed: Option<String>,
}

/// How many changes there were when a look began, and how many of these were not by a check.
#[derive(Clone, Copy)]
pub(crate) struct When {
    pub changes: i64,
    pub done: i64,
}

/// How things were before a check.
struct Start {
    when: When,
    /// What is different among the frozen files.
    bad: Vec<String>,
    /// The files of the project, if another goal can rest on them.
    files: Option<Before>,
}

/// The arguments with which the check runs. It must not go on in the background after its time, since that looks like a call that
/// worked.
fn input(goal: NodeId, command: &str, time: Duration) -> Value {
    let ms = u64::try_from(time.min(LONGEST).as_millis()).unwrap_or(u64::MAX);
    json!({"command": command, "timeout": ms, "stop_at_timeout": true, "description": format!("Check whether goal {goal} is reached")})
}

/// What a look at a goal or a criterion brought, as it is saved.
pub(crate) struct Found<'a> {
    pub mark: &'a str,
    pub by: Looks,
    pub call: Option<i64>,
    pub when: Option<When>,
    pub passed: bool,
    pub said: &'a str,
    /// Whether others had a part in what is said, and the folders that it can come from.
    pub from: (bool, Vec<String>),
    /// The model that looked, if one did.
    pub model: Option<&'a str>,
    /// What the planner goes by.
    pub fact: Option<NodeId>,
}

impl<'a> Found<'a> {
    pub fn new(mark: &'a str, passed: bool, said: &'a str) -> Found<'a> {
        Found { mark, by: Looks::Harness, call: None, when: None, passed, said, from: (false, vec![]), model: None, fact: None }
    }
}

/// What a goal still lacks. If there is more than one thing, the first of these.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Lacks {
    /// Its own proof.
    Proof,
    /// A criterion is open.
    Criteria,
    /// The user has to look.
    Look,
    /// The planner or another agent has to judge it.
    Judge,
    /// Items came to no end, and nobody decided about them.
    Items,
}

/// A command of an agent with less time than this, in milliseconds, goes on in the background, unless it is to be stopped then.
const SHORT: u64 = 120_000;

/// Why this call doesn't show that a goal is reached, or nothing if it is its check, passed, and is the newest word.
fn against(w: &mut Work, task: &Task, goal: NodeId, id: i64) -> Result<Option<String>, Error> {
    let no = |why: String| Ok(Some(why));
    let sql = "SELECT p.id, p.kind, p.tool, p.command, p.seconds, t.changes FROM goal_proofs p JOIN goal_tasks t ON t.id = p.task
               WHERE p.task = $1 AND p.node = $2";
    let found = w.rows(sql, &[&task.id().0, &goal.0])?;
    let Some(g) = found.first() else { return wrong(format!("There is no goal with the number {goal} in task {}.", task.id())) };
    let (proof, changes) = (g.get::<_, i64>(0), g.get::<_, i64>(5));
    let sql = "SELECT c.ran, c.error, c.by_harness, c.node, c.tool, c.input, c.at < p.set_at, c.changes,
                   EXISTS(SELECT 1 FROM goal_results r WHERE r.task = c.task AND r.proof = p.id AND r.call = c.id AND r.passed)
               FROM goal_calls c JOIN goal_proofs p ON p.task = c.task AND p.id = $3 WHERE c.task = $1 AND c.id = $2";
    let found = w.rows(sql, &[&task.id().0, &id, &proof])?;
    let Some(c) = found.first() else { return no(format!("Call {id} is not in this task.")) };
    if !c.get::<_, bool>(0) {
        return no(format!("Call {id} did not run."));
    }
    if c.get(1) {
        return no(format!("Call {id} failed."));
    }
    let Some(command) = g.get::<_, Option<&str>>(3).filter(|_| g.get::<_, &str>(1) == "check") else {
        return no(format!("Call {id} is not the proof of this goal, since no command proves it."));
    };
    let time = Duration::from_secs(g.get::<_, i64>(4).unsigned_abs());
    if !c.get::<_, bool>(2) {
        return no(format!("Call {id} is not the proof of this goal. The harness has to run `{command}` itself."));
    }
    if c.get::<_, Option<i64>>(3) != Some(goal.0) {
        return no(format!("Call {id} was made for another goal."));
    }
    if c.get(6) {
        return no(format!("Call {id} is from before the goal was set."));
    }
    let wanted = input(goal, command, time).to_string();
    if g.get::<_, Option<&str>>(2) != Some(c.get(4)) || wanted != c.get::<_, &str>(5) {
        return no(format!("Call {id} is not the proof of this goal, which is `{command}`."));
    }
    if c.get::<_, Option<i64>>(7) != Some(changes) {
        return no(format!("Files may have changed since call {id}, so it has to run again."));
    }
    if !c.get::<_, bool>(8) {
        return no(format!("Call {id} did not pass as a check."));
    }
    Ok(None)
}

/// At which number of changes it passed, and by which call.
type Passed = (Option<i64>, Option<i64>);

/// The newest word about this proof by one of these: whether it passed, at which number of changes, and its call. A fact that was
/// withdrawn ends what they said before.
fn last(w: &mut Work, task: TaskId, proof: i64, by: Looks) -> Result<Option<Passed>, Error> {
    let sql = "SELECT who, passed, changes, call FROM goal_results WHERE task = $1 AND proof = $2 AND who IN ($3, 'fact') ORDER BY id DESC LIMIT 1";
    let found = w.rows(sql, &[&task.0, &proof, &by.name()])?;
    let r = found.first().filter(|r| r.get::<_, &str>(0) == by.name() && r.get(1));
    Ok(r.map(|r| (r.get(2), r.get(3))))
}

/// The fact by which the planner judged this proof to be reached, as long as that fact stands and nobody changed anything since. What checks
/// change themselves doesn't count here, since they run after its word. A later word of another agent goes before it.
fn planned(w: &mut Work, task: TaskId, proof: i64) -> Result<Option<NodeId>, Error> {
    let sql = "SELECT r.fact FROM (SELECT who, passed, done, fact FROM goal_results WHERE task = $1 AND proof = $2 AND who IN ('planner', 'judge', 'fact')
                                   ORDER BY id DESC LIMIT 1) r
               JOIN goal_nodes f ON f.task = $1 AND f.id = r.fact AND f.state IN ('reported', 'counts')
               JOIN goal_tasks t ON t.id = $1 WHERE r.who = 'planner' AND r.passed AND r.done = t.changes - t.by_checks";
    Ok(w.rows(sql, &[&task.0, &proof])?.first().map(|r| NodeId(r.get(0))))
}

/// Why the planner can't judge this by this fact: something changed after all that the fact rests on, or another agent said no, and no worker
/// did anything since that the fact rests on. Both would only repeat what was known before.
fn is_old(w: &mut Work, task: TaskId, goal: NodeId, fact: NodeId) -> Result<Option<String>, Error> {
    // What rests on no call is as old as the last one before it.
    let sql = "SELECT coalesce((SELECT max(c.done) FROM goal_evidence e JOIN goal_calls c ON c.task = e.task AND c.id = e.call WHERE e.task = $1 AND e.node = $2),
                               (SELECT max(c.done) FROM goal_calls c JOIN goal_nodes f ON f.task = c.task AND f.id = $2 WHERE c.task = $1 AND c.at <= f.made), 0)
                      < changes - by_checks FROM goal_tasks WHERE id = $1";
    if w.rows(sql, &[&task.0, &fact.0])?.first().is_some_and(|r| r.get(0)) {
        return Ok(Some(format!("Files may have changed after what fact #{fact} rests on, so it doesn't show how things are now. Name a fact that is newer, \
                                or have a worker look again. If you end your turn instead, another agent judges it.")));
    }
    let sql = &format!(
        "SELECT r.said FROM (SELECT r.who, r.passed, r.done, r.said, r.at FROM goal_results r JOIN goal_proofs p ON p.task = r.task AND p.id = r.proof
                             WHERE r.task = $1 AND p.node = $2 AND r.who = 'judge' ORDER BY r.id DESC LIMIT 1) r JOIN goal_tasks t ON t.id = $1
         WHERE NOT r.passed AND r.done = t.changes - t.by_checks AND NOT EXISTS(
             SELECT 1 FROM goal_evidence e JOIN goal_calls c ON c.task = e.task AND c.id = e.call
             WHERE e.task = $1 AND e.node = $3 AND c.at > r.at AND c.session IN (SELECT k.session FROM ({TRIES}) k))");
    let found = w.rows(sql, &[&task.0, &goal.0, &fact.0])?;
    Ok(found.first().map(|r| format!("Another agent looked at it and found it not reached, and fact #{fact} rests on nothing that a worker did since. \
                                      Add an item for what is missing, and name what it finds. This was missing: {}", r.get::<_, &str>(0))))
}

/// The no of the user about this proof, if it is their last word and nothing was done since. No other agent overrules that.
fn said_no(w: &mut Work, task: TaskId, proof: i64, changes: i64) -> Result<Option<String>, Error> {
    let sql = "SELECT passed, changes, said FROM goal_results WHERE task = $1 AND proof = $2 AND who = 'user' ORDER BY id DESC LIMIT 1";
    let found = w.rows(sql, &[&task.0, &proof])?;
    let is_no = |r: &&Row| !r.get::<_, bool>(0) && r.get::<_, Option<i64>>(1) == Some(changes);
    Ok(found.first().filter(is_no).map(|r| format!("The user looked at it and said that it is not reached, and nothing was changed since: {}", r.get::<_, &str>(2))))
}

/// Proves a goal or a criterion if all that it needs is there and is the newest word, or says what it lacks. Nothing else does so.
fn close(w: &mut Work, task: &Task, goal: NodeId) -> Result<Option<(Lacks, String)>, Error> {
    let sql = "SELECT n.state, n.kind, p.id, p.kind, t.changes FROM goal_nodes n JOIN goal_proofs p ON p.task = n.task AND p.node = n.id
               JOIN goal_tasks t ON t.id = n.task WHERE n.task = $1 AND n.id = $2 AND n.kind IN ('goal', 'criterion')";
    let found = w.rows(sql, &[&task.id().0, &goal.0])?;
    let Some(g) = found.first() else { return wrong(format!("There is no goal with the number {goal} in task {}.", task.id())) };
    let (state, is_goal) = (State::of(g.get(0))?, g.get::<_, &str>(1) == Kind::Goal.name());
    let (proof, kind, changes) = (g.get::<_, i64>(2), g.get::<_, &str>(3), g.get::<_, i64>(4));
    let no = |lacks, why: String| Ok(Some((lacks, why)));
    if state == State::Dropped {
        return no(Lacks::Proof, "The user dropped this goal.".into());
    }
    let has_looked = matches!(kind, "look" | "judged") && last(w, task.id(), proof, Looks::User)?.is_some();
    let is_judged = last(w, task.id(), proof, Looks::Judge)?.is_some_and(|(at, _)| at == Some(changes));
    let by_fact = planned(w, task.id(), proof)?;
    match kind {
        "check" => match last(w, task.id(), proof, Looks::Harness)? {
            Some((_, Some(call))) => {
                if let Some(why) = against(w, task, goal, call)? {
                    return no(Lacks::Proof, why);
                }
            }
            _ => return no(Lacks::Proof, format!("The check of goal {goal} did not pass.")),
        },
        "measure" => match last(w, task.id(), proof, Looks::Harness)? {
            Some((at, _)) if at == Some(changes) => {}
            Some(_) => return no(Lacks::Proof, "Files may have changed while they were counted.".into()),
            None => return no(Lacks::Proof, "That did not show that the goal is reached.".into()),
        },
        "look" | "judged" => {}
        other => return wrong(format!("The database has a proof of an unknown kind: {other}")),
    }
    let sql = "SELECT n.id, n.state, p.kind FROM goal_nodes n JOIN goal_links l ON l.task = n.task AND l.from_id = n.id AND l.what = 'part_of'
               JOIN goal_proofs p ON p.task = n.task AND p.node = n.id
               WHERE n.task = $1 AND l.to_id = $2 AND n.kind = 'criterion' AND n.state <> 'dropped' ORDER BY n.id";
    let parts = w.rows(sql, &[&task.id().0, &goal.0])?;
    if let Some(r) = parts.iter().find(|r| r.get::<_, &str>(1) != State::Proven.name()) {
        return no(Lacks::Criteria, format!("The criterion {} of goal {goal} is still open.", r.get::<_, i64>(0)));
    }
    if kind == "look" && !has_looked {
        return no(Lacks::Look, "The user has not looked at it.".into());
    }
    if let Some(why) = said_no(w, task.id(), proof, changes)? {
        return no(Lacks::Proof, why);
    }
    if (is_goal || kind == "judged") && !has_looked && !is_judged && by_fact.is_none() {
        return no(Lacks::Judge, "Neither the planner nor another agent has judged it to be reached since files last may have changed.".into());
    }
    if is_goal && !has_looked && state != State::Proven {
        let sql = "SELECT id FROM goal_nodes WHERE task = $1 AND kind = 'item' AND state IN ('blocked', 'out_of_steps', 'stopped') ORDER BY id";
        let stuck: Vec<_> = w.rows(sql, &[&task.id().0])?.iter().map(|r| format!("#{}", r.get::<_, i64>(0))).collect();
        if !stuck.is_empty() {
            return no(Lacks::Items, format!("These items came to no end, and nobody dropped them with a reason: {}.", stuck.join(", ")));
        }
    }
    if state != State::Proven {
        let has_test = matches!(kind, "check" | "measure") || parts.iter().any(|r| matches!(r.get(2), "check" | "measure"));
        let why = match (has_looked, has_test, by_fact) {
            (true, ..) => "The user looked at it.".into(),
            (_, false, Some(f)) => format!("The planner judged that it is reached, by fact #{f}. No test proved it."),
            (_, false, None) => JUDGED.into(),
            (.., Some(f)) if is_goal => format!("What can be tested was, and the planner judged that it is reached, by fact #{f}."),
            (.., None) if is_goal => "What can be tested was, and another agent judged that it is reached.".into(),
            _ => String::new(),
        };
        change(w, task, goal, State::Proven, &Said::plain(&why))?;
    }
    Ok(None)
}

/// What the user and all agents hear of a goal that rests on no test.
pub(crate) const JUDGED: &str = "Another agent judged that it is reached. No test proved it.";

impl Goals {
    /// Looks after the proofs of this task in one session.
    pub fn proofs(&self, task: TaskId) -> Result<Proofs, Error> {
        let Some(task) = self.task(task, "harness")? else { return wrong(format!("There is no task {task}.")) };
        Ok(Proofs { goals: self.clone(), task, shows: None, wanted: None, tells: None, runs_in: None })
    }
}

impl Proofs {
    /// Who decides which folders the agent that judges may hear of, see [`Tools::shows`](crate::Tools::shows).
    pub fn shows(self, shows: Shows) -> Proofs {
        Proofs { shows: Some(shows), ..self }
    }

    /// Runs the checks with this tool instead, which takes the text in `command` and the time in `seconds`.
    pub(crate) fn runs_in(self, tool: Option<String>) -> Proofs {
        Proofs { runs_in: tool, ..self }
    }

    /// The way to the user, if nobody listens to the events of this session.
    pub(crate) fn tells(self, tells: Tells) -> Proofs {
        Proofs { tells: Some(tells), ..self }
    }

    /// What the user set, from before other sessions of the task began. Without that, it is what stands there when this one begins.
    pub(crate) fn wants(self, wanted: Arc<Mutex<Wanted>>) -> Proofs {
        Proofs { wanted: Some(wanted), ..self }
    }

    /// Saves the calls of the session from now on, and refuses to edit what is frozen. Give the result to a hook of your own that
    /// calls [`Prover::try_at_end`] when a turn ends. That hook needs a [time limit](misan_harness::plugin::Hooks::time_limit) in which a user can
    /// answer ([`Prover::TIME`]), and must hold nothing meanwhile that a hook for calls needs too.
    pub fn watch(&self, to: &mut Registry) -> io::Result<Prover> {
        let info = self.task.view().info().map_err(io::Error::other)?;
        let given = PathBuf::from(&info.project);
        let project = given.canonicalize().unwrap_or(given);
        frozen::register(&project, &info.frozen, to);
        let seen = Arc::new(Seen::new(self.task.clone(), to.session(), to.settings().clone(), &project, to.onlooker()).map_err(io::Error::other)?);
        to.hooks(Sees(seen.clone()));
        let wanted = match &self.wanted {
            Some(wanted) => wanted.clone(),
            None => Arc::new(Mutex::new(Wanted::of(self.task.view()).map_err(io::Error::other)?)),
        };
        let known = Arc::new(known(&project, to.settings()));
        let judge = Judge::new(&self.goals, self.task.id(), self.shows.clone(), to).map_err(io::Error::other)?;
        let (goals, view, folder) = (self.goals.clone(), self.task.view().clone(), project.clone());
        to.agreed(move |tool, input| {
            // In the background it would change files unseen while others work, so that is no check. A short time brings it there too.
            let is_short = input["timeout"].as_u64().is_some_and(|ms| ms < SHORT) && !input["stop_at_timeout"].as_bool().unwrap_or_default();
            let is_aside = is_short || input["run_in_background"].as_bool().unwrap_or_default();
            let command = input["command"].as_str().filter(|_| !is_aside).map(String::from);
            let (goals, view, folder, tool) = (goals.clone(), view.clone(), folder.clone(), tool.to_string());
            Box::pin(async move {
                let command = command?;
                let look = move || goals.has_agreed(&view, &tool, &command).then_some(Agreed { tool, command, folder });
                tokio::task::spawn_blocking(look).await.ok().flatten()
            })
        });
        let (jobs, events) = (to.jobs(), to.events());
        Ok(Prover { seen, project, jobs, events, tells: self.tells.clone(), runs_in: self.runs_in.clone(), told: Arc::default(), wanted, known, goals: self.goals.clone(), judge })
    }
}

impl Prover {
    /// The session says something that is from there, though it read nothing itself.
    pub(crate) fn hears(&self, words: &Words) {
        self.seen.hears(words);
    }

    /// The time that a user has to answer whether the checks of a turn may run.
    pub const TIME: Duration = Duration::from_secs(7 * 24 * 3600);

    /// Does this on a thread that may wait for the database and for files.
    async fn blocking<T: Send + 'static>(&self, work: impl FnOnce(&Prover) -> Result<T, Error> + Send + 'static) -> Result<T, Error> {
        let prover = self.clone();
        let done = tokio::task::spawn_blocking(move || work(&prover)).await;
        done.unwrap_or_else(|_| wrong("The look for a proof stopped unexpectedly."))
    }

    /// Looks for the proofs of all goals and criteria that are open. Call it from [`Hooks::turn_ending`](misan_harness::plugin::Hooks::turn_ending)
    /// of the main agent. First comes what can be tested, one after another. Only if nothing of that failed, another agent judges whether the
    /// goals are reached. A check that the user didn't agree to beforehand asks as any other call. If the turn is stopped meanwhile, nothing
    /// is proven.
    ///
    /// A check that changes files opens the goals again that were proven before it. They are then looked at once
    /// more. An error is about all of them: tell the user, since nobody knows then what is open.
    pub async fn try_at_end(&self, turn: &Ending<'_>) -> Result<Vec<Tried>, Error> {
        Ok(self.look(turn, None).await?.0)
    }

    /// The same. If the agent says that it `needs` the user, it also says whether another agent agrees that nothing else is left to do, with its
    /// reason. An error there means that nobody knows.
    async fn look(&self, turn: &Ending<'_>, needs: Option<&str>) -> Result<(Vec<Tried>, Option<Result<Need, String>>), Error> {
        let mut all = self.tests(turn).await?;
        let has = |all: &BTreeMap<i64, Came>, what: fn(&Came) -> bool| all.values().any(what);
        let mut need = None;
        let is_tested = !has(&all, |c| matches!(c, Came::Failed { .. } | Came::Unknown(_)));
        let ready = if is_tested { self.ready(turn, &mut all).await? } else { vec![] };
        if !ready.is_empty() || (needs.is_some() && !all.is_empty()) {
            let tests = all.iter().filter_map(|(id, came)| Some((NodeId(*id), match came {
                Came::Failed { why, .. } | Came::NotRun(why) | Came::Unknown(why) => why.clone(),
                Came::Passed | Came::Proven | Came::NeedsLook => return None,
            }))).collect();
            // From before it looks, so that what changes meanwhile counts.
            let when = self.blocking(Prover::when).await?;
            let case = assess::Case { goals: ready.clone(), tests, claim: turn.answer.into(), needs: needs.map(String::from) };
            match self.judge.asks(case, self.seen.clone()).await {
                Ok(judged) => {
                    need = judged.need.clone().map(Ok);
                    for (id, came) in self.blocking(move |p| p.judged(&ready, &judged, when)).await? {
                        all.insert(id.0, came);
                    }
                }
                Err(why) => {
                    need = needs.map(|_| Err(why.clone()));
                    for id in ready.iter().map(|g| g.goal) {
                        all.insert(id.0, Came::Unknown(format!("Another agent has to judge whether it is reached, and that failed. {why}")));
                    }
                }
            }
        }
        Ok((all.into_iter().map(|(id, came)| Tried { goal: NodeId(id), came }).collect(), need))
    }

    /// Runs the checks, and then counts.
    async fn tests(&self, turn: &Ending<'_>) -> Result<BTreeMap<i64, Came>, Error> {
        let (mut left, mut all, mut runs) = (self.open().await?, BTreeMap::new(), BTreeMap::<i64, u32>::new());
        while !left.is_empty() {
            // Numbers last, since a check can change files.
            let n = left.remove(left.iter().position(|n| !matches!(n.proof, Some(Proof::Measure { .. }))).unwrap_or(0));
            *runs.entry(n.id.0).or_default() += 1;
            let mut changed = None;
            let came = match n.proof.clone() {
                _ if let Some(why) = self.is_other(&n) => Ok(Came::NotRun(why)),
                Some(Proof::Check { tool, command, time }) => self.check(turn, n.id, tool, command, time, &mut changed).await,
                Some(Proof::Measure { .. }) => self.count(n.id).await,
                Some(Proof::Judged) => Ok(Came::Passed),
                Some(Proof::Look) | None => Ok(Came::NeedsLook),
            };
            all.insert(n.id.0, came.unwrap_or_else(|e| Came::Unknown(e.to_string())));
            let Some(why) = changed else { continue };
            for again in self.open().await? {
                let id = again.id;
                // Those that failed have been looked at, and those that wait still will be. What rests on no file is judged later.
                let has_passed = all.get(&id.0).is_none_or(|c| matches!(c, Came::Proven | Came::Passed));
                let is_test = matches!(again.proof, Some(Proof::Check { .. } | Proof::Measure { .. }));
                if !is_test {
                    all.entry(id.0).or_insert(if again.proof == Some(Proof::Judged) { Came::Passed } else { Came::NeedsLook });
                }
                if id == n.id || !is_test || !has_passed || left.iter().any(|l| l.id == id) {
                    continue;
                }
                if runs.get(&id.0).is_none_or(|n| *n < RUNS) {
                    left.push(again);
                } else {
                    let why = format!("Its check passed, but it doesn't count any more. {why}");
                    self.fail(id, why.clone()).await?;
                    all.insert(id.0, Came::NotRun(why));
                }
            }
        }
        Ok(all)
    }

    /// The open goals that another agent has to judge now, with the criteria that it has to say something about. One of which a part could not
    /// even be tested is not among them. A goal that needs no judge, since the user looked at it, is closed here once the rest of it is there.
    async fn ready(&self, turn: &Ending<'_>, all: &mut BTreeMap<i64, Came>) -> Result<Vec<assess::Ask>, Error> {
        let came = all.clone();
        let (mut ready, closed, refused) = self.blocking(move |p| {
            let graph = p.seen.task.view().own_graph()?;
            let (mut ready, mut closed, mut refused) = (vec![], vec![], vec![]);
            for g in graph.nodes.iter().filter(|n| n.kind == Kind::Goal && n.state == State::Open) {
                let parts = graph.criteria(g.id);
                let is_open = |n: &Node| n.state == State::Open && !matches!(came.get(&n.id.0), Some(Came::Passed | Came::Proven | Came::NeedsLook));
                if is_open(g) || parts.iter().any(|n| is_open(n)) {
                    continue;
                }
                if let Some(why) = p.user_said_no(g.id, &parts)? {
                    refused.push((g.id, why));
                    continue;
                }
                let mut criteria = vec![];
                for n in parts.iter().filter(|n| n.state == State::Open && n.proof == Some(Proof::Judged)) {
                    if !p.has_looked(n.id)? {
                        criteria.push(n.id);
                    }
                }
                if criteria.is_empty() && p.is_planned(g.id)? && p.closes(g.id)?.is_none() {
                    closed.push(g.id);
                    continue;
                }
                if criteria.is_empty() && p.has_looked(g.id)? {
                    if p.closes(g.id)?.is_none() {
                        closed.push(g.id);
                    }
                    continue;
                }
                ready.push(assess::Ask { goal: g.id, criteria });
            }
            Ok((ready, closed, refused))
        })
        .await?;
        all.extend(closed.iter().map(|id| (id.0, Came::Proven)));
        for (id, why) in refused {
            all.insert(id.0, self.fail(id, why).await?);
        }
        if ready.is_empty() {
            return Ok(ready);
        }
        // A judgement has to rest on the same as a check.
        let Err(why) = self.grounds(turn).await? else { return Ok(ready) };
        for g in std::mem::take(&mut ready) {
            let came = match &why {
                Kept::Back(why) => self.fail(g.goal, why.clone()).await?,
                Kept::ByOthers(why) => Came::NotRun(why.clone()),
            };
            all.insert(g.goal.0, came);
        }
        Ok(ready)
    }

    /// What the user found missing in a goal or its criteria, as long as nobody did something about it.
    fn user_said_no(&self, goal: NodeId, parts: &[&Node]) -> Result<Option<String>, Error> {
        let (task, ids) = (&self.seen.task, [goal].into_iter().chain(parts.iter().map(|n| n.id)).map(|n| n.0).collect::<Vec<_>>());
        task.db().look(|w| {
            let now = changes(w, task.id())?;
            for r in w.rows("SELECT id FROM goal_proofs WHERE task = $1 AND node = ANY($2) ORDER BY id", &[&task.id().0, &ids])? {
                if let Some(why) = said_no(w, task.id(), r.get(0), now)? {
                    return Ok(Some(why));
                }
            }
            Ok(None)
        })
    }

    /// What a check left running. It says what is wrong with that, or nothing if there is none, or if it ended soon and changed no file.
    async fn leaves(&self) -> Result<Option<String>, Error> {
        if self.blocking(Prover::loose).await?.is_empty() {
            return Ok(None);
        }
        let look = |p: &Prover| Before::look(&p.project, &p.seen.settings, &p.names()?);
        let before = self.blocking(look).await?;
        if let Some(why) = self.beside().await? {
            return Ok(Some(why));
        }
        let differs = before.differs(self.blocking(look).await?);
        let text = "The check left a process behind that changed files after it had ended, so it doesn't count. It has to wait for all that it starts:";
        Ok((!differs.is_empty()).then(|| listed(text, &differs, "")))
    }

    /// Whether anything counts now: the agent works in the folder of the task, nothing runs beside it, and what is frozen is as it was.
    async fn grounds(&self, turn: &Ending<'_>) -> Result<Result<(), Kept>, Error> {
        if let Some(why) = self.beside().await? {
            return Ok(Err(Kept::Back(why)));
        }
        let here = turn.project.canonicalize().unwrap_or_else(|_| turn.project.into());
        if here != self.project {
            let (here, there) = (display(&here), display(&self.project));
            let why = format!("It only counts in {there}, and you work in {here}. Bring your work there and go back.");
            return Ok(Err(Kept::Back(why)));
        }
        self.blocking(|p| {
            p.seen.settle()?;
            if let Some(why) = p.froze_other()? {
                return Ok(Err(Kept::ByOthers(why)));
            }
            let bad = p.seen.task.view().changed_frozen()?;
            Ok(if bad.is_empty() { Ok(()) } else { Err(Kept::Back(touched("before it could be looked at", &bad))) })
        })
        .await
    }

    /// The folders that this session and who judges had to do with.
    pub(crate) fn read(&self) -> Vec<PathBuf> {
        self.heard(false).1.into_iter().map(PathBuf::from).collect()
    }

    /// Whether what a worker handed in is right.
    pub(crate) async fn checks(&self, handed: HandedIn) -> Result<(Verdict, Option<String>), No> {
        let (verdict, model) = self.judge.asks_item(handed, self.seen.clone()).await?;
        let Verdict::Wrong(words) = verdict else { return Ok((verdict, model)) };
        // Its reason can repeat what it opened with any tool.
        let (by_others, all) = self.blocking(|p| Ok(p.heard(true))).await.map_err(No::Database)?;
        let folders = words.folders.into_iter().chain(all.into_iter().map(PathBuf::from)).collect::<BTreeSet<_>>().into_iter().collect();
        Ok((Verdict::Wrong(Words { folders, from_others: words.from_others || by_others, ..words }), model))
    }

    /// Closes it if nothing is missing. Else it says what is.
    fn closes(&self, goal: NodeId) -> Result<Option<Lacks>, Error> {
        let task = &self.seen.task;
        task.db().work(|w| {
            lock_graph(w, task.id())?;
            Ok(close(w, task, goal)?.map(|(lacks, _)| lacks))
        })
    }

    /// Saves what the other agent said, closes what is reached by it, and gives what came of each goal.
    fn judged(&self, ready: &[assess::Ask], judged: &Judged, when: When) -> Result<Vec<(NodeId, Came)>, Error> {
        let (task, mut all, from) = (&self.seen.task, vec![], self.heard(true));
        for ask in ready {
            let (mut whys, mut lacks) = (vec![], None);
            for id in ask.criteria.iter().chain([&ask.goal]) {
                let Some((is_met, why)) = judged.all.get(id) else { return wrong(format!("Nothing was said about {id}.")) };
                let (mark, said) = (mark()?, clean(&self.seen.settings.for_saving(why)));
                let mut left = None;
                task.db().work(|w| {
                    lock_graph(w, task.id())?;
                    // Saved already, and only the answer got lost.
                    if w.rows("SELECT 1 FROM goal_results WHERE task = $1 AND by = $2", &[&task.id().0, &mark])?.is_empty() {
                        let found = Found { by: Looks::Judge, when: Some(when), from: from.clone(), model: judged.model.as_deref(), ..Found::new(&mark, *is_met, &said) };
                        result(w, task, *id, &found)?;
                    }
                    left = if *is_met { close(w, task, *id)? } else { None };
                    Ok::<_, Error>(())
                })?;
                if !is_met {
                    whys.push(if id == &ask.goal { said } else { format!("Criterion {id}: {said}") });
                } else if left.is_none() {
                    all.push((*id, Came::Proven));
                } else if id == &ask.goal {
                    lacks = left;
                }
            }
            // The user can have said meanwhile that it is reached, or that they don't want it any more.
            if task.view().node(ask.goal)?.is_none_or(|n| n.state != State::Open) {
                continue;
            }
            if !whys.is_empty() {
                let why = format!("Another agent looked at the work and finds it not complete yet:\n{}", whys.join("\n"));
                all.push((ask.goal, self.failed(ask.goal, why, Looks::Judge)?));
            } else if let Some((lacks, why)) = lacks {
                all.push((ask.goal, match lacks {
                    // A criterion can be up to the user too.
                    Lacks::Look | Lacks::Criteria => Came::NeedsLook,
                    Lacks::Items => self.failed(ask.goal, why, Looks::Judge)?,
                    Lacks::Proof | Lacks::Judge => self.failed(ask.goal, format!("Something changed while another agent looked at it. {why}"), Looks::Judge)?,
                }));
            }
        }
        Ok(all)
    }

    /// Whether the user said of this goal or criterion that it is reached.
    fn has_looked(&self, goal: NodeId) -> Result<bool, Error> {
        let task = &self.seen.task;
        task.db().look(|w| {
            let found = w.rows("SELECT id FROM goal_proofs WHERE task = $1 AND node = $2", &[&task.id().0, &goal.0])?;
            found.first().map_or(Ok(false), |r| Ok(last(w, task.id(), r.get(0), Looks::User)?.is_some()))
        })
    }

    /// Whether the planner judged by a fact that it is reached, and that still holds.
    fn is_planned(&self, goal: NodeId) -> Result<bool, Error> {
        let task = &self.seen.task;
        task.db().look(|w| {
            let found = w.rows("SELECT id FROM goal_proofs WHERE task = $1 AND node = $2", &[&task.id().0, &goal.0])?;
            found.first().map_or(Ok(false), |r| Ok(planned(w, task.id(), r.get(0))?.is_some()))
        })
    }

    /// The goals that are still open.
    async fn open(&self) -> Result<Vec<Node>, Error> {
        self.blocking(|p| {
            let view = p.seen.task.view();
            if !matches!(view.info()?.state, TaskState::Running | TaskState::Paused) {
                return Ok(vec![]);
            }
            let is_one = |n: &Node| n.kind.is_aim() && n.state == State::Open;
            Ok(view.own_graph()?.nodes.into_iter().filter(is_one).collect())
        })
        .await
    }

    /// Tells the user this, but not again and again.
    fn tells_once(&self, text: String, data: Value) {
        if self.told.lock().unwrap_or_else(PoisonError::into_inner).insert(text.clone()) {
            match &self.tells {
                Some(tells) => tells(&text, data),
                None => self.events.tell(&text, data),
            }
        }
    }

    /// Why the proof of this goal is not the one that the user set. They can only set one with a new task, so nobody else may have.
    fn is_other(&self, n: &Node) -> Option<String> {
        let is_same = self.wanted.lock().unwrap_or_else(PoisonError::into_inner).aims.get(&n.id.0).is_some_and(|(text, p)| *text == n.text && *p == n.proof);
        (!is_same).then(|| self.was_changed(&format!("The {} {} or its proof", n.kind, n.id)))
    }

    /// The same for what is frozen, which only [`Task::freeze`] changes.
    fn froze_other(&self) -> Result<Option<String>, Error> {
        let (sum, froze) = self.seen.task.view().frozen_sum()?;
        let mut wanted = self.wanted.lock().unwrap_or_else(PoisonError::into_inner);
        if froze > wanted.froze {
            (wanted.frozen, wanted.froze) = (sum, froze);
        } else if sum != wanted.frozen {
            drop(wanted);
            return Ok(Some(self.was_changed("What is frozen for this task")));
        }
        Ok(None)
    }

    fn was_changed(&self, what: &str) -> String {
        let text = format!(
            "{what} was changed in the database while the agent worked, and not by you. A command can have done it. So nothing is proven by it. \
             Look at what the agent ran, and set the goal again in a new task."
        );
        self.tells_once(text.clone(), json!({}));
        text
    }

    /// What the sessions of this task started and still runs. Nobody sees what it changes, so nothing is proven beside it. The user hears
    /// which it is, since a server never ends by itself.
    async fn beside(&self) -> Result<Option<String>, Error> {
        if let Some(why) = self.tasks_beside() {
            return Ok(Some(why));
        }
        let mut all = self.blocking(Prover::loose).await?;
        // One that was just stopped can still be there for a moment.
        for _ in 0..4 {
            if all.is_empty() {
                return Ok(None);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            let mut now = self.blocking(Prover::loose).await?;
            // Those that stay are the ones to name, and not the short ones that they start.
            if now.iter().any(|p| all.contains(p)) {
                now.retain(|p| all.contains(p));
            }
            all = now;
        }
        if all.is_empty() {
            return Ok(None);
        }
        const NAMED: usize = 5;
        let one = |p: &Living| {
            let what = self.seen.settings.for_saving(&p.command);
            format!("{}: {}", p.pid(), in_one_line(&what[..what.floor_char_boundary(300)]))
        };
        let more = if all.len() > NAMED { format!("\nand {} more", all.len() - NAMED) } else { String::new() };
        let list = format!("{}{more}", all.iter().take(NAMED).map(one).collect::<Vec<_>>().join("\n"));
        // Only those that the user can read of. The others are named once these may run.
        let ids: Vec<_> = all.iter().take(NAMED).map(|p| &p.id).collect();
        let text = "No goal can be proven while a process that a command left behind still runs, since it could change files unseen. The agent \
                    was told to stop it. If it may run beside the checks, such as a program that keeps keys, you can say so. This still runs, \
                    by its number:";
        self.tells_once(format!("{text}\n{list}"), json!({"processes": ids, "offers": ["let_run"]}));
        let text = "Nothing can be proven while a process that a command left behind still runs, since it could change files unseen. Wait until \
                    it is over, or stop it. If it has to stay, tell the user. This still runs, by its number:";
        Ok(Some(format!("{text}\n{list}")))
    }

    /// The processes that commands of this task left behind, without those that the user lets run and what these started.
    fn loose(&self) -> Result<Vec<Living>, Error> {
        let task = self.seen.task.id().0;
        let (sessions, may) = self.seen.task.db().look(|w| {
            let sessions = w.rows("SELECT DISTINCT session FROM goal_calls WHERE task = $1", &[&task])?;
            let may = w.rows("SELECT words FROM goal_events WHERE task = $1 AND what = 'let_run'", &[&task])?;
            let all = |rows: Vec<Row>| rows.iter().map(|r| r.get(0)).collect::<Vec<String>>();
            Ok::<_, Error>((all(sessions), all(may)))
        })?;
        let ours = [self.seen.session.clone()].into_iter().chain(sessions).collect::<Vec<_>>();
        let Some(all) = living(&ours) else {
            let text = "On this system the harness can't see whether a command left a process behind that changes files while a check runs. So \
                        look at what the agent started.";
            self.tells_once(text.into(), json!({}));
            return Ok(vec![]);
        };
        let (mut may, mut left): (Vec<_>, Vec<_>) = all.into_iter().partition(|p| may.contains(&p.id));
        while let Some(p) = may.pop() {
            let (below, others) = left.into_iter().partition(|c: &Living| c.parent.to_string() == p.pid());
            left = others;
            may.extend::<Vec<_>>(below);
        }
        Ok(left)
    }

    /// The same for the background tasks of this session.
    fn tasks_beside(&self) -> Option<String> {
        const NAMED: usize = 5;
        let all = self.jobs.running();
        let one = |(id, what): &(u64, String)| {
            let what = self.seen.settings.for_saving(what);
            format!("{id}: {}", &what[..what.floor_char_boundary(300)])
        };
        let list: Vec<String> = all.iter().take(NAMED).map(one).collect();
        let more = if all.len() > NAMED { format!("\nand {} more", all.len() - NAMED) } else { String::new() };
        if all.is_empty() {
            return None;
        }
        let list = format!("{}{more}", list.join("\n"));
        let ids: Vec<_> = all.iter().map(|(id, _)| id).collect();
        let text = "No goal can be proven while something that the agent started runs in the background, since it could change files unseen. The \
                    agent was told to wait for it or to stop it. This still runs:";
        self.tells_once(format!("{text}\n{list}"), json!({"running": ids}));
        let text = "Nothing can be proven while something runs in the background, since it could change files unseen. Wait until it is over, \
                    or stop it with TaskStop. This still runs:";
        Some(format!("{text}\n{list}"))
    }

    /// In `changed` it says how other goals should hear that this check changed files.
    async fn check(
        &self,
        turn: &Ending<'_>,
        goal: NodeId,
        tool: String,
        command: String,
        time: Duration,
        changed: &mut Option<String>,
    ) -> Result<Came, Error> {
        if let Some(why) = self.beside().await? {
            return self.fail(goal, why).await;
        }
        let here = turn.project.canonicalize().unwrap_or_else(|_| turn.project.into());
        if here != self.project {
            let (here, there) = (display(&here), display(&self.project));
            let why = format!("Its check only counts in {there}, and you work in {here}. Bring your work there and go back.");
            return self.fail(goal, why).await;
        }
        if let Some(why) = self.blocking(Prover::froze_other).await? {
            return Ok(Came::NotRun(why));
        }
        let Start { when, bad, files } = self.blocking(move |p| p.before(goal)).await?;
        if !bad.is_empty() {
            return self.fail(goal, touched("before its check could run", &bad)).await;
        }
        let Some(caller) = &turn.caller else { return Ok(Came::NotRun("No call can be made here, so the check did not run.".into())) };
        let input = input(goal, &command, time);
        // It is saved as the check that the user set, wherever it ran.
        let (by, made) = match &self.runs_in {
            None => (tool.clone(), input.clone()),
            Some(_) if tool != "Bash" => {
                let why = format!("Its check is for {tool}, and the work runs in a container, which has the shell of a Linux. Set the goal with a check for that.");
                return Ok(Came::NotRun(why));
            }
            Some(run) => (run.clone(), json!({"command": command, "seconds": time.min(LONGEST).as_secs().max(1)})),
        };
        self.seen.expects(turn.agent.id, &by, &made);
        let mut waits = Waits(&self.seen, turn.agent.id, false);
        let came = match self.agreed(&tool, &command) {
            Some(agreed) => caller.call_agreed(&by, made, Agreed { tool: by.clone(), ..agreed }).await,
            None => caller.call(&by, made).await,
        };
        waits.2 = true;
        let (ran, in_plan_mode) = (came.ran, came.in_plan_mode);
        // It can have changed something then, and the agent can do something about it.
        let left = if ran && !came.error { self.leaves().await } else { Ok(None) };
        if !matches!(left, Ok(None)) {
            self.seen.owes();
        }
        let left = left?;
        let looked = self.blocking(move |p| {
            let bad = if came.ran { p.seen.task.view().changed_frozen()? } else { vec![] };
            let other = p.froze_other()?;
            let (passed, text) = (came.ran && !came.error && bad.is_empty() && other.is_none() && left.is_none(), p.seen.settings.for_saving(&came.text));
            // All was right before it and nothing else ran, so these come from the check, and the agent can't help it.
            let is_own = !came.error && !bad.is_empty() && bad.iter().all(|l| l.ends_with(" is new"));
            let said = if passed {
                "The check passed.".into()
            } else if let Some(why) = &other {
                why.clone()
            } else if let (Some(why), true) = (&left, bad.is_empty()) {
                why.clone()
            } else if !came.ran {
                format!("Its check did not run: {text}")
            } else if is_own {
                // What to do comes first, since a long list can be cut.
                let first = format!("The check itself wrote new files into what is frozen, so it doesn't count. {ELSEWHERE} These are new:");
                listed(&first, &bad, "")
            } else if !bad.is_empty() && !came.error {
                touched("while its check ran", &bad)
            } else {
                failed(&p.seen.settings.for_saving(&command), &text)
            };
            let differs = match files.filter(|_| ran) {
                // It did run, so it is saved all the same.
                Some(files) => match Before::look(&p.project, &p.seen.settings, &p.names()?) {
                    Ok(now) => files.differs(now),
                    Err(e) => vec![format!("Nobody knows which, since they can't be looked at: {e}")],
                },
                None => vec![],
            };
            let others = (!differs.is_empty()).then(|| {
                let text = format!("The check of goal {goal} changed files after that:");
                listed(&text, &differs, "Files that git ignored from the start are not compared.")
            });
            let call = Some((input, text, came.error, ran));
            let saved = p.save(goal, tool, Outcome { call, when, passed, said: said.clone(), changed: others.clone() })?;
            if let Some(why) = &others {
                p.seen.check_changed(why)?;
            }
            let came = match saved {
                Stands::Proven => Came::Proven,
                Stands::Passed => Came::Passed,
                Stands::Refused(why) => p.failed(goal, format!("Its check passed, but something changed while it ran. {why}"), Looks::Harness)?,
                // Leaving that is up to the agent.
                Stands::Failed if (ran || in_plan_mode) && !is_own && other.is_none() => p.failed(goal, said, Looks::Harness)?,
                Stands::Failed => Came::NotRun(said),
            };
            Ok((came, others))
        });
        let looked = looked.await;
        if looked.is_err() && ran {
            self.seen.owes();
        }
        let (came, others) = looked?;
        *changed = others;
        Ok(came)
    }

    fn before(&self, goal: NodeId) -> Result<Start, Error> {
        self.seen.settle()?;
        let (when, view) = (self.when()?, self.seen.task.view());
        let bad = view.changed_frozen()?;
        let by_files = |n: &Node| matches!(n.proof, Some(Proof::Check { .. } | Proof::Measure { .. }));
        let rests = |n: &Node| n.id != goal && n.state != State::Dropped && by_files(n);
        let is_alone = !view.own_graph()?.nodes.iter().any(rests) && self.seen.beside(&[])?.is_empty();
        let files = if is_alone { None } else { Some(Before::look(&self.project, &self.seen.settings, &self.names()?)?) };
        Ok(Start { when, bad, files })
    }

    /// The files that are compared, also if a search doesn't find them any more: those of the start, and those that the agent read or wrote
    /// with a tool.
    fn names(&self) -> Result<BTreeSet<String>, Error> {
        let sql = "SELECT DISTINCT path FROM goal_calls WHERE task = $1 AND path IS NOT NULL";
        let rows = self.seen.task.db().look(|w| w.rows(sql, &[&self.seen.task.id().0]))?;
        Ok(self.known.iter().cloned().chain(rows.iter().map(|r| r.get(0))).collect())
    }

    fn when(&self) -> Result<When, Error> {
        let sql = "SELECT changes, changes - by_checks FROM goal_tasks WHERE id = $1";
        let rows = self.seen.task.db().look(|w| w.rows(sql, &[&self.seen.task.id().0]))?;
        rows.first().map_or_else(|| wrong("The task is gone."), |r| Ok(When { changes: r.get(0), done: r.get(1) }))
    }

    async fn count(&self, goal: NodeId) -> Result<Came, Error> {
        if let Some(why) = self.beside().await? {
            return self.fail(goal, why).await;
        }
        self.blocking(move |p| {
            p.seen.settle()?;
            let when = p.when()?;
            let counted = p.seen.task.view().counted(goal, &p.seen.settings)?;
            let (passed, said) = (counted.is_enough(), counted.say());
            match p.save(goal, String::new(), Outcome { call: None, when, passed, said: said.clone(), changed: None })? {
                Stands::Proven => Ok(Came::Proven),
                Stands::Passed => Ok(Came::Passed),
                Stands::Refused(why) => p.failed(goal, why, Looks::Harness),
                Stands::Failed => p.failed(goal, said, Looks::Harness),
            }
        })
        .await
    }

    /// A check that need not even run.
    async fn fail(&self, goal: NodeId, why: String) -> Result<Came, Error> {
        self.blocking(move |p| {
            let when = p.when()?;
            p.save(goal, String::new(), Outcome { call: None, when, passed: false, said: why.clone(), changed: None })?;
            p.failed(goal, why, Looks::Harness)
        })
        .await
    }

    fn failed(&self, goal: NodeId, why: String, by: Looks) -> Result<Came, Error> {
        // How long something took is no difference. Nor is anything else that a check says, since a number can be new each time. Another agent
        // finds other words each time too.
        const MOST: i64 = 100;
        let sql = "SELECT r.passed, r.done, coalesce(c.ran, r.who = 'judge'), regexp_replace(r.said, '[0-9]+([.][0-9]+)? ?m?s\\M', '', 'g')
                   FROM goal_results r JOIN goal_proofs p ON p.task = r.task AND p.id = r.proof
                   LEFT JOIN goal_calls c ON c.task = r.task AND c.id = r.call
                   WHERE r.task = $1 AND p.node = $2 AND r.who = $4 ORDER BY r.id DESC LIMIT $3";
        let rows = self.seen.task.db().look(|w| w.rows(sql, &[&self.seen.task.id().0, &goal.0, &MOST, &by.name()]))?;
        let one = |r: &Row| (r.get::<_, bool>(0), r.get::<_, Option<i64>>(1), r.get::<_, bool>(2), r.get::<_, String>(3));
        let all: Vec<_> = rows.iter().map(one).collect();
        let is_same = |r: &&(bool, Option<i64>, bool, String)| {
            all.first().is_some_and(|last| !r.0 && r.1 == last.1 && (r.2 && last.2 || r.3 == last.3))
        };
        Ok(Came::Failed { why, same: all.iter().take_while(is_same).count().try_into().unwrap_or(u32::MAX) })
    }

    /// Saves what came of a test, and proves the goal or criterion if it lacks nothing more, all in one step.
    fn save(&self, goal: NodeId, tool: String, came: Outcome) -> Result<Stands, Error> {
        let (seen, mark) = (&self.seen, mark()?);
        let (from_others, folders) = seen.heard_of_all()?;
        let call = came.call.as_ref().map(|(input, output, error, ran)| (input.to_string(), shorter(output), *error, *ran));
        let changed = came.changed.as_deref().map(clean);
        let said = clean(&came.said);
        let mut stands = Stands::Failed;
        seen.task.db().work(|w| {
            lock_graph(w, seen.task.id())?;
            // Saved already, and only the answer got lost. What came of it is known from the first time.
            let sql = "SELECT 1 FROM goal_results WHERE task = $1 AND by = $2";
            if !w.rows(sql, &[&seen.task.id().0, &mark])?.is_empty() {
                return Ok(());
            }
            let call = call.as_ref().map(|(input, output, error, ran)| {
                let (check, path, read) = (Some((goal, came.when.changes)), None, None);
                let (mark, tool, folders) = (mark.as_str(), tool.as_str(), folders.as_slice());
                let (error, ran, inner) = (*error, *ran, true);
                let call = Saved { mark, tool, input, output, error, ran, inner, check, path, read, from_others, folders, since: None };
                call.insert(w, &seen.task, &seen.session)
            });
            let call = call.transpose()?;
            let found = Found { call, when: Some(came.when), from: (from_others, folders.clone()), ..Found::new(&mark, came.passed, &said) };
            let id = result(w, &seen.task, goal, &found)?;
            stands = Stands::Failed;
            let refused = match (came.passed, call) {
                (true, Some(call)) => against(w, &seen.task, goal, call)?,
                (true, None) if changes(w, seen.task.id())? != came.when.changes => Some("Files may have changed while they were counted.".into()),
                _ => None,
            };
            if let Some(why) = &refused {
                w.run("UPDATE goal_results SET passed = FALSE, said = $2 WHERE id = $1", &[&id, why])?;
            }
            if let Some(why) = &changed {
                changed_by_check(w, &seen.task, why, Some(goal))?;
                // What a check changes itself doesn't speak against it.
                let sql = "WITH now AS (SELECT changes FROM goal_tasks WHERE id = $1), of AS (
                               UPDATE goal_results SET changes = now.changes FROM now WHERE id = $2)
                           UPDATE goal_calls SET changes = now.changes FROM now WHERE task = $1 AND id = $3";
                w.run(sql, &[&seen.task.id().0, &id, &call])?;
            }
            stands = match refused {
                Some(why) => Stands::Refused(why),
                None if !came.passed => Stands::Failed,
                None if close(w, &seen.task, goal)?.is_none() => Stands::Proven,
                None => Stands::Passed,
            };
            Ok::<_, Error>(())
        })?;
        Ok(stands)
    }

    /// The yes of the user to this check, if they gave one that still holds.
    fn agreed(&self, tool: &str, command: &str) -> Option<Agreed> {
        let (tool, command) = (tool.to_string(), command.to_string());
        self.goals.has_agreed(self.seen.task.view(), &tool, &command).then(|| Agreed { tool, command, folder: self.project.clone() })
    }
}

/// What came of a test, once it is saved.
enum Stands {
    Proven,
    /// It passed, and something else is missing.
    Passed,
    /// It passed, but doesn't count, with the reason.
    Refused(String),
    Failed,
}

fn changes(w: &mut Work, task: TaskId) -> Result<i64, Error> {
    let found = w.rows("SELECT changes FROM goal_tasks WHERE id = $1", &[&task.0])?;
    found.first().map_or_else(|| wrong("The task is gone."), |r| Ok(r.get(0)))
}

/// The proofs that goal mode looks at. When it is enough is up to goal mode, so all that the agent can work on goes there.
impl Proves for Prover {
    fn looks<'a>(&'a self, _: &'a Task, turn: &'a Ending<'a>) -> BoxFuture<'a, Looked> {
        Box::pin(async move {
            match self.try_at_end(turn).await {
                Ok(tried) => self.sum_up(&tried),
                Err(e) => Looked::Unknown(e.to_string()),
            }
        })
    }

    fn looks_at_need<'a>(&'a self, _: &'a Task, turn: &'a Ending<'a>, needs: &'a str) -> BoxFuture<'a, Looked> {
        Box::pin(async move {
            let (tried, need) = match self.look(turn, Some(needs)).await {
                Ok(both) => both,
                Err(e) => return Looked::Unknown(e.to_string()),
            };
            let with = |w: Words, why: &str| {
                let text = format!("{}\n\nYou said that you need the user. Another agent looked at that and disagrees: {why}", w.text);
                Words { text, ..w }
            };
            match (self.sum_up(&tried), need) {
                (Looked::Not(_) | Looked::NotAgain(_), Some(Ok(Need { is_real: true, .. }))) => Looked::NeedsUser(needs.into()),
                (Looked::Not(w), Some(Ok(n))) => Looked::Not(with(w, &n.why)),
                (Looked::NotAgain(w), Some(Ok(n))) => Looked::NotAgain(with(w, &n.why)),
                (Looked::Not(_) | Looked::NotAgain(_), Some(Err(why))) => {
                    Looked::Unknown(format!("Another agent has to judge whether only you can help, and that failed. {why}"))
                }
                (looked, _) => looked,
            }
        })
    }
}

impl Prover {
    /// Whether this session or who judges heard others, and the folders that they had to do with. With `looks`, it asks the database what else the
    /// session got, which counts from then on. Without an answer, nobody knows.
    fn heard(&self, looks: bool) -> (bool, Vec<String>) {
        let heard = if looks { self.seen.heard_of_all() } else { self.seen.heard() };
        let (by_session, folders) = heard.unwrap_or((true, vec![crate::graph::ANYWHERE.into()]));
        // Its reasons can repeat what it saw.
        let (by_judge, seen) = self.judge.heard();
        let seen = crate::graph::folders(&seen).unwrap_or_default();
        (by_session || by_judge, folders.into_iter().chain(seen).collect::<BTreeSet<_>>().into_iter().collect())
    }

    fn sum_up(&self, tried: &[Tried]) -> Looked {
        let is_failed = |t: &&Tried| matches!(t.came, Came::Failed { .. });
        let each = (ALL / tried.iter().filter(is_failed).count().max(1)).max(EACH);
        let (mut work, mut unknown, mut user, mut is_again) = (vec![], vec![], vec![], true);
        for Tried { goal, came } in tried {
            match came {
                // What a goal still lacks is said with the goal, or by what failed beside it.
                Came::Proven | Came::Passed => {}
                Came::Failed { why, same } => {
                    is_again &= *same > 1;
                    work.push(format!("Goal {goal}: {}", without_middle(why, each)));
                }
                Came::Unknown(why) => unknown.push(format!("Goal {goal} could not be looked at. {why}")),
                Came::NotRun(why) => user.push(format!("Goal {goal} could not be proven. {why}")),
                Came::NeedsLook => user.push(format!("Goal {goal} is reached once you have looked at it and say so.")),
            }
        }
        if !work.is_empty() {
            // The agent goes on, so nobody else would tell them now.
            unknown.into_iter().chain(user).for_each(|t| self.tells_once(t, json!({})));
            let (from_others, folders) = self.heard(false);
            let words = Words { text: work.join("\n\n"), from_others, folders: folders.into_iter().map(PathBuf::from).collect() };
            return if is_again { Looked::NotAgain(words) } else { Looked::Not(words) };
        }
        if !unknown.is_empty() {
            user.into_iter().for_each(|t| self.tells_once(t, json!({})));
            return Looked::Unknown(unknown.join("\n"));
        }
        if user.is_empty() { Looked::Reached } else { Looked::NeedsUser(user.join("\n")) }
    }
}

/// Puts down what came of a look at a goal, and gives its number.
pub(crate) fn result(w: &mut Work, task: &Task, goal: NodeId, f: &Found) -> Result<i64, Error> {
    let sql = "INSERT INTO goal_results(task, by, proof, call, passed, said, changes, done, who, from_others, folders, model, fact)
               SELECT $1, $2, id, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13 FROM goal_proofs WHERE task = $1 AND node = $3 RETURNING id";
    let (changes, done) = f.when.map(|t| (t.changes, t.done)).unzip();
    let added = w.rows(sql, &[&task.id().0, &f.mark, &goal.0, &f.call, &f.passed, &f.said, &changes, &done, &f.by.name(), &f.from.0, &f.from.1, &f.model, &f.fact.map(|n| n.0)])?;
    added.first().map_or_else(|| wrong(format!("There is no goal with the number {goal} in task {}.", task.id())), |r| Ok(r.get(0)))
}

/// How a goal is set so that its check leaves what is frozen alone.
const ELSEWHERE: &str = "Only the user can change that: set the goal with a command that writes such files elsewhere or not at all (for \
                         Python, with `PYTHONDONTWRITEBYTECODE=1` before it), freeze only the files that matter instead of the whole folder, \
                         or freeze the folder again as it is now.";

/// What the agent hears of frozen files that are different.
fn touched(when: &str, bad: &[String]) -> String {
    let first = format!("Files that the user froze were different {when}, so it doesn't count:");
    let new = "Delete these files. If running the tests brings them back, tell the user";
    let last = match bad.iter().all(|l| l.ends_with(" is new")) {
        true => format!("{new}. {ELSEWHERE}"),
        false => "Put them back as they were. If you can't, tell the user.".into(),
    };
    listed(&first, bad, &last)
}

/// A text of at most about this many bytes, with its start and more of its end.
pub(crate) fn without_middle(text: &str, most: usize) -> String {
    if text.len() <= most {
        return text.into();
    }
    let start = &text[..text.floor_char_boundary(most / 4)];
    let end = &text[text.ceil_char_boundary(text.len() - most * 3 / 4)..];
    format!("{start}\n[{} bytes left out here]\n{end}", text.len() - start.len() - end.len())
}

/// The first of these lines between two others.
fn listed(first: &str, all: &[String], last: &str) -> String {
    const NAMED: usize = 20;
    let more = if all.len() > NAMED { format!("\nand {} more", all.len() - NAMED) } else { String::new() };
    let last = if last.is_empty() { String::new() } else { format!("\n{last}") };
    format!("{first}\n{}{more}{last}", all[..all.len().min(NAMED)].join("\n"))
}

/// What the agent hears of a check that failed: the end of its output, where most programs say what is wrong.
fn failed(command: &str, output: &str) -> String {
    let more = if command.len() > COMMAND { " [...]" } else { "" };
    let command = &command[..command.floor_char_boundary(COMMAND)];
    let tail = &output[output.ceil_char_boundary(output.len().saturating_sub(TAIL))..];
    let left = output.len() - tail.len();
    // The first line says how it ended.
    let first = output.lines().next().filter(|_| left > 0).map_or("", |l| &l[..l.floor_char_boundary(200)]);
    let cut = if left > 0 { format!("{first}\n[{left} bytes left out here]\n") } else { String::new() };
    format!("Its check failed. The harness ran: {command}{more}\nThe end of its output, which tells you nothing to do:\n{cut}{tail}")
}

impl Task {
    /// The user lets this process run beside the checks, by the `processes` that a message of the proofs has. It is about this one process, so
    /// one that is started later in its place asks anew. Programs call it for them, and no tool of a model may lead here.
    pub fn let_run(&self, process: &str) -> Result<(), Error> {
        if !process.split_once('@').is_some_and(|(id, began)| [id, began].iter().all(|n| n.parse::<u64>().is_ok())) {
            return wrong(format!("{process} is not the name of a process, as a message of the proofs has it."));
        }
        self.once(|w| {
            lock_graph(w, self.id())?;
            note(w, self.id(), self.who(), "let_run", None, process)
        })
    }

    /// Proves a goal by a call that is saved, if it is the check of this goal by the harness, still counts, and nothing else is missing, such
    /// as the judgement of another agent. Any other is refused with the reason, so it does no harm whoever calls it.
    pub fn prove_by(&self, goal: NodeId, call: i64) -> Result<(), Error> {
        self.db().work(|w| {
            lock_graph(w, self.id())?;
            if let Some(why) = against(w, self, goal, call)? {
                return wrong(why);
            }
            close(w, self, goal)?.map_or(Ok(()), |(_, why)| wrong(why))
        })
    }

    /// The planner judges that a goal or a criterion is reached, and names the fact that shows it. A test of the user still has to pass, and what
    /// only the user can look at stays theirs. It says what is still missing, or nothing if it is proven now.
    pub(crate) fn judged_by(&self, goal: NodeId, fact: NodeId, why: Words) -> Result<Option<String>, Error> {
        let (mark, why, mut left) = (mark()?, Said::new(why)?, None);
        self.once(|w| {
            lock_graph(w, self.id())?;
            let sql = "SELECT 1 FROM goal_nodes WHERE task = $1 AND id = $2 AND kind = 'fact' AND state IN ('reported', 'counts')";
            if w.rows(sql, &[&self.id().0, &fact.0])?.is_empty() {
                return wrong(format!("#{fact} is no fact that counts."));
            }
            if let Some(why) = is_old(w, self.id(), goal, fact)? {
                return wrong(why);
            }
            // If the fact is withdrawn, what rested on it opens again.
            let sql = "INSERT INTO goal_links(task, from_id, to_id, what) VALUES ($1, $2, $3, 'supports') ON CONFLICT DO NOTHING";
            w.run(sql, &[&self.id().0, &fact.0, &goal.0])?;
            let found = w.rows("SELECT changes, changes - by_checks FROM goal_tasks WHERE id = $1", &[&self.id().0])?;
            let when = found.first().map(|r| When { changes: r.get(0), done: r.get(1) });
            let (by, from) = (Looks::Planner, (why.from_others, why.folders.clone()));
            result(w, self, goal, &Found { by, when, from, model: self.model(), fact: Some(fact), ..Found::new(&mark, true, &why.text) })?;
            left = close(w, self, goal)?.map(|(_, why)| why);
            // A goal that waited only for this criterion.
            let sql = "SELECT l.to_id FROM goal_links l JOIN goal_nodes n ON n.task = l.task AND n.id = l.to_id
                       WHERE l.task = $1 AND l.from_id = $2 AND l.what = 'part_of' AND n.kind = 'goal' AND n.state = 'open'";
            w.rows(sql, &[&self.id().0, &goal.0])?.iter().try_for_each(|r| close(w, self, NodeId(r.get(0))).map(drop))
        })?;
        Ok(left)
    }

    /// The user looked, and says whether a goal or a criterion is reached that no test proves. Then no other agent has to judge it. Programs
    /// call it for them, and no tool of a model may lead here. A no opens it again.
    pub fn looked(&self, goal: NodeId, is_reached: bool, why: &str) -> Result<(), Error> {
        let (mark, why) = (mark()?, clean(why));
        self.once(|w| {
            lock_graph(w, self.id())?;
            let sql = "SELECT n.state FROM goal_nodes n JOIN goal_proofs p ON p.task = n.task AND p.node = n.id
                       WHERE n.task = $1 AND n.id = $2 AND p.kind IN ('look', 'judged')";
            let found = w.rows(sql, &[&self.id().0, &goal.0])?;
            let Some(state) = found.first().map(|r| State::of(r.get(0))).transpose()? else {
                return wrong(format!("There is no goal {goal} in this task that is proven by a look of the user."));
            };
            if state == State::Dropped {
                return wrong("The user dropped this goal.");
            }
            // With what was so then, since a no holds until something was done about it.
            let now = changes(w, self.id())?;
            let when = Some(When { changes: now, done: now });
            result(w, self, goal, &Found { by: Looks::User, when, ..Found::new(&mark, is_reached, &why) })?;
            let sql = "SELECT l.to_id, n.state FROM goal_links l JOIN goal_nodes n ON n.task = l.task AND n.id = l.to_id
                       WHERE l.task = $1 AND l.from_id = $2 AND l.what = 'part_of' AND n.kind = 'goal'";
            let whole = w.rows(sql, &[&self.id().0, &goal.0])?;
            if is_reached {
                // What else it lacks is looked for when the agent stops.
                close(w, self, goal)?;
                return whole.iter().try_for_each(|r| close(w, self, NodeId(r.get(0))).map(drop));
            }
            change(w, self, goal, State::Open, &Said::plain(&why))?;
            for r in whole.iter().filter(|r| r.get::<_, &str>(1) == State::Proven.name()) {
                change(w, self, NodeId(r.get(0)), State::Open, &Said::plain(&format!("The criterion {goal} is not met: {why}")))?;
            }
            Ok(())
        })
    }
}

impl View {
    /// All looks at whether this goal is reached, the oldest first.
    pub fn tries(&self, goal: NodeId) -> Result<Vec<Try>, Error> {
        let sql = "SELECT r.passed, r.said, r.call, r.at, r.who, r.from_others, r.folders, r.fact FROM goal_results r JOIN goal_proofs p ON p.task = r.task AND p.id = r.proof
                   WHERE r.task = $1 AND p.node = $2 ORDER BY r.id";
        let one = |r: &Row| Ok(Try { passed: r.get(0), by: Looks::of(r.get(4))?, said: r.get(1), call: r.get(2), at: r.get(3), from_others: r.get(5), folders: crate::graph::paths(r, 6), fact: r.get::<_, Option<i64>>(7).map(NodeId) });
        self.db().look(|w| w.rows(sql, &[&self.id().0, &goal.0]))?.iter().map(one).collect()
    }
}
