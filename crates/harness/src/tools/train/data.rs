//! Makes datasets: brings common formats, and the harness's own records, into one form that the worker understands.
//!
//! Each line of a dataset is `{"messages": [...], "tools": [...]}` as chat templates want it, or `{"text": "..."}`.

use crate::guard::stamp;
use crate::model::note_text;
use crate::record::{Entry, Line};
use crate::secrets::has_secret;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::Arc;

/// Examples, and what was left out for which reason.
#[derive(Debug, Default)]
pub struct Found {
    pub examples: Vec<Value>,
    pub left_out: BTreeMap<String, usize>,
}

impl Found {
    fn skip(&mut self, why: impl Into<String>) {
        *self.left_out.entry(why.into()).or_default() += 1;
    }

    fn add(&mut self, example: Result<Value, String>) {
        match example {
            Ok(e) if holds_secret(&e) => self.skip("holds a key or password"),
            Ok(e) => self.examples.push(e),
            Err(why) => self.skip(why),
        }
    }

    pub fn join(&mut self, other: Found) {
        self.examples.extend(other.examples);
        for (why, n) in other.left_out {
            *self.left_out.entry(why).or_default() += n;
        }
    }

    /// Leaves out repeated examples and sets some aside for testing. The same examples always give the same split.
    pub fn split(mut self, test_share: f64) -> (Vec<Value>, Vec<Value>, BTreeMap<String, usize>) {
        let mut seen = HashSet::new();
        let mut all: Vec<(u64, Value)> = vec![];
        for e in std::mem::take(&mut self.examples) {
            let mark = stamp(e.to_string().as_bytes());
            if seen.insert(mark) {
                all.push((mark, e));
            } else {
                self.skip("repeats another example");
            }
        }
        let mut marks: Vec<u64> = all.iter().map(|(m, _)| *m).collect();
        marks.sort();
        let mut n = (all.len() as f64 * test_share).round() as usize;
        if test_share > 0.0 && n == 0 && all.len() > 1 {
            n = 1;
        }
        let test: HashSet<u64> = marks.into_iter().take(n.min(all.len().saturating_sub(1))).collect();
        let (tests, train): (Vec<_>, Vec<_>) = all.into_iter().partition(|(m, _)| test.contains(m));
        let plain = |v: Vec<(u64, Value)>| v.into_iter().map(|(_, e)| e).collect();
        (plain(train), plain(tests), self.left_out)
    }
}

fn holds_secret(v: &Value) -> bool {
    let mut all = String::new();
    super::words(v, &mut all);
    has_secret(&all)
}

/// Reads one file. The error is about the file as a whole.
pub fn from_file(path: &Path, bytes: &[u8]) -> Result<Found, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "is not UTF-8 text".to_string())?;
    let text = text.trim_start_matches('\u{feff}');
    let mut found = Found::default();
    match path.extension().and_then(|e| e.to_str()).map(str::to_lowercase).as_deref() {
        Some("jsonl") => {
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                found.add(serde_json::from_str(line).map_err(|_| "is not valid JSON".to_string()).and_then(example));
            }
        }
        Some("json") => {
            let all: Vec<Value> = serde_json::from_str(text).map_err(|e| format!("is not a JSON list: {e}"))?;
            all.into_iter().for_each(|v| found.add(example(v)));
        }
        Some("txt" | "md") if !text.trim().is_empty() => found.add(Ok(json!({ "text": text }))),
        Some("txt" | "md") => found.skip("is empty"),
        _ => return Err("is none of .jsonl, .json, .txt and .md".into()),
    }
    Ok(found)
}

fn text_of(o: &Map<String, Value>, names: &[&str]) -> Option<String> {
    let full = |n: &&str| o.get(*n)?.as_str().filter(|t| !t.trim().is_empty());
    names.iter().find_map(full).map(String::from)
}

