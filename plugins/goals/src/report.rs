//! Tells the user how a task stands and how it ended. All of it is read from the database, so it is the same after a restart,
//! in another program, and before the work begins.

use crate::frozen::in_one_line;
use crate::meter::{short, NO_MONEY};
use crate::{desk, overview};
use crate::proof::without_middle;
use crate::types::*;
use crate::{Error, View};
use std::collections::HashMap;
use std::fmt;

/// Bytes of a goal, and of what the agent said last.
const GOAL: usize = 1_000;
const SAID: usize = 6_000;
/// Bytes of what a look said, and of its end by which it is known again in another text.
const LOOK: usize = 1_500;
const SAME: usize = 200;
/// Items that are blocked, of which the last ones are named.
const STUCK: usize = 5;
/// Files that are named under each heading.
const FILES: usize = 100;
/// Facts whose evidence is shown, and bytes of what each call was given.
const FACTS: usize = 50;
/// The last looks at one goal.
const TRIES: usize = 5;
/// Work items that are listed.
const ITEMS: usize = 40;
const LINE: usize = 200;
/// Test runs that are named.
const RUNS: usize = 3;

/// How a task stands, for the user. No model gets it, since nothing says where its texts come from.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub task: TaskInfo,
    /// The goals of the task.
    pub goals: Vec<Node>,
    /// What has to be so for a goal, each with that goal. All that the user dropped is left out.
    pub criteria: Vec<(NodeId, Node)>,
    /// What the last looks at a goal or a criterion brought, such as the end of what its check said, or what another agent found missing: for
    /// each that is open, for each that is proven by a number, and for each that only another agent judged.
    pub looks: Vec<(NodeId, String)>,
    /// How many work items are done, and how many there are without those that were dropped.
    pub items: (usize, usize),
    /// Each of them with its state and the beginning of its text, the oldest first.
    pub work: Vec<(NodeId, State, String)>,
    /// The last tests that agents ran, if another agent's judgement closes a goal or a criterion. One line each.
    pub ran: Vec<String>,
    /// How far the map was gone through, and how many finds wait outside of what the user allowed.
    pub covered: Vec<Covered>,
    pub outside: usize,
    /// Why items are blocked, in the words of whoever was at them. That can be what a worker needs from the user.
    pub stuck: Vec<(NodeId, String)>,
    /// What the agent said last. It is its own word: only a goal that is proven is reached.
    pub said: String,
    /// The saved session that works on it, or did last. A program goes on with that one.
    pub session: Option<String>,
    /// Commands that the agent started and that still run in its session, as of the end of [`Mode::work`](crate::Mode::work).
    /// Nobody else knows of them, so a report that is read from the database names none.
    pub runs: Vec<String>,
    /// What facts rest on beside calls, a line for each with how it stands now.
    pub brought: Vec<String>,
    /// What nobody may change while the task is worked on, and what an agent only suggests for that. The user can drop each, or let one
    /// hold that is only suggested ([`Task::drop_limit`](crate::Task::drop_limit), [`Task::hold_limit`](crate::Task::hold_limit)).
    pub limits: Vec<Limit>,
    /// Proofs that agents suggested. Only a new goal can have one.
    pub suggested: Vec<String>,
    /// What changed there all the same, as far as it was compared, a line for each file.
    pub broken: Vec<String>,
    /// The files that look like tests, are not frozen and are different since the task was set, as of the end of the work.
    pub tests: Vec<String>,
}

