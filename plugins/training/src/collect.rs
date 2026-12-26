//! Collects the examples anew each time from what is there now, so that what was deleted since is in none. Then sets some
//! aside as tests.

use crate::example::{number, Asked, Example, For, Given, Origin, Turn, Who};
use crate::near::Tests;
use crate::rules::{holds_key, Facts, Rules, Why};
use crate::state::State;
use misan_harness::store::Store;
use misan_harness::talk::{Part, Talk, What};
use misan_plugin_outcomes::log::{Clean, Log, Pointer, Signal, Task};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io;
use std::path::Path;
use std::time::UNIX_EPOCH;

/// What the examples are made from. There is no default, so that a program can't forget one of them.
pub struct Sources<'a> {
    pub store: &'a Store,
    /// Where the corrected answers are noted.
    pub log: &'a Log,
    /// Proven skills, stable traits and general examples, as they are now.
    pub given: Vec<Given>,
    /// Questions that the untrained model answers in the round itself.
    pub asked: Vec<Asked>,
    /// Every text in the memory of the user, of all projects. No example may hold a fact from it.
    pub facts: Vec<String>,
    /// Knows the keys of this program, see [`Clean::of`]. Those of each conversation's project are added.
    pub keys: Clean,
    /// Gives the service that a model belongs to, or nothing for a model on this computer.
    pub service: &'a dyn Fn(&str) -> Option<String>,
    /// The texts of tests that are always the same. No example may be close to one.
    pub fixed_tests: Vec<String>,
}

/// Something that is not used, without its text.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct LeftOut {
    pub id: String,
    pub origin: Origin,
    pub why: Why,
}

#[derive(Clone, Debug, Default)]
pub struct Collected {
    pub examples: Vec<Example>,
    pub left_out: Vec<LeftOut>,
    /// What the untrained model will be asked at the start of a round. There is no answer yet.
    pub asked: Vec<Example>,
}

/// What is known of a conversation.
struct Heard {
    talk: Talk,
    others: bool,
    clean: Clean,
    /// The conversation that this is a branch of, or itself.
    root: String,
}

struct Collector<'a> {
    from: &'a Sources<'a>,
    state: &'a State,
    rules: Rules,
    /// Nothing for one that is deleted.
    heard: HashMap<String, Option<Heard>>,
}

