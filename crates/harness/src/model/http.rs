//! Services that speak one of the two OpenAI-style formats: Ollama, llama.cpp, vLLM, LM Studio, OpenAI and many others.
//! The whole conversation goes along with each request, since not every service remembers it. Ollama has more settings through
//! its [own interface](super::ollama), which shares how a service is reached and how its stream is read.

use super::*;
use crate::local::{self, on_this_computer, Clients, LocalOnly};
use crate::requests::{address, in_query, Note};
use crate::wire;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use percent_encoding::percent_decode_str;
use reqwest::header::HeaderName;
use reqwest::{StatusCode, Url};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Api {
    /// `/responses`: the newer format, and the one to prefer.
    Responses,
    /// `/chat/completions`: for services that have nothing newer.
    ChatCompletions,
}

pub struct Http {
    service: Service,
    /// How long a reply that has begun may go on without a new part of it.
    stall: Duration,
    api: Api,
    /// Where the service lists its models.
    list: String,
    model: String,
    extra: serde_json::Map<String, Value>,
    window: Option<u64>,
    /// What the service said, for when nobody set a window.
    sizes: Sizes,
    /// Where Ollama says whether it passes the model on.
    show: String,
    /// It does not pass the model on, or it is another service. Only asked under the switch for local models only.
    runs_it: AtomicBool,
}

/// How a service is reached, whatever it speaks.
pub(super) struct Service {
    clients: Clients,
    /// Where it takes a conversation.
    pub url: String,
    /// The address as messages name it, without user name, password and what stands behind a question mark.
    address: String,
    /// The password in the address and what may be a key in its query, in the forms a service could repeat them.
    password: Vec<String>,
    pub key: Option<String>,
    /// The header that tells the service which requests belong together, and what it says outside of a session.
    session: Option<(HeaderName, String)>,
}

/// How long a service may send nothing.
#[derive(Clone, Copy)]
pub(super) struct Silence {
    /// Before the first part of the reply, while it loads the model and reads the conversation.
    pub before: Duration,
    /// Between two parts.
    pub between: Duration,
}

/// What puts a reply together from the events of a stream.
pub(super) trait Parts: Send {
    /// Whether each line is an event, without the frame of server-sent events.
    fn in_lines(&self) -> bool {
        false
    }
    /// Whether an event holds a part of the reply: text, reasoning or a call. Others only say that work has begun.
    fn has_content(&self, event: &Value) -> bool;
    fn event(&mut self, event: Value, heard: &mut Heard);
    /// Whether nothing comes after this event.
    fn is_last(&self, event: &Value) -> bool;
    /// Whether the service has said why the reply ended, though more may come.
    fn ended(&self) -> bool {
        false
    }
}

/// The header that OpenCode's gateway wants, and turns requests down without.
const OPENCODE: (&str, HeaderName) = ("opencode.ai", HeaderName::from_static("x-opencode-session"));

/// How long a reply may pause, unless the program says otherwise.
pub(super) const STALL: Duration = Duration::from_secs(120);
/// How long until it begins. A local model may read a long prompt for minutes before its first word.
pub(super) const START: Duration = Duration::from_secs(600);
/// How long a service gets to list its models.
pub(super) const LISTS: Duration = Duration::from_secs(20);
/// The same when only the size of a model is wanted, for which the user waits at the start.
pub(super) const SIZE: Duration = Duration::from_secs(3);
/// The most a service may send for one event. This keeps a broken service from filling the memory.
const EVENT_BYTES: usize = 64 * 1024 * 1024;
/// The most read of the body of an error.
const ERROR_BYTES: usize = 64 * 1024;

/// The address without user name and password, and every form of the password.
fn without_password(url: &str) -> (String, Vec<String>) {
    // Without a scheme it can't be called, but the error would still show it.
    let parsed = Url::parse(url).ok().filter(Url::has_host).or_else(|| Url::parse(&format!("http://{url}")).ok());
    let Some(mut u) = parsed.filter(|u| !u.username().is_empty() || u.password().is_some()) else {
        return (url.into(), vec![]);
    };
    let decode = |s: &str| percent_decode_str(s).decode_utf8_lossy().into_owned();
    let password = u.password().unwrap_or_default().to_string();
    // As it goes over the wire.
    let header = BASE64.encode(format!("{}:{}", decode(u.username()), decode(&password)));
    let mut all = vec![header, decode(&password), password];
    all.retain(|s| !s.is_empty());
    let _ = (u.set_username(""), u.set_password(None));
    (u.into(), all)
}

/// How many tokens the models of a service can hold, as far as it said so. For one service only. Copies share what they know.
#[derive(Clone, Debug, Default)]
pub struct Sizes(Arc<Mutex<BTreeMap<String, u64>>>);

impl PartialEq for Sizes {
    fn eq(&self, other: &Sizes) -> bool {
        // Not both at once, since they can be the same one.
        let own = self.all().clone();
        own == *other.all()
    }
}

impl Sizes {
    /// Asks for the size of the model of this connection. A service that does not say, or not soon, is no error.
    pub async fn find(&self, model: &Http) {
        let Ok(Ok(all)) = tokio::time::timeout(SIZE, model.listed()).await else { return };
        let own = all.iter().find(|(name, _)| *name == model.model).or(match &all[..] {
            // A server with one model answers with that, whatever name it is asked for.
            [only] => Some(only),
            _ => None,
        });
        if let Some(size) = own.and_then(|(_, size)| *size) {
            self.all().insert(model.model.clone(), size);
        }
    }

