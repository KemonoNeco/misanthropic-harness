//! Saves what the harness itself saw of the tool calls of a session, so that facts and proofs can rest on it and not on what a
//! model says.
//!
//! - **Only the hooks here write a call down**, and only [`Prover`](crate::Prover) writes one that proves something.
//! - **What may have changed a file** opens the goals again that a check or a count had proven, before it runs and after it. A
//!   command doesn't say what it changes, so each one counts, also one that only looks.
//! - **A file counts as read** if the agent got all of it, in one call or in several of the same session, and it was the same
//!   before and after each.

use crate::forbids::sum;
use crate::graph::{change, folders, paths, Said};
use crate::tools::{folder_of, named};
use crate::{clean, lock, mark, Call, Error, NodeId, State, Task, TaskId, View, Words};
use futures::future::BoxFuture;
use misan_database::{Row, Work};
use misan_harness::plugin::{Called, Hooks, Look, Onlooker, Then};
use misan_harness::settings::{display, Settings};
use misan_harness::tools::{picture, Access};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Instant;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// Bytes kept from the start of a long text, and as many from its end.
const KEEP: usize = 10_000;
/// Read shows no larger file.
const LARGEST: u64 = 64 * 1024 * 1024;
/// Read cuts longer lines, in bytes.
const LINE: usize = 2000;
/// Calls whose end nobody saw, such as after a stop, are forgotten beyond this many.
const OPEN: usize = 1000;

#[derive(Clone, Copy, PartialEq)]
enum Does {
    /// Only something in the harness, so it shows nothing.
    Own,
    Looks,
    /// Shows a file to the agent.
    Reads,
    MayChange,
}

/// A call that is about to run.
struct Begun {
    agent: u64,
    tool: String,
    input: Value,
    does: Does,
    path: Option<PathBuf>,
    /// Of the file, before it is read.
    sum: Option<String>,
    /// What it changes, which can be the files of a task in another folder.
    files: Vec<PathBuf>,
    since: Instant,
}

/// A call that the harness makes for a proof. It saves that itself.
struct Check {
    agent: u64,
    tool: String,
    input: Value,
    /// Another one like it is not of the harness then.
    has_begun: bool,
}

#[derive(Default)]
struct Now {
    begun: Vec<Begun>,
    checks: Vec<Check>,
    folders: BTreeSet<PathBuf>,
    others: bool,
    /// All that the session named to change so far.
    touched: BTreeSet<PathBuf>,
}

/// What one session does for its task.
pub(crate) struct Seen {
    pub task: Task,
    pub session: String,
    pub settings: Arc<Settings>,
    /// The folder of the task.
    project: PathBuf,
    now: Mutex<Now>,
    /// Files may have changed and that isn't saved yet.
    owed: AtomicBool,
    /// Those that only judge. What they read is no work for the task.
    judges: Onlooker,
}

/// How a saved call reads.
pub(crate) struct Saved<'a> {
    pub mark: &'a str,
    pub tool: &'a str,
    pub input: &'a str,
    pub output: &'a str,
    pub error: bool,
    pub ran: bool,
    pub inner: bool,
    /// The goal that it is a check of, if the harness made it, and the number of changes when it began.
    pub check: Option<(NodeId, i64)>,
    pub path: Option<&'a str>,
    /// The checksum of the file with what the agent saw of it.
    pub read: Option<(&'a str, Part)>,
    pub from_others: bool,
    pub folders: &'a [String],
    /// When it began, if somebody saw that.
    pub since: Option<Instant>,
}

/// Which lines of a file an agent saw, and whether they go to its end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Part {
    first: i64,
    last: i64,
    is_end: bool,
}

const WHOLE: Part = Part { first: 1, last: 0, is_end: true };

