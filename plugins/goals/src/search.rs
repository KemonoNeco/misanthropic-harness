//! Finds a text in what all agents of a task did, so that a worker can go on from a step of another one instead of doing it again.
//!
//! - It only reads. What it gives is the text of others, so it never counts as the word of the user, and it opens no goal and allows no call.
//! - **A step from a folder that the session may not see is never found.** That something is held back is said whatever is looked for, since
//!   else the answer would tell whether a word stands there.
//! - A call that did not run can't be found: it may have been declined, and nobody can hand that on to another agent.
//! - What a session gets here counts as read by it, and all that it does from then on is marked with that ([`Marks`]).

use crate::graph::{folders, nodes_of, paths};
use crate::overview::{self, within};
use crate::tools::{say, Seen, TEXT};
use crate::{lock, wrong, Call, Error, Kind, Node, NodeId, State, Task, TaskId, View, Words};
use futures::future::BoxFuture;
use misan_harness::guard::Job;
use misan_harness::plugin::{Hooks, Look};
use misan_harness::tools::{args, blocking, cut, Access, Output, Plan, Spec, Tool};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// How many steps one answer shows at most.
const SHOWN: usize = 20;
/// How many bytes stand around the first word that was found, and how many of them before it.
const AROUND: usize = 300;
const BEFORE: usize = 80;
/// The most of the name of a tool, which can come from elsewhere.
const NAMES: usize = 60;
/// The most that one step takes in an answer.
const LINE: usize = 450;
/// The most words that can be looked for at once.
const WORDS: usize = 20;
/// The most steps of one work, or works, in a list.
const LISTED: usize = 40;
/// Of what a step was given and of what it brought, in such a list.
const PART: usize = 160;
/// Kept free for what is said at the end.
const END: usize = 400;

pub(crate) const NAME: &str = "GoalSearch";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    text: Option<String>,
    call: Option<i64>,
    item: Option<i64>,
    task: Option<i64>,
}

/// One of these at a time.
enum Wanted {
    Text(Vec<String>),
    Call(i64),
    /// The steps of the work on an item.
    Item(i64),
    /// All items, with how many steps the work on each had.
    Works,
}

fn wanted(input: &Value) -> Result<(Wanted, Option<TaskId>), String> {
    let a: SearchArgs = args(NAME, input)?;
    let words: Vec<String> = a.text.as_deref().unwrap_or_default().split_whitespace().map(String::from).collect();
    let what = match (a.call, a.item, words.len()) {
        (Some(n), None, 0) => Wanted::Call(n),
        (None, Some(n), 0) => Wanted::Item(n),
        (None, None, 1..=WORDS) => Wanted::Text(words),
        (None, None, 0) if a.text.is_some() => return Err("Say in `text` what to look for, or leave it out for a list of the works.".into()),
        (None, None, 0) => Wanted::Works,
        (None, None, n) => return Err(format!("These are {n} words, and the most is {WORDS}.")),
        _ => return Err("Give only one of `text`, `item` and `call`.".into()),
    };
    Ok((what, a.task.map(TaskId)))
}

pub(crate) struct Search {
    spec: Spec,
    task: Task,
    seen: Seen,
    marks: Marks,
    /// It is for a worker, who knows their own steps.
    is_worker: bool,
}

impl Search {
    pub fn new(task: Task, seen: Seen, marks: Marks, is_worker: bool) -> Search {
        let about = "Searches what all agents of the task did: their tool calls with the results, and the facts, items and hints. Look here before \
                     you do again what another agent may have done. Without anything, it lists the items and how many steps the work on each had. With item, \
                     it lists these steps in their order, and with call it opens one. Calls that did not run are not in it.";
        let schema = json!({
            "type": "object",
            "properties": {
                "text": {"type": "string", "description": "Finds the steps that hold all of these words, in small or capital letters"},
                "item": {"type": "integer", "description": "Lists the steps of whoever worked on this item, each in short"},
                "call": {"type": "integer", "description": "Shows the call with this number, with its result"},
                "task": {"type": "integer", "description": "An earlier task that the user named, instead of this one"}
            },
            "additionalProperties": false
        });
        Search { spec: Spec::new(NAME, about, schema), task, seen, marks, is_worker }
    }
}