/// One example in any of the common formats.
fn example(v: Value) -> Result<Value, String> {
    let Value::Object(o) = v else { return Err("is not a JSON object".into()) };
    let system = text_of(&o, &["system", "system_prompt"]).map(|t| json!({"role": "system", "content": t}));
    let pair = |ask: String, reply: String| {
        let talk = [json!({"role": "user", "content": ask}), json!({"role": "assistant", "content": reply})];
        json!({"messages": system.clone().into_iter().chain(talk).collect::<Vec<_>>()})
    };
    if let Some(Value::Array(m)) = o.get("messages").or_else(|| o.get("conversations")) {
        let mut all = m.iter().map(message).collect::<Result<Vec<_>, _>>()?;
        if all.first().is_some_and(|m| m["role"] != "system") {
            all.splice(..0, system);
        }
        let mut e = json!({ "messages": checked(all)? });
        // Some collections keep the tools as text.
        let tools = match o.get("tools") {
            Some(Value::String(t)) => serde_json::from_str(t).map_err(|_| "has tools that can't be read")?,
            t => t.cloned().unwrap_or(Value::Null),
        };
        match tools {
            Value::Null => {}
            Value::Array(t) if t.is_empty() => {}
            Value::Array(_) => e["tools"] = tools,
            _ => return Err("has tools that can't be read".into()),
        }
        return Ok(e);
    }
    let answer = text_of(&o, &["completion", "response", "output", "answer", "chosen"]);
    let ask = text_of(&o, &["prompt", "instruction", "question"]).map(|a| match text_of(&o, &["input"]) {
        Some(more) => format!("{a}\n\n{more}"),
        None => a,
    });
    match (ask, answer, text_of(&o, &["text"])) {
        (Some(a), Some(b), _) => Ok(pair(a, b)),
        (_, _, Some(t)) => Ok(json!({ "text": t })),
        _ => Err("has no format that is known here".into()),
    }
}

fn message(m: &Value) -> Result<Value, String> {
    let role = m["role"].as_str().or(m["from"].as_str()).unwrap_or("");
    let role = match role {
        "system" | "developer" => "system",
        "user" | "human" => "user",
        "assistant" | "gpt" | "model" => "assistant",
        "tool" | "function" | "observation" => "tool",
        _ => return Err("has a message by nobody that is known here".into()),
    };
    let content = match m.get("content").or_else(|| m.get("value")) {
        Some(Value::String(t)) => t.clone(),
        None | Some(Value::Null) => String::new(),
        Some(Value::Array(parts)) => {
            let texts: Option<Vec<_>> = parts.iter().map(|p| p["text"].as_str()).collect();
            texts.ok_or("holds pictures or sound, which can't be learned from here")?.concat()
        }
        Some(_) => return Err("has a message that is no text".into()),
    };
    let mut out = json!({"role": role, "content": content});
    if let Some(r) = m["reasoning_content"].as_str().filter(|r| !r.is_empty()) {
        out["reasoning_content"] = r.into();
    }
    if let Some(calls) = m["tool_calls"].as_array().filter(|c| !c.is_empty()) {
        out["tool_calls"] = calls.iter().map(call).collect::<Result<_, _>>()?;
    }
    for key in ["name", "tool_call_id"] {
        if let Some(t) = m[key].as_str() {
            out[key] = t.into();
        }
    }
    Ok(out)
}

/// Chat templates want the arguments as an object. Services send them as text.
fn call(c: &Value) -> Result<Value, String> {
    let f = if c["function"].is_object() { &c["function"] } else { c };
    let name = f["name"].as_str().ok_or("has a tool call without a name")?;
    let arguments = match &f["arguments"] {
        Value::String(t) => serde_json::from_str(t).unwrap_or(Value::Null),
        a => a.clone(),
    };
    if !arguments.is_object() {
        return Err("has a tool call whose arguments can't be read".into());
    }
    Ok(json!({"id": c["id"].as_str().unwrap_or("call"), "type": "function",
              "function": {"name": name, "arguments": arguments}}))
}

/// Drops what comes after the last reply, and says what is wrong with the rest.
fn checked(mut all: Vec<Value>) -> Result<Vec<Value>, String> {
    let last = all.iter().rposition(|m| m["role"] == "assistant").ok_or("holds no reply to learn from")?;
    all.truncate(last + 1);
    if all.iter().find(|m| m["role"] != "system").is_none_or(|m| m["role"] != "user") {
        return Err("does not begin with a message by the user".into());
    }
    if all.iter().skip(1).any(|m| m["role"] == "system") {
        return Err("has a system message in the middle".into());
    }
    let empty = |m: &Value| m["content"].as_str().is_none_or(|t| t.trim().is_empty()) && m["tool_calls"].is_null();
    if all.iter().any(|m| m["role"] == "assistant" && empty(m)) {
        return Err("has an empty reply".into());
    }
    Ok(all)
}