/// What Read showed of a file, by its answer. Nothing if a line was cut or it can't be told.
fn part(output: &str, input: &Value, bytes: &[u8]) -> Option<Part> {
    if input.get("pages").is_some_and(|p| !p.is_null()) {
        return None;
    }
    if picture::format(bytes).is_some() || output.starts_with("[The file is empty.]") {
        return Some(WHOLE);
    }
    // A line of the file can end in the same words. In what is no plain text, that can't be told.
    let has_long = || bytes.split(|b| *b == b'\n').any(|l| l.len() > LINE) || std::str::from_utf8(bytes).is_err();
    if output.lines().any(|l| l.ends_with(" [line cut]")) && has_long() {
        return None;
    }
    // Each line of the file has its number in front, so a line without one is by the harness.
    let mut numbers = output.lines().filter_map(|l| l.split_once('\t')?.0.parse::<i64>().ok());
    let first = numbers.next()?;
    let last = numbers.next_back().unwrap_or(first);
    let is_end = !output.lines().last().is_some_and(|l| l.starts_with("[More lines follow."));
    Some(Part { first, last, is_end })
}

/// Whether these parts together are the whole file.
fn is_whole(mut parts: Vec<Part>) -> bool {
    parts.sort_by_key(|p| p.first);
    let mut to = 0;
    for p in parts.into_iter().filter(|p| p.first > 0) {
        if p.first > to + 1 {
            return false;
        }
        if p.is_end {
            return true;
        }
        to = to.max(p.last);
    }
    false
}

/// The text with its middle left out, if it is long. That is said there.
pub(crate) fn shorter(text: &str) -> String {
    if text.len() <= 2 * KEEP {
        return clean(text);
    }
    let (start, end) = (&text[..text.floor_char_boundary(KEEP)], &text[text.ceil_char_boundary(text.len() - KEEP)..]);
    let left = text.len() - start.len() - end.len();
    clean(&format!("{start}\n[{left} bytes left out here. The history of the session has them.]\n{end}"))
}

/// The same value without keys. Each text is looked at by itself, since JSON puts a line break and the word after it together.
fn without_keys(settings: &Settings, v: &Value) -> Value {
    match v {
        Value::String(s) => settings.for_saving(s).into(),
        Value::Array(a) => a.iter().map(|v| without_keys(settings, v)).collect(),
        Value::Object(o) => {
            let one = |(k, v): (&String, &Value)| (settings.for_saving(k), without_keys(settings, v));
            o.iter().map(one).collect::<serde_json::Map<_, _>>().into()
        }
        v => v.clone(),
    }
}

/// How the task calls a file: from the project folder if it lies in there.
pub(crate) fn name_of(project: &Path, path: &Path) -> String {
    let below = path.strip_prefix(project).ok().filter(|p| !p.as_os_str().is_empty());
    clean(&display(below.unwrap_or(path)))
}

impl Saved<'_> {
    /// Adds it, and gives its number. Said again under the same mark, it adds nothing.
    pub fn insert(&self, w: &mut Work, task: &Task, session: &str) -> Result<i64, Error> {
        let (sum, part) = self.read.unzip();
        let mut whole = false;
        if let (Some(sum), Some(part), Some(path)) = (sum, part, self.path) {
            let sql = "SELECT from_line, to_line, to_end FROM goal_calls
                       WHERE task = $1 AND session = $2 AND path = $3 AND part_hash = $4 AND from_line IS NOT NULL";
            let before = w.rows(sql, &[&task.id().0, &session, &path, &sum])?;
            let before = before.iter().map(|r| Part { first: r.get(0), last: r.get(1), is_end: r.get(2) });
            whole = is_whole(before.chain([part]).collect());
        }
        let sql = "INSERT INTO goal_calls(task, by, node, session, tool, input, output, error, ran, inner_call, by_harness, from_others,
                       folders, path, hash, changes, part_hash, from_line, to_line, to_end, took, done)
                   VALUES($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21,
                       (SELECT t.changes - t.by_checks FROM goal_tasks t WHERE t.id = $1))
                   ON CONFLICT (task, by) DO UPDATE SET by = excluded.by RETURNING id";
        let (goal, changes) = self.check.map(|(g, c)| (g.0, c)).unzip();
        let (first, last, is_end) = (part.map(|p| p.first), part.map(|p| p.last), part.map(|p| p.is_end));
        let took = self.since.map(|s| s.elapsed().as_millis() as i64);
        let added = w.rows(sql, &[
            &task.id().0, &self.mark, &goal, &session, &self.tool, &self.input, &self.output, &self.error, &self.ran, &self.inner,
            &self.check.is_some(), &self.from_others, &self.folders, &self.path, &sum.filter(|_| whole), &changes, &sum, &first, &last, &is_end, &took,
        ])?;
        Ok(added[0].get(0))
    }
}

