//! Claude through its own API, with Anthropic's library. Optional: the `claude` feature.

use super::http::{LISTS, STALL};
use super::*;
use crate::requests::Note;
use crate::wire::Open;
use anthropic::middleware::from_fn;
use anthropic::transport::Body;
use anthropic::types::messages::{ContentBlock, MessageCreateParams, MessageParam, StopDetails, StopReason};
use anthropic::types::models::ModelListParams;
use anthropic::{ApiErrorKind, CallError, StreamError};
use futures::StreamExt;
use serde_json::json;
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::OnceLock;
use std::time::Instant;

const FORMAT: &str = "claude";
/// Lets a request add tools in the middle of the conversation.
const TOOL_CHANGES: &str = "mid-conversation-tool-changes-2026-07-01";
/// The models that take it.
const TAKE_TOOL_CHANGES: &[&str] = &[
    "claude-fable-5",
    "claude-fable-5-1",
    "claude-fable-5-2",
    "claude-haiku-5-5",
    "claude-mythos-5",
    "claude-mythos-5-1",
    "claude-mythos-5-2",
    "claude-opus-4-8",
    "claude-opus-5",
    "claude-opus-5-5",
    "claude-opus-5-6",
    "claude-sonnet-5-5",
    "claude-sonnet-5-6",
];

pub struct Claude {
    client: anthropic::Client,
    model: String,
    effort: Option<String>,
    window: u64,
    adds_tools: bool,
}

impl Claude {
    /// The caller makes the client, and so decides which sign-in it uses.
    pub fn new(client: anthropic::Client, model: &str) -> Claude {
        let adds_tools = TAKE_TOOL_CHANGES.contains(&model);
        Claude { client, model: model.into(), effort: None, window: 200_000, adds_tools }
    }

    /// How many tokens the model can hold, with its reply. Default: 200,000.
    pub fn window(mut self, tokens: u64) -> Claude {
        self.window = tokens;
        self
    }

    pub fn effort(mut self, level: impl Into<String>) -> Claude {
        self.effort = Some(level.into());
        self
    }

    /// The models that the service has, the newest first.
    pub async fn models(&self) -> Result<Vec<String>, ModelError> {
        // The library connects by itself, so nothing here could hold it to the switch.
        if let Some(e) = refused() {
            return Err(e);
        }
        let list = self.client.models().list(ModelListParams::new()).max_retries(0).timeout(LISTS).await;
        Ok(list.map_err(call_failed)?.iter().map(|m| m.id.clone()).collect())
    }

    /// Whether a tool that ToolSearch loads is added where the conversation is, with a beta of the service. Without it, the
    /// tool joins the list at the start. Then the service can't use its cache for the next request, and Claude loses its
    /// reasoning so far. Default: only for the models that are known to take it. Turn it off where a service that stands in
    /// between does not pass it on.
    pub fn adds_tools(mut self, on: bool) -> Claude {
        self.adds_tools = on;
        self
    }

