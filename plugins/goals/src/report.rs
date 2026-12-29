//! Tells the user how a task stands and how it ended. All of it is read from the database, so it is the same after a restart,
//! in another program, and before the work begins.

use crate::meter::short;
use crate::types::*;
use crate::{Error, View};
use std::fmt;

/// Bytes of a goal, and of what the agent said last.
const GOAL: usize = 1_000;
const SAID: usize = 6_000;

/// How a task stands, for the user. No model gets it, since nothing says where its texts come from.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub task: TaskInfo,
    /// The goals of the task.
    pub goals: Vec<Node>,
    /// How many work items are done, and how many there are without those that were dropped.
    pub items: (usize, usize),
    /// What the agent said last. It is its own word: only a goal that is proven is reached.
    pub said: String,
    /// The saved session that works on it, or did last. A program goes on with that one.
    pub session: Option<String>,
    /// Commands that the agent started and that still run in its session, as of the end of [`Mode::work`](crate::Mode::work).
    /// Nobody else knows of them, so a report that is read from the database names none.
    pub runs: Vec<String>,
}

impl View {
    /// How the task stands. A program shows it when the user sets a goal, since it names the budget and how each goal is
    /// proven, and when the work has ended.
    pub fn report(&self) -> Result<Report, Error> {
        let (task, graph) = (self.info()?, self.graph()?);
        let mut last = self.last_words()?;
        let of = |kind| graph.nodes.iter().filter(move |n: &&Node| n.kind == kind);
        let all = of(Kind::Item).filter(|n| n.state != State::Dropped).count();
        Ok(Report {
            goals: of(Kind::Goal).cloned().collect(),
            items: (of(Kind::Item).filter(|n| n.state == State::Done).count(), all),
            said: last.remove("said").unwrap_or_default(),
            session: last.remove("session"),
            runs: vec![],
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