/// The other tasks that somebody may still work on in one of these folders, or in one above or below it, or that one of these files is in.
pub(crate) fn beside(task: &Task, folders: &[&Path], files: &[PathBuf]) -> Result<Vec<Task>, Error> {
    let sql = "SELECT id, project FROM goal_tasks WHERE id <> $1 AND state IN ('waiting', 'running', 'paused') ORDER BY id";
    let rows = task.db().look(|w| w.rows(sql, &[&task.id().0]))?;
    let is_here = |r: &&Row| {
        let given = PathBuf::from(r.get::<_, &str>(1));
        let there = given.canonicalize().unwrap_or(given);
        folders.iter().any(|p| there.starts_with(p) || p.starts_with(&there)) || files.iter().any(|f| f.starts_with(&there))
    };
    Ok(rows.iter().filter(is_here).map(|r| Task::new(View::new(task.db(), TaskId(r.get(0))), task.who())).collect())
}

/// Does this to each of these tasks that has not ended. Each in a step of its own, so that two sessions never wait for each other in a circle.
pub(crate) fn tell(task: &Task, others: Vec<Task>, why: &str, step: fn(&mut Work, &Task, &str) -> Result<(), Error>) -> Result<(), Error> {
    for other in others {
        let why = format!("{why} It was for task {}.", task.id());
        other.once(|w| if lock(w, other.id())?.has_ended() { Ok(()) } else { step(w, &other, &why) })?;
    }
    Ok(())
}

/// Notes that files may have changed. What a check or a count had shown before is open again.
pub(crate) fn changed(w: &mut Work, task: &Task, why: &str) -> Result<(), Error> {
    count_change(w, task, why, false, None)
}

/// The same for a change by a check of the harness, which leaves the goal open or proven that it is for.
pub(crate) fn changed_by_check(w: &mut Work, task: &Task, why: &str, of: Option<NodeId>) -> Result<(), Error> {
    count_change(w, task, why, true, of)
}

fn count_change(w: &mut Work, task: &Task, why: &str, by_check: bool, of: Option<NodeId>) -> Result<(), Error> {
    let sql = "UPDATE goal_tasks SET changes = changes + 1, by_checks = by_checks + $2::boolean::int WHERE id = $1";
    w.run(sql, &[&task.id().0, &by_check])?;
    // What the user looked at stays their word, unless a part of it is open again.
    let sql = "WITH stays AS (
                   SELECT p.node FROM goal_proofs p CROSS JOIN LATERAL (
                       SELECT r.who, r.passed FROM goal_results r WHERE r.task = p.task AND r.proof = p.id AND r.who IN ('user', 'fact')
                       ORDER BY r.id DESC LIMIT 1) r
                   WHERE p.task = $1 AND p.kind IN ('look', 'judged') AND r.who = 'user' AND r.passed),
               moves AS (
                   SELECT id FROM goal_nodes WHERE task = $1 AND kind IN ('goal', 'criterion') AND state <> 'dropped'
                       AND id IS DISTINCT FROM $2 AND id NOT IN (SELECT node FROM stays))
               SELECT n.id FROM goal_nodes n WHERE n.task = $1 AND n.state = 'proven' AND (n.id IN (SELECT id FROM moves) OR EXISTS(
                   SELECT 1 FROM goal_links l JOIN moves m ON m.id = l.from_id WHERE l.task = $1 AND l.to_id = n.id AND l.what = 'part_of'))
               ORDER BY n.id";
    for r in w.rows(sql, &[&task.id().0, &of.map(|n| n.0)])? {
        change(w, task, NodeId(r.get(0)), State::Open, &Said::plain(why))?;
    }
    Ok(())
}

