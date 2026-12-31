//! An agent that grows with its user. It keeps a character of its own in `SELF.md`, notes on what works here, skills from
//! earlier work, and memory about people, projects and tasks. Each change is written into a journal, is told to the user by
//! the harness and not by the model, and can be taken back.
//!
//! It needs an agent with a folder. The program decides with
//! [`Config::shapes_self`](misan_harness::session::Config::shapes_self) whether the agent may change itself unasked. Each
//! part can be switched off alone, and then has no tools, no text in the prompt and no cost.

mod bring;
mod digest;
mod drafts;
mod elsewhere;
mod goal;
mod kinds;
mod known;
pub mod learned;
mod overdue;
mod program;
mod prompts;
mod recall;
mod review;
pub mod signs;
mod skills;
mod tidy;
mod topics;
mod voice;

pub use bring::{bring, Brought};
pub use drafts::{of as drafts, Draft};
pub use goal::{learn, went_over, Past};
pub use known::Known;
pub use program::{proof_failed, proof_had_failed, proof_passed, recent, take_back, Recent, Tried};
pub use review::{due, review, Done, Failed, Reviews};
pub use skills::proven;
pub use tidy::{tidy_due, tidy_up};

use futures::future::BoxFuture;
use learned::{By, Change, Learned, Why};
use misan_harness::guard::Job;
use misan_harness::layers::day;
use misan_harness::place::{with_labels, Place, BEFORE};
use misan_harness::plugin::{Called, Hooks, Plugin, Registry, Section, Skills, Then, Told};
use misan_harness::settings::{display, Decision, Paths, Settings, Subject};
use misan_harness::steer::Address;
use misan_harness::talk::Talk;
use misan_harness::tools::{Access, Output, Plan, Spec, Tool};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

/// Sizes, counts and times. They can be changed, but not by the agent.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Characters of `SELF.md`, of the practical notes in the prompt, and of what you did together.
    pub self_chars: usize,
    pub notes_chars: usize,
    pub together_chars: usize,
    /// Bytes of one note.
    pub note_bytes: usize,
    /// Learned skills, the bytes of one, and the bytes of their list.
    pub skills: usize,
    pub skill_bytes: usize,
    pub skill_list: usize,
    /// How many more conversations must speak for a trait than against it, before it becomes part of the character.
    pub conversations: usize,
    /// The share of `SELF.md` that a tidy-up can change, as one of so many parts.
    pub part_of_self: usize,
    /// Days without use until a skill is put away, and without news until a topic is.
    pub skill_days: u64,
    pub topic_days: u64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            self_chars: 3_000,
            notes_chars: 2_000,
            together_chars: 1_000,
            note_bytes: 600,
            skills: 50,
            skill_bytes: 12_000,
            skill_list: 4_000,
            conversations: 3,
            part_of_self: 5,
            skill_days: 60,
            topic_days: 90,
        }
    }
}

/// What a session with this plugin is for.
#[derive(Clone, Default)]
pub(crate) enum Mode {
    /// The user talks with the agent.
    #[default]
    Talk,
    /// The agent goes over a conversation. With `drafts`, what it changes about itself and its skills has to wait.
    Review {
        /// The last message that an earlier review saw.
        from: i64,
        drafts: bool,
        /// What was said there, and the profile as it is, to check what a review adds to it.
        talk: Arc<Talk>,
        profile: String,
        /// The folder that it was in.
        project: String,
        /// The review reads what other people wrote.
        others: bool,
        /// Others can read the conversation.
        shared: bool,
    },
    TidyUp { batch: String, drafts: bool, projects: Vec<String> },
    /// The agent goes over what other agents did for a goal of the user. All that comes of it has to wait, since nothing in it is the user's word.
    Goal { name: String, projects: Vec<String>, others: bool },
}

impl Mode {
    pub(crate) fn by(&self) -> By {
        match self {
            Mode::Talk => By::Talk,
            Mode::Review { .. } | Mode::Goal { .. } => By::Review,
            Mode::TidyUp { .. } => By::TidyUp,
        }
    }

