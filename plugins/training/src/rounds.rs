//! A round: stop the local model, train, test, and start the model again. Each step is written down before it is taken, so that
//! the next program can put right what one that crashed left behind. And the switch from one adapter to another.

use crate::collect::{split, Collected, LeftOut, Sources};
use crate::example::{short, Example, Fnv, For, Origin, Turn, Who};
use crate::guard::DECISIONS;
use crate::measure::Tested;
use crate::near;
use crate::programs::{Loaded, Running, Work};
use crate::rules::{Facts, Rules, Why};
use crate::state::{cant, read_lines, write_lines, write_whole, State};
use crate::{now, Training};
use futures::future::{BoxFuture, FutureExt};
use misan_harness::store::Store;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::future::Future;
use std::io::{self, Read};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use tokio::sync::watch;
use tokio::task::JoinHandle;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Its training is not over.
    Training,
    /// There is no adapter. The examples are still there.
    Failed,
    /// There is an adapter. Whether it may be switched on depends on its results.
    Trained,
}

/// What is kept of a round, beside its examples.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct About {
    pub id: String,
    pub purpose: For,
    /// The model that it started from.
    pub base: String,
    pub trainer: String,
    /// Milliseconds since 1970.
    pub at: u64,
    pub examples: usize,
    pub tests: usize,
    /// The tests that it has to pass.
    pub expected: Vec<String>,
    pub stage: Stage,
    /// What went wrong, if something did.
    pub trouble: Option<String>,
    /// The files of the adapter, with a number for the content of each.
    pub files: BTreeMap<String, String>,
    pub results: Vec<Tested>,
    /// So many of its examples and tests came from conversations that were deleted since. Their texts are gone, but what the
    /// model learned from them is still in the adapter.
    #[serde(default)]
    pub forgotten: usize,
}

impl About {
    /// A test that it failed.
    fn failed(&self) -> Option<&Tested> {
        self.results.iter().find(|t| !t.passed)
    }
}

const ABOUT: &str = "about.json";
const EXAMPLES: &str = "examples.jsonl";
const TESTS: &str = "tests.jsonl";
const LEFT_OUT: &str = "left-out.jsonl";
/// Only there while a round is running.
const FOR_TRAINER: &str = "for-trainer.jsonl";
const LOG: &str = "trainer.log";
const ADAPTER: &str = "adapter";

const STOPPED: &str = "it was stopped";
const BUSY: &str = "A round or a switch is running already.";

/// A round that is running. If this is dropped, it stops, and the local model is started again.
pub struct Round {
    pub id: String,
    stop: watch::Sender<bool>,
    task: JoinHandle<Result<About, String>>,
}

impl Round {
    /// Ends it early. The local model is started again as it was.
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }

    /// The same for a program that waits for it meanwhile.
    pub fn stopper(&self) -> impl Fn() + Send + Sync + 'static {
        let stop = self.stop.clone();
        move || {
            stop.send_replace(true);
        }
    }

    /// Waits until it is over and the local model runs again. An error says what went wrong with either, or which adapter that was
    /// on can't be used any more. What came of the round is in [`Training::about`] also then.
    pub async fn wait(mut self) -> Result<About, String> {
        (&mut self.task).await.unwrap_or_else(|_| Err("The round ended unexpectedly.".into()))
    }
}

/// What the original model answers before the training.
struct ToAsk {
    all: Vec<Example>,
    /// The character that it shows, for the questions that have a short version of it.
    whole: String,
    rules: Rules,
}

impl ToAsk {
    /// Only traits that are trained on count. So one that was deleted, taken out or heard from others is not in the answers either.
    fn new(train: &[Example], mut all: Vec<Example>, rules: Rules) -> ToAsk {
        let traits: Vec<_> = train.iter().filter(|e| matches!(e.origin, Origin::Trait { .. })).collect();
        let whole = traits.iter().map(|e| e.answer.as_str()).collect::<Vec<_>>().join("\n");
        let from: BTreeSet<&String> = traits.iter().flat_map(|e| e.origin.sessions()).collect();
        let groups: BTreeSet<&String> = traits.iter().flat_map(|e| &e.groups).collect();
        all.retain_mut(|e| {
            let Origin::Trait { sessions, .. } = &mut e.origin else { return true };
            *sessions = from.iter().map(|s| s.to_string()).collect();
            e.groups = groups.iter().map(|g| g.to_string()).collect();
            e.system = Some(short(&whole));
            !whole.is_empty()
        });
        ToAsk { all, whole, rules }
    }
}