impl View {
    /// What the last look at each goal said.
    fn last_looks(&self) -> Result<HashMap<i64, String>, Error> {
        // The newest by the harness, and one by another agent or the user that came after it.
        let sql = "SELECT node, said, who, passed FROM (
                       SELECT DISTINCT ON (p.node, r.who = 'harness') p.node, r.said, r.who, r.passed, r.id
                       FROM goal_results r JOIN goal_proofs p ON p.task = r.task AND p.id = r.proof
                       WHERE r.task = $1 AND r.said <> '' ORDER BY p.node, r.who = 'harness', r.id DESC) of ORDER BY node, id";
        let (rows, mut all) = (self.db().look(|w| w.rows(sql, &[&self.id().0]))?, HashMap::<i64, Vec<(bool, String)>>::new());
        for r in rows {
            let (said, is_test): (&str, bool) = (r.get(1), r.get::<_, &str>(2) == Looks::Harness.name());
            let of = all.entry(r.get(0)).or_default();
            if is_test {
                of.clear();
            }
            of.push((r.get(3), match r.get(2) {
                "judge" if r.get(3) => format!("Another agent judged that it is reached: {said}"),
                "planner" => format!("The planner judged that it is reached: {said}"),
                "judge" => format!("Another agent found it not complete: {said}"),
                _ => said.to_string(),
            }));
        }
        // That a check passed says nothing once more came after it.
        let of_one = |(node, mut all): (i64, Vec<(bool, String)>)| {
            if all.len() > 1 && all[0] == (true, "The check passed.".to_string()) {
                all.remove(0);
            }
            (node, all.into_iter().map(|(_, said)| said).collect::<Vec<_>>().join("\n"))
        };
        Ok(all.into_iter().map(of_one).collect())
    }

    fn ran(&self) -> Result<Vec<String>, Error> {
        let one = |run: crate::ran::TestRun| {
            let how = match run.ended {
                Some(true) => "ended without an error",
                Some(false) => "FAILED",
                None => "went on in the background, so nobody saw how it ended",
            };
            let after = run.after(|c| short(&desk::plain(&c.command), LINE));
            format!("call {} {how}: {}. {after}", run.call, short(&desk::plain(&run.command), LINE))
        };
        let runs = self.test_runs(RUNS)?;
        let left = runs.left_out();
        Ok(runs.some.into_iter().map(one).chain(left).collect())
    }

    /// What was withdrawn rests on nothing.
    fn brought(&self, graph: &Graph) -> Vec<String> {
        let counts = |id: &NodeId| graph.nodes.iter().any(|n| n.id == *id && matches!(n.state, State::Reported | State::Counts));
        graph.brought.iter().filter(|(id, _)| counts(id)).map(|(id, b)| in_one_line(&format!("fact {id}: {}", self.stands(b)))).collect()
    }

    /// How the task stands. A program shows it when the user sets a goal, since it names the budget and how each goal is
    /// proven, and when the work has ended.
    pub fn report(&self) -> Result<Report, Error> {
        let (task, graph) = (self.info()?, self.graph()?);
        let mut last = self.last_words()?;
        let of = |kind| graph.nodes.iter().filter(move |n: &&Node| n.kind == kind);
        let all = of(Kind::Item).filter(|n| n.state != State::Dropped).count();
        let is_told = |n: &&Node| n.state == State::Open || (n.state == State::Proven && matches!(n.proof, Some(Proof::Measure { .. } | Proof::Judged)));
        // How the task stands is of use without it too.
        let mut looks = self.last_looks().map_err(|e| format!("What it brought can't be read: {e}"));
        let mut look = |n: &Node| match &mut looks {
            Ok(all) => all.remove(&n.id.0),
            Err(why) => Some(why.clone()),
        };
        let looks = graph.nodes.iter().filter(|n| n.kind.is_aim() && n.state != State::Dropped).filter(is_told).filter_map(|n| Some((n.id, look(n)?))).collect();
        Ok(Report {
            criteria: of(Kind::Goal).flat_map(|g| graph.criteria(g.id).into_iter().map(|c| (g.id, c.clone()))).collect(),
            goals: of(Kind::Goal).cloned().collect(),
            looks,
            stuck: of(Kind::Item).filter(|n| n.state == State::Blocked && !n.why.trim().is_empty()).map(|n| (n.id, n.why.trim().into())).collect(),
            items: (of(Kind::Item).filter(|n| n.state == State::Done).count(), all),
            work: of(Kind::Item).filter(|n| n.state != State::Dropped).map(|n| {
                let waits = graph.waits(n.id).filter(|_| n.state == State::Open).map(|w| format!(" ({w})")).unwrap_or_default();
                (n.id, n.state, short(&in_one_line(n.text.trim()), LINE) + &waits)
            }).collect(),
            ran: if graph.nodes.iter().any(|n| n.kind.is_aim() && n.state != State::Dropped && matches!(n.proof, Some(Proof::Judged))) { self.ran()? } else { vec![] },
            covered: graph.coverage(),
            outside: graph.things.iter().filter(|t| t.outside).count(),
            said: last.remove("said").unwrap_or_default(),
            session: last.remove("session"),
            runs: vec![],
            brought: self.brought(&graph),
            limits: self.limits()?.into_iter().filter(|l| l.state != LimitState::Dropped).collect(),
            suggested: self.suggested_proofs()?.into_iter().map(|(_, t)| t).collect(),
            broken: self.broken_limits()?.iter().map(|l| in_one_line(l)).collect(),
            tests: last.remove("tests").unwrap_or_default().lines().map(String::from).collect(),
            task,
        })
    }
}

