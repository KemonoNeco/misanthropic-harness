//! How a goal is proven: a check that the harness runs, a number that it counts, or the look of the user.
//!
//! - **[`close`] is the only place that proves a goal.** It believes nothing but what the harness saved, and no tool of a model
//!   leads there.
//! - **A check gains no right.** It is a call like any other: the guard and the user decide each time it runs, and a check that
//!   did not run, was cut off or failed is no pass.
//! - **It has to be the newest word.** It counts if it ran after the goal was set and no call that may have changed a file came
//!   since, with the exact command of the user and in the folder of the task, and if all that is frozen was the same before it
//!   and after it.

use crate::calls::{shorter, Saved, Seen, Sees};
use crate::frozen;
use crate::graph::{change, Said};
use crate::{clean, lock_graph, mark, wrong, Error, Goals, Kind, Node, NodeId, Proof, State, Task, TaskId, TaskState, Try, View};
use futures::future::BoxFuture;
use misan_database::{Row, Work};
use misan_harness::plugin::{Ending, Events, Hooks, Plugin, Registry};
use misan_harness::settings::display;
use misan_harness::tools::jobs::Jobs;
use serde_json::{json, Value};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Bytes of the end of a check's output that the agent gets.
const TAIL: usize = 4000;
/// Bytes of a command that are repeated to the agent.
const COMMAND: usize = 1000;
/// The longest time that a tool lets a command run.
pub(crate) const LONGEST: Duration = Duration::from_secs(600);
/// After so many failures that are all the same, with nothing done in between, the agent isn't sent back again.
const STUCK: u32 = 3;

/// Looks after the proofs of a task in one session: it saves the calls, keeps the frozen files as they are, and looks for the
/// proofs.
///
/// As a plugin it does all of it: whenever the main agent ends its turn with no work left open, it looks for the proof of each
/// open goal, and sends the agent back with what is missing. A plugin of its own can use [`Proofs::watch`] instead and decide
/// itself.
#[derive(Clone)]
pub struct Proofs {
    task: Task,
}

/// Looks for the proofs of the goals when a turn ends. Copies are the same.
#[derive(Clone)]
pub struct Prover {
    seen: Arc<Seen>,
    project: PathBuf,
    jobs: Arc<Jobs>,
}

/// Forgets a check that is broken off.
struct Waits<'a>(&'a Seen, u64, bool);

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
    /// The agent has to do something. `why` is for it to read, and can hold the output of a command. `same` says how often in a
    /// row the same came out while nothing was done in between that may have changed a file, with this time.
    Failed { why: String, same: u32 },
    /// The check did not run, such as since the user said no or nobody was there. That is not up to the agent. With the reason.
    NotRun(String),
    /// The user has to look ([`Task::looked`]).
    NeedsLook,
}

/// What a goal is to be closed by.
enum Shown {
    /// A check, by the number of the call.
    Call(i64),
    /// A number or a look, by the number of the result.
    Result(i64),
}

/// Something that was looked at, before it is saved.
struct Outcome {
    call: Option<(Value, String, bool, bool)>,
    /// The number of changes when it began.
    changes: i64,
    passed: bool,
    said: String,
}

/// The arguments with which the check runs. It must not go on in the background after its time, since that looks like a call that
/// worked.
fn input(goal: NodeId, command: &str, time: Duration) -> Value {
    let ms = u64::try_from(time.min(LONGEST).as_millis()).unwrap_or(u64::MAX);
    json!({"command": command, "timeout": ms, "stop_at_timeout": true, "description": format!("Check whether goal {goal} is reached")})
}

