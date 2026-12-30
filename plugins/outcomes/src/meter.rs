//! Hooks don't see which model answers, what that costs, or how long the user takes for an answer. These stand around the
//! model and the way to the user, and tell the plugin.

use crate::worker::Event;
use crate::Inner;
use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Approver, Choice, Question, Secret, SecretAsk};
use misan_harness::model::{Heard, Model, ModelError, Reply, Request};
use std::sync::Arc;
use std::time::Instant;

pub(crate) struct Counted {
    pub model: Arc<dyn Model>,
    pub main: bool,
    pub to: Arc<Inner>,
}

/// A request without a reply yet. If it goes before there is one, there will be none: it failed, or the turn was stopped.
struct Open<'a>(Option<&'a Inner>);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        if let Some(to) = self.0 {
            to.tell(|| Event::Failed { at: Instant::now() });
        }
    }
}

impl Model for Counted {
    fn name(&self) -> &str {
        self.model.name()
    }
    fn behind(&self) -> String {
        self.model.behind()
    }
    fn window(&self) -> Option<u64> {
        self.model.window()
    }
    fn is_local(&self) -> bool {
        self.model.is_local()
    }
    fn address(&self) -> Option<String> {
        self.model.address()
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(async move {
            let mut open = Open(self.main.then_some(&*self.to));
            if self.main {
                self.to.tell(|| Event::Asked { at: Instant::now() });
            }
            let reply = self.model.reply(r, heard).await;
            if let Ok(r) = &reply {
                open.0 = None;
                self.to.tell(|| Event::Reply { model: self.model.behind(), usage: r.usage, main: self.main });
            }
            reply
        })
    }
}

pub(crate) struct Waits {
    pub user: Arc<dyn Approver>,
    pub to: Arc<Inner>,
}

/// A question that is open. It also ends if the turn is stopped.
struct Asking<'a>(&'a Inner, Instant);

impl Drop for Asking<'_> {
    fn drop(&mut self) {
        self.0.tell(|| Event::Waited { from: self.1, to: Instant::now() });
    }
}

impl Approver for Waits {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async move {
            let _asking = Asking(&self.to, Instant::now());
            self.user.ask(q).await
        })
    }
    fn choose<'a>(&'a self, questions: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async move {
            let _asking = Asking(&self.to, Instant::now());
            self.user.choose(questions).await
        })
    }

    fn secret<'a>(&'a self, ask: &'a SecretAsk) -> BoxFuture<'a, Option<Secret>> {
        Box::pin(async move {
            let _asking = Asking(&self.to, Instant::now());
            self.user.secret(ask).await
        })
    }
}
