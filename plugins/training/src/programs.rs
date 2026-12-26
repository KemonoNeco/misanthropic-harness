//! What is done by programs that this crate knows nothing about: the training, and stopping and starting the local model.

use crate::collect::Collected;
use crate::example::{Example, For};
use crate::measure::{Answer, Tested};
use futures::future::BoxFuture;
use misan_harness::env::Env;
use misan_harness::tools::shell::kill;
use process_wrap::tokio::*;
use std::fs::File;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

/// What a trainer has to do.
#[derive(Clone, Debug)]
pub struct Work {
    /// The original model, never one that was tuned before.
    pub base: String,
    /// A file with one JSON object in each line: `id`, `messages` with `role` and `content`, of which the first can be from `system`
    /// and the last is the answer to learn, and `rejected`, the answer that the user corrected, if there is one.
    pub examples: PathBuf,
    /// An empty folder, for the adapter and nothing else.
    pub output: PathBuf,
    /// Where it can write what it does.
    pub log: PathBuf,
}

pub trait Trainer: Send + Sync {
    /// Shown with the adapter.
    fn name(&self) -> String;

    /// Trains, and returns once the adapter is there. If this is dropped, the training has to end.
    fn train<'a>(&'a self, work: &'a Work) -> BoxFuture<'a, Result<(), String>>;
}

/// An adapter that the local model should run with.
#[derive(Clone, Debug, PartialEq)]
pub struct Loaded {
    pub id: String,
    pub purpose: For,
    pub adapter: PathBuf,
    /// It is only asked by [`Training::beside`](crate::Training::beside), and has no effect.
    pub beside: bool,
}

/// The model on this computer.
pub trait LocalModel: Send + Sync {
    /// Frees the memory of the card. It is no error if nothing runs.
    fn stop(&self) -> BoxFuture<'_, Result<(), String>>;

    /// Starts the original model with these adapters, and returns once it answers.
    fn start<'a>(&'a self, with: &'a [Loaded]) -> BoxFuture<'a, Result<(), String>>;
}

/// Which model is running while the tests ask it.
#[derive(Clone, Copy, Debug)]
pub enum Running<'a> {
    Original,
    Tuned(&'a Loaded),
}

/// The tests of a tuned model. They ask the local model, which runs without the adapter first and then with it.
pub trait Tests: Send + Sync {
    /// The names of all tests. A model for which one of them has no result can't be switched on.
    fn names(&self, purpose: For) -> Vec<String>;

    /// Answers the cases that were set aside, and those of fixed tests.
    fn ask<'a>(&'a self, model: Running<'a>, cases: &'a [Example]) -> BoxFuture<'a, Result<Vec<Answer>, String>>;

    /// Asks the model that runs now, which is the original one, with this text before the question if there is any. The answers are
    /// trained on. Only needed with [`Sources::asked`](crate::Sources::asked).
    fn answer<'a>(&'a self, _system: Option<&'a str>, _question: &'a str) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async { Err("nobody can ask the local model for examples".into()) })
    }

    /// Says from both which tests were passed. See [`crate::measure`].
    fn judge(&self, purpose: For, original: &[Answer], tuned: &[Answer]) -> Vec<Tested>;
}

/// A program with its arguments. Take it only from the user.
#[derive(Clone, Debug)]
pub struct Program {
    pub path: PathBuf,
    pub args: Vec<String>,
}

/// Trains with a program of the user. It gets `--base`, `--examples` and `--output` after its own arguments, and has done its
/// work if it ends with 0.
///
/// It gets no keys from the variables of this program. Its standard input stays open as long as it should work. On Unix,
/// nothing else tells it that this program was killed, so it should end when that closes.
#[derive(Clone, Debug)]
pub struct ProgramTrainer {
    pub program: Program,
    /// The longest that it may take.
    pub limit: Duration,
}

/// Kills it with everything that it started when this is dropped, and waits until it is gone, since only then the memory of the
/// card is free for the local model.
struct Child(Box<dyn ChildWrapper>);

