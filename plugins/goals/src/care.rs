//! What a program looks after around the work of agents: that nobody changes what the user forbids, that the user hears of it, and how the work
//! ends. Goal mode does it for one agent, and the engine for all.

use crate::frozen::in_one_line;
use crate::meter::{locked, short};
use crate::types::*;
use crate::{note, Error, Report, Running, Task, View};
use misan_harness::guard::{Refusals, Shared};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Files that are named to the user at once, and bytes of words that are repeated to them.
const FILES: usize = 100;
const WHY: usize = 1_500;

/// What the user can do with the suggestion of a proof.
pub(crate) const ONLY_NEW: &str = "The proof of a goal never changes. A new goal can have this one.";

/// Tells the user something, with what a program can offer for it.
pub type Tells = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// Database calls block.
pub(crate) async fn aside<T: Send + 'static>(work: impl FnOnce() -> Result<T, Error> + Send + 'static) -> Result<T, Error> {
    tokio::task::spawn_blocking(work).await.unwrap_or_else(|_| Err(Error::Other("A look at the goals stopped unexpectedly.".into())))
}

pub(crate) struct Care {
    task: Task,
    project: PathBuf,
    tells: Tells,
    /// The limits that the user heard of.
    limits: Mutex<HashMap<i64, LimitState>>,
    /// The last suggestion of a proof that they heard of.
    proofs: Mutex<i64>,
}

impl Care {
    pub fn new(task: Task, project: PathBuf, tells: Tells) -> Arc<Care> {
        Arc::new(Care { task, project, tells, limits: Mutex::default(), proofs: Mutex::default() })
    }

    pub fn project(&self) -> &Path {
        &self.project
    }

    pub fn tell(&self, text: &str, data: Value) {
        (self.tells)(text, data);
    }

    /// Compares what nobody may change with how it was at the last look, and tells the user what is different.
    pub async fn looks_over(self: &Arc<Self>) {
        let me = self.clone();
        let look = move || {
            let view = me.task.view();
            if view.in_force()?.is_empty() {
                return Ok((vec![], None));
            }
            let state = view.info()?.state;
            if state.has_ended() {
                return Ok((vec![], Some(format!("the task has ended already ({state})"))));
            }
            let (found, done) = me.task.look_over_each(&me.project);
            Ok((found, done.err().map(|e| e.to_string())))
        };
        let (found, failed) = aside(look).await.unwrap_or_else(|e| (vec![], Some(e.to_string())));
        for (limit, lines) in found {
            let path = in_one_line(&limit.path);
            let more = lines.len().saturating_sub(FILES);
            let more = if more > 0 { format!("\nand {more} more") } else { String::new() };
            let all = lines.iter().take(FILES).map(|l| in_one_line(l)).collect::<Vec<_>>().join("\n");
            let text = format!(
                "Something changed though nobody may change {path} in this task:\n{all}{more}\nNobody can tell who did it, so it may have \
                 been you. The limit {} holds on until you drop it.",
                limit.id
            );
            self.tell(&text, json!({"limit": limit.id, "changed": lines, "offers": ["drop_limit"]}));
        }
        if let Some(why) = failed {
            let text = format!("Whether something changed that nobody may change in this task could not be looked at: {why}");
            self.tell(&text, json!({}));
        }
    }

    /// Tells the user of proofs that an agent suggests. What was there when the work begins stands in the report.
    async fn offers_proofs(self: &Arc<Self>, is_known: bool) {
        let me = self.clone();
        let all = match aside(move || me.task.view().suggested_proofs()).await {
            Ok(all) => all,
            Err(e) => return self.tell(&format!("What proofs were suggested could not be looked up: {e}"), json!({})),
        };
        for (id, text) in all {
            let is_new = std::mem::replace(&mut *locked(&self.proofs), id) < id;
            if is_new && !is_known {
                let text = format!("An agent suggests another proof. {}\n{ONLY_NEW}", short(&in_one_line(&text), WHY));
                self.tell(&text, json!({"suggested": id, "offers": ["use_proof"]}));
            }
        }
    }

    /// Tells the user of limits and proofs that are new, and what they can do with each. Of those that `is_known`, only what waits for them.
    pub async fn offers_limits(self: &Arc<Self>, is_known: bool) {
        self.offers_proofs(is_known).await;
        let me = self.clone();
        let all = match aside(move || me.task.view().limits()).await {
            Ok(all) => all,
            Err(e) => return self.tell(&format!("What nobody may change in this task could not be looked up: {e}"), json!({})),
        };
        for l in all {
            let old = locked(&self.limits).insert(l.id, l.state);
            if old == Some(l.state) || l.state == LimitState::Dropped || (is_known && l.state == LimitState::On) {
                continue;
            }
            let (id, path, words) = (l.id, in_one_line(&l.path), short(&in_one_line(&l.words), WHY));
            let (text, offers) = match l.state {
                LimitState::On => {
                    let (me, limit) = (self.clone(), l.clone());
                    let before = match aside(move || me.task.changed_before(&limit, &me.project)).await {
                        Ok(all) if all.is_empty() => String::new(),
                        Ok(all) => {
                            let more = if all.len() > FILES { format!("\nand {} more", all.len() - FILES) } else { String::new() };
                            format!("\nBut the agent worked there already:\n{}{more}", all[..all.len().min(FILES)].join("\n"))
                        }
                        Err(e) => format!("\nWhether the agent changed something there already could not be looked up: {e}"),
                    };
                    // It says nothing of whose words these are, since the user can have let one hold that an agent suggested.
                    let text = format!("Nobody may change {path} in this task from now on: \"{words}\". You can drop this limit ({id}).{before}");
                    (text, vec!["drop_limit"])
                }
                _ => (
                    format!(
                        "An agent suggests that nobody may change {path} in this task: \"{words}\". It doesn't hold unless you say so. \
                         You can let this limit ({id}) hold, or drop it."
                    ),
                    vec!["hold_limit", "drop_limit"],
                ),
            };
            self.tell(&text, json!({"limit": id, "offers": offers}));
        }
    }
}

