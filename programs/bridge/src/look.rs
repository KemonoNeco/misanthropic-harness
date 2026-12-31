//! What the tools do. The reading ones make a text of what the database has, as far as the client may see it, and the other two change one
//! thing each.

use crate::home::{Base, Home};
use crate::sight::{of_call, of_file, of_limit, of_node, of_text, of_user, Sight};
use crate::text::{name, part, quote, short, HEAD};
use crate::tools::{Ask, Sort};
use misan_database::{random, Error};
use misan_harness::local::Reach;
use misan_harness::settings::display;
use misan_plugin_goals::*;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// The most bytes of a hint or a reason. A longer one is refused as a whole, so nothing of it is lost unseen.
const TEXT: usize = 10_000;
/// How long files are looked at for a count. A call has 40 seconds.
const COUNTS: Duration = Duration::from_secs(12);
/// The most bytes to look for.
const WORDS: usize = 1_000;
/// Bytes of a text that stands among others.
const ONE: usize = 1_500;

/// What a call gets. `why` is only for the record: more of the reason if it got nothing.
pub struct Done {
    pub text: String,
    pub error: bool,
    pub why: String,
}

/// Why a call got nothing. The first text goes to the client, so it holds nothing that was read. The second one is for the record.
pub struct No(pub String, pub String);

impl From<Error> for No {
    fn from(e: Error) -> No {
        let text = match &e {
            Error::Away(_) => "The database can't be reached just now, so nothing was read. Try it again later.",
            Error::Busy(_) => "The database is busy, so nothing was read. Try it again later.",
            _ => "The database gave an error, so nothing was read. The user finds it in the record of the harness.",
        };
        No(text.into(), e.to_string())
    }
}

fn done(text: String) -> Done {
    Done { text, error: false, why: String::new() }
}

fn no<T>(why: impl Into<String>) -> Result<T, No> {
    let why = why.into();
    Err(No(why.clone(), why))
}

/// The same whether it isn't there or isn't cleared, since that is nobody's business either.
fn nothing<T>(home: &Home, what: &str) -> Result<T, No> {
    no(format!("There is no such {what}, or it is held back because the user hasn't cleared it for {}.", home.whom.service()))
}

fn for_local(home: &Home) -> String {
    let lifts = home.lifts();
    format!("A goal is held back, since a session for it ran under \"local models only\". No clearing of a folder changes that. Only the user can lift it, {lifts}")
}

/// A task that the client may hear of, with all that is read at once.
struct Seen {
    view: View,
    info: TaskInfo,
    graph: Graph,
    project: PathBuf,
}

struct Page<'a> {
    home: &'a Home,
    sight: Sight<'a>,
    body: String,
}

fn time(t: SystemTime) -> String {
    jiff::Timestamp::try_from(t).map_or("unknown".into(), |t| t.strftime("%Y-%m-%d %H:%M UTC").to_string())
}

fn is_void(n: &Node) -> bool {
    matches!(n.state, State::Dropped | State::Withdrawn | State::TurnedDown)
}

impl Page<'_> {
    fn line(&mut self, line: &str) {
        self.body += line;
        self.body.push('\n');
    }

    /// A text of others in lines of its own. `rest` says how to get all of it.
    fn quote(&mut self, text: &str, most: usize, rest: &str) {
        // Before it is cut, since a part of a key is not recognised.
        let clean = self.home.clean(text);
        self.body += &quote(&self.home.settings, &short(clean.trim(), most, rest));
    }

    fn sees_node(&self, s: &Seen, n: &Node) -> bool {
        self.sight.sees(&of_node(&s.project, n))
    }

    /// For something that a node is about which the client may see: the name of a page or a service comes from where the node does.
    fn sees_thing(&self, s: &Seen, t: &Thing) -> bool {
        t.what != "file" || self.sight.sees(&of_file(&s.project, &t.name))
    }

    /// Who wrote it, so that nobody takes it for the word of the user.
    fn by(n: &Node) -> &'static str {
        match (n.kind, n.from_others) {
            (k, _) if k.is_aim() => "set by the user",
            (Kind::Digest, _) => "in the place of older entries",
            (_, true) => "written by an agent or another program that had read texts by others",
            _ => "written by an agent",
        }
    }

    /// One node, with its number and state.
    fn node(&mut self, s: &Seen, n: &Node, most: usize) {
        let rest = format!("read_goal with goal {} and number {} gives all of it.", s.info.id, n.id);
        let line = format!("  #{} {}, {}, {}, last changed {}:", n.id, n.kind, n.state, Page::by(n), time(n.changed));
        self.line(&line);
        self.quote(&n.text, most, &rest);
        if !n.why.trim().is_empty() {
            self.line(&format!("    Why it is {}:", n.state));
            self.quote(&n.why, most, &rest);
        }
    }

    fn head(&mut self, s: &Seen) {
        let i = &s.info;
        self.line(&format!("Goal {}, {}, set {}:", i.id, i.state, time(i.made)));
        if self.sight.sees(&of_user(&s.project, &i.title)) {
            self.quote(&i.title, ONE, &format!("read_goal with goal {} gives more.", i.id));
        }
    }

    /// With what all agents of the goal took together.
    fn budget(&mut self, i: &TaskInfo) {
        self.line(&format!("  Budget: {}. Used of it: {}.", i.budget, i.used));
        if i.state == TaskState::OutOfBudget {
            self.line("  It ran out, and only the user can allow more.");
        }
    }

    fn call(&mut self, s: &Seen, c: &Call, most: usize) {
        let how = match (c.ran, c.error) {
            (false, _) => "refused, so it did not run",
            (_, true) => "ended with an error",
            _ => "ran without an error",
        };
        let whose = if c.by_harness { "by the harness itself, as a proof" } else { "by an agent" };
        let rest = format!("read_goal with goal {} and call {} gives all that is kept.", s.info.id, c.id);
        self.line(&format!("  Call {} of {}, {whose}, {}, {how}:", c.id, name(&self.home.settings, &c.tool), time(c.at)));
        self.quote(&c.input, most, &rest);
        self.line("    It gave:");
        self.quote(&c.output, most, &rest);
    }
}

