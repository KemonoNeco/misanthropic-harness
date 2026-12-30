//! Turns what happens in a session into tasks, signals and pointers. It runs on a thread of its own and gets everything in
//! order through a channel, so that the agent only hands things over.

use crate::commands::{passed, Check};
use crate::judge;
use crate::log::{now, By, Clean, Judged, Line, Log, Pointer, Reviewed, Signal, Task, Understood};
use crate::words::{guess, kind, Did, Kind, Said};
use misan_harness::model::{Model, Usage};
use misan_harness::store::Store;
use misan_harness::talk::{Part, Talk, What};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) enum Event {
    Said {
        text: String,
        at: Instant,
    },
    /// A file was written, or not.
    Call {
        wrote: Vec<PathBuf>,
        ran_command: bool,
    },
    Checked {
        check: Check,
        command: String,
        output: String,
        error: bool,
    },
    /// `main` is false for a model that only helps.
    Reply {
        model: String,
        usage: Usage,
        main: bool,
    },
    /// The main model gets a request.
    Asked {
        at: Instant,
    },
    /// Its reply never came: the service failed, or the turn was stopped.
    Failed {
        at: Instant,
    },
    /// The agent waited for the user in this time.
    Waited {
        from: Instant,
        to: Instant,
    },
    Signal(Signal),
    /// The agent has answered. The turn is over, unless a plugin or the user has more for it.
    Answer {
        text: String,
        at: Instant,
    },
    /// The turn is over, with an answer or without one.
    Over {
        answered: bool,
        at: Instant,
    },
    /// With the arguments of the call, which still hold keys and are not cut yet.
    Reviewed(Box<Reviewed>, Arc<Value>),
    /// Answers once everything before it is written.
    Wait(SyncSender<()>),
}

/// Where the turn is. What a message says about the work before it depends on that.
#[derive(Clone, Copy)]
enum Turn {
    /// The agent works, as far as anyone said.
    Working,
    /// It has answered. `over` if the program said that the turn has ended with that.
    Answered { at: Instant, over: bool },
    /// The model gave no reply. The agent may still try again.
    Failed,
    /// It ended without an answer.
    Stopped,
}

/// Nobody reads an answer and writes a message in less time than this. One that comes sooner was written before.
const READ: Duration = Duration::from_secs(1);

/// Gives the version of the agent's own texts.
pub(crate) type Version = dyn Fn() -> Option<String> + Send + Sync;

/// What a worker needs from the session.
pub(crate) struct About {
    pub log: Log,
    pub session: String,
    pub project: PathBuf,
    /// The one of the session. So a look at it comes after what the session is saving just then.
    pub store: Option<Store>,
    pub judge: Option<Arc<dyn Model>>,
    pub version: Option<Arc<Version>>,
    pub clean: Clean,
}

/// A message whose number in the store is not known yet, and what waits for it.
struct Heard {
    text: String,
    said: Said,
    by: Option<By>,
    /// The task that it began, and the one that ended with it.
    began: Option<u32>,
    ended: Option<u32>,
    /// What it says about the answer before, and of which task that was.
    judges: Option<(u32, bool)>,
    /// The model and version that gave a corrected answer.
    corrects: Option<(Option<String>, Option<String>)>,
    /// Earlier corrections end here: with the answer before as the right one, or without any.
    settles: Option<bool>,
}

pub(crate) struct Worker {
    a: About,
    tasks: BTreeMap<u32, Task>,
    /// The number of the task that goes on now.
    n: Option<u32>,
    /// The user said something in this run. Before that nothing counts, since a session that only goes over a saved one has
    /// the same id, and its work is not that of the user's task.
    begun: bool,
    /// What the user asked in it, and what the agent answered last.
    asked: Vec<String>,
    answer: String,
    did: Did,
    files: HashSet<PathBuf>,
    /// The model that replied last, and the version in the last turn.
    model: Option<String>,
    version: Option<String>,
    heard: Vec<Heard>,
    /// Corrections of the task that no answer has settled yet.
    open: Vec<Pointer>,
    /// The last message whose number is known.
    seen: i64,
    turn: Turn,
    /// Since when the agent works without being counted yet, and how long it waited for the user in that time.
    since: Option<Instant>,
    waited: Duration,
    lines: Vec<Line>,
}