    pub(crate) fn drafts(&self) -> bool {
        matches!(self, Mode::Review { drafts: true, .. } | Mode::TidyUp { drafts: true, .. } | Mode::Goal { .. })
    }

    /// What it goes over can hold text by others, though that stands in its task and is nothing that the session heard.
    pub(crate) fn has_others(&self) -> bool {
        matches!(self, Mode::Goal { others: true, .. })
    }

    /// Where all that the model of a review or a tidy-up gets to read was said.
    pub(crate) fn projects(&self) -> Option<Vec<String>> {
        match self {
            Mode::Talk => None,
            Mode::Review { project, .. } => Some(vec![project.clone()]),
            Mode::TidyUp { projects, .. } | Mode::Goal { projects, .. } => Some(projects.clone()),
        }
    }

    /// The goal that it goes over.
    pub(crate) fn name(&self) -> Option<String> {
        if let Mode::Goal { name, .. } = self { Some(name.clone()) } else { None }
    }

    pub(crate) fn batch(&self) -> Option<String> {
        if let Mode::TidyUp { batch, .. } = self { Some(batch.clone()) } else { None }
    }
}

/// The plugin. All parts are on by default.
#[derive(Clone)]
pub struct Growth {
    /// `SELF.md`, what the agent noticed, and how it talks.
    pub character: bool,
    /// Learned skills, and notes on what works here.
    pub skills: bool,
    /// Memory about people, projects and tasks. The session needs a memory for it.
    pub memory: bool,
    /// The project folders that the model of the conversation may see, or nothing for all. Drafts from others are not shown to it.
    pub folders: Option<Vec<PathBuf>>,
    pub limits: Limits,
    /// What says which day it is. Only tests set another one.
    pub clock: fn() -> SystemTime,
}

/// The same in a session that nobody sees.
pub(crate) struct Alone {
    pub growth: Growth,
    pub mode: Mode,
}

impl Plugin for Alone {
    fn name(&self) -> &str {
        "growth"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        self.growth.join(&self.mode, to)
    }
}

impl Default for Growth {
    fn default() -> Growth {
        Growth { character: true, skills: true, memory: true, folders: None, limits: Limits::default(), clock: SystemTime::now }
    }
}

/// What the tools of one session share.
#[derive(Clone)]
pub(crate) struct Here {
    pub learned: Learned,
    pub limits: Limits,
    pub mode: Mode,
    pub character: bool,
    pub skills: bool,
    pub folders: Option<Vec<PathBuf>>,
    pub session: String,
    pub utc_offset: i32,
    pub events: misan_harness::plugin::Events,
    /// Changes of `SELF.md` in this session.
    pub shaped: Arc<AtomicUsize>,
    /// A change of the character came back since it only said what not to do.
    pub turned: Arc<AtomicBool>,
    pub settings: Arc<Settings>,
    pub place: Option<Place>,
    pub address: Address,
}

impl Here {
    /// Whether others can read the conversation, so that only what was learned in it is recalled unasked.
    pub fn is_shared(&self) -> bool {
        self.place.as_ref().is_some_and(Place::is_shared)
    }

    pub fn is_open(&self, places: &[String]) -> bool {
        self.place.as_ref().is_none_or(|p| p.is_open(places))
    }

    /// Whether what is in this file is recalled here. One that is not there is.
    pub fn may_recall(&self, file: &str) -> bool {
        let text = if self.is_shared() { self.learned.read(file) } else { None };
        text.is_none_or(|t| self.is_open(&self.learned.places().of(file, Some(&t))))
    }

    /// The labels of what is written now.
    pub fn places(&self) -> Vec<String> {
        if !matches!(self.mode, Mode::TidyUp { .. }) {
            return self.place.as_ref().map(Place::labels).unwrap_or_default();
        }
        // It had all notes and drafts before it, and could load any skill.
        let of = self.learned.places();
        let files = self.learned.names("learned/notes", Some(".md")).into_iter().map(|n| voice::note_file(&n));
        let files = files.chain(skills::names(&self.learned).into_iter().map(|n| skills::file(&n)));
        let or_before = |l: Vec<String>| if l.is_empty() { vec![BEFORE.to_string()] } else { l };
        let texts = files.map(|f| of.of(&f, self.learned.read(&f).as_deref()));
        texts.chain(drafts::of(&self.learned).into_iter().map(|d| d.places)).map(or_before).fold(vec![], with_labels)
    }

