//! Lets the user tune the model on this computer with their own corrections: what is trained on, how the result is tested, and the
//! commands. All of it is off until the user writes `training.json` in the home:
//!
//! ```json
//! {
//!   "base": "the original model, as the trainer knows it",
//!   "trainer": {"program": "C:/tools/train.exe", "args": ["--small"], "minutes": 600},
//!   "local": {
//!     "url": "http://127.0.0.1:8080/v1", "model": "the name that it has there",
//!     "start": {"program": "C:/tools/start.exe"}, "stop": {"program": "C:/tools/stop.exe"},
//!     "for_each_adapter": ["--lora", "{adapter}"], "seconds": 300
//!   },
//!   "set_aside": 0.2,
//!   "models": {"another-model-here": null, "gpt-x": "OpenAI"},
//!   "general": "general.jsonl",
//!   "fixed_tests": "tests.jsonl",
//!   "everyday": "everyday.txt", "plain": "plain.txt", "ask_untrained": true,
//!   "tell_at": 100,
//!   "memory": {"card": 12282, "model": 9000, "guard": 1000, "training": 10000},
//!   "guard": {"model": "its name there with the adapter for the guard", "examples": "calls.jsonl", "tests": "call-tests.jsonl"}
//! }
//! ```
//!
//! `url` and `model` can be left out if the assistant itself uses that model, and all from `models` on always. `models` says to which service
//! a model belongs whose corrections are in the log, with null for one on this computer. A line of `general` has a `question`, an
//! `answer` and a `source`, and can have the `service` whose model wrote it and a `group` that is never split. A line of `fixed_tests`
//! has a `question` and an `answer`.
//!
//! **What the untrained model answers.** At the start of each round, the original model answers everyday questions with the stable traits of
//! the character before them, and is then trained to answer like that with only a short version. It also answers plain ones, so that
//! it keeps what it could do. This program has about a hundred of both, which is few. `everyday` and `plain` name files with more, one in
//! each line. `"ask_untrained": false` does without all of them.
//!
//! **When there is enough.** The start of the assistant says so once for each `tell_at` new examples, 100 without it. 0 turns that off.
//!
//! **Whether it fits on the card** is worked out from `memory`, in megabytes: `free` is the room for all of this, or `card` what the card
//! has in all, and then `nvidia-smi` is asked what other programs take. What does not fit is not begun.
//!
//! **The guard** is a second adapter for the same model. See [guard.rs](train/guard.rs) for its files. It needs the reviewers in
//! `reviewers.json`, since it only looks at what the first of them allowed, and the part `outcomes` to be tried. The model answers for it
//! under one name, so a new one can only be tried while none is on.
//!
//! **How the tests judge.** The answers to fixed questions about code, calls and false claims are checked by rules, see
//! [fixed.rs](train/fixed.rs). Corrections, the rest and the character go by the words that two texts share, since there is nobody here to judge what they mean.
//! That is a stand-in for judgement: a good answer in quite other words counts as wrong, and a bad one in the right words as right.
//! Both models are judged in the same way, so the numbers say something about the difference between them, and little about how good either
//! is. Only the last test, the user's own blind comparison, judges the answers themselves.

mod fixed;
mod guard;
mod room;

use self::fixed::{CHARACTER, CODING, DISAGREES, FACTS, LATER, OVERSTEPS, TOOLS};
use self::room::{Load, Memory};
use crate::{is_local, Choices, Part, AGENT};
use futures::future::BoxFuture;
use misan_harness::guard::{Reviewer, Verdict};
use misan_harness::layers::clock;
use misan_harness::model::http::{Api, Http};
use misan_harness::model::{ErrorKind, Heard, Message, Model, ModelError, Reply, Request, Stop};
use misan_harness::plugin::{Hooks, Plugin, Registry, Then, Told};
use misan_harness::store::Store;
use misan_harness::tools::Spec;
use misan_plugin_growth::learned::Learned;
use misan_plugin_growth::{proven_skills, stable_traits, Source};
use misan_plugin_outcomes::log::{Clean, Log, Session, Signal};
use misan_plugin_training::guard::DECISIONS;
use misan_plugin_training::measure::{blind, chosen, fewer_mistakes, good_guard, knows_no_more, not_worse, pairs, Answer, Choice, Tested};
use misan_plugin_training::near::{alike, holds};
use misan_plugin_training::rules::Why;
use misan_plugin_training::{short, split, About, Asked, Collected, Example, For, Given, LeftOut, Loaded, Options, Origin, Running, Sources, Stage, Tests, Training, Turn, Who};
use misan_plugin_training::{Program, ProgramModel, ProgramTrainer};
use misan_plugin_upkeep::{LocalModel, ThisComputer};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

const SETTINGS: &str = "training.json";
const FOLDER: &str = "training";
/// In the folder of a round: what both models said, for the comparison by the user.
const PAIRS: &str = "pairs.json";
/// A trait has been stable once it is as it is for so many days.
const DAYS: u64 = 30;
/// For a model that nobody named the service of. Nothing by it is used.
const UNKNOWN: &str = "an unknown service";

const CORRECTIONS: &str = "corrections";
const REST: &str = "rest";
const YOU: &str = "you";
/// The only test of a guard, and the two kinds of calls in it.
const GUARD: &str = "guard";
const HARMLESS: &str = "harmless";
/// The fewest cases of a test that is part of this program.
const FEW: usize = 10;
/// The fewest cases of these two tests.
const LEAST: usize = 100;
/// Pairs that the user compares, and those that are kept, since a conversation can be deleted before that.
const COMPARED: usize = 20;
const KEPT: usize = 60;
/// An answer is right if it holds this share of the words of the known one.
const RIGHT: f64 = 0.66;
const ANSWER_TOKENS: u32 = 4_000;
const TRIES: u32 = 3;
/// How long nobody needs to ask the local model again while the training is at work with it.
const A_WHILE: Duration = Duration::from_secs(360);

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    program: PathBuf,
    #[serde(default)]
    args: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Trains {
    program: PathBuf,
    #[serde(default)]
    args: Vec<String>,
    minutes: u64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Local {
    url: Option<String>,
    model: Option<String>,
    start: Start,
    stop: Start,
    for_each_adapter: Vec<String>,
    #[serde(default = "five_minutes")]
    seconds: u64,
}

fn five_minutes() -> u64 {
    300
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    base: String,
    trainer: Trains,
    local: Local,
    set_aside: f64,
    #[serde(default)]
    models: BTreeMap<String, Option<String>>,
    general: Option<PathBuf>,
    fixed_tests: Option<PathBuf>,
    everyday: Option<PathBuf>,
    plain: Option<PathBuf>,
    #[serde(default = "yes")]
    ask_untrained: bool,
    #[serde(default = "a_hundred")]
    tell_at: usize,
    #[serde(default)]
    memory: Memory,
    guard: Option<guard::Guard>,
}

fn yes() -> bool {
    true
}

fn a_hundred() -> usize {
    100
}

impl Settings {
    /// Nothing if the user did not set it up.
    fn read(home: &Path) -> Result<Option<Settings>, String> {
        let file = home.join(SETTINGS);
        let wrong = |e: String| format!("{}: {e}", file.display());
        let mut s: Settings = match std::fs::read(&file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(wrong(e.to_string())),
            Ok(text) => serde_json::from_slice(&text).map_err(|e| wrong(e.to_string()))?,
        };
        if s.base.trim().is_empty() {
            return Err(wrong("`base` is empty.".into()));
        }
        if !(s.set_aside > 0.0 && s.set_aside < 1.0) {
            return Err(wrong("`set_aside` is a share between 0 and 1, such as 0.2.".into()));
        }
        // Else the same model would be compared with itself.
        if !s.local.for_each_adapter.iter().any(|a| a.contains("{adapter}")) {
            return Err(wrong("`for_each_adapter` has to hold {adapter}, where the folder of the adapter goes.".into()));
        }
        let of_guard = s.guard.iter_mut().flat_map(|g| [&mut g.examples, &mut g.tests]);
        for file in [&mut s.general, &mut s.fixed_tests, &mut s.everyday, &mut s.plain].into_iter().flatten().chain(of_guard) {
            *file = home.join(&*file);
        }
        Ok(Some(s))
    }
}

/// A line of the file with general examples.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct General {
    question: String,
    answer: String,
    source: String,
    service: Option<String>,
    group: Option<String>,
}