/// Works until every sender is gone.
pub(crate) fn work(mut w: Worker, from: Receiver<Event>) {
    while let Ok(event) = from.recv() {
        w.take(event);
        // If the disk is full there is nobody to tell, and the work must go on without this.
        let _ = w.a.log.write(&w.a.session, &std::mem::take(&mut w.lines));
    }
}

/// The last answer in these parts. One that came with calls was only said on the way, and counts if there is no other after
/// the user's last message.
fn answer(parts: &[Part]) -> Option<&Part> {
    let is_agent = |p: &&Part| matches!(p.what, What::Agent(_));
    let calls = |id| parts.iter().any(|p| p.id == id && matches!(p.what, What::Call { .. }));
    let turn = parts.iter().rposition(|p| matches!(p.what, What::User(_))).unwrap_or(0);
    let whole = |p: &&Part| is_agent(p) && !calls(p.id);
    let last = parts[turn..].iter().rev();
    last.clone().find(whole).or_else(|| last.clone().find(is_agent)).or_else(|| parts.iter().rev().find(whole))
}

/// Whether the user's last message got an answer that ended the turn.
fn is_answered(parts: &[Part]) -> bool {
    let turn = parts.iter().rposition(|p| matches!(p.what, What::User(_))).unwrap_or(0);
    let last = parts[turn..].last();
    last.is_some_and(|p| matches!(p.what, What::Agent(_)))
}

const DOCS: &[&str] = &["md", "txt", "rst", "adoc"];

fn is_doc(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| DOCS.contains(&e.to_lowercase().as_str()))
}

fn is_test(p: &Path) -> bool {
    let named = |n: &str| n.split(|c: char| !c.is_alphanumeric()).any(|w| matches!(w, "test" | "tests" | "spec"));
    p.components().rev().take(3).any(|c| c.as_os_str().to_str().is_some_and(named))
}

impl Worker {
    /// Also learns where an earlier run of the session left off. So it has to be made before the first message of this run is saved,
    /// or the last answer looks as if the user had already said something after it.
    pub(crate) fn new(a: About) -> Worker {
        let before = a.log.session(&a.session).unwrap_or_default();
        let mut w = Worker {
            tasks: BTreeMap::new(),
            n: None,
            begun: false,
            asked: vec![],
            answer: String::new(),
            did: Did { only_docs: true, only_tests: true, ..Did::default() },
            files: HashSet::new(),
            model: None,
            version: None,
            heard: vec![],
            open: vec![],
            seen: before.understood.keys().copied().chain(before.tasks.values().filter_map(|t| t.from)).max().unwrap_or(0),
            turn: Turn::Stopped,
            since: None,
            waited: Duration::ZERO,
            lines: vec![],
            a,
        };
        let Some((n, task)) = before.tasks.last_key_value() else { return w };
        let talk = w.a.store.as_ref().and_then(|s| s.talk(&w.a.session).ok()).unwrap_or_default();
        // Without the messages it can't be told what a new one is about.
        let Some(from) = task.from else {
            w.tasks = before.tasks;
            return w;
        };
        for p in talk.parts().iter().filter(|p| p.id >= from && p.id <= w.seen) {
            if let What::User(t) = &p.what {
                w.asked.push(t.clone());
            }
        }
        if is_answered(talk.parts()) {
            w.turn = Turn::Answered { at: Instant::now(), over: true };
        }
        if let Some(What::Agent(t)) = answer(talk.parts()).map(|p| &p.what) {
            w.answer = t.clone();
        }
        (w.n, w.model, w.version) = (Some(*n), task.model.clone(), task.version.clone());
        // Files of an earlier run count once more if they are written again.
        w.did.wrote = task.files > 0;
        if w.did.wrote {
            // Which ones they were is only known from what the task was taken for.
            (w.did.only_docs, w.did.only_tests) = (task.kind == Kind::Docs, task.kind == Kind::Tests);
        }
        // Without a file, it is only taken for one of these if a command ran.
        w.did.ran = !w.did.wrote && matches!(task.kind, Kind::Feature | Kind::Refactor | Kind::Run);
        w.open = before.corrections.into_values().filter(|p| p.right.is_none() && p.words >= from).collect();
        w.tasks = before.tasks;
        w
    }