    /// The same as [`Here::why`] for what may have waited as a draft. Its text stays as it was, so its labels do too.
    pub fn why_of(&self, reason: &str, evidence: String, others: bool, draft: Option<Draft>) -> Why {
        let why = self.why(reason, evidence, others);
        let Some(d) = draft else { return why };
        let before = if d.places.is_empty() { vec![BEFORE.to_string()] } else { d.places };
        Why { draft: Some(d.session).filter(|s| !s.is_empty()), places: Some(before), ..why }
    }

    pub fn why(&self, reason: &str, evidence: String, others: bool) -> Why {
        let (by, session, batch) = (self.mode.by(), self.session.clone(), self.mode.batch());
        Why { by, reason: reason.trim().into(), evidence, session, others, batch, draft: None, places: Some(self.places()), model: self.address.answered_by().map(|b| b.model) }
    }

    /// Tells the program about changes, without the model's help. Working notes are no news for the user, and it can tell them apart.
    pub fn tell(&self, changes: &[Change], undone: bool) {
        for c in changes {
            let (text, data) = (says(c, undone), json!(c));
            if topics::is_working_note(&c.file) { self.events.note(&text, data) } else { self.events.tell(&text, data) }
        }
    }
}

/// A change in a sentence for the user.
pub fn says(c: &Change, undone: bool) -> String {
    let what = match (c.file.as_str(), undone) {
        (learned::SELF, false) => "I changed something about myself".to_string(),
        (learned::SELF, true) => "I took back a change of myself".to_string(),
        (f, _) => {
            let mut parts = f.trim_start_matches("learned/").split('/');
            let (kind, name) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default().trim_end_matches(".md"));
            let kind = match kind {
                "skills" => "a skill, ",
                "notes" => "a note, ",
                "observations" => "something I noticed, ",
                _ => "",
            };
            let did = match (&c.after, undone) {
                (_, true) => "I took back a change of",
                (None, _) => "I put away",
                (Some(_), _) => "I wrote down",
            };
            format!("{did} {kind}{}", if name.is_empty() { f } else { name })
        }
    };
    let because = if c.evidence.is_empty() { String::new() } else { format!(" Because of: {}", c.evidence) };
    let others = if c.others { " Careful: this conversation had read text by others before." } else { "" };
    format!("{what} (change {}): {}{because}{others}", c.id, c.reason)
}

/// Which changes the user was already told about.
#[derive(Default, Deserialize, Serialize)]
struct ToldOf {
    last: u64,
    /// The drafts that are still there.
    #[serde(default)]
    drafts: Vec<u64>,
}

impl Plugin for Growth {
    fn name(&self) -> &str {
        "growth"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        self.join(&Mode::Talk, to)
    }
}

