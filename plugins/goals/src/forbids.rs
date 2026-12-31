//! What the user forbids for a task, such as "Don't touch src/api". An agent finds it in their words, and it becomes a deny rule.
//!
//! - It holds at once, since it can only restrict: from the start in each new session ([`Held::register`]), and from the next change on
//!   in one that runs already. If the words are not the user's, it is only a suggestion.
//! - Only the user drops it ([`Task::drop_limit`]), and no agent brings it back then.
//! - A command that seems to change such a file by its text is put to the user, whatever they allowed for commands. But a command doesn't
//!   say all that it changes. So the files are compared afterwards too ([`Task::look_over`]).

use crate::graph::{paths, Said};
use crate::claims::may_write;
use crate::frozen::in_one_line;
use crate::meter::short;
use crate::{clean, lock_graph, note, wrong, Call, Claim, Error, Limit, LimitState, Task, View, Words};
use misan_database::{Row, Work};
use misan_harness::effects::{changed_files, goes_to};
use misan_harness::plugin::{Look, Registry};
use misan_harness::settings::{as_rule, display};
use misan_harness::tools::{Access, Paths};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;
use std::sync::{Arc, Mutex, PoisonError};

/// The most that a task can have, so that no agent fills it with them.
const MOST: i64 = 50;
/// The most files below one that are compared.
pub(crate) const FILES: usize = 100_000;
/// The most changes that are named in the event for the user.
const NAMED: usize = 100;
/// Bytes of a command that is named to them.
const COMMAND: usize = 300;
/// Stands in place of a checksum, which begins with 64 signs.
pub(crate) const UNREAD: &str = "unread";
pub(crate) const TOO_MANY: &str = "too many";

/// The path of a limit as it is kept, and its rule. Within the project it counts from there, so it also holds in a copy of the project.
pub(crate) fn place(project: &Path, given: &str) -> Result<(String, String), String> {
    let given = given.trim();
    if given.is_empty() || given.chars().any(char::is_control) {
        return Err("Say in `path` which file or folder nobody may change.".into());
    }
    let home = given.strip_prefix("~/").and_then(|rest| Some(display(&std::env::home_dir()?.join(rest))));
    let real = Paths::of(project, [home.as_deref().unwrap_or(given)])?.real().first().cloned().unwrap_or_default();
    if given.contains(['*', '?', '[', '{']) && !real.exists() {
        return Err(format!("There is no {given}. Name one file or folder that is there, without a pattern. For several, make a call for each."));
    }
    if real.to_str().is_none() {
        return Err(format!("The name {given} can't be kept."));
    }
    // A slash in front of a path in a rule stands for the project folder, and two for the root.
    Ok(match real.strip_prefix(project) {
        Ok(p) if p.as_os_str().is_empty() => (".".into(), "Edit(/**)".into()),
        // Whole paths in a rule begin with a slash only outside Windows, but this one always counts from the project.
        Ok(p) => (display(p), format!("Edit(/{}/**)", as_rule(p).trim_start_matches('/'))),
        Err(_) if real.parent().is_none() => (display(&real), format!("Edit({}**)", as_rule(&real))),
        Err(_) => (display(&real), format!("Edit({}/**)", as_rule(&real))),
    })
}

/// A word of a text, in small letters.
struct Word {
    text: String,
    /// A path goes on behind it, as behind `src` in `src/api`.
    goes_on: bool,
    /// A part of the sentence ends behind it, with a comma, a full stop or the like.
    ends: bool,
}

fn words(text: &str) -> Vec<Word> {
    let mut found = vec![];
    let mut left = text;
    while let Some(start) = left.find(char::is_alphanumeric) {
        let word = &left[start..];
        let end = word.find(|c: char| !c.is_alphanumeric()).unwrap_or(word.len());
        left = &word[end..];
        let mut next = left.chars();
        let slash = matches!(next.next(), Some('/' | '\\'));
        let goes_on = slash && next.next().is_some_and(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-'));
        // The dot in `notes.md` ends nothing.
        let gap = &left[..left.find(char::is_alphanumeric).unwrap_or(left.len())];
        let stops = |(at, c): (usize, char)| match c {
            '.' | '-' => gap[at + 1..].chars().next().is_none_or(char::is_whitespace),
            c => ",;:!?()\n\u{2013}\u{2014}".contains(c),
        };
        found.push(Word { text: word[..end].to_lowercase(), goes_on, ends: left.len() == gap.len() || gap.char_indices().any(stops) });
    }
    found
}

/// What the words of an agent about a limit are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Quote {
    /// The user's, and they name the path.
    Names,
    /// The user's, but about something else as far as can be told.
    Else,
    /// The user's, and they name the path as the one thing that may be changed, as in "change nothing but notes.md".
    May,
    /// Not the user's.
    Not,
}

