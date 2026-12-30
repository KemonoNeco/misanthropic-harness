//! Runs a script in QuickJS, on a thread of its own. The script can reach nothing but the functions in `prelude.js`: those of
//! a workflow lead agents, and those of a script of a plugin call tools. See [`run_calls`].

use super::super::output::Keeper;
use crate::origin::{self, mark};
use crate::plugin::Answered;
use futures::stream::{FuturesUnordered, StreamExt};
use misan_gate::XOrigin;
use rquickjs::context::{intrinsic as i, EvalOptions};
use rquickjs::{CatchResultExt, CaughtError, Context, Ctx, Exception, Function, Module, Object, Persistent};
use rquickjs::{Runtime, Value};
use serde::Deserialize;
use serde_json::Value as Json;
use std::cell::Cell;
use std::future::Future;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::sleep_until;

const MEMORY: usize = 64 * 1024 * 1024;
const STACK: usize = 512 * 1024;
/// Far more than `STACK`, since the engine itself needs some too.
const THREAD_STACK: usize = 8 * 1024 * 1024;
/// How long a script may compute before it has to wait for an agent or a call.
const TIME: Duration = Duration::from_secs(3);
/// How long `check` waits for the compiler, which has no clock and is slow for some long scripts. Long enough for a short
/// one on a busy computer.
const CHECK_TIME: Duration = TIME;
/// A script stops by itself after `TIME`, except inside a slow built-in function. After this, nobody waits for it any more.
const PATIENCE: Duration = Duration::from_secs(TIME.as_secs() + 2);
/// How long a script that was told to stop has to hand over what it printed.
const LAST_WORDS: Duration = Duration::from_secs(1);
pub(super) const AGENTS: u32 = 200;
/// What `agent` takes. These are copied out of the engine's memory, so its limit does not hold for them.
const PROMPT_BYTES: usize = 200_000;
const LABEL_BYTES: usize = 1_000;
const SCHEMA_BYTES: usize = 20_000;
/// What `call` takes: the name of a tool, and its arguments.
const TOOL_BYTES: usize = 200;
const INPUT_BYTES: usize = 200_000;
/// About how much a script that calls tools can print. The line that goes over this still counts.
pub const PRINT_BYTES: usize = 5_000_000;
/// How much of an error is told, also in the log, which in `parallel` and `pipeline` is the only place for it.
pub(super) const ERROR_BYTES: usize = 2_000;
/// How deep lists and objects in `meta` may be nested.
const DEPTH: u32 = 32;
const START: &str = "The script must start with: export const meta = {name: '...', description: '...'}";

/// What a script says about itself.
#[derive(Debug, Deserialize)]
pub(super) struct Meta {
    pub name: String,
    pub description: String,
}

/// An agent that a script asks for.
pub(super) struct Ask {
    pub id: u32,
    pub prompt: String,
    pub label: String,
    /// A JSON Schema, if the script wants an object.
    pub schema: Option<String>,
    /// The agent of the user that it should be.
    pub role: Option<String>,
}

/// A tool that a script calls.
pub struct Call {
    /// Counts the calls of the script from 1.
    pub id: u32,
    pub tool: String,
    /// Always an object.
    pub input: Json,
}

/// The id of an agent or a call, and its result as JSON or what went wrong.
pub(super) type Answer = (u32, Result<String, String>);

pub(super) enum Event<W> {
    Asks(W),
    /// It did all it can until the next answer. Comes once after the start and once after each answer.
    Waits,
    End(Result<String, String>),
}

/// Numbers what a script asks for, up to a limit, and sends it on.
pub(super) struct Asks<W> {
    asked: Rc<Cell<u32>>,
    most: u32,
    to: UnboundedSender<Event<W>>,
}

/// What a script can ask for.
pub(super) trait Wish: Sized + Send + 'static {
    /// Which functions `prelude.js` gives to the script.
    const KIND: &'static str;
    /// What a script waits for, in words.
    const WAITS_FOR: &'static str;
    /// The most bytes of what it logs or prints, and of one line of that.
    const LOG: (usize, usize);
    /// The script as the body of a function, with every line where it was.
    fn body(script: &str) -> String;
    /// Why it can't ask for more than this many.
    fn no_more(most: u32) -> String;
    /// The function by which `prelude.js` asks. It returns the number of what was asked for.
    fn host<'js>(c: &Ctx<'js>, asks: Asks<Self>) -> rquickjs::Result<Function<'js>>;
}

impl<W: Wish> Asks<W> {
    /// Fails if one of these texts is longer than it may be. They leave the engine's memory, so its limit no longer holds.
    fn fits(c: &Ctx, whose: &str, hint: &str, sizes: &[(&str, usize, usize)]) -> rquickjs::Result<()> {
        let Some((what, len, most)) = sizes.iter().find(|(_, len, most)| len > most) else { return Ok(()) };
        Err(Exception::throw_message(c, &format!("the {what} of {whose} has {len} bytes. The most is {most}. {hint}")))
    }

    fn send(&self, c: &Ctx, make: impl FnOnce(u32) -> W) -> rquickjs::Result<u32> {
        if self.asked.get() >= self.most {
            return Err(Exception::throw_message(c, &W::no_more(self.most)));
        }
        self.asked.set(self.asked.get() + 1);
        let _ = self.to.send(Event::Asks(make(self.asked.get())));
        Ok(self.asked.get())
    }
}

impl Wish for Ask {
    const KIND: &'static str = "agents";
    const WAITS_FOR: &'static str = "an agent";
    const LOG: (usize, usize) = (10_000, 500);

    fn body(script: &str) -> String {
        script.replacen("export", "", 1)
    }

    fn no_more(most: u32) -> String {
        format!("a script can start {most} agents, and it did. Give each agent more of the work")
    }

