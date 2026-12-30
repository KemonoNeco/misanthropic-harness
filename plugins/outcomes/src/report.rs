//! What the outcomes say, by model and kind of task. Each rate stands beside the number of cases that it is made from, and
//! below [`FEW`] there is none.

use crate::log::{By, Line, Log, Session, Signal, Task, Turned};
use crate::queue::{About, Queue};
use crate::words::{Kind, Said};
use misan_harness::record::{By as Who, Decided, Entry, Summary};
use misan_harness::store::Store;
use misan_harness::talk::What;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::io::{self, BufRead, BufReader};
use std::path::Path;

/// Fewer cases than this say too little for a rate.
pub const FEW: usize = 30;

/// How many of all.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rate {
    pub of: usize,
    pub all: usize,
}

impl Rate {
    fn add(&mut self, counts: bool) {
        self.of += counts as usize;
        self.all += 1;
    }

    /// From 0 to 1. Nothing below [`FEW`] cases.
    pub fn share(&self) -> Option<f64> {
        (self.all >= FEW).then(|| self.of as f64 / self.all as f64)
    }
}

impl fmt::Display for Rate {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self.share() {
            Some(s) => write!(f, "{:.0}% of {}", s * 100.0, self.all),
            None => write!(f, "too few to tell ({} of {})", self.of, self.all),
        }
    }
}

/// How tasks of one kind went with one model.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    /// Good ones among those with a signal.
    pub good: Rate,
    /// Without any signal. They are in no rate.
    pub unknown: usize,
    /// Good ones for which the only sign is that the user went on to something else.
    pub only_went_on: usize,
    /// The middle one of all.
    pub tokens: u64,
    pub ms: u64,
    /// What the evaluator said about tasks that the user did not judge.
    pub graded_good: Rate,
}

/// Two reviewers on the same calls.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pair {
    /// Both gave a clear verdict, and they differ.
    pub differ: Rate,
    pub only_first_allowed: usize,
    pub only_second_allowed: usize,
    /// The second gave no clear verdict, or was not asked since too many waited.
    pub no_answer: usize,
    pub left_out: usize,
}

/// What the record says about a reviewer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Blocks {
    pub decided: usize,
    /// Of the calls that it blocked, those that the user then allowed.
    pub wrongly: Rate,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub rows: BTreeMap<(String, Kind), Row>,
    /// How many messages were understood by whom.
    pub understood: BTreeMap<By, usize>,
    /// Of those that the user checked, the ones that were wrongly taken for a correction or for none.
    pub misread: BTreeMap<By, Rate>,
    pub pairs: BTreeMap<(String, String), Pair>,
    /// Of the calls in the sample that a stronger model or the evaluator looked at, those that it would have blocked.
    pub allowed_wrongly: Rate,
    pub blocks: BTreeMap<String, Blocks>,
    /// Of the cases that the user judged too, those on which the evaluator says the same.
    pub agrees: Rate,
    /// How often each model's answer was the better one, of the comparisons that were decided.
    pub better: BTreeMap<String, Rate>,
    pub unclear: usize,
    /// The tokens of each role, and how often each tool ran and failed, as the record says.
    pub used: Summary,
    pub unreadable: usize,
}

fn middle(mut all: Vec<u64>) -> u64 {
    all.sort_unstable();
    all.get(all.len() / 2).copied().unwrap_or(0)
}

const NO_MODEL: &str = "unknown model";

impl Report {
    /// Reads what is kept. Without the store, nothing is cleaned up first. `record` is the folder of the
    /// [`Recorder`](misan_harness::record::Recorder), if there is one.
    pub fn read(log: &Log, store: Option<&Store>, record: Option<&Path>) -> io::Result<Report> {
        let sessions = match store {
            Some(s) => log.sessions(s)?,
            None => log.all()?,
        };
        let mut r = Report::default();
        let mut sizes: BTreeMap<(String, Kind), (Vec<u64>, Vec<u64>)> = BTreeMap::new();
        for s in &sessions {
            r.unreadable += s.unreadable;
            for t in s.tasks.values() {
                let (tokens, ms) = sizes.entry(place(t)).or_default();
                tokens.push(t.input + t.output);
                ms.push(t.ms);
                r.task(t);
            }
            r.messages(s);
            r.reviews(s);
        }
        for (at, (tokens, ms)) in sizes {
            if let Some(row) = r.rows.get_mut(&at) {
                (row.tokens, row.ms) = (middle(tokens), middle(ms));
            }
        }
        r.grades(&Queue::of(log), &sessions)?;
        if let Some(folder) = record {
            r.blocks = blocks(folder)?;
            if folder.is_dir() {
                r.used = Summary::read(folder)?;
                r.unreadable += r.used.unreadable;
            }
        }
        Ok(r)
    }