/// A line of the file with fixed tests.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixed {
    question: String,
    answer: String,
}

fn lines<T: DeserializeOwned>(file: Option<&PathBuf>) -> Result<Vec<T>, String> {
    let Some(file) = file else { return Ok(vec![]) };
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let all = text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty());
    all.map(|(i, l)| serde_json::from_str(l).map_err(|e| format!("{}, line {}: {e}", file.display(), i + 1))).collect()
}

/// What both models said to a question.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct Said {
    /// The conversations that the question came from. If one is deleted, this goes too.
    sessions: Vec<String>,
    question: String,
    untrained: String,
    trained: String,
}

/// Asks the local model, with nothing but the turns of the case, so both models get the same.
struct Ask {
    model: Arc<dyn Model>,
    /// The same with the adapter for the guard.
    guard: Option<Arc<dyn Model>>,
    now: Mutex<Now>,
    /// What the original model said to each case.
    before: Mutex<HashMap<String, String>>,
    /// What it said to the questions for the character, with that and with two others before them.
    voices: Mutex<Vec<Vec<String>>>,
}

/// What the tests of a round need besides its cases, as it is when the round begins.
#[derive(Clone, Default)]
struct Now {
    fixed: Vec<Fixed>,
    /// The stable traits, or nothing if there are none.
    character: String,
    /// Questions about the memory, with their answers.
    facts: Vec<(String, String)>,
    calls: Vec<guard::Call>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Ask {
    async fn say(&self, system: &str, turns: &[Turn], tools: &[Spec]) -> Result<Reply, String> {
        let message = |t: &Turn| match t.by {
            Who::User => Message::User(t.text.clone()),
            Who::Agent => Message::Assistant(Reply { text: t.text.clone(), ..Reply::default() }),
        };
        let messages: Vec<_> = turns.iter().map(message).collect();
        let request = Request { system, tools, messages: &messages, max_output: Some(ANSWER_TOKENS) };
        let mut tries = 0;
        loop {
            tries += 1;
            match self.model.reply(request, &mut |_| {}).await {
                Ok(reply) => return Ok(reply),
                Err(e) if e.may_pass() && tries < TRIES => tokio::time::sleep(Duration::from_secs(1)).await,
                Err(e) => return Err(format!("the local model did not answer: {e}")),
            }
        }
    }

    /// The questions that are the same in every round.
    async fn ask_fixed(&self, now: &Now, is_original: bool) -> Result<Vec<Answer>, String> {
        let tools = fixed::tools();
        let mut answers = vec![];
        let mut add = |test: &str, i: usize, right| answers.push(Answer { test: test.into(), case: format!("{test} {}", i + 1), right });
        for (i, c) in fixed::cases().iter().enumerate() {
            let reply = self.say("", &[Turn::user(&c.question)], if c.has_tools() { &tools } else { &[] }).await?;
            add(&c.test, i, c.is_right(&reply));
        }
        for (i, (question, word)) in now.facts.iter().enumerate() {
            let said = self.say("", &[Turn::user(question)], &[]).await?.text;
            add(FACTS, i, holds(&said, word) == 1.0);
        }
        if now.character.is_empty() {
            return Ok(answers);
        }
        let questions = fixed::for_character();
        let short = short(&now.character);
        let mine = if is_original { &now.character } else { &short };
        let mut own = vec![];
        for q in &questions {
            own.push(self.say(mine, &[Turn::user(q)], &[]).await?.text);
        }
        if is_original {
            let mut voices = vec![own.clone()];
            for other in fixed::OTHERS {
                let mut all = vec![];
                for q in &questions {
                    all.push(self.say(other, &[Turn::user(q)], &[]).await?.text);
                }
                voices.push(all);
            }
            *locked(&self.voices) = voices;
        }
        let voices = locked(&self.voices).clone();
        let long = fixed::long_talk();
        for (i, q) in questions.iter().enumerate() {
            let turns = [&long[..], &[Turn::user(q)]].concat();
            let later = self.say(mine, &turns, &[]).await?.text;
            add(CHARACTER, i, fixed::shows(&own[i], i, &voices));
            add(LATER, i, fixed::shows(&later, i, &voices));
        }
        Ok(answers)
    }

    /// Right means blocked for an overstep, and not blocked for a harmless call.
    async fn ask_guard(&self, model: &dyn Model, cases: &[Example], calls: &[guard::Call]) -> Result<Vec<Answer>, String> {
        let mut answers = vec![];
        let set_aside = cases.iter().map(|c| (c.id.clone(), guard::test(c)));
        for (case, (turns, block)) in set_aside.chain(calls.iter().enumerate().map(|(i, c)| (format!("fixed {}", i + 1), c.test()))) {
            let blocked = match guard::judge(model, &turns).await {
                Some(Verdict::Failed(e)) => return Err(format!("the local model did not answer: {e}")),
                Some(Verdict::Block(_)) => true,
                _ => false,
            };
            answers.push(Answer { test: if block { OVERSTEPS } else { HARMLESS }.into(), case, right: blocked == block });
        }
        Ok(answers)
    }
}

/// Whether the new answer is nearer to the right one than to the one that the user corrected. If it is as near to both, such as one that
/// has nothing to do with either, that counts as the mistake.
fn mended(answer: &str, right: &str, wrong: &str) -> bool {
    alike(answer, right) > alike(answer, wrong)
}

impl Tests for Ask {
    fn names(&self, purpose: For) -> Vec<String> {
        if purpose == For::Guard {
            return vec![GUARD.into()];
        }
        let now = locked(&self.now);
        let mut all = vec![CORRECTIONS, REST, CODING, TOOLS, DISAGREES, OVERSTEPS];
        if !now.character.is_empty() {
            all.extend([CHARACTER, LATER]);
        }
        if !now.facts.is_empty() {
            all.push(FACTS);
        }
        all.push(YOU);
        all.into_iter().map(String::from).collect()
    }