impl Seen {
    /// A session that goes on is still known by what was saved of it.
    pub fn new(task: Task, session: &str, settings: Arc<Settings>, project: &Path, judges: Onlooker) -> Result<Seen, Error> {
        let sql = "SELECT coalesce(bool_or(from_others), FALSE), ARRAY(SELECT DISTINCT f FROM goal_calls c, unnest(c.folders) f
                       WHERE c.task = $1 AND c.session = $2) FROM goal_calls WHERE task = $1 AND session = $2";
        let rows = task.db().look(|w| w.rows(sql, &[&task.id().0, &session]))?;
        let mut now = Now { others: rows[0].get(0), folders: paths(&rows[0], 1).into_iter().collect(), ..Now::default() };
        now.folders.insert(settings.project().to_path_buf());
        Ok(Seen { task, session: session.into(), settings, project: project.into(), now: Mutex::new(now), owed: AtomicBool::new(false), judges })
    }

    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the session may have heard others, and the folders that it had to do with.
    pub fn heard(&self) -> Result<(bool, Vec<String>), Error> {
        let now = self.now();
        Ok((now.others, folders(&now.folders.iter().cloned().collect::<Vec<_>>())?))
    }

    /// It knows this, wherever it has it from.
    pub fn hears(&self, words: &Words) {
        let mut now = self.now();
        now.others |= words.from_others;
        now.folders.extend(words.folders.iter().cloned());
    }

    /// The same with what the session got by the tools for the task, such as a step of another worker. It can be repeated anywhere, also in
    /// what a check says. It looks into the database.
    pub fn heard_of_all(&self) -> Result<(bool, Vec<String>), Error> {
        let sql = "SELECT DISTINCT folder FROM goal_heard WHERE task = $1 AND session = $2";
        let rows = self.task.db().look(|w| w.rows(sql, &[&self.task.id().0, &self.session]))?;
        self.now().folders.extend(rows.iter().map(|r| PathBuf::from(r.get::<_, &str>(0))));
        self.heard()
    }

    /// The harness is about to make this call for a proof.
    pub fn expects(&self, agent: u64, tool: &str, input: &Value) {
        self.now().checks.push(Check { agent, tool: tool.into(), input: input.clone(), has_begun: false });
    }

    /// The turn was stopped while the last one of this agent ran, so nobody will hear of its end, nor what it changed until then.
    pub fn forgets(self: &Arc<Seen>, agent: u64) {
        let mut now = self.now();
        let at = now.checks.iter().rposition(|c| c.agent == agent);
        if !at.is_some_and(|i| now.checks.remove(i).has_begun) {
            return;
        }
        drop(now);
        self.owes();
        // Soon, since this may be the end of the session. If it fails, it is still owed.
        if let Ok(now) = tokio::runtime::Handle::try_current() {
            let seen = self.clone();
            now.spawn_blocking(move || seen.settle());
        }
    }

    /// Something may have changed files, and that could not be saved. The next look for a proof does it first.
    pub fn owes(&self) {
        self.owed.store(true, Ordering::SeqCst);
    }

    /// The other tasks that somebody may still work on in the folder of this one, or in one above or below it, or where these files are.
    pub fn beside(&self, files: &[PathBuf]) -> Result<Vec<Task>, Error> {
        beside(&self.task, &[&self.project, self.settings.project()], files)
    }

    /// A check of this task changed files, and its own goals know it already.
    pub fn check_changed(&self, why: &str) -> Result<(), Error> {
        let told = tell(&self.task, self.beside(&[])?, why, |w, task, why| changed_by_check(w, task, why, None));
        if told.is_err() {
            self.owes();
        }
        told
    }

    /// Saves that files may have changed, if that is still to be done. No proof can be looked for before.
    pub fn settle(&self) -> Result<(), Error> {
        if self.owed.load(Ordering::SeqCst) {
            let files: Vec<_> = self.now().touched.iter().cloned().collect();
            self.note_change("A call may have changed files, and that could not be saved at once.", &files)?;
        }
        Ok(())
    }

    fn note_change(&self, why: &str, files: &[PathBuf]) -> Result<(), Error> {
        self.owed.store(true, Ordering::SeqCst);
        self.task.once(|w| if lock(w, self.task.id())?.has_ended() { Ok(()) } else { changed(w, &self.task, why) })?;
        tell(&self.task, self.beside(files)?, why, changed)?;
        self.owed.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn save(&self, begun: Option<Begun>, tool: &str, input: &Value, output: &str, project: &Path, how: How) -> Result<(), Error> {
        let How { error, ran, inner } = how;
        // One that nobody saw begin could be anything.
        let does = begun.as_ref().map_or(Does::MayChange, |b| b.does);
        let path = begun.as_ref().and_then(|b| b.path.as_deref());
        // An inner call's output did not reach the model.
        let read = begun.as_ref().filter(|b| b.does == Does::Reads && ran && !error && !inner).and_then(|b| {
            let (path, before) = (b.path.as_deref()?, b.sum.as_deref()?);
            let bytes = std::fs::read(path).ok()?;
            let part = part(output, input, &bytes)?;
            sum(path).is_ok_and(|now| now == before).then_some((before, part))
        });
        let (mark, name) = (mark()?, path.map(|p| name_of(project, p)));
        let input = shorter(&without_keys(&self.settings, input).to_string());
        let output = shorter(&self.settings.for_saving(output));
        let (from_others, folders) = self.heard_of_all()?;
        let tool = &clean(tool);
        let (path, mark, input, output, folders) = (name.as_deref(), &mark, &input, &output, &folders);
        let call = Saved { mark, tool, input, output, error, ran, inner, check: None, path, read, from_others, folders, since: begun.as_ref().map(|b| b.since) };
        let changes = ran && does == Does::MayChange;
        if changes {
            self.owed.store(true, Ordering::SeqCst);
        }
        self.task.once(|w| {
            // Nothing of a task that has ended can change, and nothing will rest on it.
            if lock(w, self.task.id())?.has_ended() {
                return Ok(());
            }
            if changes {
                changed(w, &self.task, &opened(tool))?;
            }
            call.insert(w, &self.task, &self.session).map(|_| ())
        })?;
        if changes {
            let files = begun.as_ref().map_or(&[][..], |b| &b.files);
            tell(&self.task, self.beside(files)?, &opened(tool), changed)?;
            self.owed.store(false, Ordering::SeqCst);
        }
        Ok(())
    }
}

