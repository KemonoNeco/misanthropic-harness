//! What a model gets to read of a graph: a short overview that fits it, and each node as a whole.
//!
//! - It takes at most a tenth of what the model can hold (R5). What is cut or left out is said, with its number, so that it can be asked for.
//! - A text from a folder that this session may not see is left out, and that is said too.
//! - No budget nor proof is hidden, since the user set them. What is only for the user, such as why a task ended, is not in it.

use crate::digest::{says, short_for};
use crate::types::*;
use crate::{Error, View};
use misan_harness::settings::display;
use misan_harness::tools::cut;
use std::collections::{BTreeMap, HashMap, HashSet};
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
/// How many leads are named at once. The others come once these have items.
const LEADS: usize = 60;
/// The same for those of other goals of the project.
const ELSEWHERE: usize = 20;
/// Of what a node is about, when it is shown whole.
const ABOUT: usize = 300;
/// Kept free for what is said at the end.
const END: usize = 600;

/// How many bytes an overview may take for a model that can hold this many tokens.
pub(crate) fn room(window: Option<u64>) -> usize {
    let tenth = usize::try_from(window.unwrap_or(UNKNOWN) / 10).unwrap_or(MOST);
    tenth.saturating_mul(BYTES_PER_TOKEN).clamp(LEAST, MOST)
}

/// In lines of its own, a text can't look like another part of the graph.
pub(crate) fn within(text: &str) -> String {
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
        Proof::Judged => "another agent looks at the work and judges it".into(),
    }
}

/// Collects what fits, and where it is from.
struct Page {
    out: Words,
    left: usize,
    /// How many of what, and which.
    left_out: Vec<(String, String)>,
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
            self.left_out.push((format!("{} of {what}", nodes.len()), some(&missing(0))));
            return;
        }
        for (i, n) in nodes.iter().enumerate() {
            let text = line(n);
            let part = || format!("{}... [cut, GoalLook {} shows all]", cut(&text, PART).trim_end(), n.id);
            let text = if text.len() < self.left && (whole || text.len() <= PART + 40) { text } else { part() };
            if text.len() >= self.left {
                self.left_out.push((format!("{} of {what}", nodes.len() - i), some(&missing(i))));
                return;
            }
            self.takes(n, text);
        }
    }
}

/// Whether the session may see a text from these folders, and whether it wrote a text itself. The same folders are asked for once.
pub(crate) struct Sight<'a> {
    may: &'a dyn Fn(&[PathBuf]) -> Result<(), String>,
    wrote: &'a dyn Fn(&str) -> bool,
    known: HashMap<Vec<PathBuf>, bool>,
    /// Nothing stands in short.
    whole: bool,
}

impl<'a> Sight<'a> {
    pub fn new(may: &'a dyn Fn(&[PathBuf]) -> Result<(), String>, wrote: &'a dyn Fn(&str) -> bool) -> Sight<'a> {
        Sight { may, wrote, known: HashMap::new(), whole: false }
    }

    /// For the user, who may see all and gets all of it.
    pub fn of_user() -> Sight<'static> {
        Sight { may: &|_| Ok(()), wrote: &|_| true, known: HashMap::new(), whole: true }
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

    /// The same for texts that belong together. What the session wrote itself, it may have again.
    fn sees_texts(&mut self, folders: &[PathBuf], texts: &[&str]) -> bool {
        self.sees(folders) || texts.iter().all(|t| t.trim().is_empty() || (self.wrote)(t))
    }

    fn sees_node(&mut self, n: &Node) -> bool {
        self.sees_texts(&n.folders, &[&n.text, &n.why])
    }

    /// What a goal or a criterion says is by the user, for all who work on it. Only the reason for its state can be from elsewhere, so that is
    /// left out if the session may not see it.
    fn of_aim(&mut self, n: &mut Node) {
        if n.kind.is_aim() && !self.sees_node(n) {
            (n.why, n.from_others, n.folders) = ("[in a text from folders that you may not see]".into(), false, vec![]);
        }
    }
}