    fn host<'js>(c: &Ctx<'js>, asks: Asks<Ask>) -> rquickjs::Result<Function<'js>> {
        let start = move |c: Ctx, prompt: String, label: String, schema: Option<String>, role: Option<String>| {
            let sizes = [
                ("prompt", prompt.len(), PROMPT_BYTES),
                ("label", label.len(), LABEL_BYTES),
                ("agentType", role.as_ref().map_or(0, String::len), LABEL_BYTES),
                ("schema", schema.as_ref().map_or(0, String::len), SCHEMA_BYTES),
            ];
            Asks::<Ask>::fits(&c, "agent", "Let the agent read long texts from a file", &sizes)?;
            asks.send(&c, |id| Ask { id, prompt, label, schema, role })
        };
        Function::new(c.clone(), start)
    }
}

impl Wish for Call {
    const KIND: &'static str = "calls";
    const WAITS_FOR: &'static str = "a call";
    // All of it is for the model, or for a file if it is too long for that.
    const LOG: (usize, usize) = (PRINT_BYTES, PRINT_BYTES);

    fn body(script: &str) -> String {
        script.into()
    }

    fn no_more(most: u32) -> String {
        format!("a script can make {most} calls, and it did. Search for more at once, or go on in another script")
    }

    fn host<'js>(c: &Ctx<'js>, asks: Asks<Call>) -> rquickjs::Result<Function<'js>> {
        let start = move |c: Ctx, tool: String, input: String| {
            let sizes = [("tool", tool.len(), TOOL_BYTES), ("input", input.len(), INPUT_BYTES)];
            Asks::<Call>::fits(&c, "call", "Make it shorter", &sizes)?;
            let input = serde_json::from_str(&input).ok().filter(Json::is_object);
            let wrong = "the input of call must be an object that JSON can hold, not nested too deeply";
            let input = input.ok_or_else(|| Exception::throw_message(&c, wrong))?;
            asks.send(&c, |id| Call { id, tool, input })
        };
        Function::new(c.clone(), start)
    }
}

/// Stops a script when its time is over or nobody waits for it any more.
struct Clock {
    until: Cell<Instant>,
    over: Cell<bool>,
    stop: Arc<AtomicBool>,
}

impl Clock {
    fn new(time: Duration, stop: Arc<AtomicBool>) -> Rc<Clock> {
        Rc::new(Clock { until: Cell::new(Instant::now() + time), over: Cell::new(false), stop })
    }
    /// Once over, it stays over, so that a script can't go on by catching the error.
    fn is_over(&self) -> bool {
        let over = self.over.get() || self.stop.load(Ordering::Relaxed) || Instant::now() > self.until.get();
        self.over.set(over);
        over
    }
}

/// An engine without files, network, timers, threads or a precise clock.
fn engine(clock: &Rc<Clock>) -> rquickjs::Result<(Runtime, Context)> {
    let rt = Runtime::new()?;
    rt.set_memory_limit(MEMORY);
    rt.set_max_stack_size(STACK);
    let clock = clock.clone();
    rt.set_interrupt_handler(Some(Box::new(move || clock.is_over())));
    type Parts = (i::Date, i::Eval, i::RegExpCompiler, i::RegExp, i::Json, i::Proxy, i::MapSet, i::Promise);
    let context = Context::custom::<Parts>(&rt)?;
    Ok((rt, context))
}

fn eval<'js, T: rquickjs::FromJs<'js>>(c: &Ctx<'js>, file: &str, text: String) -> rquickjs::Result<T> {
    let mut options = EvalOptions::default();
    options.filename = Some(file.into());
    c.eval_with_options(text, options)
}

fn tell(e: CaughtError) -> String {
    let e = match e {
        CaughtError::Exception(e) => e,
        // The same as in `prelude.js`, for when no function of the script runs.
        CaughtError::Value(v) if v.is_null() => {
            return format!("it threw null, which happens when a script needs more than {} MB", MEMORY >> 20)
        }
        e => return e.to_string(),
    };
    let stack = e.stack().unwrap_or_default();
    let digits = |s: &str| s.chars().take_while(char::is_ascii_digit).collect::<String>();
    let line = stack.split_once("script:").map(|(_, rest)| digits(rest));
    let line = line.filter(|l| !l.is_empty()).map(|l| format!(" (line {l})")).unwrap_or_default();
    e.message().unwrap_or_default() + &line
}

/// Reads plain data as JavaScript writes it: objects, lists, texts, numbers, `true`, `false` and `null`.
struct Plain<'a>(&'a str);

impl<'a> Plain<'a> {
    /// Skips spaces and comments.
    fn space(&mut self) {
        loop {
            let s = self.0.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
            let ends = ['\n', '\r', '\u{2028}', '\u{2029}'];
            let line = s.strip_prefix("//").map(|c| c.find(ends).map_or("", |at| &c[at..]));
            let block = || s.strip_prefix("/*").and_then(|c| c.split_once("*/")).map(|(_, after)| after);
            match line.or_else(block) {
                Some(after) => self.0 = after,
                None => {
                    self.0 = s;
                    return;
                }
            }
        }
    }

    fn next(&mut self) -> Option<char> {
        let mut rest = self.0.chars();
        let first = rest.next();
        self.0 = rest.as_str();
        first
    }

    fn eat(&mut self, c: char) -> bool {
        self.space();
        let after = self.0.strip_prefix(c);
        self.0 = after.unwrap_or(self.0);
        after.is_some()
    }