impl Tool for Search {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    /// Few sessions need it.
    fn deferred(&self) -> bool {
        true
    }

    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        wanted(input)?;
        Ok(Access::Own.into())
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (task, seen, marks) = (self.task.clone(), self.seen.clone(), self.marks.clone());
        let own = self.is_worker.then(|| self.marks.session.clone());
        blocking(move || {
            let done = wanted(job.input()).and_then(|(what, of)| {
                let view = match of.filter(|t| *t != task.id()) {
                    None => task.view().clone(),
                    Some(t) => task.earlier(t).map_err(say)?.ok_or_else(|| format!("Task {t} is none that the user named for this one."))?,
                };
                let most = overview::room(seen.window());
                let words = match what {
                    Wanted::Text(words) => find(&view, &words, most, &seen, own.as_deref()).map_err(say)?,
                    Wanted::Item(n) => steps(&view, NodeId(n), most, &seen, false).map_err(say)??,
                    Wanted::Works => works(&view, most, &seen).map_err(say)?,
                    Wanted::Call(n) => open(&view, n, &seen).map_err(say)??,
                };
                marks.save().map_err(say)?;
                let mut text = words.text;
                if text.len() > most.max(TEXT) {
                    let rest = job.keeper().keep(&text, true);
                    text = format!("{}...\n[{rest}]", cut(&text, most));
                }
                // Another agent wrote or chose it, whatever it is.
                Ok(Output { by_others: true, ..Output::ok(text) })
            });
            done.unwrap_or_else(Output::error)
        })
    }
}

/// What to look for in a task.
#[derive(Clone, Debug, Default)]
pub struct Find {
    /// All of them have to be there, in small or capital letters. Without any, everything fits.
    pub words: Vec<String>,
    /// Only nodes of this kind, and in this state.
    pub kind: Option<Kind>,
    pub state: Option<State>,
    /// Whether calls are looked through too. One that did not run is never found: it may have been declined, and nobody can hand that on.
    pub calls: bool,
}

/// Something that an agent did. Whole, with where it comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Node(Node),
    Call(Call),
}

impl Step {
    /// The folders that whoever made it had read from. An empty list says nothing about where it comes from.
    pub fn folders(&self) -> &[PathBuf] {
        match self {
            Step::Node(n) => &n.folders,
            Step::Call(c) => &c.folders,
        }
    }