/// Whether one of these texts of the user has the words of the quote in a row, and whether they name one of these parts of a path there.
/// Case and signs don't count.
pub(crate) fn quote<'a>(quote: &str, parts: &[String], texts: impl Iterator<Item = &'a str>) -> Quote {
    let plain = |t: &str| words(t).into_iter().map(|w| w.text).collect::<Vec<_>>();
    let (quote, parts) = (plain(quote), parts.iter().map(|p| plain(p)).filter(|p| !p.is_empty()).collect::<Vec<_>>());
    let (mut found, mut is_free) = (Quote::Not, false);
    for text in texts.filter(|_| !quote.is_empty()) {
        let text = words(text);
        for (from, said) in text.windows(quote.len()).enumerate().filter(|(_, said)| said.iter().map(|w| &w.text).eq(&quote)) {
            // Who names `src/api` doesn't mean all of `src`.
            let named = |p: &Vec<String>| {
                let is_it = |w: &[Word]| w.iter().map(|w| &w.text).eq(p) && !w[p.len() - 1].goes_on;
                said.windows(p.len()).enumerate().filter(|(_, w)| is_it(w)).map(|(at, _)| (from + at, from + at + p.len())).collect::<Vec<_>>()
            };
            let (free, held): (Vec<_>, Vec<_>) = parts.iter().flat_map(named).partition(|(at, end)| is_let(&text, *at, *end, &parts));
            if !held.is_empty() {
                return Quote::Names;
            }
            is_free |= !free.is_empty();
            found = Quote::Else;
        }
    }
    if is_free { Quote::May } else { found }
}

/// Whether the words around this name, from `at` to `end`, let it be changed, such as "change nothing but notes.md" or "write only to notes.md".
/// Only if they can hardly mean anything else, since a limit that the user did set would else not hold: all of it is one part of a sentence,
/// and no more is said of the name behind it. `parts` can stand between, as the folder that a file is in.
fn is_let(text: &[Word], at: usize, end: usize, parts: &[Vec<String>]) -> bool {
    let is = |w: &Word, all: &[&str]| all.contains(&w.text.as_str());
    let is_part = |w: &Word| parts.iter().flatten().any(|p| *p == w.text);
    let more = text[end..].iter().take_while(|w| is_part(w)).count();
    if !text[end + more - 1].ends {
        return false;
    }
    let is_between = |w: &&Word| is_part(w) || is(w, &["the", "a", "file", "folder", "in", "to", "from", "of", "than"]);
    let between = text[..at].iter().rev().take_while(is_between).count();
    // What belongs to it without a comma or a full stop, the nearest first.
    let mut before = text[..at].iter().rev().take_while(|w| !w.ends);
    let Some(last) = before.nth(between) else { return false };
    let before: Vec<_> = before.take(8).collect();
    let has_no = before.iter().any(|w| is(w, &["nothing", "no", "not", "never", "nobody", "don"]));
    if is(last, &["but", "except", "besides", "apart", "aside", "other", "outside"]) {
        // Right behind what may not be changed, since "but" can also begin something new.
        return has_no && before.first().is_some_and(|w| is(w, &["nothing", "anything", "else", "file", "files", "folder", "folders"]));
    }
    is(last, &["only"]) && !has_no && before.first().is_some_and(|w| is(w, &["change", "edit", "write", "modify", "touch", "create"]))
}