/// The task in short, in at most this many bytes. The words say where the text is from, which holds for whoever hands it on.
///
/// A worker, who is at `own`, only hears how many other items there are: what they say is for whoever does them.
pub(crate) fn overview(view: &View, most: usize, own: Option<NodeId>, sight: &mut Sight) -> Result<Words, Error> {
    let (info, limits) = (view.info()?, view.in_force()?);
    // A worker hears of no leads.
    let mut graph = if own.is_some() { view.own_graph()? } else { view.graph_for(&mut |folders| sight.sees(folders))? };
    graph.nodes.iter_mut().for_each(|n| sight.of_aim(n));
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
    let is_others = |n: &&Node| n.kind == Kind::Item && own.is_some_and(|own| own != n.id);
    let others = graph.nodes.iter().filter(is_others).count();
    let (seen, hidden): (Vec<&Node>, Vec<&Node>) = graph.nodes.iter().filter(|n| !is_others(n)).partition(|n| sight.sees_node(n));
    // Only a digest that the session gets can stand for others.
    let digests: HashSet<NodeId> = seen.iter().filter(|n| n.kind == Kind::Digest && !sight.whole).map(|n| n.id).collect();
    let short = short_for(&graph, &view.digested()?, &digests);
    let shortened: HashSet<NodeId> = short.values().flatten().copied().collect();
    let all_seen = seen.iter().map(|n| n.id).collect::<HashSet<_>>();
    let seen: Vec<&Node> = seen.into_iter().filter(|n| !shortened.contains(&n.id)).collect();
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
        let mut out = if to.is_empty() { to } else { format!(" for {to}") };
        let after = graph.links.iter().filter(|l| l.from == n.id && l.what == What::After).map(|l| l.to);
        let after = some(&after.collect::<Vec<_>>());
        if !after.is_empty() {
            out += &format!(" after {after}");
        }
        if let Some(waits) = graph.waits(n.id).filter(|_| n.state == State::Open) {
            out += &format!(", {waits}");
        }
        out
    };
    let why = |n: &Node| if n.why.trim().is_empty() { String::new() } else { format!("\n    Why: {}", within(&n.why)) };
    let plain = |n: &Node| format!("#{} {}{}: {}{}", n.id, n.state, part_of(n), within(&n.text), why(n));

    let goals = of(Kind::Goal, &[State::Open]);
    p.section("Open goals, which close by their proof and the judgement of the planner or another agent", &goals, true, |n| {
        let how = n.proof.as_ref().map_or(String::new(), |pr| format!("\n    Proof: {}", proof(pr)));
        let part = |c: &&Node| {
            let how = c.proof.as_ref().map_or(String::new(), |pr| format!(" (proof: {})", proof(pr)));
            format!("\n    Criterion #{} {}: {}{how}{}", c.id, c.state, within(&c.text), why(c))
        };
        let parts: String = graph.criteria(n.id).iter().map(part).collect();
        format!("#{}: {}{how}{}{parts}", n.id, within(&n.text), why(n))
    });
    // They stand with their goals.
    for c in goals.iter().flat_map(|g| graph.criteria(g.id)) {
        p.out.from_others |= c.from_others;
        c.folders.iter().for_each(|f| if !p.out.folders.contains(f) { p.out.folders.push(f.clone()) });
    }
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
            p.left_out.push((format!("{cut} limits (part limits)"), String::new()));
        }
        if others > 0 {
            p.left_out.push((format!("{others} limits from folders that you may not see"), String::new()));
        }
    }
    p.section("Items to do or under way", &of(Kind::Item, &[State::Open, State::Claimed, State::Reported]), true, plain);
    p.section("Items that stopped and need a decision", &of(Kind::Item, &[State::Blocked, State::OutOfSteps, State::Stopped]), true, plain);
    // Right behind the items, since this is work that is still open. What is shortened counts here too: a lead stays one, however old it is.
    // Names come from where they were found, so they are the words of others.
    let is_seen = |t: &&Thing| t.by.iter().any(|(id, _)| all_seen.contains(id));
    let place = |t: &Thing| {
        // One that the session may not hear of is not named by another either.
        let is_told = |(_, what, name): &&(Tie, String, String)| graph.things.iter().any(|o| (&o.what, &o.name) == (what, name) && is_seen(&o));
        let from = t.ties.iter().filter(is_told).map(|(tie, _, name)| format!("{} {name}", if *tie == Tie::PartOf { "of" } else { tie.words() }));
        let from = from.take(3).collect::<Vec<_>>().join(", ");
        within(&format!("{} {}{}", t.what, t.name, if from.is_empty() { from } else { format!(" ({from})") }))
    };
    let covered: Vec<_> = graph.coverage().iter().map(|c| within(&c.to_string())).collect();
    if own.is_none() && !covered.is_empty() {
        p.line(&format!("\nHow far the map was gone through: {}.", covered.join("; ")));
    }
    let outside = graph.things.iter().filter(|t| t.outside).collect();
    for (title, all) in [("Leads that nobody looked at and no item is about", graph.leads()), ("Found outside of what the user allowed. It waits for them", outside)] {
        let all: Vec<&Thing> = all.into_iter().filter(is_seen).collect();
        if own.is_some() || all.is_empty() {
            continue;
        }
        p.out.from_others = true;
        let has_room = p.line(&format!("\n{title}:"));
        let shown = all.iter().take(if sight.whole { usize::MAX } else { LEADS }).take_while(|t| has_room && p.line(&format!("- {}", place(t)))).count();
        if shown < all.len() {
            p.left_out.push((format!("{} more of what was found and {}", all.len() - shown, if all[0].outside { "waits for the user" } else { "nobody looked at" }), String::new()));
        }
    }
    if own.is_none() && !info.state.has_ended() {
        elsewhere(view, &graph, &mut p, sight)?;
    }
    if !info.todo.text.trim().is_empty() {
        if !sight.sees_texts(&info.todo.folders, &[&info.todo.text]) {
            p.left_out.push(("the to-do list, from a folder that you may not see".into(), String::new()));
        } else {
            let todo = within(&info.todo.text);
            let room = p.left.saturating_sub(120);
            let whole = todo.len() <= room;
            let text = if whole { todo } else { format!("{}... [cut, GoalLook with the part todo shows all]", cut(&todo, room)) };
            if p.line(&format!("\nTo-do list of the planner:\n    {text}")) {
                p.out.from_others |= info.todo.from_others;
                info.todo.folders.iter().for_each(|f| if !p.out.folders.contains(f) { p.out.folders.push(f.clone()) });
            } else {
                p.left_out.push(("the to-do list (part todo)".into(), String::new()));
            }
        }
    }
    p.section("Hints", &of(Kind::Hint, &[State::Open]), false, plain);
    let digest = |n: &Node| match short.contains_key(&n.id) {
        true => says(&graph, &short, n),
        false => {
            let with: Vec<_> = graph.brought.iter().filter(|(id, _)| *id == n.id).map(|(_, b)| format!("{} {}", b.what, b.id)).collect();
            if with.is_empty() { plain(n) } else { format!("{} [with {}]", plain(n), within(&with.join(", "))) }
        }
    };
    // One whose nodes all stand for themselves again says nothing more.
    let is_empty = |n: &Node| graph.links.iter().any(|l| l.from == n.id && l.what == What::Digests) && !short.contains_key(&n.id);
    let stands_with_goal = |n: &Node| n.kind == Kind::Criterion && goals.iter().any(|g| graph.criteria(g.id).iter().any(|c| c.id == n.id));
    let mut later = |title: &str, all: Vec<&Node>| {
        let all = newest(all);
        p.section(title, &all.iter().filter(|n| !is_empty(n)).collect::<Vec<_>>(), false, digest);
    };
    later("Facts, the newest first", of(Kind::Fact, &[State::Reported, State::Counts]));
    later("Digests, the newest first", of(Kind::Digest, &[State::Kept]));
    later("Closed goals and items, the newest first", seen.iter().copied().filter(|n| matches!(n.state, State::Proven | State::Done) && !stands_with_goal(n)).collect());
    later("Withdrawn, turned down, used or dropped", seen.iter().copied().filter(|n| {
        matches!(n.state, State::Withdrawn | State::TurnedDown | State::Dropped | State::Used)
    }).collect());
    if others > 0 {
        let there = p.line(&format!("\nThere are {others} other items, which are for others."));
        if !there {
            p.left_out.push((format!("{others} other items, which are for others"), String::new()));
        }
    }
    let things = graph.things.iter().filter(|t| t.by.iter().any(|(id, _)| all_seen.contains(id))).count();
    if things > 0 {
        p.line(&format!("\nThe map has {things} files and other things that these are about. GoalLook of a node names them."));
    }

    // There is always room for this without the numbers of the nodes: then it is short, however many there are.
    let end = |ids: bool| {
        let with = |what: &str, which: &str| if ids && !which.is_empty() { format!("{what}: {which}") } else { what.to_string() };
        let mut end = String::new();
        if !hidden.is_empty() {
            let which = some(&hidden.iter().map(|n| n.id).collect::<Vec<_>>());
            end = with(&format!("\n{} nodes are left out, since they rest on folders that you may not see", hidden.len()), &which) + ".";
        }
        if !p.left_out.is_empty() {
            let all: Vec<_> = p.left_out.iter().map(|(what, which)| with(what, which)).collect();
            end += &format!("\nNot shown: {}. GoalLook shows each by its number.", all.join("; "));
        }
        end
    };
    let end = Some(end(true)).filter(|e| e.len() <= END).unwrap_or_else(|| end(false));
    p.out.text += &end;
    p.out.text.truncate(p.out.text.trim_end().len());
    Ok(p.out)
}