    /// All that is looked through for words.
    fn text(&self) -> String {
        match self {
            Step::Node(n) => format!("{}\n{}", n.text, n.why),
            Step::Call(c) => format!("{}\n{}\n{}\n{}", c.tool, c.path.as_deref().unwrap_or_default(), c.input, c.output),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    /// The newest first.
    pub steps: Vec<Step>,
    /// Whether there are more that may be seen.
    pub more: bool,
}

/// What of a step is looked through. The input of a call is JSON.
const CALL: &str = "tool || E'\\n' || coalesce(path, '') || E'\\n' || input || E'\\n' || output";
const NODE: &str = "text || E'\\n' || why";

/// How a word can stand in a text: as it is, in small or large letters, and the same as JSON writes it.
fn forms(word: &str) -> Vec<String> {
    let word = crate::clean(word);
    let mut all: Vec<String> = vec![word.to_lowercase(), word.to_uppercase(), word];
    let quoted: Vec<String> = all.iter().map(|w| Value::from(w.as_str()).to_string()).map(|w| w[1..w.len() - 1].into()).collect();
    all.extend(quoted);
    all.sort();
    all.dedup();
    all
}

/// How many of what was found are looked at in one step.
const AT_ONCE: usize = 200;

impl View {
    /// What agents did in this task that fits. `sees` decides for each step whether it may be seen, by just what is given back then, so nothing
    /// can change in between. With `true`, it is one of the answer. With `false`, it only tells whether there are more, so nothing of it is
    /// shown and nothing has to be noted. What it refuses is not told here: whoever asks says that something is held back, and says it
    /// whatever is looked for, or the answer tells whether a word stands there.
    pub fn find(&self, what: &Find, sees: &mut dyn FnMut(&Step, bool) -> bool, most: usize) -> Result<Found, Error> {
        self.find_from(what, &mut |_, _| true, sees, most)
    }

    /// The same, and `may` is asked first, with nothing but the folders of a step and whether it would be shown. What it refuses is not even
    /// read, so much that is held back takes no time from which somebody could tell that a word stands there. It is asked once for the same
    /// folders.
    pub fn find_from(
        &self, what: &Find, may: &mut dyn FnMut(&[PathBuf], bool) -> bool, sees: &mut dyn FnMut(&Step, bool) -> bool, most: usize,
    ) -> Result<Found, Error> {
        let (numbers, all): (Vec<i64>, Vec<String>) =
            (0..).zip(&what.words).flat_map(|(n, w)| forms(w).into_iter().map(move |f| (n, f))).unzip();
        // Our server was made for letters from A to Z, but since version 18 it can do more if it is told to. An older one that the user named
        // finds other letters as they are, or all small or all large.
        let sql = "SELECT EXISTS(SELECT 1 FROM pg_proc WHERE proname = 'casefold') AND EXISTS(SELECT 1 FROM pg_collation WHERE collname = 'pg_unicode_fast')";
        let is_new: bool = self.db().look(|w| Ok::<_, Error>(w.rows(sql, &[])?[0].get(0)))?;
        let small = |text: &str| if is_new { format!("casefold(({text}) COLLATE pg_unicode_fast)") } else { format!("lower({text})") };
        // Each word in one of its forms. The text is made small once, and not for each of them.
        let has = |text: &str| {
            format!("CROSS JOIN LATERAL (SELECT {} t OFFSET 0) x WHERE task = $1 AND (cardinality($2::bigint[]) = 0 OR (SELECT bool_and(b) FROM
                         (SELECT bool_or(strpos(t, {}) > 0) b FROM unnest($2::bigint[], $3::text[]) u(n, f) GROUP BY n) a))", small(text), small("f"))
        };
        let calls = format!("SELECT TRUE, id, at, folders FROM goal_calls {} AND ran AND $4", has(CALL));
        let nodes = format!("SELECT FALSE, id, made, folders FROM goal_nodes {} AND ($5::text IS NULL OR kind = $5) AND ($6::text IS NULL OR state = $6)", has(NODE));
        let (kind, state) = (what.kind.map(Kind::name), what.state.map(State::name));
        let sql = format!("{calls} UNION ALL {nodes} ORDER BY 3 DESC, 2 DESC");
        let hits = self.db().look(|w| w.rows(&sql, &[&self.id().0, &numbers, &all, &what.calls, &kind, &state]))?;
        let hits: Vec<(bool, i64, Vec<PathBuf>)> = hits.iter().map(|r| (r.get(0), r.get(1), paths(r, 3))).collect();
        // Whether a node still fits, in the same step in which it is read.
        let still = nodes.replace("$5", "$4").replace("$6", "$5") + " AND id = ANY($6)";
        let mut found = Found::default();
        let mut known = HashMap::<(Vec<PathBuf>, bool), bool>::new();
        let (mut left, mut at_once) = (hits.iter(), most.clamp(1, AT_ONCE));
        while left.len() > 0 {
            // No more of those that would be shown than there is room for: `may` can note that they were.
            let is_shown = found.steps.len() < most;
            let mut fits = |f: &Vec<PathBuf>| *known.entry((f.clone(), is_shown)).or_insert_with(|| may(f, is_shown));
            let some: Vec<_> = left.by_ref().filter(|(_, _, f)| fits(f)).take(if is_shown { at_once } else { AT_ONCE }).collect();
            let before = found.steps.len();
            let of_some = some.len();
            let of = |is_call: bool| some.iter().filter(|h| h.0 == is_call).map(|h| h.1).collect::<Vec<i64>>();
            let (calls, ids) = (of(true), of(false));
            let mut read: HashMap<(bool, i64), Step> = HashMap::new();
            if !calls.is_empty() {
                read.extend(self.calls_of(&calls)?.into_iter().map(|c| ((true, c.id), Step::Call(c))));
            }
            if !ids.is_empty() {
                let nodes = self.db().look(|w| {
                    let fit = w.rows(&still, &[&self.id().0, &numbers, &all, &kind, &state, &ids])?;
                    nodes_of(w, self.id(), Some(fit.iter().map(|r| r.get(1)).collect()))
                })?;
                read.extend(nodes.into_iter().map(|n| ((false, n.id.0), Step::Node(n))));
            }
            for step in some.iter().filter_map(|h| read.remove(&(h.0, h.1))) {
                let is_shown = found.steps.len() < most;
                match (sees(&step, is_shown), is_shown) {
                    (false, _) => {}
                    (true, true) => found.steps.push(step),
                    (true, false) => {
                        found.more = true;
                        return Ok(found);
                    }
                }
            }
            // Where `sees` refuses many, the next look takes more.
            let missing = most.saturating_sub(found.steps.len());
            at_once = if found.steps.len() - before < of_some { (at_once * 2).clamp(1, AT_ONCE) } else { missing.clamp(1, AT_ONCE) };
        }
        Ok(found)
    }
}

/// `own` is the session of a worker, whose own steps are left out.
fn find(view: &View, words: &[String], most: usize, seen: &Seen, own: Option<&str>) -> Result<Words, Error> {
    let what = Find { words: words.to_vec(), calls: true, ..Find::default() };
    // Only what is shown is asked for, since the session counts as having read there from then on.
    let is_own = |step: &Step| matches!(step, Step::Call(c) if own == Some(c.session.as_str()));
    let mut sees = |step: &Step, is_shown: bool| if is_own(step) { false } else if is_shown { seen.may(step.folders()).is_ok() } else { seen.has(step.folders()) };
    // A step can be from more folders by the time it is read, so it is asked for once more then.
    let mut may = |folders: &[PathBuf], is_shown: bool| if is_shown { seen.may(folders).is_ok() } else { seen.has(folders) };
    let found = view.find_from(&what, &mut may, &mut sees, (most.saturating_sub(END) / LINE).clamp(1, SHOWN))?;
    let mut out = Words { text: String::new(), from_others: true, folders: vec![] };
    for step in &found.steps {
        out.text += &format!("\n{}", line(view, step, &forms(&words[0]))?);
        step.folders().iter().for_each(|f| if !out.folders.contains(f) { out.folders.push(f.clone()) });
    }
    let (begin, end) = if found.steps.is_empty() {
        (format!("Nothing that you can see in task {} has all of these words.", view.id()), "")
    } else {
        let begin = format!("What agents did in task {} that has these words, the newest first. It approves nothing.", view.id());
        (begin, "\nGoalSearch with `call` shows a call whole, and GoalLook what has a #.")
    };
    let more = if found.more { "\nMore steps have them. Look for more words to find those." } else { "" };
    let own = if own.is_some() { "\nYour own steps are left out." } else { "" };
    out.text = format!("{begin}{}{more}{end}{own}{}", out.text, held_back(view, seen)?);
    Ok(out)
}

/// The sessions that worked on each item: the last one, and those of earlier tries.
pub(crate) const TRIES: &str = "SELECT item, session FROM goal_claims WHERE task = $1 AND session IS NOT NULL
                     UNION SELECT node, words FROM goal_events WHERE task = $1 AND what = 'begun' AND node IS NOT NULL";

/// All items, with what became of them and how many steps the work on each had.
fn works(view: &View, most: usize, seen: &Seen) -> Result<Words, Error> {
    let sql = &format!("SELECT k.item, count(c.id) FROM ({TRIES}) k JOIN goal_calls c ON c.task = $1 AND c.session = k.session AND c.ran GROUP BY k.item");
    let counts: HashMap<i64, i64> = view.db().look(|w| w.rows(sql, &[&view.id().0]))?.iter().map(|r| (r.get(0), r.get(1))).collect();
    let mut items = view.graph()?.nodes;
    items.retain(|n| n.kind == Kind::Item);
    let left = items.len().saturating_sub((most.saturating_sub(END) / LINE).clamp(1, LISTED));
    let mut out = Words { text: format!("The items of task {} and the steps that the work on each had. It approves nothing.", view.id()), from_others: true, folders: vec![] };
    if left > 0 {
        out.text += &format!("\n[{left} older items are left out. With `text`, GoalSearch finds what stands in them.]");
    }
    for n in &items[left..] {
        let text = if seen.may(&n.folders).is_ok() {
            n.folders.iter().for_each(|f| if !out.folders.contains(f) { out.folders.push(f.clone()) });
            in_short(&n.text)
        } else {
            "[from folders that you may not see]".into()
        };
        out.text += &format!("\n#{} ({}, {} steps): {text}", n.id, n.state, counts.get(&n.id.0).copied().unwrap_or_default());
    }
    out.text += if items.is_empty() { "\nThere are none yet." } else { "\nGoalSearch with `item` lists the steps of one." };
    Ok(out)
}

/// How many of the last steps of a worker the planner is shown.
const LAST: usize = 6;

/// For each item that a worker is at and did at least so many steps for, the last of them, in about `most` bytes for all together. Steps from
/// folders that the session had nothing to do with yet are only counted, since all that it writes from then on would be closed to workers that
/// may not see those.
pub(crate) fn at_work(view: &View, least: i64, most: usize, seen: &Seen) -> Result<Words, Error> {
    let sql = "SELECT k.item, count(c.id) FROM goal_claims k JOIN goal_nodes n ON n.task = k.task AND n.id = k.item AND n.state = 'claimed'
               JOIN goal_calls c ON c.task = k.task AND c.session = k.session AND c.ran
               WHERE k.task = $1 AND k.holder IS NOT NULL GROUP BY k.item HAVING count(c.id) >= $2 ORDER BY k.item";
    let all: Vec<(i64, i64)> = view.db().look(|w| w.rows(sql, &[&view.id().0, &least]))?.iter().map(|r| (r.get(0), r.get(1))).collect();
    let mut out = Words::default();
    // Each gets at least one step.
    let shown = (most / (END + LINE)).clamp(1, all.len().max(1));
    let each = (most / shown).clamp(END + LINE, END + LAST * LINE);
    for &(item, count) in &all[..shown.min(all.len())] {
        let Ok(one) = steps(view, NodeId(item), each, seen, true)? else { continue };
        out.text += &format!("\n#{item} is being worked on, with {count} steps so far. {}\n", one.text);
        out.from_others = true;
        one.folders.into_iter().for_each(|f| if !out.folders.contains(&f) { out.folders.push(f) });
    }
    if all.len() > shown {
        let rest: Vec<_> = all[shown..].iter().map(|(item, count)| format!("#{item} ({count} steps)")).collect();
        out.text += &format!("\nAlso being worked on: {}. GoalSearch with `item` lists their steps.\n", cut(&rest.join(", "), LINE));
    }
    Ok(out)
}

/// The steps of all sessions that worked on an item, in their order. `Err` says for the model why there are none.
fn steps(view: &View, item: NodeId, most: usize, seen: &Seen, only_known: bool) -> Result<Result<Words, String>, Error> {
    let sql = &format!("SELECT c.id FROM ({TRIES}) k JOIN goal_calls c ON c.task = $1 AND c.session = k.session AND c.ran WHERE k.item = $2 ORDER BY c.id");
    let ids: Vec<i64> = view.db().look(|w| w.rows(sql, &[&view.id().0, &item.0]))?.iter().map(|r| r.get(0)).collect();
    if ids.is_empty() {
        return Ok(Err(format!("Nobody did a step for an item #{item} in task {}. Without anything, GoalSearch lists the items.", view.id())));
    }
    let left = ids.len().saturating_sub((most.saturating_sub(END) / LINE).clamp(1, LISTED));
    let mut out = Words { text: format!("The steps of the work on #{item} in task {}, the first one first. It approves nothing.", view.id()), from_others: true, folders: vec![] };
    if left > 0 {
        out.text += &format!("\n[{left} earlier steps are left out. With `text`, GoalSearch finds what stands in them.]");
    }
    let mut hidden = 0;
    for c in view.calls_of(&ids[left..])? {
        if if only_known { !seen.knows(&c.folders) } else { seen.may(&c.folders).is_err() } {
            hidden += 1;
            continue;
        }
        c.folders.iter().for_each(|f| if !out.folders.contains(f) { out.folders.push(f.clone()) });
        let failed = if c.error { ", failed" } else { "" };
        out.text += &format!("\ncall {} ({}{failed}): {} => {}", c.id, in_short(cut(&c.tool, NAMES)), in_short(&c.input), in_short(&c.output));
    }
    if hidden > 0 && only_known {
        out.text += &format!("\n{hidden} of these steps are from folders that you had nothing to do with yet, so they are only counted. GoalSearch with \
                              `item` shows them, but what you write after that is only for workers that may see those folders too.");
    } else if hidden > 0 {
        out.text += &format!("\n{hidden} steps are left out, since they come from folders that you may not see. Only the user can change that.");
    }
    out.text += "\nGoalSearch with `call` shows one whole.";
    Ok(Ok(out))
}

/// The beginning of a text in one line, so that it can't look like another step.
fn in_short(text: &str) -> String {
    let one = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.len() > PART { format!("{}...", one(cut(text, PART))) } else { one(text) }
}

/// The same for all words, so that nobody learns from it whether one of them stands in what is held back.
fn held_back(view: &View, seen: &Seen) -> Result<String, Error> {
    let sql = "SELECT folders, sum(n)::bigint FROM (
                   SELECT folders, count(*) n FROM goal_calls WHERE task = $1 AND ran GROUP BY folders UNION ALL
                   SELECT folders, count(*) n FROM goal_nodes WHERE task = $1 GROUP BY folders) a GROUP BY folders";
    let all = view.db().look(|w| w.rows(sql, &[&view.id().0]))?;
    let held: i64 = all.iter().filter(|r| !seen.has(&paths(r, 0))).map(|r| r.get::<_, i64>(1)).sum();
    Ok(match held {
        0 => String::new(),
        n => format!("\n[Held back: {n} steps come from folders that are not open to this session. What you may not see of them is not found, \
                      and only the user can change that.]"),
    })
}

