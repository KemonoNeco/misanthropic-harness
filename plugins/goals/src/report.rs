//! Tells the user how a task stands and how it ended. All of it is read from the database, so it is the same after a restart,
//! in another program, and before the work begins.

use crate::frozen::in_one_line;
use crate::meter::short;
use crate::proof::without_middle;
use crate::types::*;
use crate::{Error, View};
use std::collections::HashMap;
use std::fmt;

/// Bytes of a goal, and of what the agent said last.
const GOAL: usize = 1_000;
const SAID: usize = 6_000;
/// Bytes of what a look said, and of its end by which it is known again in another text.
const LOOK: usize = 1_500;
const SAME: usize = 200;
/// Files that are named under each heading.
const FILES: usize = 100;

/// How a task stands, for the user. No model gets it, since nothing says where its texts come from.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub task: TaskInfo,
    /// The goals of the task.
    pub goals: Vec<Node>,
    /// What the last look at a goal brought, such as the end of what its check said: for each that is open, and for each that is proven by a
    /// number.
    pub looks: Vec<(NodeId, String)>,
    /// How many work items are done, and how many there are without those that were dropped.
    pub items: (usize, usize),
    /// What the agent said last. It is its own word: only a goal that is proven is reached.
    pub said: String,
    /// The saved session that works on it, or did last. A program goes on with that one.
    pub session: Option<String>,
    /// Commands that the agent started and that still run in its session, as of the end of [`Mode::work`](crate::Mode::work).
    /// Nobody else knows of them, so a report that is read from the database names none.
    pub runs: Vec<String>,
    /// What nobody may change while the task is worked on, and what an agent only suggests for that. The user can drop each, or let one
    /// hold that is only suggested ([`Task::drop_limit`](crate::Task::drop_limit), [`Task::hold_limit`](crate::Task::hold_limit)).
    pub limits: Vec<Limit>,
    /// What changed there all the same, as far as it was compared, a line for each file.
    pub broken: Vec<String>,
    /// The files that look like tests, are not frozen and are different since the task was set, as of the end of the work.
    pub tests: Vec<String>,
}

impl View {
    /// What the last look at each goal said.
    fn last_looks(&self) -> Result<HashMap<i64, String>, Error> {
        let sql = "SELECT DISTINCT ON (p.node) p.node, r.said FROM goal_results r JOIN goal_proofs p ON p.task = r.task AND p.id = r.proof
                   WHERE r.task = $1 AND r.said <> '' ORDER BY p.node, r.id DESC";
        Ok(self.db().look(|w| w.rows(sql, &[&self.id().0]))?.iter().map(|r| (r.get(0), r.get(1))).collect())
    }

    /// How the task stands. A program shows it when the user sets a goal, since it names the budget and how each goal is
    /// proven, and when the work has ended.
    pub fn report(&self) -> Result<Report, Error> {
        let (task, graph) = (self.info()?, self.graph()?);
        let mut last = self.last_words()?;
        let of = |kind| graph.nodes.iter().filter(move |n: &&Node| n.kind == kind);
        let all = of(Kind::Item).filter(|n| n.state != State::Dropped).count();
        let is_told = |n: &&Node| n.state == State::Open || (n.state == State::Proven && matches!(n.proof, Some(Proof::Measure { .. })));
        // How the task stands is of use without it too.
        let mut looks = self.last_looks().map_err(|e| format!("What it brought can't be read: {e}"));
        let mut look = |n: &Node| match &mut looks {
            Ok(all) => all.remove(&n.id.0),
            Err(why) => Some(why.clone()),
        };
        let looks = of(Kind::Goal).filter(is_told).filter_map(|n| Some((n.id, look(n)?))).collect();
        Ok(Report {
            goals: of(Kind::Goal).cloned().collect(),
            looks,
            items: (of(Kind::Item).filter(|n| n.state == State::Done).count(), all),
            said: last.remove("said").unwrap_or_default(),
            session: last.remove("session"),
            runs: vec![],
            limits: self.limits()?.into_iter().filter(|l| l.state != LimitState::Dropped).collect(),
            broken: self.broken_limits()?.iter().map(|l| in_one_line(l)).collect(),
            tests: last.remove("tests").unwrap_or_default().lines().map(String::from).collect(),
            task,
        })
    }
}

