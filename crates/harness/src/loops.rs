//! Notices an agent that goes in circles: the same call with the same result, a cycle of a few calls, or the same failure
//! again and again. First it warns the model, then it ends the turn. It only uses the hooks that plugins have too, so the
//! core loop knows nothing of it.

use crate::guard::{in_order, stamp};
use crate::plugin::{Called, Hooks, Then, Told};
use futures::future::BoxFuture;
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};

/// The name under which the loop guard ends a turn, in [`Ended::EndedBy`](crate::agent::Ended::EndedBy).
pub const NAME: &str = "loop guard";

/// The longest cycle that is noticed.
const LONGEST: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    /// The model is warned when it does the same for this many times in a row.
    pub warn: usize,
    /// The turn ends at this many.
    pub stop: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { warn: 3, stop: 5 }
    }
}

struct Step {
    /// The tool, its arguments and what it gave.
    all: u64,
    /// The tool and its error. Nothing if it did not fail, or in a way that says too little.
    failure: Option<u64>,
}

pub(crate) struct LoopGuard {
    limits: Limits,
    /// The newest steps of each agent.
    steps: Mutex<HashMap<u64, VecDeque<Step>>>,
}

impl LoopGuard {
    pub fn new(limits: Limits) -> LoopGuard {
        // One time is no repeat, and the warning has to come first.
        let warn = limits.warn.max(2);
        LoopGuard { limits: Limits { warn, stop: limits.stop.max(warn + 1) }, steps: Mutex::default() }
    }

    fn look(&self, call: &Called) -> Then {
        if call.inner || is_meant_to_repeat(call) {
            return Then::GoOn;
        }
        let text = |parts: &[&str]| stamp(parts.join("\0").as_bytes());
        let step = Step {
            all: text(&[call.tool, &in_order(call.input), call.output]),
            // A refusal reads the same for each call, and so does a command that fails without a word.
            failure: (call.error && call.ran && says_much(call.output)).then(|| text(&[call.tool, call.output])),
        };
        let mut all = self.steps.lock().unwrap_or_else(PoisonError::into_inner);
        let steps = all.entry(call.agent.id).or_default();
        steps.push_back(step);
        if steps.len() > LONGEST * self.limits.stop {
            steps.pop_front();
        }
        let (times, what) = repeats(steps);
        if times >= self.limits.stop {
            steps.clear();
            return Then::EndTurn(format!("You did {what} {times} times in a row, also after a warning."));
        }
        if times >= self.limits.warn {
            return Then::Note(format!(
                "You have now done {what} {times} times in a row. Doing it again won't change that. Look at what you know, and \
                 try something else, or say what holds you up. At {} times your turn ends.",
                self.limits.stop
            ));
        }
        Then::GoOn
    }
}

/// Calls that look at something that goes on meanwhile. The text of `computer` does not say what changed on the screen.
fn is_meant_to_repeat(call: &Called) -> bool {
    let waits = |c: &str| c.contains("sleep ") || c.to_lowercase().contains("start-sleep");
    matches!(call.tool, "TaskList" | "TaskGet" | "ListAgents" | "computer")
        || call.input["command"].as_str().is_some_and(waits)
        // The output of a background task, or of a long result.
        || call.input["file_path"].as_str().is_some_and(crate::tools::output::is_output)
}

fn says_much(error: &str) -> bool {
    let said = match error.strip_prefix("Exit code ") {
        Some(rest) => rest.split_once('\n').map_or("", |(_, said)| said),
        None => error,
    };
    !said.trim().is_empty()
}

/// How often the newest steps repeat what came before them, and what it is that repeats.
fn repeats(steps: &VecDeque<Step>) -> (usize, String) {
    let newest_first = || steps.iter().rev();
    let mut best = (1, String::new());
    for length in 1..=LONGEST.min(steps.len()) {
        let same = newest_first().zip(newest_first().skip(length)).take_while(|(a, b)| a.all == b.all).count();
        // Only whole rounds count. In a cycle of several calls, the last one may just have been begun again.
        let times = same / length + 1;
        if times > best.0 {
            let what = match length {
                1 => "the same call with the same result".into(),
                n => format!("the same {n} calls with the same results"),
            };
            best = (times, what);
        }
    }
    let first = steps.back().and_then(|s| s.failure);
    let failed = newest_first().take_while(|s| first.is_some() && s.failure == first).count();
    if failed > best.0 {
        best = (failed, "a call that failed with the same error".into());
    }
    best
}

impl Hooks for LoopGuard {
    fn user_message<'a>(&'a self, message: &'a Told<'a>) -> BoxFuture<'a, Then> {
        self.steps.lock().unwrap_or_else(PoisonError::into_inner).remove(&message.agent.id);
        Box::pin(async { Then::GoOn })
    }

    fn after_call<'a>(&'a self, call: &'a Called<'a>) -> BoxFuture<'a, Then> {
        let then = self.look(call);
        Box::pin(async { then })
    }
}
