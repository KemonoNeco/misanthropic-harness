//! What a plugin can put into the prompt, the list of skills and the memory, and how it speaks to the program.

use crate::agent::{Event, Listener};
use crate::memory::Memory;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

/// A part of the system prompt that a plugin writes, such as notes that the agent keeps. It is marked as not the user's word.
/// It is read when the session starts and again whenever the conversation is summed up. In between, the prompt stays the
/// same, so that the service can use its cache.
#[derive(Clone)]
pub struct Section {
    pub(crate) title: String,
    pub(crate) from: String,
    pub(crate) most: usize,
    pub(crate) for_all: bool,
    pub(crate) in_place_of: Vec<String>,
    pub(crate) read: Arc<dyn Fn() -> Option<String> + Send + Sync>,
}

impl Section {
    /// `from` says who wrote it, in a sentence for the model. `most` is the most characters of it. `read` gives the text, or
    /// nothing if there is none now, which leaves the section out.
    pub fn new(title: &str, from: &str, most: usize, read: impl Fn() -> Option<String> + Send + Sync + 'static) -> Section {
        Section { title: title.into(), from: from.into(), most, for_all: false, in_place_of: vec![], read: Arc::new(read) }
    }

    /// Sub-agents get it too. Without this, only the main agent does.
    pub fn for_all(mut self) -> Section {
        self.for_all = true;
        self
    }

    /// Leaves out these files of the agent's folder, such as `SOUL.md`, as long as this section has a text.
    pub fn in_place_of(mut self, files: &[&str]) -> Section {
        self.in_place_of = files.iter().map(|f| f.to_string()).collect();
        self
    }
}

/// Where a skill of a [`Skills`] folder stands in the list, and what is said about it there.
#[derive(Clone, Debug, Default)]
pub struct Rank {
    /// The highest come first.
    pub rank: u64,
    pub note: Option<String>,
    /// It is not in the list and can't be loaded, such as one from a [place](crate::place) that is not for here.
    pub hidden: bool,
}

/// A folder with skills that has a heading and room of its own in the list, so that they take none from the user's. A skill
/// of the user counts before one of the same name in here.
#[derive(Clone)]
pub struct Skills {
    pub(crate) folder: PathBuf,
    pub(crate) heading: String,
    pub(crate) most: usize,
    pub(crate) rank: Arc<dyn Fn(&str) -> Rank + Send + Sync>,
    pub(crate) alone: bool,
}

impl Skills {
    /// `most` is the most bytes of the list. `rank` gets the name of each skill.
    pub fn new(folder: PathBuf, heading: &str, most: usize, rank: impl Fn(&str) -> Rank + Send + Sync + 'static) -> Skills {
        Skills { folder, heading: heading.into(), most, rank: Arc::new(rank), alone: false }
    }

    /// Only the skill tool reads this folder, also if it is locked away from all others, and it asks for the rank again each time: one that is
    /// hidden by then can't be loaded.
    pub fn only_as_skills(self) -> Skills {
        Skills { alone: true, ..self }
    }
}

/// How a memory stands in the list at the start of a session.
#[derive(Clone, Debug, PartialEq)]
pub enum Shown {
    /// The newest of its kind comes with its whole text. No memory of the kind can be longer than this many bytes.
    Whole(usize),
    /// One line, with this added. Those with `first` come before all others, sorted by it.
    Line { note: String, first: Option<String> },
    /// Not at all. MemoryRead still finds it.
    Not,
}

/// A kind of memory besides the plain ones, such as one about people.
#[derive(Clone)]
pub struct MemoryKind {
    pub(crate) name: String,
    pub(crate) about: String,
    pub(crate) for_all: bool,
    pub(crate) fields: Vec<(String, String)>,
    pub(crate) whole: Option<usize>,
    pub(crate) shown: Arc<dyn Fn(&BTreeMap<String, String>) -> Result<Shown, String> + Send + Sync>,
}

impl MemoryKind {
    /// `about` tells the model what belongs here. `for_all` says that it is for all projects, and else for one.
    pub fn new(name: &str, about: &str, for_all: bool) -> MemoryKind {
        let shown = Arc::new(|_: &BTreeMap<_, _>| Ok(Shown::Line { note: String::new(), first: None }));
        MemoryKind { name: name.into(), about: about.into(), for_all, fields: vec![], whole: None, shown }
    }

    /// A field that such a memory can have, such as `due`, with what the model is told about it.
    pub fn field(mut self, name: &str, about: &str) -> MemoryKind {
        self.fields.push((name.into(), about.into()));
        self
    }

    /// The newest one comes whole at the start of each session, up to this many bytes.
    pub fn whole(mut self, most: usize) -> MemoryKind {
        self.whole = Some(most);
        self.shown = Arc::new(move |_| Ok(Shown::Whole(most)));
        self
    }

    /// Says from its fields how a memory is listed. An error says what is wrong with them, and then it is not saved.
    pub fn shown(mut self, by: impl Fn(&BTreeMap<String, String>) -> Result<Shown, String> + Send + Sync + 'static) -> MemoryKind {
        self.shown = Arc::new(by);
        self
    }
}

/// One memory, as its file is now.
#[derive(Clone, Debug, PartialEq)]
pub struct Remembered {
    pub name: String,
    pub about: String,
    pub fields: BTreeMap<String, String>,
    /// No two memories have the same.
    pub file: PathBuf,
}

/// Reads memories for a plugin.
#[derive(Clone)]
pub struct Memories(pub(crate) Option<Arc<Memory>>);

impl Memories {
    /// Those of this kind for the project and for all projects, the newest first. The fields of a kind that a plugin adds are known once all
    /// plugins are registered, so ask from a hook or a tool.
    pub fn of_kind(&self, kind: &str) -> Vec<Remembered> {
        self.0.iter().flat_map(|m| m.of_kind(kind)).collect()
    }

    /// Whether the session has a memory.
    pub fn are_there(&self) -> bool {
        self.0.is_some()
    }

    /// All but the profile that the conversation does not hold as they are now, each with its text. It holds one that the model read or saved
    /// since the last summary.
    pub fn out_of_sight(&self) -> Vec<(Remembered, String)> {
        self.0.iter().flat_map(|m| m.out_of_sight()).collect()
    }

    /// The text of these memories for the model, in at most about `most` bytes. They count as read from then on, so pass it on.
    pub fn bring_up(&self, files: &[PathBuf], most: usize) -> String {
        self.0.iter().map(|m| m.bring_up(files, most)).collect()
    }
}

/// Tells the program something, for its user. The model does not hear it.
#[derive(Clone)]
pub struct Events {
    pub(crate) plugin: String,
    pub(crate) to: Option<Listener>,
}

impl Events {
    /// Whether the program listens. For what is told only once: else nobody would ever hear it.
    pub fn is_heard(&self) -> bool {
        self.to.is_some()
    }

    /// `data` is for programs that know the plugin.
    pub fn tell(&self, text: &str, data: Value) {
        if let Some(l) = &self.to {
            l.hear(&Event::Plugin { plugin: self.plugin.clone(), text: text.into(), data });
        }
    }

    /// The same for what is no news, such as a working note. The program can show it somewhere, and need not disturb the user.
    pub fn note(&self, text: &str, data: Value) {
        if let Some(l) = &self.to {
            l.hear(&Event::Noted { plugin: self.plugin.clone(), text: text.into(), data });
        }
    }
}
