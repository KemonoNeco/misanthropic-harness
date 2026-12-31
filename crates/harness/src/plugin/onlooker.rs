//! An agent that looks at what the others of a session did, for a plugin that wants it judged. It changes nothing.

use super::Who;
use crate::agent::Agent;
use crate::guard::{Answer, Approver, Question};
use crate::tools::Tool;
use futures::future::BoxFuture;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// The tools of such an agent, as far as the session has them. None can change or start anything.
pub(crate) const LOOKS: &[&str] = &["Read", "Glob", "Grep"];
/// Its name in the record, and for what it takes. A model can call its own agents so too.
pub(crate) const NAME: &str = "judge";

type Make = dyn Fn(&str, Vec<Arc<dyn Tool>>, u32) -> Option<Agent> + Send + Sync;

/// Starts agents that look and judge.
///
/// Each is an agent of the session: the rules of the user and of all plugins hold for it, and what it reads and takes counts like that of
/// any other. But it begins with nothing, its model is the [judge](super::Registry::judge) of the session, and it only has the tools for
/// reading files. Nobody is asked for it, so a call that would need a yes doesn't run. What it says is a text of an agent, and never a
/// yes to anything.
#[derive(Clone, Default)]
pub struct Onlooker(Arc<Inner>);

#[derive(Default)]
struct Inner {
    make: OnceLock<Box<Make>>,
    /// The numbers of those that were started.
    all: Mutex<HashSet<u64>>,
}

impl Onlooker {
    pub(crate) fn makes(&self, make: Box<Make>) {
        let _ = self.0.make.set(make);
    }

    /// Whether this is one of them, for hooks. A name can't tell, since models give names too.
    pub fn is_one(&self, who: &Who) -> bool {
        self.0.all.lock().unwrap_or_else(PoisonError::into_inner).contains(&who.id)
    }

    /// A new one with this system prompt, which can answer this many times until it has to come to its end. `own` are tools of the plugin
    /// for it. They must not change anything either. Nothing if the session hasn't started yet, or is over.
    pub fn start(&self, system: &str, own: Vec<Arc<dyn Tool>>, steps: u32) -> Option<Agent> {
        let agent = self.0.make.get()?(system, own, steps)?;
        self.0.all.lock().unwrap_or_else(PoisonError::into_inner).insert(agent.id());
        Some(agent)
    }
}

/// There is no way to the user from here.
pub(crate) struct Unasked;

impl Approver for Unasked {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Nobody })
    }
}
