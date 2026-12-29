//! Polls that the agent posts.

use crate::ask::Channel;
use crate::media::{lock, Shared};
use crate::text::length;
use futures::future::BoxFuture;
use misan_harness::guard::Job;
use misan_harness::tools::{Access, Output, Plan, Spec, Tool};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

#[derive(Debug, PartialEq)]
pub struct Poll {
    pub question: String,
    pub answers: Vec<String>,
    pub hours: u64,
    /// Whether one person can pick several.
    pub several: bool,
}

/// What Discord takes.
fn read(input: &Value) -> Result<Poll, String> {
    let text = |v: &Value| v.as_str().unwrap_or_default().trim().to_string();
    let answers: Vec<_> = input["answers"].as_array().into_iter().flatten().map(text).collect();
    let p = Poll { question: text(&input["question"]), answers, hours: input["hours"].as_u64().unwrap_or(24), several: input["several"].as_bool().unwrap_or(false) };
    let fits = |t: &String, most| !t.is_empty() && length(t) <= most;
    if !fits(&p.question, 300) || !(2..=10).contains(&p.answers.len()) || !p.answers.iter().all(|a| fits(a, 55)) || !(1..=768).contains(&p.hours) {
        return Err("A poll has a question of at most 300 characters, 2 to 10 answers of at most 55, and runs for 1 to 768 hours.".into());
    }
    Ok(p)
}

pub struct PollTool {
    spec: Spec,
    thread: u64,
    scene: Shared,
    channel: Arc<dyn Channel>,
}

impl PollTool {
    pub fn new(thread: u64, scene: &Shared, channel: &Arc<dyn Channel>) -> PollTool {
        let schema = json!({
            "type": "object",
            "properties": {
                "question": {"type": "string"},
                "answers": {"type": "array", "items": {"type": "string"}, "minItems": 2, "maxItems": 10},
                "hours": {"type": "integer", "description": "How long it runs. Default: 24"},
                "several": {"type": "boolean", "description": "Whether one person can pick several answers"}
            },
            "required": ["question", "answers"],
            "additionalProperties": false
        });
        PollTool { spec: Spec::new("SendPoll", "Posts a poll here, in which everyone can vote.", schema), thread, scene: scene.clone(), channel: channel.clone() }
    }
}

impl Tool for PollTool {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        // Others see it, like all that is posted.
        read(input).map(|_| Plan { own_text: true, ..Access::Outside.into() })
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (thread, channel) = (self.thread, self.channel.clone());
        let poll = read(job.input()).and_then(|p| lock(&self.scene).act().map(|()| p));
        Box::pin(async move {
            let done = match poll {
                Ok(p) => channel.poll(thread, &p).await.map(|()| "Posted.".to_string()).map_err(|e| format!("Discord did not take it: {e}")),
                Err(why) => Err(why),
            };
            done.into()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_discord_takes_is_a_poll() {
        let p = read(&json!({"question": "Tea?", "answers": ["Yes", "No"]})).unwrap();
        assert!(p.hours == 24 && !p.several);
        let long = "x".repeat(56);
        for bad in [json!({"question": "Tea?", "answers": ["Yes"]}), json!({"question": "", "answers": ["a", "b"]}), json!({"question": "q", "answers": ["a", long]}), json!({"question": "q", "answers": ["a", "b"], "hours": 0})] {
            assert!(read(&bad).is_err(), "{bad}");
        }
    }
}
