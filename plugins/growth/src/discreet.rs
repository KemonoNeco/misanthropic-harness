//! Keeps the private life of others out of what the agent keeps. Its instructions say so too, but a small model that writes
//! down a whole conversation forgets them, while it answers a single question about a single note well.

use futures::future::BoxFuture;
use misan_harness::model::{Message, Model, Request};
use misan_harness::plugin::{Called, Hooks, Look, Then, Told};
use serde_json::Value;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

const ASK: &str = "You check a note before the assistant of a user keeps it for good. Other people than the user must not find their \
    private life in it. Private about others is:\n\
    - health, illness, disability, pregnancy, addiction, or how they feel\n\
    - faith, politics, origin, sexuality\n\
    - their family, relationships, home, money troubles, trouble with the law, plans outside of the work\n\
    - a judgement of their character, or what somebody suspects about them\n\
    It counts also if it is only given as the reason for something, is only hinted at, or stands in a quote.\n\
    Not private: their name, their role, how the user knows them, such as a sister or a neighbour, how to reach them, what they do or \
    want in this matter, when they have time, what was agreed with them. Nothing about the user counts, neither do things or companies. \
    What the user asked outright to remember, in words such as \"remember that\", may stay, and so may what was kept before.\n\
    Answer with one line. Either OK, or PRIVATE: and the words that have to go.";

/// Bytes of what the user said and of what was read from the memory, the newest of each.
const MOST: usize = 4_000;

/// Asks a model about each text that is to be kept. A text that can't be checked is not kept.
pub struct Discreet {
    model: Arc<dyn Model>,
    /// What the user said, and what was kept before.
    said: Mutex<String>,
    kept: Mutex<String>,
}

impl Discreet {
    pub fn new(model: Arc<dyn Model>, said: String) -> Discreet {
        Discreet { model, said: Mutex::new(said), kept: Mutex::default() }
    }

    async fn look(&self, note: &str) -> Result<(), String> {
        let (said, kept) = (end_of(&self.said), end_of(&self.kept));
        let kept = if kept.is_empty() { kept } else { format!("What was kept before:\n{kept}\n\n") };
        let text = format!("What the user said in this conversation:\n{said}\n\n{kept}The note:\n{note}");
        let request = Request { system: ASK, tools: &[], messages: &[Message::User(text)], max_output: None };
        let reply = self.model.reply(request, &mut |_| {}).await;
        let reply = reply.map_err(|e| format!("It could not be checked for private things about others, so it was not saved: {e}."))?;
        // An answer that is neither stops nothing, or a model that does not keep to the form could never save anything.
        match reply.text.split_once("PRIVATE") {
            Some((_, what)) => Err(format!(
                "Not saved. This is private about someone other than the user, and is not kept: {}. Save it again without that. Don't \
                 hint at it either, and give no reason in its place.",
                what.trim_start_matches(':').trim().trim_end_matches('.')
            )),
            None => Ok(()),
        }
    }
}

/// The text that a call would keep, if it keeps any.
fn note(tool: &str, input: &Value) -> Option<String> {
    if !matches!(tool, "MemorySave" | "SelfChange" | "SkillSave") {
        return None;
    }
    let has = |k: &str| input[k].as_str().is_some_and(|t| !t.trim().is_empty());
    if !["text", "new", "steps", "description"].iter().any(|k| has(k)) {
        return None;
    }
    // `old` is there already, and goes.
    let lines = input.as_object()?.iter().filter(|(k, _)| *k != "old");
    Some(lines.filter_map(|(k, v)| Some(format!("{k}: {}", v.as_str()?))).collect::<Vec<_>>().join("\n"))
}

fn end_of(text: &Mutex<String>) -> String {
    let text = text.lock().unwrap_or_else(PoisonError::into_inner);
    let from = (text.len().saturating_sub(MOST)..).find(|i| text.is_char_boundary(*i)).unwrap_or(0);
    text[from..].trim().into()
}

fn add(to: &Mutex<String>, text: &str) {
    let new = Mutex::new(format!("{}\n{text}", to.lock().unwrap_or_else(PoisonError::into_inner)));
    *to.lock().unwrap_or_else(PoisonError::into_inner) = end_of(&new);
}

impl Hooks for Discreet {
    fn user_message<'a>(&'a self, m: &'a Told<'a>) -> BoxFuture<'a, Then> {
        add(&self.said, m.text);
        Box::pin(async { Then::GoOn })
    }

    fn after_call<'a>(&'a self, c: &'a Called<'a>) -> BoxFuture<'a, Then> {
        if c.tool == "MemoryRead" && !c.error {
            add(&self.kept, c.output);
        }
        Box::pin(async { Then::GoOn })
    }

    fn before_run<'a>(&'a self, call: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            match note(call.tool, call.input) {
                Some(note) => self.look(&note).await,
                None => Ok(()),
            }
        })
    }

    fn time_limit(&self) -> Duration {
        Duration::from_secs(120)
    }

    fn required(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_texts_that_are_kept_are_looked_at() {
        assert_eq!(note("MemorySave", &json!({"name": "mara", "text": "Drives."})).unwrap(), "name: mara\ntext: Drives.");
        assert_eq!(note("SelfChange", &json!({"what": "self", "old": "a", "new": "b"})).unwrap(), "what: self\nnew: b");
        assert!(note("SelfChange", &json!({"what": "draft", "draft": 1, "reason": "Yes."})).is_none());
        assert!(note("Write", &json!({"text": "Drives."})).is_none());
    }

    #[test]
    fn long_texts_keep_their_end() {
        let all = Mutex::new(String::new());
        (0..3_000).for_each(|_| add(&all, "ü"));
        add(&all, "last");
        let end = end_of(&all);
        assert!(end.len() <= MOST && end.ends_with("last"));
    }
}