/// What was refused in both.
pub(crate) fn both(a: &Refusals, b: &Refusals) -> Refusals {
    let all = Shared::default();
    all.adopt(a);
    all.adopt(b);
    all.refusals()
}

impl View {
    /// The proofs that agents suggested to the user, the oldest first, each with a number that grows.
    pub fn suggested_proofs(&self) -> Result<Vec<(i64, String)>, Error> {
        let sql = "SELECT min(id), words FROM goal_events WHERE task = $1 AND what = 'suggested' AND words <> '' GROUP BY words ORDER BY min(id)";
        Ok(self.db().look(|w| w.rows(sql, &[&self.id().0]))?.iter().map(|r| (r.get(0), r.get(1))).collect())
    }
}

impl Task {
    /// What was declined or blocked in the sessions of this task. The next ones take it over. It only ever restricts.
    pub(crate) fn refused(&self) -> Result<Refusals, Error> {
        let rows = self.db().look(|w| w.rows("SELECT refused FROM goal_tasks WHERE id = $1", &[&self.id().0]))?;
        let text: &str = rows.first().map_or("", |r| r.get(0));
        if text.is_empty() { Ok(Refusals::default()) } else { serde_json::from_str(text).map_err(|e| Error::Other(format!("What was refused before can't be read: {e}"))) }
    }

    /// The files that agents of this task changed with a tool.
    pub(crate) fn written(&self, project: &Path) -> Result<Vec<PathBuf>, Error> {
        let sql = "SELECT path FROM goal_calls WHERE task = $1 AND ran AND NOT error AND path IS NOT NULL AND tool NOT IN ('Read', 'ContainerRead') GROUP BY path ORDER BY max(id)";
        Ok(self.db().look(|w| w.rows(sql, &[&self.id().0]))?.iter().map(|r| project.join(r.get::<_, &str>(0))).collect())
    }

    /// Adds what was refused in a session.
    pub(crate) fn add_refused(&self, more: &Refusals) -> Result<(), Error> {
        let old = self.refused()?;
        self.once(|w| {
            let state = crate::lock(w, self.id())?;
            let rows = w.rows("SELECT refused FROM goal_tasks WHERE id = $1", &[&self.id().0])?;
            let now = rows.first().and_then(|r| serde_json::from_str(r.get(0)).ok()).unwrap_or_else(|| old.clone());
            let all = both(&now, more);
            if state.has_ended() || all == now {
                return Ok(());
            }
            let text = crate::clean(&serde_json::to_string(&all).map_err(|e| Error::Other(e.to_string()))?);
            w.run("UPDATE goal_tasks SET refused = $2 WHERE id = $1", &[&self.id().0, &text]).map(drop)
        })
    }
}

/// Saves how the work ended or that it pauses, with the last words of the agent, and reads the report from what was saved. `end` is `None` if
/// the task goes on elsewhere or later.
pub(crate) fn finish(run: &Running, said: &str, end: Option<&End>, more: &str, pauses: bool) -> Result<Report, Error> {
    let task = run.task();
    let says = |what: &'static str, words: &str| {
        task.once(|w| match crate::lock(w, task.id())?.has_ended() {
            true => Ok(()),
            false => note(w, task.id(), "agent", what, None, &crate::clean(words)),
        })
    };
    if !said.is_empty() {
        says("said", said)?;
    }
    let tests = match task.view().changed_tests() {
        Ok(all) => all.join("\n"),
        Err(e) => format!("They could not be compared: {e}"),
    };
    if task.view().last_words()?.get("tests").map_or("", |t| t) != tests {
        says("tests", &tests)?;
    }
    let done = match end {
        Some(end) => run.end_with(end, more),
        // The user can have said to go on since.
        None if pauses => task.once(|w| match crate::lock_graph(w, task.id())? {
            TaskState::Running => task.become_(w, TaskState::Paused, ""),
            _ => Ok(()),
        }),
        None => Ok(()),
    };
    // The user can have ended it just now.
    if let (Err(e), false) = (done, task.view().info()?.state.has_ended()) {
        return Err(e);
    }
    task.view().report()
}