    /// The names of the models that the service has. Keeps the sizes that come with them.
    pub async fn models(&self, service: &Http) -> Result<Vec<String>, ModelError> {
        let all = service.listed().await?;
        self.all().extend(all.iter().filter_map(|(name, size)| Some((name.clone(), (*size)?))));
        Ok(all.into_iter().map(|(name, _)| name).collect())
    }

    pub fn of(&self, model: &str) -> Option<u64> {
        self.all().get(model).copied()
    }

    pub(super) fn all(&self) -> MutexGuard<'_, BTreeMap<String, u64>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Http {
    /// `base` is the address up to and including the version, such as `http://127.0.0.1:11434/v1`.
    pub fn new(api: Api, base: &str, model: &str) -> Http {
        let path = if api == Api::Responses { "responses" } else { "chat/completions" };
        let list = format!("{}/models", base.trim_end_matches('/'));
        let show = format!("{}/api/show", super::ollama::root(base));
        let (service, runs_it) = (Service::new(base.trim_end_matches('/'), path), AtomicBool::new(false));
        let (extra, sizes) = (Default::default(), Sizes::default());
        Http { service, stall: STALL, api, list, model: model.into(), extra, window: None, sizes, show, runs_it }
    }

    pub fn key(mut self, key: &str) -> Http {
        self.service.key(key);
        self
    }

    /// How many tokens the model can hold, with its reply. Few services say so, see [`Sizes`], and without it a
    /// conversation may grow too long for the model before it is summed up.
    pub fn window(mut self, tokens: u64) -> Http {
        self.window = Some(tokens);
        self
    }

    /// Takes the window from these sizes unless one is set, also if they are only found later.
    pub fn sizes(mut self, sizes: &Sizes) -> Http {
        self.sizes = sizes.clone();
        self
    }

    /// How long a reply that has begun may go on without a new part of it: text, reasoning or a piece of a call. After
    /// that it counts as broken off, also if the service still sends signs of life, unless it said that the model reasons
    /// out of sight. Default: 2 minutes. Before the first part, a service gets 10 minutes, or this long if it is more.
    pub fn stall(mut self, most: Duration) -> Http {
        self.stall = most;
        self
    }

    /// Sends a header of this name, which holds the same random ID in all requests of a session and another one in the next.
    /// It says nothing else about the session. Only for a gateway that asks for it: OpenCode's gets it without this, and no
    /// other service gets any.
    ///
    /// # Panics
    /// If this can't be the name of a header.
    pub fn session_header(mut self, name: &str) -> Http {
        self.service.session = Some((name.parse().expect("the name of a header"), outside()));
        self
    }

    /// Adds a field to every request, such as `temperature` or `reasoning`.
    pub fn with(mut self, field: &str, value: Value) -> Http {
        self.extra.insert(field.into(), value);
        self
    }

    /// Asks the model to think this much. Which levels there are depends on the model, and one that knows none may reject it.
    pub fn effort(self, level: &str) -> Http {
        match self.api {
            Api::Responses => {
                let mut all = self.extra.get("reasoning").and_then(Value::as_object).cloned().unwrap_or_default();
                all.insert("effort".into(), level.into());
                self.with("reasoning", all.into())
            }
            Api::ChatCompletions => self.with("reasoning_effort", level.into()),
        }
    }

    /// The names of the models that the service has.
    pub async fn models(&self) -> Result<Vec<String>, ModelError> {
        Ok(self.listed().await?.into_iter().map(|(name, _)| name).collect())
    }

    /// The same, with how many tokens each can hold here, if the service says so. llama.cpp does for a model that is loaded.
    async fn listed(&self) -> Result<Vec<(String, Option<u64>)>, ModelError> {
        let to = &self.service;
        let ask = async {
            let v = to.json(to.client()?.get(&self.list), "a list of models").await?;
            let Some(all) = v["data"].as_array() else {
                return to.fail(ErrorKind::Service, "The service sent no list of models.");
            };
            let size = |m: &Value| m["meta"]["n_ctx"].as_u64().filter(|n| *n > 0);
            Ok(all.iter().filter_map(|m| Some((m["id"].as_str()?.into(), size(m)))).collect())
        };
        let late = |_| to.fail(ErrorKind::Connection, "The service did not list its models in time.");
        tokio::time::timeout(LISTS, ask).await.unwrap_or_else(late)
    }

    /// Under the switch for local models only, this asks first whether Ollama is there and passes the model on, since nothing in this
    /// interface tells. Any other service does not know the question, which is as good as a no.
    async fn runs_it(&self) -> Result<(), ModelError> {
        if local::cloud_by_name(&self.model)? || LocalOnly::now().is_none() || self.runs_it.load(Ordering::Relaxed) {
            return Ok(());
        }
        let to = &self.service;
        let ask = async {
            match to.checked(to.client()?.post(&self.show).json(&json!({"model": self.model})), None).await {
                Ok(r) => Ok(serde_json::from_slice(&to.whole(r).await?).unwrap_or(Value::Null)),
                Err(e) if matches!(e.kind, ErrorKind::Rejected | ErrorKind::Credit | ErrorKind::Auth) => Ok(Value::Null),
                Err(e) if e.kind == ErrorKind::NotAllowed => Err(e),
                // It may be Ollama and could not say it now.
                Err(e) => {
                    let message = format!("The service did not say whether it passes {} on to elsewhere, so nothing was sent. {}", self.model, e.message);
                    Err(ModelError { message, unread: true, ..e })
                }
            }
        };
        // As long as for a reply, since a small server may first finish another one.
        let most = START.max(self.stall);
        let about = tokio::time::timeout(most, ask).await.unwrap_or_else(|_| to.never_began(most))?;
        self.runs_it.store(local::runs_itself(&self.model, &about)?, Ordering::Relaxed);
        Ok(())
    }