/// By what the user can have named this path: each folder on the way to it from the project, since it lies in that, and its last part, also
/// without the ending. `given` is how the agent wrote it, which can be the name of a link.
pub(crate) fn parts(project: &Path, given: &str, path: &str) -> Vec<String> {
    let (kept, given) = (project.join(path), Path::new(given.trim()));
    let last = |p: &Path| p.file_name().map(PathBuf::from).unwrap_or_default();
    let from_root = |p: &Path| p.strip_prefix(project).map_or_else(|_| last(p), Path::to_path_buf);
    let ways = [from_root(&kept), if given.is_absolute() { from_root(given) } else { given.into() }];
    let ends = [kept.as_path(), given].map(|p| p.file_stem().map(PathBuf::from).unwrap_or_default());
    let whole = if path == "." { project.file_name().map(|n| n.to_string_lossy().into_owned()) } else { None };
    let on_the_way = ways.iter().chain(&ends).flat_map(|p| p.iter()).map(|p| p.to_string_lossy().into_owned());
    on_the_way.chain(whole).collect()
}

fn hex(sum: impl AsRef<[u8]>) -> String {
    sum.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// The SHA-256 of a text as it is kept.
pub(crate) fn sum_of(text: &str) -> String {
    hex(Sha256::digest(clean(text)))
}

/// The SHA-256 of a file.
pub(crate) fn sum(path: &Path) -> io::Result<String> {
    sum_until(path, None)
}

/// The same, with an error if it isn't done by then.
pub(crate) fn sum_until(path: &Path, until: Option<Instant>) -> io::Result<String> {
    let (mut file, mut all, mut part) = (std::fs::File::open(path)?, Sha256::new(), vec![0; 64 * 1024]);
    loop {
        match file.read(&mut part)? {
            0 => return Ok(hex(all.finalize())),
            _ if until.is_some_and(|u| Instant::now() > u) => return Err(io::ErrorKind::TimedOut.into()),
            n => all.update(&part[..n]),
        }
    }
}

/// The same, and who may run it: a test that can't be started is no test any more, though it still says the same.
pub(crate) fn sum_and_mode(path: &Path) -> io::Result<String> {
    let sum = sum(path)?;
    #[cfg(unix)]
    {
        let mode = std::os::unix::fs::PermissionsExt::mode(&path.metadata()?.permissions()) & 0o111;
        Ok(format!("{sum} {mode:o}"))
    }
    #[cfg(not(unix))]
    Ok(sum)
}

/// The checksum of each file at or below a path, by its path from there, which is empty for the path itself. A link is not followed, and
/// what it says counts. What can't be read is in it as [`UNREAD`].
pub(crate) fn sums(root: &Path) -> BTreeMap<String, String> {
    sums_and_links(root).0
}

/// The same, with the links that it met.
pub(crate) fn sums_and_links(root: &Path) -> (BTreeMap<String, String>, Vec<PathBuf>) {
    let (mut found, mut left, mut links) = (BTreeMap::new(), vec![root.to_path_buf()], vec![]);
    // A link on the way to it would show other files.
    if let Ok(other) = root.canonicalize().map_err(drop).and_then(|r| if r == root { Err(()) } else { Ok(r) }) {
        found.insert(String::new(), format!("leads to {}", clean(&display(&other))));
    }
    while let Some(at) = left.pop() {
        let name = clean(&display(at.strip_prefix(root).unwrap_or(&at)));
        let unread = |name: &String, found: &mut BTreeMap<_, _>| drop(found.insert(name.clone(), UNREAD.into()));
        match at.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => unread(&name, &mut found),
            Ok(m) if m.is_dir() => match std::fs::read_dir(&at) {
                Ok(list) => list.for_each(|e| match e {
                    Ok(e) => left.push(e.path()),
                    Err(_) => unread(&name, &mut found),
                }),
                Err(_) => unread(&name, &mut found),
            },
            Ok(_) if found.len() >= FILES => {
                found.insert(String::new(), TOO_MANY.into());
                return (found, links);
            }
            // It would wait for whoever writes to a pipe.
            Ok(m) if m.is_file() => drop(found.insert(name, sum_and_mode(&at).unwrap_or_else(|_| UNREAD.into()))),
            Ok(m) if m.is_symlink() => {
                let to = std::fs::read_link(&at).map_or(UNREAD.into(), |to| format!("link to {}", clean(&display(&to))));
                found.insert(name, to);
                links.push(at);
            }
            Ok(_) => drop(found.insert(name, "neither file nor folder".into())),
        }
    }
    (found, links)
}