/// A recorded conversation as it is put together again.
#[derive(Default)]
struct Talk {
    messages: Vec<Value>,
    tools: Vec<Value>,
    /// Results that the last reply still waits for.
    open: u64,
    calls: u64,
    /// Nothing after this can be put together, for this reason.
    end: Option<&'static str>,
}

impl Talk {
    fn said(&mut self, text: &str) {
        // Services get neighbouring messages by the user as one.
        match self.messages.last_mut().filter(|m| m["role"] == "user") {
            Some(m) => m["content"] = format!("{}\n\n{text}", m["content"].as_str().unwrap_or("")).into(),
            None => self.messages.push(json!({"role": "user", "content": text})),
        }
    }

    fn result(&mut self, name: &str, input: &Value, text: String) {
        if self.open == 0 || !input.is_object() {
            self.end = Some("has a call that does not fit its reply");
            return;
        }
        // Calls that ran side by side come in the order in which they ended. Each stays with its result.
        self.open -= 1;
        self.calls += 1;
        let id = format!("call_{}", self.calls);
        let made = json!({"id": id, "type": "function", "function": {"name": name, "arguments": input}});
        let reply = self.messages.iter_mut().rfind(|m| m["role"] == "assistant");
        if let Some(Value::Array(calls)) = reply.map(|r| &mut r["tool_calls"]) {
            calls.push(made);
        }
        self.messages.push(json!({"role": "tool", "name": name, "tool_call_id": id, "content": text}));
    }

    fn add(&mut self, entry: Entry) {
        if self.end.is_some() {
            return;
        }
        let waits = self.open > 0;
        match entry {
            Entry::Setup { system, tools } => {
                if !system.is_empty() {
                    self.messages.push(json!({"role": "system", "content": system}));
                }
                self.tools = tools.into_iter().map(|t| json!({"type": "function", "function": t})).collect();
            }
            Entry::Tool { name, input, output, error, .. } => {
                self.result(&name, &input, if error { format!("Error: {output}") } else { output })
            }
            Entry::Refusal { name, input, message, .. } => self.result(&name, &input, format!("Error: {message}")),
            // The model was asked again.
            Entry::ModelError { .. } => {}
            _ if waits => self.end = Some("was interrupted"),
            Entry::Prompt { text } => self.said(&text),
            Entry::Notice { text } => self.said(&note_text(&text)),
            // What follows builds on a summary, and the reply before this was that summary.
            Entry::Compacted { .. } => {
                self.messages.pop();
                self.end = Some("was summed up");
            }
            Entry::Reply { refused: true, .. } => self.end = Some("was refused by the model"),
            Entry::Reply { text, reasoning, calls, stop, .. } => {
                if stop != "Done" && stop != "Tools" {
                    self.end = Some("has a reply that was cut off");
                    return;
                }
                let mut m = json!({"role": "assistant", "content": text});
                if let Some(r) = reasoning {
                    m["reasoning_content"] = r.into();
                }
                if stop == "Tools" && calls > 0 {
                    m["tool_calls"] = json!([]);
                    self.open = calls;
                }
                self.messages.push(m);
            }
        }
    }

    /// Only a conversation that reached an answer shows work worth learning.
    fn example(mut self) -> Result<Value, String> {
        let answer = |m: &Value| m["role"] == "assistant" && m["tool_calls"].is_null();
        let Some(last) = self.messages.iter().rposition(answer) else {
            return Err(self.end.unwrap_or("reached no answer").into());
        };
        self.messages.truncate(last + 1);
        // Two replies in a row: the first was a summary that failed, or an answer the model was asked to go on from.
        let mut pairs = self.messages.windows(2);
        if pairs.any(|p| p.iter().all(|m| m["role"] == "assistant")) {
            return Err("has two replies in a row".into());
        }
        let mut e = json!({ "messages": checked(self.messages)? });
        if !self.tools.is_empty() {
            e["tools"] = self.tools.into();
        }
        Ok(e)
    }
}