/// Ends early if the user stops it.
async fn unless_stopped<T>(stop: &mut watch::Receiver<bool>, work: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    tokio::select! {
        biased;
        // An error means that nobody holds the round any more.
        _ = stop.wait_for(|s| *s) => Err(STOPPED.into()),
        done = work => done,
    }
}

/// A bug in a part that the program gave must not keep the model from starting again.
async fn caught<T>(work: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    AssertUnwindSafe(work).catch_unwind().await.unwrap_or_else(|_| Err("a part of the program stopped unexpectedly".into()))
}

/// A number for each file in a folder.
fn numbers(folder: &Path) -> io::Result<BTreeMap<String, String>> {
    let mut all = BTreeMap::new();
    let mut left = vec![folder.to_path_buf()];
    while let Some(dir) = left.pop() {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                left.push(entry.path());
                continue;
            }
            let (mut file, mut part, mut number) = (File::open(entry.path())?, vec![0; 1 << 20], Fnv::default());
            loop {
                match file.read(&mut part)? {
                    0 => break,
                    n => number.add(&part[..n]),
                }
            }
            let name = entry.path().strip_prefix(folder).map_or_else(|_| entry.path(), Path::to_path_buf);
            all.insert(name.display().to_string(), number.end());
        }
    }
    Ok(all)
}

/// Reads a line for the trainer back, to check what it really gets.
fn from_line(line: &Value) -> Example {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let turn = |m: &Value| Turn { by: if m["role"] == "user" { Who::User } else { Who::Agent }, text: text(&m["content"]) };
    let is_system = |m: &&Value| m["role"] == "system";
    let all = || line["messages"].as_array().into_iter().flatten();
    let mut turns: Vec<Turn> = all().filter(|m| !is_system(m)).map(turn).collect();
    Example {
        id: text(&line["id"]),
        purpose: For::Talk,
        system: all().find(is_system).map(|m| text(&m["content"])),
        answer: turns.pop().map(|t| t.text).unwrap_or_default(),
        turns,
        instead: line["rejected"].as_str().map(String::from),
        origin: Origin::General { source: String::new() },
        service: None,
        at: 0,
        groups: vec![],
        forgotten: false,
    }
}