/// Proves the goal if this shows it, or says why it doesn't. Nothing else does so.
fn close(w: &mut Work, task: &Task, goal: NodeId, shown: Shown) -> Result<Option<String>, Error> {
    let sql = "SELECT n.state, p.id, p.kind, p.tool, p.command, p.seconds, t.changes
               FROM goal_nodes n JOIN goal_proofs p ON p.task = n.task AND p.node = n.id JOIN goal_tasks t ON t.id = n.task
               WHERE n.task = $1 AND n.id = $2 AND n.kind = 'goal'";
    let found = w.rows(sql, &[&task.id().0, &goal.0])?;
    let Some(g) = found.first() else { return wrong(format!("There is no goal with the number {goal} in task {}.", task.id())) };
    let (state, proof, kind, changes) = (State::of(g.get(0))?, g.get::<_, i64>(1), g.get::<_, &str>(2), g.get::<_, i64>(6));
    let no = |why: String| Ok(Some(why));
    if state == State::Dropped {
        return no("The user dropped this goal.".into());
    }
    match shown {
        Shown::Call(id) => {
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
            let Some(command) = g.get::<_, Option<&str>>(4).filter(|_| kind == "check") else {
                return no(format!("Call {id} is not the proof of this goal, since no command proves it."));
            };
            let time = Duration::from_secs(g.get::<_, i64>(5).unsigned_abs());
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
            if g.get::<_, Option<&str>>(3) != Some(c.get(4)) || wanted != c.get::<_, &str>(5) {
                return no(format!("Call {id} is not the proof of this goal, which is `{command}`."));
            }
            if c.get::<_, Option<i64>>(7) != Some(changes) {
                return no(format!("Files may have changed since call {id}, so it has to run again."));
            }
            if !c.get::<_, bool>(8) {
                return no(format!("Call {id} did not pass as a check."));
            }
        }
        Shown::Result(id) => {
            let sql = "SELECT r.passed, r.at < p.set_at, r.changes FROM goal_results r JOIN goal_proofs p ON p.task = r.task AND p.id = r.proof
                       WHERE r.task = $1 AND r.proof = $2 AND r.id = $3";
            let found = w.rows(sql, &[&task.id().0, &proof, &id])?;
            let Some(r) = found.first().filter(|_| matches!(kind, "measure" | "look")) else {
                return no(format!("Goal {goal} is proven in another way."));
            };
            if !r.get::<_, bool>(0) || r.get(1) {
                return no("That did not show that the goal is reached.".into());
            }
            if kind == "measure" && r.get::<_, Option<i64>>(2) != Some(changes) {
                return no("Files may have changed while they were counted.".into());
            }
        }
    }
    if state != State::Proven {
        change(w, task, goal, State::Proven, &Said::plain(""))?;
    }
    Ok(None)
}

impl Goals {
    /// Looks after the proofs of this task in one session.
    pub fn proofs(&self, task: TaskId) -> Result<Proofs, Error> {
        let Some(task) = self.task(task, "harness")? else { return wrong(format!("There is no task {task}.")) };
        Ok(Proofs { task })
    }
}

impl Proofs {
    /// Saves the calls of the session from now on, and refuses to edit what is frozen. Give the result to a hook of your own that
    /// calls [`Prover::try_at_end`] when a turn ends. That hook needs a [time limit](Hooks::time_limit) in which a user can
    /// answer ([`Prover::TIME`]), and must hold nothing meanwhile that a hook for calls needs too.
    pub fn watch(&self, to: &mut Registry) -> io::Result<Prover> {
        let info = self.task.view().info().map_err(io::Error::other)?;
        let given = PathBuf::from(&info.project);
        let project = given.canonicalize().unwrap_or(given);
        frozen::register(&project, &info.frozen, to);
        let seen = Arc::new(Seen::new(self.task.clone(), to.session(), to.settings().clone()).map_err(io::Error::other)?);
        to.hooks(Sees(seen.clone()));
        Ok(Prover { seen, project, jobs: to.jobs() })
    }
}

impl Plugin for Proofs {
    fn name(&self) -> &str {
        "goal-proofs"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        let most = self.task.view().info().map_err(io::Error::other)?.budget.rounds;
        let prover = self.watch(to)?;
        let events = to.events();
        to.hooks(AtEnd { prover, most, events });
        Ok(())
    }
}

struct AtEnd {
    prover: Prover,
    most: u32,
    /// For what is up to the user and not to the agent.
    events: Events,
}

impl Hooks for AtEnd {
    fn turn_ending<'a>(&'a self, turn: &'a Ending<'a>) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            // A sub-agent only did a part.
            if turn.agent.name.is_some() || self.prover.has_open_work().await {
                return None;
            }
            let tried = self.prover.try_at_end(turn, None).await;
            for t in &tried {
                if let Came::NotRun(why) = &t.came {
                    self.events.tell(&format!("Goal {} could not be proven. {why}", t.goal), json!({"goal": t.goal.0}));
                }
            }
            Prover::sends_back(&tried)
        })
    }

    fn time_limit(&self) -> Duration {
        Prover::TIME
    }

    /// The budget of the task ends it, and not this.
    fn most_rounds(&self) -> u32 {
        self.most
    }
}

impl Prover {
    /// The time that a user has to answer whether the checks of a turn may run.
    pub const TIME: Duration = Duration::from_secs(7 * 24 * 3600);

