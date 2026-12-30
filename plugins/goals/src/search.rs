//! Finds a text in what all agents of a task did, so that a worker can go on from a step of another one instead of doing it again.
//!
//! - It only reads. What it gives is the text of others, so it never counts as the word of the user, and it opens no goal and allows no call.
//! - **A step from a folder that the session may not see is never found.** That something is held back is said whatever is looked for, since
//!   else the answer would tell whether a word stands there.
//! - A call that did not run can't be found: it may have been declined, and nobody can hand that on to another agent.
//! - What a session gets here counts as read by it, and all that it does from then on is marked with that ([`Marks`]).

use crate::graph::{folders, paths};
use crate::overview::{self, within};
use crate::tools::{say, Seen, TEXT};
use crate::{lock, wrong, Error, Task, TaskId, View, Words};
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
/// How many characters stand around the first word that was found, and how many of them before it.
const AROUND: i32 = 240;
const BEFORE: i32 = 80;
/// The most words that can be looked for at once.
const WORDS: usize = 20;
/// Kept free for what is said at the end.
const END: usize = 400;

pub(crate) const NAME: &str = "GoalSearch";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    text: Option<String>,
    call: Option<i64>,
    task: Option<i64>,
}

/// One of the two has to be there.
enum Wanted {
    Text(Vec<String>),
    Call(i64),
}

fn wanted(input: &Value) -> Result<(Wanted, Option<TaskId>), String> {
    let a: SearchArgs = args(NAME, input)?;
    let words: Vec<String> = a.text.as_deref().unwrap_or_default().split_whitespace().map(String::from).collect();
    let what = match (a.call, words.len()) {
        (Some(n), 0) => Wanted::Call(n),
        (None, 1..=WORDS) => Wanted::Text(words),
        (None, 0) => return Err("Say in `text` what to look for, or in `call` which step to open.".into()),
        (None, n) => return Err(format!("These are {n} words, and the most is {WORDS}.")),
        (Some(_), _) => return Err("Give `text` or `call`, not both.".into()),
    };
    Ok((what, a.task.map(TaskId)))
}

pub(crate) struct Search {
    spec: Spec,
    task: Task,
    seen: Seen,
}