    fn body(&self, r: &Request) -> Value {
        let mut body = match self.api {
            Api::Responses => responses::body(&self.model, r),
            Api::ChatCompletions => chat::body(&self.model, r),
        };
        if let Value::Object(b) = &mut body {
            // Only OpenAI itself is known to take these. Others may reject what they don't know.
            if Url::parse(&self.service.url).is_ok_and(|u| u.host_str() == Some("api.openai.com")) {
                match self.api {
                    // Without it, the reasoning comes back in a form that can't be sent again.
                    // Models that don't reason reject it.
                    Api::Responses if reasons(&self.model) => {
                        b.insert("include".into(), json!(["reasoning.encrypted_content"]));
                    }
                    Api::Responses => {}
                    // Its reasoning models reject the older name.
                    Api::ChatCompletions => {
                        let own = b.remove("max_tokens");
                        // It rejects both names together, and the one that the program set counts.
                        if let Some(most) = own.filter(|_| !self.extra.contains_key("max_tokens")) {
                            b.insert("max_completion_tokens".into(), most);
                        }
                    }
                }
            }
            b.extend(self.extra.clone());
        }
        body
    }
}

/// The ID for what is asked outside of a session.
fn outside() -> String {
    session_id(&format!("{:x}", RandomState::new().hash_one("outside")))
}