    /// The task that goes on now.
    fn task(&mut self) -> Option<&mut Task> {
        self.tasks.get_mut(&self.n.filter(|_| self.begun)?)
    }

    fn signal(&mut self, s: Signal) {
        if let Some(t) = self.task() {
            t.add(s);
        }
    }

    fn take(&mut self, event: Event) {
        match event {
            Event::Said { text, at } => self.hear(text, at),
            Event::Call { wrote, ran_command } => {
                let docs = wrote.iter().all(|p| is_doc(p));
                let tests = wrote.iter().all(|p| is_test(p));
                self.did.only_docs &= docs;
                self.did.only_tests &= tests;
                self.did.wrote |= !wrote.is_empty();
                self.did.ran |= ran_command;
                let new = wrote.into_iter().filter(|p| self.files.insert(p.clone())).count();
                if let Some(t) = self.task() {
                    t.calls += 1;
                    t.files += new as u32;
                }
            }
            // Before the first change, a check only says how things were.
            Event::Checked { check, command, output, error } if self.did.wrote => {
                match (check, passed(&command, &output, error)) {
                    (_, None) => {}
                    (Check::Tests, Some(true)) => self.signal(Signal::TestsPassed),
                    (Check::Tests, Some(false)) => self.signal(Signal::TestsFailed),
                    (Check::Build, Some(true)) => self.signal(Signal::BuildPassed),
                    (Check::Build, Some(false)) => self.signal(Signal::BuildFailed),
                }
            }
            Event::Checked { .. } => {}
            Event::Reply { model, usage, main } => {
                if main && matches!(self.turn, Turn::Failed) {
                    self.turn = Turn::Working;
                }
                self.count(model, usage, main);
            }
            Event::Asked { at } => {
                self.since.get_or_insert(at);
            }
            // The model of a sub-agent in the background can fail after the answer.
            Event::Failed { at } if matches!(self.turn, Turn::Working) => {
                self.turn = Turn::Failed;
                self.count_time(at);
                self.since = None;
                self.keep_task(self.n);
            }
            Event::Failed { .. } => {}
            Event::Waited { from, to } => {
                if let Some(since) = self.since {
                    self.waited += to.saturating_duration_since(from.max(since));
                }
            }
            Event::Signal(s) if self.begun => {
                self.signal(s);
                self.keep_task(self.n);
            }
            Event::Answer { text, at } if self.begun => {
                self.answer = text;
                self.turn = Turn::Answered { at, over: false };
                self.end(at);
            }
            Event::Over { answered, at } if self.begun => {
                self.turn = if answered { Turn::Answered { at, over: true } } else { Turn::Stopped };
                self.end(at);
                self.since = None;
            }
            Event::Signal(_) | Event::Answer { .. } | Event::Over { .. } => {}
            Event::Reviewed(r, input) => {
                let r = self.without_keys(*r, &input);
                self.lines.push(Line::Reviewed(r));
            }
            Event::Wait(done) => {
                let _ = self.a.log.write(&self.a.session, &std::mem::take(&mut self.lines));
                let _ = done.send(());
            }
        }
    }

    fn count(&mut self, model: String, usage: Usage, main: bool) {
        let model = self.a.clean.text(&model);
        let last = self.model.clone();
        let Some(t) = self.task() else { return };
        t.cached = match t.replies {
            0 => usage.cached,
            _ => t.cached.zip(usage.cached).map(|(a, b)| a + b),
        };
        t.replies += 1;
        t.input += usage.input;
        t.output += usage.output;
        if !main {
            return;
        }
        match &t.model {
            None => t.model = Some(model.clone()),
            // The last one, so that it counts once for each change.
            Some(_) if last.is_some_and(|m| m != model) => t.add(Signal::TookOver),
            Some(_) => {}
        }
        self.model = Some(model);
    }

    fn understand(&self, text: &str) -> (Said, Option<By>) {
        if self.asked.is_empty() {
            return (Said::New, None);
        }
        // Before anything is cut, since a part of a key could not be recognised. The model may be elsewhere.
        let clean = |t: &str| self.a.clean.text(t);
        let ask = |m| judge::ask(m, &clean(&self.asked.join("\n\n")), &clean(&self.answer), &clean(text));
        let by_model = self.a.judge.as_ref().and_then(ask);
        by_model.map_or_else(|| (guess(&self.asked, text), Some(By::Words)), |s| (s, Some(By::Model)))
    }