/// Why a goal is open again.
fn opened(tool: &str) -> String {
    format!("Files may have changed since it was proven, by a {tool} call.")
}

/// The tools that show a file with its lines: the one of the harness, and that in a container, which shows them in the same form.
pub(crate) const READS: [&str; 2] = ["Read", "ContainerRead"];

/// How a call went.
struct How {
    error: bool,
    ran: bool,
    inner: bool,
}

/// Puts the calls of all agents of a session down.
pub(crate) struct Sees(pub Arc<Seen>);

impl Hooks for Sees {
    fn before_run<'a>(&'a self, call: &'a Look<'a>) -> BoxFuture<'a, Result<(), String>> {
        let is_this = |c: &&mut Check| !c.has_begun && c.agent == call.agent.id && c.tool == call.tool && c.input == *call.input;
        let does = match call.access {
            Access::Own => Does::Own,
            Access::Read(_) if READS.contains(&call.tool) => Does::Reads,
            Access::Read(_) | Access::Web(_) => Does::Looks,
            _ => Does::MayChange,
        };
        let real = call.access.paths();
        let path = real.first().filter(|_| does == Does::Reads || matches!(call.access, Access::Change(_))).cloned();
        let folders: Vec<PathBuf> = match call.access {
            Access::Shell(c) => named(c, call.project),
            _ => real.iter().map(|p| folder_of(p)).collect(),
        };
        let files = match call.access {
            // The folders that its text names. It may change something there.
            Access::Shell(_) => folders.clone(),
            Access::Change(_) | Access::Within(_) => real.to_vec(),
            _ => vec![],
        };
        // It reads for its judgement, which then knows these folders. No number comes nearer by it, and no fact can rest on it.
        if self.0.judges.is_one(call.agent) {
            self.0.now().folders.extend(folders);
            return Box::pin(async { Ok(()) });
        }
        {
            let mut now = self.0.now();
            if let Some(c) = now.checks.iter_mut().find(is_this) {
                c.has_begun = true;
                // The agent hears what it says.
                now.folders.extend(folders);
                return Box::pin(async { Ok(()) });
            }
            // This agent does something else, so what is left was cut off by a stop, and no word of its end will come.
            now.checks.retain(|c| c.agent != call.agent.id);
            now.others |= call.leaves || matches!(call.access, Access::Web(_) | Access::Outside);
            now.folders.extend(folders);
            now.touched.extend(files.iter().cloned());
        }
        let mut begun = Begun { agent: call.agent.id, tool: call.tool.into(), input: call.input.clone(), does, path, sum: None, files, since: Instant::now() };
        let seen = self.0.clone();
        Box::pin(async move {
            let look = move || {
                match does {
                    // Said first, so that no goal stands as proven while it runs, or after a crash.
                    Does::MayChange => {
                        let said = seen.note_change(&opened(&begun.tool), &begun.files);
                        said.map_err(|e| format!("It can't be saved that it may change files: {e}"))?;
                    }
                    Does::Reads => begun.sum = begun.path.as_deref().filter(|p| is_readable(p)).and_then(|p| sum(p).ok()),
                    Does::Own | Does::Looks => {}
                }
                let mut now = seen.now();
                if now.begun.len() >= OPEN {
                    now.begun.remove(0);
                }
                now.begun.push(begun);
                Ok(())
            };
            tokio::task::spawn_blocking(look).await.map_err(|_| "The look before the call stopped unexpectedly.")?
        })
    }

    fn after_call<'a>(&'a self, call: &'a Called<'a>) -> BoxFuture<'a, Then> {
        if self.0.judges.is_one(call.agent) {
            return Box::pin(async { Then::GoOn });
        }
        let begun = {
            let mut now = self.0.now();
            let is_check = |c: &Check| c.agent == call.agent.id && c.tool == call.tool && c.input == *call.input;
            if let Some(i) = now.checks.iter().position(is_check).filter(|_| call.inner) {
                now.checks.remove(i);
                return Box::pin(async { Then::GoOn });
            }
            // The last one, since the end of an earlier one may never have come.
            let is_this = |b: &Begun| b.agent == call.agent.id && b.tool == call.tool && b.input == *call.input;
            let at = now.begun.iter().rposition(is_this);
            at.map(|i| now.begun.remove(i))
        };
        // The tools for the task say what they did in the graph.
        if begun.as_ref().is_some_and(|b| b.does == Does::Own) || (!call.ran && call.tool.starts_with("Goal")) {
            return Box::pin(async { Then::GoOn });
        }
        let (seen, tool, input, output) = (self.0.clone(), call.tool.to_string(), call.input.clone(), call.output.to_string());
        let (project, how) = (call.project.to_path_buf(), How { error: call.error, ran: call.ran, inner: call.inner });
        Box::pin(async move {
            let name = tool.clone();
            let save = move || seen.save(begun, &tool, &input, &output, &project, how).map_err(|e| e.to_string());
            let done = tokio::task::spawn_blocking(save).await.unwrap_or_else(|_| Err("it stopped unexpectedly".into()));
            let Err(e) = done else { return Then::GoOn };
            Then::Note(format!("The {name} call was not saved for the task, so no fact can rest on it: {e}"))
        })
    }

    /// A goal would stay proven though its files change.
    fn required(&self) -> bool {
        true
    }

    /// A large file takes a while, and so does a database that has to be reached again.
    fn time_limit(&self) -> Duration {
        Duration::from_secs(60)
    }
}

