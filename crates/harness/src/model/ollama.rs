//! Ollama through its own interface, `/api/chat`. Its OpenAI-style one, which [`Http`](super::http::Http) uses, has no place for
//! the size of the context, so that Ollama takes 4,096 tokens on most computers. It also has none for how long the model stays
//! loaded. And there it drops the start of a conversation that is too long without a word. Here it says so, and the harness makes
//! room.
//!
//! What it takes and sends is described in `docs/api.md` and `api/types.go` of <https://github.com/ollama/ollama>.

use super::http::{is_whole, push_user, stop_for, Parts, Service, Silence, Sizes, LISTS, SIZE, START};
use super::*;
use crate::local::{self, on_this_computer, LocalOnly};
use crate::requests::Note;
use reqwest::Url;
use serde_json::{json, Map};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, Weak};
use tokio::sync::oneshot;

/// The size of the context unless the program says otherwise. An agent needs more than Ollama gives by itself, and all of it takes
/// memory on the graphics card.
const CONTEXT: u64 = 32_768;
/// The longest reply. Without a limit, a small model that repeats itself goes on until the context is full.
const LONGEST: u32 = 16_384;
/// How long the model stays loaded. Loading it and reading the conversation again takes longer than most breaks are worth.
const KEEP: Duration = Duration::from_secs(30 * 60);
/// What a slow computer without a graphics card reads and writes in a second, in tokens. Ollama sends nothing while it loads the
/// model and reads, and nothing while the model writes a call. So nobody can tell a slow one from one that hangs.
const READS: u64 = 20;
const WRITES: u64 = 2;
const FORMAT: &str = "ollama";

pub struct Ollama {
    service: Service,
    /// Its address, without a path.
    base: String,
    model: String,
    context: u64,
    longest: u32,
    /// `None` keeps it for good.
    keep: Option<Duration>,
    options: Map<String, Value>,
    think: Option<Value>,
    /// How much the models can hold at most, as far as it is known.
    sizes: Sizes,
    parallel: usize,
    stall: Option<Duration>,
    line: Arc<Line>,
    /// The server said that it does not pass this model on. Only asked under the switch for local models only.
    runs_it: AtomicBool,
}

impl Ollama {
    /// `base` is the address of the server, such as `http://127.0.0.1:11434`. The one of its OpenAI-style interface does too.
    pub fn new(base: &str, model: &str) -> Ollama {
        let base = root(base);
        Ollama {
            service: Service::new(base, "api/chat"),
            line: Line::to(base),
            base: base.into(),
            model: model.into(),
            context: CONTEXT,
            longest: LONGEST,
            keep: Some(KEEP),
            options: Map::new(),
            think: None,
            sizes: Sizes::default(),
            parallel: 1,
            stall: None,
            runs_it: AtomicBool::new(false),
        }
    }

    /// For a server behind a gateway that asks for a key.
    pub fn key(mut self, key: &str) -> Ollama {
        self.service.key(key);
        self
    }

    /// How many tokens the model is to hold, with its reply. It never asks for more than the model can, once
    /// [`find_size`](Self::find_size) knows that. Give the same number to all connections to a model, since Ollama loads it anew
    /// for another one. Default: 32,768.
    pub fn context(mut self, tokens: u64) -> Ollama {
        self.context = tokens.max(1);
        self
    }

    /// The most tokens of a reply, with the model's reasoning. A request can ask for less. Default: 16,384.
    pub fn longest(mut self, tokens: u32) -> Ollama {
        self.longest = tokens.max(1);
        self
    }

    /// How long the model stays loaded after a reply. `None` keeps it until Ollama ends. Default: 30 minutes.
    pub fn keep_loaded(mut self, time: Option<Duration>) -> Ollama {
        self.keep = time;
        self
    }

    /// How many requests the server works on at the same time, which `OLLAMA_NUM_PARALLEL` says. The others wait here, where an
    /// urgent one can go first. Ollama itself serves them in the order in which they come. Default: 1, as with Ollama.
    pub fn parallel(mut self, requests: usize) -> Ollama {
        self.parallel = requests.max(1);
        self
    }

