//! Lets an agent write tools for itself.
//!
//! A tool is a script that can do nothing but call other tools, as in `misan-plugin-scripts`, and the guard decides about each of
//! its calls as if the agent had made it. Any agent can write a draft and try it, such as a sub-agent in the background, and that asks
//! nothing by itself, since a trial only reads. The main agent then offers the draft, and the user agrees to its exact text. The tool
//! is there at once, through ToolSearch, so the start of the prompt stays as it is.
//!
//! The yes is for the text and not for the name. The files are read again before each use, and one changed byte asks again. A yes ends
//! with the session, unless the program passes on that its user keeps it, see [`OwnTools::keeping_by`]. Each version is kept.

mod files;
mod text;
mod tools;

use files::Files;
use misan_harness::plugin::{Look, Plugin, Registry, Shelf, State};
use misan_harness::settings::{Decision, Settings, Subject};
use misan_harness::tools::{Access, Plan, Spec};
pub use misan_plugin_scripts::Turns;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use text::{Text, PREFIX};

/// The most tools that there can be, since ToolSearch names each of them.
const TOOLS: usize = 50;
/// How many drafts a session keeps.
const DRAFTS: usize = 20;

/// Adds the tools with which agents write tools, and those that they wrote.
#[derive(Clone)]
pub struct OwnTools {
    files: Files,
    kept: Arc<Keeps>,
    others: Option<Arc<dyn Others>>,
    turns: Option<Turns>,
}

/// Those for whom a yes of one session holds too, such as all workers of a goal. The program says who they are and when it ends.
pub trait Others: Send + Sync {
    /// Whether the user agreed to the text with this [fingerprint](Saved::fingerprint) where that holds here too. Asked at each use.
    fn holds(&self, fingerprint: &str) -> bool;
    /// The user agreed to this text of the tool with this name here. From then on, only what [`Others::holds`] says counts, so that a yes can be
    /// taken back.
    fn agreed(&self, name: &str, fingerprint: &str);
    /// What the user has to know of this before they agree to a text here. It stands above each question.
    fn says(&self) -> Option<String>;
}

/// Whether the text with this fingerprint needs no yes in a new session.
type Keeps = dyn Fn(&str) -> bool + Send + Sync;

impl OwnTools {
    /// Keeps the tools in this folder, which must not lie in the project. They can only read, until the program says otherwise.
    pub fn new(folder: impl Into<PathBuf>) -> OwnTools {
        OwnTools { files: Files { folder: folder.into(), acts: false }, kept: Arc::new(|_| false), others: None, turns: None }
    }

    /// Lets tools also call those that change files and run commands. Each such call is still asked about as if the agent made it.
    pub fn that_can_act(mut self) -> OwnTools {
        self.files.acts = true;
        self
    }

    /// The texts that need no yes in a new session, by their [fingerprints](Saved::fingerprint). Take these only from a setting that
    /// the user made, and that no agent can change.
    pub fn keeping(self, fingerprints: impl IntoIterator<Item = String>) -> OwnTools {
        let all: HashSet<String> = fingerprints.into_iter().collect();
        self.keeping_by(move |print| all.contains(print))
    }

    /// The same, asked anew at each use of a tool, so that what the user takes back counts at once.
    pub fn keeping_by(mut self, keeps: impl Fn(&str) -> bool + Send + Sync + 'static) -> OwnTools {
        self.kept = Arc::new(keeps);
        self
    }

    /// Lets a yes hold for others too, and theirs here.
    pub fn along_with(mut self, others: Arc<dyn Others>) -> OwnTools {
        self.others = Some(others);
        self
    }

    /// For an agent whose tools go by other names, see [`Turns`].
    pub fn turning(mut self, turns: Turns) -> OwnTools {
        self.turns = Some(turns);
        self
    }

    /// The names of the tools that there are, as a new session has them.
    pub fn names(&self) -> Vec<String> {
        self.files.names().into_iter().take(TOOLS).map(|n| format!("{PREFIX}{n}")).collect()
    }

    /// Asks before each change to the tools. A session with this plugin does so by itself, and all others that could reach the folder
    /// need it too.
    pub fn keeps_from(&self, settings: &mut Settings) {
        settings.guard(&self.files.folder);
    }
}