impl Drop for Child {
    fn drop(&mut self) {
        kill(self.0.as_mut());
        let since = Instant::now();
        while matches!(self.0.inner_mut().try_wait(), Ok(None)) && since.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Trainer for ProgramTrainer {
    fn name(&self) -> String {
        self.program.path.display().to_string()
    }

    fn train<'a>(&'a self, work: &'a Work) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let cant = |e: std::io::Error| format!("The trainer could not start: {e}.");
            let log = File::create(&work.log).map_err(cant)?;
            let errors = log.try_clone().map_err(cant)?;
            let mut wrap = CommandWrap::with_new(&self.program.path, |c| {
                c.args(&self.program.args).arg("--base").arg(&work.base);
                c.arg("--examples").arg(&work.examples).arg("--output").arg(&work.output);
                for name in Env::default().left_out(&[]) {
                    c.env_remove(name);
                }
                c.stdin(Stdio::piped()).stdout(log).stderr(errors);
            });
            wrap.wrap(KillOnDrop);
            #[cfg(windows)]
            wrap.wrap(CreationFlags(0x0800_0000)).wrap(JobObject); // no console window
            #[cfg(unix)]
            wrap.wrap(ProcessGroup::leader());
            let mut child = wrap.spawn().map(Child).map_err(cant)?;
            let _open = child.0.stdin().take();
            match tokio::time::timeout(self.limit, child.0.inner_mut().wait()).await {
                Ok(Ok(s)) if s.success() => Ok(()),
                Ok(Ok(s)) => Err(format!("The trainer failed ({s}). What it wrote is in {}.", work.log.display())),
                Ok(Err(e)) => Err(format!("The trainer was lost track of: {e}.")),
                Err(_) => Err(format!("The trainer took longer than {} minutes.", self.limit.as_secs().div_ceil(60))),
            }
        })
    }
}

/// Stops and starts the local model with programs of the user. Each has to end by itself: the one that starts the model once the
/// model answers, and leaves the model running.
#[derive(Clone, Debug)]
pub struct ProgramModel {
    pub stop: Program,
    pub start: Program,
    /// Added to the arguments of `start` for each adapter. `{adapter}` stands for its folder, `{for}` for what it is for (`talk` or
    /// `guard`), and `{id}` for its id.
    pub for_each_adapter: Vec<String>,
    /// The longest that each may take.
    pub limit: Duration,
}

impl ProgramModel {
    async fn run(&self, what: &str, program: &Program, more: Vec<String>) -> Result<(), String> {
        let mut c = tokio::process::Command::new(&program.path);
        // The model goes on after this program, so it is in no group that is killed, and must not hold a pipe open.
        c.args(&program.args).args(more).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(windows)]
        c.creation_flags(0x0800_0000); // no console window
        let name = program.path.display();
        let mut child = c.spawn().map_err(|e| format!("Can't {what} the local model with {name}: {e}."))?;
        match tokio::time::timeout(self.limit, child.wait()).await {
            Ok(Ok(s)) if s.success() => Ok(()),
            Ok(Ok(s)) => Err(format!("Can't {what} the local model: {name} failed ({s}).")),
            Ok(Err(e)) => Err(format!("Can't {what} the local model: {name} was lost track of ({e}).")),
            Err(_) => {
                let _ = child.kill().await;
                Err(format!("Can't {what} the local model: {name} took longer than {} seconds.", self.limit.as_secs()))
            }
        }
    }
}

impl LocalModel for ProgramModel {
    fn stop(&self) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(self.run("stop", &self.stop, vec![]))
    }

    fn start<'a>(&'a self, with: &'a [Loaded]) -> BoxFuture<'a, Result<(), String>> {
        let fill = |l: &Loaded, arg: &String| {
            arg.replace("{for}", l.purpose.name()).replace("{id}", &l.id).replace("{adapter}", &l.adapter.display().to_string())
        };
        let more = with.iter().flat_map(|l| self.for_each_adapter.iter().map(move |a| fill(l, a))).collect();
        Box::pin(self.run("start", &self.start, more))
    }
}

impl Collected {
    /// For the user to look through: one line for each example, with where it came from.
    pub fn list(&self) -> String {
        let one = |e: &Example| {
            let question = e.turns.last().map_or("", |t| t.text.as_str()).split_whitespace().take(12).collect::<Vec<_>>().join(" ");
            format!("{} {}: {question}\n", e.id, e.origin)
        };
        let out: String = self.left_out.iter().map(|l| format!("{} {}: left out, since {}\n", l.id, l.origin, l.why)).collect();
        self.examples.iter().map(one).collect::<String>() + &out
    }
}