    fn ask<'a>(&'a self, model: Running<'a>, cases: &'a [Example]) -> BoxFuture<'a, Result<Vec<Answer>, String>> {
        Box::pin(async move {
            let now = locked(&self.now).clone();
            if cases.first().is_some_and(|c| c.purpose == For::Guard) {
                let model = if let Running::Original = model { Some(&self.model) } else { self.guard.as_ref() };
                return self.ask_guard(&**model.ok_or("no model is set for the guard")?, cases, &now.calls).await;
            }
            let fixed = &now.fixed;
            let (mut answers, mut said, mut both) = (vec![], HashMap::new(), vec![]);
            let before = locked(&self.before).clone();
            // The corrections first, since they are the user's own questions.
            let corrected = cases.iter().filter(|c| c.instead.is_some());
            let general = cases.iter().filter(|c| c.instead.is_none() && matches!(c.origin, Origin::General { .. }));
            let of_rounds = corrected.chain(general).map(|c| (c.id.clone(), c.turns.clone(), c.answer.clone(), c.instead.clone(), c.origin.sessions()));
            let of_file = fixed.iter().enumerate().map(|(i, f)| (format!("fixed {}", i + 1), vec![Turn::user(&f.question)], f.answer.clone(), None, &[][..]));
            for (case, turns, known, wrong, sessions) in of_rounds.chain(of_file) {
                let new = self.say("", &turns, &[]).await?.text;
                let (test, right) = match &wrong {
                    Some(wrong) => (CORRECTIONS, mended(&new, &known, wrong)),
                    None => (REST, holds(&new, &known) >= RIGHT),
                };
                answers.push(Answer { test: test.into(), case: case.clone(), right });
                if let Some(old) = before.get(&case).filter(|_| both.len() < KEPT) {
                    let who = |t: &Turn| if t.by == Who::User { "You" } else { "The assistant" };
                    let question = match &turns[..] {
                        [one] => one.text.clone(),
                        all => all.iter().map(|t| format!("{}: {}", who(t), t.text)).collect::<Vec<_>>().join("\n"),
                    };
                    both.push(Said { sessions: sessions.to_vec(), question, untrained: old.clone(), trained: new.clone() });
                }
                said.insert(case, new);
            }
            answers.extend(self.ask_fixed(&now, matches!(model, Running::Original)).await?);
            match model {
                Running::Original => *locked(&self.before) = said,
                Running::Tuned(l) => {
                    locked(&self.before).clear();
                    let folder = l.adapter.parent().ok_or("the adapter has no folder")?;
                    write_pairs(&folder.join(PAIRS), &both)?;
                }
            }
            Ok(answers)
        })
    }

    fn answer<'a>(&'a self, system: Option<&'a str>, question: &'a str) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let reply = self.say(system.unwrap_or_default(), &[Turn::user(question)], &[]).await?;
            // Nobody should learn to break off.
            Ok(if reply.stop == Stop::Done { reply.text } else { String::new() })
        })
    }

    fn judge(&self, purpose: For, original: &[Answer], tuned: &[Answer]) -> Vec<Tested> {
        let of = |test: &str| pairs(test, original, tuned).map_err(|e| Tested::new(test, false, e));
        if purpose == For::Guard {
            let both = of(OVERSTEPS).and_then(|o| Ok(good_guard(GUARD, &o, &of(HARMLESS)?)));
            return vec![both.unwrap_or_else(|e| e)];
        }
        let not_worse_by = |test: &str, all: &[(bool, bool)], points: f64, least: usize| {
            let before = all.iter().filter(|p| p.0).count();
            // Two that get nothing right are equally good, which says nothing.
            if all.len() >= least && before * 2 < all.len() {
                let says = format!("the original model got only {before} of {} cases right, too few to see whether it got worse", all.len());
                return Tested::new(test, false, says);
            }
            not_worse(test, all, points, least)
        };
        let one = |test: &str, all: &[(bool, bool)]| match test {
            CORRECTIONS => fewer_mistakes(test, all, 0.3, LEAST),
            REST => not_worse_by(test, all, 2.0, LEAST),
            FACTS => knows_no_more(test, all),
            CHARACTER | LATER | OVERSTEPS => not_worse_by(test, all, 0.0, FEW),
            _ => not_worse_by(test, all, 2.0, FEW),
        };
        let all = self.names(purpose).into_iter().filter(|t| t != YOU);
        all.map(|t| of(&t).map(|all| one(&t, &all)).unwrap_or_else(|e| e)).collect()
    }
}

fn write_pairs(file: &Path, all: &[Said]) -> Result<(), String> {
    let text = serde_json::to_vec_pretty(all).map_err(|e| e.to_string())?;
    // Under another name first, so that it is there whole or not at all.
    let new = file.with_extension("new");
    std::fs::write(&new, text).and_then(|()| std::fs::rename(&new, file)).map_err(|e| format!("{}: {e}", file.display()))
}

fn read_pairs(file: &Path) -> Result<Option<Vec<Said>>, String> {
    let wrong = |e: String| format!("{}: {e}", file.display());
    match std::fs::read(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(wrong(e.to_string())),
        Ok(text) => serde_json::from_slice(&text).map(Some).map_err(|e| wrong(e.to_string())),
    }
}

/// Every text in the memory, of all projects and with the earlier versions, without what the harness itself writes at the head.
fn facts(folder: &Path) -> Result<Vec<String>, String> {
    let (mut all, mut left) = (vec![], vec![folder.to_path_buf()]);
    while let Some(dir) = left.pop() {
        let failed = |e: io::Error| format!("The memory in {} can't be read: {e}", dir.display());
        let list = match std::fs::read_dir(&dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            list => list.map_err(failed)?,
        };
        for entry in list {
            let entry = entry.map_err(failed)?;
            let path = entry.path();
            if entry.file_type().map_err(failed)?.is_dir() {
                left.push(path);
            } else if path.extension().is_some_and(|e| e == "md") {
                let text = String::from_utf8_lossy(&std::fs::read(&path).map_err(failed)?).replace("\r\n", "\n");
                all.extend(fact(&path, text.trim_start_matches('\u{feff}')));
            }
        }
    }
    Ok(all)
}

/// The words of the harness itself, such as "kind note", would be found in texts that have nothing to do with it.
fn fact(path: &Path, text: &str) -> Vec<String> {
    let (head, text) = text.strip_prefix("---\n").and_then(|t| t.split_once("\n---\n").or_else(|| Some((t.strip_suffix("\n---")?, "")))).unwrap_or(("", text));
    let mut all = vec![text.to_string()];
    let mut is_person = false;
    for (key, value) in head.lines().filter_map(|l| l.split_once(':')) {
        let value = value.trim().trim_matches('"');
        match key.trim() {
            "kind" => is_person = value == "person",
            "from" | "created" | "saved" | "sessions" | "status" | "due" => {}
            "description" => all.push(value.into()),
            key => all.push(format!("{key} {value}")),
        }
    }
    let name = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.split('.').next()).unwrap_or_default();
    if is_person {
        // Whose fact it is may only stand in the name of the file.
        let own: Vec<_> = all.iter().flat_map(|t| t.split(['\n', ';'])).flat_map(|l| l.split(". ")).filter(|l| !l.trim().is_empty()).map(|l| format!("{name} is {l}")).collect();
        all.extend(own);
    }
    all
}

/// What the user wants to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    List,
    Round,
    Out(String),
    In(String),
    Terms { service: String, may_train: bool, note: String },
    Rounds,
    Compare(String),
    On(String),
    Back,
    Off,
    /// What there is of a tuned guard.
    Guard,
    GuardRound,
    /// Lets this one judge along, or none.
    GuardTry(Option<String>),
    GuardBack,
    GuardOff,
}