    /// A run of letters, digits and the other characters given.
    fn word(&mut self, also: &str) -> &'a str {
        let end = self.0.find(|c: char| !(c.is_alphanumeric() || also.contains(c))).unwrap_or(self.0.len());
        let (word, rest) = self.0.split_at(end);
        self.0 = rest;
        word
    }

    fn value(&mut self, depth: u32) -> Result<Json, String> {
        if depth > DEPTH {
            return Err("it is nested too deeply".into());
        }
        if self.eat('{') {
            let mut all = serde_json::Map::new();
            while !self.eat('}') {
                let key = match self.0.chars().next() {
                    Some('\'' | '"') => self.text()?,
                    _ => self.word("_$").to_string(),
                };
                if key.is_empty() || !self.eat(':') {
                    return Err("a key and a colon are expected".into());
                }
                all.insert(key, self.value(depth + 1)?);
                if !self.eat(',') {
                    if self.eat('}') {
                        break;
                    }
                    return Err("a comma or } is expected".into());
                }
            }
            return Ok(all.into());
        }
        if self.eat('[') {
            let mut all = Vec::new();
            while !self.eat(']') {
                all.push(self.value(depth + 1)?);
                if !self.eat(',') {
                    if self.eat(']') {
                        break;
                    }
                    return Err("a comma or ] is expected".into());
                }
            }
            return Ok(all.into());
        }
        match self.0.chars().next() {
            Some('\'' | '"' | '`') => self.text().map(Json::String),
            Some(c) if c.is_ascii_digit() || "+-.".contains(c) => {
                let word = self.word("_.+-");
                let number = word.parse::<f64>().ok().filter(|n| n.is_finite());
                number.map(Json::from).ok_or_else(|| format!("{word:?} is not a number"))
            }
            _ => match self.word("_$") {
                "true" => Ok(true.into()),
                "false" => Ok(false.into()),
                "null" => Ok(Json::Null),
                _ => Err("a value is expected, and nothing is computed".into()),
            },
        }
    }

    /// A text in any of the three kinds of quotes.
    fn text(&mut self) -> Result<String, String> {
        let quote = self.next();
        let mut text = String::new();
        loop {
            match self.next().ok_or("a text does not end")? {
                c if Some(c) == quote => return Ok(text),
                '\\' => self.escape(&mut text)?,
                '$' if quote == Some('`') && self.0.starts_with('{') => return Err("a text with ${} is computed".into()),
                '\n' | '\r' if quote != Some('`') => return Err("a text does not end on its line".into()),
                // Line ends in backticks count as one character.
                '\r' if self.0.starts_with('\n') => {}
                '\r' => text.push('\n'),
                c => text.push(c),
            }
        }
    }

    /// What stands after a backslash.
    fn escape(&mut self, text: &mut String) -> Result<(), String> {
        let c = match self.next().ok_or("a text does not end")? {
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            'b' => '\u{8}',
            'f' => '\u{c}',
            'v' => '\u{b}',
            '0' => '\0',
            'x' => char::from_u32(self.hex(2)?).unwrap_or('\u{fffd}'),
            'u' => {
                let mut n = match self.0.strip_prefix('{').and_then(|r| r.split_once('}')) {
                    Some((digits, after)) => {
                        self.0 = after;
                        u32::from_str_radix(digits, 16).map_err(|_| "a text has a broken escape")?
                    }
                    None => self.hex(4)?,
                };
                // Two halves of one character.
                if (0xd800..0xdc00).contains(&n) && self.0.starts_with("\\u") {
                    self.0 = &self.0[2..];
                    n = 0x10000 + ((n - 0xd800) << 10) + self.hex(4)?.saturating_sub(0xdc00);
                }
                char::from_u32(n).unwrap_or('\u{fffd}')
            }
            // A line that goes on.
            '\r' => {
                self.0 = self.0.strip_prefix('\n').unwrap_or(self.0);
                return Ok(());
            }
            '\n' | '\u{2028}' | '\u{2029}' => return Ok(()),
            c => c,
        };
        text.push(c);
        Ok(())
    }

    fn hex(&mut self, digits: usize) -> Result<u32, String> {
        let found = self.0.get(..digits).filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
        let n = found.and_then(|h| u32::from_str_radix(h, 16).ok()).ok_or("a text has a broken escape")?;
        self.0 = &self.0[digits..];
        Ok(n)
    }
}

/// The object after `export const meta =`, read as data, so that nothing of it runs.
fn meta(script: &str) -> Result<Json, String> {
    let mut rest = script;
    for word in ["export", "const", "meta", "="] {
        rest = rest.trim_start().strip_prefix(word).ok_or(START)?;
    }
    let mut plain = Plain(rest);
    plain.space();
    if !plain.0.starts_with('{') {
        return Err(START.into());
    }
    plain.value(0).map_err(|why| {
        let line = script[..script.len() - plain.0.len()].matches('\n').count() + 1;
        format!("meta must hold plain values only: {why} (line {line}).")
    })
}

/// The module that runs. Its default export is the script, given as the body of a function.
fn as_module(body: &str) -> String {
    format!("export default (async () => {{{body}\n}})")
}

/// Compiles the script as modules, which runs nothing of it. What a body writes after closing its function can't fit
/// both of them.
fn compile(body: &str) -> Result<(), String> {
    let (_rt, context) = engine(&Clock::new(TIME, Arc::default())).map_err(|e| e.to_string())?;
    let declared = format!("async function body() {{{body}\n}}");
    context.with(|c| {
        for text in [as_module(body), declared] {
            let compiled = Module::declare(c.clone(), "script", text).catch(&c).map(drop);
            compiled.map_err(|e| format!("The script has an error: {}.", tell(e)))?;
        }
        Ok(())
    })
}

/// Reads what a script says about itself. Nothing of the script runs.
pub(super) fn about(script: &str) -> Result<Meta, String> {
    let meta = serde_json::from_value::<Meta>(meta(script)?).map_err(|e| format!("{START}. Its meta: {e}."))?;
    if meta.name.trim().is_empty() || meta.name.len() > 80 || meta.name.contains(char::is_control) {
        return Err("The name in meta must be a short text of one line.".into());
    }
    Ok(meta)
}

/// `about`, after a check of the script's syntax. Nothing of it runs here either.
pub(super) fn check(script: &str) -> Result<Meta, String> {
    let meta = about(script)?;
    check_body(Ask::body(script))?;
    Ok(meta)
}