    /// The tools that a result in the conversation loaded, which are added there and not at the start.
    fn added<'a>(&self, r: &Request<'a>) -> HashSet<&'a str> {
        let results = r.messages.iter().filter_map(|m| if let Message::Results(all) = m { Some(all) } else { None });
        let loaded: HashSet<_> = results.flatten().flat_map(|r| &r.loaded).map(String::as_str).collect();
        let added: HashSet<_> = r.tools.iter().map(|t| t.name.as_str()).filter(|n| self.adds_tools && loaded.contains(n)).collect();
        // The service wants at least one at the start.
        if added.len() < r.tools.len() { added } else { HashSet::new() }
    }

    /// The request, and a stamp of all that its reply comes after.
    fn body(&self, r: &Request) -> (Value, u64) {
        let tool = |t: &Spec| {
            json!({"name": t.name, "description": t.description, "input_schema": t.schema,
                "eager_input_streaming": true})
        };
        let mut added = self.added(r);
        let (late, start): (Vec<_>, Vec<_>) = r.tools.iter().partition(|t| added.contains(t.name.as_str()));
        let mut tools: Vec<_> = start.into_iter().map(tool).collect();
        // The service rejects a request with a thinking block, unless the system prompt, the tools and all messages
        // before it, their thinking aside, are the same as when it was made. So one that no longer fits stays out. Its
        // option to do that by itself needs a beta and a way of thinking that not every model takes.
        let mut before = DefaultHasher::new();
        (r.system, json!(tools).to_string()).hash(&mut before);
        // The service takes no id twice. `used` holds those sent so far, and `open` those of the last calls, each as
        // (own id, id sent), so that the results name what was sent.
        let mut used = HashSet::new();
        let mut open: Vec<(&str, String)> = Vec::new();
        let mut messages = Vec::new();
        // Tools that are added before the next reply. The service takes them only there or at the very end.
        let mut due: Vec<&Spec> = Vec::new();
        for (at, m) in r.messages.iter().enumerate() {
            if matches!(m, Message::Assistant(_)) {
                messages.extend(add(&mut due, &mut before));
            }
            if let Message::Results(list) = m {
                let names = list.iter().flat_map(|r| &r.loaded).filter(|n| added.remove(n.as_str()));
                due.extend(names.filter_map(|n| late.iter().find(|t| t.name == *n)));
            }
            let mut whole = None;
            let message = match m {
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
                        // Its results keep the service's own ids.
                        Some(native) => {
                            for c in &r.calls {
                                used.insert(c.id.clone());
                                open.push((&c.id, c.id.clone()));
                            }
                            whole = (native["after"] == before.finish()).then(|| native["message"].clone());
                            let thinks = |b: &Value| b["type"] == "thinking" || b["type"] == "redacted_thinking";
                            let blocks = native["message"]["content"].as_array().into_iter().flatten();
                            assistant(blocks.filter(|b| !thinks(b)).cloned().collect())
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
            };
            message.to_string().hash(&mut before);
            messages.push(whole.unwrap_or(message));
        }
        messages.extend(add(&mut due, &mut before));
        let mut body = json!({
            "model": self.model,
            "max_tokens": r.max_output.unwrap_or(32_000),
            "messages": messages,
        });
        // One cache mark after the tools and the system prompt, which other agents share, and one that the service sets
        // at the end. A single question without tools, such as about a page, is not sent again and needs none there.
        let mark = json!({"type": "ephemeral"});
        if !r.system.trim().is_empty() {
            body["system"] = json!([{"type": "text", "text": r.system, "cache_control": mark}]);
        } else if let Some(last) = tools.last_mut() {
            last["cache_control"] = mark.clone();
        }
        if !r.tools.is_empty() || r.messages.len() > 1 {
            body["cache_control"] = mark;
        }
        // The model does not see these before the message that adds them, so they change nothing that is cached.
        tools.extend(late.into_iter().map(|t| {
            let mut t = tool(t);
            t["defer_loading"] = true.into();
            t
        }));
        body["tools"] = tools.into();
        if let Some(e) = &self.effort {
            body["output_config"] = json!({ "effort": e });
        }
        (body, before.finish())
    }
}

/// The message that adds these tools, if there are any.
fn add(due: &mut Vec<&Spec>, before: &mut DefaultHasher) -> Option<Value> {
    if due.is_empty() {
        return None;
    }
    let one = |t: &Spec| {
        (&t.description, t.schema.to_string()).hash(before);
        json!({"type": "tool_addition", "tool": {"type": "tool_reference", "name": t.name}})
    };
    let message = json!({"role": "system", "content": due.drain(..).map(one).collect::<Vec<_>>()});
    message.to_string().hash(before);
    Some(message)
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
        ApiErrorKind::PaymentRequired => ErrorKind::Credit,
        ApiErrorKind::RateLimit => ErrorKind::RateLimit,
        // As `Http` takes these statuses: the same request would fail again.
        ApiErrorKind::BadRequest
        | ApiErrorKind::NotFound
        | ApiErrorKind::Conflict
        | ApiErrorKind::PreconditionFailed
        | ApiErrorKind::ContentTooLarge
        | ApiErrorKind::UnprocessableEntity
        | ApiErrorKind::RequestHeaderFieldsTooLarge => ErrorKind::Rejected,
        _ => ErrorKind::Service,
    }
}

fn failed(kind: ErrorKind, e: impl std::fmt::Display) -> ModelError {
    ModelError::new(kind, e.to_string())
}

/// The same with the words of the service, which has the status of a wrong request for an account without credit.
fn failed_with(k: ApiErrorKind, e: impl std::fmt::Display) -> ModelError {
    let e = failed(kind(k), e);
    match e.kind {
        ErrorKind::Rejected if says_no_credit(&e.message) => ModelError { kind: ErrorKind::Credit, ..e },
        _ => e,
    }
}

fn call_failed(e: CallError) -> ModelError {
    match &e {
        CallError::Api(a) => {
            let error = failed_with(a.kind(), &e);
            // As `Http` has it: at a fault of its own, the service may have been at work already, unless it was too busy to begin.
            let unread = error.kind != ErrorKind::Service || matches!(a.kind(), ApiErrorKind::ServiceUnavailable | ApiErrorKind::Overloaded);
            ModelError { retry_after: a.retry_after(), unread, ..error }
        }
        CallError::Timeout(_) | CallError::Connection(_) => failed(ErrorKind::Connection, &e),
        _ => failed(ErrorKind::Rejected, &e),
    }
}

