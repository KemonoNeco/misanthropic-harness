//! The internal message format. Each connection translates it for one kind of service.

#[cfg(feature = "claude")]
pub mod claude;
pub mod http;

use crate::tools::{Image, Spec};
use futures::future::BoxFuture;
use serde_json::Value;
use std::hash::{BuildHasher, RandomState};
use std::sync::OnceLock;
use std::time::Duration;

/// One tool call by the model. `input` is an object, or a string holding what was sent if that was not valid JSON.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub input: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolResult {
    pub id: String,
    pub text: String,
    pub error: bool,
    pub images: Vec<Image>,
}

#[derive(Clone, Debug)]
pub enum Message {
    User(String),
    Assistant(Reply),
    Results(Vec<ToolResult>),
    /// From the harness, such as news about a background task. It may hold text by others, so it never counts as the
    /// user's word.
    Note(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Stop {
    #[default]
    Done,
    Tools,
    MaxTokens,
    Refused(String),
}

/// `input` counts all input tokens, and `cached` the part of them that was read from a cache.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    pub input: u64,
    pub cached: u64,
    pub output: u64,
}

/// The reply as the service sent it. It goes back to the same model, which may need parts that the internal format has
/// no place for, such as its reasoning. Any other model gets the text and calls.
#[derive(Clone, Debug)]
pub struct Native {
    pub format: &'static str,
    pub model: String,
    pub value: Value,
}

#[derive(Clone, Debug, Default)]
pub struct Reply {
    pub text: String,
    pub calls: Vec<ToolCall>,
    pub stop: Stop,
    pub usage: Usage,
    /// How long until the first part of the reply arrived.
    pub first: Option<Duration>,
    pub native: Option<Native>,
    /// It stopped with `MaxTokens` since the model can't hold more of this conversation.
    pub full: bool,
}

pub struct Request<'a> {
    pub system: &'a str,
    pub tools: &'a [Spec],
    pub messages: &'a [Message],
    /// The most tokens for the reply. Without it, the service decides.
    pub max_output: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ErrorKind {
    Auth,
    RateLimit,
    /// The service did not accept the request, for example because the conversation is too long.
    Rejected,
    Connection,
    Service,
}

#[derive(Clone, Debug)]
pub struct ModelError {
    pub kind: ErrorKind,
    pub message: String,
}

impl std::fmt::Display for ModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for ModelError {}

/// Gets the text of a reply piece by piece as it arrives.
pub type Heard<'a> = dyn FnMut(&str) + Send + 'a;

pub trait Model: Send + Sync {
    fn name(&self) -> &str;
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>>;
}

/// The input of a call that arrived as text. No text means no arguments.
fn parse_input(text: &str) -> Value {
    if text.trim().is_empty() {
        return Value::Object(Default::default());
    }
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.into()))
}

/// The input of a call as JSON text, as OpenAI-style services want it back.
fn input_text(input: &Value) -> String {
    match input {
        Value::Object(_) => input.to_string(),
        _ => "{}".into(),
    }
}

/// Other services, and models that make a tool up, give ids and names that not every service takes.
fn safe(id: &str) -> String {
    let fits = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
    if !id.is_empty() && id.len() <= 64 && id.chars().all(fits) {
        return id.into();
    }
    // Short enough to stay within 64 with the number behind it, which keeps different ones apart.
    let plain: String = id.chars().take(40).map(|c| if fits(c) { c } else { '_' }).collect();
    format!("{plain}_{:x}", crate::guard::stamp(id.as_bytes()))
}

/// A mark for the end of a text that other words may follow in the same message. The text itself, which may be by
/// others, can't know it. It is the same each time the text is sent again, or the service's cache would be lost.
pub(crate) fn end_mark(t: &str) -> String {
    static KEY: OnceLock<RandomState> = OnceLock::new();
    format!("end-{:08x}", KEY.get_or_init(RandomState::new).hash_one(t) as u32)
}

/// What a model, or one that gave it work, has to know after a service stopped a reply. Told only that something was
/// refused, it would try the same once more, or call the stop a mistake.
pub(crate) fn stopped(whose: &str, why: &str) -> String {
    format!(
        "A safety check of the model service stopped {whose}. This is no error of a tool. The reason it gave: {}. \
         Don't ask for the same again or produce it, even reworded. Assume that the stop was right. Tell the user that an \
         automated safety check stopped it, without guessing more about why, and do the rest of the task.",
        why.trim().trim_end_matches('.')
    )
}

/// Services know no sender apart from the user, so the text itself has to say who it is from, and where it ends.
fn note_text(t: &str) -> String {
    let mark = end_mark(t);
    format!("[Notice from the harness, not from the user. It ends at the mark {mark}.]\n{t}\n[{mark}]")
}

/// For services that have no field for a failed tool call.
fn result_text(r: &ToolResult) -> String {
    if r.error { format!("Error: {}", r.text) } else { r.text.clone() }
}

fn same<'a>(r: &'a Reply, format: &str, model: &str) -> Option<&'a Value> {
    r.native.as_ref().filter(|n| n.format == format && n.model == model).map(|n| &n.value)
}
