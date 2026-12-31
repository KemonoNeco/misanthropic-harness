//! Points at which plugins look at the work of an agent. None of them can allow a call.

use super::{Caller, Look, Who};
use crate::model::{Giver, Message};
use futures::future::{BoxFuture, FutureExt};
use serde_json::Value;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The most that one plugin can bring through a summary.
pub const CARRIED_BYTES: usize = 8_000;

/// What a plugin does at these points. Each method does nothing unless the plugin has its own. The hooks of all plugins
/// run one after another, in the order in which they were registered, and the agent waits for them.
///
/// A hook that panics or takes longer than [`Hooks::time_limit`] has failed, and the model is told. The limit can only
/// stop a hook where it awaits something, so work that blocks belongs on a thread of its own.
pub trait Hooks: Send + Sync {
    /// The user sent a message, and the model has not seen it yet. A note goes to the model right after the message, and
    /// does not count as the user's word. `Then::EndTurn` keeps the message from the model: it is neither logged nor saved,
    /// and the turn ends. Never called for what an agent tells another one.
    fn user_message<'a>(&'a self, _message: &'a Told<'a>) -> BoxFuture<'a, Then> {
        Box::pin(async { Then::GoOn })
    }

    /// The guard and the user agreed to this call, and it is about to run. An error stops it, with the reason for the
    /// model. Meant for what has to happen first, such as saving the old state of a file. The guard looks at the files
    /// once more afterwards, so in rare cases the call still does not run.
    fn before_run<'a>(&'a self, _call: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    /// A call has its result. Comes before the agent's next call, except for calls that ran at the same time. For calls that
    /// a tool made it only comes once that tool is done, so [`Then::EndTurn`] can't stop a script midway.
    fn after_call<'a>(&'a self, _call: &'a Called<'a>) -> BoxFuture<'a, Then> {
        Box::pin(async { Then::GoOn })
    }

    /// The agent has answered and would stop. A text sends it back to work with that text as a notice. With [`Ending::caller`] it can
    /// make calls first, such as one that looks whether the work is done.
    fn turn_ending<'a>(&'a self, _turn: &'a Ending<'a>) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { None })
    }

    /// A text of this plugin that the agent must not lose when its conversation is summed up, such as an active goal. It
    /// comes through whole, up to [`CARRIED_BYTES`]. Asked for at each summary, so it has to be quick.
    fn carries(&self, _agent: &Who) -> Option<String> {
        None
    }

    /// Whether the conversation is to be summed up before this request goes out, though there is still room, such as when another
    /// model goes on. The model for summaries does it, or else the session's own. If none can, the conversation stays as it is. Asked
    /// before each request if something was answered since the last summary, so it has to be quick.
    fn sums_up(&self, _next: &Next) -> bool {
        false
    }

    fn time_limit(&self) -> Duration {
        Duration::from_secs(10)
    }

    /// Whether a call must not run if `before_run` failed. Otherwise it runs all the same.
    fn required(&self) -> bool {
        false
    }

    /// How often `turn_ending` may send an agent back between two messages to it. The agent's
    /// [`max_steps`](crate::agent::Options::max_steps) holds as well.
    fn most_rounds(&self) -> u32 {
        5
    }
}

/// A message by the user.
pub struct Told<'a> {
    pub agent: &'a Who,
    pub project: &'a Path,
    pub text: &'a str,
}

/// A call that is over.
pub struct Called<'a> {
    pub agent: &'a Who,
    pub tool: &'a str,
    pub input: &'a Value,
    pub project: &'a Path,
    /// What the model gets to read.
    pub output: &'a str,
    pub error: bool,
    /// False if the call was refused, by whomever.
    pub ran: bool,
    /// The files that the tool says it wrote. A command does not say.
    pub wrote: &'a [PathBuf],
    /// A tool or a hook made this call through a [`Caller`], and the model did not see the output.
    pub inner: bool,
    /// The number of the model's reply that led to the call. It only grows. The model made all calls of one reply before
    /// it could read anything about any of them.
    pub step: u64,
    /// The model that made the call. Nothing if that isn't known, such as after a pause that began with an older version.
    pub by: Option<&'a Giver>,
}

/// What happens after a call, or after a message by the user.
#[derive(Clone, Debug, PartialEq)]
pub enum Then {
    GoOn,
    /// The model gets this as a notice, together with the results.
    Note(String),
    /// Ends the turn with this reason. Calls of the same reply that have not started don't run.
    EndTurn(String),
}

/// An answer that would end the turn.
pub struct Ending<'a> {
    pub agent: &'a Who,
    pub project: &'a Path,
    pub answer: &'a str,
    /// How often this hook can still send the agent back. At 0, a text has no effect.
    pub rounds_left: u32,
    /// Makes calls of the tools that the agent has, as the agent would: each goes through its guard with the same rules, questions and
    /// refusals, and stands in the record. That a plugin asks for it is no yes. The model is not told of these calls. They end when
    /// the hook does, also when it takes longer than its [`Hooks::time_limit`], which holds for the time of a question too. The
    /// [time of the turn](crate::agent::Options::max_time) goes on as well: when it is over, this hook and its calls are broken off,
    /// the answer stands unless a hook sent it back before, and only the record tells. Then or after a stop, a look at the calls that
    /// were done may be missing too. Their [`Hooks::before_run`] comes while this hook still waits, so it must hold no lock then that
    /// both need. Their [`Hooks::after_call`] comes once this hook is done. An agent always offers this; only a hook that is called in
    /// another way, as in a test, may get `None`.
    pub caller: Option<Caller>,
}

/// The conversation that is about to go to the model.
pub struct Next<'a> {
    pub agent: &'a Who,
    pub messages: &'a [Message],
}

/// Runs a hook, or says how it failed.
pub(crate) async fn run<T>(hook: &dyn Hooks, work: impl Future<Output = T>) -> Result<T, String> {
    let limit = hook.time_limit();
    match tokio::time::timeout(limit, AssertUnwindSafe(work).catch_unwind()).await {
        Ok(Ok(done)) => Ok(done),
        Ok(Err(_)) => Err("it stopped unexpectedly".into()),
        Err(_) => Err(format!("it took longer than {} seconds", limit.as_secs_f32())),
    }
}