    /// Keeps how much the models can hold here, to share it with other connections to the server.
    pub fn sizes(mut self, sizes: &Sizes) -> Ollama {
        self.sizes = sizes.clone();
        self
    }

    /// How long a reply that has begun may go on without a new part of it. Ollama is silent while the model writes a call, so by
    /// default this is long enough for a slow computer: 10 minutes, and what it takes to read a full context at 20 tokens a second
    /// and to write the longest reply at 2. Before the first part, it is never less than that.
    pub fn stall(mut self, most: Duration) -> Ollama {
        self.stall = Some(most);
        self
    }

    /// For a reply of at most this many tokens.
    fn silence(&self, most: u64) -> Silence {
        let usual = START + Duration::from_secs(self.size() / READS + most / WRITES);
        let between = self.stall.unwrap_or(usual);
        // The first part can be a call.
        Silence { before: usual.max(between), between }
    }

    /// Adds one of Ollama's options to every request, such as `temperature`. The size of the context and the longest reply have
    /// methods of their own, which count more.
    pub fn option(mut self, name: &str, value: Value) -> Ollama {
        self.options.insert(name.into(), value);
        self
    }

    /// Asks the model to think this much. Ollama knows low, medium, high and max, and none for not at all. Of the names that
    /// other services have, `minimal` counts as low and `xhigh` as max. A model that can't think rejects all but none.
    pub fn effort(mut self, level: &str) -> Ollama {
        self.think = Some(match level {
            "none" => false.into(),
            "minimal" => "low".into(),
            "xhigh" => "max".into(),
            level => level.into(),
        });
        self
    }

    /// The names of the models that the server has.
    pub async fn models(&self) -> Result<Vec<String>, ModelError> {
        let all = self.get("tags", "a list of models", LISTS).await?;
        let Some(all) = all["models"].as_array() else {
            return self.service.fail(ErrorKind::Service, "The service sent no list of models.");
        };
        Ok(all.iter().filter_map(|m| Some(m["name"].as_str()?.into())).collect())
    }

    /// Asks how much the model can hold at most. If it does not say, or not soon, that is no error.
    pub async fn find_size(&self) {
        // An error only means that it stays unknown.
        let _ = self.most(SIZE).await;
    }

    /// What the server says about the model.
    async fn about(&self, wait: Duration) -> Result<Value, ModelError> {
        // A newer server would ask its maker about such a model.
        local::cloud_by_name(&self.model)?;
        let q = self.service.client()?.post(format!("{}/api/show", self.base)).json(&json!({"model": self.model}));
        self.in_time(self.service.json(q, "a description of the model"), wait).await
    }

    /// Under the switch for local models only, the server first has to say that it runs the model itself. It says where it passes
    /// requests on to, whatever the user called the model.
    async fn runs_it(&self) -> Result<(), ModelError> {
        local::cloud_by_name(&self.model)?;
        if LocalOnly::now().is_none() || self.runs_it.load(Ordering::Relaxed) {
            return Ok(());
        }
        let about = self.about(LISTS).await?;
        self.runs_it.store(local::runs_itself(&self.model, &about)?, Ordering::Relaxed);
        Ok(())
    }

    async fn most(&self, wait: Duration) -> Result<Option<u64>, ModelError> {
        let about = self.about(wait).await?;
        let info = &about["model_info"];
        let most = match info["general.architecture"].as_str() {
            Some(kind) => info[format!("{kind}.context_length")].as_u64(),
            // The parts for sound or pictures have longer names.
            None => info.as_object().and_then(|all| {
                let sizes = all.iter().filter(|(name, _)| name.ends_with(".context_length"));
                sizes.min_by_key(|(name, _)| name.matches('.').count())?.1.as_u64()
            }),
        };
        let most = most.filter(|n| *n > 0);
        if let Some(most) = most {
            self.sizes.all().insert(self.model.clone(), most);
        }
        Ok(most)
    }

    async fn get(&self, what: &str, name: &str, wait: Duration) -> Result<Value, ModelError> {
        self.in_time(self.service.json(self.service.client()?.get(format!("{}/api/{what}", self.base)), name), wait).await
    }