fn proof(p: &Proof) -> String {
    match p {
        Proof::Check { tool, command, time } => format!("{tool} runs without an error within {}: {command}", in_words(*time)),
        Proof::Measure { pattern, percent } => format!("{percent}% of the files that fit {pattern} are checked"),
        Proof::Look => "you look at it".into(),
        Proof::Judged => "the planner judges it by a fact, another agent judges it, or you look at it".into(),
    }
}

/// In lines, without signs that would do something in a terminal.
fn plain(text: &str, before: &str) -> String {
    text.trim_end().lines().map(|l| format!("\n{before}{}", crate::desk::plain(l))).collect()
}

/// What came of one look at a goal.
fn looked(t: &Try) -> String {
    let who = match t.by {
        Looks::Harness => "The harness tested it",
        Looks::Judge => "Another agent judged it",
        Looks::Planner => "The planner judged it",
        Looks::User => "You looked at it",
        Looks::Fact => "What it rested on was withdrawn",
    };
    let how = if t.passed { "and it was reached" } else { "and it was not reached" };
    let by = t.fact.map_or(String::new(), |f| format!(", by fact {f}"));
    format!("\n  {who}, {how}{by}.{}", plain(&without_middle(t.said.trim(), LOOK), "    "))
}

fn printed(c: &Call) -> String {
    let output = plain(&without_middle(c.output.trim(), LOOK), "      ");
    format!("\n    Call {} was: {}\n    It printed:{output}", c.id, short(&in_one_line(&c.input), GOAL))
}

/// All that was saved of a call, for the user.
pub(crate) fn whole(c: &Call) -> String {
    let who = if c.by_harness { "by the harness, for a proof" } else { "by an agent" };
    let how = if !c.ran { "It did not run." } else if c.error { "It failed." } else { "It ran without an error." };
    format!("Call {}, {}, {who}. {how}\nIt was given:{}\nIt brought:{}", c.id, in_one_line(&c.tool), plain(&c.input, "  "), plain(&c.output, "  "))
}

impl View {
    /// All that is kept of the work, for the user, who gets all of it. With a number, one part of it and what that rests on.
    pub(crate) fn for_user(&self, part: Option<NodeId>) -> Result<String, Error> {
        let mut sight = overview::Sight::of_user();
        let Some(id) = part else {
            // Each line after the first tells a text from the next one.
            let text = overview::overview(self, usize::MAX, None, &mut sight)?.text;
            return Ok(plain(&text, "").trim_start().into());
        };
        let words = match overview::one(self, id, &mut sight)? {
            Ok(words) => words,
            Err(why) => return Ok(why.split(" Without a number").next().unwrap_or_default().into()),
        };
        let mut out = plain(&words.text, "").trim_start().to_string();
        for t in self.tries(id)?.iter().rev().take(TRIES) {
            out += &looked(t);
            if let Some(c) = t.call.map(|c| self.call(c)).transpose()?.flatten() {
                out += &printed(&c);
            }
        }
        for c in self.calls_of(&self.evidence(id)?)? {
            out += &format!("\n{}", whole(&c));
        }
        Ok(out)
    }