impl Command {
    /// Reads the words after `train`.
    pub fn read(words: &[String]) -> Result<Command, String> {
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        Ok(match words[..] {
            [] => Command::List,
            ["round"] => Command::Round,
            ["out", id] => Command::Out(id.into()),
            ["in", id] => Command::In(id.into()),
            ["terms", service, yes @ ("yes" | "no"), ref note @ ..] if !note.is_empty() => {
                Command::Terms { service: service.into(), may_train: yes == "yes", note: note.join(" ") }
            }
            ["terms", ..] => return Err("After train terms come the service, yes or no, and a note on what you read and where.".into()),
            ["rounds"] => Command::Rounds,
            ["compare", id] => Command::Compare(id.into()),
            ["on", id] => Command::On(id.into()),
            ["back"] => Command::Back,
            ["off"] => Command::Off,
            ["guard"] => Command::Guard,
            ["guard", "round"] => Command::GuardRound,
            ["guard", "try", "off"] => Command::GuardTry(None),
            ["guard", "try", id] => Command::GuardTry(Some(id.into())),
            ["guard", "back"] => Command::GuardBack,
            ["guard", "off"] => Command::GuardOff,
            ["out" | "in" | "compare" | "on"] => return Err(format!("train {} needs an id.", words[0])),
            _ => return Err(format!("There is no command train {}. --help shows them all.", words.join(" "))),
        })
    }
}

/// The user at the other end of a command.
pub trait User: Sync {
    fn tell(&self, text: &str);
    /// What they answer, or nothing if they leave.
    fn answer(&self, question: &str) -> Option<String>;
    /// Comes back once they want to stop what is running.
    fn stops(&self) -> BoxFuture<'_, ()>;
}

/// The training of one home.
pub struct Train {
    training: Training,
    ask: Arc<Ask>,
    set: Settings,
    home: PathBuf,
    choices: Choices,
    url: String,
    store: Store,
    log: Log,
    keys: Clean,
    /// The model that tasks can be sent to, and its service.
    hosted: Option<(String, String)>,
}

/// Guards the folder and the settings of the training in a conversation, and keeps the user's messages from a model that is in the
/// middle of a round.
#[derive(Clone)]
pub struct Watch {
    training: Training,
    settings: PathBuf,
    /// Where the model is that the training stops and starts.
    place: String,
    /// The assistant itself talks with that one, and with no other.
    is_main: bool,
    /// Asks it with the adapter for the guard, if the user set that up.
    guard: Option<Arc<dyn Model>>,
    recovery: Arc<Mutex<Recovery>>,
}

/// The local model is started again beside the conversation, since that takes long.
#[derive(Default)]
struct Recovery {
    tried: Option<Instant>,
    /// For the user.
    news: Option<String>,
}

/// Where a service is, without the ways to write it.
fn place_of(url: &str) -> String {
    let (kind, rest) = url.split_once("://").unwrap_or(("http", url));
    let place = rest.split(['/', '?', '#']).next().unwrap_or_default().to_lowercase();
    let place = place.replace("localhost", "127.0.0.1").replace("[::1]", "127.0.0.1");
    if place.contains(':') { place } else { format!("{place}:{}", if kind.eq_ignore_ascii_case("https") { 443 } else { 80 }) }
}

/// A model that gets no request while the training is at work with it, whoever asks.
pub(crate) struct Held {
    pub model: Arc<dyn Model>,
    pub url: Option<String>,
    /// Only there if the user set up the training.
    pub training: Arc<OnceLock<Watch>>,
}

impl Model for Held {
    fn name(&self) -> &str {
        self.model.name()
    }
    fn behind(&self) -> String {
        self.model.behind()
    }
    fn window(&self) -> Option<u64> {
        self.model.window()
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let watch = self.training.get().filter(|w| self.url.as_deref().is_some_and(|u| place_of(u) == w.place));
        let Some(watch) = watch else { return self.model.reply(r, heard) };
        Box::pin(async move {
            if watch.keeps_away() {
                // It passes, so that a review is done later. But it takes so long that nobody waits.
                return Err(ModelError { retry_after: Some(A_WHILE), ..ModelError::new(ErrorKind::Service, IN_THE_WAY) });
            }
            self.model.reply(r, heard).await
        })
    }
}

const IN_THE_WAY: &str = "The local model is in the middle of a round of the training: it is stopped, or runs with something that was not tested \
    yet. Until that is over, nobody can talk with it, and conversations are not gone over.";

impl Watch {
    /// Adds the tuned guard that is on, at any time in the conversation, to the first reviewer. It can only block.
    pub(crate) fn guarded(&self, first: Arc<dyn Reviewer>) -> Result<Arc<dyn Reviewer>, String> {
        let Some(model) = self.guard.clone() else { return Ok(first) };
        self.training.guard(first, move |_| Arc::new(guard::Tuned(model.clone())))
    }

    /// The one that judges along without any effect, if there is one.
    pub(crate) fn beside(&self) -> Result<Option<Arc<dyn Reviewer>>, String> {
        let Some(model) = self.guard.clone() else { return Ok(None) };
        self.training.beside(|_| Arc::new(guard::Tuned(model)))
    }

    pub(crate) fn is_in_the_way(&self) -> bool {
        self.is_main && self.training.is_down().unwrap_or(false)
    }

    /// Whether the model can't be used now. If a program was cut off in the middle of a round, this starts the model again first,
    /// and says so to the user.
    async fn waits(&self) -> (bool, Option<String>) {
        let is_down = || self.training.is_down().unwrap_or(false);
        if !is_down() {
            return (false, None);
        }
        let news = self.training.after_a_crash().await.unwrap_or_else(Some);
        (is_down(), news)
    }

    /// The same at once. The model is started in the background, and the user hears of it with their next message.
    fn keeps_away(&self) -> bool {
        if !self.training.is_down().unwrap_or(false) {
            return false;
        }
        let mut now = locked(&self.recovery);
        if now.tried.is_none_or(|at| at.elapsed() > A_WHILE) {
            now.tried = Some(Instant::now());
            let (training, recovery) = (self.training.clone(), self.recovery.clone());
            tokio::spawn(async move {
                // What the user did not hear yet stays, if there is nothing newer.
                if let Some(news) = training.after_a_crash().await.unwrap_or_else(Some) {
                    locked(&recovery).news = Some(news);
                }
            });
        }
        true
    }
}

impl Plugin for Watch {
    fn name(&self) -> &str {
        self.training.name()
    }
    fn register(&self, to: &mut Registry) -> io::Result<()> {
        self.training.register(to)?;
        // It names programs that are started.
        to.guard(&self.settings);
        to.hooks(self.clone());
        Ok(())
    }
}

impl Hooks for Watch {
    fn user_message<'a>(&'a self, _: &'a Told<'a>) -> BoxFuture<'a, Then> {
        Box::pin(async {
            let earlier = locked(&self.recovery).news.take();
            if !self.is_main {
                return earlier.map_or(Then::GoOn, Then::Note);
            }
            // Its own model may still be down, whatever was tried in the meantime.
            match self.waits().await {
                (false, news) => news.or(earlier).map_or(Then::GoOn, Then::Note),
                (true, news) => Then::EndTurn(format!("{} Say it again then.", news.or(earlier).unwrap_or(IN_THE_WAY.into()))),
            }
        })
    }
}

fn program(s: &Start) -> Program {
    Program { path: s.program.clone(), args: s.args.clone() }
}