/// What other goals of the project found: how far they went through it, and what is still open there.
fn elsewhere(view: &View, graph: &Graph, p: &mut Page, sight: &mut Sight) -> Result<(), Error> {
    let mut all = view.elsewhere(graph)?;
    // Only by those that the session may hear of.
    all.iter_mut().for_each(|e| e.by.retain(|b| sight.sees(&b.folders)));
    all.retain(|e| !e.by.is_empty());
    let may: Vec<_> = all.iter().filter(|e| !e.outside).collect();
    if may.is_empty() {
        return Ok(());
    }
    let mut kinds: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for e in &may {
        let k = kinds.entry(&e.what).or_default();
        (k.0, k.1) = (k.0 + usize::from(e.is_looked), k.1 + 1);
    }
    let kinds: Vec<_> = kinds.iter().map(|(what, (looked, all))| within(&format!("{what}: {looked} of {all} looked at"))).collect();
    p.out.from_others = true;
    p.line(&format!("\nOther goals of this project found more than that: {}.", kinds.join("; ")));
    let open: Vec<_> = may.into_iter().filter(|e| e.is_open()).collect();
    if open.is_empty() || !p.line("\nStill open there. Add an item about one only if it serves this goal:") {
        return Ok(());
    }
    let mut shown = 0;
    for e in open.iter().take(if sight.whole { usize::MAX } else { ELSEWHERE }) {
        let aside = e.aside().iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
        let aside = if aside.is_empty() { aside } else { format!(", set aside by goal {aside}") };
        if !p.line(&within(&format!("- {} {} (goal {}{aside})", e.what, e.name, e.by[0].task))) {
            break;
        }
        shown += 1;
        e.by[0].folders.iter().for_each(|f| if !p.out.folders.contains(f) { p.out.folders.push(f.clone()) });
    }
    if shown < open.len() {
        p.left_out.push((format!("{} more that other goals left open", open.len() - shown), String::new()));
    }
    Ok(())
}