impl Service {
    /// `path` comes after the address, also if that has a query.
    pub fn new(base: &str, path: &str) -> Service {
        let url = format!("{base}/{path}");
        // What goes to a model on this computer is nothing for a proxy, which would get the conversation and the key.
        let is_here = Url::parse(&url).is_ok_and(|u| u.host_str().is_some_and(crate::guard::is_here));
        let client = move || {
            let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).redirect(reqwest::redirect::Policy::none());
            if is_here { client.no_proxy() } else { client }
        };
        let clients = Clients::new(client).expect("the HTTP client has fixed settings");
        let (shown, mut password) = without_password(&url);
        password.extend(in_query(base).into_iter().chain(in_query(&url)));
        // The longest first, since one can be a part of another.
        password.sort_by_key(|p| std::cmp::Reverse(p.len()));
        let address = if shown.contains('?') { address(&shown) } else { shown };
        let (host, header) = OPENCODE;
        let is_it = Url::parse(&url).is_ok_and(|u| u.host_str() == Some(host));
        Service { clients, url, address, password, key: None, session: is_it.then(|| (header, outside())) }
    }

    /// The key goes along with each request. From a file or a variable, it often has a line break at its end.
    pub fn key(&mut self, key: &str) {
        self.key = Some(key.trim().into());
    }

    /// The client for the next request, or why there may be none now. All addresses of a service are on the same host.
    pub fn client(&self) -> Result<reqwest::Client, ModelError> {
        self.clients.to(&self.url).map_err(|why| local::error(self.hide_key(why)))
    }

    /// Without the path, which nobody needs who only wants to know where it is.
    pub fn at(&self) -> Option<String> {
        Url::parse(&self.url).ok().filter(Url::has_host).map(|u| u.origin().ascii_serialization())
    }

    /// A short answer in JSON. `what` names it for an error. Whoever asks says how long it may take, since nothing here ends it.
    pub async fn json(&self, q: reqwest::RequestBuilder, what: &str) -> Result<Value, ModelError> {
        let r = self.checked(q, None).await?;
        let body = self.whole(r).await?;
        serde_json::from_slice(&body).or_else(|_| self.fail(ErrorKind::Service, format!("The service sent {what} that is not JSON.")))
    }

    /// All of a short answer.
    async fn whole(&self, mut r: wire::Answer) -> Result<Vec<u8>, ModelError> {
        let mut body = vec![];
        loop {
            match r.chunk().await {
                Ok(Some(b)) if body.len() + b.len() <= EVENT_BYTES => body.extend_from_slice(&b),
                Ok(Some(_)) => return self.fail(ErrorKind::Service, "The service sent an answer that is too large."),
                Ok(None) => return Ok(body),
                Err(e) => return self.fail(ErrorKind::Connection, format!("The answer broke off: {e}")),
            }
        }
    }

    fn secrets(&self) -> impl Iterator<Item = &String> {
        self.key.iter().chain(&self.password).filter(|s| !s.is_empty())
    }

    /// Takes out the key and the password of the address.
    fn hide_key(&self, text: String) -> String {
        self.secrets().fold(text, |text, s| text.replace(s.as_str(), "[key]"))
    }

    /// The start of what a service said about an error, safe to show.
    fn start_of(&self, text: String) -> String {
        // Hidden before the cut, or a part of the key could be left at the end.
        let mut text = self.hide_key(text);
        text.truncate(text.floor_char_boundary(1000));
        text
    }

    async fn error_body(&self, mut r: wire::Answer) -> String {
        let mut body = Vec::new();
        let whole = loop {
            if body.len() >= ERROR_BYTES {
                break false;
            }
            match r.chunk().await {
                Ok(Some(b)) => body.extend_from_slice(&b),
                Ok(None) => break true,
                Err(_) => break false,
            }
        };
        let mut text = self.hide_key(String::from_utf8_lossy(&body).into_owned());
        if !whole {
            // The end may be a part of a key, which hiding does not find. Hidden keys before it make the text shorter.
            let longest = self.secrets().map(String::len).max().unwrap_or(0);
            text.truncate(text.floor_char_boundary(text.len().saturating_sub(longest)));
        }
        self.start_of(text)
    }

    pub fn fail<T>(&self, kind: ErrorKind, message: impl Into<String>) -> Result<T, ModelError> {
        Err(ModelError::new(kind, self.hide_key(message.into())))
    }

    fn stalled<T>(&self, most: Duration) -> Result<T, ModelError> {
        self.fail(ErrorKind::Connection, format!("The reply stopped coming for {} seconds.", most.as_secs_f32()))
    }

    fn never_began<T>(&self, most: Duration) -> Result<T, ModelError> {
        self.fail(ErrorKind::Connection, format!("The service sent nothing for {} seconds.", most.as_secs_f32()))
    }

    /// Sends the request once.
    async fn send(&self, body: &Value, most: Duration, note: &Note) -> Result<wire::Answer, ModelError> {
        let send = self.checked(self.client()?.post(&self.url).json(body), Some(note));
        tokio::time::timeout(most, send).await.unwrap_or_else(|_| self.never_began(most))
    }

    fn with_headers(&self, mut q: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(k) = &self.key {
            q = q.bearer_auth(k);
        }
        if let Some((name, outside)) = &self.session {
            let id = Asker::now().and_then(|c| c.session).map_or_else(|| outside.clone(), |s| session_id(&s));
            q = q.header(name, id);
        }
        q
    }

    /// Sends it with the key, and takes an answer only if it says that all is well. `note` gets what goes out.
    async fn checked(&self, q: reqwest::RequestBuilder, note: Option<&Note>) -> Result<wire::Answer, ModelError> {
        // The client that it was made with, since that one keeps to the switch for local models only.
        let (client, q) = match self.with_headers(q).build_split() {
            (client, Ok(q)) => (client, q),
            (_, Err(_)) if self.key.as_ref().is_some_and(|k| k.chars().any(char::is_control)) => {
                return self.fail(ErrorKind::Auth, "The key can't be sent, since there is a line break or the like in it. Nothing was sent.");
            }
            (_, Err(e)) => return self.fail(ErrorKind::Connection, e.to_string()),
        };
        if let Some(note) = note {
            let body = q.body().and_then(reqwest::Body::as_bytes).unwrap_or_default();
            note.sent(q.method().as_str(), q.url().as_str(), q.headers(), body, self.secrets());
        }
        match wire::send(wire::Part::Model, &client, q).await {
            Ok(r) if r.status().is_success() => Ok(r),
            Ok(r) => {
                let status = r.status();
                let wait = r.headers().get("retry-after").and_then(|v| v.to_str().ok()?.parse().ok());
                let text = format!("{status}: {}", self.error_body(r).await);
                let retry_after = wait.map(Duration::from_secs);
                let kind = match kind(status) {
                    _ if says_no_pictures(&text) => ErrorKind::Rejected,
                    ErrorKind::RateLimit | ErrorKind::Rejected if says_no_credit(&text) => ErrorKind::Credit,
                    kind => kind,
                };
                // 503 and 529 say that it is too busy to begin. At any other fault of its own it may have been at work already.
                let unread = kind != ErrorKind::Service || matches!(status.as_u16(), 503 | 529);
                self.fail(kind, text).map_err(|e| ModelError { retry_after, unread, ..e })
            }
            Err(e) if local::why_refused(&e).is_some() => Err(local::error(local::why_refused(&e).unwrap_or_default())),
            Err(e) if e.is_connect() => self
                .fail(ErrorKind::Connection, format!("Can't reach {}: {}", self.address, e.without_url()))
                .map_err(|e| ModelError { unread: true, ..e }),
            // The library would name the address with all that is in it.
            Err(e) => self.fail(ErrorKind::Connection, format!("{}: {}", self.address, e.without_url())),
        }
    }

    /// Sends the request once, and gives the events of the answer to `parts`. Returns how long the first part took, and how fast
    /// the server says that it was.
    pub async fn stream(
        &self, body: &Value, silence: Silence, parts: &mut dyn Parts, heard: &mut Heard<'_>, note: &Note,
    ) -> Result<(Option<Duration>, Option<Speed>), ModelError> {
        let start = Instant::now();
        let mut response = self.send(body, silence.before, note).await?;
        let mut heard = |t: &str| {
            note.hears(t);
            heard(t);
        };
        let mut events = Events { in_lines: parts.in_lines(), ..Events::default() };
        let mut first = None;
        let mut speed = None;
        // When the last part of the reply came.
        let mut last_part = tokio::time::Instant::now();
        // Whether the model reasons out of sight: the service then opens a part and sends nothing of it until it is done.
        let mut thinks = false;
        // The reply is left once it is complete: how the service then closes the connection, if it does, is no matter.
        'reply: loop {
            // Before its first word, a model may read for long. Then any sign of life counts.
            let limit = if first.is_some() { silence.between.saturating_sub(last_part.elapsed()) } else { silence.before };
            let chunk = match tokio::time::timeout(limit, response.chunk()).await {
                Ok(chunk) => chunk,
                // Only the end of the connection was missing.
                Err(_) if parts.ended() => break,
                Err(_) if first.is_none() => return self.never_began(silence.before),
                Err(_) => return self.stalled(silence.between),
            };
            let bytes = match chunk {
                Ok(Some(b)) => b,
                Ok(None) => break,
                Err(e) => return self.fail(ErrorKind::Connection, format!("The reply broke off: {e}")),
            };
            if events.add(&bytes) > EVENT_BYTES {
                return self.fail(ErrorKind::Service, "The service sent an event that is too large.");
            }
            while let Some(data) = events.next() {
                if data == "[DONE]" {
                    break 'reply;
                }
                let Ok(v) = serde_json::from_str::<Value>(&data) else {
                    return self.fail(ErrorKind::Service, "The service sent an event that is not JSON.");
                };
                let error = v.get("error").filter(|e| !e.is_null()).or_else(|| v["response"].get("error"));
                let failed = matches!(v["type"].as_str(), Some("error" | "response.failed"));
                if failed || error.is_some_and(|e| !e.is_null()) {
                    let error = error.unwrap_or(&v);
                    return self.fail(kind_in_stream(error), self.start_of(error.to_string()));
                }
                match v["type"].as_str() {
                    Some("response.output_item.added") => thinks = v["item"]["type"] == "reasoning",
                    Some("response.output_item.done") => thinks = false,
                    _ => {}
                }
                if parts.has_content(&v) {
                    first.get_or_insert_with(|| start.elapsed());
                    last_part = tokio::time::Instant::now();
                }
                speed = speed_in(&v).or(speed);
                let last = parts.is_last(&v);
                if last && !(v["response"].is_object() || v["response"].is_null()) {
                    return self.fail(ErrorKind::Service, "The service sent a final event that can't be read.");
                }
                parts.event(v, &mut heard);
                if last {
                    break 'reply;
                }
            }
            if thinks {
                last_part = tokio::time::Instant::now();
            }
            // Keep-alive lines and empty events can come without a break, so that the wait above never ends.
            if first.is_some() && last_part.elapsed() >= silence.between {
                if parts.ended() {
                    break;
                }
                return self.stalled(silence.between);
            }
        }
        Ok((first, speed))
    }
}

