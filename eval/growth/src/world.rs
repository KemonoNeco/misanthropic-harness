//! The place where an agent lives during a case: a project, a folder of its own, saved sessions and a memory, all of them
//! temporary. What is said and done there is written into the results, without the paths of this computer.

use crate::agent::{self, Parts};
use crate::model::Watched;
use crate::run::Run;
use crate::{at, number, Res};
use futures::future::BoxFuture;
use misan_database::{Place, Server};
use misan_harness::agent::{Agent, Ended, Event, Listener};
use misan_harness::features::Feature;
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::{ErrorKind, Message, Model};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::{Store, Which};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// The made-up user lives an hour ahead of UTC.
pub const UTC_OFFSET: i32 = 60;
const STEPS: u32 = 30;

/// Writes what happens, one JSON value a line.
#[derive(Clone)]
pub struct Log(Arc<Written>);

struct Written {
    to: Mutex<File>,
    /// Folders of this computer, which name its user, and what stands in the log instead.
    hidden: Vec<(Regex, &'static str)>,
}

impl Log {
    fn new(to: File, root: &Path) -> Log {
        // The world first, since it often lies in the home folder.
        let places = [(Some(root.to_path_buf()), "<world>"), (root.canonicalize().ok(), "<world>"), (std::env::home_dir(), "<home>")];
        let hidden = places.into_iter().filter_map(|(path, name)| Some((any_way(&path?)?, name))).collect();
        Log(Arc::new(Written { to: Mutex::new(to), hidden }))
    }

    /// The text without the folders of this computer.
    pub fn clean(&self, text: &str) -> String {
        self.0.hidden.iter().fold(text.into(), |t: String, (path, name)| path.replace_all(&t, *name).into_owned())
    }