/// All of the to-do list. `Err` says for the model why it can't have it.
pub(crate) fn todo(view: &View, sight: &mut Sight) -> Result<Result<Words, String>, Error> {
    let todo = view.info()?.todo;
    if todo.text.trim().is_empty() {
        return Ok(Err("There is no to-do list.".into()));
    }
    if !sight.sees_texts(&todo.folders, &[&todo.text]) {
        return Ok(Err("The to-do list rests on folders that you may not see. Only the user can change that.".into()));
    }
    let text = format!("To-do list of the planner in task {}:\n    {}", view.id(), within(&todo.text));
    Ok(Ok(Words { text, ..todo }))
}

/// All that nobody may change, with the words of the user.
pub(crate) fn limits(view: &View, sight: &mut Sight) -> Result<Words, Error> {
    let (seen, hidden): (Vec<Limit>, Vec<Limit>) = view.in_force()?.into_iter().partition(|l| sight.sees(&l.folders));
    let mut out = Words { text: format!("Nobody may change these in task {}, since the user said so:", view.id()), ..Words::default() };
    for l in &seen {
        out.text += &format!("\n{}\n    {}", within(&l.path), within(&l.words));
        out.from_others |= l.from_others;
        l.folders.iter().for_each(|f| if !out.folders.contains(f) { out.folders.push(f.clone()) });
    }
    if seen.is_empty() {
        out.text += " none";
    }
    if !hidden.is_empty() {
        out.text += &format!("\n{} more are from folders that you may not see.", hidden.len());
    }
    Ok(out)
}