    fn hear(&mut self, text: String, at: Instant) {
        let (said, by) = self.understand(&text);
        let mut h = Heard { text: text.clone(), said, by, began: None, ended: None, judges: None, corrects: None, settles: None };
        let before = self.n;
        // Only an answer that the user could read can be judged by what they say. Going on after a turn that failed, or
        // while the agent still works, says nothing about the work.
        let (answered, working) = match self.turn {
            Turn::Answered { at: then, over } => {
                let was_read = over || at.saturating_duration_since(then) >= READ;
                (was_read, !was_read)
            }
            Turn::Working => (false, true),
            Turn::Failed | Turn::Stopped => (false, false),
        };
        let (answered, working) = (answered && before.is_some(), working && before.is_some());
        // The time until here belongs to the work so far.
        if working {
            self.count_time(at);
        }
        (self.since, self.waited, self.begun, self.turn) = (Some(at), Duration::ZERO, true, Turn::Working);
        match said {
            Said::Correction => self.signal(Signal::Corrected),
            Said::Undo => self.signal(Signal::Undone),
            Said::Repeat if answered => self.signal(Signal::Repeated),
            Said::Right | Said::RightAndNew if answered => self.signal(Signal::SaidRight),
            Said::New if answered => self.signal(Signal::WentOn),
            _ => {}
        }
        // What is added while the agent works is a part of the same task: its next answer is about both.
        let begins = matches!(said, Said::New | Said::RightAndNew) && !working;
        if answered {
            h.judges = before.zip(match said {
                Said::Right | Said::RightAndNew => Some(true),
                s if s.is_against() => Some(false),
                _ => None,
            });
        }
        h.settles = match said {
            // What is taken back was not right.
            Said::Undo => Some(false),
            Said::Right | Said::RightAndNew | Said::New if answered => Some(true),
            // There will be no answer to the correction any more.
            _ if begins => Some(false),
            _ => None,
        };
        if said == Said::Correction && answered {
            h.corrects = Some((self.model.clone(), self.version.clone()));
        }
        if begins {
            h.ended = before;
            h.began = Some(self.begin());
        }
        self.asked.push(text);
        self.heard.push(h);
        self.version = self.a.version.as_ref().and_then(|v| v()).map(|v| self.a.clean.text(&v));
        let version = self.version.clone();
        if let Some(t) = self.task() {
            t.messages += 1;
            t.version = t.version.take().or(version);
        }
    }

    fn begin(&mut self) -> u32 {
        let n = self.tasks.keys().last().map_or(1, |n| n + 1);
        let project = misan_harness::settings::display(&self.a.project);
        self.tasks.insert(n, Task { n, at: now(), project, ..Task::default() });
        self.n = Some(n);
        self.asked.clear();
        self.files.clear();
        self.did = Did { only_docs: true, only_tests: true, ..Did::default() };
        n
    }

    fn keep_task(&mut self, n: Option<u32>) {
        let first = self.asked.first().cloned().unwrap_or_default();
        let (did, now) = (self.did, self.n);
        let Some(t) = n.and_then(|n| self.tasks.get_mut(&n)) else { return };
        if Some(t.n) == now {
            t.kind = kind(&first, did);
        }
        self.lines.push(Line::Task(t.clone()));
    }

    /// Adds the time since the last look to the task that goes on.
    fn count_time(&mut self, at: Instant) {
        let waited = std::mem::take(&mut self.waited);
        let Some(since) = self.since.replace(at) else { return };
        if let Some(t) = self.task() {
            t.ms += at.saturating_duration_since(since).saturating_sub(waited).as_millis() as u64;
        }
    }

    fn end(&mut self, at: Instant) {
        self.count_time(at);
        let ended: Vec<_> = self.heard.iter().filter_map(|h| h.ended).collect();
        self.find_messages();
        for n in ended.into_iter().chain(self.n).collect::<std::collections::BTreeSet<_>>() {
            self.keep_task(Some(n));
        }
    }

