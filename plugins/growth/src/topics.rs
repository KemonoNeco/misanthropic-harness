//! What the agent noticed about how its conversations go. Each topic is a file with one line for each conversation that speaks
//! for it or against it. The harness counts them, so a single odd conversation changes no character.

use crate::learned::{is_name, Learned};
use crate::{signs, Here, Limits};
use std::collections::BTreeMap;

const FOLDER: &str = "learned/observations";
pub const TOGETHER: &str = "learned/together.md";
/// What takes the place of a side in a line, once the topic was looked at. Only what comes after it counts.
const DONE: [&str; 4] = ["applied", "drafted", "passed over", "undone"];

pub fn file(topic: &str) -> String {
    format!("{FOLDER}/{topic}.md")
}

/// Whether a file only holds what the agent noticed or did. It changes nothing by itself, so it is no news.
pub fn is_working_note(file: &str) -> bool {
    file.starts_with(FOLDER) || file == TOGETHER
}

/// A topic as its file has it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Topic {
    pub name: String,
    pub about: String,
    pub lines: Vec<String>,
}

/// One conversation that speaks for a topic, or against it.
struct Seen<'a> {
    session: &'a str,
    speaks_for: bool,
}

/// A line that has a side and its evidence. Others count for nothing.
fn seen(line: &str) -> Option<Seen<'_>> {
    let parts: Vec<_> = line.strip_prefix("- ")?.splitn(5, " | ").map(str::trim).collect();
    let [_, session, _, side, evidence] = parts[..] else { return None };
    let speaks_for = match side {
        "for" => true,
        "against" => false,
        _ => return None,
    };
    (!evidence.is_empty()).then_some(Seen { session, speaks_for })
}

/// The conversations of the lines of topics that are in this text.
pub fn sessions_in(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter_map(seen).map(|s| s.session)
}

fn is_done(line: &str) -> bool {
    line.strip_prefix("- ").and_then(|l| l.split(" | ").nth(2)).is_some_and(|w| DONE.contains(&w.trim()))
}

impl Topic {
    fn parse(name: &str, text: &str) -> Topic {
        let mut lines = text.lines().map(str::trim_end).filter(|l| !l.is_empty());
        let about = lines.next().unwrap_or_default().trim_start_matches("About: ").to_string();
        Topic { name: name.into(), about, lines: lines.map(String::from).collect() }
    }

    pub fn text(&self) -> String {
        format!("About: {}\n{}\n", self.about, self.lines.join("\n"))
    }

    /// The lines since the topic was last looked at.
    pub fn new_lines(&self) -> &[String] {
        &self.lines[self.lines.iter().rposition(|l| is_done(l)).map_or(0, |i| i + 1)..]
    }

    /// The conversations of these lines.
    pub fn sessions(&self) -> impl Iterator<Item = &str> {
        self.new_lines().iter().filter_map(|l| seen(l)).map(|s| s.session)
    }

    /// How many more conversations speak for it than against it, since it was last looked at.
    pub fn balance(&self) -> i64 {
        // The last word of each conversation counts.
        let sides: BTreeMap<_, _> = self.new_lines().iter().filter_map(|l| seen(l)).map(|s| (s.session, s.speaks_for)).collect();
        sides.values().map(|f| if *f { 1 } else { -1 }).sum()
    }

    /// Notes that it was looked at, so that only what comes later counts.
    pub fn done(&mut self, day: &str, by: &str, what: &str) {
        debug_assert!(DONE.contains(&what));
        self.lines.push(format!("- {day} | {by} | {what}"));
    }
}

pub fn load(learned: &Learned) -> Vec<Topic> {
    let names = learned.names(FOLDER, Some(".md"));
    names.iter().filter_map(|n| Some(Topic::parse(n, &learned.read(&file(n))?))).collect()
}

/// Each topic in a line, if it only comes from conversations that may be seen.
pub fn list(learned: &Learned, may_see: impl Fn(&str) -> bool) -> String {
    load(learned).iter().filter(|t| t.lines.iter().filter_map(|l| seen(l)).all(|s| may_see(s.session))).map(|t| format!("- {}: {}", t.name, t.about)).collect::<Vec<_>>().join("\n")
}

/// Those that enough conversations speak for.
pub fn ready(learned: &Learned, limits: &Limits) -> Vec<Topic> {
    load(learned).into_iter().filter(|t| t.balance() >= limits.conversations as i64).collect()
}

/// One line without what separates the parts of a line.
pub fn line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").replace(" | ", " / ")
}