/// All of a node. `Err` says for the model why it can't have it.
pub(crate) fn one(view: &View, id: NodeId, sight: &mut Sight) -> Result<Result<Words, String>, Error> {
    let mut graph = view.own_graph()?;
    graph.nodes.iter_mut().filter(|n| n.id == id).for_each(|n| sight.of_aim(n));
    let Some(n) = graph.nodes.iter().find(|n| n.id == id) else {
        return Ok(Err(format!("There is nothing with the number {id} in task {}. Without a number, GoalLook shows what there is.", view.id())));
    };
    // Its own text may rest on calls of others, and where those looked is not its own.
    let whole = sight.sees(&n.folders);
    if !whole && !sight.sees_node(n) {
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
    if n.kind == Kind::Digest {
        let same = view.digested()?;
        let to = graph.links.iter().filter(|l| l.from == id && l.what == What::Digests).map(|l| l.to);
        let changed: Vec<NodeId> = to.filter(|to| !same.contains(&(id, *to))).collect();
        if !changed.is_empty() {
            text += &format!("\nChanged since, so what stands here about them is old: {}", list(&changed));
        }
    }
    let calls = view.evidence(id)?;
    if !calls.is_empty() {
        text += &format!("\nRests on the calls {}", calls.iter().map(i64::to_string).collect::<Vec<_>>().join(", "));
    }
    // What is told of it can be in the words of others.
    for (_, b) in graph.brought.iter().filter(|(node, _)| whole && *node == id) {
        text += &format!("\nRests on the {}", within(&view.stands(b)));
    }
    let about = graph.things.iter().filter(|_| whole).filter_map(|t| Some((t, &t.by.iter().find(|(node, _)| *node == id)?.1)));
    let (first, rest): (Vec<_>, Vec<_>) = about.enumerate().partition(|(i, _)| *i < ABOUT);
    for (_, (t, sum)) in first {
        text += &format!("\nAbout the {} {}{}", t.what, t.name, if sum.is_some() { ", looked at" } else { "" });
    }
    if !rest.is_empty() {
        text += &format!("\nAnd about {} more", rest.len());
    }
    if whole && !n.folders.is_empty() {
        text += &format!("\nWritten after reading in: {}", n.folders.iter().map(|f| display(f)).collect::<Vec<_>>().join(", "));
    }
    Ok(Ok(Words { text, from_others: n.from_others, folders: n.folders.clone() }))
}
