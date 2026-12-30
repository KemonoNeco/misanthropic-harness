//! Shows how a yes of the user can count for more than one call: a command that they allowed runs again without a question, until
//! the session ends, if they want that. A plugin can't answer for the user, so it stands between them and the agent and listens.

use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Approver, Choice, Pick, Question, Secret, SecretAsk, Why};
use misan_harness::plugin::{Plugin, Registry};
use misan_harness::settings::Settings;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};

const YES: &str = "Yes, until this session ends";

/// The plugin, for one session. Give the session what [`Again::asks`] gives in place of the way to the user, too.
#[derive(Clone, Default)]
pub struct Again(Arc<Mutex<Option<Arc<Settings>>>>);

impl Again {
    pub fn asks(&self, user: Arc<dyn Approver>) -> Arc<dyn Approver> {
        Arc::new(Listens(user, self.clone()))
    }
}

impl Plugin for Again {
    fn name(&self) -> &str {
        "again"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(to.settings().clone());
        Ok(())
    }
}

struct Listens(Arc<dyn Approver>, Again);

impl Approver for Listens {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async move {
            let answer = self.0.ask(q).await;
            // Not what asks for another reason, nor what text by others may have wanted.
            if answer == Answer::Yes && q.why == Why::NoReviewer && !q.heard_others {
                let settings = self.1 .0.lock().unwrap_or_else(PoisonError::into_inner).clone();
                // In a rule, these stand for other text.
                let command = q.input["command"].as_str().filter(|c| !c.contains(['*', '?', '[', '{', '\\']));
                let pick = |label: &str| Pick { label: label.into(), description: String::new(), preview: None };
                // Nobody has to answer this, so Esc must not stop the work.
                let offer = Choice {
                    question: "Run this again without asking?".into(),
                    options: vec![pick("No"), pick(YES)],
                    by: None,
                    multi_select: false,
                    header: None,
                    may_skip: true,
                };
                let (Some(s), Some(c)) = (settings, command) else { return answer };
                if self.0.choose(&[offer]).await.is_some_and(|a| a == [YES]) {
                    let _ = s.allow_now(&format!("{}({c})", q.tool));
                }
            }
            answer
        })
    }

    fn choose<'a>(&'a self, questions: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        self.0.choose(questions)
    }

    fn secret<'a>(&'a self, ask: &'a SecretAsk) -> BoxFuture<'a, Option<Secret>> {
        self.0.secret(ask)
    }
}