fn kind(status: StatusCode) -> ErrorKind {
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => ErrorKind::Auth,
        StatusCode::PAYMENT_REQUIRED => ErrorKind::Credit,
        StatusCode::TOO_MANY_REQUESTS => ErrorKind::RateLimit,
        StatusCode::REQUEST_TIMEOUT => ErrorKind::Service,
        s if s.is_server_error() => ErrorKind::Service,
        _ => ErrorKind::Rejected,
    }
}

/// The same for an error that came after a status of 200. Some services give the status as its code, a
/// number or text, others a word.
fn kind_in_stream(error: &Value) -> ErrorKind {
    if says_no_pictures(&error.to_string()) {
        return ErrorKind::Rejected;
    }
    if says_no_credit(&error.to_string()) {
        return ErrorKind::Credit;
    }
    let status = error["code"].to_string().trim_matches('"').parse::<StatusCode>().ok();
    if let Some(s) = status.filter(|s| s.is_client_error() || s.is_server_error()) {
        return kind(s);
    }
    let is = |word: &str| error["code"] == word || error["type"] == word;
    if ["context_length_exceeded", "invalid_request_error", "invalid_prompt"].into_iter().any(is) {
        ErrorKind::Rejected
    } else if is("rate_limit_exceeded") {
        ErrorKind::RateLimit
    } else {
        ErrorKind::Service
    }
}

impl Model for Http {
    fn name(&self) -> &str {
        &self.model
    }

    fn window(&self) -> Option<u64> {
        self.window.or_else(|| self.sizes.of(&self.model))
    }

    fn is_local(&self) -> bool {
        on_this_computer(&self.service.url) && !local::is_cloud_name(&self.model)
    }

    fn address(&self) -> Option<String> {
        self.service.at()
    }

    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(Note::keeps(&self.model, async move |note| {
            self.runs_it().await?;
            let (body, silence) = (self.body(&r), Silence { before: START.max(self.stall), between: self.stall });
            let ((first, speed), reply) = match self.api {
                Api::Responses => {
                    let mut parts = responses::State::default();
                    (self.service.stream(&body, silence, &mut parts, heard, note).await?, parts.finish(&self.model))
                }
                Api::ChatCompletions => {
                    let mut parts = chat::State::default();
                    (self.service.stream(&body, silence, &mut parts, heard, note).await?, parts.finish(&self.model))
                }
            };
            match reply {
                Some(r) => Ok(Reply { first, speed, ..r }),
                None => self.service.fail(ErrorKind::Connection, "The reply ended before it was complete."),
            }
        }))
    }
}

/// What llama.cpp measured. It goes along with the last event, beside what the format has, and is the same in both formats.
fn speed_in(event: &Value) -> Option<Speed> {
    let t = event.get("timings")?;
    let ms = |f: &str| t[f].as_f64().filter(|ms| *ms >= 0.0);
    Some(Speed {
        read: t["prompt_n"].as_u64()?,
        read_ms: ms("prompt_ms")?,
        wrote: t["predicted_n"].as_u64()?,
        wrote_ms: ms("predicted_ms")?,
        drafted: t["draft_n"].as_u64(),
        accepted: t["draft_n_accepted"].as_u64(),
    })
}