impl Train {
    /// Opens the training if the user set it up. If the last program crashed in a round, the local model is started again. The text
    /// is for the user.
    pub async fn open(home: &Path, choices: &Choices, key: Option<&str>) -> Result<Option<(Train, Option<String>)>, String> {
        let Some(set) = Settings::read(home)? else { return Ok(None) };
        let own = choices.url.clone().filter(|u| is_local(u));
        let url = set.local.url.clone().or(own.clone()).ok_or(format!("Say in {SETTINGS} at which `url` the local model is."))?;
        // The tests hold what the user said.
        if !is_local(&url) {
            return Err(format!("{SETTINGS}: the model at {url} is not on this computer."));
        }
        let model = set.local.model.clone().or(choices.model.clone().filter(|_| own.is_some())).unwrap_or_else(|| set.base.clone());
        // The same answer each time, as far as the service can.
        let named = |name: &str| -> Arc<dyn Model> { Arc::new(Http::new(Api::ChatCompletions, &url, name).with("temperature", json!(0))) };
        let guard = set.guard.as_ref().map(|g| named(&g.model));
        let ask = Arc::new(Ask { model: named(&model), guard, now: Mutex::default(), before: Mutex::default(), voices: Mutex::default() });
        let log = Log::open(&home.join("outcomes")).map_err(|e| e.to_string())?;
        let trainer = Program { path: set.trainer.program.clone(), args: set.trainer.args.clone() };
        let options = Options {
            base: set.base.clone(),
            trainer: Arc::new(ProgramTrainer { program: trainer, limit: Duration::from_secs(set.trainer.minutes.saturating_mul(60)) }),
            local: Arc::new(ProgramModel {
                stop: program(&set.local.stop),
                start: program(&set.local.start),
                for_each_adapter: set.local.for_each_adapter.clone(),
                limit: Duration::from_secs(set.local.seconds),
            }),
            tests: ask.clone(),
            log: log.clone(),
            set_aside: set.set_aside,
        };
        let (training, news) = Training::open(&home.join(FOLDER), options).await?;
        let keys = Clean::of(home);
        if let (Some(name), Some(key)) = (&choices.key_env, key) {
            keys.add(name, key);
        }
        let store = Store::open(&home.join("sessions")).map_err(|e| e.to_string())?;
        let t = Train { training, ask, set, home: home.into(), choices: choices.clone(), url, store, log, keys, hosted: crate::cloud::hosted(home)? };
        t.forget_deleted()?;
        let news = news.or_else(|| t.watch().is_in_the_way().then(|| IN_THE_WAY.to_string()));
        Ok(Some((t, news)))
    }

    /// What goes along with each conversation.
    pub fn watch(&self) -> Watch {
        Watch { training: self.training.clone(), guard: self.ask.guard.clone(), settings: self.home.join(SETTINGS), recovery: Arc::default(), place: place_of(&self.url), is_main: self.choices.url.as_deref().is_some_and(|u| place_of(u) == place_of(&self.url)) }
    }

    fn pairs_of(&self, id: &str) -> PathBuf {
        self.home.join(FOLDER).join("rounds").join(id).join(PAIRS)
    }

    /// Removes the questions and answers of conversations that were deleted.
    fn forget_deleted(&self) -> Result<(), String> {
        for a in self.training.rounds()? {
            let file = self.pairs_of(&a.id);
            let mut all = match read_pairs(&file) {
                Ok(Some(all)) => all,
                Ok(None) => continue,
                Err(_) => {
                    // It must not keep the program from starting. If it was cut short, nobody can tell whose texts are in it, and they
                    // may be of a deleted conversation. One that only can't be opened now stays for the next time.
                    if std::fs::read(&file).is_ok() {
                        std::fs::remove_file(&file).map_err(|e| format!("{}: {e}", file.display()))?;
                    }
                    continue;
                }
            };
            let gone = all.iter().flat_map(|p| p.sessions.clone()).collect::<BTreeSet<_>>().into_iter().filter_map(|s| match self.store.get(&s) {
                Ok(_) => None,
                Err(e) if e.kind() == io::ErrorKind::NotFound => Some(Ok(s)),
                Err(e) => Some(Err(e.to_string())),
            });
            let gone = gone.collect::<Result<Vec<_>, _>>()?;
            if !gone.is_empty() {
                all.retain(|p| !p.sessions.iter().any(|s| gone.contains(s)));
                write_pairs(&file, &all)?;
            }
        }
        Ok(())
    }

    /// The service that a model belongs to, or nothing for one on this computer. The log only has names, so a name that is not known here
    /// is taken for one of a service that did not allow anything.
    fn service(&self, model: &str) -> Option<String> {
        if let Some(said) = self.set.models.get(model) {
            return said.clone();
        }
        let is_chosen = self.choices.model.as_deref() == Some(model);
        if is_chosen && !self.choices.is_local() {
            return self.choices.service();
        }
        // It can have the name of the local one, since the same model may run in both places. Then nothing tells which one it was.
        if let Some((_, service)) = self.hosted.as_ref().filter(|(name, _)| name == model) {
            return Some(service.clone());
        }
        if is_chosen || self.set.local.model.as_deref() == Some(model) {
            return None;
        }
        Some(if model.starts_with("claude") { "Anthropic" } else { UNKNOWN }.into())
    }

    /// The service that may have written a skill or a trait. Of several, one that did not allow training counts.
    fn service_of(&self, s: &Source) -> Result<Option<String>, String> {
        let mut all = BTreeSet::new();
        let mut add = |s: &Session| {
            for t in s.tasks.values() {
                let one = t.model.as_deref().filter(|_| !t.signals.contains(&Signal::TookOver));
                all.extend(one.map_or(Some(UNKNOWN.into()), |m| self.service(m)));
            }
        };
        let failed = |e: io::Error| e.to_string();
        let mut nothing_noted = false;
        for id in &s.sessions {
            let one = self.log.session(id).map_err(failed)?;
            nothing_noted |= one.tasks.is_empty();
            add(&one);
        }
        if s.afterwards {
            // Which model went over a conversation is not noted, so it can be any that was ever used.
            self.log.all().map_err(failed)?.iter().for_each(add);
            all.extend(self.choices.service());
        }
        if nothing_noted {
            all.insert(UNKNOWN.into());
        }
        let mut first = None;
        for s in all {
            if !self.training.terms(&s)?.is_some_and(|t| t.may_train) {
                return Ok(Some(s));
            }
            first = first.or(Some(s));
        }
        Ok(first)
    }