impl Growth {
    fn join(&self, mode: &Mode, to: &mut Registry) -> io::Result<()> {
        let offset = to.utc_offset();
        let shared = to.place().is_some_and(Place::is_shared);
        if matches!(mode, Mode::Talk) && (self.character || self.skills || self.memory) {
            to.hooks(NewDay { clock: self.clock, offset, last: Mutex::new(day((self.clock)(), offset)) });
        }
        if self.memory {
            kinds::all().into_iter().for_each(|k| to.memory_kind(k));
            if matches!(mode, Mode::Talk) && to.memories().are_there() {
                let more = if shared { format!("\n{}", prompts::SHARED) } else { String::new() };
                to.section(Section::new("How to use your memory", "This comes with the program.", 3_000, move || Some(format!("{}{more}", prompts::MEMORY))));
                to.hooks(recall::Recall(to.memories()));
            }
            // Without a folder, there is no place to note what the user was asked.
            if let (Mode::Talk, Some(folder)) = (mode, to.agent_folder()) {
                to.hooks(overdue::Overdue::new(Learned::new(folder, offset), to.memories(), self.clock, offset));
            }
        }
        if let Mode::Review { from, talk, profile, others, shared, .. } = mode {
            let (from, talk, profile, others, shared) = (*from, talk.clone(), profile.clone(), *others, *shared);
            to.rule(move |look| review::against(look, &talk, from, &profile, others, shared));
        }
        if let (Mode::Talk, Some(folder)) = (mode, to.agent_folder()) {
            review::begin(&Learned::new(folder, to.utc_offset()));
        }
        if let (Mode::Review { .. } | Mode::TidyUp { .. } | Mode::Goal { .. }, Some(folder)) = (mode, to.agent_folder()) {
            // Its prompt has none of the files of the agent.
            let learned = Learned::new(folder, offset);
            let from = "These files are the user's, and stay as they are. The agent has them in its prompt too, so don't repeat what they say.";
            to.section(Section::new("What the user wrote for the agent", from, GIVEN, move || given(&learned, shared)));
        }
        if !self.character && !self.skills {
            return Ok(());
        }
        let Some(folder) = to.agent_folder().map(Path::to_path_buf) else {
            let text = "it needs an agent with a folder. Without one, only the memory part works";
            return Err(io::Error::new(io::ErrorKind::InvalidInput, text));
        };
        let here = Arc::new(Here {
            learned: Learned::new(&folder, to.utc_offset()),
            limits: self.limits.clone(),
            mode: mode.clone(),
            character: self.character,
            skills: self.skills,
            folders: self.folders.clone(),
            session: to.session().into(),
            utc_offset: to.utc_offset(),
            events: to.events(),
            shaped: Arc::default(),
            turned: Arc::default(),
            settings: to.settings().clone(),
            place: to.place().cloned(),
            address: to.address(),
        });
        if shared {
            elsewhere::CLOSED.iter().for_each(|f| to.lock_away(&folder.join(f)));
        }
        // Only the tools here change this unasked.
        to.guard(&folder.join(learned::SELF));
        to.guard(&folder.join("learned"));
        let talks = matches!(mode, Mode::Talk);
        // A tidy-up has the card and all notes in its task.
        let reviews = matches!(mode, Mode::Review { .. } | Mode::Goal { .. });
        if self.character && reviews {
            let h = here.clone();
            let from = "This is the text that what=self changes, as it is now. It says how the agent talks with its user, and not how you work here.";
            to.section(Section::new("The character card (SELF.md)", from, self.limits.self_chars, move || h.learned.read(learned::SELF)));
        }
        if self.character && talks {
            let (h, l) = (here.clone(), &self.limits);
            let from = "You wrote this yourself, from your conversations with the user. This is your character and how you talk.";
            let read = move || h.learned.read(learned::SELF);
            to.section(Section::new("Who you are", from, l.self_chars, read).in_place_of(&["IDENTITY.md", "SOUL.md"]));
            let h = here.clone();
            let from = "One line for each conversation, the newest last. You wrote them.";
            to.section(Section::new("What you did together", from, l.together_chars, move || topics::together(&h)));
            let h = here.clone();
            to.section(Section::new("How to talk", "This comes with the program.", 4_000, move || Some(prompts::talk(&h))));
        }
        if self.skills {
            let h = here.clone();
            let from = "You wrote these notes in earlier work. They can be out of date.";
            if talks || reviews {
                to.section(Section::new("What works here", from, self.limits.notes_chars, move || voice::notes(&h)).for_all());
            }
            let h = here.clone();
            let rank = move |name: &str| skills::rank(&h, name);
            let all = Skills::new(folder.join("learned/skills"), skills::HEADING, self.limits.skill_list, rank);
            to.skills(if shared { all.only_as_skills() } else { all });
            to.main_tool(GrowthTool::new(skills::spec(), &here, skills::plan, skills::run));
        }
        to.main_tool(GrowthTool::new(voice::spec(&here), &here, voice::plan, voice::run));
        if matches!(mode, Mode::Talk) {
            // What changed elsewhere, and what waits, is for the user and not for all who read here. The program tells them.
            let since = since_then(&here).map_err(io::Error::other)?;
            if shared {
                to.main_tool(GrowthTool::new(elsewhere::spec(), &here, elsewhere::plan, elsewhere::run));
            } else {
                to.main_tool(GrowthTool::new(voice::undo_spec(), &here, voice::plan_undo, voice::run_undo));
            }
            if let Some(text) = since.filter(|_| !shared) {
                to.notices().send(text);
            }
            to.hooks(Watch { here, used: Mutex::default() });
        }
        Ok(())
    }
}