    /// What each goal and each fact rests on, for the user, who can open each call. No model gets it.
    pub(crate) fn evidence_for_user(&self) -> Result<String, Error> {
        let (graph, mut out) = (self.own_graph()?, format!("What goal {} rests on:", self.id()));
        for n in graph.nodes.iter().filter(|n| n.kind.is_aim() && n.state != State::Dropped) {
            let state = if n.state == State::Proven { "reached" } else { "open" };
            out += &format!("\n- [{state}] {}", short(&in_one_line(n.text.trim()), GOAL));
            let tries = self.tries(n.id)?;
            // The last of each kind, since a judge can have looked after the harness.
            for by in Looks::ALL {
                let Some(t) = tries.iter().rev().find(|t| t.by == *by) else { continue };
                out += &looked(t);
                if let Some(c) = t.call.map(|id| self.call(id)).transpose()?.flatten() {
                    out += &printed(&c);
                }
            }
        }
        let facts: Vec<_> = graph.nodes.iter().rev().filter(|n| n.kind == Kind::Fact && matches!(n.state, State::Reported | State::Counts)).collect();
        if !facts.is_empty() {
            out += "\nFacts that agents recorded, the newest first:";
        }
        for n in facts.iter().take(FACTS) {
            out += &format!("\n- {}: {}", n.id, short(&in_one_line(n.text.trim()), GOAL));
            for c in self.calls_of(&self.evidence(n.id)?)? {
                out += &format!("\n    call {}, {}: {}", c.id, in_one_line(&c.tool), short(&in_one_line(&c.input), LINE));
            }
            for (_, b) in graph.brought.iter().filter(|(id, _)| *id == n.id) {
                out += &format!("\n    {}", in_one_line(&self.stands(b)));
            }
        }
        if facts.len() > FACTS {
            out += &format!("\n- and {} more", facts.len() - FACTS);
        }
        Ok(out)
    }
}

/// These files under a heading, or nothing if there are none.
fn listed(f: &mut fmt::Formatter, heading: &str, all: &[String]) -> fmt::Result {
    if all.is_empty() {
        return Ok(());
    }
    writeln!(f, "{heading}")?;
    all.iter().take(FILES).try_for_each(|l| writeln!(f, "- {l}"))?;
    if all.len() > FILES { writeln!(f, "- and {} more", all.len() - FILES) } else { Ok(()) }
}

