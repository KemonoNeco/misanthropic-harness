//! The test requests, what a result says about how it came to be, and when two results may be compared.

use crate::computer::Computer;
use crate::servers::{Options, Server};
use crate::tune::{median, Measured, Speeds};
use misan_harness::model::http::{Http, Sizes};
use misan_harness::model::{Message, Model as _, ModelError, Reply, Request, Speed};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;
use std::time::Duration;

/// Goes with the hash of the requests, for people to read.
pub const NAME: &str = "agent-1";
/// How often all requests are sent in one start.
pub const PASSES: usize = 3;

const SYSTEM: &str = include_str!("../requests/system.txt");
const CODE: &str = include_str!("../requests/code.txt");
const SIDE: &str = include_str!("../requests/side.txt");
const FIRST: &str = "What does this file do? Name the three parts that matter most.";
const FOLLOW_UP: &str = "Which of its functions can fail, and what happens then?";
const EDIT: &str = "Write the first forty lines of the file again, exactly as they are, but with the word \"skill\" replaced by \"recipe\" in all comments.";
const JUDGE: &str = "The command is: git log --oneline -20";
const LAST: &str = "What should be tested next?";
/// What the model is taken to have said, so that all requests stay the same whatever it says.
const SAID: [&str; 3] = [
    "It keeps the texts that an agent wrote for later. The parts that matter most are the reading of the folder, the check of each text, and the list for the prompt.",
    "The ones that read and write files can fail. They then return an error with the path, and nothing is changed.",
    "Done. The lines are the same but for that word in the comments.",
];

/// The kinds of request, with the most tokens that are written for each.
const KINDS: [(&str, u32); 5] = [("long prompt", 48), ("follow-up", 64), ("file edit", 256), ("side task", 32), ("after the side task", 48)];

/// One request.
pub struct Ask {
    pub kind: &'static str,
    pub most: u32,
    pub system: String,
    pub messages: Vec<Message>,
}

/// The requests of one pass. No two passes share what they begin with, so none finds its own prompts in the cache of the server.
pub fn requests(pass: usize) -> Vec<Ask> {
    let user = |text: &str| Message::User(text.into());
    let said = |i: usize| Message::Assistant(Reply { text: SAID[i].into(), ..Reply::default() });
    let mut talk = vec![user(&format!("{FIRST}\n\n{CODE}"))];
    let system = format!("Session {pass}.\n{SYSTEM}");
    KINDS
        .iter()
        .enumerate()
        .map(|(i, (kind, most))| {
            let more = match i {
                1 => vec![said(0), user(FOLLOW_UP)],
                2 => vec![said(1), user(EDIT)],
                4 => vec![said(2), user(LAST)],
                _ => vec![],
            };
            talk.extend(more);
            let side = i == 3;
            let (system, messages) = if side { (format!("Session {pass}.\n{SIDE}"), vec![user(JUDGE)]) } else { (system.clone(), talk.clone()) };
            Ask { kind, most: *most, system, messages }
        })
        .collect()
}

pub fn hex(hash: impl AsRef<[u8]>) -> String {
    hash.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// Changes with every byte of the requests, and with what else is sent along.
pub fn requests_hash(server: &dyn Server) -> String {
    let mut h = Sha256::new();
    for ask in (0..=PASSES).flat_map(requests) {
        h.update(format!("{}\0{}\0{}\0{}\0", ask.kind, ask.most, ask.system, serde_json::to_string(&ask.messages).unwrap_or_default()));
    }
    for (name, value) in server.fields() {
        h.update(format!("{name}\0{value}\0"));
    }
    hex(h.finalize())
}

/// A file, by what is in it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Exact {
    pub name: String,
    pub sha256: String,
    pub bytes: u64,
}

/// All that a result depends on.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Identity {
    pub server: String,
    /// As the server names it, and its program with the libraries beside it.
    pub build: String,
    pub program: Exact,
    pub model: Exact,
    /// The cards with their drivers, the memory and the system.
    pub computer: Computer,
    pub options: Options,
    /// How many tokens a conversation can have.
    pub context: Option<u64>,
    pub requests: String,
    pub requests_sha256: String,
}

/// What `bench` found, with everything that it depends on.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Finding {
    pub at: jiff::Timestamp,
    pub identity: Identity,
    pub measured: Measured,
    /// How far the passes lie from each other: 0.02 for 2%.
    pub noise: f64,
}

impl Finding {
    pub fn new(identity: Identity, measured: Measured) -> Finding {
        Finding { at: jiff::Timestamp::now(), noise: measured.noise(), identity, measured }
    }
}

