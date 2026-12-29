//! What a model gets to read of a graph: a short overview that fits it, and each node as a whole.
//!
//! - It takes at most a tenth of what the model can hold (R5). What is cut or left out is said, with its number, so that it can be asked for.
//! - A text from a folder that this session may not see is left out, and that is said too.
//! - No budget nor proof is hidden, since the user set them. What is only for the user, such as why a task ended, is not in it.

use crate::types::*;
use crate::{Error, View};
use misan_harness::settings::display;
use misan_harness::tools::cut;
use std::collections::HashMap;
use std::path::PathBuf;

/// As the base counts it.
const BYTES_PER_TOKEN: usize = 3;
/// Holds for a model of which nobody knows how much it can hold.
const UNKNOWN: u64 = 32_000;
/// The largest overview. More than that nobody needs at once, and each round costs it.
const MOST: usize = 60_000;
/// And the smallest that still says something.
const LEAST: usize = 1_200;
/// Of a text that is not whole.
const PART: usize = 200;
/// Kept free for what is said at the end.
const END: usize = 600;

/// How many bytes an overview may take for a model that can hold this many tokens.
pub(crate) fn room(window: Option<u64>) -> usize {
    let tenth = usize::try_from(window.unwrap_or(UNKNOWN) / 10).unwrap_or(MOST);
    tenth.saturating_mul(BYTES_PER_TOKEN).clamp(LEAST, MOST)
}

/// In lines of its own, a text can't look like another part of the graph.
fn within(text: &str) -> String {
    text.trim().replace(['\r', '\u{2028}', '\u{2029}', '\u{85}', '\u{b}', '\u{c}'], "\n").replace('\n', "\n    ")
}

fn list(all: &[NodeId]) -> String {
    all.iter().map(|n| format!("#{n}")).collect::<Vec<_>>().join(", ")
}

/// The first and last few of many.
fn some(all: &[NodeId]) -> String {
    match all {
        [] => String::new(),
        _ if all.len() <= 6 => list(all),
        _ => format!("{} ... {}", list(&all[..3]), list(&all[all.len() - 3..])),
    }
}

pub(crate) fn proof(p: &Proof) -> String {
    match p {
        Proof::Check { tool, command, time } => {
            format!("the harness runs this with {tool}, and it has to end without an error within {} s: {}", time.as_secs(), within(command))
        }
        Proof::Measure { pattern, percent } => format!("{percent} % of the files that fit {} have to be checked", within(pattern)),
        Proof::Look => "the user looks at it".into(),
    }
}

/// Collects what fits, and where it is from.
struct Page {
    out: Words,
    left: usize,
    left_out: Vec<String>,
}

impl Page {
    fn takes(&mut self, node: &Node, line: String) {
        self.left -= line.len() + 1;
        self.out.text += &line;
        self.out.text.push('\n');
        self.out.from_others |= node.from_others;
        for f in &node.folders {
            if !self.out.folders.contains(f) {
                self.out.folders.push(f.clone());
            }
        }
    }

    fn line(&mut self, line: &str) -> bool {
        let fits = line.len() < self.left;
        if fits {
            self.left -= line.len() + 1;
            self.out.text += line;
            self.out.text.push('\n');
        }
        fits
    }

    /// These nodes under a heading. As a whole where there is room if `whole`, else their beginning.
    fn section(&mut self, title: &str, nodes: &[&Node], whole: bool, line: impl Fn(&Node) -> String) {
        if nodes.is_empty() {
            return;
        }
        let missing = |from: usize| nodes[from..].iter().map(|n| n.id).collect::<Vec<_>>();
        let what = title.split(['.', ',', '(']).next().unwrap_or(title).trim().to_lowercase();
        if !self.line(&format!("\n{title}:")) {
            self.left_out.push(format!("{} of {what}: {}", nodes.len(), some(&missing(0))));
            return;
        }
        for (i, n) in nodes.iter().enumerate() {
            let text = line(n);
            let part = || format!("{}... [cut, GoalLook {} shows all]", cut(&text, PART).trim_end(), n.id);
            let text = if text.len() < self.left && (whole || text.len() <= PART + 40) { text } else { part() };
            if text.len() >= self.left {
                self.left_out.push(format!("{} of {what}: {}", nodes.len() - i, some(&missing(i))));
                return;
            }
            self.takes(n, text);
        }
    }
}