/// What is different, a line for each file. After two slashes, a name says where a link leads. `root` is where the files are.
pub(crate) fn differences(limit: &str, root: &Path, old: Option<&BTreeMap<String, String>>, now: &BTreeMap<String, String>) -> Vec<String> {
    let is_cut = |all: &BTreeMap<String, String>| all.get("").is_some_and(|s| s == TOO_MANY);
    let (old_cut, now_cut) = (old.is_some_and(is_cut), is_cut(now));
    let below = |p: &str| if p.is_empty() { limit.to_string() } else if limit == "." { p.into() } else { format!("{limit}/{p}") };
    let whole = |p: &String| p.split_once("//").map_or_else(|| below(p), |(link, to)| format!("{} -> {to}", below(link)));
    let mut told = vec![];
    for (p, sum) in now {
        let was = old.map(|o| o.get(p));
        let how = match (sum.as_str(), was) {
            // Once is enough.
            (TOO_MANY, _) if old_cut => continue,
            (TOO_MANY, _) => format!("has more than {FILES} files, so not all of them were compared"),
            (UNREAD, _) => "can't be read, so nobody knows whether it changed".into(),
            (_, None) => continue,
            (_, Some(Some(s))) if s == sum => continue,
            (_, Some(Some(_))) => "was changed".into(),
            // It may only have been beyond the most that are compared.
            (_, Some(None)) if old_cut => continue,
            (_, Some(None)) => "is new".into(),
        };
        told.push(format!("{} {how}", whole(p)));
    }
    // The same for one that isn't among those of now. Whether it is there can still be asked.
    let is_there = |p: &str| now_cut && (p.contains("//") || root.join(p).symlink_metadata().is_ok());
    let gone = old.into_iter().flatten().filter(|(p, s)| !now.contains_key(*p) && *s != TOO_MANY && !is_there(p));
    told.extend(gone.map(|(p, _)| format!("{} is gone", whole(p))));
    told
}

fn limits(w: &mut Work, view: &View, one: Option<i64>) -> Result<Vec<Limit>, Error> {
    let sql = "SELECT id, state, words, path, from_others, folders, rule FROM goal_limits
               WHERE task = $1 AND ($2::bigint IS NULL OR id = $2) ORDER BY id";
    let limit = |r: &Row| {
        let (id, state, words, path) = (r.get(0), LimitState::of(r.get(1))?, r.get(2), r.get(3));
        Ok(Limit { id, state, words, path, from_others: r.get(4), folders: paths(r, 5), rule: r.get(6) })
    };
    w.rows(sql, &[&view.id().0, &one])?.iter().map(limit).collect()
}

impl View {
    /// What may not be changed while the task is worked on, also what was only suggested and what the user dropped.
    pub fn limits(&self) -> Result<Vec<Limit>, Error> {
        self.db().look(|w| limits(w, self, None))
    }

    /// Those that hold.
    pub(crate) fn in_force(&self) -> Result<Vec<Limit>, Error> {
        Ok(self.limits()?.into_iter().filter(|l| l.state == LimitState::On).collect())
    }
}

/// Limits, each with what is different below it, a line for each file.
pub(crate) type Found = Vec<(Limit, Vec<String>)>;

