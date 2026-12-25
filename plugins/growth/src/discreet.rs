//! Keeps the private life of others out of what the agent keeps. Its instructions say so too, but a small model that writes
//! down a whole conversation forgets them, while it answers a single question about a single note well.

use crate::learned::{is_name, Learned, SELF};
use crate::{skills, topics, voice};
use futures::future::BoxFuture;
use misan_harness::model::{Message, Model, Request};
use misan_harness::plugin::{Called, Hooks, Look, Memories, Then, Told};
use misan_harness::tools::cut;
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

/// Bytes of one message of the user, of the newest of them together, and of what was kept before.
const MESSAGE: usize = 1_000;
const MESSAGES: usize = 8_000;
const KEPT: usize = 12_000;

/// Asks a model about each text that is to be kept. A text that can't be checked is not kept.
pub struct Discreet {
    model: Arc<dyn Model>,
    memory: Memories,
    /// Of an agent with a folder.
    learned: Option<Learned>,
    /// What the user said, and what the agent read in its memory. It may join one memory with another.
    said: Mutex<String>,
    read: Mutex<String>,
}

impl Discreet {
    pub fn new(model: Arc<dyn Model>, memory: Memories, learned: Option<Learned>, said: &[String]) -> Discreet {
        let new = Discreet { model, memory, learned, said: Mutex::default(), read: Mutex::default() };
        said.iter().for_each(|t| new.hears(t));
        new
    }

    fn hears(&self, text: &str) {
        // What is asked for stands at one of the ends, around something that was pasted.
        let short = if text.len() <= MESSAGE { text.into() } else { format!("{}\n[...]\n{}", cut(text, MESSAGE / 2), end_of(text, MESSAGE / 2)) };
        add(&self.said, &short, MESSAGES);
    }

    /// What the file that a call changes holds now. The agent has to be able to save it again.
    fn kept(&self, tool: &str, input: &Value) -> String {
        let (now, read) = (self.now(tool, input), self.read.lock().unwrap_or_else(PoisonError::into_inner).clone());
        format!("{now}\n{read}").trim().into()
    }

    fn now(&self, tool: &str, input: &Value) -> String {
        let name = input["name"].as_str().unwrap_or_default().trim();
        if tool == "MemorySave" {
            return self.memory.get(name).unwrap_or_default();
        }
        let files = match (tool, input["what"].as_str()) {
            ("SkillSave", _) => {
                let joined = input["joins"].as_array().into_iter().flatten().filter_map(Value::as_str);
                joined.chain([name]).filter(|n| is_name(n)).map(skills::file).collect()
            }
            (_, Some("self" | "keep")) => vec![SELF.to_string(), voice::KEEP.into()],
            (_, Some("note")) if is_name(name) => vec![voice::note_file(name)],
            // Only what it is about. The quotes in it can come from folders that this model may not see.
            (_, Some("observation")) if is_name(name) => {
                let text = self.learned.as_ref().and_then(|l| l.read(&topics::file(name))).unwrap_or_default();
                return text.lines().next().unwrap_or_default().into();
            }
            _ => vec![],
        };
        files.iter().filter_map(|f| self.learned.as_ref()?.read(f)).collect::<Vec<_>>().join("\n")
    }

    async fn look(&self, note: &str, kept: &str) -> Result<(), String> {
        let said = self.said.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let kept = if kept.is_empty() { String::new() } else { format!("What was kept before:\n{}\n\n", cut(kept, KEPT)) };
        let text = format!("What the user said in this conversation:\n{said}\n\n{kept}The note:\n{note}");
        let request = Request { system: ASK, tools: &[], messages: &[Message::User(text)], max_output: None };
        let failed = |why: &str| format!("It could not be checked for private things about others, so it was not saved: {why}.");
        let reply = self.model.reply(request, &mut |_| {}).await.map_err(|e| failed(&e.to_string()))?;
        match private(&reply.text) {
            Some(what) => Err(format!(
                "Not saved. This is private about someone other than the user, and is not kept: {what}. Save it again without that. Don't \
                 hint at it either, and give no reason in its place."
            )),
            None if reply.text.trim().is_empty() => Err(failed("the answer was empty")),
            None => Ok(()),
        }
    }
}