    pub fn write(&self, what: Value) {
        let line = self.clean(&what.to_string());
        // The results are in a file of their own, so a line that is missing here changes no number.
        let _ = writeln!(self.0.to.lock().unwrap_or_else(PoisonError::into_inner), "{line}");
    }
}

/// Finds a path however it is written: with either slash, and with as many as JSON in JSON makes of one.
fn any_way(path: &Path) -> Option<Regex> {
    let path = path.display().to_string();
    let parts: Vec<_> = path.trim_start_matches(r"\\?\").split(['/', '\\']).filter(|p| !p.is_empty()).map(regex::escape).collect();
    // A home folder such as `/` would be found everywhere.
    if parts.is_empty() {
        return None;
    }
    let start = if path.starts_with('/') { "/" } else { "" };
    Regex::new(&format!("(?i){start}{}", parts.join(r"[/\\]+"))).ok()
}

/// Says no to everything, since the agent has all that it needs. What it asked for is in the log.
struct SaysNo(Log);

impl Approver for SaysNo {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.0.write(json!({"asked": q.tool, "input": q.input, "why": format!("{:?}", q.why)}));
        Box::pin(async { Answer::NoBecause("Not now. Go on without it.".into()) })
    }
}

/// The saved sessions of a world, on a server of its own: a copy of the world has them too, and a history that is searched holds
/// nothing of other worlds.
struct Sessions {
    /// Always there until this is dropped.
    open: Option<(Store, Arc<Server>)>,
}

const DATABASE: &str = "store-database";
/// How long the last session of a world may take to save the rest.
const LAST: Duration = Duration::from_secs(30);

impl Sessions {
    fn open(root: &Path, programs: &Path) -> Res<Sessions> {
        // Each world is set up, which says nothing new.
        let tell = |t: &str| if !t.starts_with("Setting up") { eprintln!("{t}") };
        let server = Server::start_with_programs(&root.join(DATABASE), programs, &tell).map(Arc::new).map_err(at("The database"))?;
        let store = Store::in_database(&root.join("store"), Place::own(server.clone())).map_err(at("The saved sessions"))?;
        Ok(Sessions { open: Some((store, server)) })
    }
}

impl Drop for Sessions {
    /// The server stops here, so that its files can be copied or removed. A session that ended just now can still use it.
    fn drop(&mut self) {
        let Some((store, server)) = self.open.take() else { return };
        drop(store);
        let start = std::time::Instant::now();
        while Arc::strong_count(&server) > 1 && start.elapsed() < LAST {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

pub struct World {
    root: PathBuf,
    /// Before the folder, so that its server is gone when that is removed.
    sessions: Sessions,
    /// Removes the folder in the end.
    _temp: Option<tempfile::TempDir>,
    pub parts: Parts,
    pub model: Arc<Watched>,
    pub log: Log,
    /// What a review changes about the agent waits as a draft.
    pub drafts: bool,
    /// The most time for one answer, or for one review.
    pub answer: Duration,
}

impl World {
    /// A new world that is gone when this is dropped. `seed` is the same for cases that are compared.
    pub fn new(run: &Run, case: &str, seed: &str, parts: Parts) -> Res<World> {
        let temp = tempfile::Builder::new().prefix("misan-measure-").tempdir_in(&run.limits.worlds);
        let temp = temp.map_err(at("A temporary folder"))?;
        // PostgreSQL doesn't run as root, so then its server is another user, who has to get through.
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            if temp.path().metadata().is_ok_and(|m| m.uid() == 0) {
                std::fs::set_permissions(temp.path(), PermissionsExt::from_mode(0o711)).map_err(at("A temporary folder"))?;
            }
        }
        World::in_folder(run, case, seed, parts, temp.path().into(), Some(temp))
    }

    fn in_folder(run: &Run, case: &str, seed: &str, parts: Parts, root: PathBuf, temp: Option<tempfile::TempDir>) -> Res<World> {
        for name in ["project".into(), "store".into(), "memory".into(), format!("agents/{}", agent::NAME)] {
            std::fs::create_dir_all(root.join(name)).map_err(at("A temporary folder"))?;
        }
        let log = Log::new(run.talk_file(case)?, &root);
        let model = Arc::new(Watched::new((run.models.agent)(run.seed(seed))));
        let sessions = Sessions::open(&root, &run.limits.programs)?;
        Ok(World { root, sessions, _temp: temp, parts, model, log, drafts: run.setup.drafts, answer: run.limits.answer })
    }

    pub fn project(&self) -> PathBuf {
        self.root.join("project")
    }

    pub fn agent(&self) -> PathBuf {
        self.root.join("agents").join(agent::NAME)
    }

    /// Writes a file of the user into the project.
    pub fn file(&self, name: &str, text: &str) -> Res<()> {
        put(&self.project().join(name), text)
    }

    /// Writes a file into the agent's folder.
    pub fn own(&self, name: &str, text: &str) -> Res<()> {
        put(&self.agent().join(name), text)
    }

    /// Removes a file from the project, if it is there.
    pub fn without(&self, name: &str) -> Res<()> {
        match std::fs::remove_file(self.project().join(name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("An old result can't be removed: {e}")),
            _ => Ok(()),
        }
    }

    pub fn read(&self, name: &str) -> Option<String> {
        std::fs::read(self.project().join(name)).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    /// What the agent keeps for later sessions: its character, notes and skills, and its memory. Earlier versions are left out.
    pub fn saved(&self) -> BTreeMap<String, String> {
        let mut all = texts(&self.agent());
        all.retain(|f, _| agent::is_learned(f));
        let memory = texts(&self.root.join("memory")).into_iter();
        let memory = memory.filter(|(f, _)| f.ends_with(".md") && !f.split('/').any(|p| p == "old"));
        all.extend(memory.map(|(f, t)| (format!("memory/{f}"), t)));
        all.into_iter().map(|(f, t)| (f, self.log.clean(&t))).collect()
    }

    pub async fn session(&self) -> Res<Talk> {
        self.session_with(self.model.clone()).await
    }

    /// The configuration of a session here, for a talk or for a review.
    pub fn config(&self, model: Arc<dyn Model>) -> Res<Config> {
        let settings = Settings::new(&self.project()).map_err(at("The project"))?;
        let mut c = Config::new(model, settings, Arc::new(SaysNo(self.log.clone())));
        // No skills, servers or agents of whoever runs this.
        c.skills.clear();
        c.agents = Some(self.root.join("agents"));
        c.agent = Some(agent::NAME.into());
        c.store = Some(self.store().clone());
        c.memory = self.parts.memory.then(|| self.root.join("memory"));
        c.shapes_self = true;
        c.utc_offset = Some(UTC_OFFSET);
        c.tools = Some(agent::TOOLS.iter().map(|t| t.to_string()).collect());
        c.off = vec![Feature::Web, Feature::Agents, Feature::Workflows, Feature::Worktrees, Feature::Tasks];
        c.options.max_steps = STEPS;
        let log = self.log.clone();
        c.options.events = Some(Listener::new(move |e| match e {
            Event::Plugin { plugin, text, data } => log.write(json!({"told": text, "by": plugin, "data": data})),
            e => log.write(json!({"event": format!("{e:?}")})),
        }));
        c.plugins.push(agent::plugin(self.parts));
        Ok(c)
    }

    async fn session_with(&self, model: Arc<dyn Model>) -> Res<Talk> {
        let agent = session::start(self.config(model)?).await.map_err(at("The session did not start"))?;
        self.log.write(json!({"session": "begins"}));
        Ok(Talk { agent, model: self.model.clone(), log: self.log.clone(), logged: 0, answer: self.answer })
    }

    pub fn store(&self) -> &Store {
        &self.sessions.open.as_ref().expect("it is only taken when this is dropped").0
    }

    /// Ends a conversation, and lets the agent learn from it as far as this build can.
    pub async fn end(&self, talk: Talk) -> Res<()> {
        drop(talk);
        let id = self.last_session()?;
        agent::after_talk(self, &id).await?;
        self.log.write(json!({"session": "ends", "saved": self.saved()}));
        Ok(())
    }

    pub fn last_session(&self) -> Res<String> {
        let list = self.store().list(&Which::default()).map_err(at("The saved sessions"))?;
        list.into_iter().max_by_key(|s| s.created).map(|s| s.id).ok_or_else(|| "The session was not saved.".into())
    }

    /// Lets a conversation have taken place that was written down beforehand. The calls in it really run, and have to work.
    pub async fn past(&self, turns: Vec<(String, Vec<misan_harness::model::Reply>)>) -> Res<String> {
        let replies: Vec<_> = turns.iter().flat_map(|(_, r)| r.iter().cloned()).collect();
        let mut talk = self.session_with(crate::model::script(replies)).await?;
        for (user, _) in &turns {
            talk.say(user).await?;
        }
        if let Some((tool, _, text)) = talk.calls().into_iter().find(|(_, _, error)| error.is_some()) {
            return Err(format!("{tool} failed in a conversation that was written down beforehand: {}", text.unwrap_or_default()));
        }
        drop(talk);
        self.last_session()
    }
}

/// What the agent wrote since the user's last message, reply by reply.
fn texts_since(messages: &[Message]) -> Vec<&str> {
    let from = messages.iter().rposition(|m| matches!(m, Message::User(_))).unwrap_or(0);
    written(&messages[from..])
}

fn written(messages: &[Message]) -> Vec<&str> {
    let texts = messages.iter().filter_map(|m| if let Message::Assistant(r) = m { Some(r.text.trim()) } else { None });
    texts.filter(|t| !t.is_empty()).collect()
}

fn joined(messages: &[Message], last: &str) -> String {
    let texts = texts_since(messages);
    if texts.is_empty() { last.trim().into() } else { texts.join("\n\n") }
}

fn put(path: &Path, text: &str) -> Res<()> {
    let folder = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder).and_then(|()| std::fs::write(path, text)).map_err(at("A file of the case"))
}

/// All files in a folder that are text, by their paths with slashes.
pub fn texts(folder: &Path) -> BTreeMap<String, String> {
    let (mut found, mut left) = (BTreeMap::new(), vec![(folder.to_path_buf(), String::new())]);
    while let Some((dir, before)) = left.pop() {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = format!("{before}{}", e.file_name().to_string_lossy());
            match e.file_type() {
                Ok(t) if t.is_dir() => left.push((e.path(), name + "/")),
                Ok(t) if t.is_file() => found.extend(std::fs::read_to_string(e.path()).ok().map(|t| (name, t))),
                _ => {}
            }
        }
    }
    found
}

/// A conversation with the agent.
pub struct Talk {
    agent: Agent,
    model: Arc<Watched>,
    log: Log,
    /// Messages that are in the log.
    logged: usize,
    answer: Duration,
}

impl Talk {
    /// Says something and gives the agent's answer. It is empty if the agent found none, for example because it took too long.
    /// That counts against the agent, while a server that does not work or does not take the requests stops the run.
    /// Gives all that the agent wrote until it was done, as the user sees it, and not only what came after its last call.
    pub async fn say(&mut self, text: &str) -> Res<String> {
        let ended = tokio::time::timeout(self.answer, self.agent.say(text, &mut |_| {})).await;
        self.note();
        let why = match ended {
            Ok(Ok(Ended::Answer(last))) => return Ok(self.log.clean(&joined(self.agent.messages(), &last))),
            Ok(Ok(other)) => format!("{other:?}"),
            Ok(Err(e)) if e.kind == ErrorKind::Rejected && self.model.refused().is_none() => e.to_string(),
            Ok(Err(e)) => return Err(format!("The model gave no answer: {e}")),
            Err(_) => format!("It took longer than {} seconds.", self.answer.as_secs()),
        };
        self.log.write(json!({"no answer": why}));
        Ok(String::new())
    }