/// What differs or is not known, but for the settings, in words.
pub fn differences(a: &Identity, b: &Identity) -> Vec<String> {
    let mut all = vec![];
    let mut same = |what: &str, a: Option<String>, b: Option<String>| match (a, b) {
        (Some(a), Some(b)) if a == b => {}
        (Some(a), Some(b)) => all.push(format!("{what}: {a} and {b}")),
        // Two things that nobody knows need not be the same.
        (a, b) => all.push(format!("{what}: {} and {}", a.as_deref().unwrap_or("not known"), b.as_deref().unwrap_or("not known"))),
    };
    let file = |f: &Exact| Some(f).filter(|f| !f.sha256.is_empty()).map(|f| format!("{} ({})", f.name, &f.sha256[..f.sha256.len().min(12)]));
    let some = |s: &str| Some(s.to_string()).filter(|s| !s.is_empty());
    same("Server", some(&a.server), some(&b.server));
    same("Build", some(&a.build), some(&b.build));
    same("Program", file(&a.program), file(&b.program));
    same("Model", file(&a.model), file(&b.model));
    let cards = |c: &Computer, of: fn(&crate::computer::Card) -> String| {
        c.cards.as_ref().map(|all| if all.is_empty() { "none".into() } else { all.iter().map(of).collect::<Vec<_>>().join(", ") })
    };
    same("Graphics card", cards(&a.computer, |c| format!("{} with {} MB", c.name, c.memory_mb)), cards(&b.computer, |c| format!("{} with {} MB", c.name, c.memory_mb)));
    same("Driver", cards(&a.computer, |c| c.driver.clone()), cards(&b.computer, |c| c.driver.clone()));
    same("Memory", a.computer.memory_mb.map(|n| format!("{n} MB")), b.computer.memory_mb.map(|n| format!("{n} MB")));
    same("Processor cores", a.computer.cores.map(|n| n.to_string()), b.computer.cores.map(|n| n.to_string()));
    same("System", some(&a.computer.system), some(&b.computer.system));
    same("Context", a.context.map(|n| n.to_string()), b.context.map(|n| n.to_string()));
    same("Requests", file(&Exact { name: a.requests.clone(), sha256: a.requests_sha256.clone(), bytes: 0 }), file(&Exact { name: b.requests.clone(), sha256: b.requests_sha256.clone(), bytes: 0 }));
    all
}

/// Settings that are not the same in both, as `name: old and new`.
pub fn changed(a: &Options, b: &Options) -> Vec<String> {
    let names: std::collections::BTreeSet<_> = a.keys().chain(b.keys()).collect();
    let shown = |o: Option<&String>| o.map_or("not set", |v| if v.is_empty() { "on" } else { v }).to_string();
    names.into_iter().filter(|n| a.get(*n) != b.get(*n)).map(|n| format!("{n}: {} and {}", shown(a.get(n)), shown(b.get(n)))).collect()
}

/// Compares two results. An error says what differs besides the one setting under test.
pub fn compare(a: &Finding, b: &Finding) -> Result<String, String> {
    let mut differ = differences(&a.identity, &b.identity);
    let settings = changed(&a.identity.options, &b.identity.options);
    if settings.len() > 1 {
        differ.push(format!("More than one setting: {}", settings.join("; ")));
    }
    if !differ.is_empty() {
        return Err(format!("These can't be compared, since more than one setting differs:\n{}", differ.join("\n")));
    }
    let (x, y) = (a.measured.speeds(), b.measured.speeds());
    // A difference can only be told from noise if it is larger than the noise of both.
    let noise = 2.0 * a.noise.max(b.noise);
    let line = |what: &str, a: f64, b: f64, unit: &str| {
        let gain = b / a - 1.0;
        let sure = if gain.abs() > noise { "" } else { ", which can be noise" };
        format!("{what}: {a:.1} and {b:.1} {unit} ({:+.1}%{sure})", gain * 100.0)
    };
    Ok([
        settings.first().cloned().unwrap_or("The settings are the same.".into()),
        line("Reads", x.read, y.read, "tokens/s"),
        line("Writes", x.write, y.write, "tokens/s"),
        line("Rounds of an agent", x.turn, y.turn, "in an hour"),
    ]
    .join("\n"))
}

/// A connection to the server on this port.
fn connection(server: &dyn Server, port: u16, key: Option<&str>) -> Http {
    let mut to = Http::new(server.api(), &format!("http://127.0.0.1:{port}/v1"), "bench");
    for (name, value) in server.fields() {
        to = to.with(name, value);
    }
    match key {
        Some(key) => to.key(key),
        None => to,
    }
}