/// The conversations in one record file, one for the main agent and one for each sub-agent.
pub fn from_record(bytes: &[u8]) -> Found {
    let mut found = Found::default();
    let mut talks: BTreeMap<Option<Arc<str>>, Vec<Talk>> = BTreeMap::new();
    for line in bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let Ok(Line { agent, entry, .. }) = serde_json::from_slice(line) else { continue };
        if agent.as_deref() == Some("page reader") {
            continue;
        }
        let all = talks.entry(agent).or_default();
        if matches!(entry, Entry::Setup { .. }) {
            all.push(Talk::default());
        }
        match all.last_mut() {
            Some(t) => t.add(entry),
            // Records from before the harness kept the system prompt and tools.
            None => all.push(Talk { end: Some("was recorded without its system prompt and tools"), ..Talk::default() }),
        }
    }
    talks.into_values().flatten().for_each(|t| found.add(t.example()));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(v: Value) -> Result<Value, String> {
        example(v)
    }

    #[test]
    fn common_formats_become_messages() {
        let talk = json!({"messages": [{"role": "user", "content": "q"}, {"role": "assistant", "content": "a"}]});
        assert_eq!(one(json!({"prompt": "q", "completion": "a"})).unwrap(), talk);
        assert_eq!(one(json!({"instruction": "q", "input": "", "output": "a"})).unwrap(), talk);
        assert_eq!(
            one(json!({"conversations": [{"from": "human", "value": "q"}, {"from": "gpt", "value": "a"}]})).unwrap(),
            talk
        );
        let more = one(json!({"instruction": "q", "input": "i", "output": "a", "system": "s"})).unwrap();
        assert_eq!(more["messages"][0]["content"], "s");
        assert_eq!(more["messages"][1]["content"], "q\n\ni");
        assert_eq!(one(json!({"text": "t"})).unwrap(), json!({"text": "t"}));
    }

    #[test]
    fn what_cannot_be_learned_from_is_named() {
        assert!(one(json!({"a": 1})).unwrap_err().contains("format"));
        assert!(one(json!({"messages": [{"role": "user", "content": "q"}]})).unwrap_err().contains("no reply"));
        let picture = json!({"messages": [{"role": "user", "content": [{"type": "image_url"}]}]});
        assert!(one(picture).unwrap_err().contains("pictures"));
        let f = from_file(
            Path::new("a.jsonl"),
            b"{\"prompt\":\"my key is ghp_abcdefghij0123456789abcd\",\"output\":\"ok\"}\nnope\n",
        );
        let f = f.unwrap();
        assert!(f.examples.is_empty());
        assert_eq!(f.left_out.len(), 2, "{:?}", f.left_out);
    }

    #[test]
    fn arguments_that_came_as_text_become_an_object() {
        let c = json!({"id": "x", "function": {"name": "Read", "arguments": "{\"file_path\":\"a\"}"}});
        assert_eq!(call(&c).unwrap()["function"]["arguments"]["file_path"], "a");
        assert!(call(&json!({"function": {"name": "Read", "arguments": "nope"}})).is_err());
    }

    #[test]
    fn a_split_keeps_every_example_once() {
        let examples: Vec<_> = (0..50).map(|i| json!({ "text": format!("t{}", i % 40) })).collect();
        let (train, test, left) = Found { examples: examples.clone(), ..Found::default() }.split(0.1);
        assert_eq!((train.len(), test.len(), left["repeats another example"]), (36, 4, 10));
        assert!(test.iter().all(|t| !train.contains(t)));
        assert_eq!(Found { examples, ..Found::default() }.split(0.1).1, test);
        let two = || Found { examples: vec![json!({"text": "a"}), json!({"text": "b"})], ..Found::default() };
        assert_eq!(two().split(0.1).1.len(), 1);
        assert_eq!(two().split(0.0).1.len(), 0);
        assert_eq!(two().split(0.9).0.len(), 1, "something is always left to learn from");
    }
}