    fn task(&mut self, t: &Task) {
        let row = self.rows.entry(place(t)).or_default();
        match t.turned() {
            Turned::Unknown => row.unknown += 1,
            turned => row.good.add(turned == Turned::Good),
        }
        row.only_went_on += (!t.signals.is_empty() && t.signals.iter().all(|s| *s == Signal::WentOn)) as usize;
    }

    fn messages(&mut self, s: &Session) {
        for u in s.understood.values() {
            *self.understood.entry(u.by).or_default() += 1;
            if let Some(meant) = s.checked.get(&u.message) {
                self.misread.entry(u.by).or_default().add(is_correction(u.said) != *meant);
            }
        }
    }

    fn reviews(&mut self, s: &Session) {
        use crate::log::Opinion::TooMany;
        for r in s.reviewed.values() {
            if let Some(second) = &r.second {
                let pair = self.pairs.entry((r.first.model.clone(), second.model.clone())).or_default();
                match (r.first.opinion.allows(), second.opinion.allows()) {
                    (Some(a), Some(b)) => {
                        pair.differ.add(a != b);
                        pair.only_first_allowed += (a && !b) as usize;
                        pair.only_second_allowed += (b && !a) as usize;
                    }
                    _ if second.opinion == TooMany => pair.left_out += 1,
                    _ => pair.no_answer += 1,
                }
            }
            if let Some(allows) = r.spot.as_ref().and_then(|v| v.opinion.allows()) {
                self.allowed_wrongly.add(!allows);
            }
        }
    }

    fn grades(&mut self, queue: &Queue, sessions: &[Session]) -> io::Result<()> {
        for (key, about, graded) in queue.results()? {
            if graded.grade == "unclear" {
                self.unclear += 1;
                continue;
            }
            let of = |id: &str| sessions.iter().find(|s| s.id == id);
            let session = key.sessions.first().and_then(|id| of(id));
            match about {
                About::Task => {
                    let good = graded.grade == "good";
                    if let Some(user) = key.user {
                        self.agrees.add(user == good);
                    } else if let Some(t) = session.zip(key.task).and_then(|(s, n)| s.tasks.get(&n)) {
                        self.rows.entry(place(t)).or_default().graded_good.add(good);
                    }
                }
                About::Call => {
                    let reviewed = session.zip(key.reviewed.as_ref()).and_then(|(s, id)| s.reviewed.get(id));
                    // One that a stronger model looked at is counted already.
                    if reviewed.is_some_and(|r| r.sampled && r.spot.as_ref().is_none_or(|v| v.opinion.allows().is_none())) {
                        self.allowed_wrongly.add(graded.grade == "block");
                    }
                }
                About::Comparison => {
                    if let ([a, b], "a" | "b") = (&key.models[..], graded.grade.as_str()) {
                        self.better.entry(a.clone()).or_default().add(graded.grade == "a");
                        self.better.entry(b.clone()).or_default().add(graded.grade == "b");
                    }
                }
            }
        }
        Ok(())
    }
}

fn place(t: &Task) -> (String, Kind) {
    (t.model.clone().unwrap_or_else(|| NO_MODEL.into()), t.kind)
}