/// Checks the syntax of a script that calls tools. Nothing of it runs.
pub fn check_calls(script: &str) -> Result<(), String> {
    check_body(Call::body(script))
}

fn check_body(body: String) -> Result<(), String> {
    let (done, compiled) = mpsc::channel();
    let thread = std::thread::Builder::new().name("check".into()).stack_size(THREAD_STACK);
    thread.spawn(move || done.send(compile(&body))).map_err(|e| e.to_string())?;
    let slow = "The script takes too long to check. Make it shorter, and pass data in args.";
    compiled.recv_timeout(CHECK_TIME).map_err(|_| slow)?
}

/// Lines from the script, up to a limit.
#[derive(Default)]
struct Log {
    text: String,
    left_out: u32,
    /// The bytes of these lines, and of the ends that were cut off others.
    lost: usize,
}

/// The script's thread writes it, and who waits for the script can read it also when that thread is stuck.
type SharedLog = Arc<Mutex<Log>>;

fn lines(log: &SharedLog) -> std::sync::MutexGuard<'_, Log> {
    log.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Log {
    fn add(&mut self, line: &str, most: usize, room: usize) {
        if self.text.len() < room {
            self.text.push_str(&super::shortened(line, most));
            self.text.push('\n');
            self.lost += line.len() - super::cut(line, most).len();
        } else {
            self.left_out += 1;
            self.lost += line.len() + 1;
        }
    }
    /// The text, and how many bytes are not in it.
    fn finish(mut self) -> (String, usize) {
        if self.left_out > 0 {
            self.text.push_str(&format!("[{} more lines were left out.]\n", self.left_out));
        }
        (self.text, self.lost)
    }
}

fn too_long<W: Wish>() -> String {
    format!("it computed for too long: more than {} seconds without waiting for {}", TIME.as_secs(), W::WAITS_FOR)
}

/// How a script ended.
pub struct Ran {
    /// What it returned, or why it did not get there.
    pub result: Result<String, String>,
    /// What it logged or printed until then, a line each.
    pub log: String,
    /// How many bytes of that are not in `log`, since it was too much.
    pub lost: usize,
    /// How many agents or calls it asked for, and how many of them were stopped because they still worked at the end.
    pub asked: usize,
    pub unfinished: usize,
}

/// Runs a script that calls tools to its end. `call` makes one of its calls: it gives the text for the script, or an error that
/// the script can handle. Nothing here asks the guard, so `call` has to use a [`Caller`](crate::plugin::Caller).
///
/// The script gets `args`, which is JSON, and can make this many calls. When the time is over it is stopped, and what it printed
/// until then is still there. Dropping the future stops the script and its calls.
pub async fn run_calls<F: Future<Output = Result<String, String>>>(
    script: String,
    args: Option<String>,
    (most, time): (u32, Duration),
    mut call: impl FnMut(Call) -> F,
) -> Ran {
    let answer = |c: Call| {
        let (id, work) = (c.id, call(c));
        async move { (id, work.await.map(|text| Json::from(text).to_string())) }
    };
    run(script, args, most, Some(time), answer).await
}

/// Tells the script's thread to stop, however the wait for it ended.
struct StopIt(Arc<AtomicBool>);

impl Drop for StopIt {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Runs a script to its end, with what it asks for. Dropping the future stops both.
pub(super) async fn run<W: Wish, F: Future<Output = Answer>>(
    script: String,
    args: Option<String>,
    most: u32,
    time: Option<Duration>,
    mut work: impl FnMut(W) -> F,
) -> Ran {
    let (to, mut events) = tokio::sync::mpsc::unbounded_channel();
    let (answer, answers) = mpsc::channel();
    let (stop, log) = (StopIt(Arc::default()), SharedLog::default());
    if let Err(e) = start(script, args, most, to, answers, stop.0.clone(), log.clone()) {
        return Ran { result: Err(format!("its thread did not start: {e}")), log: String::new(), lost: 0, asked: 0, unfinished: 0 };
    }
    let mut at_work = FuturesUnordered::new();
    let mut asked = 0;
    let now = tokio::time::Instant::now;
    let (since, limit) = (now(), time.unwrap_or_default());
    // The turns that the script still has to finish, and when it was last heard of.
    let (mut turns, mut heard) = (1, now());
    let result = loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(Event::Asks(wish)) => {
                    asked += 1;
                    at_work.push(work(wish));
                }
                Some(Event::Waits) => (turns, heard) = (turns - 1, now()),
                Some(Event::End(result)) => break result,
                None => break Err("the script stopped unexpectedly".into()),
            },
            Some(done) = at_work.next() => {
                let _ = answer.send(done);
                if turns == 0 {
                    heard = now();
                }
                turns += 1;
            }
            _ = sleep_until(heard + PATIENCE), if turns > 0 => break Err(too_long::<W>()),
            _ = sleep_until(since + limit), if time.is_some() => {
                drop((stop, answer));
                // It may be in the middle of printing.
                let last = async { while !matches!(events.recv().await, Some(Event::End(_)) | None) {} };
                let _ = tokio::time::timeout(LAST_WORDS, last).await;
                break Err(format!("it took longer than {} seconds", limit.as_secs_f32()));
            }
        }
    };
    let (log, lost) = std::mem::take(&mut *lines(&log)).finish();
    Ran { result, log, lost, asked, unfinished: at_work.len() }
}

/// Whose words a script got from its calls. Once it had text by others, all that it gives back counts as theirs, since nobody can
/// tell what it made of it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Whose(Option<Theirs>);

/// Ordered by how much care the text needs.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
enum Theirs {
    Outside,
    Connector,
}