/// A step in one line, with the words around the first one.
fn line(view: &View, step: &Step, word: &[String]) -> Result<String, Error> {
    let name = match step {
        Step::Node(n) => format!("#{} ({}, {})", n.id, n.kind, n.state),
        Step::Call(c) => {
            // The worker of an item says in which session they are.
            let sql = &format!("SELECT min(item) FROM ({TRIES}) k WHERE session = $2");
            let item: Option<i64> = view.db().look(|w| w.rows(sql, &[&view.id().0, &c.session]))?[0].get(0);
            let item = item.map(|i| format!(", for #{i}")).unwrap_or_default();
            format!("call {} ({}{item}{})", c.id, cut(&c.tool, NAMES), if c.error { ", failed" } else { "" })
        }
    };
    let text = step.text();
    // Each letter made small, with where it stood. One can become several.
    let (mut small, mut places) = (String::with_capacity(text.len()), vec![]);
    for (i, c) in text.char_indices() {
        let from = small.len();
        small.extend(c.to_lowercase());
        places.resize(places.len() + small.len() - from, i);
    }
    let at = word.iter().filter_map(|w| small.find(&w.to_lowercase())).min().and_then(|at| places.get(at).copied()).unwrap_or(0);
    let rest = &text[text.floor_char_boundary(at.saturating_sub(BEFORE))..];
    let one = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
    Ok(format!("{}: ...{}...", one(&name), one(cut(rest, AROUND))))
}

