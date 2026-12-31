//! Reaches an agent while it works: a message before its next step, one for after its turn, or a stop.

use crate::guard::{Job, Refusals, Shared};
use crate::local::LocalOnly;
use crate::model::Giver;
use crate::store::{json, Saver};
use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use tokio::sync::Notify;

/// When an agent gets a message.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum When {
    /// Before its next request to the model. Calls that run are finished first, and those of the same reply that have not
    /// started are skipped, since the message may have changed what is wanted.
    Now,
    /// Once its turn has ended.
    Later,
}

/// Who sent a message. The harness fills this in.
#[derive(Clone, Debug, PartialEq)]
pub struct Sender {
    /// The name of a sub-agent. Nothing for the main agent of its session.
    pub agent: Option<Arc<str>>,
    pub session: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Word {
    /// By whoever gives this agent its tasks: the user for the main agent, another agent for a sub-agent.
    Said(String),
    /// By another agent or session. It is content, and never the user's word.
    Letter(Sender, String),
}

struct Item {
    id: u64,
    when: When,
    word: Word,
    /// It came with a stop, which has done its work once the agent has the message.
    stops: bool,
}

#[derive(Default)]
struct State {
    last: u64,
    waiting: VecDeque<Item>,
    stop: bool,
}

#[derive(Default)]
struct Inner {
    state: Mutex<State>,
    bell: Notify,
}

/// The way to an agent from outside its turn. All copies lead to the same one. A message that no turn has taken waits:
/// [`Agent::notice`](crate::agent::Agent::notice) returns for it, and `go_on` or `say` hands it over.
#[derive(Clone, Default)]
pub struct Steer(Arc<Inner>);

impl Steer {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn add(&self, when: When, word: Word) -> u64 {
        self.put(when, word, false)
    }

    fn put(&self, when: When, word: Word, stops: bool) -> u64 {
        let id = {
            let mut s = self.state();
            s.last += 1;
            let id = s.last;
            s.waiting.push_back(Item { id, when, word, stops });
            s.stop |= stops;
            id
        };
        self.0.bell.notify_waiters();
        id
    }

    /// Hands a message by the user to the agent. The number is for [`Steer::take_back`].
    pub fn say(&self, when: When, text: &str) -> u64 {
        self.add(when, Word::Said(text.into()))
    }

    /// Ends the turn that is running, with the reply and the calls that are under way. Nothing happens between turns.
    pub fn stop(&self) {
        {
            let mut s = self.state();
            s.stop = true;
            // This one ends the turn, whichever message comes to the agent first.
            s.waiting.iter_mut().for_each(|i| i.stops = false);
        }
        self.0.bell.notify_waiters();
    }

    /// The same, but the agent goes on at once with this message.
    pub fn stop_and_say(&self, text: &str) -> u64 {
        self.put(When::Now, Word::Said(text.into()), true)
    }

    /// Takes a message back that the agent has not read yet.
    pub fn take_back(&self, id: u64) -> Option<String> {
        let mut s = self.state();
        let at = s.waiting.iter().position(|i| i.id == id)?;
        s.waiting.remove(at).map(|i| match i.word {
            Word::Said(t) | Word::Letter(_, t) => t,
        })
    }

    /// Takes all back that the user said and the agent has not read yet, the oldest first. What other agents wrote stays.
    pub fn take_said(&self) -> Vec<String> {
        let mut s = self.state();
        let (said, rest) = std::mem::take(&mut s.waiting).into_iter().partition::<Vec<_>, _>(|i| matches!(i.word, Word::Said(_)));
        s.waiting = rest.into();
        said.into_iter().filter_map(|i| if let Word::Said(t) = i.word { Some(t) } else { None }).collect()
    }

    /// Whether the user said something that the agent has not read yet.
    pub fn has_said(&self) -> bool {
        self.state().waiting.iter().any(|i| matches!(i.word, Word::Said(_)))
    }

    /// The numbers of the messages that the agent has not read yet.
    pub fn unread(&self) -> Vec<u64> {
        self.state().waiting.iter().map(|i| i.id).collect()
    }