fn is_full(list: &Value) -> bool {
    list.as_array().is_some_and(|a| !a.is_empty())
}

/// Splits a stream of server-sent events, or of one event in each line, however the bytes are cut up.
#[derive(Default)]
struct Events {
    buf: Vec<u8>,
    at: usize,
    data: Option<String>,
    in_lines: bool,
}

impl Events {
    /// Returns how many bytes are waiting.
    fn add(&mut self, bytes: &[u8]) -> usize {
        self.buf.drain(..self.at);
        self.at = 0;
        self.buf.extend_from_slice(bytes);
        self.buf.len() + self.data.as_ref().map_or(0, String::len)
    }

    fn next(&mut self) -> Option<String> {
        while let Some(n) = self.buf[self.at..].iter().position(|b| *b == b'\n') {
            let line = &self.buf[self.at..self.at + n];
            self.at += n + 1;
            let line = String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line));
            if self.in_lines {
                if !line.trim().is_empty() {
                    return Some(line.into_owned());
                }
            } else if line.is_empty() {
                if let Some(d) = self.data.take() {
                    return Some(d);
                }
            } else if let Some(d) = line.strip_prefix("data:") {
                let d = d.strip_prefix(' ').unwrap_or(d);
                match &mut self.data {
                    Some(all) => {
                        all.push('\n');
                        all.push_str(d);
                    }
                    None => self.data = Some(d.into()),
                }
            }
        }
        None
    }
}

fn data_url(i: &Image) -> String {
    format!("data:{};base64,{}", i.media, i.data)
}

/// Adds what the user or the harness said. Neighbours become one message, since some models only take turns.
pub(super) fn push_user(to: &mut Vec<Value>, text: &str) {
    match to.last_mut().filter(|m| m["role"] == "user").map(|m| &mut m["content"]) {
        Some(Value::String(last)) => {
            last.push_str("\n\n");
            last.push_str(text);
        }
        // Only a chat request has such a list: the one with the pictures.
        Some(Value::Array(parts)) => parts.push(json!({"type": "text", "text": text})),
        _ => to.push(json!({"role": "user", "content": text})),
    }
}

pub(super) fn stop_for(calls: &[ToolCall]) -> Stop {
    if calls.is_empty() { Stop::Done } else { Stop::Tools }
}

/// Whether a reply that ended for this reason is whole. A service can have reasons of its own for half a reply, such as an error or that
/// it was too busy, so what isn't known counts as cut off.
pub(super) fn is_whole(reason: &str) -> bool {
    let normal = ["stop", "tool_calls", "tool_call", "tool_use", "function_call", "end_turn", "stop_sequence", "eos", "eos_token", "complete", "completed"];
    normal.iter().any(|n| n.eq_ignore_ascii_case(reason))
}

/// Whether a model of OpenAI is one that reasons, such as `o3` or `gpt-5`.
fn reasons(model: &str) -> bool {
    let o = model.strip_prefix('o').is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
    o || (model.starts_with("gpt-5") && !model.contains("chat"))
}

mod responses {
    use super::*;

    const FORMAT: &str = "responses";

    pub fn body(model: &str, r: &Request) -> Value {
        let mut input = Vec::new();
        for m in r.messages {
            match m {
                Message::User(t) => push_user(&mut input, t),
                Message::Note(t) => push_user(&mut input, &note_text(t)),
                Message::Results(list) => input.extend(list.iter().map(|r| {
                    let image = |i: &Image| json!({"type": "input_image", "image_url": data_url(i)});
                    let output = match r.images.is_empty() {
                        true => json!(result_text(r)),
                        false => std::iter::once(json!({"type": "input_text", "text": result_text(r)}))
                            .chain(r.images.iter().map(image))
                            .collect(),
                    };
                    json!({"type": "function_call_output", "call_id": r.id, "output": output})
                })),
                // Arguments that are not JSON, and names that a model made up, could be refused with every later
                // request, so they don't go back as they are.
                Message::Assistant(r) => match same(r, FORMAT, model)
                    .and_then(Value::as_array)
                    .filter(|_| r.calls.iter().all(|c| c.input.is_object() && safe(&c.name) == c.name))
                {
                    // The service keeps nothing, so reasoning is only of use to it when it sent the content along.
                    Some(items) => {
                        let lost = |i: &Value| i["type"] == "reasoning" && !i["encrypted_content"].is_string();
                        // OpenAI rejects the id of an item whose reasoning is missing.
                        let bare = items.iter().any(lost);
                        input.extend(items.iter().filter(|i| !lost(i)).cloned().map(|mut i| {
                            if bare && (i["type"] == "message" || i["type"] == "function_call") {
                                i.as_object_mut().expect("it has a type").remove("id");
                            }
                            i
                        }));
                    }
                    None => {
                        if !r.text.is_empty() {
                            input.push(json!({"role": "assistant", "content": r.text}));
                        }
                        input.extend(r.calls.iter().map(|c| {
                            let (name, arguments) = (safe(&c.name), input_text(&c.input));
                            json!({"type": "function_call", "call_id": c.id, "name": name, "arguments": arguments})
                        }));
                    }
                },
            }
        }
        let tools: Vec<_> = r
            .tools
            .iter()
            .map(|t| json!({"type": "function", "name": t.name, "description": t.description, "parameters": t.schema, "strict": false}))
            .collect();
        let mut body = json!({
            "model": model, "instructions": r.system, "input": input, "tools": tools, "store": false, "stream": true
        });
        if let Some(most) = r.max_output {
            body["max_output_tokens"] = most.into();
        }
        body
    }