/// What an observation says.
pub struct Noticed<'a> {
    pub name: &'a str,
    pub about: &'a str,
    /// During work, and else in small talk.
    pub at_work: bool,
    pub speaks_for: bool,
    /// Checked by the harness.
    pub evidence: &'a str,
    /// The evidence is a figure, and no words of the user.
    pub counted: bool,
    /// The conversation had text by others before.
    pub others: bool,
}

/// A topic with one more line. A second one from the same conversation takes the place of the first.
pub fn with(here: &Here, n: &Noticed) -> Result<Topic, String> {
    let (mut name, mut about) = (n.name.to_string(), n.about);
    if !is_name(&name) {
        return Err("A topic has a short name of small letters, digits and hyphens, such as shorter-answers.".into());
    }
    if n.others && here.learned.read(&file(&name)).is_none() {
        // Even a few words of a page could tell a later review what to do. So a new topic only gets the words of the user or of the harness.
        about = n.evidence;
        // One figure of one conversation counts once, also if a review is done over.
        let is_it = |t: &Topic| n.counted && t.about == line(about) && t.lines.iter().filter_map(|l| seen(l)).any(|s| s.session == here.session);
        let there = load(&here.learned).into_iter().find(is_it).map(|t| t.name);
        let new = || (1..).map(|i| format!("noticed-{i}")).find(|n| !here.learned.path(&file(n)).exists());
        name = there.or_else(new).unwrap_or(name);
    }
    let mut topic = match here.learned.read(&file(&name)) {
        Some(t) => Topic::parse(&name, &t),
        None => {
            if about.trim().is_empty() {
                return Err("A new topic needs a text that says what it is about.".into());
            }
            // The sentence about a figure is always almost the same, whatever was noticed.
            let is_like = |t: &Topic| !(n.others && n.counted) && signs::alike(&t.about, about) >= 0.6;
            let places = here.learned.places();
            let is_here = |t: &Topic| here.is_open(&places.of(&file(&t.name), Some(&t.text())));
            if let Some(t) = load(&here.learned).into_iter().filter(is_here).find(is_like) {
                return Err(format!("There is the topic {} already: {}. File it there.", t.name, t.about));
            }
            Topic { name, about: line(about), lines: vec![] }
        }
    };
    let since = topic.lines.len() - topic.new_lines().len();
    let mut at = 0;
    topic.lines.retain(|l| {
        at += 1;
        at <= since || seen(l).is_none_or(|s| s.session != here.session)
    });
    let (day, side) = (here.learned.today(), if n.speaks_for { "for" } else { "against" });
    let situation = if n.at_work { "work" } else { "talk" };
    topic.lines.push(format!("- {day} | {} | {situation} | {side} | {}", here.session, line(n.evidence)));
    Ok(topic)
}

/// Adds the line about this conversation to what the user and the agent did together.
pub fn with_together(here: &Here, text: &str) -> Result<String, String> {
    let text = line(text);
    if text.is_empty() {
        return Err("Say in one line what you did together.".into());
    }
    let text = misan_harness::tools::cut(&text, 300);
    let end = format!(" [{}]", here.session);
    let old = here.learned.read(TOGETHER).unwrap_or_default();
    let mut lines: Vec<_> = old.lines().filter(|l| !l.is_empty() && !l.ends_with(&end)).map(String::from).collect();
    lines.push(format!("- {}: {text}{end}", here.learned.today()));
    Ok(lines.join("\n") + "\n")
}

/// All of these lines without the ids of the conversations, each with the labels of where that was.
pub fn each_together(here: &Here) -> Vec<(String, Vec<String>)> {
    let text = here.learned.read(TOGETHER).unwrap_or_default();
    let of: BTreeMap<_, _> = here.learned.journal().into_iter().filter(|c| c.file == TOGETHER).map(|c| (c.session, c.places)).collect();
    let one = |l: &str| {
        let (line, session) = l.rsplit_once(" [").unwrap_or((l, ""));
        (line.to_string(), of.get(session.trim_end_matches(']')).cloned().unwrap_or_default())
    };
    text.lines().filter(|l| !l.trim().is_empty()).map(one).collect()
}

/// The newest lines that fit, the newest last and without the ids of the conversations.
pub fn together(here: &Here) -> Option<String> {
    let mut lines = each_together(here);
    lines.retain(|(_, places)| here.is_open(places));
    let mut left = here.limits.together_chars;
    let mut all = vec![];
    for (l, _) in lines.into_iter().rev() {
        let Some(rest) = left.checked_sub(l.chars().count() + 1) else { break };
        left = rest;
        all.push(l);
    }
    all.reverse();
    Some(all.join("\n")).filter(|t| !t.is_empty())
}