/// Other goals that looked at something, with their real folder. Nothing for those that the client may not hear of.
type Others = HashMap<TaskId, Option<(View, PathBuf)>>;

pub struct Answers<'a> {
    home: &'a Home,
    base: &'a Base,
    reach: Option<Reach>,
}

impl<'a> Answers<'a> {
    pub fn new(home: &'a Home, base: &'a Base, reach: Option<Reach>) -> Answers<'a> {
        Answers { home, base, reach }
    }

    pub fn answer(&self, ask: &Ask) -> Result<Done, No> {
        let Some(goals) = self.base.goals()? else { return no("No goal was ever set in this harness.") };
        match ask {
            Ask::Hint { goal, text } => self.add_hint(&goals, *goal, text),
            Ask::Withdraw { goal, item, why } => self.withdraw(&goals, *goal, *item, why),
            _ => self.read(&goals, ask),
        }
    }

    fn page(&self) -> Page<'a> {
        Page { home: self.home, sight: Sight::new(self.home, self.base), body: String::new() }
    }

    fn load(&self, view: View, page: &Page) -> Result<Option<Seen>, No> {
        let (graph, info) = (view.graph()?, view.info()?);
        let project = page.sight.sees_task(&view, &info, self.reach.as_ref())?;
        Ok(project.map(|project| Seen { view, info, graph, project }))
    }

    fn one(&self, goals: &Goals, id: i64, page: &Page) -> Result<Seen, No> {
        let Some(view) = goals.earlier(TaskId(id))? else { return nothing(self.home, "goal") };
        match self.load(view, page)? {
            Some(seen) => Ok(seen),
            None if page.sight.held_for_local() => no(for_local(self.home)),
            None => nothing(self.home, "goal"),
        }
    }

    /// All tasks that the client may hear of, the newest first.
    fn all(&self, goals: &Goals, page: &Page) -> Result<Vec<Seen>, No> {
        let mut all = vec![];
        for t in goals.tasks()?.iter().rev() {
            // One that was deleted meanwhile is gone.
            if let Some(view) = goals.earlier(t.id)? {
                all.extend(self.load(view, page)?);
            }
        }
        Ok(all)
    }

    fn read(&self, goals: &Goals, ask: &Ask) -> Result<Done, No> {
        let mut page = self.page();
        let found = match ask {
            Ask::List { .. } => self.list(goals, &mut page),
            Ask::Read { goal, number: Some(n), .. } => self.node(goals, *goal, *n, &mut page),
            Ask::Read { goal, call: Some(c), .. } => self.call(goals, *goal, *c, &mut page),
            Ask::Read { goal, .. } => self.goal(goals, *goal, &mut page),
            Ask::Search { words, goal, kind, state, .. } => self.search(goals, words, *goal, (*kind, state.as_deref()), &mut page),
            Ask::Coverage { goal } => self.coverage(goals, *goal, &mut page),
            Ask::Leads { goal, .. } => self.leads(goals, *goal, &mut page),
            Ask::Changes { goal, after, .. } => self.changes(goals, *goal, *after, &mut page),
            Ask::Items { goal, .. } => self.items(goals, *goal, &mut page),
            Ask::Hint { .. } | Ask::Withdraw { .. } => no("This changes something."),
        };
        let from = ask.from();
        // First, since something can seem to be missing only because this could not be looked up.
        self.is_still_open(&page)?;
        found?;
        let (now, more) = part(&page.body, from).or_else(no)?;
        let mut text = format!("{HEAD}\n\n{now}");
        if !more.is_empty() {
            text += &format!("\n{more}\n");
        }
        if page.sight.held() {
            let service = self.home.whom.service();
            text += &format!(
                "\nSomething is held back, since the user hasn't cleared all folders that it came from for {service}, or nobody can tell where it \
                 came from. Only the user can clear a folder, with: {}\n",
                self.home.clears()
            );
        }
        if page.sight.held_for_local() {
            text += &format!("\n{}\n", for_local(self.home));
        }
        Ok(done(text))
    }

    /// The user can have taken something back while the answer was made.
    fn is_still_open(&self, page: &Page) -> Result<(), No> {
        let holds = page.sight.still_holds().map_err(|e| No("What the user cleared can't be looked up, so nothing is shown.".into(), e))?;
        if !holds || self.home.reach() != Ok(self.reach.clone()) {
            return no("What the user allows changed just now, so nothing is shown. Ask again.");
        }
        Ok(())
    }

    fn list(&self, goals: &Goals, page: &mut Page) -> Result<(), No> {
        let all = self.all(goals, page)?;
        if all.is_empty() {
            page.line("There is no goal that can be shown.");
        }
        for s in all {
            page.head(&s);
            // Only what can be shown is counted.
            let seen: Vec<_> = s.graph.nodes.iter().filter(|n| page.sees_node(&s, n)).collect();
            let of = |kind, states: &[State]| seen.iter().filter(|n| n.kind == kind && (states.is_empty() || states.contains(&n.state))).count();
            let items = seen.iter().filter(|n| n.kind == Kind::Item && !is_void(n)).count();
            page.line(&format!(
                "  Reached: {} of {}. Criteria met: {} of {}. Work items done: {} of {items}. Facts: {}.",
                of(Kind::Goal, &[State::Proven]),
                of(Kind::Goal, &[State::Open, State::Proven]),
                of(Kind::Criterion, &[State::Proven]),
                of(Kind::Criterion, &[State::Open, State::Proven]),
                of(Kind::Item, &[State::Done]),
                of(Kind::Fact, &[State::Reported, State::Counts])
            ));
            page.budget(&s.info);
            page.line("");
        }
        Ok(())
    }

    fn goal(&self, goals: &Goals, id: i64, page: &mut Page) -> Result<(), No> {
        let s = self.one(goals, id, page)?;
        let (i, evidence) = (&s.info, s.view.all_evidence()?);
        page.head(&s);
        page.line(&format!("Project: {}", name(&self.home.settings, &display(&s.project))));
        page.budget(i);
        for (what, when) in [("Begun", i.began), ("Ended", i.ended)] {
            when.iter().for_each(|t| page.line(&format!("{what}: {}", time(*t))));
        }
        page.line("\nWhat has to be reached. Only its own proof closes each:");
        let mut calls = vec![];
        for n in s.graph.nodes.iter().filter(|n| n.kind == Kind::Goal) {
            self.aim(&s, n, page, &mut calls)?;
            // Also if the goal itself is held back, since each is a text of its own.
            let is_of = |c: &Node| s.graph.links.iter().any(|l| l.from == c.id && l.what == What::PartOf && l.to == n.id);
            for c in s.graph.nodes.iter().filter(|c| c.kind == Kind::Criterion && is_of(c)) {
                self.aim(&s, c, page, &mut calls)?;
            }
        }
        if i.state == TaskState::NeedsUser {
            self.needs(&s, page);
        }
        let limits: Vec<_> = s.view.limits()?.into_iter().filter(|l| l.state == LimitState::On).collect();
        let limits: Vec<_> = limits.iter().filter(|l| page.sight.sees(&of_limit(&s.project, l))).collect();
        let frozen: Vec<_> = i.frozen.iter().map(|f| display(f)).filter(|f| page.sight.sees(&of_file(&s.project, f))).collect();
        if !limits.is_empty() || !frozen.is_empty() {
            page.line("\nNobody may change these while it is worked on:");
            for path in limits.iter().map(|l| &l.path).chain(&frozen) {
                page.line(&format!("  {}", name(&self.home.settings, path)));
            }
        }
        let todo = &i.todo;
        if !todo.text.trim().is_empty() && page.sight.sees(&of_words(&s, todo)) {
            page.line("\nTo-do list of the agent that plans:");
            page.quote(&todo.text, 4 * ONE, "No tool gives more of it.");
        }
        for (title, kind) in [("Work items", Kind::Item), ("Hints", Kind::Hint), ("Facts that agents recorded", Kind::Fact), ("Digests", Kind::Digest)] {
            let all: Vec<_> = s.graph.nodes.iter().filter(|n| n.kind == kind && page.sees_node(&s, n)).collect();
            if all.is_empty() {
                continue;
            }
            page.line(&format!("\n{title}:"));
            for n in all {
                page.node(&s, n, ONE);
                let on: Vec<i64> = evidence.iter().filter(|(of, _)| *of == n.id).map(|(_, c)| *c).collect();
                let on = self.calls(&s, &on, page)?;
                if !on.is_empty() {
                    page.line(&format!("    Rests on: {}", on.iter().map(|c| format!("call {}", c.id)).collect::<Vec<_>>().join(", ")));
                    calls.extend(on.iter().map(|c| c.id));
                }
            }
        }
        calls.sort_unstable();
        calls.dedup();
        let calls = self.calls(&s, &calls, page)?;
        if !calls.is_empty() {
            page.line("\nEvidence, as the harness saw it:");
            calls.iter().for_each(|c| page.call(&s, c, ONE / 2));
        }
        // The texts first, and then where they can come from, which only ever grows.
        let said = s.view.report()?.said;
        let from = s.view.origin()?.folders;
        for (what, text) in [(format!("Why it is {}", i.state), &i.why), ("What the agent said last, which nobody checked".into(), &said)] {
            if !text.trim().is_empty() && page.sight.sees(&of_text(&s.project, &from, text)) {
                page.line(&format!("\n{what}:"));
                page.quote(text, 4 * ONE, "The user sees all of it in the harness.");
            }
        }
        Ok(())
    }

    /// A goal or a criterion, with how it is proven, and who looked at it with what result.
    fn aim(&self, s: &Seen, n: &Node, page: &mut Page, calls: &mut Vec<i64>) -> Result<(), No> {
        if !page.sees_node(s, n) {
            return Ok(());
        }
        page.node(s, n, ONE);
        self.proof(s, n, page);
        let tries = s.view.tries(n.id)?;
        // The last word of each, since a goal needs the harness and another agent.
        let of = |by: Looks| tries.iter().rev().find(|t| t.by == by);
        for t in Looks::ALL.iter().filter_map(|by| of(*by)) {
            let call: Vec<i64> = t.call.into_iter().collect();
            let call: Vec<i64> = self.calls(s, &call, page)?.iter().map(|c| c.id).collect();
            calls.extend(&call);
            let line = match (t.by, t.passed) {
                (Looks::Harness, true) => "The harness looked, and it passed",
                (Looks::Harness, false) => "The harness looked, and it did not pass",
                (Looks::Judge, true) => "Another agent judged that it is reached",
                (Looks::Judge, false) => "Another agent judged that it is not reached yet",
                (Looks::User, true) => "The user said that it is reached",
                (Looks::User, false) => "The user said that it is not reached",
                (Looks::Fact, _) => "A fact that it rested on is gone, so what was found before that counts no longer",
            };
            let call = call.first().map_or(String::new(), |c| format!(", in call {c}"));
            page.line(&format!("    {line} ({}{call}).", time(t.at)));
            if t.said.trim().is_empty() {
                continue;
            }
            // The user says so themselves, so nothing has to be noted of where they read it.
            let is_users = t.by == Looks::User && !t.from_others && t.folders.is_empty();
            let from = if is_users { of_user(&s.project, &t.said) } else { of_text(&s.project, &t.folders, &t.said) };
            if page.sight.sees(&from) {
                page.quote(&t.said, ONE, "The user sees all of it in the harness.");
            }
        }
        Ok(())
    }

    /// What is asked of the user, as far as that can be told from what was set.
    fn needs(&self, s: &Seen, page: &mut Page) {
        page.line("\nIt needs the user, and goes on once they answered in the harness. Nobody can answer from here. What it asks is at the end.");
        let waits = |n: &&Node| n.kind.is_aim() && n.state == State::Open && n.proof == Some(Proof::Look);
        for n in s.graph.nodes.iter().filter(waits).filter(|n| page.sees_node(s, n)).map(|n| n.id).collect::<Vec<_>>() {
            page.line(&format!("  #{n} is open until the user has looked at it."));
        }
    }

    /// Those of these calls that the client may see.
    fn calls(&self, s: &Seen, ids: &[i64], page: &Page) -> Result<Vec<Call>, No> {
        let all = if ids.is_empty() { vec![] } else { s.view.calls_of(ids)? };
        Ok(all.into_iter().filter(|c| page.sight.sees(&of_call(&s.project, c))).collect())
    }

    fn proof(&self, s: &Seen, n: &Node, page: &mut Page) {
        let (what, text) = match &n.proof {
            Some(Proof::Check { tool, command, time }) => {
                (format!("    Proven when this runs with {} without an error, within {} s:", name(&self.home.settings, tool), time.as_secs()), command)
            }
            Some(Proof::Measure { pattern, percent }) => (format!("    Proven when {percent}% of the files are checked that fit:"), pattern),
            Some(Proof::Look) => return page.line("    Proven when the user looks at it and says so."),
            Some(Proof::Judged) => return page.line("    Proven when another agent judges it so, or the user says so."),
            None => return,
        };
        if page.sight.sees(&of_user(&s.project, text)) {
            page.line(&what);
            page.quote(text, ONE, &format!("read_goal with goal {} and number {} gives all of it.", s.info.id, n.id));
        }
    }

    fn node(&self, goals: &Goals, goal: i64, number: i64, page: &mut Page) -> Result<(), No> {
        let s = self.one(goals, goal, page)?;
        let found = s.graph.nodes.iter().find(|n| n.id == NodeId(number)).filter(|n| page.sees_node(&s, n));
        let Some(n) = found else { return nothing(self.home, "number in this goal") };
        page.line(&format!("Of goal {goal}:"));
        page.node(&s, n, usize::MAX);
        if let Some(Proof::Check { command: text, .. } | Proof::Measure { pattern: text, .. }) = &n.proof {
            if page.sight.sees(&of_user(&s.project, text)) {
                page.line("    Its proof is this command or pattern:");
                page.quote(text, usize::MAX, "");
            }
        }
        for l in s.graph.links.iter().filter(|l| l.from == n.id || l.to == n.id) {
            let other = if l.from == n.id { l.to } else { l.from };
            if s.graph.nodes.iter().any(|o| o.id == other && page.sees_node(&s, o)) {
                page.line(&format!("    #{} {} #{}", l.from, l.what, l.to));
            }
        }
        for t in &s.graph.things {
            let Some((_, sum)) = t.by.iter().find(|(by, _)| *by == n.id) else { continue };
            if page.sees_thing(&s, t) {
                let looked = if sum.is_some() { ", looked at" } else { "" };
                page.line(&format!("    About the {} {}{looked}", name(&self.home.settings, &t.what), name(&self.home.settings, &t.name)));
            }
        }
        let on: Vec<i64> = s.view.evidence(n.id)?;
        for c in self.calls(&s, &on, page)? {
            page.call(&s, &c, ONE);
        }
        Ok(())
    }

    fn call(&self, goals: &Goals, goal: i64, number: i64, page: &mut Page) -> Result<(), No> {
        let s = self.one(goals, goal, page)?;
        let found = self.calls(&s, &[number], page)?;
        let Some(c) = found.first() else { return nothing(self.home, "call in this goal") };
        page.line(&format!("Of goal {goal}:"));
        page.call(&s, c, usize::MAX);
        Ok(())
    }

    fn items(&self, goals: &Goals, goal: Option<i64>, page: &mut Page) -> Result<(), No> {
        let all = match goal {
            Some(id) => vec![self.one(goals, id, page)?],
            None => self.all(goals, page)?,
        };
        let mut is_empty = true;
        for s in all {
            let items: Vec<_> = s.graph.nodes.iter().filter(|n| n.kind == Kind::Item && page.sees_node(&s, n)).collect();
            if !items.is_empty() {
                is_empty = false;
                page.line(&format!("Work items of goal {}:", s.info.id));
                items.into_iter().for_each(|n| page.node(&s, n, ONE));
            }
        }
        if is_empty {
            page.line("There is no work item that can be shown.");
        }
        Ok(())
    }

    /// Goes through what the client may see, and through nothing else: else it could find out word by word what is held back. For the same
    /// reason, the note on what is held back is the same whatever the words are.
    fn search(&self, goals: &Goals, words: &str, goal: Option<i64>, (sort, state): (Option<Sort>, Option<&str>), page: &mut Page) -> Result<(), No> {
        if words.len() > WORDS {
            return no(format!("`words` has {} bytes, and the most is {WORDS}.", words.len()));
        }
        let words: Vec<String> = words.split_whitespace().map(String::from).collect();
        let kind = match sort {
            Some(Sort::Goal) => Some(Kind::Goal),
            Some(Sort::Criterion) => Some(Kind::Criterion),
            Some(Sort::Item) => Some(Kind::Item),
            Some(Sort::Hint) => Some(Kind::Hint),
            Some(Sort::Fact) => Some(Kind::Fact),
            // What was found, if nothing says what else.
            None => (words.is_empty() && state.is_none()).then_some(Kind::Fact),
        };
        let state = match state.map(|s| State::ALL.iter().find(|a| a.name() == s).copied().ok_or(s)).transpose() {
            Ok(state) => state,
            Err(_) => return no(format!("There is no such state. These are there: {}.", State::ALL.iter().map(|s| s.name()).collect::<Vec<_>>().join(", "))),
        };
        // As it is shown, so that no search tells what a key begins with.
        let small: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
        let fits = |n: &Node| {
            let text = without_marks(&self.home.clean(&format!("{}\n{}", n.text, n.why))).to_lowercase();
            small.iter().all(|w| text.contains(w.as_str()))
        };
        let what = Find { words, kind, state, calls: false };
        let all = match goal {
            Some(id) => vec![self.one(goals, id, page)?],
            None => self.all(goals, page)?,
        };
        let mut is_empty = true;
        for s in all {
            // All of them, whatever is looked for.
            for n in &s.graph.nodes {
                let _ = page.sees_node(&s, n);
            }
            let mut sees = |step: &Step, _: bool| matches!(step, Step::Node(n) if page.sight.may_show(&of_node(&s.project, n)) && fits(n));
            let found = s.view.find(&what, &mut sees, usize::MAX)?.steps;
            if !found.is_empty() {
                is_empty = false;
                page.line(&format!("In goal {}:", s.info.id));
            }
            for step in &found {
                if let Step::Node(n) = step {
                    page.node(&s, n, ONE);
                }
            }
        }
        if is_empty {
            page.line("Nothing that can be shown fits this.");
        }
        Ok(())
    }

    /// The map of a goal with only what the client may see of it, so that neither a name nor a count tells of the rest. What it says of that is
    /// counted by the harness itself ([`Graph::coverage`] and [`Graph::leads`]).
    fn map(&self, goals: &Goals, s: &Seen, page: &Page, others: &mut Others) -> Result<Graph, No> {
        let nodes: Vec<Node> = s.graph.nodes.iter().filter(|n| page.sees_node(s, n)).cloned().collect();
        let mut things = vec![];
        for t in &s.graph.things {
            let by: Vec<_> = t.by.iter().filter(|(id, _)| nodes.iter().any(|n| n.id == *id)).cloned().collect();
            if by.is_empty() || !page.sees_thing(s, t) {
                continue;
            }
            // A file is a lead since a fact or an item named it. If that one is held back, so is that it is a lead.
            let names = |(id, sum): &(NodeId, Option<String>)| sum.is_none() && nodes.iter().any(|n| n.id == *id && matches!(n.kind, Kind::Fact | Kind::Item));
            let is_lead = t.is_lead && (t.what != "file" || by.iter().any(names));
            let mut before = vec![];
            for (task, node) in t.before.iter().filter(|_| is_lead) {
                if self.sees_other(goals, *task, *node, page, others)? {
                    before.push((*task, *node));
                }
            }
            things.push(Thing { by, is_lead, before, ..t.clone() });
        }
        let known: Vec<_> = things.iter().map(|t| (t.what.clone(), t.name.clone())).collect();
        things.iter_mut().for_each(|t| t.ties.retain(|(_, what, name)| known.iter().any(|(w, n)| (w, n) == (what, name))));
        Ok(Graph { nodes, links: s.graph.links.clone(), things, brought: vec![] })
    }

    /// Whether the client may see this node of another goal. Each goal is looked up once.
    fn sees_other(&self, goals: &Goals, task: TaskId, node: NodeId, page: &Page, others: &mut Others) -> Result<bool, No> {
        if !others.contains_key(&task) {
            let found = match goals.earlier(task)? {
                Some(view) => {
                    let info = view.info()?;
                    page.sight.sees_task(&view, &info, self.reach.as_ref())?.map(|project| (view, project))
                }
                None => None,
            };
            others.insert(task, found);
        }
        let Some(Some((view, project))) = others.get(&task) else { return Ok(false) };
        Ok(view.node(node)?.is_some_and(|n| page.sight.sees(&of_node(project, &n))))
    }

    fn leads(&self, goals: &Goals, goal: Option<i64>, page: &mut Page) -> Result<(), No> {
        let all = match goal {
            Some(id) => vec![self.one(goals, id, page)?],
            None => self.all(goals, page)?,
        };
        let (mut is_empty, mut others) = (true, Others::new());
        for s in all {
            let map = self.map(goals, &s, page, &mut others)?;
            let outside = map.things.iter().filter(|t| t.outside).collect();
            for (title, some) in [("Leads that nobody looked at and no work item is about", map.leads()), ("Found outside of what the user allowed, so it waits for them", outside)] {
                if some.is_empty() {
                    continue;
                }
                is_empty = false;
                page.line(&format!("{title}, in goal {}:", s.info.id));
                for t in some {
                    let of = |text: &str| name(&self.home.settings, text);
                    let ties = t.ties.iter().map(|(tie, what, n)| format!("{} the {} {}", if *tie == Tie::PartOf { "part of" } else { "found by" }, of(what), of(n)));
                    let by = t.by.iter().map(|(id, _)| format!("named in #{id}"));
                    page.line(&format!("  The {} {}: {}", of(&t.what), of(&t.name), by.chain(ties).collect::<Vec<_>>().join(", ")));
                }
            }
        }
        if is_empty {
            page.line("There is no open lead that can be shown.");
        }
        Ok(())
    }

    /// How the goal stands comes last, since it can change between two parts of a long answer.
    fn changes(&self, goals: &Goals, goal: i64, after: i64, page: &mut Page) -> Result<(), No> {
        // Before the goal is read, so that nothing that comes meanwhile is passed over. That is told the next time.
        let events = match goals.earlier(TaskId(goal))? {
            Some(view) => view.events(after)?,
            None => vec![],
        };
        let s = self.one(goals, goal, page)?;
        page.line(&format!("Changes of goal {goal} after {after}:"));
        let last = events.iter().map(|e| e.id).max().unwrap_or(after);
        for e in &events {
            let node = e.node.map(|id| s.graph.nodes.iter().find(|n| n.id == id));
            let about = match node {
                // One that is not there any more, or that the client may not see.
                Some(None) => continue,
                Some(Some(n)) if !page.sees_node(&s, n) => continue,
                Some(Some(n)) => format!("#{} {}", n.id, n.kind),
                None => "the goal as a whole".into(),
            };
            let of = |text: &str| name(&self.home.settings, text);
            page.line(&format!("  {} {}, {about}: {}, by {}", e.id, time(e.at), of(&e.what), of(&e.who)));
            // Nobody notes where words about the whole goal come from. For the others, the node has the folders of each reason.
            let Some(Some(n)) = node else { continue };
            if e.what == "added" {
                page.quote(&n.text, ONE, &format!("read_goal with goal {goal} and number {} gives all of it.", n.id));
                continue;
            }
            // Without folders, only the user and the harness said something about a goal.
            let from = if n.kind.is_aim() && n.folders.is_empty() { of_user(&s.project, &e.words) } else { of_text(&s.project, &n.folders, &e.words) };
            if !e.words.trim().is_empty() && page.sight.sees(&from) {
                page.quote(&e.words, ONE, "The user sees all of it in the harness.");
            }
        }
        if events.is_empty() {
            page.line("  Nothing changed.");
        }
        page.line(&format!("\nGoal {goal} is {} now.", s.info.state));
        page.budget(&s.info);
        page.line(&format!("The same call with \"after\": {last} gives what came since."));
        Ok(())
    }

    /// How far the map was gone through, and the files that a goal is proven by. Both by the counts that the harness itself goes by.
    fn coverage(&self, goals: &Goals, goal: i64, page: &mut Page) -> Result<(), No> {
        let s = self.one(goals, goal, page)?;
        let map = self.map(goals, &s, page, &mut Others::new())?;
        let covered = map.coverage();
        if covered.is_empty() {
            page.line("Nothing that can be shown is in the map of this goal yet.");
        } else {
            page.line(&format!("How far the map of goal {goal} was gone through:"));
        }
        for c in covered {
            let open = c.all - c.looked - c.planned;
            let what = name(&self.home.settings, &c.what);
            page.line(&format!("  {what}: {} of {} looked at ({} of them by other goals), {} planned or set aside, {open} open.", c.looked, c.all, c.before, c.planned));
        }
        let is_measured = |n: &&Node| matches!(n.proof, Some(Proof::Measure { .. }));
        let all: Vec<_> = s.graph.nodes.iter().filter(is_measured).filter(|n| page.sees_node(&s, n)).collect();
        if all.is_empty() {
            page.line("Nothing that can be shown in this goal is proven by a share of files.");
        }
        for n in all {
            let Some(Proof::Measure { pattern, percent }) = &n.proof else { continue };
            if page.sight.sees(&of_user(&s.project, pattern)) {
                let c = s.view.counted_within(n.id, &self.home.settings, COUNTS)?;
                page.line(&format!("#{} of goal {goal}, {}: {} of {} files are checked, and {percent}% are needed.", n.id, n.state, c.checked, c.of));
                if c.first != (c.checked, c.of) {
                    page.line(&format!("  Of those that were there when it was set: {} of {}.", c.first.0, c.first.1));
                }
                if c.closed > 0 {
                    page.line(&format!("  {} more are not counted, since they are closed to agents.", c.closed));
                }
                if c.is_partial {
                    page.line("  Some could not be looked at, so this says little.");
                }
            }
        }
        Ok(())
    }

    /// Whether this task can still be changed by the client.
    fn to_change(&self, goals: &Goals, goal: i64) -> Result<(Seen, Task), No> {
        let page = self.page();
        let s = self.one(goals, goal, &page)?;
        if s.info.state.has_ended() {
            return no(format!("Goal {goal} has ended ({}), so nothing in it can change.", s.info.state));
        }
        self.is_still_open(&page)?;
        // By this name the user sees who it was.
        let who = format!("{} (bridge)", self.home.whom.program());
        let Some(task) = goals.task(TaskId(goal), &who)? else { return nothing(self.home, "goal") };
        Ok((s, task))
    }

    /// A text of the client as it is saved: by others, from the project and from what nobody knows of.
    fn words(&self, s: &Seen, what: &str, text: &str) -> Result<Words, No> {
        if text.trim().is_empty() || text.len() > TEXT {
            return no(format!("Nothing was saved: {what} needs 1 to {TEXT} bytes, and has {}.", text.trim().len()));
        }
        let own = self.home.make_own().map_err(|e| No("Nothing was saved, since the home of the harness can't be written.".into(), e))?;
        let text = format!("[From {}, through the bridge. Not the word of the user.] {}", self.home.whom.program(), self.home.clean(text).trim());
        Ok(Words { text, from_others: true, folders: vec![s.project.clone(), own] })
    }

    /// Looked up right before the change, and first of all, so that whoever may not change learns nothing.
    fn is_allowed(&self) -> Result<(), No> {
        if self.home.may_change() { Ok(()) } else { no(self.home.refused()) }
    }

    fn add_hint(&self, goals: &Goals, goal: i64, text: &str) -> Result<Done, No> {
        self.is_allowed()?;
        let (s, task) = self.to_change(goals, goal)?;
        let w = self.words(&s, "a hint", text)?;
        self.is_allowed()?;
        // With a mark of its own, so that a step that is done again adds it once.
        let new = NewNode { from_others: w.from_others, folders: w.folders, ..NewNode::new(&format!("bridge {}{}", random(), random()), Kind::Hint, &w.text) };
        let id = task.add(&new).map_err(unsaved)?;
        let text = format!("The hint is #{id} of goal {goal}. The agents there get it as a text by others, not as the word of the user.");
        Ok(done(text))
    }

    fn withdraw(&self, goals: &Goals, goal: i64, item: i64, why: &str) -> Result<Done, No> {
        self.is_allowed()?;
        let (s, task) = self.to_change(goals, goal)?;
        let page = self.page();
        let found = s.graph.nodes.iter().find(|n| n.id == NodeId(item)).filter(|n| page.sees_node(&s, n));
        let Some(n) = found else { return nothing(self.home, "number in this goal") };
        self.is_still_open(&page)?;
        if n.kind != Kind::Item {
            return no(format!("#{item} is a {}. Only a work item can be withdrawn from here.", n.kind));
        }
        if matches!(n.state, State::Done | State::Dropped) {
            return no(format!("Item #{item} is {} already, so it can't be withdrawn.", n.state));
        }
        let why = self.words(&s, "the reason", why)?;
        self.is_allowed()?;
        task.set(n.id, State::Dropped, why).map_err(unsaved)?;
        let text = format!("Item #{item} of goal {goal} is withdrawn. The user can open it again.");
        Ok(done(text))
    }
}

/// Without what stands in the place of a key. Else a word of that would be found just where the key has it too, since the database looks
/// through the text as it is.
fn without_marks(text: &str) -> String {
    let mut parts = text.split("[hidden: ");
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        out.push('\u{fffd}');
        out += part.split_once(']').map_or("", |(_, rest)| rest);
    }
    out
}

/// Like a node of an agent.
fn of_words(s: &Seen, w: &Words) -> crate::sight::Origin {
    crate::sight::of_agent(&s.project, &w.folders)
}

fn unsaved(e: Error) -> No {
    let text = match &e {
        Error::Away(_) => "The line to the database broke, so it is not known whether this was saved. Look before you do it again.",
        Error::Busy(_) => "The database is busy, and nothing was saved. Try it again later.",
        _ => "Nothing was saved. The user finds the reason in the record of the harness.",
    };
    No(text.into(), e.to_string())
}