/// A version of a tool, for a program that lists them for its user.
#[derive(Clone, Debug)]
pub struct Saved {
    pub name: String,
    pub version: u64,
    /// Of the exact text. See [`OwnTools::keeping`].
    pub fingerprint: String,
    /// What the agent says that it does, in one line.
    pub about: String,
    /// All of it as the user reads it, before they decide to keep their yes.
    pub text: String,
}

/// All versions of all tools in this folder, or what is wrong with one.
pub fn saved(folder: &Path) -> Vec<Result<Saved, String>> {
    let files = Files { folder: folder.into(), acts: true };
    let all = files.names().into_iter().flat_map(|n| files.versions(&n).into_iter().map(move |v| (n.clone(), v)));
    let read = |(name, version): (String, u64)| {
        let t = files.read(&name, version)?;
        let text = format!("{}{}", t.others().map(|o| o.to_string() + "\n").unwrap_or_default(), t.shown());
        Ok(Saved { name: format!("{PREFIX}{name}"), version, fingerprint: t.fingerprint(), about: t.about.about, text })
    };
    all.map(read).collect()
}

/// Takes a tool away with all of its versions, for the user and never for an agent. Nothing is deleted: its files go to a folder in which
/// no session looks for tools, and that one is given. In a session that runs, the tool fails from then on.
pub fn remove(folder: &Path, name: &str) -> Result<PathBuf, String> {
    let base = name.strip_prefix(PREFIX).unwrap_or(name);
    let from = folder.join(format!("{PREFIX}{base}"));
    if text::check_name(base).is_err() || !from.is_dir() {
        return Err(format!("There is no tool {PREFIX}{base}."));
    }
    let gone = folder.join("removed");
    let failed = |e: io::Error| format!("The tool could not be removed: {e}");
    std::fs::create_dir_all(&gone).map_err(failed)?;
    let free = (1..).map(|n| gone.join(format!("{PREFIX}{base}-{n}"))).find(|p| !p.exists());
    let to = free.ok_or("The tool could not be removed.")?;
    std::fs::rename(&from, &to).map_err(failed)?;
    Ok(to)
}

/// A text that was not offered yet, or was declined. Its number always means this text.
#[derive(Clone, Deserialize, Serialize)]
struct Draft {
    number: u64,
    meta: String,
    script: String,
}

/// What is saved with the session. No yes is in it.
#[derive(Clone, Default, Deserialize, Serialize)]
struct Drafts {
    last: u64,
    all: Vec<Draft>,
    /// Whether the agent read a tool here that text by others may have shaped.
    #[serde(default)]
    heard: bool,
}

/// A tool that the main agent has in this session.
struct Live {
    /// Without the prefix.
    base: String,
    /// Under which the model knows it. A later version with another description has a name of its own, since what the model loaded
    /// must not change.
    name: String,
    spec: Spec,
    /// The version that runs, or 0 once another name stands for the tool.
    at: Arc<AtomicU64>,
    on_shelf: bool,
}

#[derive(Default)]
struct Now {
    /// The fingerprints of the texts that the user agreed to in this session.
    agreed: HashSet<String>,
    drafts: Drafts,
    /// How often each draft was tried, and whether the last trial went well.
    tried: HashMap<u64, (u32, bool)>,
    live: Vec<Live>,
    /// The tools that run now, and whether each knows something that it could send away.
    running: Vec<(String, Arc<AtomicBool>)>,
}

/// What the tools of one session share.
struct Shared {
    files: Files,
    kept: Arc<Keeps>,
    others: Option<Arc<dyn Others>>,
    turns: Option<Turns>,
    now: Mutex<Now>,
    /// Held while the drafts are saved, so that an older state never follows a newer one.
    saving: Mutex<()>,
    state: State,
    shelf: Shelf,
    settings: Arc<Settings>,
}

impl Shared {
    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn has_yes(&self, text: &Text) -> bool {
        let print = text.fingerprint();
        (self.kept)(&print) || self.others.as_ref().map_or_else(|| self.now().agreed.contains(&print), |o| o.holds(&print))
    }

    /// Where the user agreed to this text, for the history of decisions.
    fn yes_to(&self, name: &str, text: &Text) -> String {
        let print = text.fingerprint();
        let place = match () {
            _ if self.now().agreed.contains(&print) => "in this session",
            _ if (self.kept)(&print) => "for all later sessions",
            _ => "in the session or by a worker of the same goal",
        };
        format!("{name}, {place}")
    }

