//! Claude through its own API, with Anthropic's library. Optional: the `claude` feature.

use super::*;
use anthropic::types::messages::{ContentBlock, MessageCreateParams, MessageParam, StopDetails, StopReason};
use anthropic::{ApiErrorKind, CallError, StreamError};
use serde_json::json;
use std::collections::HashSet;
use std::time::Instant;

const FORMAT: &str = "claude";

pub struct Claude {
    client: anthropic::Client,
    model: String,
    effort: Option<&'static str>,
}

impl Claude {
    /// The caller makes the client, and so decides which sign-in it uses.
    pub fn new(client: anthropic::Client, model: &str) -> Claude {
        Claude { client, model: model.into(), effort: None }
    }

    pub fn effort(mut self, level: &'static str) -> Claude {
        self.effort = Some(level);
        self
    }

    fn body(&self, r: &Request) -> Value {
        // The service takes no id twice. `used` holds those sent so far, and `open` those of the last calls, each as
        // (own id, id sent), so that the results name what was sent.
        let mut used = HashSet::new();
        let mut open: Vec<(&str, String)> = Vec::new();
        let mut messages = Vec::new();
        for (at, m) in r.messages.iter().enumerate() {
            messages.push(match m {
                Message::User(t) if t.trim().is_empty() => json!({"role": "user", "content": "[Empty message]"}),
                Message::User(t) => json!({"role": "user", "content": t}),
                Message::Note(t) => json!({"role": "user", "content": note_text(t)}),
                Message::Results(list) => {
                    let image = |i: &Image| {
                        json!({"type": "image", "source": {"type": "base64", "media_type": i.media, "data": *i.data}})
                    };
                    let one = |r: &ToolResult| {
                        let id = match open.iter().position(|(own, _)| *own == r.id) {
                            Some(k) => open.remove(k).1,
                            None => safe(&r.id),
                        };
                        // With a picture, the service takes no failed result, so the text has to say it.
                        let (content, error) = match r.images.is_empty() {
                            true => (json!(r.text), r.error),
                            false => {
                                let text = result_text(r);
                                // The service takes no empty text.
                                let text = (!text.trim().is_empty()).then(|| json!({"type": "text", "text": text}));
                                (text.into_iter().chain(r.images.iter().map(image)).collect(), false)
                            }
                        };
                        json!({"type": "tool_result", "tool_use_id": id, "content": content, "is_error": error})
                    };
                    json!({"role": "user", "content": list.iter().map(one).collect::<Vec<_>>()})
                }
                Message::Assistant(r) => {
                    open.clear();
                    match same(r, FORMAT, &self.model) {
                        // It goes back as it came, so its results keep the service's own ids.
                        Some(native) => {
                            for c in &r.calls {
                                used.insert(c.id.clone());
                                open.push((&c.id, c.id.clone()));
                            }
                            native.clone()
                        }
                        None => {
                            let mut blocks = Vec::new();
                            if !r.text.trim().is_empty() {
                                blocks.push(json!({"type": "text", "text": r.text}));
                            }
                            for c in &r.calls {
                                let mut id = safe(&c.id);
                                while !used.insert(id.clone()) {
                                    id = format!("{id}_{at}");
                                }
                                let input = if c.input.is_object() { c.input.clone() } else { json!({}) };
                                let name = safe(&c.name);
                                blocks.push(json!({"type": "tool_use", "id": id, "name": name, "input": input}));
                                open.push((&c.id, id));
                            }
                            assistant(blocks)
                        }
                    }
                }
            });
        }
        let tool = |t: &Spec| {
            json!({"name": t.name, "description": t.description, "input_schema": t.schema,
                "eager_input_streaming": true})
        };
        let mut body = json!({
            "model": self.model,
            "max_tokens": r.max_output.unwrap_or(32_000),
            "cache_control": {"type": "ephemeral"},
            "tools": r.tools.iter().map(tool).collect::<Vec<_>>(),
            "messages": messages,
        });
        if !r.system.is_empty() {
            body["system"] = json!(r.system);
        }
        if let Some(e) = self.effort {
            body["output_config"] = json!({ "effort": e });
        }
        body
    }
}

/// Other services, and models that make a tool up, give ids and names that this one does not take.
fn safe(id: &str) -> String {
    let fits = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
    if !id.is_empty() && id.len() <= 128 && id.chars().all(fits) {
        return id.into();
    }
    // Short enough to stay within 128 with the number behind it, which keeps different ones apart.
    let plain: String = id.chars().take(100).map(|c| if fits(c) { c } else { '_' }).collect();
    format!("{plain}_{:x}", crate::guard::stamp(id.as_bytes()))
}

