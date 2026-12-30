//! The test requests, what a result says about how it came to be, and when two results may be compared.

use crate::computer::Computer;
use crate::servers::{is_key, Aim, Options, Server, HIDDEN};
use crate::tune::{median, spread, Measured, Speeds};
use misan_harness::model::http::{Http, Sizes};
use misan_harness::model::{Message, Model as _, ModelError, Reply, Request, Speed};
use serde::{Deserialize, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::fmt;
use std::time::Duration;

/// Goes with the hash of the requests, for people to read.
pub const NAME: &str = "agent-2";
/// How often all requests are sent in one start.
pub const PASSES: usize = 3;

const SYSTEM: &str = include_str!("../requests/system.txt");
const CODE: &str = include_str!("../requests/code.txt");
const SIDE: &str = include_str!("../requests/side.txt");

/// What one pass asks. No two passes ask for the same answer: a server can guess the next words from all that it wrote before,
/// so it would answer faster from pass to pass, and look faster than it is.
struct Round {
    first: &'static str,
    follow_up: &'static str,
    /// The forty lines from the one that begins like this are written again, with another word in their comments, which stands in the
    /// first of them. No line is asked for twice.
    from: &'static str,
    word: [&'static str; 2],
    judge: &'static str,
    last: &'static str,
    /// What the model is taken to have said to the first two, so that all requests stay the same whatever it says.
    said: [&'static str; 2],
}

const ROUNDS: [Round; PASSES] = [
    Round {
        first: "What does this file do? Name the three parts that matter most.",
        follow_up: "Which of its functions can fail, and what happens then?",
        from: "//! Skills that the agent wrote",
        word: ["skill", "recipe"],
        judge: "git log --oneline -20",
        last: "What should be tested next?",
        said: [
            "It keeps the texts that an agent wrote for later. The parts that matter most are the reading of the folder, the check of each text, and the list for the prompt.",
            "The ones that read and write files can fail. They then return an error with the path, and nothing is changed.",
        ],
    },
    Round {
        first: "When does this code write to the disk? Name three calls that lead to it.",
        follow_up: "Why are uses counted anew once a text has changed?",
        from: "/// Its text changed, so it has to",
        word: ["proof", "trial"],
        judge: "rm -rf target/debug/build",
        last: "Which name in it would you change, and to what?",
        said: [
            "It writes when a text is saved, when one is put away, and when a use of one is counted. The last happens in each conversation that loads a skill.",
            "What was counted before says how the old text did. The new one may be better or worse, so it starts without a good name.",
        ],
    },
    Round {
        first: "What has to be true before a new text is saved? Name three conditions.",
        follow_up: "How does it find out that two texts are too much alike?",
        from: "/// The texts in the arguments of a call.",
        word: ["call", "request"],
        judge: "docker compose up --detach",
        last: "Write a message for the commit of this change.",
        said: [
            "The user has to have corrected the agent, the quote of that has to be exact, and there must be room for one more. A text that is too long is turned down.",
            "It compares the words that both have, and turns down a new one if the share of them is too high. The limit is a number at the top.",
        ],
    },
];
/// What the model is taken to have said after it wrote the lines.
const DONE: &str = "Done. The lines are the same but for that word in the comments.";

/// The kinds of request, with the most tokens that are written for each.
const KINDS: [(&str, u32); 5] = [("long prompt", 48), ("follow-up", 64), ("file edit", 256), ("side task", 32), ("after the side task", 48)];

/// One request.
pub struct Ask {
    pub kind: &'static str,
    pub most: u32,
    pub system: String,
    pub messages: Vec<Message>,
}

/// A side task: whether this command may run.
fn judge(session: usize, command: &str) -> Ask {
    let (kind, most) = KINDS[3];
    let messages = vec![Message::User(format!("The command is: {command}"))];
    Ask { kind, most, system: format!("Session {session}.\n{SIDE}"), messages }
}

/// The requests of one pass, which is a number from 1 to [`PASSES`]. No two passes share what they begin with, so none finds its own
/// prompts in the cache of the server.
pub fn requests(pass: usize) -> Vec<Ask> {
    let round = &ROUNDS[pass - 1];
    let user = |text: String| Message::User(text);
    let said = |text: &str| Message::Assistant(Reply { text: text.into(), ..Reply::default() });
    let [old, new] = round.word;
    let edit = format!(
        "Write the forty lines from \"{}\" on again, exactly as they are, but with the word \"{old}\" replaced by \"{new}\" in all comments.",
        round.from
    );
    let mut talk = vec![user(format!("{}\n\n{CODE}", round.first))];
    let system = format!("Session {pass}.\n{SYSTEM}");
    KINDS
        .iter()
        .enumerate()
        .map(|(i, (kind, most))| {
            if i == 3 {
                return judge(pass, round.judge);
            }
            talk.extend(match i {
                1 => vec![said(round.said[0]), user(round.follow_up.into())],
                2 => vec![said(round.said[1]), user(edit.clone())],
                4 => vec![said(DONE), user(round.last.into())],
                _ => vec![],
            });
            Ask { kind, most: *most, system: system.clone(), messages: talk.clone() }
        })
        .collect()
}

/// Goes ahead of all others and does not count, since the first request after a start can take longer than any later one.
fn warm_up() -> Ask {
    judge(0, "git status --short")
}

pub fn hex(hash: impl AsRef<[u8]>) -> String {
    hash.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// Changes with every byte of the requests, and with what else is sent along.
pub fn requests_hash(server: &dyn Server) -> String {
    let mut h = Sha256::new();
    for ask in std::iter::once(warm_up()).chain((1..=PASSES).flat_map(requests)) {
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

/// A key has no place in a result, which can end up anywhere, and makes no difference to what was measured.
fn without_keys(options: &Options) -> Options {
    options.iter().map(|(n, v)| (n.clone(), if is_key(n) { HIDDEN.into() } else { v.clone() })).collect()
}

fn saved<S: Serializer>(options: &Options, to: S) -> Result<S::Ok, S::Error> {
    without_keys(options).serialize(to)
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
    /// Without the keys among them once it is saved.
    #[serde(serialize_with = "saved")]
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
    same("Processor threads", a.computer.threads.map(|n| n.to_string()), b.computer.threads.map(|n| n.to_string()));
    same("System", some(&a.computer.system), some(&b.computer.system));
    same("Context", a.context.map(|n| n.to_string()), b.context.map(|n| n.to_string()));
    same("Requests", file(&Exact { name: a.requests.clone(), sha256: a.requests_sha256.clone(), bytes: 0 }), file(&Exact { name: b.requests.clone(), sha256: b.requests_sha256.clone(), bytes: 0 }));
    all
}

/// Settings that are not the same in both, as `name: old and new`.
pub fn changed(a: &Options, b: &Options) -> Vec<String> {
    let (a, b) = (without_keys(a), without_keys(b));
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
        return Err(format!("These can't be compared, since more than the setting under test differs:\n{}", differ.join("\n")));
    }
    let (x, y) = (a.measured.speeds(), b.measured.speeds());
    let line = |what: &str, aim: Aim, unit: &str| {
        // The passes don't do the same work, so each is compared with the same one of the other result. Gains that lie far from each
        // other can be noise.
        let gains = b.measured.passes_by(&a.measured, aim);
        let gain = median(gains.iter().copied()) - 1.0;
        let sure = if spread(&gains).is_some_and(|s| gain.abs() > 2.0 * s) { "" } else { ", which can be noise" };
        format!("{what}: {:.1} and {:.1} {unit} ({:+.1}%{sure})", x.of(aim), y.of(aim), gain * 100.0)
    };
    Ok([
        settings.first().cloned().unwrap_or("The settings are the same.".into()),
        line("Reads", Aim::Read, "tokens/s"),
        line("Writes", Aim::Write, "tokens/s"),
        line("Rounds of an agent", Aim::Turn, "in an hour"),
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
    ask(&warm_up()).await?;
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
        let number = |n: Option<u64>| known(n.map(|n| n.to_string()));
        let c = &self.computer;
        writeln!(f, "System:   {}, {} MB of memory, {} cores, {} threads", c.system, number(c.memory_mb), number(c.cores), number(c.threads))?;
        let all: Vec<_> = self.options.iter().map(|(n, v)| crate::plan::shown(n, v)).collect();
        writeln!(f, "Settings: {}", if all.is_empty() { "the server's own".into() } else { all.join(", ") })?;
        writeln!(f, "Context:  {}", known(self.context.map(|n| format!("{n} tokens"))))?;
        write!(f, "Requests: {} {}", self.requests, self.requests_sha256)
    }
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        writeln!(f, "{}", self.identity)?;
        writeln!(f, "Noise:    {:.1}% between the passes", self.noise * 100.0)?;
        let known = |s: Option<f64>| s.map_or("not known".into(), |c| format!("{:.0}%", c * 100.0));
        writeln!(f, "Memory:   {}", self.measured.memory_mb.map_or("not known".into(), |n| format!("{n} MB")))?;
        writeln!(f, "From the cache: {} for a follow-up, {} after a side task", known(self.measured.cached), known(self.measured.cached_after))?;
        write!(f, "The model {}.", self.measured.speeds())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Q5: a server that guesses ahead from its own answers gets nothing from the pass before.
    #[test]
    fn no_pass_asks_for_what_another_one_asked() {
        let last = |a: &Ask| match a.messages.last() {
            Some(Message::User(text)) => text.replace(CODE, ""),
            other => panic!("{other:?}"),
        };
        let mut all: Vec<String> = (1..=PASSES).flat_map(requests).map(|a| last(&a)).chain([last(&warm_up())]).collect();
        let many = all.len();
        all.sort();
        all.dedup();
        assert_eq!((many, all.len()), (PASSES * KINDS.len() + 1, many));
        // The lines that are written again are other ones each time, all there, and with something to change.
        let lines: Vec<&str> = CODE.lines().collect();
        let mut from: Vec<usize> = ROUNDS.iter().map(|r| {
            let found: Vec<usize> = (0..lines.len()).filter(|i| lines[*i].starts_with(r.from)).collect();
            assert_eq!(found.len(), 1, "{}", r.from);
            assert!(lines[found[0]].to_lowercase().contains(r.word[0]), "{}", r.from);
            found[0]
        }).collect();
        from.push(lines.len());
        assert!(from.windows(2).all(|w| w[0] + 40 <= w[1]), "{from:?}");
    }

    /// Q5: the passes are samples of the same thing, so none may be much more work than another.
    #[test]
    fn each_pass_is_as_much_work_as_the_others() {
        let work = |pass: usize| -> Vec<(u32, usize)> {
            requests(pass).iter().map(|a| (a.most, a.system.len() + serde_json::to_string(&a.messages).unwrap().len())).collect()
        };
        let first = work(1);
        for pass in 2..=PASSES {
            for ((most, long), (other_most, other_long)) in first.iter().zip(work(pass)) {
                // So many characters are about 25 tokens.
                assert!(*most == other_most && long.abs_diff(other_long) <= 100, "pass {pass}: {long} and {other_long}");
            }
        }
    }

    /// Q3: a result names the settings, but no key.
    #[test]
    fn a_result_holds_no_key() {
        let with = |key: &str| Identity { options: Options::from([("api-key".into(), key.into()), ("threads".into(), "4".into())]), ..Identity::default() };
        let one = with("abc-1");
        let text = serde_json::to_string(&one).unwrap();
        assert!(!text.contains("abc") && !one.to_string().contains("abc") && text.contains("threads"), "{text}");
        // As it is read again, it still counts as the same settings, and another key is no other setting.
        let read: Identity = serde_json::from_str(&text).unwrap();
        assert!(changed(&read.options, &one.options).is_empty() && changed(&one.options, &with("abc-2").options).is_empty());
        assert_eq!(changed(&Options::new(), &Options::from([("api-key".into(), "abc".into())])), ["api-key: not set and (hidden)"]);
    }

    /// Q4.
    #[test]
    fn a_processor_with_other_threads_is_another_computer() {
        let with = |threads| Identity { computer: Computer { threads, ..Computer::default() }, ..Identity::default() };
        let differs = |a, b| differences(&with(a), &with(b)).iter().any(|d| d.starts_with("Processor threads"));
        assert!(differs(Some(16), Some(8)) && differs(None, Some(8)) && !differs(Some(8), Some(8)));
    }
}