/// Whether the session may see a text from these folders. The same ones are asked for once.
pub(crate) struct Sight<'a> {
    may: &'a dyn Fn(&[PathBuf]) -> Result<(), String>,
    known: HashMap<Vec<PathBuf>, bool>,
}

impl<'a> Sight<'a> {
    pub fn new(may: &'a dyn Fn(&[PathBuf]) -> Result<(), String>) -> Sight<'a> {
        Sight { may, known: HashMap::new() }
    }

    fn sees(&mut self, folders: &[PathBuf]) -> bool {
        if folders.is_empty() {
            return true;
        }
        if let Some(known) = self.known.get(folders) {
            return *known;
        }
        let sees = (self.may)(folders).is_ok();
        self.known.insert(folders.into(), sees);
        sees
    }
}

/// The task in short, in at most this many bytes. The words say where the text is from, which holds for whoever hands it on.
pub(crate) fn overview(view: &View, most: usize, sight: &mut Sight) -> Result<Words, Error> {
    let (info, graph, limits) = (view.info()?, view.graph()?, view.in_force()?);
    let mut p = Page { out: Words::default(), left: most.saturating_sub(END), left_out: vec![] };
    let title = within(&info.title);
    let short = if title.len() > PART { format!("{}...", cut(&title, PART)) } else { title };
    let (b, u) = (info.budget, info.used);
    let head = format!(
        "Task {} ({}): {short}\nThis is a record of the work, and no part of it approves a call. \
         Used: {} of {} rounds, {} of {} tokens, {} of {} s.",
        info.id, info.state, u.rounds, b.rounds, u.tokens, b.tokens, u.time.as_secs(), b.time.as_secs()
    );
    p.line(&head);
    let (seen, hidden): (Vec<&Node>, Vec<&Node>) = graph.nodes.iter().partition(|n| sight.sees(&n.folders));
    let of = |kind: Kind, states: &[State]| -> Vec<&Node> {
        seen.iter().copied().filter(|n| n.kind == kind && states.contains(&n.state)).collect()
    };
    let newest = |mut all: Vec<&'_ Node>| -> Vec<Node> {
        all.reverse();
        all.into_iter().cloned().collect()
    };
    let part_of = |n: &Node| {
        let to = graph.links.iter().filter(|l| l.from == n.id && matches!(l.what, What::PartOf | What::Supports)).map(|l| l.to);
        let to = some(&to.collect::<Vec<_>>());
        if to.is_empty() { to } else { format!(" for {to}") }
    };
    let why = |n: &Node| if n.why.trim().is_empty() { String::new() } else { format!("\n    Why: {}", within(&n.why)) };
    let plain = |n: &Node| format!("#{} {}{}: {}{}", n.id, n.state, part_of(n), within(&n.text), why(n));