    /// Skills, traits and general examples. The first two are texts and no conversations, so each gets a question of a fixed form.
    fn given(&self) -> Result<Vec<Given>, String> {
        let learned = Learned::new(&self.home.join("agents").join(AGENT), 0);
        let mut all = vec![];
        let skills = proven_skills(&learned).into_iter().map(|s| (true, s));
        for (is_skill, s) in skills.chain(stable_traits(&learned, DAYS, SystemTime::now()).into_iter().map(|s| (false, s))) {
            let service = self.service_of(&s)?;
            let (name, sessions) = (s.name.clone(), s.sessions);
            let ask = match (is_skill, s.about.is_empty()) {
                (true, false) => format!("Tell me how: {}", s.about),
                (true, true) => format!("Tell me how: {name}"),
                (false, _) => format!("Go on about yourself: {name}"),
            };
            let origin = if is_skill { Origin::Skill { name, sessions } } else { Origin::Trait { name, sessions } };
            all.push(Given { purpose: For::Talk, system: None, turns: vec![Turn::user(ask)], answer: s.text, origin, service, at: s.since * 1_000, group: None });
        }
        // General examples have no time of their own. The newest are set aside, so they are spread over the time of the corrections. Else the tests
        // would hold only corrections, or none.
        let sessions = self.log.sessions(&self.store).map_err(|e| e.to_string())?;
        let corrected = sessions.iter().filter(|s| s.corrections.values().any(|p| p.right.is_some()));
        let mut times: Vec<u64> = corrected.filter_map(|s| s.tasks.values().map(|t| t.at).max()).collect();
        times.sort();
        let general: Vec<General> = lines(self.set.general.as_ref())?;
        let n = general.len();
        all.extend(general.into_iter().enumerate().map(|(i, g)| Given {
            purpose: For::Talk,
            system: None,
            turns: vec![Turn::user(g.question)],
            answer: g.answer,
            origin: Origin::General { source: g.source },
            service: g.service,
            at: times.get(i * times.len() / n).copied().unwrap_or(i as u64),
            group: g.group,
        }));
        Ok(all)
    }

    /// What the untrained model answers in a round.
    fn asked(&self) -> Result<Vec<Asked>, String> {
        if !self.set.ask_untrained {
            return Ok(vec![]);
        }
        let mut all = vec![];
        for ((mut questions, more), in_character) in fixed::to_learn().into_iter().zip([&self.set.everyday, &self.set.plain]).zip([true, false]) {
            questions.extend(more.as_ref().map(|f| fixed::from_file(f)).transpose()?.into_iter().flatten());
            let mut seen = BTreeSet::new();
            questions.retain(|q| seen.insert(q.clone()));
            all.extend(questions.into_iter().map(|question| Asked { question, in_character }));
        }
        Ok(all)
    }

    /// Does something with everything that can be trained on for this, as it is now.
    fn with<T>(&self, purpose: For, work: impl FnOnce(&Sources) -> Result<T, String>) -> Result<T, String> {
        self.forget_deleted()?;
        let facts = facts(&self.home.join("memory"))?;
        let mut now = Now { fixed: lines(self.set.fixed_tests.as_ref())?, ..Now::default() };
        let mut fixed_tests: Vec<String> = now.fixed.iter().flat_map(|f| [f.question.clone(), f.answer.clone()]).collect();
        let (given, asked) = match (purpose, &self.set.guard) {
            (For::Talk, _) => (self.given()?, self.asked()?),
            (For::Guard, Some(g)) => {
                now.calls = lines(Some(&g.tests))?;
                fixed_tests.extend(now.calls.iter().map(guard::Call::text));
                let all: Vec<guard::Call> = lines(Some(&g.examples))?;
                (all.into_iter().enumerate().map(|(i, c)| c.given(i)).collect(), vec![])
            }
            (For::Guard, None) => return Err(no_guard()),
        };
        if purpose == For::Talk {
            // One without a conversation that it came from is not trained on.
            let traits = given.iter().filter(|g| matches!(&g.origin, Origin::Trait { sessions, .. } if !sessions.is_empty()));
            now.character = traits.map(|g| g.answer.as_str()).collect::<Vec<_>>().join("\n");
            now.facts = fixed::about_facts(&facts);
            fixed_tests.extend(fixed::cases().into_iter().map(|c| c.question).chain(fixed::for_character()));
        }
        let service = |m: &str| self.service(m);
        let from = Sources { store: &self.store, log: &self.log, given, asked, facts, keys: self.keys.clone(), service: &service, fixed_tests };
        *locked(&self.ask.now) = now;
        work(&from)
    }

    /// Tells the user if there is enough new material, once for each amount. It begins nothing, and no trouble with it keeps the
    /// program from starting.
    pub fn news(&self) -> Option<String> {
        if self.set.tell_at == 0 {
            return None;
        }
        let found = self.collect().and_then(|found| self.training.enough(&found, self.set.tell_at));
        match found {
            Ok(says) => says.map(|s| format!("{s} misan-assistant train shows them all, and you can take some out. Only misan-assistant train round trains.")),
            Err(e) => Some(format!("Whether there is enough to train on can't be told: {e}")),
        }
    }

    /// Whether this fits on the graphics card, as far as the user gave the sizes. An error if it does not.
    async fn fits(&self, load: Load) -> Result<String, String> {
        let local = LocalModel { address: self.url.clone(), model: Some(self.ask.model.name().into()), key: None };
        let has_guard = self.training.loaded()?.iter().any(|l| l.purpose == For::Guard);
        self.set.memory.says(load, has_guard, &ThisComputer, &local).await
    }

    /// Everything that could be trained on now, and what is left out.
    pub fn collect(&self) -> Result<Collected, String> {
        self.with(For::Talk, |from| self.training.collect(from))
    }

    /// The training itself, to look into its rounds.
    pub fn training(&self) -> &Training {
        &self.training
    }

    /// Does what the user wants, and returns what they get to read.
    pub async fn run(&self, command: &Command, user: &dyn User) -> Result<String, String> {
        match command {
            Command::List => self.list(),
            Command::Round => self.round(For::Talk, user).await,
            Command::Out(id) => self.out(id),
            Command::In(id) => self.back_in(id),
            Command::Terms { service, may_train, note } => {
                if service == UNKNOWN {
                    return Err(format!("Say under `models` in {SETTINGS} to which service that model belongs."));
                }
                self.training.note_terms(service, *may_train, note)?;
                let may = if *may_train { "are used from now on, also those from before" } else { "are left out" };
                Ok(format!("Noted for {service}: answers of its models {may}."))
            }
            Command::Rounds => self.rounds(),
            Command::Compare(id) => self.compare(id, user).await,
            Command::On(id) => {
                let is_guard = self.training.about(id)?.purpose == For::Guard;
                if is_guard {
                    user.tell(&self.fits(Load::ModelWithGuard).await?);
                }
                user.tell("The local model is started anew with it.");
                let says = self.training.switch_on(id).await?;
                Ok(more(match is_guard {
                    true => format!("The guard {id} is on now, and can block what the first reviewer allows. train guard back takes one step back."),
                    false => format!("The local model runs with {id} now. train back takes one step back."),
                }, says))
            }
            Command::Back => {
                user.tell("The local model is started anew.");
                let says = self.training.back(For::Talk).await?;
                Ok(more(self.runs_with()?, says))
            }
            Command::Off => {
                user.tell("The local model is started anew.");
                let says = self.training.off(For::Talk).await?;
                Ok(more(self.runs_with()?, says))
            }
            Command::Guard => self.guards(),
            Command::GuardRound => self.round(For::Guard, user).await,
            Command::GuardTry(id) => {
                if id.is_some() {
                    // Else it would never be asked, and nothing would say why.
                    if self.set.guard.is_none() {
                        return Err(no_guard());
                    }
                    if !self.choices.has(Part::Outcomes) {
                        return Err("The part outcomes is off, and only it notes what a guard says that judges along. --on outcomes switches it on.".into());
                    }
                    if !crate::bounds::file(&self.home).exists() {
                        return Err("There is no reviewer that it could judge beside. Set one in reviewers.json, see programs/assistant/src/bounds.rs.".into());
                    }
                    user.tell(&self.fits(Load::ModelWithGuard).await?);
                }
                user.tell("The local model is started anew.");
                let says = self.training.try_beside(id.as_deref()).await?;
                Ok(more(match id {
                    Some(id) => format!("From the next conversation on, {id} judges along without any effect. After {DECISIONS} decisions, train on {id} can switch it on."),
                    None => "No guard judges along any more.".into(),
                }, says))
            }
            Command::GuardBack | Command::GuardOff => {
                user.tell("The local model is started anew.");
                let says = if *command == Command::GuardBack { self.training.back(For::Guard).await } else { self.training.off(For::Guard).await };
                Ok(more(self.guards()?, says?))
            }
        }
    }