    async fn in_time(&self, ask: impl Future<Output = Result<Value, ModelError>>, wait: Duration) -> Result<Value, ModelError> {
        let late = |_| self.service.fail(ErrorKind::Connection, "The service did not answer in time.");
        tokio::time::timeout(wait, ask).await.unwrap_or_else(late)
    }

    /// The size of the context that each request asks for.
    fn size(&self) -> u64 {
        self.sizes.of(&self.model).map_or(self.context, |most| self.context.min(most))
    }

    /// The most tokens for the reply to this request.
    fn most_of(&self, r: &Request) -> u64 {
        let most = r.max_output.map_or(self.longest, |n| n.clamp(1, self.longest));
        self.size().min(most.into())
    }

    fn body(&self, r: &Request) -> Value {
        let mut options = self.options.clone();
        options.insert("num_ctx".into(), self.size().into());
        options.insert("num_predict".into(), self.most_of(r).into());
        let mut body = json!({
            "model": self.model, "messages": messages(&self.model, r), "stream": true, "options": options,
            "keep_alive": seconds(self.keep),
            // Else it leaves out the start of a conversation that is too long, before or during the reply, and tells nobody.
            "truncate": false, "shift": false
        });
        if !r.tools.is_empty() {
            let tool = |t: &Spec| {
                json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.schema}})
            };
            body["tools"] = r.tools.iter().map(tool).collect();
        }
        if let Some(think) = &self.think {
            body["think"] = think.clone();
        }
        body
    }
}

/// The address of a server, given the one of either of its interfaces.
pub(super) fn root(base: &str) -> &str {
    let base = base.trim_end_matches('/');
    ["/v1", "/api"].iter().find_map(|end| base.strip_suffix(end)).unwrap_or(base).trim_end_matches('/')
}

/// For Ollama, a number is seconds, and one below zero means for good.
fn seconds(keep: Option<Duration>) -> Value {
    // It counts in nanoseconds, so 100 years are as good as for good, and far more would be too much for it.
    const FOR_GOOD: u64 = 100 * 365 * 24 * 60 * 60;
    match keep.map(|k| k.as_secs().saturating_add((k.subsec_nanos() > 0).into())) {
        Some(s) if s < FOR_GOOD => s.into(),
        _ => (-1).into(),
    }
}

fn messages(model: &str, r: &Request) -> Vec<Value> {
    let mut all = vec![];
    if !r.system.is_empty() {
        all.push(json!({"role": "system", "content": r.system}));
    }
    // It wants the name of the tool with a result, which only the call has. An id can come again, and then the last one counts.
    let mut names = HashMap::new();
    for m in r.messages {
        match m {
            Message::User(t) => push_user(&mut all, t),
            Message::Note(t) => push_user(&mut all, &note_text(t)),
            Message::Results(list) => {
                all.extend(list.iter().map(|r| {
                    let mut out = json!({"role": "tool", "content": result_text(r)});
                    if let Some(name) = names.get(&r.id) {
                        out["tool_name"] = json!(name);
                    }
                    out["tool_call_id"] = json!(r.id);
                    out
                }));
                // Not every model gets to see a picture in a result, so they follow in a message of their own.
                let images: Vec<_> = list.iter().flat_map(|r| &r.images).map(|i| &i.data).collect();
                if !images.is_empty() {
                    let text = note_text("The pictures from the tool results above.");
                    all.push(json!({"role": "user", "content": text, "images": images}));
                }
            }
            Message::Assistant(r) => {
                let mut out = json!({"role": "assistant", "content": r.text});
                // Some models need their own reasoning back to go on after a call.
                if let Some(thinking) = same(r, FORMAT, model) {
                    out["thinking"] = thinking.clone();
                }
                if !r.calls.is_empty() {
                    let call = |(i, c): (usize, &ToolCall)| {
                        let name = safe(&c.name);
                        names.insert(c.id.clone(), name.clone());
                        // It takes nothing but an object.
                        let input = if c.input.is_object() { c.input.clone() } else { json!({}) };
                        json!({"id": c.id, "function": {"index": i, "name": name, "arguments": input}})
                    };
                    out["tool_calls"] = r.calls.iter().enumerate().map(call).collect();
                }
                all.push(out);
            }
        }
    }
    all
}

