//! Real sessions with a model that follows a script, saved in a store and watched by the plugin.
#![allow(dead_code)]

use futures::future::BoxFuture;
use misan_database::testing;
use misan_harness::agent::{Agent, Ended};
use misan_harness::guard::{Answer, Approver, Case, Choice, Question, Reviewer, Verdict};
use misan_harness::model::{ErrorKind, Heard, Model, ModelError, Reply, Request, Stop, ToolCall, Usage};
use misan_harness::record::Recorder;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::steer::When;
use misan_harness::store::Store;
use misan_plugin_outcomes::log::{Log, Session};
use misan_plugin_outcomes::{Options, Outcomes};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Gives prepared replies, and then "done".
pub struct Script {
    pub name: String,
    pub replies: Mutex<VecDeque<Reply>>,
    /// What it was asked.
    pub asked: Mutex<Vec<String>>,
    /// Its service is gone.
    pub broken: AtomicBool,
    /// How long each reply takes.
    pub takes: Mutex<Duration>,
}

impl Script {
    pub fn new(name: &str) -> Arc<Script> {
        Arc::new(Script {
            name: name.into(),
            replies: Mutex::default(),
            asked: Mutex::default(),
            broken: AtomicBool::new(false),
            takes: Mutex::default(),
        })
    }
    pub fn will(&self, replies: impl IntoIterator<Item = Reply>) {
        self.replies.lock().unwrap().extend(replies);
    }
}

impl Model for Script {
    fn name(&self) -> &str {
        &self.name
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.asked.lock().unwrap().push(format!("{:?}", r.messages));
        if self.broken.load(Ordering::SeqCst) {
            return Box::pin(async { Err(ModelError::new(ErrorKind::Rejected, "the service is gone")) });
        }
        let takes = *self.takes.lock().unwrap();
        let reply = self.replies.lock().unwrap().pop_front().unwrap_or_else(|| says("done"));
        heard(&reply.text);
        Box::pin(async move {
            if !takes.is_zero() {
                tokio::time::sleep(takes).await;
            }
            Ok(reply)
        })
    }
}

pub fn says(text: &str) -> Reply {
    Reply { text: text.into(), usage: Usage { input: 100, cached: Some(50), output: 10 }, ..Reply::default() }
}

pub fn call(tool: &str, input: Value) -> Reply {
    let calls = vec![ToolCall { id: "c".into(), name: tool.into(), input }];
    Reply { calls, stop: Stop::Tools, usage: Usage { input: 100, cached: Some(50), output: 10 }, ..Reply::default() }
}

pub fn write(file: &str, text: &str) -> Reply {
    call("Write", json!({"file_path": file, "content": text}))
}

/// Gives these answers, and then says no.
#[derive(Default)]
pub struct User(pub Mutex<VecDeque<Answer>>);

impl Approver for User {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        let answer = self.0.lock().unwrap().pop_front().unwrap_or(Answer::No);
        Box::pin(async move { answer })
    }
    fn choose<'a>(&'a self, _: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async { None })
    }
}

/// What a scripted reviewer does with a case.
#[derive(Clone)]
pub enum Does {
    Allow,
    Block,
    Ask,
    Fail,
    Panic,
    Hang,
    /// Holds on to its thread, as a badly written one could.
    HangHard,
}

pub struct Judge {
    pub name: String,
    pub does: Does,
    pub seen: Mutex<Vec<String>>,
}

impl Judge {
    pub fn new(name: &str, does: Does) -> Arc<Judge> {
        Arc::new(Judge { name: name.into(), does, seen: Mutex::default() })
    }
}

impl Reviewer for Judge {
    fn review<'a>(&'a self, case: &'a Case) -> BoxFuture<'a, Option<Verdict>> {
        Box::pin(async move {
            self.seen.lock().unwrap().push(case.input.to_string());
            match self.does {
                Does::Allow => Some(Verdict::Allow),
                Does::Block => Some(Verdict::Block("it looks odd".into())),
                Does::Ask => Some(Verdict::Ask("is it wanted?".into())),
                Does::Fail => Some(Verdict::Failed("no connection".into())),
                Does::Panic => panic!("a bug in the reviewer"),
                Does::Hang => std::future::pending().await,
                Does::HangHard => {
                    std::thread::sleep(Duration::from_secs(60));
                    None
                }
            }
        })
    }
    fn model(&self) -> String {
        self.name.clone()
    }
}