impl Task {
    /// Keeps a limit that an agent found. It holds at once if the words are the user's. One that is there already stays as it is, apart from
    /// a suggestion that turns out to be the user's word. What lies in or around one that the user dropped is only suggested, or that
    /// one would be back by another name: the second value says so. A worker needs their claim.
    pub(crate) fn add_limit(&self, words: Words, is_users: bool, project: &Path, (path, rule): (&str, &str), claim: Option<&Claim>)
        -> Result<(Limit, bool), Error> {
        let (said, by) = (Said::new(words)?, sum_of(path));
        let whole = project.join(path);
        self.db().work(|w| {
            may_write(w, self.id(), claim)?;
            let dropped = limits(w, self.view(), None)?.into_iter().filter(|l| l.state == LimitState::Dropped).map(|l| project.join(l.path));
            let is_back = dropped.into_iter().any(|d| d.starts_with(&whole) || whole.starts_with(&d));
            let is_users = is_users && !is_back;
            let state = if is_users { LimitState::On } else { LimitState::Suggested };
            let found = w.rows("SELECT id, state FROM goal_limits WHERE task = $1 AND by = $2", &[&self.id().0, &by])?;
            let id: i64 = match found.first().map(|r| Ok::<_, Error>((r.get(0), LimitState::of(r.get(1))?))).transpose()? {
                Some((id, LimitState::Suggested)) if is_users => {
                    let sql = "UPDATE goal_limits SET state = 'on', words = $2, from_others = $3, folders = $4 WHERE id = $1";
                    w.run(sql, &[&id, &said.text, &said.from_others, &said.folders])?;
                    id
                }
                Some((id, _)) => return Ok((limits(w, self.view(), Some(id))?.remove(0), is_back)),
                None => {
                    let all: i64 = w.rows("SELECT count(*) FROM goal_limits WHERE task = $1", &[&self.id().0])?[0].get(0);
                    if all >= MOST {
                        return wrong(format!("There are {MOST} limits already, and that is the most. The user can drop some."));
                    }
                    let sql = "INSERT INTO goal_limits(task, by, words, rule, state, path, from_others, folders)
                               VALUES($1, $2, $3, $4, $5, $6, $7, $8) RETURNING id";
                    let added = w.rows(sql, &[&self.id().0, &by, &said.text, &rule, &state.name(), &path, &said.from_others, &said.folders])?;
                    added[0].get(0)
                }
            };
            note(w, self.id(), self.who(), "limit", None, &format!("{rule} ({state}): {}", said.text))?;
            Ok((limits(w, self.view(), Some(id))?.remove(0), is_back))
        })
    }

    /// The user wants this limit, such as one that an agent only suggested. Programs call it for them, and no tool of a model may lead here.
    pub fn hold_limit(&self, id: i64) -> Result<(), Error> {
        self.set_limit(id, LimitState::On)
    }

    /// The user doesn't want this limit any more. Programs call it for them, and no tool of a model may lead here. A session that runs
    /// already keeps to it until it ends.
    pub fn drop_limit(&self, id: i64) -> Result<(), Error> {
        self.set_limit(id, LimitState::Dropped)
    }

    fn set_limit(&self, id: i64, state: LimitState) -> Result<(), Error> {
        self.once(|w| {
            lock_graph(w, self.id())?;
            let Some(old) = limits(w, self.view(), Some(id))?.pop() else { return wrong(format!("There is no limit {id} in task {}.", self.id())) };
            if old.state == state {
                return Ok(());
            }
            // What the files were before is of no use later.
            w.run("DELETE FROM goal_limit_files WHERE task = $1 AND of = $2", &[&self.id().0, &id])?;
            w.run("UPDATE goal_limits SET state = $2, looked = FALSE WHERE id = $1", &[&id, &state.name()])?;
            note(w, self.id(), self.who(), "limit", None, &format!("{} ({state})", old.rule))
        })
    }

    /// Compares what may not be changed with how it was when this was last asked, and says what is different, a line for each file. The user
    /// has to hear of it, and it is kept in a change of the task too. It can't tell who did it: the user may have changed the file. The first
    /// look at a limit only keeps how things are, and setting it from a tool does that too.
    ///
    /// Ask before and after each item, and before the task ends. It reads all files below the limits.
    pub fn look_over(&self, project: &Path) -> Result<Vec<String>, Error> {
        let (found, done) = self.look_over_each(project);
        done.map(|()| found.into_iter().flat_map(|(_, lines)| lines).collect())
    }

    /// The same, with the limit that the lines are about. What was found before an error is not found again, so it comes beside that.
    pub(crate) fn look_over_each(&self, project: &Path) -> (Found, Result<(), Error>) {
        let mut all = vec![];
        let done = self.compare(project, false, &mut all);
        (all, done)
    }