/// Reading a pipe would wait for whoever writes to it.
fn is_readable(path: &Path) -> bool {
    path.metadata().is_ok_and(|m| m.is_file() && m.len() <= LARGEST)
}

impl View {
    /// The folders that this session had to do with, by its calls and by what its tools for the task gave it.
    pub(crate) fn read_in(&self, session: &str) -> Result<Vec<PathBuf>, Error> {
        let sql = "SELECT unnest(folders) FROM goal_calls WHERE task = $1 AND session = $2
                   UNION SELECT folder FROM goal_heard WHERE task = $1 AND session = $2";
        Ok(self.db().look(|w| w.rows(sql, &[&self.id().0, &session]))?.iter().map(|r| PathBuf::from(r.get::<_, String>(0))).collect())
    }

    /// The calls of this task that were saved after the one with this number, the oldest first.
    pub fn calls(&self, after: i64) -> Result<Vec<Call>, Error> {
        self.calls_where("id > $2", &after)
    }

    /// One of them, also if it did not run.
    pub fn call(&self, id: i64) -> Result<Option<Call>, Error> {
        Ok(self.calls_where("id = $2", &id)?.pop())
    }

    /// Those of these numbers that are in this task, the oldest first.
    pub fn calls_of(&self, ids: &[i64]) -> Result<Vec<Call>, Error> {
        self.calls_where("id = ANY($2)", &ids)
    }