/// What has to go, if the answer says so. One that keeps to neither form stops nothing, or a model that never does could
/// save nothing at all.
fn private(answer: &str) -> Option<String> {
    const WORD: &str = "private";
    let is_mark = |c: char| !c.is_alphanumeric();
    // The word at the start of a line, and what comes after it: nothing, or a colon or dash, but not `Private details`.
    let begins = |(at, _): (usize, &str)| {
        let line = answer[at..].trim_start_matches(|c| is_mark(c) && c != '\n');
        let rest = line.get(..WORD.len()).filter(|w| w.eq_ignore_ascii_case(WORD)).map(|_| &line[WORD.len()..])?;
        let next = rest.trim_start_matches(['*', '_', ' ', '\r']);
        (next.is_empty() || next.starts_with([':', '-', '–', '—', '.', '\n'])).then_some(rest)
    };
    let lines = std::iter::once((0, "")).chain(answer.match_indices('\n').map(|(i, _)| (i + 1, "")));
    let what = lines.into_iter().find_map(begins).or_else(|| answer.split_once("PRIVATE:").map(|(_, rest)| rest))?;
    let what = what.trim_matches(|c: char| is_mark(c) && !matches!(c, '"' | ')'));
    Some(if what.is_empty() { "the answer did not say what".into() } else { what.into() })
}

/// The text that a call would keep, if it keeps any. One that only takes something away is not looked at, or what is private
/// could not be taken out again.
fn note(tool: &str, input: &Value) -> Option<String> {
    if !matches!(tool, "MemorySave" | "SelfChange" | "SkillSave") {
        return None;
    }
    let has = |k: &str| input[k].as_str().is_some_and(|t| !t.trim().is_empty());
    let takes_away = match input["what"].as_str() {
        Some("self") => !has("new"),
        Some("note") => !has("text"),
        _ => input["retire"] == true,
    };
    if takes_away || !["text", "new", "steps", "description", "quote"].iter().any(|k| has(k)) {
        return None;
    }
    // `old` is there already, and goes.
    let lines = input.as_object()?.iter().filter(|(k, _)| *k != "old");
    Some(lines.filter_map(|(k, v)| Some(format!("{k}: {}", v.as_str()?))).collect::<Vec<_>>().join("\n"))
}

fn add(to: &Mutex<String>, text: &str, most: usize) {
    let mut all = to.lock().unwrap_or_else(PoisonError::into_inner);
    *all = end_of(&format!("{all}\n{text}"), most).trim().into();
}

/// The last bytes of a text.
fn end_of(text: &str, most: usize) -> &str {
    let from = (text.len().saturating_sub(most)..).find(|i| text.is_char_boundary(*i)).unwrap_or(0);
    &text[from..]
}

impl Hooks for Discreet {
    fn user_message<'a>(&'a self, m: &'a Told<'a>) -> BoxFuture<'a, Then> {
        self.hears(m.text);
        Box::pin(async { Then::GoOn })
    }

    fn after_call<'a>(&'a self, c: &'a Called<'a>) -> BoxFuture<'a, Then> {
        if c.tool == "MemoryRead" && !c.error {
            add(&self.read, c.output, MESSAGES);
        }
        Box::pin(async { Then::GoOn })
    }

    fn before_run<'a>(&'a self, call: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            match note(call.tool, call.input) {
                Some(note) => self.look(&note, &self.kept(call.tool, call.input)).await,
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
    fn a_quote_alone_is_looked_at_too_and_taking_away_is_not() {
        let seen = json!({"what": "observation", "name": "short", "quote": "my sister is ill, be brief", "reason": "She said so."});
        assert!(note("SelfChange", &seen).unwrap().contains("ill"));
        assert!(note("SelfChange", &json!({"what": "note", "name": "van", "text": "", "reason": "Tom is ill."})).is_none());
        assert!(note("SkillSave", &json!({"name": "van", "retire": true, "quote": "drop it", "reason": "Old."})).is_none());
        let out = json!({"what": "self", "old": "Her sister is ill.", "new": "", "quote": "take out what you wrote on my sister's illness"});
        assert!(note("SelfChange", &out).is_none());
    }

    #[test]
    fn answers_are_read_in_any_case() {
        for t in ["PRIVATE: she is ill", "Private: she is ill.", "**Private** - she is ill", "Hm.\nPRIVATE: she is ill",
            "Private\nshe is ill", "No. PRIVATE: she is ill", "**Private:** she is ill"] {
            assert_eq!(private(t).as_deref(), Some("she is ill"), "{t}");
        }
        assert_eq!(private("PRIVATE").as_deref(), Some("the answer did not say what"));
        for t in ["OK", "OK, nothing PRIVATE here", "Private details: none", "Fine.\nü", "Privately, fine", "", "ü"] {
            assert_eq!(private(t), None, "{t}");
        }
    }

    #[test]
    fn long_texts_keep_their_end() {
        let text = format!("{}last", "ü".repeat(3_000));
        assert!(end_of(&text, 101).len() <= 101 && end_of(&text, 101).ends_with("last"));
        assert_eq!(end_of("short", 100), "short");
    }
}