    /// Does this on a thread that may wait for the database and for files.
    async fn blocking<T: Send + 'static>(&self, work: impl FnOnce(&Prover) -> Result<T, Error> + Send + 'static) -> Result<T, Error> {
        let prover = self.clone();
        let done = tokio::task::spawn_blocking(move || work(&prover)).await;
        done.unwrap_or_else(|_| wrong("The look for a proof stopped unexpectedly."))
    }

    /// Whether an item is still to be done, so that it is too early for a proof.
    pub async fn has_open_work(&self) -> bool {
        let graph = self.blocking(|p| p.seen.task.view().graph()).await;
        let is_open = |n: &Node| n.kind == Kind::Item && matches!(n.state, State::Open | State::Claimed | State::Reported);
        graph.is_ok_and(|g| g.nodes.iter().any(is_open))
    }

    /// Looks for the proof of this goal, or of all that are open, one after another. Call it from [`Hooks::turn_ending`] of the
    /// main agent. A check asks the user as any other call. If the turn is stopped meanwhile, nothing is proven.
    pub async fn try_at_end(&self, turn: &Ending<'_>, goal: Option<NodeId>) -> Vec<Tried> {
        let open = self.blocking(move |p| {
            let view = p.seen.task.view();
            if !matches!(view.info()?.state, TaskState::Running | TaskState::Paused) {
                return Ok(vec![]);
            }
            let is_one = |n: &Node| n.kind == Kind::Goal && n.state == State::Open && goal.is_none_or(|g| g == n.id);
            Ok(view.graph()?.nodes.into_iter().filter(is_one).collect())
        });
        let open = match open.await {
            Ok(open) => open,
            Err(e) => return goal.map(|goal| Tried { goal, came: Came::NotRun(e.to_string()) }).into_iter().collect(),
        };
        let mut all = vec![];
        for n in open {
            let came = match n.proof {
                Some(Proof::Check { tool, command, time }) => self.check(turn, n.id, tool, command, time).await,
                Some(Proof::Measure { .. }) => self.count(n.id).await,
                Some(Proof::Look) | None => Ok(Came::NeedsLook),
            };
            all.push(Tried { goal: n.id, came: came.unwrap_or_else(|e| Came::NotRun(e.to_string())) });
        }
        all
    }

    /// The text that sends the agent back to work, if there is something that it can do. Not if it only runs in circles.
    pub fn sends_back(tried: &[Tried]) -> Option<String> {
        let one = |t: &Tried| match &t.came {
            Came::Failed { why, same } if *same < STUCK => Some(format!("Goal {} is not reached yet. {why}", t.goal)),
            _ => None,
        };
        let all: Vec<String> = tried.iter().filter_map(one).collect();
        (!all.is_empty()).then(|| all.join("\n\n"))
    }

    async fn check(&self, turn: &Ending<'_>, goal: NodeId, tool: String, command: String, time: Duration) -> Result<Came, Error> {
        let here = turn.project.canonicalize().unwrap_or_else(|_| turn.project.into());
        if here != self.project {
            let (here, there) = (display(&here), display(&self.project));
            let why = format!("Its check only counts in {there}, and you work in {here}. Bring your work there and go back.");
            return self.fail(goal, why).await;
        }
        let (changes, bad) = self.blocking(|p| p.before()).await?;
        if !bad.is_empty() {
            return self.fail(goal, touched("before its check could run", &bad)).await;
        }
        let Some(caller) = &turn.caller else { return Ok(Came::NotRun("No call can be made here, so the check did not run.".into())) };
        let input = input(goal, &command, time);
        self.seen.expects(turn.agent.id, &tool, &input);
        let beside: Vec<String> = self.jobs.running().into_iter().map(|(_, what)| what).collect();
        let mut waits = Waits(&self.seen, turn.agent.id, false);
        let came = caller.call(&tool, input.clone()).await;
        waits.2 = true;
        let session = self.clone();
        self.blocking(move |_| {
            let p = session;
            let bad = if came.ran { p.seen.task.view().changed_frozen()? } else { vec![] };
            let (passed, text) = (came.ran && !came.error && bad.is_empty(), p.seen.settings.for_saving(&came.text));
            let said = if passed && beside.is_empty() {
                "The check passed.".into()
            } else if passed {
                // Nobody sees what these change, so the user should know.
                let these = p.seen.settings.for_saving(&beside.join("; "));
                format!("The check passed, but this still ran in the background, and may change files unseen: {these}")
            } else if !came.ran {
                format!("Its check did not run: {text}")
            } else if !bad.is_empty() {
                touched("while its check ran", &bad)
            } else {
                failed(&p.seen.settings.for_saving(&command), &text)
            };
            let ran = came.ran;
            let call = Some((input, text, came.error, ran));
            let refused = p.save(goal, tool, Outcome { call, changes, passed, said: said.clone() })?;
            match refused {
                None if passed => Ok(Came::Proven),
                Some(why) if passed => p.failed(goal, format!("Its check passed, but something changed while it ran. {why}")),
                _ if ran => p.failed(goal, said),
                _ => Ok(Came::NotRun(said)),
            }
        })
        .await
    }

    /// What has to be so before anything is proven: the number of changes so far, and what is different among the frozen files.
    fn before(&self) -> Result<(i64, Vec<String>), Error> {
        self.seen.settle()?;
        Ok((self.changes()?, self.seen.task.view().changed_frozen()?))
    }

    fn changes(&self) -> Result<i64, Error> {
        let rows = self.seen.task.db().look(|w| w.rows("SELECT changes FROM goal_tasks WHERE id = $1", &[&self.seen.task.id().0]))?;
        rows.first().map_or_else(|| wrong("The task is gone."), |r| Ok(r.get(0)))
    }

    async fn count(&self, goal: NodeId) -> Result<Came, Error> {
        self.blocking(move |p| {
            p.seen.settle()?;
            let changes = p.changes()?;
            let counted = p.seen.task.view().counted(goal, &p.seen.settings)?;
            let (passed, said) = (counted.is_enough(), counted.say());
            match p.save(goal, String::new(), Outcome { call: None, changes, passed, said: said.clone() })? {
                None if passed => Ok(Came::Proven),
                Some(why) if passed => p.failed(goal, why),
                _ => p.failed(goal, said),
            }
        })
        .await
    }

    /// A check that need not even run.
    async fn fail(&self, goal: NodeId, why: String) -> Result<Came, Error> {
        self.blocking(move |p| {
            let changes = p.changes()?;
            p.save(goal, String::new(), Outcome { call: None, changes, passed: false, said: why.clone() })?;
            p.failed(goal, why)
        })
        .await
    }

    fn failed(&self, goal: NodeId, why: String) -> Result<Came, Error> {
        // How long something took is no difference.
        let sql = "SELECT count(*) FROM goal_results r, (
                       SELECT r.proof, r.changes, regexp_replace(r.said, '[0-9]+([.][0-9]+)? ?m?s\\M', '', 'g') AS said, r.id
                       FROM goal_results r JOIN goal_proofs p ON p.task = r.task AND p.id = r.proof
                       WHERE p.task = $1 AND p.node = $2 ORDER BY r.id DESC LIMIT 1) last
                   WHERE r.task = $1 AND r.proof = last.proof AND r.id > coalesce((
                       SELECT max(o.id) FROM goal_results o WHERE o.task = $1 AND o.proof = last.proof AND (o.passed
                           OR o.changes IS DISTINCT FROM last.changes
                           OR regexp_replace(o.said, '[0-9]+([.][0-9]+)? ?m?s\\M', '', 'g') <> last.said)), 0)";
        let rows = self.seen.task.db().look(|w| w.rows(sql, &[&self.seen.task.id().0, &goal.0]))?;
        Ok(Came::Failed { why, same: rows[0].get::<_, i64>(0).try_into().unwrap_or(u32::MAX) })
    }

    /// Saves what came of it, and proves the goal if it passed, all in one step. Gives what `close` had against it.
    fn save(&self, goal: NodeId, tool: String, came: Outcome) -> Result<Option<String>, Error> {
        let (seen, mark) = (&self.seen, mark()?);
        let (from_others, folders) = seen.heard()?;
        let call = came.call.as_ref().map(|(input, output, error, ran)| (input.to_string(), shorter(output), *error, *ran));
        let said = clean(&came.said);
        let mut refused = None;
        seen.task.db().work(|w| {
            lock_graph(w, seen.task.id())?;
            // Saved already, and only the answer got lost. What came of it is known from the first time.
            let sql = "SELECT 1 FROM goal_results WHERE task = $1 AND by = $2";
            if !w.rows(sql, &[&seen.task.id().0, &mark])?.is_empty() {
                return Ok(());
            }
            let call = call.as_ref().map(|(input, output, error, ran)| {
                let (check, path, read) = (Some((goal, came.changes)), None, None);
                let (mark, tool, folders) = (mark.as_str(), tool.as_str(), folders.as_slice());
                let (error, ran, inner) = (*error, *ran, true);
                let call = Saved { mark, tool, input, output, error, ran, inner, check, path, read, from_others, folders };
                call.insert(w, &seen.task, &seen.session)
            });
            let call = call.transpose()?;
            let id = result(w, &seen.task, goal, &mark, call, Some(came.changes), came.passed, &said)?;
            refused = None;
            if came.passed {
                refused = close(w, &seen.task, goal, call.map_or(Shown::Result(id), Shown::Call))?;
                if let Some(why) = &refused {
                    w.run("UPDATE goal_results SET passed = FALSE, said = $2 WHERE id = $1", &[&id, why])?;
                }
            }
            Ok::<_, Error>(())
        })?;
        Ok(refused)
    }
}

