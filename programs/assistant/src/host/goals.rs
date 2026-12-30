//! Goals of the owner, the same wherever they talk. The work on one goes on beside all conversations. What it asks or tells goes where only the owner
//! reads.

use super::{lock, Cause, ForOwner, Front, Host, Known};
use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Approver, Choice, Question, Secret, SecretAsk};
use misan_plugin_goals::{Desk, Order};
use misan_plugin_security::is_test;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// How long the work gets at the end of the program to come to rest.
const PAUSES: Duration = Duration::from_secs(10);

/// Where only the owner reads. Asked again each time until it works.
pub(super) async fn direct<F: Front>(front: &F, known: &OnceLock<u64>) -> Option<u64> {
    if let Some(at) = known.get() {
        return Some(*at);
    }
    match front.direct().await {
        Ok(at) => Some(*known.get_or_init(|| at)),
        Err(e) => {
            eprintln!("The direct messages of the owner could not be opened: {e}");
            None
        }
    }
}

/// Asks the owner what the work on goals needs to know, as it belongs to no conversation.
struct InPrivate<F> {
    front: Arc<F>,
    direct: Arc<OnceLock<u64>>,
    owner: u64,
}

impl<F: Front> InPrivate<F> {
    async fn way(&self) -> Option<Arc<dyn Approver>> {
        let owner = self.owner;
        let cause: Cause = Arc::new(move |_| owner);
        Some(self.front.owner(direct(self.front.as_ref(), &self.direct).await?, true, cause))
    }
}

impl<F: Front> Approver for InPrivate<F> {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async move {
            match self.way().await {
                Some(way) => way.ask(q).await,
                None => Answer::Nobody,
            }
        })
    }
    fn secret<'a>(&'a self, ask: &'a SecretAsk) -> BoxFuture<'a, Option<Secret>> {
        Box::pin(async move { self.way().await?.secret(ask).await })
    }
    fn choose<'a>(&'a self, questions: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async move { self.way().await?.choose(questions).await })
    }
}

/// Why the agent can't have this tool for goals now, if so. Others can write in a conversation, and read what is said there.
pub(super) fn refuses(tool: &str, known: &Mutex<Known>, owner: u64, is_private: bool) -> Option<String> {
    if !["GoalPropose", "GoalShow"].contains(&tool) {
        return None;
    }
    let is_theirs = {
        let known = lock(known);
        known.speaker == owner && known.cause == owner
    };
    match tool {
        _ if !is_theirs => Some("Goals are only for your owner, when they wrote the message that you answer.".into()),
        "GoalShow" if !is_private => Some("Others can read this conversation, so tell your owner to ask you in their direct messages how their goals stand.".into()),
        _ => None,
    }
}

impl<F: Front> Host<F> {
    /// All goals of this home, with whoever works on them.
    pub(super) async fn goals(&self) -> Result<&Desk, String> {
        let a = self.assistant.as_ref().ok_or("I only have goals with a folder for work.")?;
        let begin = async || {
            let user = InPrivate { front: self.front.clone(), direct: self.direct.clone(), owner: self.setup.owner };
            let news: Arc<Mutex<ForOwner>> = self.for_owner.clone();
            // Without the marks around it, since more comes behind it.
            let before = format!("{} ", self.front.command("goal").trim_matches('`'));
            a.goals(&before, Arc::new(user), move |text| lock(&news).waiting.push(text.into())).await
        };
        self.goals.get_or_try_init(begin).await
    }

    /// Does what the owner typed about their goals. The answer can be about all that they do, so show it to nobody else.
    pub async fn goal(&self, typed: &str) -> String {
        let done = async {
            let order = if ["help", "?"].contains(&typed.trim()) { None } else { Some(Order::of(typed, &[])?) };
            if let Some(Order::Set(w) | Order::Suggest(w)) = &order {
                if is_test(&w.goal) {
                    return Err("A security test only begins at your computer.".into());
                }
            }
            self.goals().await?.command(typed).await
        };
        done.await.unwrap_or_else(|e: String| e)
    }

    /// Has the owner told which goals wait for them, once after a start.
    pub(super) async fn goals_that_wait(&self) {
        if self.assistant.is_none() {
            return;
        }
        let waits = async {
            let desk = self.goals().await?.clone();
            super::aside(move || desk.waits()).await.map_err(|e| e.to_string())?
        };
        match waits.await {
            Ok(text) => lock(&self.for_owner).waiting.extend(text),
            Err(e) => eprintln!("Goals: {e}"),
        }
    }

    /// The program ends. A goal that is worked on is paused, and goes on once the owner says so.
    pub async fn close(&self) {
        if let Some(desk) = self.goals.get() {
            desk.closes(PAUSES).await;
        }
    }
}