fn proof(p: &Proof) -> String {
    match p {
        Proof::Check { tool, command, time } => format!("{tool} runs without an error within {}: {command}", in_words(*time)),
        Proof::Measure { pattern, percent } => format!("{percent}% of the files that fit {pattern} are checked"),
        Proof::Look => "you look at it".into(),
    }
}

/// These files under a heading, or nothing if there are none.
fn listed(f: &mut fmt::Formatter, heading: &str, all: &[String]) -> fmt::Result {
    if all.is_empty() {
        return Ok(());
    }
    writeln!(f, "{heading}")?;
    all.iter().take(FILES).try_for_each(|l| writeln!(f, "- {l}"))?;
    if all.len() > FILES { writeln!(f, "- and {} more", all.len() - FILES) } else { Ok(()) }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let t = &self.task;
        let how = match t.state {
            TaskState::Waiting => "waits for its turn",
            TaskState::Running => "is worked on",
            TaskState::Paused => "is paused, and goes on when you say so",
            TaskState::Done => "is done",
            TaskState::Blocked => "is blocked",
            TaskState::NeedsUser => "needs you",
            TaskState::OutOfBudget => "has used up its budget",
            TaskState::Stopped => "was stopped",
        };
        writeln!(f, "Goal {}, {}, {how}.", t.id, short(t.title.trim(), GOAL))?;
        if !t.why.trim().is_empty() {
            writeln!(f, "{}", t.why.trim())?;
        }
        for g in &self.goals {
            let mark = match g.state {
                State::Proven => "reached",
                State::Dropped => "dropped",
                _ => "open",
            };
            writeln!(f, "- [{mark}] {}", short(g.text.trim(), GOAL))?;
            if let Some(p) = &g.proof {
                writeln!(f, "  Proven when {}", proof(p))?;
            }
            if let Some((_, said)) = self.looks.iter().find(|(id, _)| *id == g.id) {
                let end = &said[said.ceil_char_boundary(said.len().saturating_sub(SAME))..];
                // Why the task ended can say it already.
                if !t.why.contains(end.trim()) {
                    writeln!(f, "  The last look at it: {}", without_middle(said.trim(), LOOK))?;
                }
            }
        }
        if self.items.1 > 0 {
            writeln!(f, "Work items: {} of {} done.", self.items.0, self.items.1)?;
        }
        writeln!(f, "Budget: {}.", t.budget)?;
        if t.began.is_some() {
            writeln!(f, "Used: {}.", t.used)?;
        }
        if !self.runs.is_empty() {
            writeln!(f, "Still running: {}. Whoever closes the session ends it.", self.runs.join("; "))?;
        }
        for l in &self.limits {
            let (path, words) = (in_one_line(&l.path), short(&in_one_line(l.words.trim()), GOAL));
            match l.state {
                LimitState::On => writeln!(f, "Nobody may change {path}: \"{words}\". You can drop this limit ({}).", l.id)?,
                _ => writeln!(f, "Suggested: nobody may change {path}, \"{words}\". You can let this limit ({}) hold, or drop it.", l.id)?,
            }
        }
        listed(f, "Changed though nobody may change it. Nobody can tell who did it, so it may have been you:", &self.broken)?;
        listed(f, "Look at these. They look like tests, were not frozen, and are different since the goal was set:", &self.tests)?;
        if t.state == TaskState::OutOfBudget {
            // One that is not at its limit had no room for the next request.
            let (u, b) = (&t.used, &t.budget);
            let over = [(u.rounds >= b.rounds, "rounds"), (u.time >= b.time, "time")];
            let over: Vec<_> = over.iter().filter(|(is, _)| *is).map(|(_, what)| *what).collect();
            let what = if over.is_empty() { "tokens".into() } else { over.join(" and ") };
            writeln!(f, "What ran out: {what}. Only you can allow more.")?;
        }
        if !self.said.trim().is_empty() {
            let is_shown = if t.state == TaskState::Done { "" } else { ", which nobody checked" };
            writeln!(f, "What the agent said last{is_shown}:\n{}", short(self.said.trim(), SAID))?;
        }
        Ok(())
    }
}