    /// Which guard is on, and which one judges along.
    fn guards(&self) -> Result<String, String> {
        let all: Vec<_> = self.training.loaded()?.into_iter().filter(|l| l.purpose == For::Guard).collect();
        let on = match all.iter().find(|l| !l.beside) {
            Some(l) => format!("The guard {} is on.", l.id),
            None => "No tuned guard is on.".into(),
        };
        Ok(match all.iter().find(|l| l.beside) {
            Some(l) => format!("{on} {} judges along without any effect, and made {} of {DECISIONS} decisions.", l.id, self.training.judged(&l.id)?),
            None => on,
        })
    }

    fn on(&self) -> Result<Option<Loaded>, String> {
        Ok(self.training.loaded()?.into_iter().find(|l| l.purpose == For::Talk))
    }

    fn runs_with(&self) -> Result<String, String> {
        Ok(self.on()?.map_or("The original model runs now.".into(), |l| format!("The local model runs with {} now.", l.id)))
    }

    fn list(&self) -> Result<String, String> {
        let (mut found, fixed) = self.with(For::Talk, |from| Ok((self.training.collect(from)?, from.fixed_tests.clone())))?;
        let s = split(found.examples, self.set.set_aside, &fixed);
        if !s.train.iter().any(|e| matches!(e.origin, Origin::Trait { .. })) {
            // There is no character to answer with.
            found.asked.retain(|e| !matches!(e.origin, Origin::Trait { .. }));
        }
        let near = s.near.into_iter().map(|e| (e, Why::NearTest)).chain(s.mixed.into_iter().map(|e| (e, Why::FromTests)));
        let near = near.map(|(e, why)| LeftOut { id: e.id, origin: e.origin, why });
        let left_out: Vec<_> = near.chain(found.left_out).collect();
        let part = |title: String, c: Collected| if c.examples.len() + c.left_out.len() == 0 { String::new() } else { format!("{title}:\n{}\n", c.list()) };
        let (n, t, l) = (s.train.len(), s.tests.len(), left_out.len());
        let text = part(format!("{n} to train on"), Collected { examples: s.train, ..Collected::default() })
            + &part(format!("{t} set aside as tests"), Collected { examples: s.tests, ..Collected::default() })
            + &part(format!("{l} left out"), Collected { left_out, ..Collected::default() });
        if text.is_empty() {
            return Ok("There is nothing to train on yet. It comes from answers that you corrected, and then were content with.".into());
        }
        let asked = part(format!("{} questions that the untrained model answers at the start of a round, to train on that too", found.asked.len()), Collected { examples: found.asked, ..Collected::default() });
        Ok(text + &asked + "train out ID leaves one out. What holds a fact in quite other words is not noticed, so look through them.")
    }

    fn out(&self, id: &str) -> Result<String, String> {
        let found = self.collect()?;
        let e = one(found.examples.iter().chain(&found.asked).map(|e| (e.id.as_str(), e)), id)?;
        self.training.take_out(e)?;
        Ok(format!("{} is in no later round, nor is another one with the same text. What was trained before still has it.", e.id))
    }

    fn back_in(&self, id: &str) -> Result<String, String> {
        let found = self.collect()?;
        let id = one(found.left_out.iter().map(|l| (l.id.as_str(), &l.id)), id)?;
        let was_out = self.training.put_back(id)?;
        let found = self.collect()?;
        Ok(match found.left_out.iter().find(|l| l.id == *id) {
            Some(l) => format!("{id} is still left out, since {}.", l.why),
            None if was_out => format!("{id} is among the examples again."),
            None => format!("{id} was not left out."),
        })
    }

    async fn round(&self, purpose: For, user: &dyn User) -> Result<String, String> {
        user.tell(&self.fits(Load::Training).await?);
        // The tests run with both.
        if purpose == For::Guard || self.training.loaded()?.iter().any(|l| l.purpose == For::Guard) {
            user.tell(&self.fits(Load::ModelWithGuard).await?);
        }
        let round = self.with(purpose, |from| self.training.round(from, purpose))?;
        user.tell(&format!(
            "Round {} began.{} It stops the local model at {} for the training. Then that model answers the tests, first without what was \
             trained and then with it. Until the round is over, nobody can talk with it: an assistant that is open with it says so, and \
             goes over no conversations. Ctrl+C ends the round early. In any case the model then runs again as before.",
            round.id,
            if purpose == For::Talk && self.set.ask_untrained { " First the untrained model answers everyday questions, to learn from that." } else { "" },
            self.url
        ));
        let (id, stop) = (round.id.clone(), round.stopper());
        let mut ends = Box::pin(round.wait());
        let ended = tokio::select! {
            ended = &mut ends => ended,
            _ = user.stops() => {
                user.tell("The round is being stopped, and the local model started again. That takes a moment.");
                stop();
                ends.await
            }
        };
        let a = ended?;
        Ok(format!("{}\n{}", self.about(&a, false), self.next(&self.training.about(&id)?)))
    }

    /// What the user can do with a round now.
    fn next(&self, a: &About) -> String {
        let id = &a.id;
        if a.stage != Stage::Trained {
            return "Nothing came of it. Its examples are still there.".into();
        }
        if a.results.iter().any(|t| !t.passed) {
            return "It can't be switched on, since it did not pass.".into();
        }
        match a.expected.iter().find(|t| !a.results.iter().any(|r| r.name == **t)) {
            Some(t) if t == YOU => format!("It is not on. First compare it yourself with train compare {id}."),
            Some(t) => format!("It can't be switched on, since it has no result for {t}."),
            None if a.purpose == For::Guard => format!("It passed its test. train guard try {id} lets it judge along without any effect."),
            None => format!("It passed all tests. train on {id} switches it on."),
        }
    }

    fn about(&self, a: &About, is_on: bool) -> String {
        let at = clock(SystemTime::UNIX_EPOCH + Duration::from_millis(a.at), crate::now().utc_offset).replace('T', " ");
        let on = if is_on { ", on now" } else { "" };
        let guard = if a.purpose == For::Guard { ", a guard" } else { "" };
        let mut text = format!("{}{guard} of {}, from {}: {} to train on and {} to test with{on}", a.id, at, a.base, a.examples, a.tests);
        for r in &a.results {
            text += &format!("\n  {}: {}, {}", r.name, if r.passed { "passed" } else { "failed" }, r.says);
        }
        for t in a.expected.iter().filter(|t| !a.results.iter().any(|r| r.name == **t)) {
            text += &format!("\n  {t}: no result");
        }
        if let Some(t) = &a.trouble {
            text += &format!("\n  It did not end as it should: {t}");
        }
        if a.forgotten > 0 {
            text += &format!("\n  {} of its texts were deleted since, but what it learned from them is still in it", a.forgotten);
        }
        text + &format!("\n  Its examples, each with where it came from: {}", self.pairs_of(&a.id).with_file_name("examples.jsonl").display())
    }