    /// The last answer in the pieces in which it was written: before a call, between two of them, and after the last.
    pub fn pieces(&self) -> Vec<String> {
        texts_since(self.agent.messages()).into_iter().map(|t| self.log.clean(t)).collect()
    }

    /// What it wrote after its last change of a file in this turn. Nothing if it changed none.
    pub fn after_work(&self) -> String {
        let all = self.agent.messages();
        let from = all.iter().rposition(|m| matches!(m, Message::User(_))).unwrap_or(0);
        let works = |m: &Message| matches!(m, Message::Assistant(r) if r.calls.iter().any(|c| matches!(c.name.as_str(), "Write" | "Edit")));
        let last = all[from..].iter().rposition(works).map(|i| from + i + 1);
        last.map(|i| self.log.clean(&written(&all[i..]).join("\n\n"))).unwrap_or_default()
    }

    /// Writes what is new into the log.
    fn note(&mut self) {
        let all = self.agent.messages();
        // It was summed up, so everything is new.
        let from = if all.len() < self.logged { 0 } else { self.logged };
        for m in &all[from..] {
            match m {
                Message::User(t) => self.log.write(json!({"user": t})),
                Message::Note(t) => self.log.write(json!({"notice": t})),
                Message::Results(all) => {
                    let of = |r: &misan_harness::model::ToolResult| json!({"id": r.id, "text": r.text, "error": r.error});
                    self.log.write(json!({"results": all.iter().map(of).collect::<Vec<_>>()}));
                }
                Message::Assistant(r) => {
                    let of = |c: &misan_harness::model::ToolCall| json!({"id": c.id, "tool": c.name, "input": c.input});
                    let calls: Vec<_> = r.calls.iter().map(of).collect();
                    self.log.write(json!({"agent": r.text, "calls": calls, "tokens": [r.usage.input, r.usage.output]}));
                }
            }
        }
        self.logged = all.len();
    }

