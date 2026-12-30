//! How a goal is proven: a check that the harness runs, a number that it counts, or the look of the user.
//!
//! - **[`close`] is the only place that proves a goal.** It believes nothing but what the harness saved, and no tool of a model
//!   leads there.
//! - **A check gains no right.** It is a call like any other: the guard and the user decide each time it runs, and a check that
//!   did not run, was cut off or failed is no pass.
//! - **It has to be the newest word.** It counts if it ran after the goal was set and no call that may have changed a file came
//!   since, with the exact command of the user and in the folder of the task, and if all that is frozen was the same before it
//!   and after it.
//! - **Nothing runs beside it** that a session of the task started, since nobody sees what that changes, and when. That goes for background
//!   tasks and for what a command cut loose, unless the user lets it run ([`Task::let_run`]). The user hears what it is.
//! - **The proof is the one that the user set.** What the session knew of it at its start is compared with the database, since a command can
//!   get at that too.
//! - **A check can change files too**, such as a formatter. Then the goals that were proven before it are looked at again.

use crate::calls::{changed_by_check, shorter, Saved, Seen, Sees};
use crate::frozen::{self, in_one_line};
use crate::measure::{known, Before};
use crate::graph::{change, nodes, Said};
use crate::{clean, lock_graph, mark, note, wrong, Error, Goals, Kind, Looked, Node, NodeId, Proof, Proves, State, Task, TaskId, TaskState};
use crate::{Try, View, Words};
use futures::future::BoxFuture;
use misan_database::{Row, Work};
use misan_harness::plugin::{Ending, Events, Registry};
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
    task: Task,
}

/// Looks for the proofs of the goals when a turn ends. Copies are the same.
#[derive(Clone)]
pub struct Prover {
    seen: Arc<Seen>,
    project: PathBuf,
    jobs: Arc<Jobs>,
    /// For what is up to the user and not to the agent.
    events: Events,
    /// What they were told already.
    told: Arc<Mutex<HashSet<String>>>,
    wanted: Arc<Mutex<Wanted>>,
    /// The files of the project that a search found at the start, so that no rule for git hides them later.
    known: Arc<BTreeSet<String>>,
}

/// What the user set, as this session knows it. A command can change the database.
struct Wanted {
    proofs: BTreeMap<i64, Option<Proof>>,
    /// What is frozen, with its checksums.
    frozen: String,
    /// The last change to that by the user.
    froze: i64,
}