fn if_there<T>(found: io::Result<T>) -> io::Result<Option<T>> {
    match found {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Collects all examples. Also gives those that were left out for a fact, with the number of their text.
pub(crate) fn collect(from: &Sources, state: &State) -> io::Result<(Collected, Vec<(String, String)>)> {
    let rules = Rules { facts: Facts::new(&from.facts), keys: from.keys.clone() };
    let mut c = Collector { from, state, rules, heard: HashMap::new() };
    let mut all = vec![];
    let mut done = Collected::default();
    for p in from.log.corrections(from.store)? {
        all.push(c.of_correction(&p)?);
    }
    all.extend(from.given.iter().map(|g| (of_given(g), None)));
    let mut seen = HashSet::new();
    let mut with_facts = vec![];
    for (mut e, trouble) in all {
        let why = match trouble {
            // What the user decided is said first.
            _ if state.is_taken_out(&e.id, &e.content()) => Some(Why::TakenOut),
            _ if state.had_fact(&e.id, &e.content()) => Some(Why::Fact),
            Some(why) => Some(why),
            None => c.why_not(&mut e)?,
        };
        let why = why.or_else(|| (!seen.insert((e.purpose, e.content()))).then_some(Why::Twice));
        match why {
            None => done.examples.push(e),
            Some(why) => {
                if why == Why::Fact {
                    with_facts.push((e.id.clone(), e.content()));
                }
                done.left_out.push(LeftOut { id: e.id, origin: e.origin, why });
            }
        }
    }
    for e in from.asked.iter().map(of_asked) {
        if state.is_taken_out(&e.id, &e.content()) {
            done.left_out.push(LeftOut { id: e.id, origin: e.origin, why: Why::TakenOut });
        } else {
            done.asked.push(e);
        }
    }
    Ok((done, with_facts))
}

/// The conversations of the traits, and what stands before the question, are only known in the round.
fn of_asked(a: &Asked) -> Example {
    let origin = match a.in_character {
        true => Origin::Trait { name: CHARACTER.into(), sessions: vec![] },
        false => Origin::General { source: UNTRAINED.into() },
    };
    let given = Given { purpose: For::Talk, system: None, turns: vec![Turn::user(&a.question)], answer: String::new(), origin, service: None, at: 0, group: None };
    of_given(&given)
}

/// All traits at once, in an answer of the untrained model.
const CHARACTER: &str = "character, as the untrained model shows it";
const UNTRAINED: &str = "the untrained model";

fn of_given(g: &Given) -> Example {
    let (kind, name) = match &g.origin {
        Origin::Correction { session, .. } => ("correction", session),
        Origin::Skill { name, .. } => ("skill", name),
        Origin::Trait { name, .. } => ("trait", name),
        Origin::General { source } => ("general", source),
    };
    let texts = [kind, g.purpose.name(), name.as_str()].into_iter().chain(g.turns.iter().map(|t| t.text.as_str())).chain([g.answer.as_str()]);
    let id = number(texts);
    // These names are never the id of a conversation.
    let group = g.group.as_ref().map_or_else(|| format!("alone:{id}"), |n| format!("group:{n}"));
    Example {
        id,
        purpose: g.purpose,
        system: g.system.clone(),
        turns: g.turns.clone(),
        answer: g.answer.clone(),
        instead: None,
        origin: g.origin.clone(),
        service: g.service.clone(),
        at: g.at,
        groups: vec![group],
        forgotten: false,
    }
}

fn millis(p: &Part) -> u64 {
    p.at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// What the agent said in this message.
fn answer(talk: &Talk, id: i64) -> Option<(&Part, &str)> {
    talk.parts().iter().filter(|p| p.id == id).find_map(|p| if let What::Agent(t) = &p.what { Some((p, t.as_str())) } else { None })
}

/// The turns from the start of the task until an answer: what the user said, and what the agent last said before that.
fn turns(talk: &Talk, from: i64, until: i64) -> Vec<Turn> {
    let mut all: Vec<Turn> = vec![];
    for p in talk.parts().iter().filter(|p| (from..until).contains(&p.id)) {
        let turn = match &p.what {
            What::User(t) => Turn::user(t),
            What::Agent(t) => Turn::agent(t),
            What::Call { .. } => continue,
        };
        // Of what it said on the way to an answer, only the last counts.
        if turn.by == Who::Agent && all.last().is_some_and(|l| l.by == Who::Agent) {
            all.pop();
        }
        all.push(turn);
    }
    // What it said on the way to the answer that was corrected.
    while all.last().is_some_and(|t| t.by == Who::Agent) {
        all.pop();
    }
    all
}

/// How the harness begins when it tells the model of a refusal.
const REFUSED: &[&str] = &[
    "The user declined", "The user did not agree", "The user already said no", "The user said no", "The reviewer blocked",
    "The user's settings",
];

/// Whether the user allowed or refused something in this part of the conversation, or was asked something in the middle of
/// the work. A plain yes to a question of the guard is nowhere in it.
fn has_permission(talk: &Talk, from: i64, to: i64) -> bool {
    let parts: Vec<_> = talk.parts().iter().filter(|p| (from..=to).contains(&p.id)).collect();
    let refused = |p: &&Part| {
        let What::Call { error: Some(e), .. } = &p.what else { return false };
        REFUSED.iter().any(|s| e.starts_with(s))
    };
    // Why they declined a call, or what they answered to a question, comes right after it.
    let in_between = |w: &[&Part]| matches!((&w[0].what, &w[1].what), (What::Call { .. }, What::User(_)));
    parts.iter().any(refused) || parts.windows(2).any(in_between)
}

impl Collector<'_> {
    /// Looks up a conversation, once.
    fn hear(&mut self, session: &str) -> io::Result<Option<&Heard>> {
        if !self.heard.contains_key(session) {
            let heard = match if_there(self.from.store.get(session))? {
                None => None,
                Some(s) => if_there(self.from.store.talk(session))?.map(|talk| -> io::Result<Heard> {
                    let (mut root, mut parent) = (s.id, s.parent);
                    let mut seen = BTreeSet::new();
                    while let Some(p) = parent.filter(|p| seen.insert(p.clone())) {
                        parent = if_there(self.from.store.get(&p))?.and_then(|s| s.parent);
                        root = p;
                    }
                    Ok(Heard { others: talk.heard_others(), talk, clean: Clean::of(Path::new(&s.project)), root })
                }).transpose()?,
            };
            self.heard.insert(session.into(), heard);
        }
        Ok(self.heard.get(session).and_then(Option::as_ref))
    }

    fn of_correction(&mut self, p: &Pointer) -> io::Result<(Example, Option<Why>)> {
        let right = p.right.unwrap_or_default();
        let (session, words) = (p.session.clone(), p.words.to_string());
        let mut e = Example {
            id: number(["correction", &session, &words]),
            purpose: For::Talk,
            system: None,
            turns: vec![],
            answer: String::new(),
            instead: None,
            origin: Origin::Correction { session, before: p.before, words: p.words, right, said_right: p.said_right },
            service: None,
            at: 0,
            groups: vec![],
            forgotten: false,
        };
        let tasks = self.from.log.session(&p.session)?.tasks;
        let task = tasks.values().rfind(|t: &&Task| t.from.is_some_and(|f| f <= p.before));
        let Some(h) = self.hear(&p.session)? else { return Ok((e, Some(Why::Gone(p.session.clone())))) };
        // A correction belongs to the task that it corrects. Without one, the last thing that the user said is the question.
        let last_said = || h.talk.parts().iter().rfind(|q| q.id < p.before && matches!(q.what, What::User(_))).map(|q| q.id);
        let Some(from) = task.and_then(|t| t.from).or_else(last_said) else { return Ok((e, Some(Why::Incomplete))) };
        let (Some((_, before)), Some((at, answer))) = (answer(&h.talk, p.before), answer(&h.talk, right)) else {
            return Ok((e, Some(Why::Incomplete)));
        };
        e.turns = turns(&h.talk, from, p.before);
        (e.answer, e.instead, e.at) = (answer.into(), Some(before.into()), millis(at));
        if has_permission(&h.talk, from, right) {
            return Ok((e, Some(Why::Permission)));
        }
        // If another model took over in between, nobody knows which one gave the right answer.
        let one = task.filter(|t| !t.signals.contains(&Signal::TookOver)).and_then(|t| t.model.clone());
        let Some(model) = one.filter(|m| p.model.as_ref() == Some(m)) else { return Ok((e, Some(Why::UnknownModel))) };
        e.service = (self.from.service)(&model);
        Ok((e, None))
    }

    /// Applies the rules, and notes from which conversations it came.
    fn why_not(&mut self, e: &mut Example) -> io::Result<Option<Why>> {
        let blank = |t: &str| t.trim().is_empty();
        if e.turns.last().is_none_or(|t| t.by != Who::User) || e.texts().any(blank) {
            return Ok(Some(Why::Incomplete));
        }
        let sessions = e.origin.sessions().to_vec();
        match &e.origin {
            Origin::General { source } if blank(source) => return Ok(Some(Why::NoOrigin)),
            Origin::General { .. } => {}
            _ if sessions.is_empty() => return Ok(Some(Why::NoOrigin)),
            _ => e.groups.clear(),
        }
        let mut key = false;
        for s in &sessions {
            let Some(h) = self.hear(s)? else { return Ok(Some(Why::Gone(s.clone()))) };
            if h.others {
                return Ok(Some(Why::ByOthers(s.clone())));
            }
            key |= e.texts().any(|t| holds_key(t, &[&h.clean]));
            e.groups.push(h.root.clone());
        }
        let terms = || e.service.as_ref().filter(|s| !self.state.may_use(s)).map(|s| Why::Terms(s.clone()));
        Ok(if key { Some(Why::Key) } else { self.rules.why_not(e).or_else(terms) })
    }
}

/// The examples of a round.
#[derive(Debug)]
pub struct Split {
    pub train: Vec<Example>,
    pub tests: Vec<Example>,
    /// Those that are close to a test, and so in neither.
    pub near: Vec<Example>,
    /// Those that came from several conversations, of which only some are tests. So they are in neither.
    pub mixed: Vec<Example>,
}

/// Sets the newest conversations aside as tests until this share of the examples is reached. What came from several conversations,
/// such as a trait, is a test if all of them are, and left out if only some are. Then leaves out what is close to a test.
pub fn split(all: Vec<Example>, share: f64, fixed: &[String]) -> Split {
    // One without any stands for itself.
    let groups_of = |e: &Example| -> BTreeSet<String> {
        if e.groups.is_empty() { [e.id.clone()].into() } else { e.groups.iter().cloned().collect() }
    };
    let groups: Vec<BTreeSet<String>> = all.iter().map(groups_of).collect();
    let mut members: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, of) in groups.iter().enumerate() {
        of.iter().for_each(|g| members.entry(g).or_default().push(i));
    }
    // How new a conversation is, only its own examples say. Those without any come last.
    let newest = |of: &[usize]| of.iter().filter(|i| groups[**i].len() == 1).map(|i| all[*i].at).max();
    let mut order: Vec<_> = members.iter().map(|(g, of)| (newest(of), *g)).collect();
    order.sort();
    let want = (all.len() as f64 * share.clamp(0.0, 1.0)).ceil() as usize;
    // For each example, how many of its conversations are tests.
    let mut aside = vec![0; all.len()];
    let (mut have, mut left) = (0, all.len());
    for (_, g) in order.iter().rev() {
        if have >= want {
            break;
        }
        let of = &members[g];
        let takes = of.iter().filter(|i| aside[**i] == 0).count();
        // One at least is left to train on.
        if takes == left {
            continue;
        }
        left -= takes;
        for i in of {
            aside[*i] += 1;
            have += usize::from(aside[*i] == groups[*i].len());
        }
    }
    let (mut tests, mut train, mut mixed) = (vec![], vec![], vec![]);
    for (i, e) in all.into_iter().enumerate() {
        match aside[i] {
            0 => train.push(e),
            n if n == groups[i].len() => tests.push(e),
            _ => mixed.push(e),
        }
    }
    let close = Tests::new(&tests, fixed);
    let (near, train) = train.into_iter().partition(|e| close.is_near(e));
    Split { train, tests, near, mixed }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example(n: u64, groups: &[&str], text: &str) -> Example {
        let given = Given {
            purpose: For::Talk,
            system: None,
            turns: vec![Turn::user(text)],
            answer: format!("a{n}"),
            origin: Origin::General { source: "test".into() },
            service: None,
            at: n,
            group: None,
        };
        Example { groups: groups.iter().map(|g| g.to_string()).collect(), ..of_given(&given) }
    }

    fn at(all: &[Example]) -> Vec<u64> {
        all.iter().map(|e| e.at).collect()
    }

    #[test]
    fn whole_conversations_are_set_aside_and_the_newest_first() {
        let all = vec![
            example(1, &["a"], "one"),
            // Old, but from a conversation that went on until now.
            example(2, &["c"], "two"),
            example(3, &["b"], "three"),
            // Each from two conversations: one is a test, none is, and both are.
            example(4, &["b", "c"], "four"),
            example(6, &["a", "b"], "six"),
            example(7, &["c", "c"], "seven"),
            example(9, &["c"], "nine"),
        ];
        let s = split(all, 0.3, &[]);
        assert_eq!((at(&s.train), at(&s.tests), at(&s.near), at(&s.mixed)), (vec![1, 3, 6], vec![2, 7, 9], vec![], vec![4]));
        // One conversation is left for the training, whatever the share.
        let s = split(vec![example(1, &["a"], "one"), example(2, &["b"], "two")], 1.0, &[]);
        assert_eq!((at(&s.train), at(&s.tests)), (vec![1], vec![2]));
        let s = split(vec![example(1, &["a"], "one")], 0.5, &[]);
        assert_eq!((s.train.len(), s.tests.len()), (1, 0));
    }

    #[test]
    fn a_trait_from_many_conversations_does_not_make_them_one() {
        let names: Vec<String> = (0..35).map(|i| format!("s{i:02}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        // It was noticed in all of them, or in the newest thirty.
        for from in [0, 5] {
            let mut all: Vec<_> = (0..35).map(|i| example(i as u64, &[names[i]], &format!("question{i}"))).collect();
            all.push(example(99, &names[from..], "trait"));
            let s = split(all, 0.2, &[]);
            assert_eq!((at(&s.train), at(&s.tests), at(&s.mixed)), ((0..27).collect(), (27..35).collect(), vec![99]));
        }
    }

    #[test]
    fn examples_that_all_came_from_several_conversations_are_split_too() {
        let all = vec![example(1, &["a", "b"], "one"), example(2, &["b", "c"], "two"), example(3, &["d", "e"], "three")];
        let s = split(all, 0.3, &[]);
        assert!(!s.train.is_empty() && !s.tests.is_empty(), "{s:?}");
        let of = |all: &[Example]| all.iter().flat_map(|e| e.groups.clone()).collect::<HashSet<_>>();
        assert!(of(&s.train).is_disjoint(&of(&s.tests)));
    }
}