/// The most characters of the files that the user wrote for the agent, for those that go over its conversations.
const GIVEN: usize = 12_000;

/// The files in which the user says who the agent is and how it works. Its card stands in for the first two.
fn given(learned: &Learned, shared: bool) -> Option<String> {
    let has_card = learned.read(learned::SELF).is_some_and(|t| !t.trim().is_empty());
    let files = ["IDENTITY.md", "SOUL.md", "AGENTS.md", "USER.md"];
    let read = |f: &&str| Some(format!("## {f}\n{}", learned.read(f).filter(|t| !t.trim().is_empty())?.trim()));
    let files = &files[if has_card { 2 } else { 0 }..if shared { 3 } else { 4 }];
    let all: Vec<_> = files.iter().filter_map(read).collect();
    Some(all.join("\n\n")).filter(|t| !t.is_empty())
}

/// What changed while the user was not there. The program hears of it too.
fn since_then(here: &Here) -> Result<Option<String>, String> {
    let all: Vec<_> = [new_changes(here)?, new_drafts(here)?].into_iter().flatten().collect();
    Ok(Some(all.join("\n\n")).filter(|t| !t.is_empty()))
}

/// Drafts that only count once the user agrees.
fn new_drafts(here: &Here) -> Result<Option<String>, String> {
    let told = here.learned.kept::<ToldOf>("told").drafts;
    let new: Vec<_> = drafts::waiting(here).into_iter().filter(|d| !told.contains(&d.id)).collect();
    if new.is_empty() {
        return Ok(None);
    }
    let there: Vec<_> = drafts::of(&here.learned).iter().map(|d| d.id).collect();
    here.learned.keep("told", |t: &mut ToldOf| {
        t.drafts.retain(|id| there.contains(id));
        t.drafts.extend(new.iter().map(|d| d.id));
    })?;
    for d in &new {
        here.events.tell(&format!("I would like to keep this, if you agree. {}", d.says(&here.learned)), json!(d));
    }
    let all = drafts::list(here, &new, 5, 300);
    Ok(Some(format!(
        "Going over earlier conversations left drafts, which only count once the user agrees. The user was shown them. If they agree, \
         SelfChange with what=draft puts one into effect. If they don't want it, LearnedUndo with drop_draft drops it.{all}"
    )))
}

fn new_changes(here: &Here) -> Result<Option<String>, String> {
    if !here.learned.path("learned/journal.jsonl").exists() {
        return Ok(None);
    }
    let last = here.learned.kept::<ToldOf>("told").last;
    let mut new: Vec<_> = here.learned.journal().into_iter().filter(|c| c.id > last).collect();
    let Some(newest) = new.last().map(|c| c.id) else { return Ok(None) };
    here.learned.keep("told", |t: &mut ToldOf| t.last = newest)?;
    new.retain(|c| matches!(c.by, By::Review | By::TidyUp));
    // What a page could have put there comes first.
    new.sort_by_key(|c| (!c.others, c.id));
    here.tell(&new, false);
    new.retain(|c| !topics::is_working_note(&c.file));
    if new.is_empty() {
        return Ok(None);
    }
    let all: String = new.iter().take(20).map(|c| format!("\n- {}", says(c, false))).collect();
    let more = if new.len() > 20 { format!("\n[and {} more]", new.len() - 20) } else { String::new() };
    Ok(Some(format!(
        "Since the last talk you went over earlier conversations and changed this. The user was shown the same list, so mention it \
         only if it fits. LearnedUndo takes a change back.{all}{more}"
    )))
}