fn stream_failed(e: StreamError) -> ModelError {
    match &e {
        StreamError::Event(a) => ModelError { retry_after: a.retry_after(), ..failed_with(a.kind(), &e) },
        StreamError::Timeout(_) | StreamError::Connection(_) => failed(ErrorKind::Connection, &e),
        _ => failed(ErrorKind::Service, &e),
    }
}

/// Under the switch for local models only, this is never asked, whatever the list of the user says.
fn refused() -> Option<ModelError> {
    let why = "Nothing was sent, since only local models may be used here, and Claude through its own API is none. Only the user can change that.";
    LocalOnly::now().map(|_| ModelError::new(ErrorKind::NotAllowed, why))
}

impl Model for Claude {
    fn name(&self) -> &str {
        &self.model
    }

    fn window(&self) -> Option<u64> {
        Some(self.window)
    }

    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(Note::keeps(&self.model, async move |note| {
            if let Some(e) = refused() {
                return Err(e);
            }
            let start = Instant::now();
            let rejected = |e: serde_json::Error| failed(ErrorKind::Rejected, e);
            let (body, after) = self.body(&r);
            let adds = !self.added(&r).is_empty();
            let params: MessageCreateParams = serde_json::from_value(body).map_err(rejected)?;
            // The library would try again by itself, on top of whoever asked.
            let mut call = self.client.messages().create_stream(params).max_retries(0).read_timeout(STALL);
            if adds {
                call = call.header("anthropic-beta", TOOL_CHANGES);
            }
            // Where it really goes. This is only noted, while [`Model::address`] would let the user's list of services allow it, and the library
            // connects without that list.
            let went = Arc::new(OnceLock::new());
            let to = went.clone();
            call = call.middleware(from_fn(move |q, next| {
                let at = q.uri().scheme_str().zip(q.uri().authority()).map(|(s, a)| format!("{s}://{a}"));
                let _ = at.map(|a| to.set(a));
                next.run(q)
            }));
            if note.is_on() {
                let note = note.clone();
                call = call.middleware(from_fn(move |q, next| async move {
                    let body = q.body().as_bytes().map(|b| &b[..]).unwrap_or_default();
                    note.sent(q.method().as_str(), &q.uri().to_string(), q.headers(), body, std::iter::empty());
                    next.run(q).await
                }));
            }
            if let Some(asker) = Asker::now().filter(|a| a.wire.is_some()) {
                call = call.middleware(from_fn(move |q, next| {
                    let size = q.body().as_bytes().map_or(0, |b| b.len());
                    let mut open = Open::to_model(asker.clone(), q.method().as_str(), &q.uri().to_string(), size);
                    async move {
                        let answer = next.run(q).await?;
                        open.iter_mut().for_each(|o| o.answered(answer.status().as_u16()));
                        let mut hears = move |b: &[u8]| open.iter_mut().for_each(|o| o.hears(b));
                        let body = |b: Body| b.into_stream().inspect(move |piece| piece.iter().for_each(|b| hears(b)));
                        Ok(answer.map(|b| Body::from_stream(body(b))))
                    }
                }));
            }
            let mut stream = call.accumulate().await.map_err(call_failed)?;
            let mut first = None;
            while let Some(event) = stream.try_next().await.map_err(stream_failed)? {
                if matches!(event.kind(), "content_block_start" | "content_block_delta") {
                    first.get_or_insert_with(|| start.elapsed());
                }
                if let Some(t) = event.text_delta() {
                    note.hears(t);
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
            let full = matches!(m.stop_reason, Some(StopReason::ModelContextWindowExceeded));
            let count = |n: Option<i64>| n.unwrap_or(0).max(0) as u64;
            let usage = Usage {
                input: count(Some(m.usage.input_tokens)) + count(m.usage.cache_creation_input_tokens)
                    + count(m.usage.cache_read_input_tokens),
                cached: m.usage.cache_read_input_tokens.map(|n| count(Some(n))),
                output: count(Some(m.usage.output_tokens)),
            };
            let text = m.text();
            let mut message = serde_json::to_value(MessageParam::from(m)).map_err(rejected)?;
            // With the blank text taken out, nothing may be left.
            if message["content"].as_array().is_some_and(Vec::is_empty) {
                message = assistant(Vec::new());
            }
            let value = json!({"after": after, "message": message});
            let native = Some(Native { format: FORMAT.into(), model: self.model.clone(), value });
            Ok(Reply { text, calls, stop, usage, speed: None, first, native, full, by: Some(Giver { model: self.model.clone(), local: false, service: went.get().cloned(), given: None }) })
        }))
    }
}