impl Wanted {
    fn of(view: &View) -> Result<Wanted, Error> {
        let goals = view.db().look(|w| nodes(w, view.id(), None))?.into_iter().filter(|n| n.kind == Kind::Goal);
        let (frozen, froze) = view.frozen_sum()?;
        Ok(Wanted { proofs: goals.map(|n| (n.id.0, n.proof)).collect(), frozen, froze })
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
    when: When,
    passed: bool,
    said: String,
    /// What the check changed in the project, for the other goals.
    changed: Option<String>,
}

/// How many changes there were when a look began, and how many of these were not by a check.
#[derive(Clone, Copy)]
struct When {
    changes: i64,
    done: i64,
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
    /// calls [`Prover::try_at_end`] when a turn ends. That hook needs a [time limit](misan_harness::plugin::Hooks::time_limit) in which a user can
    /// answer ([`Prover::TIME`]), and must hold nothing meanwhile that a hook for calls needs too.
    pub fn watch(&self, to: &mut Registry) -> io::Result<Prover> {
        let info = self.task.view().info().map_err(io::Error::other)?;
        let given = PathBuf::from(&info.project);
        let project = given.canonicalize().unwrap_or(given);
        frozen::register(&project, &info.frozen, to);
        let seen = Arc::new(Seen::new(self.task.clone(), to.session(), to.settings().clone(), &project).map_err(io::Error::other)?);
        to.hooks(Sees(seen.clone()));
        let wanted = Arc::new(Mutex::new(Wanted::of(self.task.view()).map_err(io::Error::other)?));
        let known = Arc::new(known(&project, to.settings()));
        Ok(Prover { seen, project, jobs: to.jobs(), events: to.events(), told: Arc::default(), wanted, known })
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

    /// Looks for the proofs of all goals that are open, one after another. Call it from
    /// [`Hooks::turn_ending`](misan_harness::plugin::Hooks::turn_ending) of the main agent. A check asks the user as any
    /// other call. If the turn is stopped meanwhile, nothing is proven.
    ///
    /// A check that changes files opens the goals again that were proven before it. They are then looked at once
    /// more. An error is about all of them: tell the user, since nobody knows then what is open.
    pub async fn try_at_end(&self, turn: &Ending<'_>) -> Result<Vec<Tried>, Error> {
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
                Some(Proof::Look) | None => Ok(Came::NeedsLook),
            };
            all.insert(n.id.0, came.unwrap_or_else(|e| Came::Unknown(e.to_string())));
            let Some(why) = changed else { continue };
            for again in self.open().await? {
                let id = again.id;
                // Those that failed have been looked at, and those that wait still will be.
                if left.iter().any(|l| l.id == id) || all.get(&id.0).is_some_and(|c| *c != Came::Proven) {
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
        Ok(all.into_iter().map(|(id, came)| Tried { goal: NodeId(id), came }).collect())
    }

    /// The goals that are still open.
    async fn open(&self) -> Result<Vec<Node>, Error> {
        self.blocking(|p| {
            let view = p.seen.task.view();
            if !matches!(view.info()?.state, TaskState::Running | TaskState::Paused) {
                return Ok(vec![]);
            }
            let is_one = |n: &Node| n.kind == Kind::Goal && n.state == State::Open;
            Ok(view.graph()?.nodes.into_iter().filter(is_one).collect())
        })
        .await
    }

    /// Tells the user this, but not again and again.
    fn tells_once(&self, text: String, data: Value) {
        if self.told.lock().unwrap_or_else(PoisonError::into_inner).insert(text.clone()) {
            self.events.tell(&text, data);
        }
    }

    /// Why the proof of this goal is not the one that the user set. They can only set one with a new task, so nobody else may have.
    fn is_other(&self, n: &Node) -> Option<String> {
        let is_same = self.wanted.lock().unwrap_or_else(PoisonError::into_inner).proofs.get(&n.id.0).is_some_and(|p| *p == n.proof);
        (!is_same).then(|| self.was_changed(&format!("The proof of goal {}", n.id)))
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
        let ids: Vec<_> = all.iter().map(|p| &p.id).collect();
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
        self.seen.expects(turn.agent.id, &tool, &input);
        let mut waits = Waits(&self.seen, turn.agent.id, false);
        let came = caller.call(&tool, input.clone()).await;
        waits.2 = true;
        let ran = came.ran;
        let looked = self.blocking(move |p| {
            let bad = if came.ran { p.seen.task.view().changed_frozen()? } else { vec![] };
            let other = p.froze_other()?;
            let (passed, text) = (came.ran && !came.error && bad.is_empty() && other.is_none(), p.seen.settings.for_saving(&came.text));
            // All was right before it and nothing else ran, so these come from the check, and the agent can't help it.
            let is_own = !came.error && !bad.is_empty() && bad.iter().all(|l| l.ends_with(" is new"));
            let said = if passed {
                "The check passed.".into()
            } else if let Some(why) = &other {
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
            let refused = p.save(goal, tool, Outcome { call, when, passed, said: said.clone(), changed: others.clone() })?;
            if let Some(why) = &others {
                p.seen.check_changed(why)?;
            }
            let came = match refused {
                None if passed => Came::Proven,
                Some(why) if passed => p.failed(goal, format!("Its check passed, but something changed while it ran. {why}"))?,
                _ if ran && !is_own && other.is_none() => p.failed(goal, said)?,
                _ => Came::NotRun(said),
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
        let is_alone = !view.graph()?.nodes.iter().any(rests) && self.seen.beside(&[])?.is_empty();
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
            let when = p.when()?;
            p.save(goal, String::new(), Outcome { call: None, when, passed: false, said: why.clone(), changed: None })?;
            p.failed(goal, why)
        })
        .await
    }

    fn failed(&self, goal: NodeId, why: String) -> Result<Came, Error> {
        // How long something took is no difference. Nor is anything else that a check says, since a number can be new each time.
        const MOST: i64 = 100;
        let sql = "SELECT r.passed, r.done, coalesce(c.ran, FALSE), regexp_replace(r.said, '[0-9]+([.][0-9]+)? ?m?s\\M', '', 'g')
                   FROM goal_results r JOIN goal_proofs p ON p.task = r.task AND p.id = r.proof
                   LEFT JOIN goal_calls c ON c.task = r.task AND c.id = r.call
                   WHERE r.task = $1 AND p.node = $2 ORDER BY r.id DESC LIMIT $3";
        let rows = self.seen.task.db().look(|w| w.rows(sql, &[&self.seen.task.id().0, &goal.0, &MOST]))?;
        let one = |r: &Row| (r.get::<_, bool>(0), r.get::<_, Option<i64>>(1), r.get::<_, bool>(2), r.get::<_, String>(3));
        let all: Vec<_> = rows.iter().map(one).collect();
        let is_same = |r: &&(bool, Option<i64>, bool, String)| {
            all.first().is_some_and(|last| !r.0 && r.1 == last.1 && (r.2 && last.2 || r.3 == last.3))
        };
        Ok(Came::Failed { why, same: all.iter().take_while(is_same).count().try_into().unwrap_or(u32::MAX) })
    }

    /// Saves what came of it, and proves the goal if it passed, all in one step. Gives what `close` had against it.
    fn save(&self, goal: NodeId, tool: String, came: Outcome) -> Result<Option<String>, Error> {
        let (seen, mark) = (&self.seen, mark()?);
        let (from_others, folders) = seen.heard_of_all()?;
        let call = came.call.as_ref().map(|(input, output, error, ran)| (input.to_string(), shorter(output), *error, *ran));
        let changed = came.changed.as_deref().map(clean);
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
                let (check, path, read) = (Some((goal, came.when.changes)), None, None);
                let (mark, tool, folders) = (mark.as_str(), tool.as_str(), folders.as_slice());
                let (error, ran, inner) = (*error, *ran, true);
                let call = Saved { mark, tool, input, output, error, ran, inner, check, path, read, from_others, folders };
                call.insert(w, &seen.task, &seen.session)
            });
            let call = call.transpose()?;
            let id = result(w, &seen.task, goal, &mark, call, Some(came.when), came.passed, &said)?;
            refused = None;
            if came.passed {
                refused = close(w, &seen.task, goal, call.map_or(Shown::Result(id), Shown::Call))?;
                if let Some(why) = &refused {
                    w.run("UPDATE goal_results SET passed = FALSE, said = $2 WHERE id = $1", &[&id, why])?;
                }
            }
            if let Some(why) = &changed {
                changed_by_check(w, &seen.task, why, Some(goal))?;
            }
            Ok::<_, Error>(())
        })?;
        Ok(refused)
    }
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
}

impl Prover {
    fn sum_up(&self, tried: &[Tried]) -> Looked {
        let is_failed = |t: &&Tried| matches!(t.came, Came::Failed { .. });
        let each = (ALL / tried.iter().filter(is_failed).count().max(1)).max(EACH);
        let (mut work, mut unknown, mut user, mut is_again) = (vec![], vec![], vec![], true);
        for Tried { goal, came } in tried {
            match came {
                Came::Proven => {}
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
            let (from_others, folders) = {
                let (from_others, folders) = self.seen.heard().unwrap_or((true, vec![]));
                (from_others, folders.into_iter().map(PathBuf::from).collect())
            };
            let words = Words { text: work.join("\n\n"), from_others, folders };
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
#[allow(clippy::too_many_arguments)]
fn result(
    w: &mut Work,
    task: &Task,
    goal: NodeId,
    mark: &str,
    call: Option<i64>,
    when: Option<When>,
    passed: bool,
    said: &str,
) -> Result<i64, Error> {
    let sql = "INSERT INTO goal_results(task, by, proof, call, passed, said, changes, done)
               SELECT $1, $2, id, $4, $5, $6, $7, $8 FROM goal_proofs WHERE task = $1 AND node = $3 RETURNING id";
    let (changes, done) = when.map(|t| (t.changes, t.done)).unzip();
    let added = w.rows(sql, &[&task.id().0, &mark, &goal.0, &call, &passed, &said, &changes, &done])?;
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