#[derive(Default)]
struct State {
    text: String,
    thinking: String,
    calls: Vec<ToolCall>,
    /// The last event, with the reason and what was measured.
    end: Option<Value>,
}

impl Parts for State {
    fn in_lines(&self) -> bool {
        true
    }

    fn has_content(&self, v: &Value) -> bool {
        let m = &v["message"];
        let said = |f: &str| m[f].as_str().is_some_and(|t| !t.is_empty());
        said("content") || said("thinking") || m["tool_calls"].as_array().is_some_and(|c| !c.is_empty())
    }

    fn is_last(&self, v: &Value) -> bool {
        v["done"] == true
    }

    fn event(&mut self, v: Value, heard: &mut Heard) {
        let m = &v["message"];
        if let Some(t) = m["content"].as_str() {
            self.text.push_str(t);
            heard(t);
        }
        self.thinking.push_str(m["thinking"].as_str().unwrap_or(""));
        // Each comes whole.
        for c in m["tool_calls"].as_array().into_iter().flatten() {
            let input = match &c["function"]["arguments"] {
                Value::String(t) => parse_input(t),
                Value::Null => json!({}),
                whole => whole.clone(),
            };
            let name = c["function"]["name"].as_str().unwrap_or_default().into();
            self.calls.push(ToolCall { id: or_made_up(c["id"].as_str().unwrap_or_default().into()), name, input });
        }
        if self.is_last(&v) {
            self.end = Some(v);
        }
    }
}

impl State {
    /// `most` is what the reply could have at most.
    fn finish(self, model: &str, most: u64) -> Option<Reply> {
        let end = self.end?;
        let n = |f: &str| end[f].as_u64();
        let reason = end["done_reason"].as_str();
        let (input, cached, wrote) = (n("prompt_eval_count").unwrap_or(0), n("prompt_eval_cached_count"), n("eval_count"));
        let ms = |f: &str| Some(n(f)? as f64 / 1e6);
        let speed = || {
            let read = input.saturating_sub(cached.unwrap_or(0));
            Some(Speed { read, read_ms: ms("prompt_eval_duration")?, wrote: wrote?, wrote_ms: ms("eval_duration")?, ..Speed::default() })
        };
        Some(Reply {
            // Older servers give no reason.
            stop: if reason.is_none_or(is_whole) { stop_for(&self.calls) } else { Stop::MaxTokens },
            // It ended before the limit that it was given, so the context was at its end.
            full: reason == Some("length") && wrote.is_some_and(|n| n < most),
            by: None,
            usage: Usage { input, cached, output: wrote.unwrap_or(0) },
            speed: speed(),
            native: (!self.thinking.is_empty()).then(|| Native { format: FORMAT.into(), model: model.into(), value: self.thinking.into() }),
            text: self.text,
            calls: self.calls,
            first: None,
        })
    }
}

impl Model for Ollama {
    fn name(&self) -> &str {
        &self.model
    }

    fn window(&self) -> Option<u64> {
        Some(self.size())
    }

    fn is_local(&self) -> bool {
        on_this_computer(&self.base) && !local::is_cloud_name(&self.model)
    }

    fn address(&self) -> Option<String> {
        self.service.at()
    }

    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(Note::keeps(&self.model, async move |note| {
            self.runs_it().await?;
            let _place = self.line.wait(self.parallel).await;
            // Only now, since the size may have been found meanwhile.
            let (body, most, mut parts) = (self.body(&r), self.most_of(&r), State::default());
            let (first, _) = self.service.stream(&body, self.silence(most), &mut parts, heard, note).await?;
            match parts.finish(&self.model, most) {
                Some(reply) => Ok(Reply { first, ..reply }),
                None => self.service.fail(ErrorKind::Connection, "The reply ended before it was complete."),
            }
        }))
    }
}