    pub(crate) fn has_now(&self) -> bool {
        self.state().waiting.iter().any(|i| i.when == When::Now)
    }

    pub(crate) fn has_any(&self) -> bool {
        !self.state().waiting.is_empty()
    }

    /// The next message, of those for now or of all.
    pub(crate) fn next(&self, all: bool) -> Option<Word> {
        let mut s = self.state();
        let at = s.waiting.iter().position(|i| all || i.when == When::Now)?;
        let item = s.waiting.remove(at)?;
        // Else the stop would end the turn before the message was answered.
        s.stop &= !item.stops;
        Some(item.word)
    }

    pub(crate) fn begin(&self) {
        self.state().stop = false;
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.state().stop
    }

    async fn until(&self, there: impl Fn(&State) -> bool) {
        loop {
            let bell = self.0.bell.notified();
            tokio::pin!(bell);
            // From here on no bell is missed, also if it rings while the state is looked at.
            bell.as_mut().enable();
            if there(&self.state()) {
                return;
            }
            bell.await;
        }
    }

    pub(crate) async fn arrived(&self) {
        self.until(|s| !s.waiting.is_empty()).await;
    }

    /// What the work gives, or nothing if the turn is stopped before.
    pub(crate) async fn unless_stopped<T>(self, work: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            () = self.until(|s| s.stop) => None,
            done = work => Some(done),
        }
    }
}

/// Where other sessions can write to this one. It gives them no say: what arrives is content, with its sender named.
#[derive(Clone)]
pub struct Address {
    pub(crate) steer: Steer,
    pub(crate) shared: Arc<Shared>,
    /// Saves what comes in while the session is idle, only as long as it is there.
    pub(crate) saver: Option<Weak<Saver>>,
}

impl Address {
    pub fn session(&self) -> &str {
        self.shared.session()
    }

    /// What was declined or blocked in this session so far, for [`Config::refused`](crate::session::Config::refused) of another one.
    /// The address may outlive the session.
    pub fn refusals(&self) -> Refusals {
        self.shared.refusals()
    }

    /// Agents of another session write these files, so this one can run what they wrote. As [`Config::written`](crate::session::Config::written),
    /// for a session that runs already. It only ever restricts.
    pub fn knows_written(&self, files: &[std::path::PathBuf]) {
        self.shared.knows_written(files);
    }

    /// Whether the session heard text from the web or another place outside so far, also in what it was told by others.
    pub fn heard_others(&self) -> bool {
        self.shared.heard_others()
    }

    /// Which model gave the last reply of the main agent, which is the one whose calls run now. Nothing before the first.
    pub fn answered_by(&self) -> Option<Giver> {
        self.shared.answered_by()
    }

    pub(crate) fn local(&self) -> Option<&LocalOnly> {
        self.shared.local()
    }

    /// Delivers the text that this call hands over, see [`Plan::hands_over`](crate::tools::Plan::hands_over), so the
    /// guard of the sender has checked it: what was declined or blocked there can't be passed on. The sender comes from
    /// the call too. What was refused there is refused here from now on. The number is for [`Steer::take_back`].
    pub fn deliver(&self, job: &Job, when: When) -> Result<u64, String> {
        let text = job.hands_over().filter(|t| !t.trim().is_empty()).ok_or("There is no message to send.")?;
        self.shared.adopt(&job.shared().refusals());
        if let Some(s) = self.saver.as_ref().and_then(Weak::upgrade) {
            // If that fails, the next step saves it.
            let shared = self.shared.clone();
            s.save_states(move || vec![("refused".into(), json(&shared.refusals()))]);
        }
        Ok(self.steer.add(when, Word::Letter(job.sender(), text.into())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_ends_with_the_message_that_brought_it_unless_there_was_another() {
        let steer = Steer::default();
        steer.stop_and_say("do this");
        assert!(steer.is_stopped() && steer.next(false).is_some() && !steer.is_stopped());
        // One for itself after that still ends the turn.
        steer.stop_and_say("do this");
        steer.stop();
        assert!(steer.next(false).is_some() && steer.is_stopped());
    }
}