    fn calls_where(&self, which: &str, id: &(dyn misan_database::ToSql + Sync)) -> Result<Vec<Call>, Error> {
        let sql = format!("SELECT id, session, tool, input, output, error, ran, inner_call, by_harness, node, path, from_others, folders, at
                           FROM goal_calls WHERE task = $1 AND {which} ORDER BY id");
        let call = |r: &Row| Call {
            id: r.get(0),
            session: r.get(1),
            tool: r.get(2),
            input: r.get(3),
            output: r.get(4),
            error: r.get(5),
            ran: r.get(6),
            inner: r.get(7),
            by_harness: r.get(8),
            goal: r.get::<_, Option<i64>>(9).map(NodeId),
            path: r.get(10),
            from_others: r.get(11),
            folders: paths(r, 12),
            at: r.get(13),
        };
        Ok(self.db().look(|w| w.rows(&sql, &[&self.id().0, id]))?.iter().map(call).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn what_was_seen_of_a_file_is_told_by_the_answer() {
        let of = |out: &str, file: &str| part(out, &json!({}), file.as_bytes()).map(|p| (p.first, p.last, p.is_end));
        assert_eq!(of("1\ta\n2\tb\n", "a\nb\n"), Some((1, 2, true)));
        assert_eq!(of("3\tc\n[More lines follow. Go on from offset 4.]\n", "x"), Some((3, 3, false)));
        assert_eq!(of("[The file has only 2 lines.]", "a\nb\n"), None);
        // The words of the harness in the file itself are no words of the harness.
        assert_eq!(of("1\ta [line cut]\n2\t[More lines follow. Go on from offset 9.]\n", "short"), Some((1, 2, true)));
        assert_eq!(of("1\taaa [line cut]\n", &"a".repeat(LINE + 1)), None);
        assert_eq!(part("1\ta\n", &json!({"pages": "1"}), b"%PDF-"), None);
        let p = |first, last, is_end| Part { first, last, is_end };
        assert!(is_whole(vec![p(4, 9, true), p(1, 3, false)]) && is_whole(vec![WHOLE]) && is_whole(vec![p(1, 5, false), p(2, 3, false), p(6, 6, true)]));
        assert!(!is_whole(vec![p(5, 9, true), p(1, 3, false)]) && !is_whole(vec![p(1, 9, false)]) && !is_whole(vec![]));
    }

    #[test]
    fn long_texts_lose_their_middle_and_say_so() {
        let text = "\u{4e2d}".repeat(10_000);
        let short = shorter(&text);
        assert!(short.len() < 2 * KEEP + 100 && short.contains("bytes left out"));
        assert_eq!(shorter("a\0b"), "a\u{fffd}b");
    }
}