/// The server that an address leads to, so that two of them can be compared: this computer has several names, and each interface has an
/// address of its own.
pub fn place(base: &str) -> String {
    let base = root(base);
    let place = |u: Url| {
        let host = match u.host_str()? {
            // By whatever name, this computer has one server at a port.
            "localhost" | "[::1]" => "127.0.0.1",
            host => host,
        };
        Some(format!("{host}:{}{}", u.port_or_known_default()?, u.path()))
    };
    Url::parse(base).ok().and_then(place).unwrap_or_else(|| base.into())
}

/// The line in which the requests of this program wait for one server. Urgent ones go first, each kind in its order.
/// A program with a limit of its own for requests can use one too.
#[derive(Default)]
pub struct Line(Mutex<Waits>);

#[derive(Default)]
struct Waits {
    /// How many are being served.
    served: usize,
    waiting: VecDeque<Waiting>,
    number: u64,
}

struct Waiting {
    number: u64,
    /// How many the server may work on, as its connection has it.
    parallel: usize,
    /// Whether it is urgent can change while it waits.
    asker: Asker,
    go: oneshot::Sender<()>,
}

/// A place in the [`Line`] and then at the server. It is given back when this is dropped, also while it waits.
pub struct Place<'a> {
    line: &'a Line,
    number: u64,
}

impl Line {
    /// The one for this address, whichever connection asks.
    fn to(base: &str) -> Arc<Line> {
        static ALL: Mutex<Vec<(String, Weak<Line>)>> = Mutex::new(vec![]);
        let place = place(base);
        let mut all = ALL.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|(_, line)| line.strong_count() > 0);
        if let Some(line) = all.iter().find(|(p, _)| *p == place).and_then(|(_, line)| line.upgrade()) {
            return line;
        }
        let line = Arc::new(Line::default());
        all.push((place, Arc::downgrade(&line)));
        line
    }

    fn waits(&self) -> MutexGuard<'_, Waits> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for a turn, with at most this many at the same time. The next one has it once the result is dropped. [`Asker::now`]
    /// says whether it is urgent.
    pub async fn wait(&self, parallel: usize) -> Place<'_> {
        let (go, turn) = oneshot::channel();
        let place = {
            let mut waits = self.waits();
            waits.number += 1;
            let number = waits.number;
            waits.waiting.push_back(Waiting { number, parallel, asker: Asker::now().unwrap_or_default(), go });
            waits.next();
            Place { line: self, number }
        };
        // It is only dropped once it was used.
        let _ = turn.await;
        place
    }
}

impl Waits {
    /// Lets in whom there is room for.
    fn next(&mut self) {
        loop {
            let first = self.waiting.iter().position(|w| w.asker.is_urgent()).unwrap_or(0);
            if self.waiting.get(first).is_none_or(|w| self.served >= w.parallel) {
                return;
            }
            let Some(w) = self.waiting.remove(first) else { return };
            // One that is just being dropped gives its place back itself.
            let _ = w.go.send(());
            self.served += 1;
        }
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        let mut waits = self.line.waits();
        let before = waits.waiting.len();
        waits.waiting.retain(|w| w.number != self.number);
        if before == waits.waiting.len() {
            waits.served -= 1;
        }
        waits.next();
    }
}

/// What a connection test found out. What Ollama did not say is `None`.
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub model: String,
    /// The size of the context that every request asks for.
    pub asked: u64,
    /// The one that Ollama really gave to the model.
    pub context: Option<u64>,
    /// The most that the model can have.
    pub most: Option<u64>,
    /// It called a tool as it was asked to.
    pub calls_tools: bool,
    pub speed: Option<Speed>,
    /// The share of the model that is on the graphics card, from 0 to 1.
    pub on_card: Option<f64>,
}