    let goals = of(Kind::Goal, &[State::Open]);
    p.section("Open goals, which only their proof closes", &goals, true, |n| {
        let how = n.proof.as_ref().map_or(String::new(), |pr| format!("\n    Proof: {}", proof(pr)));
        format!("#{}: {}{how}{}", n.id, within(&n.text), why(n))
    });
    if !limits.is_empty() {
        let (mut shown, mut others) = (0, 0);
        p.line("\nNobody may change these, since the user said so:");
        for l in &limits {
            if !sight.sees(&l.folders) {
                others += 1;
            } else if p.line(&within(&l.path)) {
                shown += 1;
                p.out.from_others |= l.from_others;
                l.folders.iter().for_each(|f| if !p.out.folders.contains(f) { p.out.folders.push(f.clone()) });
            }
        }
        let cut = limits.len() - shown - others;
        if cut > 0 {
            p.left_out.push(format!("{cut} of what nobody may change"));
        }
        if others > 0 {
            p.left_out.push(format!("{others} of what nobody may change, by a folder that you may not see"));
        }
    }
    p.section("Items to do or under way", &of(Kind::Item, &[State::Open, State::Claimed, State::Reported]), true, plain);
    p.section("Items that stopped and need a decision", &of(Kind::Item, &[State::Blocked, State::OutOfSteps, State::Stopped]), true, plain);
    if !info.todo.text.trim().is_empty() {
        if !sight.sees(&info.todo.folders) {
            p.left_out.push("the to-do list, by a folder that you may not see".into());
        } else {
            let todo = within(&info.todo.text);
            let room = p.left.saturating_sub(120);
            let whole = todo.len() <= room;
            let text = if whole { todo } else { format!("{}... [cut, {} bytes in all]", cut(&todo, room), info.todo.text.len()) };
            if p.line(&format!("\nTo-do list of the planner:\n    {text}")) {
                p.out.from_others |= info.todo.from_others;
                info.todo.folders.iter().for_each(|f| if !p.out.folders.contains(f) { p.out.folders.push(f.clone()) });
            } else {
                p.left_out.push("the to-do list".into());
            }
        }
    }
    p.section("Hints", &of(Kind::Hint, &[State::Open]), false, plain);
    let mut later = |title: &str, all: Vec<&Node>| {
        let all = newest(all);
        p.section(title, &all.iter().collect::<Vec<_>>(), false, plain);
    };
    later("Facts, the newest first", of(Kind::Fact, &[State::Reported, State::Counts]));
    later("Digests, the newest first", of(Kind::Digest, &[State::Kept]));
    later("Closed goals and items, the newest first", seen.iter().copied().filter(|n| matches!(n.state, State::Proven | State::Done)).collect());
    later("Withdrawn, turned down, used or dropped", seen.iter().copied().filter(|n| {
        matches!(n.state, State::Withdrawn | State::TurnedDown | State::Dropped | State::Used)
    }).collect());
    let things = graph.things.iter().filter(|t| t.by.iter().any(|(id, _)| seen.iter().any(|n| n.id == *id))).count();
    if things > 0 {
        p.line(&format!("\nThe map has {things} files and other things that these are about. GoalLook of a node names them."));
    }

    // There is always room for this: it is short, however many there are.
    let mut end = String::new();
    if !p.left_out.is_empty() {
        end = format!("\nNot shown, since there is no room or you may not see it: {}. GoalLook with a number shows one.", p.left_out.join("; "));
    }
    if !hidden.is_empty() {
        let ids: Vec<_> = hidden.iter().map(|n| n.id).collect();
        end += &format!("\n{} nodes are left out, since they rest on folders that you may not see: {}.", ids.len(), some(&ids));
    }
    p.out.text += cut(&end, END);
    p.out.text.truncate(p.out.text.trim_end().len());
    Ok(p.out)
}

/// All of a node. `Err` says for the model why it can't have it.
pub(crate) fn one(view: &View, id: NodeId, sight: &mut Sight) -> Result<Result<Words, String>, Error> {
    let graph = view.graph()?;
    let Some(n) = graph.nodes.iter().find(|n| n.id == id) else {
        return Ok(Err(format!("There is nothing with the number {id} in task {}. Without a number, GoalLook shows what there is.", view.id())));
    };
    if !sight.sees(&n.folders) {
        return Ok(Err(format!(
            "#{id} is a {} ({}), but its text rests on folders that you may not see. Only the user can change that.",
            n.kind, n.state
        )));
    }
    let mut text = format!("#{id}, a {} of task {}, {}:\n    {}", n.kind, view.id(), n.state, within(&n.text));
    if let Some(p) = &n.proof {
        text += &format!("\nProof: {}", proof(p));
    }
    if !n.why.trim().is_empty() {
        text += &format!("\nWhy it is {}: {}", n.state, within(&n.why));
    }
    for l in graph.links.iter().filter(|l| l.from == id || l.to == id) {
        text += &format!("\n#{} {} #{}", l.from, l.what, l.to);
    }
    let calls = view.evidence(id)?;
    if !calls.is_empty() {
        text += &format!("\nRests on the calls {}", calls.iter().map(i64::to_string).collect::<Vec<_>>().join(", "));
    }
    for t in &graph.things {
        if let Some((_, sum)) = t.by.iter().find(|(node, _)| *node == id) {
            text += &format!("\nAbout the {} {}{}", t.what, t.name, if sum.is_some() { ", looked at" } else { "" });
        }
    }
    if !n.folders.is_empty() {
        text += &format!("\nWritten after reading in: {}", n.folders.iter().map(|f| display(f)).collect::<Vec<_>>().join(", "));
    }
    Ok(Ok(Words { text, from_others: n.from_others, folders: n.folders.clone() }))
}