impl Search {
    pub fn new(task: Task, seen: Seen) -> Search {
        let about = "Searches what all agents of the task did: their tool calls with the results, and the facts, items and hints. Look here before \
                     you do again what another agent may have done. Calls that did not run are not in it.";
        let schema = json!({
            "type": "object",
            "properties": {
                "text": {"type": "string", "description": "Finds the steps that hold all of these words, in small or capital letters"},
                "call": {"type": "integer", "description": "Shows the call with this number, with its result"},
                "task": {"type": "integer", "description": "An earlier task that the user named, instead of this one"}
            },
            "additionalProperties": false
        });
        Search { spec: Spec::new(NAME, about, schema), task, seen }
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
        let (task, seen) = (self.task.clone(), self.seen.clone());
        blocking(move || {
            let done = wanted(job.input()).and_then(|(what, of)| {
                let view = match of.filter(|t| *t != task.id()) {
                    None => task.view().clone(),
                    Some(t) => task.earlier(t).map_err(say)?.ok_or_else(|| format!("Task {t} is none that the user named for this one."))?,
                };
                let most = overview::room(seen.window());
                let words = match what {
                    Wanted::Text(words) => find(&view, &words, most, &seen).map_err(say)?,
                    Wanted::Call(n) => open(&view, n, &seen).map_err(say)??,
                };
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

/// A step that has all of the words: a call, or else a node of the graph.
struct Hit {
    is_call: bool,
    id: i64,
    folders: Vec<PathBuf>,
}

/// What of a step is looked through. The input of a call is JSON.
const CALL: &str = "tool || E'\\n' || coalesce(path, '') || E'\\n' || input || E'\\n' || output";
const NODE: &str = "text || E'\\n' || why";

/// How a word can stand in a text whose letters from A to Z were made small, which is all that our server does: with its other letters small
/// or large, and the same as JSON writes it.
fn forms(word: &str) -> Vec<String> {
    let word = crate::clean(word);
    let mut all: Vec<String> = [word.to_lowercase(), word.to_uppercase(), word].map(|w| w.to_ascii_lowercase()).into();
    let quoted: Vec<String> = all.iter().map(|w| Value::from(w.as_str()).to_string()).map(|w| w[1..w.len() - 1].into()).collect();
    all.extend(quoted);
    all.sort();
    all.dedup();
    all
}

fn find(view: &View, words: &[String], most: usize, seen: &Seen) -> Result<Words, Error> {
    let first = forms(&words[0]);
    let (numbers, all): (Vec<i64>, Vec<String>) = (0..).zip(words).flat_map(|(n, w)| forms(w).into_iter().map(move |f| (n, f))).unzip();
    // Each word in one of its forms. The text is made small once, and not for each of them.
    let has = |text: &str| {
        format!("CROSS JOIN LATERAL (SELECT lower({text}) t OFFSET 0) x WHERE task = $1 AND (SELECT bool_and(b) FROM
                     (SELECT bool_or(strpos(t, f) > 0) b FROM unnest($2::bigint[], $3::text[]) u(n, f) GROUP BY n) a)")
    };
    let sql = format!(
        "SELECT TRUE, id, folders, at FROM goal_calls {} AND ran UNION ALL
         SELECT FALSE, id, folders, made FROM goal_nodes {} ORDER BY 4 DESC, 2 DESC",
        has(CALL), has(NODE)
    );
    let hits = view.db().look(|w| w.rows(&sql, &[&view.id().0, &numbers, &all]))?;
    let hits = hits.iter().map(|r| Hit { is_call: r.get(0), id: r.get(1), folders: paths(r, 2) });
    let mut out = Words { text: String::new(), from_others: true, folders: vec![] };
    let (mut asked, mut shown, mut more) = (HashMap::<Vec<PathBuf>, bool>::new(), 0, false);
    for hit in hits {
        // Only those that are shown are asked for, since the session counts as having read there from then on.
        if shown == SHOWN {
            more |= asked.get(&hit.folders).copied().unwrap_or_else(|| seen.has(&hit.folders));
            continue;
        }
        if !*asked.entry(hit.folders.clone()).or_insert_with(|| seen.may(&hit.folders).is_ok()) {
            continue;
        }
        let Some((line, from)) = line(view, &hit, &first)? else { continue };
        // It got a reason from elsewhere just now. Whoever searches again is asked for that too.
        if !from.iter().all(|f| hit.folders.contains(f)) {
            more |= seen.has(&from);
            continue;
        }
        if out.text.len() + line.len() + END > most && shown > 0 {
            (shown, more) = (SHOWN, true);
            continue;
        }
        out.text += &format!("\n{line}");
        shown += 1;
        hit.folders.iter().for_each(|f| if !out.folders.contains(f) { out.folders.push(f.clone()) });
    }
    let begin = if shown == 0 {
        format!("Nothing that you can see in task {} has all of these words.", view.id())
    } else {
        format!("What agents did in task {} that has these words, the newest first. It approves nothing.", view.id())
    };
    let end = if shown == 0 { "" } else { "\nGoalSearch with `call` shows a call whole, and GoalLook what has a #." };
    let more = if more { "\nMore steps have them. Look for more words to find those." } else { "" };
    out.text = format!("{begin}{}{more}{end}{}", out.text, held_back(view, seen)?);
    Ok(out)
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

/// A step in one line, with the words around the first one, and where that is from by now. Nothing if it is gone since.
fn line(view: &View, hit: &Hit, word: &[String]) -> Result<Option<(String, Vec<PathBuf>)>, Error> {
    let at = |text: &str| {
        format!("substr({text}, greatest(1, (SELECT min(p) FROM (SELECT strpos(lower({text}), f) p FROM unnest($3::text[]) f) a WHERE p > 0)
                     - {BEFORE}), {AROUND})")
    };
    let sql = if hit.is_call {
        // The worker of an item says in which session they are.
        format!("SELECT 'call ' || c.id || ' (' || tool || coalesce(', for #' || (SELECT min(item) FROM goal_claims g WHERE g.task = c.task
                     AND g.session = c.session), '') || CASE WHEN error THEN ', failed' ELSE '' END || ')', {}, folders FROM goal_calls c
                 WHERE c.task = $1 AND c.id = $2", at(CALL))
    } else {
        format!("SELECT '#' || id || ' (' || kind || ', ' || state || ')', {}, folders FROM goal_nodes WHERE task = $1 AND id = $2", at(NODE))
    };
    let found = view.db().look(|w| w.rows(&sql, &[&view.id().0, &hit.id, &word]))?;
    let one = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
    Ok(found.first().map(|r| (format!("{}: ...{}...", one(r.get(0)), one(r.get(1))), paths(r, 2))))
}

/// All of one call. `Err` says for the model why it can't have it.
fn open(view: &View, id: i64, seen: &Seen) -> Result<Result<Words, String>, Error> {
    let sql = "SELECT folders FROM goal_calls WHERE task = $1 AND id = $2 AND ran";
    let found = view.db().look(|w| w.rows(sql, &[&view.id().0, &id]))?;
    let Some(folders) = found.first().map(|r| paths(r, 0)) else {
        return Ok(Err(format!("No call with the number {id} ran in task {}. With `text`, GoalSearch finds some.", view.id())));
    };
    // Before anything of it is read.
    if seen.may(&folders).is_err() {
        return Ok(Err(format!("The call {id} comes from folders that you may not see. Only the user can change that.")));
    }
    let Some(c) = view.call(id)? else { return wrong(format!("The call {id} is gone.")) };
    let failed = if c.error { ", which failed" } else { "" };
    let text = format!(
        "Call {id} of task {}, made by {} with {}{failed}. It approves nothing.\nInput:\n    {}\nResult:\n    {}",
        view.id(), if c.by_harness { "the harness, as a check of the user," } else { "an agent" }, within(&c.tool), within(&c.input), within(&c.output)
    );
    Ok(Ok(Words { text, from_others: true, folders }))
}

/// Keeps which folders a session had to do with, also through the tools for the task. Else a call that repeats what it got from there would
/// look as if it came from the project alone, and others could find it who may not see the folder.
pub(crate) struct Marks {
    task: Task,
    seen: Seen,
    session: String,
    saved: Arc<Mutex<BTreeSet<PathBuf>>>,
}

impl Marks {
    pub fn new(task: Task, seen: Seen, session: &str) -> Marks {
        Marks { task, seen, session: crate::clean(session), saved: Arc::default() }
    }
}

impl Hooks for Marks {
    fn before_run<'a>(&'a self, call: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        // Those aren't saved.
        if matches!(call.access, Access::Own) {
            return Box::pin(async { Ok(()) });
        }
        let new: Vec<PathBuf> = {
            let saved = self.saved.lock().unwrap_or_else(PoisonError::into_inner);
            self.seen.all().into_iter().filter(|f| f != call.project && !saved.contains(f)).collect()
        };
        if new.is_empty() {
            return Box::pin(async { Ok(()) });
        }
        let (task, session, saved) = (self.task.clone(), self.session.clone(), self.saved.clone());
        Box::pin(async move {
            let save = move || {
                let names = folders(&new)?;
                let mut is_open = true;
                task.once(|w| {
                    // Nothing is saved of it then. If it goes on, this is tried again.
                    is_open = !lock(w, task.id())?.has_ended();
                    if !is_open {
                        return Ok(());
                    }
                    let sql = "INSERT INTO goal_heard(task, session, folder) SELECT $1, $2, f FROM unnest($3::text[]) f
                               WHERE NOT EXISTS(SELECT 1 FROM goal_heard WHERE task = $1 AND session = $2 AND folder = f)";
                    w.run(sql, &[&task.id().0, &session, &names]).map(|_| ())
                })?;
                if is_open {
                    saved.lock().unwrap_or_else(PoisonError::into_inner).extend(new);
                }
                Ok::<_, Error>(())
            };
            let done = tokio::task::spawn_blocking(save).await.unwrap_or_else(|_| wrong("it stopped unexpectedly"));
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
