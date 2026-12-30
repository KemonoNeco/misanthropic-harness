//! What the tests of terminals share: a session with a model and a user that follow a script, and programs that it has to end.
#![allow(dead_code)] // No test program needs all of it.

use futures::future::BoxFuture;
use misan_harness::agent::{Agent, Listener};
use misan_harness::guard::{Answer, Approver, Question, Secret, SecretAsk};
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request, ToolResult};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_plugin_terminal::Terminals;
use misan_testkit::{calls, says};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Gives these replies, and notes all that it is sent.
#[derive(Default)]
pub struct Scripted {
    pub replies: Mutex<VecDeque<Reply>>,
    pub results: Mutex<Vec<ToolResult>>,
    pub seen: Mutex<String>,
    pub tools: Mutex<Vec<String>>,
}

impl Model for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        *self.tools.lock().unwrap() = r.tools.iter().map(|t| t.name.clone()).collect();
        *self.seen.lock().unwrap() += &format!("{}\n{:?}\n", r.system, r.messages);
        if let Some(Message::Results(all)) = r.messages.iter().rev().find(|m| matches!(m, Message::Results(_))) {
            *self.results.lock().unwrap() = all.clone();
        }
        let reply = self.replies.lock().unwrap().pop_front().unwrap_or_else(|| says("done"));
        heard(&reply.text);
        Box::pin(async move { Ok(reply) })
    }
}

pub struct User {
    pub answer: Answer,
    /// How long the user thinks, in milliseconds.
    pub thinks: AtomicU64,
    pub asked: Mutex<Vec<Question>>,
    pub secret: Option<String>,
    pub secrets: Mutex<Vec<SecretAsk>>,
}

impl Approver for User {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.asked.lock().unwrap().push(q.clone());
        Box::pin(async {
            tokio::time::sleep(Duration::from_millis(self.thinks.load(Ordering::Relaxed))).await;
            self.answer.clone()
        })
    }
    fn secret<'a>(&'a self, ask: &'a SecretAsk) -> BoxFuture<'a, Option<Secret>> {
        let mut asks = self.secrets.lock().unwrap();
        asks.push(ask.clone());
        // Several are parted by `|`, and typed one after the other.
        let nth = self.secret.as_ref().map(|s| s.split('|').cycle().nth(asks.len() - 1).unwrap().to_string());
        Box::pin(async move { nth.map(Secret::new) })
    }
}

pub struct Session {
    pub agent: Agent,
    pub model: Arc<Scripted>,
    pub user: Arc<User>,
    pub events: Arc<Mutex<String>>,
}

pub struct World {
    pub dir: tempfile::TempDir,
}

pub type Change<'a> = &'a dyn Fn(Config) -> Config;

impl World {
    pub fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("project")).unwrap();
        World { dir }
    }
    pub fn project(&self) -> PathBuf {
        self.dir.path().join("project")
    }
    pub fn file(&self, name: &str, text: &str) {
        std::fs::write(self.project().join(name), text).unwrap();
    }
    pub async fn session(&self, answer: Answer, secret: Option<&str>, change: Change<'_>) -> Session {
        let model = Arc::new(Scripted::default());
        let user = Arc::new(User { answer, thinks: AtomicU64::new(0), asked: Mutex::default(), secret: secret.map(Into::into), secrets: Mutex::default() });
        let mut config = Config::new(model.clone(), Settings::new(&self.project()).unwrap(), user.clone());
        config.skills.clear();
        config.plugins.push(Arc::new(Terminals));
        let events = Arc::new(Mutex::new(String::new()));
        let heard = events.clone();
        config.options.events = Some(Listener::new(move |e| *heard.lock().unwrap() += &format!("{e:?}\n")));
        let agent = session::start(change(config)).await.unwrap();
        Session { agent, model, user, events }
    }
    /// The user says yes to all, and one terminal is open.
    pub async fn open(&self, change: Change<'_>) -> (Session, u64) {
        let mut s = self.session(Answer::Yes, None, change).await;
        let id = s.open().await;
        (s, id)
    }
}