    /// What calls of this task may have changed there, a line for each. For a limit that is new, since its words were there from the start.
    pub(crate) fn changed_before(&self, limit: &Limit, project: &Path) -> Result<Vec<String>, Error> {
        let held = Held { view: self.view().clone(), now: Arc::new(Mutex::new(vec![limit.path.clone()])) };
        let (root, last) = (project.join(&limit.path), "before this limit was known");
        let one = |c: Call| {
            if crate::calls::READS.contains(&c.tool.as_str()) || c.by_harness || !c.ran {
                return None;
            }
            if let Some(path) = c.path.filter(|_| !c.error) {
                return project.join(&path).starts_with(&root).then(|| format!("{path} was changed by the {} call {}, {last}", c.tool, c.id));
            }
            // One that failed can have changed something first.
            let input: serde_json::Value = serde_json::from_str(&c.input).ok()?;
            let command = input["command"].as_str()?;
            held.named(command, project)?;
            Some(format!("The {} call {} may have changed something there, {last}: {}", c.tool, c.id, short(command, COMMAND)))
        };
        Ok(self.view().calls(0)?.into_iter().filter_map(one).map(|l| in_one_line(&l)).collect())
    }

    /// The same, kept in a change of the task, so that the report has it.
    pub(crate) fn keep_changed_before(&self, limit: &Limit, project: &Path) -> Result<(), Error> {
        let known = self.view().broken_limits()?;
        let mut all = self.changed_before(limit, project)?;
        all.retain(|l| !known.contains(l));
        let more = all.len().saturating_sub(NAMED);
        all.truncate(NAMED);
        if all.is_empty() {
            return Ok(());
        }
        let more = if more > 0 { format!("\nand {more} more") } else { String::new() };
        self.once(|w| note(w, self.id(), self.who(), "changed", None, &format!("{}{more}", all.join("\n"))))
    }

    /// Keeps how the files below new limits are, for a later [`Task::look_over`]. Those that were looked at are left to that.
    pub(crate) fn first_look(&self, project: &Path) -> Result<(), Error> {
        self.compare(project, true, &mut vec![])
    }

    fn compare(&self, project: &Path, only_new: bool, all: &mut Found) -> Result<(), Error> {
        let state = self.view().info()?.state;
        if state.has_ended() {
            return wrong(format!("Task {} has ended ({state}), so nothing in it can change.", self.id()));
        }
        let project = project.canonicalize().map_err(|e| Error::Other(format!("Can't look at {}: {e}", display(project))))?;
        let sql = "SELECT id FROM goal_limits WHERE task = $1 AND state = 'on' AND NOT (looked AND $2)";
        let wanted = self.db().look(|w| w.rows(sql, &[&self.id().0, &only_new]))?;
        let wanted: Vec<i64> = wanted.iter().map(|r| r.get(0)).collect();
        for limit in self.view().in_force()?.into_iter().filter(|l| wanted.contains(&l.id)) {
            let root = if limit.path == "." { project.clone() } else { project.join(&limit.path) };
            let now = sums(&root);
            // Outside of the step, so that it is still known if the step was saved and is only done again since the answer got lost.
            let mut told = vec![];
            self.once(|w| {
                lock_graph(w, self.id())?;
                let sql = "SELECT looked FROM goal_limits WHERE task = $1 AND id = $2 AND state = 'on'";
                let Some(looked) = w.rows(sql, &[&self.id().0, &limit.id])?.first().map(|r| r.get::<_, bool>(0)) else { return Ok(()) };
                let old = w.rows("SELECT path, hash FROM goal_limit_files WHERE task = $1 AND of = $2", &[&self.id().0, &limit.id])?;
                let old: BTreeMap<String, String> = old.iter().map(|r| (r.get(0), r.get(1))).collect();
                told = differences(&limit.path, &root, looked.then_some(&old), &now);
                if !looked || old != now {
                    w.run("DELETE FROM goal_limit_files WHERE task = $1 AND of = $2", &[&self.id().0, &limit.id])?;
                    let (names, sums): (Vec<&str>, Vec<&str>) = now.iter().map(|(p, s)| (p.as_str(), s.as_str())).unzip();
                    let sql = "INSERT INTO goal_limit_files(task, of, path, hash) SELECT $1, $2, * FROM unnest($3::text[], $4::text[])";
                    w.run(sql, &[&self.id().0, &limit.id, &names, &sums])?;
                    w.run("UPDATE goal_limits SET looked = TRUE WHERE id = $1", &[&limit.id])?;
                }
                if told.is_empty() {
                    return Ok(());
                }
                let more = told.len().saturating_sub(NAMED);
                let more = if more > 0 { format!("\nand {more} more") } else { String::new() };
                let words = told[..told.len().min(NAMED)].join("\n") + &more;
                note(w, self.id(), self.who(), "changed", None, &words)
            })?;
            if !told.is_empty() {
                all.push((limit, told));
            }
        }
        Ok(())
    }
}

