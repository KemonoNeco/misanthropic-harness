//! Real sessions that work on a task, one after another in the same project, each with its own tools.
#![allow(dead_code)]

use futures::future::BoxFuture;
use misan_harness::guard::Answer;
use misan_harness::model::{Heard, Model, ModelError, Reply, Request};
use misan_harness::record::Recorder;
use misan_plugin_goals::*;
use misan_testkit::{calls, Kit, Run};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// A model that is only asked how much it can hold and where it runs.
pub struct About {
    pub window: Option<u64>,
    pub local: bool,
}

impl Model for About {
    fn name(&self) -> &str {
        "about"
    }
    fn window(&self) -> Option<u64> {
        self.window
    }
    fn is_local(&self) -> bool {
        self.local
    }
    fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        unreachable!("nobody asks it")
    }
}

pub fn local() -> Arc<dyn Model> {
    Arc::new(About { window: Some(32_000), local: true })
}

pub fn cloud() -> Arc<dyn Model> {
    Arc::new(About { window: Some(200_000), local: false })
}

pub struct Sessions {
    pub kit: Kit,
    now: Arc<Mutex<Option<Tools>>>,
    record: tempfile::TempDir,
}

impl Sessions {
    pub fn new() -> Sessions {
        let now: Arc<Mutex<Option<Tools>>> = Arc::default();
        let next = now.clone();
        let record = tempfile::tempdir().unwrap();
        let place = record.path().to_path_buf();
        let kit = Kit::with(move || Arc::new(next.lock().unwrap().clone().unwrap()), move |mut c| {
            c.record = Recorder::to(&place).unwrap();
            c
        });
        Sessions { kit, now, record }
    }

    pub fn project(&self) -> PathBuf {
        self.kit.project().canonicalize().unwrap()
    }

    /// The lines that these sessions left in the record.
    pub fn recorded(&self) -> Vec<String> {
        let files = std::fs::read_dir(self.record.path()).unwrap().map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap());
        files.flat_map(|t| t.lines().map(String::from).collect::<Vec<_>>()).collect()
    }

    /// One session with these tools, in which the model makes these calls, each in a reply of its own. The user says yes to all.
    pub async fn run(&self, tools: &Tools, all: &[(&str, Value)]) -> Run {
        *self.now.lock().unwrap() = Some(tools.clone());
        let replies: Vec<Reply> = all.iter().map(|c| calls(std::slice::from_ref(c))).collect();
        self.kit.run(replies, vec![Answer::Yes; all.len()]).await
    }

    /// The same for one call, with what came back and whether it is an error.
    pub async fn call(&self, tools: &Tools, tool: &str, input: Value) -> (String, bool) {
        let mut run = self.run(tools, &[(tool, input)]).await;
        let r = run.results.pop().unwrap();
        (r.text, r.error)
    }
}