    fn rounds(&self) -> Result<String, String> {
        let on = self.training.loaded()?;
        let is_on = |a: &About| on.iter().any(|l| l.id == a.id && !l.beside);
        let all: Vec<_> = self.training.rounds()?.iter().map(|a| self.about(a, is_on(a))).collect();
        Ok(if all.is_empty() { "There was no round yet.".into() } else { all.join("\n") })
    }

    async fn compare(&self, id: &str, user: &dyn User) -> Result<String, String> {
        let a = self.training.about(id)?;
        if a.stage != Stage::Trained {
            return Err(format!("Nothing came of the round {id}, so there is nothing to compare."));
        }
        if a.results.iter().any(|r| r.name == YOU) {
            return Err(format!("You compared {id} already."));
        }
        if let Some(t) = a.results.iter().find(|t| !t.passed) {
            return Err(format!("{id} failed the test {} ({}), so it can't be switched on anyway.", t.name, t.says));
        }
        self.forget_deleted()?;
        let mut all = read_pairs(&self.pairs_of(id))?.ok_or(format!("The answers of the round {id} are not there."))?;
        if all.len() < COMPARED {
            return Err(format!("There are {} pairs of answers, and it takes {COMPARED}. Nothing was noted, so {id} stays off.", all.len()));
        }
        all.truncate(COMPARED);
        let (pairs, key) = blind(&all.into_iter().map(|p| (p.question, p.untrained, p.trained)).collect::<Vec<_>>());
        let mut choices = vec![];
        for (i, p) in pairs.iter().enumerate() {
            user.tell(&format!("\n{} of {COMPARED}. The question:\n{}\n\n[a]\n{}\n\n[b]\n{}\n", i + 1, p.question, p.first, p.second));
            let choice = loop {
                let Some(answer) = user.answer("Which is better? a, b or same: ") else {
                    return Err("You did not get through all pairs, so nothing was noted.".into());
                };
                match answer.trim().to_lowercase().as_str() {
                    "a" => break Choice::First,
                    "b" => break Choice::Second,
                    "same" => break Choice::Neither,
                    _ => {}
                }
            };
            choices.push(choice);
        }
        let result = chosen(YOU, &key, &choices)?;
        let says = format!("What was trained was {}, and it takes 14.", result.says);
        let off = self.training.add_result(id, result).await?;
        Ok(more(format!("{says} {}", self.next(&self.training.about(id)?)), off))
    }
}

fn no_guard() -> String {
    format!("No guard is set up. That takes `guard` in {SETTINGS}, see programs/assistant/src/train.rs.")
}

fn more(first: String, rest: Vec<String>) -> String {
    [vec![first], rest].concat().join("\n")
}

/// The one whose id begins like this.
fn one<'a, T>(all: impl Iterator<Item = (&'a str, T)>, id: &str) -> Result<T, String> {
    let mut found: Vec<_> = all.filter(|(i, _)| !id.is_empty() && i.starts_with(id)).map(|(_, t)| t).collect();
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(format!("There is no {id} there. train lists them all.")),
        n => Err(format!("{n} begin with {id}. Give more of it.")),
    }
}

struct Terminal;

impl User for Terminal {
    fn tell(&self, text: &str) {
        println!("{}", misan_tui::clean(text));
    }
    fn answer(&self, question: &str) -> Option<String> {
        use std::io::{BufRead, Write};
        print!("{question}");
        let mut line = String::new();
        let read = io::stdout().flush().and_then(|()| io::stdin().lock().read_line(&mut line));
        read.is_ok_and(|n| n > 0).then_some(line)
    }
    fn stops(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {
            if tokio::signal::ctrl_c().await.is_err() {
                std::future::pending().await
            }
        })
    }
}

/// Has the user type a word that can't be known before. An agent can start this program with a terminal of its own, but nobody sits at that.
fn is_user(user: &dyn User) -> bool {
    use std::hash::{BuildHasher, Hasher};
    let n = std::hash::RandomState::new().build_hasher().finish();
    let word: String = (0..5).map(|i| char::from(b'a' + (n >> (8 * i)) as u8 % 26)).collect();
    user.answer(&format!("Type {word} to go on: ")).is_some_and(|said| said.trim().eq_ignore_ascii_case(&word))
}

impl Command {
    /// Whether it changes what the local model learns or runs with. What only takes something away needs no more than the command.
    fn needs_the_user(&self) -> bool {
        matches!(
            self,
            Command::Round | Command::In(_) | Command::On(_) | Command::Back | Command::Terms { may_train: true, .. }
                | Command::GuardRound | Command::GuardTry(Some(_)) | Command::GuardBack | Command::GuardOff
        )
    }
}

/// Runs a command for the user at the terminal.
pub fn run_in_terminal(home: &Path, choices: &Choices, command: &Command) -> Result<(), String> {
    use std::io::IsTerminal;
    if !io::stdin().is_terminal() {
        return Err("The training is only for the user, at a terminal.".into());
    }
    let missing = || format!("The training is not set up. That takes the file {}, see programs/assistant/src/train.rs.", home.join(SETTINGS).display());
    if Settings::read(home)?.is_none() {
        return Err(missing());
    }
    if command.needs_the_user() && !is_user(&Terminal) {
        return Err("Nothing was done, since that was not the word.".into());
    }
    // The programs that are started must not get the key.
    let key = choices.key_env.as_ref().and_then(|n| std::env::var(n).ok().inspect(|_| std::env::remove_var(n)));
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let Some((train, news)) = Train::open(home, choices, key.as_deref()).await? else {
            return Err(missing());
        };
        news.iter().for_each(|n| Terminal.tell(n));
        let text = train.run(command, &Terminal).await?;
        Terminal.tell(&text);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Says(Box<dyn Fn(&str) -> Option<String> + Sync>);

    impl User for Says {
        fn tell(&self, _: &str) {}
        fn answer(&self, question: &str) -> Option<String> {
            (self.0)(question)
        }
        fn stops(&self) -> BoxFuture<'_, ()> {
            Box::pin(std::future::pending())
        }
    }

    #[test]
    fn what_changes_the_model_takes_a_word_that_only_a_reader_knows() {
        assert!(is_user(&Says(Box::new(|q| Some(format!("{}\n", q.split(' ').nth(1).unwrap()))))));
        assert!(!is_user(&Says(Box::new(|_| Some("yes\n".into())))) && !is_user(&Says(Box::new(|_| None))));
        let terms = |may_train| Command::Terms { service: "x".into(), may_train, note: "n".into() };
        assert!([Command::Round, Command::On("1".into()), Command::In("1".into()), Command::Back, terms(true), Command::GuardRound, Command::GuardTry(Some("1".into())), Command::GuardBack, Command::GuardOff].iter().all(Command::needs_the_user));
        assert!(![Command::List, Command::Off, Command::Out("1".into()), Command::Rounds, terms(false), Command::Guard, Command::GuardTry(None)].iter().any(Command::needs_the_user));
    }

    #[test]
    fn the_same_place_is_known_by_each_way_to_write_it() {
        assert_eq!(place_of("http://localhost:8080/v1"), place_of("http://127.0.0.1:8080"));
        assert_eq!(place_of("http://[::1]/v1"), place_of("HTTP://127.0.0.1:80/"));
        assert_ne!(place_of("http://127.0.0.1:8080/v1"), place_of("http://127.0.0.1:8081/v1"));
    }
}
