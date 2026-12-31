//! The internal message format. Each connection translates it for one kind of service.

#[cfg(feature = "claude")]
pub mod claude;
pub mod http;
pub mod ollama;

use crate::local::LocalOnly;
use crate::record::Counts;
use crate::requests::Requests;
use crate::tools::{Image, Spec};
use crate::wire::Wire;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;
use std::future::Future;
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// One tool call by the model. `input` is an object, or a string holding what was sent if that was not valid JSON.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub input: Value,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ToolResult {
    pub id: String,
    pub text: String,
    pub error: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<Image>,
    /// Tools that this call added to the request. It names each only where it first came. A service that can add tools in
    /// the middle of a conversation gets them there, so that what came before stays in its cache.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loaded: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum Message {
    User(String),
    Assistant(Reply),
    Results(Vec<ToolResult>),
    /// From the harness, such as news about a background task. It may hold text by others, so it never counts as the
    /// user's word.
    Note(String),
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub enum Stop {
    #[default]
    Done,
    Tools,
    MaxTokens,
    Refused(String),
}

/// `input` counts all input tokens, and `cached` the part of them that was read from a cache. `None` if the service did not
/// say, which is not the same as nothing.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(from = "SavedUsage", into = "SavedUsage")]
pub struct Usage {
    pub input: u64,
    pub cached: Option<u64>,
    pub output: u64,
}

/// How it stands in a file. Builds from before `cached` could be not known take nothing but a number there, and two builds can use
/// the same folder. So a 0 with a mark beside it, which they pass over, stands for what the service did not say.
#[derive(Deserialize, Serialize)]
struct SavedUsage {
    input: u64,
    #[serde(default)]
    cached: Option<u64>,
    output: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    cache_not_told: bool,
}

impl From<SavedUsage> for Usage {
    fn from(s: SavedUsage) -> Usage {
        Usage { input: s.input, cached: s.cached.filter(|_| !s.cache_not_told), output: s.output }
    }
}

impl From<Usage> for SavedUsage {
    fn from(u: Usage) -> SavedUsage {
        SavedUsage { input: u.input, cached: Some(u.cached.unwrap_or(0)), output: u.output, cache_not_told: u.cached.is_none() }
    }
}

/// What the server itself measured while it made a reply. Nothing here comes from the clock of the harness, whose times also
/// hold the way to the server and the wait for its turn.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Speed {
    /// Tokens of the input that were read, without those from a cache, and the milliseconds that took.
    pub read: u64,
    pub read_ms: f64,
    /// Tokens that were written, and the milliseconds that took.
    pub wrote: u64,
    pub wrote_ms: f64,
    /// Tokens that were guessed ahead, and how many of them were right. `None` if the server guessed none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drafted: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted: Option<u64>,
}

impl Speed {
    /// Tokens read in a second. `None` if there were none to read, as when all came from the cache.
    pub fn reads(&self) -> Option<f64> {
        rate(self.read, self.read_ms)
    }

    /// Tokens written in a second.
    pub fn writes(&self) -> Option<f64> {
        rate(self.wrote, self.wrote_ms)
    }
}

fn rate(tokens: u64, ms: f64) -> Option<f64> {
    (tokens > 0 && ms > 0.0).then(|| tokens as f64 * 1000.0 / ms)
}

/// The reply as the service sent it. It goes back to the same model, which may need parts that the internal format has
/// no place for, such as its reasoning. Any other model gets the text and calls.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Native {
    pub format: Cow<'static, str>,
    pub model: String,
    pub value: Value,
}

/// Which model gave a reply. Where one name stands for several models, it is the one that answered. Without a name, no model gave it: the
/// harness only repeats something, and then nothing is noted.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Giver {
    pub model: String,
    /// It ran on this computer, as far as its connection knows.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local: bool,
    /// Where its service is, if it ran elsewhere and the connection says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// The number of the instructions and tools that it had, under which the session keeps them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub given: Option<String>,
}