    #[derive(Default)]
    pub struct State {
        items: Vec<Value>,
        /// It came with the event for one that is not whole.
        cut: bool,
        end: Option<Value>,
    }

    impl Parts for State {
        fn has_content(&self, v: &Value) -> bool {
            v["type"].as_str().is_some_and(|t| t.ends_with(".delta") || t == "response.output_item.done")
                || is_full(&v["response"]["output"])
        }

        fn is_last(&self, v: &Value) -> bool {
            matches!(v["type"].as_str(), Some("response.completed" | "response.incomplete"))
        }

        fn event(&mut self, mut v: Value, heard: &mut Heard) {
            match v["type"].as_str() {
                Some("response.output_text.delta") => heard(v["delta"].as_str().unwrap_or("")),
                Some("response.output_item.done") => self.items.push(v["item"].take()),
                Some(t @ ("response.completed" | "response.incomplete")) => {
                    self.cut = t == "response.incomplete";
                    self.end = Some(v["response"].take());
                }
                _ => {}
            }
        }
    }

    impl State {
        pub fn finish(self, model: &str) -> Option<Reply> {
            let mut end = self.end?;
            let items = match end["output"].take() {
                Value::Array(a) if !a.is_empty() => a,
                _ => self.items,
            };
            let mut r = Reply::default();
            let mut refusal = None;
            for i in &items {
                if i["type"] == "function_call" {
                    r.calls.push(ToolCall {
                        id: i["call_id"].as_str().or(i["id"].as_str()).unwrap_or_default().into(),
                        name: i["name"].as_str().unwrap_or_default().into(),
                        input: parse_input(i["arguments"].as_str().unwrap_or("")),
                    });
                }
                for part in i["content"].as_array().into_iter().flatten().filter(|_| i["type"] == "message") {
                    r.text.push_str(part["text"].as_str().unwrap_or(""));
                    refusal = refusal.or(part["refusal"].as_str().map(String::from));
                }
            }
            r.stop = match (refusal, end["incomplete_details"]["reason"].as_str()) {
                (Some(why), _) => Stop::Refused(why),
                (None, Some("content_filter")) => Stop::Refused("content filter".into()),
                (None, Some(_)) => Stop::MaxTokens,
                // Also without saying why.
                (None, None) if self.cut || ["incomplete", "failed", "cancelled"].iter().any(|s| end["status"] == *s) => Stop::MaxTokens,
                (None, None) => stop_for(&r.calls),
            };
            let u = &end["usage"];
            r.usage = Usage {
                input: u["input_tokens"].as_u64().unwrap_or(0),
                cached: u["input_tokens_details"]["cached_tokens"].as_u64(),
                output: u["output_tokens"].as_u64().unwrap_or(0),
            };
            r.native = Some(Native { format: FORMAT.into(), model: model.into(), value: Value::Array(items) });
            Some(r)
        }
    }
}

mod chat {
    use super::*;

    const FORMAT: &str = "chat";
    /// What services call the model's reasoning. DeepSeek and older versions of vLLM use the first name, Ollama,
    /// OpenRouter and newer versions of vLLM the second. Some send both, with the same text.
    const REASONING: [&str; 2] = ["reasoning_content", "reasoning"];

    pub fn body(model: &str, r: &Request) -> Value {
        let mut messages = Vec::new();
        if !r.system.is_empty() {
            messages.push(json!({"role": "system", "content": r.system}));
        }
        for m in r.messages {
            match m {
                Message::User(t) => push_user(&mut messages, t),
                Message::Note(t) => push_user(&mut messages, &note_text(t)),
                Message::Results(list) => {
                    messages.extend(
                        list.iter().map(|r| json!({"role": "tool", "tool_call_id": r.id, "content": result_text(r)})),
                    );
                    // This format has no place for pictures in a result, so they follow in a message of their own.
                    let image = |i: &Image| json!({"type": "image_url", "image_url": {"url": data_url(i)}});
                    let images: Vec<_> = list.iter().flat_map(|r| &r.images).map(image).collect();
                    if !images.is_empty() {
                        let text = json!({"type": "text", "text": note_text("The pictures from the tool results above.")});
                        let content: Vec<_> = std::iter::once(text).chain(images).collect();
                        messages.push(json!({"role": "user", "content": content}));
                    }
                }
                Message::Assistant(r) => {
                    let mut out = json!({"role": "assistant", "content": r.text});
                    if !r.calls.is_empty() {
                        let call = |c: &ToolCall| {
                            json!({"id": c.id, "type": "function",
                                "function": {"name": safe(&c.name), "arguments": input_text(&c.input)}})
                        };
                        out["tool_calls"] = r.calls.iter().map(call).collect();
                    }
                    // Some models need their own reasoning back to go on after a tool call.
                    if let Some(Value::Object(reasoning)) = same(r, FORMAT, model) {
                        out.as_object_mut().expect("made above").extend(reasoning.clone());
                    }
                    messages.push(out);
                }
            }
        }
        let mut body = json!({
            "model": model, "messages": messages, "stream": true, "stream_options": {"include_usage": true}
        });
        if let Some(most) = r.max_output {
            body["max_tokens"] = most.into();
        }
        if !r.tools.is_empty() {
            let tool = |t: &Spec| {
                json!({"type": "function",
                    "function": {"name": t.name, "description": t.description, "parameters": t.schema}})
            };
            body["tools"] = r.tools.iter().map(tool).collect();
        }
        body
    }