impl Training {
    fn folder(&self, id: &str) -> Result<PathBuf, String> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("{id:?} is no id of a round."));
        }
        Ok(self.0.files.folder.join("rounds").join(id))
    }

    /// What is known of a round.
    pub fn about(&self, id: &str) -> Result<About, String> {
        let text = std::fs::read(self.folder(id)?.join(ABOUT)).map_err(|e| format!("Can't read the round {id}: {e}."))?;
        serde_json::from_slice(&text).map_err(|e| format!("Can't read the round {id}: {e}."))
    }

    fn change_about(&self, id: &str, change: impl FnOnce(&mut About)) -> Result<About, String> {
        let _alone = self.0.files.hold()?;
        let mut a = self.about(id)?;
        change(&mut a);
        self.write_about(&a)?;
        Ok(a)
    }

    fn write_about(&self, a: &About) -> Result<(), String> {
        let text = serde_json::to_vec_pretty(a).map_err(|e| cant(e.into()))?;
        write_whole(&self.folder(&a.id)?.join(ABOUT), &text).map_err(cant)
    }

    fn ids(&self) -> Result<Vec<String>, String> {
        let mut all = vec![];
        for entry in std::fs::read_dir(self.0.files.folder.join("rounds")).map_err(cant)? {
            let path = entry.map_err(cant)?.path();
            // One without this never began.
            if path.join(ABOUT).exists() {
                all.extend(path.file_name().and_then(|n| n.to_str()).map(String::from));
            }
        }
        all.sort();
        Ok(all)
    }

    /// Every round so far, oldest first.
    pub fn rounds(&self) -> Result<Vec<About>, String> {
        self.ids()?.iter().map(|id| self.about(id)).collect()
    }

    /// A text for the user if there are at least `every` examples that the last round did not have, nor left out for its tests. The same amount is told once, and more
    /// of it once there are as many again. This begins nothing. With 0, it says nothing.
    pub fn enough(&self, found: &Collected, every: usize) -> Result<Option<String>, String> {
        let last = self.rounds()?.into_iter().rfind(|a| a.purpose == For::Talk && a.stage == Stage::Trained).map(|a| a.id);
        let mut had = BTreeSet::new();
        if let Some(id) = &last {
            had.extend(self.examples_of(id)?.into_iter().chain(self.tests_of(id)?).map(|e| e.id));
            had.extend(self.left_out_of(id)?.into_iter().filter(|l| matches!(l.why, Why::NearTest | Why::FromTests)).map(|l| l.id));
        }
        let new: Vec<_> = found.examples.iter().filter(|e| e.purpose == For::Talk && !had.contains(&e.id)).collect();
        let amount = new.len().checked_div(every).unwrap_or(0) * every;
        let of = last.clone().unwrap_or_default();
        let is_told = |s: &State| s.told.0 == of && s.told.1 >= amount;
        if amount == 0 || is_told(&self.state()?) {
            return Ok(None);
        }
        // Another program may have said it in the meantime.
        let is_first = self.0.files.change(|s| !is_told(s) && { s.told = (of.clone(), amount); true })?;
        let count = |name: &str, is: fn(&Origin) -> bool| {
            let n = new.iter().filter(|e| is(&e.origin)).count();
            (n > 0).then(|| format!("{n} from {name}"))
        };
        let parts = [
            count("your corrections", |o| matches!(o, Origin::Correction { .. })),
            count("skills that were proven", |o| matches!(o, Origin::Skill { .. })),
            count("its character", |o| matches!(o, Origin::Trait { .. })),
            count("general ones", |o| matches!(o, Origin::General { .. })),
        ];
        let parts = parts.into_iter().flatten().collect::<Vec<_>>().join(", ");
        let since = last.map_or("so far".into(), |id| format!("since the round {id}"));
        Ok(is_first.then(|| format!("There are {} new examples {since} on which the local model could be trained: {parts}.", new.len())))
    }

    fn kept(&self, id: &str, file: &str) -> Result<Vec<Example>, String> {
        read_lines(&self.folder(id)?.join(file)).map_err(cant)
    }

    /// Every example that this model was trained on, each with where it came from.
    pub fn examples_of(&self, id: &str) -> Result<Vec<Example>, String> {
        self.kept(id, EXAMPLES)
    }

    /// Those that were set aside to test it.
    pub fn tests_of(&self, id: &str) -> Result<Vec<Example>, String> {
        self.kept(id, TESTS)
    }

    pub fn left_out_of(&self, id: &str) -> Result<Vec<LeftOut>, String> {
        read_lines(&self.folder(id)?.join(LEFT_OUT)).map_err(cant)
    }

    /// Removes the texts of deleted conversations from the rounds before. That each was there stays.
    pub(crate) fn forget_deleted(&self, store: &Store) -> Result<(), String> {
        let mut gone = BTreeMap::new();
        let _alone = self.0.files.hold()?;
        let running = self.state()?.running;
        for id in self.ids()?.into_iter().filter(|id| Some(id) != running.as_ref()) {
            let mut changed = 0;
            for file in [EXAMPLES, TESTS] {
                let mut all = self.kept(&id, file)?;
                let before = changed;
                for e in all.iter_mut().filter(|e| !e.forgotten) {
                    for s in e.origin.sessions().to_vec() {
                        let is_gone = match gone.get(&s) {
                            Some(g) => *g,
                            None => match store.get(&s) {
                                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.to_string()),
                                found => *gone.entry(s).or_insert(found.is_err()),
                            },
                        };
                        if is_gone && !e.forgotten {
                            e.forget();
                            changed += 1;
                        }
                    }
                }
                if changed > before {
                    write_lines(&self.folder(&id)?.join(file), &all).map_err(cant)?;
                }
            }
            if changed > 0 {
                // The trainer may have shown some of the texts.
                let _ = std::fs::remove_file(self.folder(&id)?.join(LOG));
                let mut a = self.about(&id)?;
                a.forgotten += changed;
                self.write_about(&a)?;
            }
        }
        Ok(())
    }

    /// Takes the examples as they are now to an adapter, and tests it. Nothing is switched on by this. It must be called on a
    /// tokio runtime.
    pub fn round(&self, from: &Sources, purpose: For) -> Result<Round, String> {
        let expected = self.0.options.tests.names(purpose);
        if expected.is_empty() {
            return Err("There are no tests, so the model could never be switched on.".into());
        }
        let work = self.work_alone()?;
        let mut found = self.collect(from)?;
        found.examples.retain(|e| e.purpose == purpose);
        let s = split(found.examples, self.0.options.set_aside, &from.fixed_tests);
        let near = s.near.into_iter().map(|e| (e, Why::NearTest));
        let out = near.chain(s.mixed.into_iter().map(|e| (e, Why::FromTests)));
        found.left_out.extend(out.map(|(e, why)| LeftOut { id: e.id, origin: e.origin, why }));
        if s.train.is_empty() || s.tests.is_empty() {
            let (n, t) = (s.train.len(), s.tests.len());
            return Err(format!("There are too few examples: {n} to train on and {t} to test with. {} were left out.", found.left_out.len()));
        }
        let id = loop {
            let id = self.0.files.change(|s| {
                s.last += 1;
                format!("{:04}", s.last)
            })?;
            match std::fs::create_dir(self.folder(&id)?) {
                // Left by a state that was deleted.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                made => break made.map(|()| id).map_err(cant)?,
            }
        };
        let folder = self.folder(&id)?;
        let write = |name: &str, all: &[Example]| write_lines(&folder.join(name), all).map_err(cant);
        write(EXAMPLES, &s.train)?;
        write(TESTS, &s.tests)?;
        write_lines(&folder.join(LEFT_OUT), &found.left_out).map_err(cant)?;
        self.write_about(&About {
            id: id.clone(),
            purpose,
            base: self.0.options.base.clone(),
            trainer: self.0.options.trainer.name(),
            at: now(),
            examples: s.train.len(),
            tests: s.tests.len(),
            expected,
            stage: Stage::Training,
            trouble: None,
            files: BTreeMap::new(),
            results: vec![],
            forgotten: 0,
        })?;
        // Talk has a character, and a guard none.
        let asked = if purpose == For::Talk { found.asked } else { vec![] };
        let rules = Rules { facts: Facts::new(&from.facts), keys: from.keys.clone() };
        self.go(id, work, from.fixed_tests.clone(), Some(ToAsk::new(&s.train, asked, rules)))
    }

    /// Tests an adapter whose tests were interrupted. One that has results keeps them, whatever they are.
    pub fn test_again(&self, id: &str) -> Result<Round, String> {
        let work = self.work_alone()?;
        let a = self.about(id)?;
        if a.stage != Stage::Trained || !a.results.is_empty() {
            return Err(format!("The round {id} has no adapter, or was tested already."));
        }
        self.go(id.into(), work, vec![], None)
    }

    /// The right to stop and start the local model. A round that crashed since this program began is put in order first.
    fn work_alone(&self) -> Result<File, String> {
        let work = self.0.files.work()?.ok_or(BUSY)?;
        self.end_crashed()?;
        Ok(work)
    }

    /// Only call it with the right to work: then a round that is still noted as running is one that crashed. Returns its id.
    fn end_crashed(&self) -> Result<Option<String>, String> {
        let id = self.state()?.running;
        if let Some(id) = &id {
            self.finish(id, Some(&"the program ended in the middle of it".into()))?;
        }
        Ok(id)
    }

    /// Puts a crashed round in order, if there is one and nobody else is at work.
    pub(crate) fn end_crashed_if_free(&self) -> Result<(), String> {
        if self.state()?.running.is_some() {
            if let Some(_work) = self.0.files.work()? {
                self.end_crashed()?;
            }
        }
        Ok(())
    }

    fn go(&self, id: String, work: File, fixed: Vec<String>, ask: Option<ToAsk>) -> Result<Round, String> {
        self.0.files.change(|s| (s.running, s.model_down) = (Some(id.clone()), true))?;
        let (stop, stopped) = watch::channel(false);
        let task = tokio::spawn(self.clone().all(id.clone(), work, fixed, ask, stopped));
        Ok(Round { id, stop, task })
    }

    async fn all(self, id: String, _work: File, fixed: Vec<String>, ask: Option<ToAsk>, mut stopped: watch::Receiver<bool>) -> Result<About, String> {
        let done = caught(self.steps(&id, &fixed, ask, &mut stopped)).await;
        // Whatever happened, the model comes first.
        let up = self.bring_up().await;
        let about = self.finish(&id, done.as_ref().err());
        let mut says = vec![match done {
            Ok(()) => format!("The round {id} is done."),
            Err(e) => format!("The round {id} did not end as it should: {}.", e.trim_end_matches('.')),
        }];
        let well = about.as_ref().is_ok_and(|a| a.trouble.is_none());
        match up {
            Ok(off) if off.is_empty() && well => return about,
            Ok(off) => says.extend(off),
            Err(e) => says.push(e),
        }
        says.extend(about.err());
        Err(says.join(" "))
    }

    async fn steps(&self, id: &str, fixed: &[String], ask: Option<ToAsk>, stopped: &mut watch::Receiver<bool>) -> Result<(), String> {
        let (o, folder) = (&self.0.options, self.folder(id)?);
        let (a, mut cases) = (self.about(id)?, self.tests_of(id)?);
        cases.retain(|c| !c.forgotten);
        let adapter = folder.join(ADAPTER);
        // What can't be used any more is told at the end, when the model is started as usual.
        let now = self.loaded_in(&self.tidied().await?.0)?;
        // In its place, a new one is only tested alone.
        let others: Vec<Loaded> = now.into_iter().filter(|l| l.purpose != a.purpose).collect();
        if a.stage == Stage::Training {
            if let Some(ask) = ask.filter(|a| !a.all.is_empty()) {
                self.restart(&others).await?;
                unless_stopped(stopped, self.answers(id, ask, &near::Tests::new(&cases, fixed))).await?;
            }
            let work = Work { base: a.base.clone(), examples: folder.join(FOR_TRAINER), output: adapter.clone(), log: folder.join(LOG) };
            write_lines(&work.examples, self.examples_of(id)?.iter().map(Example::line)).map_err(cant)?;
            let lines: Vec<Value> = read_lines(&work.examples).map_err(cant)?;
            let tests = near::Tests::new(&cases, fixed);
            if lines.iter().any(|l| tests.is_near(&from_line(l))) {
                return Err("an example is close to a test".into());
            }
            std::fs::create_dir(&adapter).map_err(cant)?;
            caught(o.local.stop()).await?;
            unless_stopped(stopped, caught(o.trainer.train(&work))).await?;
            let files = numbers_of(adapter.clone()).await?;
            if files.is_empty() {
                return Err("the trainer left no adapter".into());
            }
            self.change_about(id, |a| (a.stage, a.files) = (Stage::Trained, files))?;
        }
        self.restart(&others).await?;
        let original = unless_stopped(stopped, caught(o.tests.ask(Running::Original, &cases))).await?;
        let new = Loaded { id: id.into(), purpose: a.purpose, adapter, beside: false };
        let with = [others, vec![new.clone()]].concat();
        self.restart(&with).await?;
        let tuned = unless_stopped(stopped, caught(o.tests.ask(Running::Tuned(&new), &cases))).await?;
        write_whole(&folder.join("answers.json"), &serde_json::to_vec_pretty(&(&original, &tuned)).map_err(|e| cant(e.into()))?).map_err(cant)?;
        let results = caught(async { Ok(o.tests.judge(a.purpose, &original, &tuned)) }).await?;
        self.change_about(id, |a| a.results.extend(results)).map(drop)
    }

    /// Has the original model answer the questions, and adds what passes the rules to the examples of the round.
    async fn answers(&self, id: &str, ask: ToAsk, tests: &near::Tests) -> Result<(), String> {
        let (mut examples, mut left_out) = (self.examples_of(id)?, self.left_out_of(id)?);
        for mut e in ask.all {
            let mut why = tests.is_near(&e).then_some(Why::NearTest);
            if why.is_none() {
                let before = e.system.as_ref().map(|_| ask.whole.as_str());
                e.answer = caught(self.0.options.tests.answer(before, &e.turns[0].text)).await?.trim().into();
                e.at = now();
                why = if e.answer.is_empty() { Some(Why::Incomplete) } else { ask.rules.why_not(&e) };
                why = why.or_else(|| tests.is_near(&e).then_some(Why::NearTest));
            }
            match why {
                Some(why) => left_out.push(LeftOut { id: e.id, origin: e.origin, why }),
                None => examples.push(e),
            }
        }
        write_lines(&self.folder(id)?.join(EXAMPLES), &examples).map_err(cant)?;
        write_lines(&self.folder(id)?.join(LEFT_OUT), &left_out).map_err(cant)?;
        self.change_about(id, |a| a.examples = examples.len()).map(drop)
    }

    /// Writes down how a round ended, and clears up after it.
    fn finish(&self, id: &str, wrong: Option<&String>) -> Result<About, String> {
        let a = self.change_about(id, |a| {
            a.trouble = wrong.cloned();
            if a.stage == Stage::Training {
                a.stage = Stage::Failed;
            }
        })?;
        let folder = self.folder(id)?;
        let mut gone = vec![std::fs::remove_file(folder.join(FOR_TRAINER))];
        if a.stage == Stage::Failed {
            gone.push(std::fs::remove_dir_all(folder.join(ADAPTER)));
        }
        // Files that were being written when a program crashed.
        for entry in std::fs::read_dir(&folder).map_err(cant)? {
            let path = entry.map_err(cant)?.path();
            if path.file_name().is_some_and(|n| n.to_string_lossy().starts_with(".tmp")) {
                gone.push(std::fs::remove_file(path));
            }
        }
        for g in gone {
            g.or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(cant(e)) })?;
        }
        self.0.files.change(|s| s.running = None)?;
        Ok(a)
    }

    /// Starts the local model as the user left it if a program ended in the middle of a round or a switch. Nothing happens if
    /// another program is still at it. The text is for the user. [`Training::open`] does it, too.
    pub async fn after_a_crash(&self) -> Result<Option<String>, String> {
        // If another program is at it, it will finish.
        let Some(_work) = self.0.files.work()? else { return Ok(None) };
        // A round that was never fully written down began nothing.
        for entry in std::fs::read_dir(self.0.files.folder.join("rounds")).map_err(cant)? {
            let path = entry.map_err(cant)?.path();
            if path.is_dir() && !path.join(ABOUT).exists() {
                std::fs::remove_dir_all(&path).map_err(cant)?;
            }
        }
        let s = self.state()?;
        // One that failed a test while the model could not be started anew. If it can't be read, the next start of the model says so.
        let failed = |l: &Loaded| self.about(&l.id).is_ok_and(|a| a.failed().is_some());
        let has_failed = self.loaded_in(&s).is_ok_and(|all| all.iter().any(failed));
        if !s.model_down && s.running.is_none() && !has_failed {
            return Ok(None);
        }
        let up = self.bring_up().await;
        let mut says = match self.end_crashed()? {
            Some(id) => format!("The program ended in the middle of the round {id}. "),
            None if s.model_down => "The program ended while it changed the local model. ".to_string(),
            None => String::new(),
        };
        says += &match up {
            Ok(off) if off.is_empty() => "The local model runs again as before.".into(),
            Ok(off) => format!("The local model runs again. {}", off.join(" ")),
            Err(e) => e,
        };
        Ok(Some(says))
    }

    /// Stops what runs, and starts the model with these.
    async fn restart(&self, with: &[Loaded]) -> Result<(), String> {
        let local = &self.0.options.local;
        // If it can't be stopped, starting it says what is wrong.
        let _ = caught(local.stop()).await;
        caught(local.start(with)).await
    }

    /// Lets the local model run as the user switched it. Returns what it had to switch off, for the user.
    async fn bring_up(&self) -> Result<Vec<String>, String> {
        let start = async {
            let (new, off) = self.tidied().await?;
            self.restart(&self.loaded_in(&new)?).await?;
            Ok((new, off))
        };
        let done: Result<_, String> = start.await;
        let (new, off) = done.map_err(|e| format!("The local model does not run: {e} The next start of the program tries again."))?;
        self.0.files.change(|s| (s.on, s.beside, s.model_down) = (new.on, new.beside, false))?;
        Ok(off)
    }

    /// The state without the adapters that may not run any more, and a text for the user about each. Nothing is saved by this.
    async fn tidied(&self) -> Result<(State, Vec<String>), String> {
        let t = self.clone();
        // The files of an adapter are large.
        let all = tokio::task::spawn_blocking(move || {
            let mut s = t.state()?;
            let off = t.tidy(&mut s)?;
            Ok((s, off))
        });
        all.await.map_err(|_| "The adapters can't be looked at.".to_string())?
    }

    /// Switches off each adapter that failed a test since it was switched on, or whose files are others now. The one before it is
    /// on then. Those of another base model stay, since they are not loaded anyway.
    fn tidy(&self, s: &mut State) -> Result<Vec<String>, String> {
        let mut says = vec![];
        let mut unfit = |id: &str| -> Result<bool, String> {
            // Its folder may have been deleted. The local model has to run without it then.
            let Ok(a) = self.about(id) else {
                says.push(format!("The adapter {id} was switched off: its folder is gone or can't be read."));
                return Ok(true);
            };
            let why = if a.base == self.0.options.base { self.unfit(&a)? } else { None };
            says.extend(why.iter().map(|w| format!("The adapter {id} for {} was switched off: {w}.", a.purpose.name())));
            Ok(why.is_some())
        };
        for all in s.on.values_mut() {
            while let Some(id) = all.last() {
                if !unfit(id)? {
                    break;
                }
                all.pop();
            }
        }
        if let Some(id) = &s.beside {
            if unfit(id)? {
                s.beside = None;
            }
        }
        Ok(says)
    }

    /// Whether the local model is stopped or runs with something that was not tested yet, since a round or a switch is at work in
    /// whatever program, or was cut off.
    pub fn is_down(&self) -> Result<bool, String> {
        Ok(self.state()?.model_down)
    }

    /// The adapters that the local model runs with. Those of another base model are left out.
    pub fn loaded(&self) -> Result<Vec<Loaded>, String> {
        self.loaded_in(&self.state()?)
    }

    fn loaded_in(&self, s: &State) -> Result<Vec<Loaded>, String> {
        let on = s.on.iter().filter_map(|(p, all)| Some((*p, all.last()?, false)));
        let beside = s.beside.iter().map(|id| (For::Guard, id, true));
        let mut all = vec![];
        for (purpose, id, beside) in on.chain(beside) {
            if self.about(id)?.base == self.0.options.base {
                all.push(Loaded { id: id.clone(), purpose, adapter: self.folder(id)?.join(ADAPTER), beside });
            }
        }
        Ok(all)
    }

    /// Whether the local model runs with this guard beside now.
    pub(crate) fn serves_beside(&self, id: &str) -> Result<bool, String> {
        let s = self.state()?;
        Ok(!s.model_down && s.beside.is_some_and(|b| b == id))
    }

    /// The guard that counts now. Nothing while the local model does not run with it, or if it failed a test since.
    pub(crate) fn guard_on(&self) -> Result<Option<Loaded>, String> {
        let s = self.state()?;
        let Some(id) = s.on.get(&For::Guard).and_then(|all| all.last()).filter(|_| !s.model_down) else { return Ok(None) };
        let a = self.about(id)?;
        if a.base != self.0.options.base || a.failed().is_some() {
            return Ok(None);
        }
        Ok(Some(Loaded { id: id.clone(), purpose: For::Guard, adapter: self.folder(id)?.join(ADAPTER), beside: false }))
    }

    /// Adds a result that was found in another way, such as a blind comparison by the user. None is ever replaced. An adapter that
    /// is on and failed is switched off, and the one before it is on again. The texts say so to the user.
    pub async fn add_result(&self, id: &str, result: Tested) -> Result<Vec<String>, String> {
        let passed = result.passed;
        self.change_about(id, |a| a.results.push(result))?;
        if passed || !self.loaded()?.iter().any(|l| l.id == id) {
            return Ok(vec![]);
        }
        let off = self.switch(Box::new(|_, _| Ok(vec![]))).await;
        off.map_err(|e| format!("The result is noted, but the adapter {id} that failed could not be switched off yet: {e}"))
    }

    /// Why an adapter can't be used, if so.
    fn may_run(&self, id: &str) -> Result<About, String> {
        let a = self.about(id)?;
        let other = (a.base != self.0.options.base).then(|| format!("it belongs to the model {}", a.base));
        match other.map_or_else(|| self.unfit(&a), |o| Ok(Some(o)))? {
            Some(why) => Err(format!("The adapter {id} can't be switched on: {why}.")),
            None => Ok(a),
        }
    }

    /// The same, whatever the base model is.
    fn unfit(&self, a: &About) -> Result<Option<String>, String> {
        if a.stage != Stage::Trained {
            return Ok(Some("its training did not end well".into()));
        }
        if let Some(t) = a.failed() {
            return Ok(Some(format!("it failed the test {} ({})", t.name, t.says)));
        }
        if let Some(t) = a.expected.iter().find(|t| !a.results.iter().any(|r| r.name == **t)) {
            return Ok(Some(format!("it has no result for the test {t}")));
        }
        if a.expected.is_empty() {
            return Ok(Some("it was not tested".into()));
        }
        let files = match numbers(&self.folder(&a.id)?.join(ADAPTER)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            // It may well be as it was.
            read => read.map_err(|e| format!("Can't read the adapter {}: {e}.", a.id))?,
        };
        Ok((files.is_empty() || files != a.files).then(|| "its files are not those that were tested".into()))
    }

    /// Lets the local model run with this adapter from now on. Only call it when the user says so. One that failed a test or lacks
    /// a result is refused, and so is a guard that judged fewer than 200 calls without effect.
    ///
    /// Like the other switches, it returns what else had to change, for the user: adapters that may not run any more.
    pub async fn switch_on(&self, id: &str) -> Result<Vec<String>, String> {
        let id = id.to_string();
        self.switch(Box::new(move |t, s| {
            let a = t.may_run(&id)?;
            let mut says = vec![];
            if a.purpose == For::Guard {
                let n = t.judged(&id)?;
                if n < DECISIONS {
                    return Err(format!("The guard {id} judged {n} calls without effect so far. It takes {DECISIONS}."));
                }
                // Only one guard runs at a time, see `try_beside`.
                let other = s.beside.take().filter(|b| *b != id);
                says.extend(other.map(|b| format!("The guard {b} does not judge along any more.")));
            }
            let all = s.on.entry(a.purpose).or_default();
            if all.last() != Some(&id) {
                all.push(id);
            }
            Ok(says)
        }))
        .await
    }

    /// One step back: to the adapter that was on before, or to the original model. One that can't be used any more is passed over,
    /// and the texts say so.
    pub async fn back(&self, purpose: For) -> Result<Vec<String>, String> {
        self.switch(Box::new(move |t, s| {
            let all = s.on.entry(purpose).or_default();
            if all.pop().is_none() {
                return Err(format!("No adapter for {} is on.", purpose.name()));
            }
            let mut says = vec![];
            while let Some(why) = all.last().and_then(|id| t.may_run(id).err()) {
                says.push(why);
                all.pop();
            }
            if !says.is_empty() {
                says.push(match all.last() {
                    Some(id) => format!("The adapter {id} is on instead."),
                    None => "The original model is on instead.".into(),
                });
            }
            Ok(says)
        }))
        .await
    }

    /// Back to the original model, whatever was on before.
    pub async fn off(&self, purpose: For) -> Result<Vec<String>, String> {
        self.switch(Box::new(move |_, s| {
            s.on.remove(&purpose);
            Ok(vec![])
        }))
        .await
    }

    /// Lets the local model also run with this guard, so that it can judge along without any effect. Nothing ends that. While another
    /// guard is on, this is refused: the local model answers for a guard under one name, so nobody could tell whose verdict it was.
    pub async fn try_beside(&self, id: Option<&str>) -> Result<Vec<String>, String> {
        let id = id.map(String::from);
        self.switch(Box::new(move |t, s| {
            if let Some(id) = &id {
                if t.may_run(id)?.purpose != For::Guard {
                    return Err(format!("The adapter {id} is no guard."));
                }
                if let Some(on) = s.on.get(&For::Guard).and_then(|all| all.last()) {
                    return Err(format!(
                        "The guard {on} is on, and nobody could tell its verdicts from those of {id}. Switch it off first. It keeps its \
                         decisions, so it can be switched on again at any time."
                    ));
                }
            }
            s.beside = id;
            Ok(vec![])
        }))
        .await
    }

    /// Changes what the local model runs with. If it does not start then, it goes on as before.
    async fn switch(&self, change: Change) -> Result<Vec<String>, String> {
        let t = self.clone();
        // On its own, so that it is not left halfway if nobody waits for it any more.
        let all = tokio::spawn(async move {
            let _work = t.work_alone()?;
            let of = t.clone();
            // The files of an adapter are large.
            let new = tokio::task::spawn_blocking(move || {
                let mut new = of.state()?;
                let mut says = change(&of, &mut new)?;
                says.extend(of.tidy(&mut new)?);
                Ok::<_, String>((new, says))
            });
            let (new, says) = new.await.map_err(|_| "The switch ended unexpectedly.")??;
            let with = t.loaded_in(&new)?;
            t.0.files.change(|s| s.model_down = true)?;
            if let Err(e) = t.restart(&with).await {
                let up = t.bring_up().await.map_or_else(|e| e, |off| format!("It runs as before. {}", off.join(" ")).trim_end().into());
                return Err(format!("The local model did not start: {e} {up}"));
            }
            t.0.files.change(|s| (s.on, s.beside, s.model_down) = (new.on, new.beside, false))?;
            Ok(says)
        });
        all.await.unwrap_or_else(|_| Err("The switch ended unexpectedly.".into()))
    }
}

/// Returns what the user should know about it.
type Change = Box<dyn FnOnce(&Training, &mut State) -> Result<Vec<String>, String> + Send>;

fn numbers_of(folder: PathBuf) -> BoxFuture<'static, Result<BTreeMap<String, String>, String>> {
    let read = tokio::task::spawn_blocking(move || numbers(&folder));
    Box::pin(async move { read.await.map_err(|_| "The adapter can't be read.".to_string())?.map_err(cant) })
}
