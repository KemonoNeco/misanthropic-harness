#![allow(dead_code)]
//! An agent with a folder, a store and a memory, whose model and user follow a script.

use futures::future::BoxFuture;
use misan_harness::agent::{Event, Listener};
use misan_harness::guard::{Answer, Approver, Choice, Question};
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request, ToolResult, Usage};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::{Store, Which};
use misan_plugin_growth::learned::{Change, Learned};
use misan_plugin_growth::{Growth, Reviews};
pub use misan_testkit::{calls, says};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
pub struct Scripted {
    pub replies: Mutex<VecDeque<Reply>>,
    /// The prompt, the tools with their texts, and the messages of each request.
    pub sent: Mutex<Vec<(String, Vec<(String, String)>, Vec<Message>)>>,
}

impl Model for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let tools = r.tools.iter().map(|t| (t.name.clone(), t.description.clone())).collect();
        self.sent.lock().unwrap().push((r.system.into(), tools, r.messages.to_vec()));
        let mut next = self.replies.lock().unwrap().pop_front().unwrap_or_else(|| says("done"));
        next.usage = Usage { input: 1_000, cached: Some(0), output: 100 };
        Box::pin(async move { Ok(next) })
    }
}

#[derive(Default)]
pub struct User {
    pub answers: Mutex<VecDeque<Answer>>,
    pub asked: Mutex<Vec<Question>>,
}

impl Approver for User {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.asked.lock().unwrap().push(q.clone());
        let a = self.answers.lock().unwrap().pop_front().unwrap_or(Answer::No);
        Box::pin(async move { a })
    }
    fn choose<'a>(&'a self, _: &'a [Choice]) -> BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async { None })
    }
}

pub struct World {
    pub dir: tempfile::TempDir,
    pub user: Arc<User>,
    pub events: Arc<Mutex<Vec<(String, Value)>>>,
    /// Those that are no news.
    pub noted: Arc<Mutex<Vec<(String, Value)>>>,
    pub growth: Growth,
    pub model: Mutex<Arc<Scripted>>,
}

/// What came of a conversation.
pub struct Talked {
    pub results: Vec<ToolResult>,
    pub notes: Vec<String>,
    pub system: String,
    pub tools: Vec<(String, String)>,
}