/// A message by the model. The service takes none without content.
fn assistant(mut blocks: Vec<Value>) -> Value {
    if blocks.is_empty() {
        blocks.push(json!({"type": "text", "text": "[No text]"}));
    }
    json!({"role": "assistant", "content": blocks})
}

/// The service's own words for a refusal.
fn why(details: Option<&StopDetails>) -> String {
    let none = || "no reason given".to_string();
    let Some(StopDetails::Refusal(d)) = details else { return none() };
    d.explanation.clone().or_else(|| d.category.as_ref().map(ToString::to_string)).unwrap_or_else(none)
}

fn kind(k: ApiErrorKind) -> ErrorKind {
    match k {
        ApiErrorKind::Authentication | ApiErrorKind::PermissionDenied => ErrorKind::Auth,
        ApiErrorKind::RateLimit => ErrorKind::RateLimit,
        ApiErrorKind::BadRequest | ApiErrorKind::ContentTooLarge | ApiErrorKind::NotFound => ErrorKind::Rejected,
        _ => ErrorKind::Service,
    }
}

fn failed(kind: ErrorKind, e: impl std::fmt::Display) -> ModelError {
    ModelError { kind, message: e.to_string() }
}

fn call_failed(e: CallError) -> ModelError {
    match &e {
        CallError::Api(a) => failed(kind(a.kind()), &e),
        CallError::Timeout(_) | CallError::Connection(_) => failed(ErrorKind::Connection, &e),
        _ => failed(ErrorKind::Rejected, &e),
    }
}

fn stream_failed(e: StreamError) -> ModelError {
    match &e {
        StreamError::Event(a) => failed(kind(a.kind()), &e),
        StreamError::Timeout(_) | StreamError::Connection(_) => failed(ErrorKind::Connection, &e),
        _ => failed(ErrorKind::Service, &e),
    }
}

impl Model for Claude {
    fn name(&self) -> &str {
        &self.model
    }

    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(async move {
            let start = Instant::now();
            let rejected = |e: serde_json::Error| failed(ErrorKind::Rejected, e);
            let params: MessageCreateParams = serde_json::from_value(self.body(&r)).map_err(rejected)?;
            let call = self.client.messages().create_stream(params).accumulate();
            let mut stream = call.await.map_err(call_failed)?;
            let mut first = None;
            while let Some(event) = stream.try_next().await.map_err(stream_failed)? {
                if matches!(event.kind(), "content_block_start" | "content_block_delta") {
                    first.get_or_insert_with(|| start.elapsed());
                }
                if let Some(t) = event.text_delta() {
                    heard(t);
                }
            }
            let mut m = stream.final_message().await.map_err(stream_failed)?;
            // The service does not take empty text back.
            m.content.retain(|b| !matches!(b, ContentBlock::Text(t) if t.text.trim().is_empty()));
            let calls: Vec<_> = m
                .tool_uses()
                .map(|c| {
                    // The library wraps arguments that are not JSON in an object, which would pass for arguments.
                    let broken = c.input.as_object().filter(|o| o.len() == 1).and_then(|o| o.get("INVALID_JSON"));
                    let input = broken.filter(|t| t.is_string()).unwrap_or(&c.input).clone();
                    ToolCall { id: c.id.clone(), name: c.name.clone(), input }
                })
                .collect();
            let stop = match &m.stop_reason {
                Some(StopReason::ToolUse) => Stop::Tools,
                Some(StopReason::EndTurn | StopReason::StopSequence) => Stop::Done,
                Some(StopReason::Refusal) => Stop::Refused(why(m.stop_details.as_ref())),
                // Anything else, known or new, may have left a call unfinished.
                _ => Stop::MaxTokens,
            };
            let count = |n: Option<i64>| n.unwrap_or(0).max(0) as u64;
            let cached = count(m.usage.cache_read_input_tokens);
            let usage = Usage {
                input: count(Some(m.usage.input_tokens)) + count(m.usage.cache_creation_input_tokens) + cached,
                cached,
                output: count(Some(m.usage.output_tokens)),
            };
            let text = m.text();
            let mut value = serde_json::to_value(MessageParam::from(m)).map_err(rejected)?;
            // With the blank text taken out, nothing may be left.
            if value["content"].as_array().is_some_and(Vec::is_empty) {
                value = assistant(Vec::new());
            }
            let native = Some(Native { format: FORMAT, model: self.model.clone(), value });
            Ok(Reply { text, calls, stop, usage, first, native })
        })
    }
}