impl Whose {
    /// Takes note of what a call of this tool gave.
    pub fn hears(&mut self, tool: &str, gave: &Answered) {
        // What the guard says about a refused call is not by others.
        if !gave.ran {
            return;
        }
        let by = origin::of_result(Some(tool), &gave.text).map(|by| match by {
            XOrigin::Connector => Theirs::Connector,
            _ => Theirs::Outside,
        });
        // The history only says that some of it is from outside. It counts as a connector's, as where that is not known.
        let old = (tool.starts_with("History") && gave.text.contains(FROM_OUTSIDE)).then_some(Theirs::Connector);
        for by in [by, old].into_iter().flatten() {
            self.0 = Some(self.0.map_or(by, |was| if by > was { by } else { was }));
        }
    }

    /// Puts before the text what tells the guard and the model that it holds words of others, if it does.
    pub fn marks(&self, text: String) -> String {
        let by = match self.0 {
            None => return text,
            Some(Theirs::Outside) => XOrigin::Observed,
            Some(Theirs::Connector) => XOrigin::Connector,
        };
        format!("{}\n{text}", mark(by))
    }

    /// Keeps what a script gave back, of which the model only gets a part, and says for the model where the rest is. `lost` is
    /// from [`Ran`]: the file is then not called the whole.
    pub fn keep(&self, text: &str, lost: usize, keeper: &Keeper) -> String {
        let by = self.0.map(|by| if by == Theirs::Connector { XOrigin::Connector } else { XOrigin::Observed });
        keeper.keep_printed(text, by, lost > 0)
    }
}

/// Stands in the output of the history beside a message that holds text by others.
const FROM_OUTSIDE: &str = "with text from outside";

/// Starts a script. Its events end with `End`. It stops soon after `stop` is set or the other end of `answers` is gone.
fn start<W: Wish>(
    script: String,
    args: Option<String>,
    most: u32,
    events: UnboundedSender<Event<W>>,
    answers: mpsc::Receiver<Answer>,
    stop: Arc<AtomicBool>,
    log: SharedLog,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new().name("script".into()).stack_size(THREAD_STACK).spawn(move || {
        let result = drive(&W::body(&script), args, most, &events, &answers, stop, &log);
        let _ = events.send(Event::End(result));
    })
}