    fn agree(&self, text: &Text) {
        match &self.others {
            Some(o) => o.agreed(&text.about.name, &text.fingerprint()),
            None => drop(self.now().agreed.insert(text.fingerprint())),
        }
    }

    /// A call that the user is always asked about, with these words.
    fn asked(&self, says: String) -> Plan {
        let more = self.others.as_ref().and_then(|o| o.says());
        Plan { always_ask: true, says: Some(more.map_or(says.clone(), |m| format!("{m}\n{says}"))), ..Access::Own.into() }
    }

    /// Keeps a draft and gives its number. The same text keeps its number, so that a no to it holds. Also gives the number of a
    /// draft that had to go for it.
    fn keep(&self, text: Text) -> (u64, Option<u64>) {
        let _saving = self.saving.lock().unwrap_or_else(PoisonError::into_inner);
        let (number, gone, drafts) = {
            let now = &mut self.now();
            let mut quiet = text.clone();
            quiet.about.heard_others = false;
            // Whether there was text by others meanwhile makes no new text of it.
            let same = |d: &&Draft| {
                let before = Text::read(d.meta.clone(), d.script.clone(), true);
                before.is_ok_and(|mut b| {
                    b.about.heard_others = false;
                    b.script == quiet.script && json!(b.about) == json!(quiet.about)
                })
            };
            if let Some(d) = now.drafts.all.iter().find(same) {
                return (d.number, None);
            }
            now.drafts.last += 1;
            let number = now.drafts.last;
            now.drafts.all.push(Draft { number, meta: text.meta, script: text.script });
            let gone = (now.drafts.all.len() > DRAFTS).then(|| now.drafts.all.remove(0).number);
            (number, gone, json!(now.drafts))
        };
        self.state.set(drafts);
        (number, gone)
    }

    /// Notes that the agent read such a text. What it writes from then on can be a copy of it.
    fn hears(&self) {
        let _saving = self.saving.lock().unwrap_or_else(PoisonError::into_inner);
        let drafts = {
            let mut now = self.now();
            now.drafts.heard = true;
            json!(now.drafts)
        };
        self.state.set(drafts);
    }

    fn draft(&self, number: u64) -> Result<Text, String> {
        let now = self.now();
        let d = now.drafts.all.iter().find(|d| d.number == number);
        let d = d.ok_or_else(|| format!("There is no draft {number}. A session keeps the newest {DRAFTS}, each until it ends."))?;
        Text::read(d.meta.clone(), d.script.clone(), self.files.acts)
    }

    /// The version of a tool that this session has now.
    fn version(&self, base: &str) -> Option<u64> {
        self.now().live.iter().filter(|l| l.base == base).map(|l| l.at.load(Ordering::SeqCst)).find(|v| *v > 0)
    }

    /// Lets the main agent have this version from now on, and gives the name that it goes by.
    fn puts(self: &Arc<Self>, text: &Text, version: u64) -> Result<String, String> {
        let base = &text.about.name;
        let mut now = self.now();
        let same = |l: &Live| {
            let new = text.spec(&l.name);
            l.base == *base && l.spec.description == new.description && l.spec.schema == new.schema
        };
        if let Some(l) = now.live.iter().find(|l| same(l) && l.at.load(Ordering::SeqCst) > 0) {
            l.at.store(version, Ordering::SeqCst);
            return Ok(l.name.clone());
        }
        // The new one first, so that the old one stays if this can't be.
        let at = now.live.iter().position(same);
        let (name, on_shelf) = match at {
            Some(i) => (now.live[i].name.clone(), now.live[i].on_shelf),
            None if now.live.iter().all(|l| l.base != *base) => (format!("{PREFIX}{base}"), true),
            None => (format!("{PREFIX}{base}_v{version}"), true),
        };
        let pin = at.map_or_else(Arc::default, |i| now.live[i].at.clone());
        let spec = text.spec(&name);
        if on_shelf {
            self.shelf.put(Arc::new(tools::Own::new(self.clone(), base.clone(), spec.clone(), pin.clone())))?;
        }
        for l in now.live.iter().filter(|l| l.base == *base && l.at.swap(0, Ordering::SeqCst) > 0 && l.on_shelf) {
            self.shelf.take(&l.name);
        }
        pin.store(version, Ordering::SeqCst);
        if at.is_none() {
            now.live.push(Live { base: base.clone(), name: name.clone(), spec, at: pin, on_shelf });
        }
        Ok(name)
    }

