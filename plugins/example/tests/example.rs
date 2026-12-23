//! Runs the plugin in a real session, with a model that gives prepared replies.

use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request, Stop, ToolCall, ToolResult};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_plugin_example::Example;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};

struct No;

impl Approver for No {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::No })
    }
}

/// Makes one call, then ends the turn. Keeps the system prompt and the call's result.
struct Caller {
    call: Mutex<Option<ToolCall>>,
    system: Mutex<String>,
    result: Mutex<Option<ToolResult>>,
}

impl Model for Caller {
    fn name(&self) -> &str {
        "caller"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        *self.system.lock().unwrap() = r.system.into();
        if let Some(Message::Results(all)) = r.messages.last() {
            *self.result.lock().unwrap() = all.first().cloned();
        }
        let reply = match self.call.lock().unwrap().take() {
            Some(call) => Reply { calls: vec![call], stop: Stop::Tools, ..Reply::default() },
            None => Reply { text: "done".into(), ..Reply::default() },
        };
        Box::pin(async move { Ok(reply) })
    }
}

/// The result of one call, and the system prompt.
async fn call(project: &Path, tool: &str, input: Value) -> (ToolResult, String) {
    let call = ToolCall { id: "1".into(), name: tool.into(), input };
    let model = Arc::new(Caller { call: Mutex::new(Some(call)), system: Mutex::default(), result: Mutex::default() });
    let mut config = Config::new(model.clone(), Settings::new(project).unwrap(), Arc::new(No));
    config.skills.clear();
    config.plugins.push(Arc::new(Example));
    session::start(config).await.unwrap().say("go", &mut |_| {}).await.unwrap();
    let result = model.result.lock().unwrap().take().unwrap();
    let system = model.system.lock().unwrap().clone();
    (result, system)
}

#[tokio::test]
async fn the_tool_counts_lines_and_the_prompt_mentions_it() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "one\ntwo\nthree\n").unwrap();
    let (result, system) = call(dir.path(), "CountLines", json!({"file_path": "a.txt"})).await;
    assert_eq!((result.text.as_str(), result.error), ("3", false));
    assert!(system.contains("CountLines"), "{system}");
}

#[tokio::test]
async fn lock_files_are_not_edited_by_hand_but_other_files_are() {
    let dir = tempfile::tempdir().unwrap();
    let (result, _) = call(dir.path(), "Write", json!({"file_path": "Cargo.lock", "content": "x"})).await;
    assert!(result.error && result.text.contains("The plugin example refused"), "{}", result.text);
    assert!(!dir.path().join("Cargo.lock").exists());
    let (result, _) = call(dir.path(), "Write", json!({"file_path": "Cargo.LOCK", "content": "x"})).await;
    assert!(result.error && result.text.contains("The plugin example refused"), "{}", result.text);
    assert!(!dir.path().join("Cargo.LOCK").exists());
    let (result, _) = call(dir.path(), "Write", json!({"file_path": "a.txt", "content": "x"})).await;
    assert!(!result.error, "{}", result.text);
}