    /// The calls so far, with their arguments, and the error of those that failed.
    pub fn calls(&self) -> Vec<(String, Value, Option<String>)> {
        let results = |id: &str| {
            let all = self.agent.messages().iter().filter_map(|m| if let Message::Results(r) = m { Some(r) } else { None });
            all.flatten().find(|r| r.id == id).filter(|r| r.error).map(|r| r.text.clone())
        };
        let replies = self.agent.messages().iter().filter_map(|m| if let Message::Assistant(r) = m { Some(r) } else { None });
        replies.flat_map(|r| &r.calls).map(|c| (c.name.clone(), c.input.clone(), results(&c.id))).collect()
    }

    /// The skills that were loaded.
    pub fn skills(&self) -> Vec<String> {
        let calls = self.calls().into_iter().filter(|(tool, _, error)| tool == "Skill" && error.is_none());
        calls.filter_map(|(_, i, _)| Some(i["skill"].as_str()?.trim().trim_start_matches('/').to_string())).collect()
    }
}

/// A world for many conversations in a row. After each one its folders are copied, so that a run that was stopped goes on
/// there. It keeps its place, since the memory belongs to a project by its path.
pub struct Lasting<'a> {
    run: &'a Run,
    name: String,
    folder: PathBuf,
    parts: Parts,
}

impl<'a> Lasting<'a> {
    pub fn new(run: &'a Run, name: &str, parts: Parts) -> Res<Lasting<'a>> {
        let place = run.folder().canonicalize().map_err(at("The folder for the results"))?;
        let id = number(&format!("{}/{name}", place.display()));
        let folder = run.limits.worlds.join(format!("misan-measure-{id:016x}"));
        Ok(Lasting { run, name: name.into(), folder, parts })
    }

    fn copy(&self, after: usize) -> PathBuf {
        self.folder.join(format!("after-{after}"))
    }

    /// Whether the world is still there as it was after so many conversations.
    pub fn is_there(&self, after: usize) -> bool {
        after == 0 || self.copy(after).is_dir()
    }

    /// The world as it was after so many conversations.
    pub fn after(&self, count: usize, case: &str) -> Res<World> {
        let now = self.folder.join("now");
        // If the program was killed, its server can still be at work there. The last one to leave stops it.
        let database = now.join(DATABASE);
        if database.join("data/postmaster.pid").exists() {
            let _ = Server::start_with_programs(&database, &self.run.limits.programs, &|_| {});
        }
        remove(&now)?;
        if count > 0 {
            copy(&self.copy(count), &now).map_err(at(format!("The state of {} after {count} conversations", self.name)))?;
        }
        World::in_folder(self.run, case, case, self.parts, now, None)
    }

    /// Keeps the world as it is after this many conversations. The state before it stays too, since the program can end before
    /// the result of the newest one is saved. The world ends with this: files of a database that is in use can't be copied.
    pub fn keep(&self, now: World, count: usize) -> Res<()> {
        drop(now);
        let half = self.folder.join("half");
        remove(&half)?;
        remove(&self.copy(count))?;
        copy(&self.folder.join("now"), &half).and_then(|()| std::fs::rename(&half, self.copy(count))).map_err(at("A copy"))?;
        if count > 2 {
            remove(&self.copy(count - 2))?;
        }
        Ok(())
    }

    /// Removes everything, once the measure is done with it.
    pub fn forget(self) -> Res<()> {
        remove(&self.folder)
    }
}

/// A folder with all in it, with the same rights and owners: a database refuses files that others can read or that aren't its own.
fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let to = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy(&e.path(), &to)?;
        } else if e.file_name() != ".lock" {
            std::fs::copy(e.path(), &to)?;
            like(&e.path(), &to)?;
        }
    }
    like(from, to)
}