    /// The plain name of a tool that has another one in this session.
    fn renamed(&self, tool: &str) -> Option<String> {
        let plain = format!("{PREFIX}{}", self.now().live.iter().find(|l| l.name == tool)?.base);
        (plain != tool).then_some(plain)
    }

    /// What the user's rules say about the plain name holds under each name.
    fn refuses(&self, look: &Look) -> Option<String> {
        let plain = self.renamed(look.tool)?;
        let no = self.settings.decide(&plain, &Subject::Nothing, &[]) == Decision::Deny;
        no.then(|| format!("the user's settings don't allow {plain}, and this is a version of it"))
    }

    fn asks(&self, look: &Look) -> Option<String> {
        if let Some(plain) = self.renamed(look.tool) {
            let asks = self.settings.decide(&plain, &Subject::Nothing, &[]) == Decision::Ask;
            return asks.then(|| format!("One of your rules says to ask about {plain}, and this is a version of it."));
        }
        // Only the main agent has these tools, and nothing else of it runs beside them.
        if !look.leaves || look.agent.name.is_some() {
            return None;
        }
        let now = self.now();
        let (name, _) = now.running.iter().find(|(_, knows)| knows.load(Ordering::SeqCst))?;
        Some(format!(
            "The tool {name}, which an agent wrote, makes this call. It has read something before, and could send that in a form in \
             which nobody recognises it."
        ))
    }
}

/// Where a path leads, also if its end is not there yet.
fn real(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let there = path.ancestors().find_map(|a| Some((a, a.canonicalize().ok()?)));
    Ok(there.map_or(path.clone(), |(a, real)| real.join(path.strip_prefix(a).unwrap_or(Path::new("")))))
}

impl Plugin for OwnTools {
    fn name(&self) -> &str {
        "own-tools"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        // Else a project could bring tools along.
        if real(&self.files.folder)?.starts_with(to.settings().project().canonicalize()?) {
            let text = format!("The folder of self-made tools must not lie in the project, but {} does.", self.files.folder.display());
            return Err(io::Error::new(io::ErrorKind::InvalidInput, text));
        }
        to.guard(&self.files.folder);
        let state = to.state();
        // What can't be read is no draft any more. The numbers only grow, so none comes to mean another text.
        let mut drafts: Drafts = state.get().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
        drafts.last = drafts.all.iter().map(|d| d.number).fold(drafts.last, u64::max);
        let shared = Arc::new(Shared {
            files: self.files.clone(),
            kept: self.kept.clone(),
            others: self.others.clone(),
            turns: self.turns.clone(),
            now: Mutex::new(Now { drafts, ..Now::default() }),
            saving: Mutex::default(),
            state,
            shelf: to.shelf(),
            settings: to.settings().clone(),
        });
        to.tool(tools::Draft::new(shared.clone()));
        to.tool(tools::Try::new(shared.clone()));
        to.main_tool(tools::Offer::new(shared.clone()));
        to.main_tool(tools::Versions::new(shared.clone()));
        to.main_tool(tools::Back::new(shared.clone()));
        let names = self.files.names();
        let mut wrong = vec![];
        for base in names.iter().take(TOOLS) {
            let newest = self.files.versions(base).pop().unwrap_or_default();
            match self.files.read(base, newest) {
                Err(e) => wrong.push(format!("{e}. The tool is left out of this session.")),
                Ok(text) => {
                    let (name, at) = (format!("{PREFIX}{base}"), Arc::new(AtomicU64::new(newest)));
                    let spec = text.spec(&name);
                    to.main_tool(tools::Own::new(shared.clone(), base.clone(), spec.clone(), at.clone()));
                    shared.now().live.push(Live { base: base.clone(), name, spec, at, on_shelf: false });
                }
            }
        }
        if names.len() > TOOLS {
            wrong.push(format!("There are {} self-made tools, and only the first {TOOLS} are used.", names.len()));
        }
        for text in wrong {
            to.events().tell(&text, json!({"wrong": text}));
        }
        let (rules, asks) = (shared.clone(), shared);
        to.rule(move |look| rules.refuses(look));
        to.asks(move |look| asks.asks(look));
        Ok(())
    }
}