impl Session {
    pub async fn call(&mut self, tool: &str, input: Value) -> ToolResult {
        self.model.replies.lock().unwrap().push_back(calls(&[(tool, input)]));
        self.agent.say("Go on.", &mut |_| {}).await.unwrap();
        self.model.results.lock().unwrap().last().unwrap().clone()
    }
    pub async fn open(&mut self) -> u64 {
        let names = "TerminalOpen,TerminalSend,TerminalRead,TerminalPassword,TerminalList,TerminalClose";
        self.call("ToolSearch", json!({"query": format!("select:{names}")})).await;
        let r = self.call("TerminalOpen", json!({})).await;
        assert!(!r.error, "{}", r.text);
        r.text.split_whitespace().nth(1).unwrap().parse().unwrap()
    }
    pub async fn send(&mut self, id: u64, command: &str) -> ToolResult {
        self.call("TerminalSend", json!({"terminal": id, "command": command, "wait_ms": 20_000})).await
    }
    pub fn asked(&self) -> usize {
        self.user.asked.lock().unwrap().len()
    }
}

pub fn same(c: Config) -> Config {
    c
}

/// Programs that a test starts in a terminal. They can be told from those of other tests and of other runs, end by themselves after a
/// few minutes, and are ended with this, so that a test that fails leaves nothing behind either.
pub struct Sleeps(pub String);

impl Sleeps {
    /// `seconds` has to be another one in each test.
    pub fn new(seconds: u32) -> Sleeps {
        Sleeps::of(seconds, std::process::id())
    }
    pub fn of(seconds: u32, run: u32) -> Sleeps {
        Sleeps(format!("sleep {seconds}.{run:010}"))
    }
    /// Starts them in every way that cuts them loose.
    pub fn loose(&self) -> String {
        let s = &self.0;
        format!("nohup {s}1 >/dev/null 2>&1 & setsid {s}2 & ({s}3 &); (trap '' HUP TERM; exec setsid -f {s}4); env -i {s}5 & {s}6")
    }
    /// Those that run, without the dead.
    pub fn all(&self) -> Vec<(String, String)> {
        let all = std::fs::read_dir("/proc").unwrap().flatten();
        let all = all.filter_map(|e| Some((e.file_name().into_string().ok()?, std::fs::read(e.path().join("cmdline")).ok()?)));
        all.map(|(id, c)| (id, String::from_utf8_lossy(&c).replace('\0', " "))).filter(|(_, c)| c.starts_with(&self.0)).collect()
    }
    pub fn count(&self) -> usize {
        self.all().len()
    }
    pub fn none_left(&self) {
        let until = Instant::now() + Duration::from_secs(20);
        while self.count() > 0 {
            assert!(Instant::now() < until, "these are left: {:?}", self.all());
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Sleeps {
    fn drop(&mut self) {
        kill(self.all().into_iter().map(|(id, _)| id));
    }
}

pub fn kill(ids: impl IntoIterator<Item = String>) {
    let _ = std::process::Command::new("kill").arg("-9").args(ids).stderr(std::process::Stdio::null()).status();
}

impl Session {
    pub async fn key(&mut self, id: u64, key: &str) -> ToolResult {
        self.call("TerminalSend", json!({"terminal": id, "key": key, "wait_ms": 5000})).await
    }
    pub async fn quick(&mut self, id: u64, command: &str, ms: u64) -> ToolResult {
        self.call("TerminalSend", json!({"terminal": id, "command": command, "wait_ms": ms})).await
    }
    pub async fn password(&mut self, id: u64) -> ToolResult {
        self.call("TerminalPassword", json!({"terminal": id, "what": "a test"})).await
    }
    pub fn last_question(&self) -> String {
        self.user.asked.lock().unwrap().last().map(|q| q.to_string()).unwrap_or_default()
    }
    /// All that the model and the events got to see.
    pub fn records(&self) -> String {
        self.model.seen.lock().unwrap().clone() + &self.events.lock().unwrap()
    }
}