impl Giver {
    pub fn of(model: &dyn Model) -> Giver {
        let local = model.is_local();
        Giver { model: model.behind(), local, service: model.address().filter(|_| !local), given: None }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Reply {
    pub text: String,
    pub calls: Vec<ToolCall>,
    pub stop: Stop,
    pub usage: Usage,
    /// How fast it went, if the server says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<Speed>,
    /// How long until the first part of the reply arrived.
    pub first: Option<Duration>,
    pub native: Option<Native>,
    /// It stopped with `MaxTokens` since the model can't hold more of this conversation.
    #[serde(default)]
    pub full: bool,
    /// Who gave it. A connection leaves this out. Whoever chooses between several models says which one it was, and the harness says the
    /// rest. Replies that were saved before there was this have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Giver>,
}

impl Reply {
    /// Who gave it, if a model did.
    pub(crate) fn giver(&self) -> Option<&Giver> {
        self.by.as_ref().filter(|b| !b.model.is_empty())
    }

    /// Notes that this model gave it, unless that is known already.
    pub fn given_by(mut self, model: &dyn Model) -> Reply {
        self.by.get_or_insert_with(|| Giver::of(model));
        self
    }
}

#[derive(Clone, Copy)]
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
    /// The account has no credit left, or its quota for good. Neither the same request nor another one is of use until it is paid.
    Credit,
    RateLimit,
    /// The service did not accept the request, for example because the conversation is too long.
    Rejected,
    Connection,
    Service,
    /// The user does not want this model to be asked, see [`LocalOnly`], or not about this. Nothing was sent, so it says nothing about
    /// the request itself.
    NotAllowed,
}

#[derive(Clone, Debug)]
pub struct ModelError {
    pub kind: ErrorKind,
    pub message: String,
    /// How long the service asked to be left alone.
    pub retry_after: Option<Duration>,
    /// No model read the request, since it never got there or was turned away before. Not set where that is not sure.
    pub unread: bool,
}

impl ModelError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> ModelError {
        ModelError { kind, message: message.into(), retry_after: None, unread: false }
    }

    /// Whether the same request may succeed later. What the service rejects for good stays rejected.
    pub fn may_pass(&self) -> bool {
        matches!(self.kind, ErrorKind::RateLimit | ErrorKind::Connection | ErrorKind::Service)
    }
}

impl std::fmt::Display for ModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for ModelError {}

/// Gets the text of a reply piece by piece as it arrives.
pub type Heard<'a> = dyn FnMut(&str) + Send + 'a;

/// A connection to a model. It asks once: whoever uses it decides whether to ask again, see [`retry`](crate::retry).
pub trait Model: Send + Sync {
    fn name(&self) -> &str;

    /// The name of the model that answers now, for one that passes requests on to another.
    fn behind(&self) -> String {
        self.name().into()
    }

    /// How many tokens the model can hold, with its reply. `None` if that is not known.
    fn window(&self) -> Option<u64> {
        None
    }

    /// Whether it runs on this computer, as far as that is known. One that passes requests on says what the other says.
    fn is_local(&self) -> bool {
        false
    }

    /// Where its service is, for one on another computer that can be [listed](crate::local::LocalOnly) by the user. One that passes
    /// requests on says what the other says. Only a connection that keeps to [`LocalOnly::now`] by itself may say this.
    fn address(&self) -> Option<String> {
        None
    }

    /// The same model for this part, if that makes a difference to it. A session asks it when an `agent.toml` names a model for one, since
    /// whoever put it into [`Config::models`](crate::session::Config::models) could not know what it will do.
    fn taking(&self, _part: Part) -> Option<Arc<dyn Model>> {
        None
    }

    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>>;
}

/// What a model does in a session.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    /// It talks to the user.
    Talks,
    /// It judges calls before they run.
    Reviews,
}

tokio::task_local! {
    static ASKER: Asker;
}

/// Who asks a model, for the few connections that have to know. The model itself gets none of it.
#[derive(Clone, Debug, Default)]
pub struct Asker {
    /// The same for all requests of a session, also after a restart, and different for each session.
    pub session: Option<Arc<str>>,
    /// Someone waits for the reply, so it goes before work that can wait.
    pub urgent: bool,
    /// How many wait for it by now, for work that began without anyone. A request that stands in a line already goes first once this
    /// is not 0.
    pub awaited: Option<Arc<AtomicUsize>>,
    /// Where the request is kept as it goes out, if the user wants that.
    pub requests: Option<Requests>,
    /// Where a model that a reviewer of its own asks is counted, since the session doesn't ask that one itself.
    pub counts: Option<Counts>,
    /// What the user said about models elsewhere, which holds for all that is asked here.
    pub local: Option<LocalOnly>,
    /// Who hears of the web requests that are made here.
    pub wire: Option<Arc<dyn Wire>>,
}