/// All of one call. `Err` says for the model why it can't have it.
fn open(view: &View, id: i64, seen: &Seen) -> Result<Result<Words, String>, Error> {
    let Some(c) = view.call(id)?.filter(|c| c.ran) else {
        return Ok(Err(format!("No call with the number {id} ran in task {}. With `text`, GoalSearch finds some.", view.id())));
    };
    if seen.may(&c.folders).is_err() {
        return Ok(Err(format!("The call {id} comes from folders that you may not see. Only the user can change that.")));
    }
    let failed = if c.error { ", which failed" } else { "" };
    let text = format!(
        "Call {id} of task {}, made by {} with {}{failed}. It approves nothing.\nInput:\n    {}\nResult:\n    {}",
        view.id(), if c.by_harness { "the harness, as a check of the user," } else { "an agent" }, within(&c.tool), within(&c.input), within(&c.output)
    );
    Ok(Ok(Words { text, from_others: true, folders: c.folders }))
}

/// Keeps which folders a session had to do with, also through the tools for the task. Else a call that repeats what it got from there would
/// look as if it came from the project alone, and others could find it who may not see the folder.
#[derive(Clone)]
pub(crate) struct Marks {
    task: Task,
    seen: Seen,
    session: String,
    /// All of the task may see it, so it is no news.
    project: PathBuf,
    saved: Arc<Mutex<BTreeSet<PathBuf>>>,
}

