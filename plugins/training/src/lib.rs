//! Lets the user tune a model on this computer with examples from their own use, and take that back. The agent has no tool for
//! any of it.
//!
//! ```no_run
//! # use misan_plugin_training::*; use misan_harness::store::Store; use misan_plugin_outcomes::log::{Clean, Log};
//! # use std::{path::Path, sync::Arc};
//! # async fn f(options: Options, store: Store, log: Log, given: Vec<Given>, facts: Vec<String>) -> Result<(), String> {
//! // At each start of the program. It starts the local model again if the last program crashed in a round.
//! let (training, news) = Training::open(Path::new("/home/me/.misan/training"), options).await?;
//! let service = |model: &str| model.starts_with("claude").then(|| "Anthropic".to_string());
//! let sources = Sources {
//!     store: &store, log: &log, given, asked: vec![], facts, keys: Clean::default(), service: &service, fixed_tests: vec![],
//! };
//! // The user looks through them, and takes some out.
//! let found = training.collect(&sources)?;
//! println!("{}", found.list());
//! training.take_out(&found.examples[0])?;
//! // Stops the local model, trains, tests, and starts the model again as it was.
//! let about = training.round(&sources, For::Talk)?.wait().await?;
//! // Only if the user says so, and only if it passed every test.
//! training.switch_on(&about.id).await?;
//! training.back(For::Talk).await?;
//! # Ok(()) }
//! ```
//!
//! - **What trains is a program of the user**, behind [`Trainer`]. None is chosen or installed here.
//! - **Examples are collected anew for each round**, so what was deleted is in none. See [`rules::Why`] for what is left out.
//! - **Everything goes by words.** A fact, a near copy or a permission in quite other words is not noticed, which is why the user
//!   should look through the list.

mod collect;
mod example;
pub mod guard;
pub mod measure;
pub mod near;
mod programs;
mod rounds;
pub mod rules;
mod state;

pub use collect::{split, Collected, LeftOut, Sources, Split};
pub use example::{short, Asked, Example, For, Given, Origin, Turn, Who, SHORT};
pub use programs::{LocalModel, Loaded, Program, ProgramModel, ProgramTrainer, Running, Tests, Trainer, Work};
pub use rounds::{About, Round, Stage};
pub use state::Terms;

use crate::state::{Files, State};
use misan_harness::plugin::{Plugin, Registry};
use misan_harness::settings::native;
use misan_plugin_outcomes::log::Log;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// What the user chose.
pub struct Options {
    /// The original model, as the trainer knows it. Every round starts from it.
    pub base: String,
    pub trainer: Arc<dyn Trainer>,
    pub local: Arc<dyn LocalModel>,
    pub tests: Arc<dyn Tests>,
    /// Where the verdicts of a guard that judges along are noted.
    pub log: Log,
    /// The share of the examples that is set aside as tests, such as 0.2.
    pub set_aside: f64,
}

pub(crate) struct Inner {
    pub files: Files,
    pub options: Options,
}

/// The examples, the rounds and the adapters of a user. Copies share it. Its folder must not lie in a project.
///
/// As a plugin it adds no tool, and only keeps agents from changing the folder without asking.
#[derive(Clone)]
pub struct Training(pub(crate) Arc<Inner>);

pub(crate) fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

impl Training {
    /// Opens the folder, or makes it. If a program crashed while the local model was stopped, the model is started again, and the
    /// text says what happened. It also says so if that did not work, and then the next start tries again.
    pub async fn open(folder: &Path, options: Options) -> Result<(Training, Option<String>), String> {
        let training = Training(Arc::new(Inner { files: Files::open(folder)?, options }));
        training.state()?;
        let news = training.after_a_crash().await?;
        Ok((training, news))
    }

    pub(crate) fn state(&self) -> Result<State, String> {
        self.0.files.read()
    }

    /// Everything that could be trained on now, and what is left out with the reason. Texts of conversations that were deleted are
    /// also removed from what is kept of earlier rounds.
    pub fn collect(&self, from: &Sources) -> Result<Collected, String> {
        // Else the texts of a round that crashed would be passed over as those of one that is running.
        self.end_crashed_if_free()?;
        self.forget_deleted(from.store)?;
        let failed = |e: io::Error| format!("Can't collect the examples: {e}");
        let (found, with_facts) = collect::collect(from, &self.state()?).map_err(failed)?;
        // They stay out also once the fact is deleted, since that would bring it back.
        self.0.files.change(|s| s.had_fact.extend(with_facts))?;
        Ok(found)
    }

    /// Leaves this example, and every other one with the same text, out of all later rounds.
    pub fn take_out(&self, e: &Example) -> Result<(), String> {
        self.0.files.change(|s| drop(s.taken_out.insert(e.id.clone(), e.content())))
    }

    /// Lets an example that was taken out, or that held a fact once, be looked at again. The rules still hold for it.
    pub fn put_back(&self, id: &str) -> Result<bool, String> {
        self.0.files.change(|s| s.taken_out.remove(id).is_some() | s.had_fact.remove(id).is_some())
    }

    /// Notes what the user found in the terms of a service. Until then, and if they don't allow it, nothing that its models wrote is
    /// trained on.
    pub fn note_terms(&self, service: &str, may_train: bool, note: &str) -> Result<(), String> {
        if note.trim().is_empty() {
            return Err("Say what was read, and where.".into());
        }
        let terms = Terms { may_train, note: note.into(), at: now() };
        self.0.files.change(|s| drop(s.terms.insert(service.into(), terms)))
    }

    pub fn terms(&self, service: &str) -> Result<Option<Terms>, String> {
        Ok(self.state()?.terms.remove(service))
    }
}

impl Plugin for Training {
    fn name(&self) -> &str {
        "training"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        let folder = &self.0.files.folder;
        if folder.starts_with(native(to.settings().project())) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "The folder for the training must not lie in the project."));
        }
        to.guard(folder);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::future::BoxFuture;
    use measure::{Answer, Tested};

    /// Does nothing.
    struct Idle;

    impl Trainer for Idle {
        fn name(&self) -> String {
            "idle".into()
        }
        fn train<'a>(&'a self, _: &'a Work) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
    }

    impl LocalModel for Idle {
        fn stop(&self) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
        fn start<'a>(&'a self, _: &'a [Loaded]) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }
    }

    impl Tests for Idle {
        fn names(&self, _: For) -> Vec<String> {
            vec![]
        }
        fn ask<'a>(&'a self, _: Running<'a>, _: &'a [Example]) -> BoxFuture<'a, Result<Vec<Answer>, String>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn judge(&self, _: For, _: &[Answer], _: &[Answer]) -> Vec<Tested> {
            vec![]
        }
    }

    pub async fn idle(folder: &Path) -> Training {
        let log = Log::open(&folder.join("outcomes")).unwrap();
        let idle = Arc::new(Idle);
        let options = Options { base: "b".into(), trainer: idle.clone(), local: idle.clone(), tests: idle, log, set_aside: 0.2 };
        Training::open(&folder.join("training"), options).await.unwrap().0
    }
}