/// A path as a command names it, with `~` for the home folder.
fn at_home(path: &str) -> PathBuf {
    let rest = path.strip_prefix('~').filter(|r| r.is_empty() || r.starts_with('/'));
    rest.and_then(|r| Some(std::env::home_dir()?.join(r.trim_start_matches('/')))).unwrap_or_else(|| path.into())
}

/// The limits that a session keeps to.
#[derive(Clone)]
pub(crate) struct Held {
    view: View,
    /// Their paths. None goes away while the session runs.
    now: Arc<Mutex<Vec<String>>>,
}

impl Held {
    pub fn new(view: &View) -> Held {
        Held { view: view.clone(), now: Arc::default() }
    }

    /// Adds the rules of now. Those of later come through [`Held::against`].
    pub fn register(&self, to: &mut Registry) -> io::Result<()> {
        for limit in self.load().map_err(io::Error::other)? {
            to.deny(&limit.rule);
        }
        let held = self.clone();
        to.rule(move |look| held.against(look.access, look));
        let held = self.clone();
        // Its text is too little to refuse a command by, since many only read there.
        to.asks(move |look| {
            let Access::Shell(command) = look.access else { return None };
            let hit = held.named(command, look.project)?;
            Some(format!("This command may change {hit}, and you said that nobody may change that in this task."))
        });
        Ok(())
    }

    /// Asks the database, since another agent may have set one meanwhile.
    pub fn load(&self) -> Result<Vec<Limit>, Error> {
        let all = self.view.in_force()?;
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        for l in &all {
            if !now.contains(&l.path) {
                now.push(l.path.clone());
            }
        }
        Ok(all)
    }

    /// Why this change may not be, as far as is known now.
    pub fn against(&self, access: &Access, look: &Look) -> Option<String> {
        let (Access::Change(files) | Access::Within(files)) = access else { return None };
        self.hits(files.real(), look.project)
    }

    pub fn hits(&self, files: &[PathBuf], project: &Path) -> Option<String> {
        let hit = self.find(project, |limit| files.iter().any(|f| f.starts_with(limit)))?;
        Some(format!("the user said that nobody may change {hit} in this task"))
    }

    /// The first limit for whose real path this is so.
    fn find(&self, project: &Path, is_hit: impl Fn(&Path) -> bool) -> Option<String> {
        let now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        let hit = now.iter().find(|limit| {
            // What can't be looked at now is no reason to let a change through.
            let there = Paths::of(project, [limit.as_str()]);
            there.map_or(true, |there| there.real().iter().any(|t| is_hit(t)))
        });
        hit.cloned()
    }