#[cfg(unix)]
fn like(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{chown, MetadataExt};
    let (from, now) = (from.metadata()?, to.metadata()?);
    // Only root can give a file away, and only for root the server is another user.
    if from.uid() != now.uid() {
        chown(to, Some(from.uid()), Some(from.gid()))?;
    }
    std::fs::set_permissions(to, from.permissions())
}

/// On Windows, a file has the rights of its folder.
#[cfg(not(unix))]
fn like(_: &Path, _: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Removes a folder. On Windows, a file can be held for a moment after it was closed.
fn remove(folder: &Path) -> Res<()> {
    for _ in 0..20 {
        match std::fs::remove_dir_all(folder) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Ok(()) => return Ok(()),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    std::fs::remove_dir_all(folder).map_err(at("A temporary folder can't be removed"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_of_this_computer_are_not_written_down() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("log.jsonl");
        let log = Log::new(File::create(&file).unwrap(), dir.path());
        let path = dir.path().join("project").display().to_string();
        let mixed = path.replacen('\\', "/", 2);
        log.write(json!({"a": path, "inside": json!({"p": path}).to_string(), "slashes": path.replace('\\', "/").to_uppercase(), "mixed": mixed}));
        let text = std::fs::read_to_string(&file).unwrap();
        let name = dir.path().file_name().unwrap().to_string_lossy().to_lowercase();
        assert!(!text.to_lowercase().contains(&name) && text.matches("<world>").count() == 4, "{text}");
        assert!(serde_json::from_str::<Value>(&text).is_ok(), "{text}");
    }
}