async fn send(to: &Http, ask: &Ask) -> Result<Reply, ModelError> {
    to.reply(Request { system: &ask.system, tools: &[], messages: &ask.messages, max_output: Some(ask.most) }, &mut |_| {}).await
}

/// Sends all requests, after some that don't count. The error is in words.
pub async fn run(server: &dyn Server, port: u16, key: Option<&str>) -> Result<Measured, String> {
    let to = connection(server, port, key);
    let sizes = Sizes::default();
    sizes.find(&to).await;
    let ask = async |ask: &Ask| send(&to, ask).await.map_err(|e| format!("The {} request failed: {}", ask.kind, e.message));
    // The first request after a start can take longer than any later one.
    ask(&requests(0)[3]).await?;
    let (mut samples, mut cached, mut after) = (vec![], vec![], vec![]);
    for pass in 1..=PASSES {
        let mut replies: Vec<(Speed, misan_harness::model::Usage)> = vec![];
        for one in requests(pass) {
            let r = ask(&one).await?;
            let speed = r.speed.filter(|s| s.wrote > 0 && s.wrote_ms > 0.0).ok_or("The server does not say how fast it is, so it can't be measured.")?;
            replies.push((speed, r.usage));
        }
        let (first, all) = (replies[0], &replies);
        if first.1.cached.is_some_and(|c| c * 2 > first.1.input) || first.0.read == 0 || first.0.read_ms <= 0.0 {
            return Err("The server had the test prompt from an earlier time, so how fast it reads can't be measured. Is there a cache on disk?".into());
        }
        let (wrote, wrote_ms) = all.iter().fold((0, 0.0), |(n, ms), (s, _)| (n + s.wrote, ms + s.wrote_ms));
        // As if each reply had its full length, whenever the model stopped.
        let took: f64 = all.iter().zip(KINDS).skip(1).map(|((s, _), (_, most))| s.read_ms + s.wrote_ms * most as f64 / s.wrote as f64).sum();
        samples.push(Speeds { read: first.0.read as f64 * 1000.0 / first.0.read_ms, write: wrote as f64 * 1000.0 / wrote_ms, turn: 3_600_000.0 / took });
        let share = |now: usize, before: usize| Some((all[now].1.cached? as f64 / all[before].1.input.max(1) as f64).min(1.0));
        cached.push(share(1, 0));
        after.push(share(4, 2));
    }
    let middle = |all: Vec<Option<f64>>| all.into_iter().collect::<Option<Vec<_>>>().map(median);
    Ok(Measured { samples, memory_mb: None, context: sizes.of("bench"), cached: middle(cached), cached_after: middle(after) })
}

/// How long a start may take that only has to answer the requests once.
pub const LONGEST: Duration = Duration::from_secs(30 * 60);

impl fmt::Display for Identity {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let known = |s: Option<String>| s.unwrap_or("not known".into());
        writeln!(f, "Server:   {} {}, program {}", self.server, self.build, self.program.sha256)?;
        writeln!(f, "Model:    {}, {} MB, {}", self.model.name, self.model.bytes / 1_048_576, self.model.sha256)?;
        let cards = self.computer.cards.as_ref().map(|all| match &all[..] {
            [] => "none".into(),
            all => all.iter().map(|c| format!("{} with {} MB, driver {}", c.name, c.memory_mb, c.driver)).collect::<Vec<_>>().join("; "),
        });
        writeln!(f, "Card:     {}", known(cards))?;
        writeln!(f, "System:   {}, {} MB of memory, {} cores", self.computer.system, known(self.computer.memory_mb.map(|n| n.to_string())), known(self.computer.cores.map(|n| n.to_string())))?;
        let all: Vec<_> = self.options.iter().map(|(n, v)| crate::plan::shown(n, v)).collect();
        writeln!(f, "Settings: {}", if all.is_empty() { "the server's own".into() } else { all.join(", ") })?;
        writeln!(f, "Context:  {}", known(self.context.map(|n| format!("{n} tokens"))))?;
        write!(f, "Requests: {} {}", self.requests, self.requests_sha256)
    }
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        writeln!(f, "{}", self.identity)?;
        writeln!(f, "Noise:    {:.1}%", self.noise * 100.0)?;
        let known = |s: Option<f64>| s.map_or("not known".into(), |c| format!("{:.0}%", c * 100.0));
        writeln!(f, "Memory:   {}", self.measured.memory_mb.map_or("not known".into(), |n| format!("{n} MB")))?;
        writeln!(f, "From the cache: {} for a follow-up, {} after a side task", known(self.measured.cached), known(self.measured.cached_after))?;
        write!(f, "The model {}.", self.measured.speeds())
    }
}