    /// The limit that a command may change something of, as far as its text shows.
    pub fn named(&self, command: &str, project: &Path) -> Option<String> {
        let (files, moved, _) = changed_files(command);
        if files.is_empty() || self.now.lock().unwrap_or_else(PoisonError::into_inner).is_empty() {
            return None;
        }
        // It may run in each folder that the command goes to.
        let mut from = vec![project.to_path_buf()];
        for way in goes_to(command) {
            let mut at = project.to_path_buf();
            for to in way {
                at = at.join(at_home(&to));
                from.push(at.clone());
            }
        }
        from.dedup();
        let mut all = vec![];
        for file in &files {
            // For a pattern, the folder before it counts, and how the name begins and ends that has it.
            let (folder, name) = match file.find(['*', '?', '[', '{']) {
                Some(i) => {
                    let end = file[i..].split('/').next().unwrap_or_default().rsplit(['*', '?', ']', '}']).next().unwrap_or_default();
                    let (folder, begin) = file[..i].rsplit_once('/').unwrap_or((".", &file[..i]));
                    (if folder.is_empty() { "/" } else { folder }, Some((begin, end)))
                }
                None => (file.as_str(), None),
            };
            let folder = at_home(folder);
            for at in &from {
                let Ok(there) = Paths::of(at, [display(&folder).as_str()]) else { continue };
                all.extend(there.real().iter().map(|real| (real.clone(), name, name.is_some() || moved.contains(file))));
            }
        }
        self.find(project, |limit| {
            all.iter().any(|(real, name, below)| {
                let next = || limit.strip_prefix(real).ok().map(|p| p.iter().next().unwrap_or_default().to_string_lossy().into_owned());
                let fits = |n: String| name.is_none_or(|(begin, end)| n.starts_with(begin) && n.ends_with(end));
                real.starts_with(limit) || (*below && next().is_some_and(fits))
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(names: &[&str], cut: bool) -> BTreeMap<String, String> {
        let mut all: BTreeMap<_, _> = names.iter().map(|n| (n.to_string(), "sum".to_string())).collect();
        if cut {
            all.insert(String::new(), TOO_MANY.into());
        }
        all
    }

    /// Which files are looked at changes with those around them if there are too many, and then nobody touched the others.
    #[test]
    fn with_too_many_files_only_what_is_sure_is_told() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["a", "b", "c", "d"] {
            std::fs::write(dir.path().join(f), "").unwrap();
        }
        let told = |old: &BTreeMap<_, _>, now: &BTreeMap<_, _>| differences("src", dir.path(), Some(old), now);
        let (cut, whole) = (|n: &[&str]| list(n, true), |n: &[&str]| list(n, false));
        assert_eq!(told(&cut(&["a", "gone"]), &cut(&["a", "b"])), ["src/gone is gone"]);
        assert_eq!(told(&cut(&["a", "b"]), &cut(&["a", "c"])), Vec::<String>::new());
        let mut changed = cut(&["a", "b"]);
        changed.insert("a".into(), "other".into());
        assert_eq!(told(&cut(&["a", "b"]), &changed), ["src/a was changed"]);
        // Fewer again, or more for the first time, which is told once.
        assert_eq!(told(&cut(&["a", "gone"]), &whole(&["a", "b"])), ["src/gone is gone"]);
        let more = told(&whole(&["a", "b"]), &cut(&["a", "d"]));
        assert!(more.len() == 2 && more[0].contains("more than") && more[1] == "src/d is new", "{more:?}");
        assert_eq!(told(&whole(&["a", "b"]), &whole(&["a", "c"])), ["src/c is new", "src/b is gone"]);
    }

    /// Who may only change one file has not forbidden just that one.
    #[test]
    fn what_may_be_changed_is_not_forbidden() {
        let of = |said: &str, path: &str| quote(said, &parts(Path::new("/project"), path, path), ["Map the notes service. ", said].concat().split('\n'));
        for may in [
            "Only read files; contact nothing and change nothing but notes.md.", "Don't change anything except the file docs/notes.md", "Write only to notes.md",
            "do not write to any file other than notes.md", "Change nothing outside of docs/notes.md",
        ] {
            let path = if may.contains("docs") { "docs/notes.md" } else { "notes.md" };
            assert_eq!(of(may, path), Quote::May, "{may}");
        }
        for no in ["Change all but notes.md", "Only notes.md must stay as it is", "Don't change notes.md", "Change nothing but a.md, but leave notes.md alone", "You may edit anything except notes.md",
            "Don't refactor anything, but notes.md must not change.", "Don't refactor anything but notes.md must not change.", "No new dependencies. But notes.md stays as it is.",
            "Do not break the build, but notes.md is off limits.", "Do not break the build but notes.md is off limits", "Fix it without tests if you like, but notes.md is frozen.",
            "Never mind the docs, leave aside notes.md and do not touch it.", "Don't change any file, except notes.md, which nobody may even read"] {
            assert_eq!(of(no, "notes.md"), Quote::Names, "{no}");
        }
        // It is named once as what may change, and once as what may not.
        assert_eq!(of("Change nothing but docs. Never touch docs", "docs"), Quote::Names);
        assert_eq!(of("change nothing but notes.md", "src"), Quote::Else);
    }
}