    /// Finds the numbers of the messages that came since the last look, and what they point to. By now, all are saved.
    fn find_messages(&mut self) {
        let talk = match self.a.store.as_ref().map(|s| s.talk(&self.a.session)) {
            None => Talk::default(),
            Some(Ok(talk)) => talk,
            // It was deleted, so there is nothing to point to.
            Some(Err(e)) if e.kind() == ErrorKind::NotFound => Talk::default(),
            // The database can't be asked just now. What was heard waits for the next look.
            Some(Err(_)) => return,
        };
        let heard = std::mem::take(&mut self.heard);
        let parts = talk.parts();
        for h in heard {
            let new = |p: &&Part| p.id > self.seen;
            let user = |p: &Part, is: &dyn Fn(&str) -> bool| matches!(&p.what, What::User(t) if is(t));
            let same = parts.iter().filter(new).find(|p| user(p, &|t| t == h.text));
            // The store keeps no keys, so a message with one reads differently there.
            let hidden = || parts.iter().filter(new).find(|p| user(p, &|t| t.contains("[hidden: ")));
            // Another plugin can have kept it from the agent.
            let Some(m) = same.or_else(hidden).map(|p| p.id) else { continue };
            self.seen = m;
            let before = &parts[..parts.iter().position(|p| p.id == m).unwrap_or(0)];
            let answer = answer(before).map(|p| p.id);
            self.point(&h, m, answer);
        }
        if let (Some(id), Some(t)) = (answer(parts).map(|p| p.id), self.task()) {
            t.to = Some(id).filter(|id| t.from.is_some_and(|f| f < *id)).or(t.to);
        }
    }

    fn point(&mut self, h: &Heard, message: i64, answer: Option<i64>) {
        if let Some(by) = h.by {
            self.lines.push(Line::Understood(Understood { message, said: h.said, by }));
        }
        if let Some(t) = h.began.and_then(|n| self.tasks.get_mut(&n)) {
            t.from = Some(message);
        }
        // Also without an answer, since nothing will settle them any more.
        if h.settles == Some(false) {
            self.open.clear();
        }
        let Some(answer) = answer else { return };
        if let Some(t) = h.ended.and_then(|n| self.tasks.get_mut(&n)) {
            // One from before the task is no answer to it.
            t.to = Some(answer).filter(|a| t.from.is_some_and(|f| f < *a)).or(t.to);
        }
        if let Some((n, good)) = h.judges {
            if let Some(t) = self.tasks.get_mut(&n) {
                t.judged = t.judged.or(Some(Judged { answer, good }));
            }
        }
        if h.settles == Some(true) {
            // The answer has to come after the user's words, or it is the one that they corrected.
            for mut p in std::mem::take(&mut self.open).into_iter().filter(|p| answer > p.words) {
                (p.right, p.said_right) = (Some(answer), h.said != Said::New);
                self.lines.push(Line::Correction(p));
            }
        }
        if let Some((model, version)) = h.corrects.clone() {
            let session = self.a.session.clone();
            let p = Pointer { session, before: answer, words: message, right: None, said_right: false, model, version };
            self.lines.push(Line::Correction(p.clone()));
            self.open.push(p);
        }
    }

    fn without_keys(&self, mut r: Reviewed, input: &Value) -> Reviewed {
        use crate::log::Opinion;
        let clean = |t: &mut String| *t = self.a.clean.text(t);
        // The keys go first, since a part of one that was cut could not be recognised.
        r.input = crate::shadow::shorten(&self.a.clean.json(input));
        clean(&mut r.tool);
        r.says.as_mut().map(clean);
        for v in [Some(&mut r.first), r.second.as_mut(), r.spot.as_mut()].into_iter().flatten() {
            clean(&mut v.model);
            if let Opinion::Block(why) | Opinion::Ask(why) | Opinion::Failed(why) = &mut v.opinion {
                clean(why);
            }
        }
        r
    }
}

impl Drop for Worker {
    /// A session that was deleted while the last things were written must leave nothing behind.
    fn drop(&mut self) {
        if let Some(store) = &self.a.store {
            if store.was_deleted(&self.a.session).unwrap_or(false) {
                let _ = self.a.log.forget(&self.a.session);
            }
        }
    }
}