    #[derive(Default)]
    pub struct State {
        text: String,
        reasoning: String,
        /// Its name.
        field: &'static str,
        refusal: String,
        /// Position, id, name and arguments of each call.
        calls: Vec<(u64, String, String, String)>,
        end: Option<String>,
        usage: Usage,
    }

    impl Parts for State {
        fn has_content(&self, v: &Value) -> bool {
            let delta = &v["choices"][0]["delta"];
            let said = |f: &str| delta[f].as_str().is_some_and(|t| !t.is_empty());
            said("content") || said("refusal") || REASONING.into_iter().any(said) || is_full(&delta["tool_calls"])
        }

        /// The count of the tokens can still come after the end.
        fn is_last(&self, _: &Value) -> bool {
            false
        }

        fn ended(&self) -> bool {
            self.end.is_some()
        }

        fn event(&mut self, v: Value, heard: &mut Heard) {
            if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
                self.usage = Usage {
                    input: u["prompt_tokens"].as_u64().unwrap_or(0),
                    cached: u["prompt_tokens_details"]["cached_tokens"].as_u64(),
                    output: u["completion_tokens"].as_u64().unwrap_or(0),
                };
            }
            let choice = &v["choices"][0];
            let delta = &choice["delta"];
            if let Some(t) = delta["content"].as_str() {
                self.text.push_str(t);
                heard(t);
            }
            let part = |f: &'static str| delta[f].as_str().filter(|t| !t.is_empty()).map(|t| (f, t));
            if let Some((field, t)) = REASONING.into_iter().find_map(part) {
                self.reasoning.push_str(t);
                self.field = field;
            }
            self.refusal.push_str(delta["refusal"].as_str().unwrap_or(""));
            for c in delta["tool_calls"].as_array().into_iter().flatten() {
                let (id, name) = (c["id"].as_str().unwrap_or(""), c["function"]["name"].as_str().unwrap_or(""));
                // Without a position, a piece with a name starts a new call and any other goes on with the last one.
                let last = self.calls.last().map(|c| c.0);
                let index = c["index"].as_u64().unwrap_or(match last {
                    Some(n) if name.is_empty() => n,
                    Some(n) => n + 1,
                    None => 0,
                });
                // Some services give every call the same position. Then the id tells them apart.
                let other = |c: &(u64, String, String, String)| !id.is_empty() && !c.1.is_empty() && c.1 != id;
                let at = self.calls.iter().rposition(|c| c.0 == index && !other(c)).unwrap_or_else(|| {
                    self.calls.push((index, String::new(), String::new(), String::new()));
                    self.calls.len() - 1
                });
                let call = &mut self.calls[at];
                if !id.is_empty() {
                    call.1 = id.into();
                }
                if !name.is_empty() {
                    call.2 = name.into();
                }
                match &c["function"]["arguments"] {
                    Value::String(s) => call.3.push_str(s),
                    Value::Null => {}
                    whole => call.3 = whole.to_string(),
                }
            }
            if let Some(e) = choice["finish_reason"].as_str() {
                // Some send an empty one with each part.
                if self.end.is_none() || !e.is_empty() {
                    self.end = Some(e.into());
                }
            }
        }
    }

    impl State {
        pub fn finish(self, model: &str) -> Option<Reply> {
            let end = self.end?;
            let calls: Vec<_> = self
                .calls
                .into_iter()
                .map(|(_, i, name, a)| ToolCall { id: or_made_up(i), name, input: parse_input(&a) })
                .collect();
            let stop = match end.as_str() {
                "content_filter" => Stop::Refused("content filter".into()),
                "length" => Stop::MaxTokens,
                _ if !self.refusal.is_empty() => Stop::Refused(self.refusal),
                reason if is_whole(reason) => stop_for(&calls),
                _ => Stop::MaxTokens,
            };
            let native = (!self.reasoning.is_empty()).then(|| Native {
                format: FORMAT.into(),
                model: model.into(),
                value: json!({self.field: self.reasoning}),
            });
            Some(Reply { text: self.text, calls, stop, usage: self.usage, native, ..Reply::default() })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_address_of_opencodes_gateway_brings_its_header() {
        let headers = |m: Http| {
            let q = m.service.client().unwrap().post(&m.service.url);
            m.service.with_headers(q).build().unwrap().headers().keys().map(ToString::to_string).filter(|h| h.contains("session")).collect::<Vec<_>>()
        };
        for api in [Api::Responses, Api::ChatCompletions] {
            for url in ["https://opencode.ai/zen/v1", "https://OpenCode.ai:443/zen/go/v1/"] {
                assert_eq!(headers(Http::new(api, url, "m")), ["x-opencode-session"], "{url}");
            }
            for url in [
                "http://127.0.0.1:11434/v1", "https://api.openai.com/v1", "https://opencode.ai.example.com/zen/v1", "https://example.com/opencode.ai/v1",
                "https://opencode.ai@example.com/v1", "https://notopencode.ai/v1", "https://example.com/v1?to=opencode.ai",
            ] {
                assert_eq!(headers(Http::new(api, url, "m")), [""; 0], "{url}");
            }
        }
    }
}