/// Looks at which learned skills are used, and whether the user corrects the agent after that.
struct Watch {
    here: Arc<Here>,
    /// The skills used since the user's last message.
    used: Mutex<Vec<String>>,
}

impl Hooks for Watch {
    fn after_call<'a>(&'a self, c: &'a Called<'a>) -> BoxFuture<'a, Then> {
        Box::pin(async move {
            let name = c.input["skill"].as_str().map(|n| n.trim().trim_start_matches('/'));
            if let Some(name) = name.filter(|n| c.agent.name.is_none() && c.tool == "Skill" && !c.error && learned::is_name(n)) {
                if self.here.skills && self.here.learned.read(&skills::file(name)).is_some() {
                    skills::used(&self.here, name);
                    self.used.lock().unwrap_or_else(PoisonError::into_inner).push(name.into());
                }
            }
            Then::GoOn
        })
    }

    fn user_message<'a>(&'a self, m: &'a Told<'a>) -> BoxFuture<'a, Then> {
        Box::pin(async move {
            let used = std::mem::take(&mut *self.used.lock().unwrap_or_else(PoisonError::into_inner));
            if signs::corrects(m.text) {
                used.iter().for_each(|n| skills::was_corrected(&self.here, n));
            }
            Then::GoOn
        })
    }
}

/// Tells the agent of a new day, since the prompt only has the one on which the conversation began. Else "tomorrow" would be wrong after
/// midnight.
struct NewDay {
    clock: fn() -> SystemTime,
    offset: i32,
    /// The last day that the agent heard of.
    last: Mutex<String>,
}

impl Hooks for NewDay {
    fn user_message<'a>(&'a self, _: &'a Told<'a>) -> BoxFuture<'a, Then> {
        Box::pin(async {
            let today = day((self.clock)(), self.offset);
            let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
            if *last == today {
                return Then::GoOn;
            }
            *last = today.clone();
            Then::Note(format!("It is {today} by now."))
        })
    }
}

/// Also gives the files that it can change.
type PlanOf = fn(&Here, &Value) -> Result<(Plan, Vec<String>), String>;
type RunOf = fn(&Here, &Job) -> Result<String, String>;

/// A tool of this plugin.
pub(crate) struct GrowthTool {
    spec: Spec,
    here: Arc<Here>,
    plan: PlanOf,
    run: RunOf,
}

impl GrowthTool {
    fn new(spec: Spec, here: &Arc<Here>, plan: PlanOf, run: RunOf) -> GrowthTool {
        GrowthTool { spec, here: here.clone(), plan, run }
    }
}

impl Tool for GrowthTool {
    fn spec(&self) -> &Spec {
        &self.spec
    }
    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        let (mut plan, files) = (self.plan)(&self.here, input)?;
        // The user can keep one elsewhere, with a link to it. There it is their file, for which their rules hold.
        let outside: Vec<_> = self.here.learned.outside(&files).iter().map(|p| display(p)).collect();
        if !outside.is_empty() {
            let (paths, all) = (Paths::of(project, outside.iter().map(String::as_str))?, outside.join(", "));
            if ["Edit", "Write"].iter().any(|t| self.here.settings.decide(t, &Subject::Paths(&paths), &[]) == Decision::Deny) {
                return Err(format!("The user's settings let no agent change {all}, where a link in your folder leads. Tell the user."));
            }
            let more = plan.says.take().map(|s| format!("\n\n{s}")).unwrap_or_default();
            plan.says = Some(format!("A link in the agent's folder leads to {all}, so this changes that file.{more}"));
            (plan.access, plan.always_ask) = (Access::Change(paths), true);
        }
        Ok(plan)
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (here, run) = (Here { learned: self.here.learned.with_yes(job.paths()), ..(*self.here).clone() }, self.run);
        misan_harness::tools::blocking(move || match run(&here, &job) {
            Ok(text) => Output::ok(text),
            Err(e) => Output::error(e),
        })
    }
}