/// Puts down what came of a look at a goal, and gives its number.
#[allow(clippy::too_many_arguments)]
fn result(
    w: &mut Work,
    task: &Task,
    goal: NodeId,
    mark: &str,
    call: Option<i64>,
    changes: Option<i64>,
    passed: bool,
    said: &str,
) -> Result<i64, Error> {
    let sql = "INSERT INTO goal_results(task, by, proof, call, passed, said, changes)
               SELECT $1, $2, id, $4, $5, $6, $7 FROM goal_proofs WHERE task = $1 AND node = $3 RETURNING id";
    let added = w.rows(sql, &[&task.id().0, &mark, &goal.0, &call, &passed, &said, &changes])?;
    added.first().map_or_else(|| wrong(format!("There is no goal with the number {goal} in task {}.", task.id())), |r| Ok(r.get(0)))
}

/// What the agent hears of frozen files that are different.
fn touched(when: &str, bad: &[String]) -> String {
    const NAMED: usize = 20;
    let more = if bad.len() > NAMED { format!("\nand {} more", bad.len() - NAMED) } else { String::new() };
    let list = bad[..bad.len().min(NAMED)].join("\n");
    let then = "Put them back as they were. If you can't, tell the user.";
    format!("Files that the user froze were different {when}, so it doesn't count:\n{list}{more}\n{then}")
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
    /// Proves a goal by a call that is saved, if it is the check of this goal by the harness and still counts. Any other is
    /// refused with the reason, so it does no harm whoever calls it.
    pub fn prove_by(&self, goal: NodeId, call: i64) -> Result<(), Error> {
        self.db().work(|w| {
            lock_graph(w, self.id())?;
            close(w, self, goal, Shown::Call(call))?.map_or(Ok(()), wrong)
        })
    }

    /// The user looked, and says whether a goal is reached that is up to their look. Programs call it for them, and no tool of a
    /// model may lead here. A no opens it again.
    pub fn looked(&self, goal: NodeId, is_reached: bool, why: &str) -> Result<(), Error> {
        let (mark, why) = (mark()?, clean(why));
        self.once(|w| {
            lock_graph(w, self.id())?;
            let sql = "SELECT n.state FROM goal_nodes n JOIN goal_proofs p ON p.task = n.task AND p.node = n.id
                       WHERE n.task = $1 AND n.id = $2 AND p.kind = 'look'";
            let found = w.rows(sql, &[&self.id().0, &goal.0])?;
            let Some(state) = found.first().map(|r| State::of(r.get(0))).transpose()? else {
                return wrong(format!("There is no goal {goal} in this task that is proven by a look of the user."));
            };
            let id = result(w, self, goal, &mark, None, None, is_reached, &why)?;
            match (is_reached, state) {
                (true, _) => close(w, self, goal, Shown::Result(id))?.map_or(Ok(()), wrong),
                (false, State::Dropped) => wrong("The user dropped this goal."),
                (false, _) => change(w, self, goal, State::Open, &Said::plain(&why)),
            }
        })
    }
}

impl View {
    /// All looks at whether this goal is reached, the oldest first.
    pub fn tries(&self, goal: NodeId) -> Result<Vec<Try>, Error> {
        let sql = "SELECT r.passed, r.said, r.call, r.at FROM goal_results r JOIN goal_proofs p ON p.task = r.task AND p.id = r.proof
                   WHERE r.task = $1 AND p.node = $2 ORDER BY r.id";
        let one = |r: &Row| Try { passed: r.get(0), said: r.get(1), call: r.get(2), at: r.get(3) };
        Ok(self.db().look(|w| w.rows(sql, &[&self.id().0, &goal.0]))?.iter().map(one).collect())
    }
}