impl World {
    pub fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        for d in ["project", "agents/ada"] {
            std::fs::create_dir_all(dir.path().join(d)).unwrap();
        }
        let growth = Growth::default();
        World { dir, user: Arc::default(), events: Arc::default(), noted: Arc::default(), growth, model: Mutex::default() }
    }
    pub fn ada(&self) -> PathBuf {
        self.dir.path().join("agents/ada")
    }
    pub fn agents(&self) -> PathBuf {
        self.dir.path().join("agents")
    }
    pub fn learned(&self) -> Learned {
        Learned::new(&self.ada(), 0)
    }
    pub fn put(&self, file: &str, text: &str) {
        let path = self.ada().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    pub fn text(&self, file: &str) -> Option<String> {
        std::fs::read_to_string(self.ada().join(file)).ok()
    }
    pub fn journal(&self) -> Vec<Change> {
        self.learned().journal()
    }
    pub fn store(&self) -> Store {
        Store::open(&self.dir.path().join("sessions")).unwrap()
    }
    pub fn ids(&self) -> Vec<String> {
        self.store().list(&Which::default()).unwrap().into_iter().map(|s| s.id).collect()
    }
    pub fn events(&self) -> Vec<String> {
        std::mem::take(&mut *self.events.lock().unwrap()).into_iter().map(|(t, _)| t).collect()
    }
    /// Without the plugin.
    pub fn bare(&self, replies: Vec<Reply>) -> Config {
        let model = Arc::new(Scripted { replies: Mutex::new(replies.into()), ..Scripted::default() });
        *self.model.lock().unwrap() = model.clone();
        let mut c = Config::new(model, Settings::new(&self.dir.path().join("project")).unwrap(), self.user.clone());
        c.skills.clear();
        (c.agents, c.agent) = (Some(self.agents()), Some("ada".into()));
        (c.store, c.memory, c.shapes_self) = (Some(self.store()), Some(self.dir.path().join("memory")), true);
        let (events, noted) = (self.events.clone(), self.noted.clone());
        c.options.events = Some(Listener::new(move |e| match e {
            Event::Plugin { text, data, .. } => events.lock().unwrap().push((text.clone(), data.clone())),
            Event::Noted { text, data, .. } => noted.lock().unwrap().push((text.clone(), data.clone())),
            _ => {}
        }));
        c
    }
    pub fn config(&self, replies: Vec<Reply>) -> Config {
        let mut c = self.bare(replies);
        c.plugins.push(Arc::new(self.growth.clone()));
        c
    }
    /// A conversation: each message of the user with the calls that the agent then makes.
    pub async fn talk(&self, turns: &[(&str, Vec<Value>)]) -> Talked {
        self.talk_with(turns, |_| {}).await
    }
    pub async fn talk_with(&self, turns: &[(&str, Vec<Value>)], change: impl FnOnce(&mut Config)) -> Talked {
        let of = |(said, list): &(&str, Vec<Value>)| {
            let call = |v: &Value| calls(&[(v["tool"].as_str().unwrap(), v["input"].clone())]);
            list.iter().map(call).chain([says(&format!("Answer to {said}"))]).collect::<Vec<_>>()
        };
        let mut c = self.config(turns.iter().flat_map(of).collect());
        change(&mut c);
        let mut agent = session::start(c).await.unwrap();
        for (said, _) in turns {
            agent.say(said, &mut |_| {}).await.unwrap();
        }
        let (mut results, mut notes) = (vec![], vec![]);
        for m in agent.messages() {
            match m {
                Message::Results(r) => results.extend(r.clone()),
                Message::Note(t) => notes.push(t.clone()),
                _ => {}
            }
        }
        let model = self.model.lock().unwrap().clone();
        let (system, tools, _) = model.sent.lock().unwrap().last().unwrap().clone();
        Talked { results, notes, system, tools }
    }
    pub fn reviews(&self) -> Reviews {
        Reviews { passed: true, rest: Duration::ZERO, ..Reviews::default() }
    }
}

pub fn call(tool: &str, input: Value) -> Value {
    json!({"tool": tool, "input": input})
}

/// A call of SelfChange.
pub fn change(what: &str, rest: Value) -> Value {
    let mut input = json!({"what": what, "reason": "You asked for it."});
    input.as_object_mut().unwrap().extend(rest.as_object().unwrap().clone());
    call("SelfChange", input)
}

pub fn skill(name: &str, about: &str, rest: Value) -> Value {
    let mut input = json!({"name": name, "description": about, "steps": format!("Do {about} step by step."), "reason": "You showed me."});
    input.as_object_mut().unwrap().extend(rest.as_object().unwrap().clone());
    call("SkillSave", input)
}

/// Mail from a service, as a connector brings it.
struct Mail(misan_harness::tools::Spec, &'static str);

impl misan_harness::tools::Tool for Mail {
    fn spec(&self) -> &misan_harness::tools::Spec {
        &self.0
    }
    fn plan(&self, _: &serde_json::Value, _: &std::path::Path) -> Result<misan_harness::tools::Plan, String> {
        Ok(misan_harness::tools::Access::Outside.into())
    }
    fn run(&self, _: misan_harness::guard::Job) -> BoxFuture<'static, misan_harness::tools::Output> {
        let text = self.1;
        Box::pin(async move { misan_harness::tools::Output::ok(text) })
    }
}

#[allow(dead_code)]
pub struct WithMail(pub &'static str);

impl misan_harness::plugin::Plugin for WithMail {
    fn name(&self) -> &str {
        "with-mail"
    }
    fn register(&self, to: &mut misan_harness::plugin::Registry) -> std::io::Result<()> {
        to.tool(Mail(misan_harness::tools::Spec::new("ReadMail", "Reads the mail.", json!({"type": "object", "properties": {}})), self.0));
        Ok(())
    }
}