/// The folders of one test.
pub struct Rig {
    pub dir: tempfile::TempDir,
    pub store: Store,
}

pub struct Running {
    pub agent: Agent,
    pub model: Arc<Script>,
    pub outcomes: Arc<Outcomes>,
    pub id: String,
}

impl Rig {
    pub fn new() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("project")).unwrap();
        let store = misan_testkit::store(&dir.path().join("store"));
        Rig { dir, store }
    }
    pub fn project(&self) -> PathBuf {
        self.dir.path().join("project")
    }
    pub fn folder(&self) -> PathBuf {
        self.dir.path().join("outcomes")
    }
    pub fn log(&self) -> Log {
        Log::open(&self.folder()).unwrap()
    }

    pub async fn start(&self) -> Running {
        self.start_with("m-1", self.options(), |c, _| c).await
    }
    pub fn options(&self) -> Options {
        Options::default().store(&self.store)
    }

    pub async fn start_with(&self, model: &str, options: Options, change: impl FnOnce(Config, &Outcomes) -> Config) -> Running {
        let model = Script::new(model);
        let outcomes = Arc::new(Outcomes::new(&self.folder(), options).unwrap());
        let settings = Settings::new(&self.project()).unwrap().allow("Bash(./pytest *)").unwrap();
        let mut c = Config::new(outcomes.counts(model.clone()), settings, Arc::new(User::default()));
        c.skills.clear();
        c.store = Some(self.store.clone());
        c.plugins.push(outcomes.clone());
        let agent = session::start(change(c, &outcomes)).await.unwrap();
        let id = agent.address().session().to_string();
        Running { agent, model, outcomes, id }
    }

    /// Changes the tables behind the back of the store.
    pub fn beside(&self, sql: &str) {
        testing::beside(&testing::place(&self.dir.path().join("store")), sql);
    }

    pub fn recorder(&self) -> Recorder {
        Recorder::to(&self.dir.path().join("record")).unwrap()
    }

    /// A command that looks like tests and ends as told by its argument.
    pub fn fake_tests(&self) {
        let path = self.project().join("pytest");
        std::fs::write(&path, "#!/bin/sh\necho ran\nexit $1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

impl Running {
    /// One turn: the user says this, and the model gives these replies.
    pub async fn say(&mut self, text: &str, replies: impl IntoIterator<Item = Reply>) -> Ended {
        self.model.replies.lock().unwrap().clear();
        self.model.will(replies);
        let ended = self.agent.say(text, &mut |_| {}).await.unwrap();
        self.outcomes.ended(&ended);
        ended
    }

    /// One turn in which the model's service is gone.
    pub async fn fail(&mut self, text: &str) {
        self.model.broken.store(true, Ordering::SeqCst);
        assert!(self.agent.say(text, &mut |_| {}).await.is_err());
        self.model.broken.store(false, Ordering::SeqCst);
    }

    /// One turn in which the user says something more as soon as the agent says anything.
    pub async fn say_and_add(&mut self, text: &str, more: &str, replies: impl IntoIterator<Item = Reply>) -> Ended {
        self.model.will(replies);
        let (steer, mut said) = (self.agent.steer(), false);
        let mut heard = |_: &str| {
            if !std::mem::replace(&mut said, true) {
                steer.say(When::Now, more);
            }
        };
        let ended = self.agent.say(text, &mut heard).await.unwrap();
        self.outcomes.ended(&ended);
        ended
    }

    /// What was kept so far.
    pub fn kept(&self) -> Session {
        assert!(self.outcomes.settle(Duration::from_secs(20)), "the plugin did not finish");
        self.outcomes.log().session(&self.id).unwrap()
    }
}

/// Everything in a folder as one text.
pub fn all_text(folder: &Path) -> String {
    let mut text = String::new();
    let mut left = vec![folder.to_path_buf()];
    while let Some(dir) = left.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                left.push(path);
            } else {
                text += &String::from_utf8_lossy(&std::fs::read(path).unwrap());
            }
        }
    }
    text
}