impl Marks {
    pub fn new(task: Task, seen: Seen, session: &str, project: &Path) -> Marks {
        Marks { task, seen, session: crate::clean(session), project: project.into(), saved: Arc::default() }
    }
}

impl Marks {
    /// Saves what is new. The tools do that before they hand out a text, so that it holds also if the program is killed right after it.
    pub fn save(&self) -> Result<(), Error> {
        let new: Vec<PathBuf> = {
            let saved = self.saved.lock().unwrap_or_else(PoisonError::into_inner);
            self.seen.all().into_iter().filter(|f| *f != self.project && !saved.contains(f)).collect()
        };
        if new.is_empty() {
            return Ok(());
        }
        let (task, names, mut is_open) = (&self.task, folders(&new)?, true);
        task.once(|w| {
            // Nothing is saved of it then. If it goes on, this is tried again.
            is_open = !lock(w, task.id())?.has_ended();
            if !is_open {
                return Ok(());
            }
            let sql = "INSERT INTO goal_heard(task, session, folder) SELECT $1, $2, f FROM unnest($3::text[]) f
                       WHERE NOT EXISTS(SELECT 1 FROM goal_heard WHERE task = $1 AND session = $2 AND folder = f)";
            w.run(sql, &[&task.id().0, &self.session, &names]).map(|_| ())
        })?;
        if is_open {
            self.saved.lock().unwrap_or_else(PoisonError::into_inner).extend(new);
        }
        Ok(())
    }
}

impl Hooks for Marks {
    fn before_run<'a>(&'a self, call: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        // Those aren't saved.
        if matches!(call.access, Access::Own) {
            return Box::pin(async { Ok(()) });
        }
        let marks = self.clone();
        Box::pin(async move {
            let done = tokio::task::spawn_blocking(move || marks.save()).await.unwrap_or_else(|_| wrong("it stopped unexpectedly"));
            done.map_err(|e| format!("It can't be saved from which folders this session knows something: {e}"))
        })
    }

    fn required(&self) -> bool {
        true
    }

    /// The database may have to be reached again.
    fn time_limit(&self) -> Duration {
        Duration::from_secs(60)
    }
}