impl Report {
    /// A goal or a criterion, with how it is proven and how that stands.
    fn aim(&self, f: &mut fmt::Formatter, g: &Node, before: &str) -> fmt::Result {
        let mark = match g.state {
            State::Proven => "reached",
            State::Dropped => "dropped",
            _ => "open",
        };
        writeln!(f, "{before}- [{mark}] {}", short(g.text.trim(), GOAL))?;
        if let Some(p) = &g.proof {
            writeln!(f, "{before}  Proven when {}", proof(p))?;
        }
        if g.state == State::Proven && !g.why.trim().is_empty() {
            writeln!(f, "{before}  {}", g.why.trim())?;
        }
        if let Some((_, said)) = self.looks.iter().find(|(id, _)| *id == g.id) {
            let end = &said[said.ceil_char_boundary(said.len().saturating_sub(SAME))..];
            // Why the task ended can say it already.
            if !self.task.why.contains(end.trim()) {
                writeln!(f, "{before}  The last look at it: {}", without_middle(said.trim(), LOOK))?;
            }
        }
        Ok(())
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let t = &self.task;
        let how = match t.state {
            TaskState::Waiting => "waits for its turn",
            TaskState::Running => "is worked on",
            TaskState::Paused => "is paused, and goes on when you say so",
            TaskState::Done => "is done",
            TaskState::Blocked => "is blocked",
            TaskState::NeedsUser => "needs you",
            TaskState::OutOfBudget => "has used up its budget",
            TaskState::Stopped => "was stopped",
        };
        writeln!(f, "Goal {}, {}, {how}.", t.id, short(t.title.trim(), GOAL))?;
        if !t.why.trim().is_empty() {
            writeln!(f, "{}", t.why.trim())?;
        }
        for g in &self.goals {
            self.aim(f, g, "")?;
            self.criteria.iter().filter(|(of, _)| *of == g.id).try_for_each(|(_, c)| self.aim(f, c, "  "))?;
        }
        if self.items.1 > 0 {
            writeln!(f, "Work items: {} of {} done.", self.items.0, self.items.1)?;
            // What is not done yet says more, so of many that are done the first are left out.
            let skip = self.work.len().saturating_sub(ITEMS).min(self.items.0);
            let mut done = 0;
            let is_told = |(_, state, _): &&(NodeId, State, String)| {
                done += usize::from(*state == State::Done);
                *state != State::Done || done > skip
            };
            self.work.iter().filter(is_told).take(2 * ITEMS).try_for_each(|(id, state, text)| writeln!(f, "- #{id} [{state}] {text}"))?;
            if skip > 0 {
                writeln!(f, "- and {skip} more that are done")?;
            }
            let more = (self.work.len() - skip).saturating_sub(2 * ITEMS);
            if more > 0 {
                writeln!(f, "- and {more} more")?;
            }
        }
        listed(f, "The last tests that agents ran, as the harness saw them:", &self.ran)?;
        if !self.covered.is_empty() {
            writeln!(f, "What was found: {}.", self.covered.iter().map(Covered::to_string).collect::<Vec<_>>().join("; "))?;
        }
        if self.outside > 0 {
            writeln!(f, "Found outside of what you allowed, and left alone: {}.", self.outside)?;
        }
        for (id, why) in self.stuck.iter().rev().take(STUCK).rev().filter(|_| t.state != TaskState::Done) {
            writeln!(f, "Item {id} is blocked. The worker said: {}", short(&in_one_line(why), GOAL))?;
        }
        writeln!(f, "Budget: {}.", t.budget)?;
        if t.began.is_some() {
            writeln!(f, "Used: {}.", t.used)?;
        }
        if !self.runs.is_empty() {
            writeln!(f, "Still running: {}. Whoever closes the session ends it.", self.runs.join("; "))?;
        }
        for l in &self.limits {
            let (path, words) = (in_one_line(&l.path), short(&in_one_line(l.words.trim()), GOAL));
            match l.state {
                LimitState::On => writeln!(f, "Nobody may change {path}: \"{words}\". You can drop this limit ({}).", l.id)?,
                _ => writeln!(f, "Suggested: nobody may change {path}, \"{words}\". You can let this limit ({}) hold, or drop it.", l.id)?,
            }
        }
        let suggested: Vec<_> = self.suggested.iter().map(|t| short(&in_one_line(t), GOAL)).collect();
        listed(f, &format!("Agents suggested these proofs. {}", crate::care::ONLY_NEW), &suggested)?;
        listed(f, "Kept with what was found:", &self.brought)?;
        listed(f, "Changed though nobody may change it. Nobody can tell who did it, so it may have been you:", &self.broken)?;
        listed(f, "Look at these. They look like tests, were not frozen, and are different since the goal was set:", &self.tests)?;
        // The reason says it if that was the money.
        if t.state == TaskState::OutOfBudget && !t.why.contains(NO_MONEY) {
            // One that is not at its limit had no room for the next request.
            let (u, b) = (&t.used, &t.budget);
            let over = [(u.rounds >= b.rounds, "rounds"), (u.time >= b.time, "time")];
            let over: Vec<_> = over.iter().filter(|(is, _)| *is).map(|(_, what)| *what).collect();
            match over.as_slice() {
                // Room for a short reply, at least.
                [] if u.tokens.saturating_add(b.tokens / 2) < b.tokens => writeln!(f, "The budget ran out, and you allowed more since. It goes on when you say so.")?,
                [] => writeln!(f, "What ran out: tokens. Only you can allow more.")?,
                all => writeln!(f, "What ran out: {}. Only you can allow more.", all.join(" and "))?,
            }
        }
        if !self.said.trim().is_empty() {
            let is_shown = if t.state == TaskState::Done { "" } else { ", which nobody checked" };
            writeln!(f, "What the agent said last{is_shown}:\n{}", short(self.said.trim(), SAID))?;
        }
        Ok(())
    }
}