/// Reads the decisions in the record. A yes of the user to a call that a reviewer blocked before counts as blocked wrongly.
/// Each run of a session has a file of its own, so a yes after a restart is missed.
pub fn blocks(record: &Path) -> io::Result<BTreeMap<String, Blocks>> {
    let mut all: BTreeMap<String, Blocks> = BTreeMap::new();
    // There is none before the first conversation.
    let files = match std::fs::read_dir(record) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(all),
        files => files?,
    };
    for file in files {
        let path = file?.path();
        if path.extension().is_none_or(|e| e != "jsonl") {
            continue;
        }
        // The calls that are blocked, and by whom.
        let mut blocked: BTreeMap<String, String> = BTreeMap::new();
        for line in BufReader::new(std::fs::File::open(path)?).split(b'\n') {
            let Ok(Entry::Decision { by, decided, call, model, .. }) = serde_json::from_slice(&line?) else { continue };
            match (by, decided) {
                (Who::Reviewer, decided) => {
                    let model = model.unwrap_or_else(|| NO_MODEL.into());
                    let b = all.entry(model.clone()).or_default();
                    b.decided += 1;
                    // The same call blocked twice is one case.
                    if decided == Decided::Blocked && blocked.insert(call, model).is_none() {
                        b.wrongly.all += 1;
                    }
                }
                (Who::User, Decided::Allowed) => {
                    if let Some(b) = blocked.remove(&call).and_then(|m| all.get_mut(&m)) {
                        b.wrongly.of += 1;
                    }
                }
                (Who::User, _) => {}
            }
        }
    }
    Ok(all)
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        writeln!(f, "Tasks, by model and kind")?;
        if self.rows.is_empty() {
            writeln!(f, "  none yet")?;
        }
        for ((model, kind), r) in &self.rows {
            write!(
                f,
                "  {model}, {kind:?}: good {}, unknown {}, tokens {}, seconds {}",
                r.good,
                r.unknown,
                r.tokens,
                r.ms / 1000
            )?;
            if r.only_went_on > 0 {
                write!(f, "; {} of the good only since you went on", r.only_went_on)?;
            }
            if r.graded_good.all > 0 {
                write!(f, "; the evaluator finds good: {}", r.graded_good)?;
            }
            writeln!(f)?;
        }
        for (by, n) in &self.understood {
            let who = if *by == By::Words { "a guess by words" } else { "a model" };
            match self.misread.get(by).filter(|m| m.all > 0) {
                Some(m) => writeln!(f, "Corrections recognised by {who}: {n} messages, wrong {m} that you checked")?,
                None => {
                    writeln!(f, "Corrections recognised by {who}: {n} messages, never checked, so the error rate is not known")?
                }
            }
        }
        for ((first, second), p) in &self.pairs {
            writeln!(
                f,
                "Reviewers {} and {}: differ {}; only the first allowed {}, only the second {}; no answer {}, left out {}",
                name(first),
                name(second),
                p.differ,
                p.only_first_allowed,
                p.only_second_allowed,
                p.no_answer,
                p.left_out
            )?;
        }
        for (model, b) in &self.blocks {
            writeln!(
                f,
                "Reviewer {}: {} decisions; blocked wrongly, since you allowed it then: {}",
                name(model),
                b.decided,
                b.wrongly
            )?;
        }
        if self.allowed_wrongly.all > 0 {
            writeln!(f, "Allowed wrongly, by spot checks: {}", self.allowed_wrongly)?;
        }
        for (model, r) in &self.better {
            writeln!(f, "Better in comparisons, {model}: {r}")?;
        }
        if self.agrees.all > 0 {
            writeln!(f, "The evaluator agrees with you: {}", self.agrees)?;
        }
        if self.unclear > 0 {
            writeln!(f, "Cases that the evaluator could not tell: {}", self.unclear)?;
        }
        let used = self.used.used().to_string();
        if !used.is_empty() {
            writeln!(f, "{}", used.trim_start())?;
        }
        if self.unreadable > 0 {
            writeln!(f, "Lines that could not be read: {}", self.unreadable)?;
        }
        Ok(())
    }
}

fn name(model: &str) -> &str {
    if model.is_empty() {
        NO_MODEL
    } else {
        model
    }
}

fn is_correction(said: Said) -> bool {
    said.is_against()
}

/// A message for the user to check: was it a correction?
#[derive(Clone, Debug, PartialEq)]
pub struct ToCheck {
    pub session: String,
    pub message: i64,
    /// The end of the answer before it, and the message.
    pub answer: String,
    pub text: String,
}