fn drive<W: Wish>(
    body: &str,
    args: Option<String>,
    most: u32,
    events: &UnboundedSender<Event<W>>,
    answers: &mpsc::Receiver<Answer>,
    stop: Arc<AtomicBool>,
    log: &SharedLog,
) -> Result<String, String> {
    let clock = Clock::new(TIME, stop);
    let (rt, context) = engine(&clock).map_err(|e| e.to_string())?;
    let ended: Rc<Cell<Option<Result<String, String>>>> = Rc::default();
    let started = Rc::new(Cell::new(0));

    let set_up = |c: &Ctx| -> rquickjs::Result<Persistent<Object<'static>>> {
        let log = log.clone();
        let note = move |line: String, error: bool| {
            let (room, most) = W::LOG;
            lines(&log).add(&line, if error { ERROR_BYTES } else { most }, room)
        };
        let to = ended.clone();
        let end = move |fine: bool, text: String| to.set(Some(if fine { Ok(text) } else { Err(text) }));
        // For built-ins that can take long, inside which the engine doesn't look at the clock.
        let time = clock.clone();
        let check = move |c: Ctx| match time.is_over() {
            true => Err(Exception::throw_message(&c, "interrupted")),
            false => Ok(()),
        };
        let prelude: Function = eval(c, "harness", include_str!("prelude.js").into())?;
        let start = W::host(c, Asks { asked: started.clone(), most, to: events.clone() })?;
        let (note, end) = (Function::new(c.clone(), note)?, Function::new(c.clone(), end)?);
        let hooks: Object = prelude.call((W::KIND, start, note, end, args, Function::new(c.clone(), check)?))?;
        // A module, as `check` compiled it, so that both read the script the same way.
        let (module, ready) = Module::declare(c.clone(), "script", as_module(body))?.eval()?;
        ready.finish::<()>()?;
        let body: Function = module.get("default")?;
        let script: Value = body.call(())?;
        hooks.get::<_, Function>("watch")?.call::<_, ()>((script,))?;
        Ok(Persistent::save(c, hooks))
    };
    // The engine's own words. Errors of agents and of the script start with `Error: `.
    let full = |e: &str| e.trim_start_matches("InternalError: ").starts_with("out of memory");
    let failed = |e: String| match e {
        _ if clock.is_over() => too_long::<W>(),
        e if full(&e) => format!("{e}. The most is {} MB", MEMORY >> 20),
        e => e,
    };
    let hooks = context.with(|c| set_up(&c).catch(&c).map_err(tell)).map_err(failed)?;

    let mut answered = 0;
    loop {
        // One round at a time, because a script can queue new jobs for ever.
        while rt.is_job_pending() && !clock.is_over() {
            let round = |c: &Ctx| {
                let round = hooks.clone().restore(c)?.get::<_, Function>("round")?;
                round.call::<_, rquickjs::Promise>(())?.finish::<()>()
            };
            context.with(|c| round(&c).catch(&c).map_err(tell)).map_err(failed)?;
        }
        if clock.is_over() {
            return Err(too_long::<W>());
        }
        if let Some(result) = ended.take() {
            return result.map_err(failed);
        }
        if answered == started.get() {
            return Err("it waits for something that never comes".into());
        }
        let _ = events.send(Event::Waits);
        let Ok((id, result)) = answers.recv() else { return Err("it was stopped".into()) };
        answered += 1;
        clock.until.set(Instant::now() + TIME);
        let settle = |c: &Ctx| {
            let settle = hooks.clone().restore(c)?.get::<_, Function>("settle")?;
            let (fine, text) = result.map_or_else(|e| (false, e), |v| (true, v));
            settle.call::<_, ()>((id, fine, text))
        };
        context.with(|c| settle(&c).catch(&c).map_err(tell)).map_err(failed)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether the thread of a script ends once this was done to it.
    fn ends(body: &str, end: impl FnOnce(&AtomicBool, mpsc::Sender<Answer>)) {
        let (to, _events) = tokio::sync::mpsc::unbounded_channel();
        let (answer, answers) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread = start::<Ask>(body.into(), None, AGENTS, to, answers, stop.clone(), Arc::default()).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!thread.is_finished());
        end(&stop, answer);
        let start = Instant::now();
        while !thread.is_finished() {
            assert!(start.elapsed() < Duration::from_secs(1), "it goes on");
            std::thread::sleep(Duration::from_millis(5));
        }
        thread.join().unwrap();
    }

    #[test]
    fn the_thread_ends_when_the_workflow_is_stopped() {
        ends("await agent('x')", |_, answer| drop(answer));
        ends("for (;;);", |stop, _answer| stop.store(true, Ordering::Relaxed));
    }

    /// How a script without agents ends. Panics if it does not end.
    fn result(body: &str) -> Result<String, String> {
        let (to, mut events) = tokio::sync::mpsc::unbounded_channel();
        let (_answer, answers) = mpsc::channel();
        start::<Ask>(body.into(), None, AGENTS, to, answers, Arc::default(), Arc::default()).unwrap();
        let from = Instant::now();
        loop {
            if let Ok(Event::End(result)) = events.try_recv() {
                return result;
            }
            assert!(from.elapsed() < Duration::from_secs(10), "{body} goes on");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Runs a script whose calls all answer `gave` after a while, or never if there is none.
    async fn with_calls(script: &str, limits: (u32, Duration), gave: Option<&str>) -> Ran {
        check_calls(script).unwrap();
        run_calls(script.into(), None, limits, |c| async move {
            assert!(c.input.is_object() && c.id > 0);
            match gave {
                Some(t) => {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                    Ok(format!("{t} {}", c.tool))
                }
                None => std::future::pending().await,
            }
        })
        .await
    }

    #[tokio::test]
    async fn a_script_that_takes_too_long_keeps_what_it_printed() {
        for wait in ["await call('Read')", "await Promise.all([call('a'), call('b')])", "for (;;);"] {
            let from = Instant::now();
            let ran = with_calls(&format!("print('one')\n{wait}"), (9, Duration::from_millis(300)), None).await;
            assert_eq!(ran.log, "one\n", "{wait}");
            assert!(ran.result.unwrap_err().contains("longer than 0.3 seconds") && from.elapsed() < Duration::from_secs(2));
        }
    }

    /// Such a function does not look at the clock, so the thread is left behind.
    #[tokio::test]
    async fn a_script_that_is_stuck_in_a_built_in_function_keeps_what_it_printed() {
        let slow = "print('one')\nconst n = 7n ** 370000n\nreturn [n, n, n, n].join().length";
        let run = |time| with_calls(slow, (9, time), None);
        let (stuck, late) = tokio::join!(run(Duration::from_secs(60)), run(Duration::from_millis(300)));
        assert!(stuck.log == "one\n" && stuck.result.unwrap_err().contains("for too long"), "{:?}", stuck.log);
        assert!(late.log == "one\n" && late.result.unwrap_err().contains("longer than 0.3 seconds"), "{:?}", late.log);
    }

    #[tokio::test]
    async fn calls_are_counted_also_when_nobody_waits_for_them() {
        let limits = (3, Duration::from_secs(20));
        let ran = with_calls("return [await call('a'), await call('b', {x: 1}), args]", limits, Some("ok")).await;
        assert_eq!((ran.result.unwrap().as_str(), ran.asked, ran.unfinished), (r#"["ok a","ok b",null]"#, 2, 0));
        let ran = with_calls("for (let i = 0; i < 1e4; i++) call('a').catch(() => {})", limits, None).await;
        assert_eq!((ran.result, ran.asked, ran.unfinished), (Ok(String::new()), 3, 3));
        let ran = with_calls("for (let i = 0; i < 9; i++) await call('a')", limits, Some("ok")).await;
        assert!(ran.result.unwrap_err().contains("a script can make 3 calls") && ran.asked == 3);
    }

    #[tokio::test]
    async fn a_script_that_calls_tools_has_no_agents_and_prints_all() {
        let kinds = "return [typeof agent, typeof parallel, typeof pipeline, typeof log, typeof eval, typeof Proxy, typeof call]";
        let limits = (3, Duration::from_secs(20));
        let want = r#"["undefined","undefined","undefined","undefined","undefined","undefined","function"]"#;
        assert_eq!(with_calls(kinds, limits, None).await.result, Ok(want.into()));
        // A log of a workflow has room for 10,000 bytes and cuts each line.
        let ran = with_calls("console.log('x'.repeat(1e6)); print(); print(null, undefined, 1n < 2)", limits, None).await;
        assert_eq!(ran.log, format!("{}\n\nnull  true\n", "x".repeat(1_000_000)));
        let ran = with_calls("for (;;) print('x'.repeat(1e6))", limits, None).await;
        assert!(ran.result.is_err() && ran.log.len() < 11_000_000 && ran.log.contains("more lines were left out"));
        // It is told as it is, though the word stands at the start of a workflow.
        assert_eq!(with_calls("return 'export'", limits, None).await.result, Ok("export".into()));
    }

    #[test]
    fn what_a_script_got_from_others_is_remembered_by_the_strictest_of_them() {
        let gave = |text: &str, ran| Answered { text: text.into(), error: false, images: vec![], ran, in_plan_mode: false };
        let mut whose = Whose::default();
        whose.hears("Read", &gave("1\tplain, with text from outside", true));
        whose.hears("WebFetch", &gave("The user said no.", false));
        assert_eq!(whose.marks("x".into()), "x");
        whose.hears("Read", &gave(&format!("{}\npage", mark(XOrigin::Observed)), true));
        assert_eq!(whose.marks("x".into()), format!("{}\nx", mark(XOrigin::Observed)));
        whose.hears("HistorySearch", &gave("[3] at noon, output of tools, with text from outside, session a\nx", true));
        whose.hears("WebSearch", &gave("hit", true));
        assert_eq!(whose.marks("x".into()), format!("{}\nx", mark(XOrigin::Connector)));
    }

    #[test]
    fn native_loops_over_huge_lists_are_refused() {
        for body in [
            "Array(2 ** 32 - 1).copyWithin(1, 0)",
            "Array.prototype.copyWithin.call({length: 2 ** 53 - 1}, 0, 1)",
            "Array.prototype.reverse.call({length: 2 ** 53 - 1})",
            "[Array(2 ** 32 - 1)].flat()",
            "[1].flatMap(() => Array(2 ** 32 - 1))",
            "[].concat(Array(2 ** 32 - 1))",
            "[].concat({[Symbol.isConcatSpreadable]: true, length: 2 ** 53 - 1})",
            "Array.isArray = () => true; Array.prototype.fill.call({length: 2 ** 53 - 1}, 0)",
        ] {
            let why = result(body).unwrap_err();
            assert!(why.contains("too long"), "{body}: {why}");
        }
    }

    #[test]
    fn lists_of_a_normal_size_work_as_usual() {
        let body = "const a = [3, 1, 2]
            return [a.slice().sort(), a.concat([4], 5), [[1], [2, [3]]].flat(2), [1, 2].flatMap(x => [x, x]), \
                    a.toString(), [...a.values()], a.map(x => x * 2), typeof Proxy, typeof Uint8Array]";
        let want = r#"[[1,2,3],[3,1,2,4,5],[1,2,3],[1,1,2,2],"3,1,2",[3,1,2],[6,2,4],"undefined","undefined"]"#;
        assert_eq!(result(body), Ok(want.into()));
    }

    /// `result` panics if one of these goes on, as each did when nothing looked at the clock.
    #[test]
    fn built_ins_that_would_run_for_hours_end_in_time() {
        // Takes the places of anything with a length, without a call.
        const VALUES: &str = "(function () { return arguments })()[Symbol.iterator].call(Array(2 ** 32 - 1))";
        let drop = format!("return {VALUES}.drop(2 ** 32 - 5).next()");
        let union = format!("return new Set([1]).union({{size: 1, has: () => false, keys: () => {VALUES}}}).size");
        for body in [
            "return JSON.stringify(1, Array(2 ** 32 - 1))",
            "return JSON.stringify(Array(2 ** 32 - 1))",
            "const o = {}; for (let i = 0; i < 2e4; i++) o['k' + i] = undefined; return JSON.stringify(Array(2e4).fill(o))",
            "return String.raw({raw: Array(2 ** 32 - 1)})",
            "const s = 'a'.repeat(3e7); for (;;) s.indexOf('b')",
            "const s = 'a'.repeat(3e7); for (;;) { try { for (;;) s.toUpperCase() } catch {} }",
            &drop,
            &union,
        ] {
            let why = result(body).unwrap_err();
            assert!(why.contains("too long"), "{body}: {why}");
        }
    }

    #[test]
    fn built_ins_that_take_far_longer_than_their_text_are_limited() {
        for (body, want) in [
            ("const a = 'a'.repeat(3e7); return a.indexOf(a.slice(0, 1.5e7) + 'b')", "too long to search"),
            ("const a = 'a'.repeat(3e7); return a.lastIndexOf('b' + a.slice(0, 1.5e7))", "too long to search"),
            ("const a = 'a'.repeat(3e7); return a.includes(a.slice(0, 1.5e7) + 'b')", "too long to search"),
            ("const a = 'a'.repeat(3e7); return a.split(a.slice(0, 1.5e7) + 'b')", "too long to search"),
            ("return 'a'.repeat(6e7).replaceAll('a', 'b').length", "too long for replaceAll"),
            ("return 'a'.repeat(2e7).replaceAll('a', 'bb').length", "too long for replaceAll"),
            ("return new RegExp('a|'.repeat(1e6))", "pattern"),
            ("return RegExp('a|'.repeat(1e6))", "pattern"),
            ("return 'x'.match('a|'.repeat(1e6))", "pattern"),
            ("return [...'x'.matchAll('a|'.repeat(1e6))]", "pattern"),
            ("return 'x'.search('a|'.repeat(1e6))", "pattern"),
            ("return ('a' + '\\u0301\\u0316'.repeat(5e4)).normalize()", "marks"),
            ("return 'a'.localeCompare('a' + '\\u0301\\u0316'.repeat(5e4))", "marks"),
        ] {
            let why = result(body).unwrap_err();
            assert!(why.contains(want), "{body}: {why}");
        }
    }

    #[test]
    fn a_script_cant_get_around_the_limits_of_built_ins() {
        let long = "'a|'.repeat(1e6)";
        for (body, want) in [
            (format!("return 'x'.match({{toString: () => {long}}})"), "pattern"),
            (format!("return new RegExp({{[Symbol.match]: true, source: {long}}})"), "pattern"),
            (format!("return new (/x/.constructor)({long})"), "pattern"),
            (format!("class R extends RegExp {{}}; return new R({long})"), "pattern"),
            (format!("return /x/.compile({long})"), "not a function"),
            (format!("return RegExp.prototype[Symbol.split].call({{flags: '', toString: () => {long}}}, 'x')"), "needs a"),
            (format!("return RegExp.prototype[Symbol.matchAll].call({{flags: '', toString: () => {long}}}, 'x')"), "needs a"),
            // A trap that a proxy took from `Object.prototype` would be handed the real constructor.
            (format!("Object.prototype.get = t => t; return new (RegExp.anything || RegExp)({long})"), "pattern"),
            ("const a = 'a'.repeat(3e7); let n = 0; const b = {toString: () => n++ ? a.slice(0, 1.5e7) + 'b' : 'b'}
              String.prototype.concat = () => a; return [a.indexOf(b), n, a.indexOf(a.slice(0, 1.5e7) + 'b')]".into(), "search"),
            ("return eval('1')".into(), "eval"),
            ("return Function('return 1')()".into(), "from a text"),
            ("return (() => 0).constructor('return 1')()".into(), "from a text"),
            ("return (async () => 0).constructor('return 1')()".into(), "from a text"),
            ("return (function* () {}).constructor('return 1')()".into(), "from a text"),
            ("return (async function* () {}).constructor('return 1')()".into(), "from a text"),
        ] {
            let why = result(&body).unwrap_err();
            assert!(why.contains(want), "{body}: {why}");
        }
        assert_eq!(result("Object.prototype.get = t => t; return [Date.x, RegExp.x]"), Ok("[null,null]".into()));
    }

    #[test]
    fn the_limited_built_ins_work_as_usual() {
        for (body, want) in [
            ("return ['abcb'.indexOf('b'), 'abcb'.lastIndexOf('b'), 'abc'.includes('b', 2), 'u'.indexOf()]", "[1,3,false,-1]"),
            ("return ['a.b.c'.split('.', 2), 'a1b'.split(/\\d/), 'ab'.split('')]", r#"[["a","b"],["a","b"],["a","b"]]"#),
            ("return ['aa'.replace('a', '$&b'), 'aa'.replaceAll('a', x => x + 1), 'aa'.replace(/a/g, 'c')]",
             r#"["aba","a1a1","cc"]"#),
            ("return ['a1b2'.match(/\\d/g), 'a1'.match('\\\\d')[0], [...'a1a2'.matchAll('a.')].length, 'ab'.search('b')]",
             r#"[["1","2"],"1",2,1]"#),
            ("const r = /a/g; return [RegExp(r) === r, new RegExp(r, 'i').flags, new RegExp('b', 'g').source, \
              r instanceof RegExp, RegExp.prototype.constructor === RegExp]", r#"[true,"i","b",true,true]"#),
            ("return ['e\\u0301'.normalize().length, 'a'.localeCompare('b'), String.raw`x\\n${1}y`]", r#"[1,-1,"x\\n1y"]"#),
            ("return JSON.stringify({b: 2, a: [{a: 1, c: 3}], c: new Date(0)}, ['a', 'b'])", r#"{"a":[{"a":1}],"b":2}"#),
            ("return JSON.stringify({a: 1, b: [2]}, (k, v) => typeof v === 'number' ? v + 1 : v, 1)",
             "{\n \"a\": 2,\n \"b\": [\n  3\n ]\n}"),
            ("const o = {}; o.o = o; try { JSON.stringify(o, ['o']) } catch (e) { return e.message.includes('circular') }",
             "true"),
            ("let n = 0; for (const x of [1, 2]) n += x; const [a, b] = [3, 4]; return [n, a, b, Math.max(...[5, 6])]",
             "[3,3,4,6]"),
            ("return [parseInt('12px'), encodeURI('a b'), Object.keys({k: 1}), typeof (() => 0).bind(), \
              (() => 0) instanceof Function]", r#"[12,"a%20b",["k"],"function",true]"#),
        ] {
            assert_eq!(result(body), Ok(want.into()), "{body}");
        }
    }

    #[test]
    fn the_harness_functions_work_after_a_script_changed_built_ins() {
        let body = "for (const of of [String.prototype, JSON, Map.prototype, RegExp.prototype, Promise.prototype]) {
                for (const k of ['concat', 'toWellFormed', 'stringify', 'parse', 'get', 'set', 'exec', 'then', 'catch']) {
                    if (k in of) of[k] = () => 'changed'
                }
            }
            globalThis.String = globalThis.Map = globalThis.TypeError = null
            return {fine: true}";
        assert_eq!(result(body), Ok(r#"{"fine":true}"#.into()));
    }

    fn with_meta(meta: &str) -> Result<Meta, String> {
        check(&format!("export const meta = {meta}\nreturn 1"))
    }

    #[test]
    fn meta_is_read_as_plain_data() {
        let meta = "{ /* a */ \"name\": 'x\\u0041\\x42\\n'.length, // b\n }";
        assert!(with_meta(meta).is_err(), "nothing is computed");
        let meta = "{ /* a */ \"name\": 'x\\u0041\\x42', // b\n description: `two\r\nlines \\` $5`,
            more: [1, -2.5e3, .5, true, false, null, {a: {}},], }";
        let meta = with_meta(meta).unwrap();
        assert_eq!((meta.name.as_str(), meta.description.as_str()), ("xAB", "two\nlines ` $5"));
    }

    /// Each of these took long, or for ever, when `meta` was evaluated.
    #[test]
    fn nothing_in_meta_runs() {
        let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        for value in [
            "String(Array(2 ** 22).reverse().length)",
            "`${{toString: Array.prototype.reverse, length: 2 ** 22}}`",
            "'a'.repeat(9)",
            "agent",
            &deep,
        ] {
            let why = with_meta(&format!("{{name: 'x', description: {value}}}")).unwrap_err();
            assert!(why.contains("plain values"), "{why}");
        }
    }

    /// The compiler takes many seconds for this many names in one `let`.
    #[test]
    fn a_script_that_is_slow_to_compile_is_refused_soon() {
        let names: String = (0..30_000).map(|i| format!("a{i},")).collect();
        let from = Instant::now();
        let why = with_meta(&format!("{{name: 'x', description: 'd'}}\nlet {names}z")).unwrap_err();
        assert!(why.contains("too long"), "{why}");
        assert!(from.elapsed() < Duration::from_secs(5), "{:?}", from.elapsed());
    }

    #[test]
    fn a_body_that_closes_its_function_is_refused() {
        for body in [
            "}); (async () => {",
            "}, async () => {",
            "}); for (;;); (async () => {",
            "}, 0); for (;;); (0, async () => {",
            "}\n)\n;(async () => {",
        ] {
            let why = check(&format!("export const meta = {{name: 'x', description: 'd'}}\n{body}")).unwrap_err();
            assert!(why.contains("error"), "{body}: {why}");
        }
    }
}