impl fmt::Display for Check {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let known = |n: Option<u64>| n.map_or("not known".into(), |n| n.to_string());
        let rate = |n: Option<f64>| n.map_or("not known".into(), |n| format!("{n:.0} tokens a second"));
        writeln!(f, "Model: {}", self.model)?;
        writeln!(f, "Context: {} tokens, asked for {}, the model can have {}", known(self.context), self.asked, known(self.most))?;
        if self.context.is_some_and(|n| n < self.asked) {
            writeln!(f, "  That is less than what was asked for, so set the context to what there is.")?;
        }
        writeln!(f, "Tools: {}", if self.calls_tools { "it called one as asked" } else { "it called no tool, so it is of little use to an agent" })?;
        let speed = self.speed.as_ref();
        writeln!(f, "Speed: reads {}, writes {}", rate(speed.and_then(Speed::reads)), rate(speed.and_then(Speed::writes)))?;
        let card = self.on_card.map_or("not known".into(), |share| format!("{:.0}% of the model", (share * 100.0).floor()));
        write!(f, "On the graphics card: {card}")
    }
}

impl Ollama {
    /// The connection test: loads the model as every request does, has it call a tool, and asks Ollama what came of it.
    pub async fn check(&self) -> Result<Check, ModelError> {
        let most = self.most(LISTS).await?;
        // A word that a model can only have from the request.
        let word = format!("w{:06x}", RandomState::new().hash_one(&self.model) as u32 & 0xff_ffff);
        let text = format!("This is a test of the connection. Call the tool connection_test with the word \"{word}\", and do nothing else.");
        let schema = json!({"type": "object", "properties": {"word": {"type": "string"}}, "required": ["word"]});
        let tools = [Spec::new("connection_test", "Shows that calling a tool works.", schema)];
        let messages = [Message::User(text)];
        let ask = |tools| Request { system: "", tools, messages: &messages, max_output: None };
        let asker = Asker { urgent: true, ..Asker::default() };
        let reply = asker.asks(async {
            match self.reply(ask(&tools), &mut |_| {}).await {
                // Its template has no place for them. The rest can still be found out.
                Err(e) if e.kind == ErrorKind::Rejected && e.message.contains("support tools") => self.reply(ask(&[]), &mut |_| {}).await,
                reply => reply,
            }
        }).await?;
        // The model has just answered, so a failure here takes nothing from that.
        let loaded = self.get("ps", "a list of loaded models", LISTS).await.unwrap_or_default();
        let is_it = |m: &&Value| ["model", "name"].iter().any(|f| m[f].as_str().is_some_and(|n| is_same(n, &self.model)));
        let own = loaded["models"].as_array().and_then(|all| all.iter().find(is_it));
        let share = |m: &Value| {
            let (all, card) = (m["size"].as_f64().filter(|n| *n > 0.0)?, m["size_vram"].as_f64()?);
            Some((card / all).clamp(0.0, 1.0))
        };
        Ok(Check {
            model: self.model.clone(),
            asked: self.size(),
            context: own.and_then(|m| m["context_length"].as_u64()).filter(|n| *n > 0),
            most,
            calls_tools: reply.calls.iter().any(|c| c.name == tools[0].name && c.input["word"] == word.as_str()),
            speed: reply.speed,
            on_card: own.and_then(share),
        })
    }
}

/// Whether two names mean the same model. Ollama leaves out what goes without saying.
fn is_same(a: &str, b: &str) -> bool {
    let whole = |name: &str| {
        let name = name.to_lowercase();
        let name = name.strip_prefix("registry.ollama.ai/").unwrap_or(&name);
        let name = name.strip_prefix("library/").unwrap_or(name);
        let has_tag = name.rsplit('/').next().is_some_and(|last| last.contains(':'));
        if has_tag { name.to_string() } else { format!("{name}:latest") }
    };
    whole(a) == whole(b)
}

#[cfg(test)]
mod tests {
    use super::is_same;

    #[test]
    fn a_model_is_known_by_each_of_its_names() {
        for (a, b) in [("qwen3", "qwen3:latest"), ("Qwen3:8b", "qwen3:8b"), ("registry.ollama.ai/library/m:7b", "m:7b"), ("hf.co/a/b", "hf.co/a/b:latest")] {
            assert!(is_same(a, b) && is_same(b, a), "{a} {b}");
        }
        for (a, b) in [("qwen3", "qwen3:8b"), ("qwen3", "qwen2"), ("a/m", "m"), ("host:80/m", "host:80/m:7b")] {
            assert!(!is_same(a, b), "{a} {b}");
        }
    }
}