impl Asker {
    /// Does this work as this one. Within work that someone waits for, it is urgent too, as with a sub-agent, and its
    /// requests are kept where those of that work are. A [`LocalOnly`] around it holds on. What it starts as tasks of their own
    /// does not count.
    pub async fn asks<T>(mut self, work: impl Future<Output = T>) -> T {
        if let Some(outer) = Asker::now() {
            self.urgent |= outer.urgent;
            self.awaited = self.awaited.or(outer.awaited);
            self.requests = self.requests.or(outer.requests);
            self.counts = self.counts.or(outer.counts);
            self.wire = self.wire.or(outer.wire);
            self.local = match (outer.local, self.local) {
                (Some(a), Some(b)) => Some(a.and(&b)),
                (a, b) => a.or(b),
            };
        }
        ASKER.scope(self, work).await
    }

    /// For work that starts beside this and may go on after it, and that nobody waits for, such as a second reviewer. Its requests
    /// are kept where those of this work are, and count under this name. It is held to the same switch for local models only.
    pub fn beside(role: &str) -> Asker {
        let now = Asker::now().unwrap_or_default();
        Asker { requests: now.requests, counts: now.counts.map(|c| c.named(role)), local: now.local, wire: now.wire, ..Asker::default() }
    }

    /// Whether someone waits for the reply, at this moment.
    pub fn is_urgent(&self) -> bool {
        self.urgent || self.awaited.as_ref().is_some_and(|n| n.load(Ordering::SeqCst) > 0)
    }

    pub fn now() -> Option<Asker> {
        ASKER.try_with(Clone::clone).ok()
    }
}

/// What a service gets as the ID of a session. The session can't be found by it, and it does not tell when it began.
fn session_id(session: &str) -> String {
    format!("ses_{:016x}", crate::guard::stamp(session.as_bytes()))
}

/// The id of a call, or a new one if the service gave none. Ids must differ within a conversation, not only within one reply, and
/// a saved one can go on in another run of the program.
fn or_made_up(id: String) -> String {
    static RUN: OnceLock<u64> = OnceLock::new();
    static NUMBER: AtomicU64 = AtomicU64::new(0);
    if !id.is_empty() {
        return id;
    }
    let run = RUN.get_or_init(|| RandomState::new().hash_one("run")) >> 32;
    format!("call_misan_{run:08x}_{}", NUMBER.fetch_add(1, Ordering::Relaxed))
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

/// Whether a service says that its model can't see pictures. Not every one rejects such a request: llama-server calls it
/// an error of its own.
pub(crate) fn says_no_pictures(message: &str) -> bool {
    let m = message.to_lowercase();
    let said =
        ["image input is not supported", "required for image input", "does not support image", "not a multimodal model"];
    said.iter().any(|w| m.contains(w))
}

/// Whether a service says that the account can't pay, where its status means something else as well: OpenAI has the one for too many
/// requests, and Claude the one for a wrong request.
pub(crate) fn says_no_credit(message: &str) -> bool {
    let m = message.to_lowercase();
    ["\"insufficient_quota\"", "credit balance is too low"].iter().any(|w| m.contains(w))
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Two builds can use one folder, and the older one stops at anything but a number.
    #[test]
    fn a_cache_that_is_not_known_is_saved_so_that_older_builds_can_read_it() {
        #[derive(Deserialize)]
        struct Older {
            cached: u64,
        }
        for cached in [None, Some(0), Some(7)] {
            let usage = Usage { input: 9, cached, output: 1 };
            let text = serde_json::to_string(&usage).unwrap();
            assert_eq!(serde_json::from_str::<Older>(&text).unwrap().cached, cached.unwrap_or(0));
            assert_eq!(serde_json::from_str::<Usage>(&text).unwrap(), usage);
        }
        // As builds in between wrote it.
        let read = |text: &str| serde_json::from_str::<Usage>(text).unwrap().cached;
        assert_eq!((read(r#"{"input":9,"cached":null,"output":1}"#), read(r#"{"input":9,"cached":3,"output":1}"#)), (None, Some(3)));
    }

    #[test]
    fn what_servers_say_of_pictures_is_known() {
        // llama-server, Ollama, LM Studio and vLLM.
        for said in [
            "image input is not supported - hint: if this is unexpected, you may need to provide the mmproj",
            "this model is missing data required for image input",
            "Model does not support images. Please use a model that does.",
            "qwen is not a multimodal model",
        ] {
            assert!(super::says_no_pictures(said), "{said}");
        }
        assert!(!super::says_no_pictures("the image is too large"));
    }
}
