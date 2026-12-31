//! Joins a session, to know when the user waits there and to tell what was set aside. Adds no tool and no text for the model.

use crate::busy::Wait;
use crate::{Hearing, News, Upkeep};
use futures::future::BoxFuture;
use misan_harness::model::{Heard, Model, ModelError, Reply, Request, Stop};
use misan_harness::plugin::{Called, Ending, Hooks, Look, Plugin, Registry, Then, Told, Who};
use serde_json::json;
use std::io;
use std::sync::Arc;

impl Plugin for Upkeep {
    fn name(&self) -> &str {
        "upkeep"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        // What an earlier version left there is taken over at the start. Jobs can't be added there, but limits could be lifted.
        to.guard(&self.0.kept.folder);
        // The same holds for the counts and locks, and the password of the database is enough for that.
        if let Some(server) = self.0.kept.db.folder() {
            to.lock_away(server);
        }
        let events = to.events();
        let hear = move |news: &News| match news {
            News::SetAside(a) => {
                let data = json!({"set_aside": {"job": a.item.job, "key": a.item.key}, "why": a.why});
                events.tell(&a.to_string(), data);
            }
            News::Problem(why) => events.tell(&format!("The upkeep does not work: {why}"), json!({"problem": why})),
        };
        let wait = Wait::Session(to.session().into(), self.number());
        to.hooks(Watch { _hearing: self.listen(true, Arc::new(hear)), upkeep: self.clone(), wait });
        Ok(())
    }
}

/// Lives as long as the session.
struct Watch {
    upkeep: Upkeep,
    wait: Wait,
    _hearing: Hearing,
}

impl Watch {
    /// The user waits for the main agent. Others can work in the background.
    fn sign(&self, agent: &Who) {
        if agent.name.is_none() {
            self.upkeep.0.busy.start(self.wait.clone());
        }
    }
}

impl Hooks for Watch {
    fn user_message<'a>(&'a self, message: &'a Told<'a>) -> BoxFuture<'a, Then> {
        self.sign(message.agent);
        Box::pin(async { Then::GoOn })
    }

    fn before_run<'a>(&'a self, call: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        self.sign(call.agent);
        Box::pin(async { Ok(()) })
    }

    fn after_call<'a>(&'a self, call: &'a Called<'a>) -> BoxFuture<'a, Then> {
        self.sign(call.agent);
        Box::pin(async { Then::GoOn })
    }

    // Not at once: another plugin can send the agent back to work here, and this one does not hear of it.
    fn turn_ending<'a>(&'a self, turn: &'a Ending<'a>) -> BoxFuture<'a, Option<String>> {
        if turn.agent.name.is_none() {
            self.upkeep.0.busy.end_soon(|w| *w == self.wait);
        }
        Box::pin(async { None })
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.upkeep.0.busy.end(|w| *w == self.wait);
    }
}

impl Upkeep {
    /// The same model, and while it replies, the user counts as waiting. Give it to the sessions with the plugin, which then
    /// also learns of a turn that ends with an error. Never use it in a job, which would stop itself.
    pub fn watches(&self, model: Arc<dyn Model>) -> Arc<dyn Model> {
        Arc::new(Watched { model, upkeep: self.clone() })
    }
}

struct Watched {
    model: Arc<dyn Model>,
    upkeep: Upkeep,
}

/// A reply that is awaited. Dropping it ends that, also if the user stopped the turn.
struct Awaited<'a> {
    upkeep: &'a Upkeep,
    wait: Wait,
    /// The agent has something to go on with, or its answer.
    goes_on: bool,
}

impl Drop for Awaited<'_> {
    fn drop(&mut self) {
        let busy = &self.upkeep.0.busy;
        if !self.goes_on {
            // Nothing says which session asked. One that still works gives another sign with its next step.
            busy.end_soon(|w| matches!(w, Wait::Session(..)));
        }
        busy.end(|w| *w == self.wait);
    }
}

impl Model for Watched {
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
            let wait = Wait::Reply(self.upkeep.number());
            self.upkeep.0.busy.start(wait.clone());
            let mut awaited = Awaited { upkeep: &self.upkeep, wait, goes_on: false };
            let reply = self.model.reply(r, heard).await;
            awaited.goes_on = reply.as_ref().is_ok_and(|r| matches!(r.stop, Stop::Done | Stop::Tools));
            reply
        })
    }
}