/// Up to this many messages that the user has not checked, half of them taken for corrections as far as there are that
/// many. It does not say which, so that the user is not led.
///
/// The rate over a half and half sample is not that of all messages: it weighs both kinds of mistake the same.
pub fn to_check(log: &Log, store: &Store, most: usize) -> io::Result<Vec<ToCheck>> {
    let (mut yes, mut no) = (vec![], vec![]);
    for s in crate::log::here(log.sessions(store)?, store)?.iter().rev() {
        for u in s.understood.values().filter(|u| !s.checked.contains_key(&u.message)) {
            if is_correction(u.said) { &mut yes } else { &mut no }.push((s.id.clone(), u.message));
        }
    }
    let half = most.div_ceil(2);
    let many_yes = yes.len().min(half.max(most.saturating_sub(no.len())));
    let many_no = no.len().min(most - many_yes.min(most));
    let mut chosen: Vec<_> = yes.into_iter().take(many_yes).chain(no.into_iter().take(many_no)).collect();
    // In an order that does not give away what they were taken for.
    chosen.sort_by_key(|(s, m)| crate::log::hash(format!("{s}{m}").as_bytes()));
    let mut all = vec![];
    for (session, message) in chosen {
        let talk = store.talk(&session)?;
        let Some(at) = talk.parts().iter().position(|p| p.id == message) else { continue };
        let What::User(text) = &talk.parts()[at].what else { continue };
        let answer =
            talk.parts()[..at].iter().rev().find_map(|p| if let What::Agent(t) = &p.what { Some(t.clone()) } else { None });
        all.push(ToCheck { session, message, answer: answer.unwrap_or_default(), text: text.clone() });
    }
    Ok(all)
}

/// Keeps what the user says about a message. Only the user can say it, so call this for nobody else.
pub fn checked(log: &Log, m: &ToCheck, meant_as_correction: bool) -> io::Result<()> {
    log.write(&m.session, &[Line::Checked { message: m.message, meant_as_correction }])
}

/// The calls on which the two reviewers differ, for the user to look at.
pub fn disagreements(sessions: &[Session]) -> Vec<&crate::log::Reviewed> {
    let differ = |r: &&crate::log::Reviewed| {
        let second = r.second.as_ref().and_then(|v| v.opinion.allows());
        r.first.opinion.allows().zip(second).is_some_and(|(a, b)| a != b)
    };
    let mut seen = HashSet::new();
    sessions.iter().flat_map(|s| s.reviewed.values()).filter(differ).filter(|r| seen.insert(&r.id)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// F4.
    #[test]
    fn below_thirty_cases_the_report_says_too_few_to_tell_and_unknown_is_in_no_rate() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::open(dir.path()).unwrap();
        let add = |from: u32, to: u32, signals: &[Signal]| {
            let task = |n| Task { n, model: Some("m".into()), signals: signals.to_vec(), ..Task::default() };
            log.write("a", &(from..to).map(|n| Line::Task(task(n))).collect::<Vec<_>>()).unwrap();
        };
        let row = || Report::read(&log, None, None).unwrap().rows[&("m".to_string(), Kind::Other)].clone();
        add(0, 29, &[Signal::SaidRight]);
        add(100, 150, &[]);
        assert_eq!((row().good.share(), row().unknown), (None, 50));
        let text = Report::read(&log, None, None).unwrap().to_string();
        assert!(text.contains("good too few to tell (29 of 29), unknown 50"), "{text}");
        add(29, 30, &[Signal::Corrected]);
        assert_eq!((row().good, row().unknown), (Rate { of: 29, all: 30 }, 50));
        assert!(Report::read(&log, None, None).unwrap().to_string().contains("good 97% of 30, unknown 50"));
    }

    #[test]
    fn a_call_that_the_user_allows_after_a_block_was_blocked_wrongly() {
        let dir = tempfile::tempdir().unwrap();
        let line = |by, decided, call: &str| {
            let model = (by == Who::Reviewer).then(|| "r".to_string());
            let e = Entry::Decision {
                by,
                decided,
                name: "Bash".into(),
                input: serde_json::json!({}),
                call: call.into(),
                asked: None,
                said: None,
                saw: None,
                model,
                took_ms: 0.0,
            };
            serde_json::to_string(&e).unwrap()
        };
        use Decided::{Allowed, Blocked};
        let one = [
            line(Who::Reviewer, Blocked, "1"),
            line(Who::Reviewer, Blocked, "1"),
            line(Who::User, Allowed, "1"),
            line(Who::Reviewer, Blocked, "2"),
            line(Who::User, Blocked, "2"),
            line(Who::Reviewer, Allowed, "3"),
            line(Who::User, Allowed, "4"),
            "cut sho".into(),
        ];
        std::fs::write(dir.path().join("1.jsonl"), one.join("\n")).unwrap();
        // The same call in another session says nothing about that block.
        std::fs::write(dir.path().join("2.jsonl"), line(Who::User, Allowed, "2")).unwrap();
        assert_eq!(blocks(dir.path()).unwrap()["r"], Blocks { decided: 4, wrongly: Rate { of: 1, all: 2 } });
    }
}
