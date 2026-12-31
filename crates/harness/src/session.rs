//! Puts a session together: the tools, the guard and what they share.

use crate::agent::{Agent, Event, Keep, Options, Renew, Slot, Summaries};
use crate::decisions::PartOf;
use crate::features::Feature;
use crate::guard::{Approver, Case, Guard, Offers, OneAtATime, Refusals, Reviewer, Shared, Verdict};
use crate::model::{Asker, Heard, Model, ModelError, Part, Reply, Request};
use crate::history::History;
use crate::layers::{self, Around, Piece, Prompt, Role};
use crate::local::{self, LocalOnly, Reach};
use crate::loops::{self, Limits, LoopGuard};
use crate::memory::{self, Memory};
use crate::place::{self, Place};
use crate::plugin::{Base, Onlooker, Plugin, Registry, Section, States, Unasked, JUDGE, LOOKS, RESERVED, STATE};
use crate::record::{About, Asked, Counts, CountsAs, Recorder};
use crate::requests::Requests;
use crate::retry::{self, Retries, Tries, Try};
use crate::review::{ModelReviewer, Review};
use crate::settings::{display, Settings};
use crate::steer::{Address, Steer};
use crate::store::{aside, json, new_id, project_name, Old, Saved, Saver, Store};
use crate::tools::shelf::{Held, Shelves};
use crate::tools::{
    agents, background, computer, findings, history, jobs, lsp, mcp, mcp_add, memory as memory_tools, skill, talk, todo, web, workflow,
    worktree,
};
use crate::tools::{cut, Tool};
use crate::wire::Wire;
use futures::future::{BoxFuture, OptionFuture};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError, TryLockError, Weak};

/// Everything a session can be given. Only the first three have no default.
pub struct Config {
    pub model: Arc<dyn Model>,
    pub settings: Settings,
    pub approver: Arc<dyn Approver>,
    /// Decides on calls that no rule covers. Without one, the user is asked.
    pub reviewer: Option<Arc<dyn Reviewer>>,
    pub record: Recorder,
    /// What the main agent counts as in the record and in what the session took, such as `planner`, where a program has several. Its sub-agents,
    /// summaries and side tasks keep their own names. Default: the one that the user talks with.
    pub counts_as: CountsAs,
    /// Keeps the requests to models as they went out, with the replies, if it is on. The agent can't read them nor change
    /// anything about it, also not what an earlier session left there. Only the program can set this, for its user. Default: none.
    pub requests: Option<Requests>,
    /// The larger work that this session belongs to, such as a goal. The history of decisions ([`crate::decisions`]) names it, also for the
    /// calls of sub-agents. A plugin finds it at [`Registry::part_of`]. Default: none.
    pub part_of: PartOf,
    /// The share of the calls that a model allowed of which is kept what there was to see, for the user to check. See [`crate::seen`]. Default:
    /// [`SHARE`](crate::seen::SHARE).
    pub sample: f64,
    pub options: Options,
    /// Tools whose schema the model only gets when it asks for it through ToolSearch. This keeps requests small. But
    /// each time a tool is loaded, most services can't use their cache for the next request, and the whole conversation
    /// costs its full price once more. Only newer Claude models can add a tool without that. So hold back only what most
    /// conversations never need.
    pub hold_back: Vec<String>,
    /// Folders with skills. Of several with the same name, the first counts. Default: `.claude/skills` in the home
    /// folder and in the project.
    pub skills: Vec<PathBuf>,
    /// MCP servers to connect to when the session starts. One that fails is reported to the agent. With a `store`, the user
    /// is asked once if a tool describes itself differently than in an earlier session of the project.
    pub mcp: Vec<mcp::Server>,
    /// Lets the main agent propose more MCP servers while it works, with the tool McpAdd. The user is asked about the exact program or
    /// address each time, whatever their rules allow, and without a yes nothing starts and nothing is connected to. Such a server gets
    /// no key of the environment and ends with the session. See [`Agent::added_servers`]. Default: false.
    pub mcp_add: bool,
    /// Servers that the user agreed to elsewhere for this session too. They come as if the agent had just proposed them and the user said yes: only
    /// to the main agent, and [`Shelf::end_server`](crate::plugin::Shelf::end_server) takes them away. This needs `mcp_add`.
    pub mcp_agreed: Vec<mcp::Agreed>,
    /// Language servers for the LSP tool. Take these only from the user, never from a project.
    pub lsp: Vec<lsp::Server>,
    /// Reads web pages for the agents. Without one, the session's model does.
    pub page_reader: Option<Arc<dyn Model>>,
    /// Sums up long conversations. Without one, the session's model does.
    pub summaries: Option<Summaries>,
    /// Lets a model decide on calls that no rule covers, unless `reviewer` is set.
    pub review: Option<Review>,
    /// Judges for plugins whether something is done. Without one, the session's model does.
    pub judge: Option<Arc<dyn Model>>,
    /// The models that the settings of an agent can name.
    pub models: HashMap<String, Arc<dyn Model>>,
    /// The folder with the agents that the user defined, each in a folder of its name. See [`layers`](crate::layers).
    pub agents: Option<PathBuf>,
    /// Which of them this session is with. What its `agent.toml` says counts more than the fields here. Default: none, or the
    /// one that a resumed session is with.
    pub agent: Option<String>,
    /// Puts the harness's own instructions, the surroundings and the rules of the project before and after
    /// [`Options::system`]. Without this, there is only that text, with what plugins add. Default: true.
    pub layered: bool,
    /// When to step in if an agent repeats itself without getting on. `None` never does.
    pub loops: Option<Limits>,
    /// Where the session is saved. It must not lie in the project. Without one, nothing is saved.
    pub store: Option<Store>,
    /// The folder in which agents keep what later sessions should know: one part for this project, one for all. It must not
    /// lie in the project. Without one, or with [`Feature::Memory`] in `off`, there is no memory.
    pub memory: Option<PathBuf>,
    /// Where the conversation takes place, for an agent that several places share. What it saves gets the label of it, and in one that others
    /// can read, it recalls only what it learned there, unless its user asks for the rest. Default: none, so without labels and limits.
    pub place: Option<Place>,
    /// Lets the main agent change what it wrote about itself without asking each time, with the tools of plugins that say so
    /// in [`Plan::shapes_self`](crate::tools::Plan::shapes_self). Text that is copied from the web is still asked about, and so
    /// are the files of the user. Only the program can set this, for its user. Default: false.
    pub shapes_self: bool,
    /// Parts of the harness that this session does without.
    pub off: Vec<Feature>,
    /// The id of a saved session to go on with. Then the system prompt is the one that it had.
    pub resume: Option<String>,
    /// Searches the web. Without one, there is no WebSearch.
    pub search: Option<Arc<dyn web::Search>>,
    /// The desktop that the agent may use. Sub-agents don't get it, since there is only one mouse.
    pub screen: Option<Arc<dyn computer::Screen>>,
    /// Gets what a code review found. The ReportFindings tool is only there when this is set.
    pub findings: Option<findings::Receiver>,
    /// How many minutes the user's clock is ahead of UTC, for the date that the agent is told. Without it, that is in UTC.
    pub utc_offset: Option<i32>,
    /// The only tools that the agent and those that it starts get, besides what their `agent.toml` says. Default: all.
    pub tools: Option<Vec<String>>,
    /// Goes over this saved session, for example to learn from it. The new one starts empty and is not saved. It takes over
    /// what the user said there, what was refused, and which text was by others, so that these hold here too. What
    /// [`Job::talk`](crate::guard::Job::talk) gives is the saved one. The models and limits of this configuration count, not
    /// those of the agent. The program gives the task as a notice, since it is not the user's word.
    pub over: Option<String>,
    /// Whether only models, search services and MCP servers on this computer may be used, or on the list of the user. It is saved with
    /// the session. Without a word here, one that goes on, or that this one goes [over](Config::over), keeps what it was saved with.
    pub reach: Option<Reach>,
    /// What was declined or blocked in other sessions, from their [`Address::refusals`], such as those that worked on the same task. It
    /// counts as refused here too, also on top of what a session that goes on was saved with. So the user is asked about a call that
    /// they declined there, whatever their rules allow, and it can't be handed to another agent. It only ever restricts.
    pub refused: Refusals,
    /// Hears of each web request that the session makes itself, with all that is in it. See [`wire`](crate::wire).
    pub wire: Option<Arc<dyn Wire>>,
    /// Files that agents of other sessions wrote, such as those that worked on the same task. A command that runs one is looked at with what is
    /// in it, as if this session had written it.
    pub written: Vec<PathBuf>,
    /// Features beyond the base, in the order in which they register.
    pub plugins: Vec<Arc<dyn Plugin>>,
}

/// Tools that most conversations never need.
const HELD: &[&str] = &[
    "EnterWorktree",
    "ExitWorktree",
    "ListMcpResourcesTool",
    "LSP",
    "Monitor",
    "NotebookEdit",
    "ReadMcpResourceDirTool",
    "ReadMcpResourceTool",
    "Workflow",
    "computer",
];

impl Config {
    pub fn new(model: Arc<dyn Model>, settings: Settings, approver: Arc<dyn Approver>) -> Config {
        let places = std::env::home_dir().into_iter().chain([settings.project().into()]);
        let skills = places.map(|p| p.join(".claude/skills")).collect();
        Config {
            model,
            settings,
            approver,
            reviewer: None,
            record: Recorder::off(),
            counts_as: CountsAs::Talk,
            requests: None,
            part_of: PartOf::default(),
            sample: crate::seen::SHARE,
            options: Options::default(),
            hold_back: HELD.iter().map(|s| s.to_string()).collect(),
            skills,
            mcp: vec![],
            mcp_add: false,
            mcp_agreed: vec![],
            lsp: vec![],
            page_reader: None,
            summaries: None,
            review: None,
            judge: None,
            models: HashMap::new(),
            agents: None,
            agent: None,
            layered: true,
            loops: Some(Limits::default()),
            store: None,
            memory: None,
            place: None,
            shapes_self: false,
            off: vec![],
            resume: None,
            search: None,
            screen: None,
            findings: None,
            utc_offset: None,
            tools: None,
            over: None,
            reach: None,
            refused: Refusals::default(),
            wire: None,
            written: vec![],
            plugins: vec![],
        }
    }
}

/// The model that a session uses now.
fn current(slot: &Slot) -> Arc<dyn Model> {
    slot.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// A model for a side task: one of its own, or the one of the session. The record shows what that costs, under its name.
struct Helper {
    name: &'static str,
    own: Option<Arc<dyn Model>>,
    session: Slot,
    record: Arc<Recorder>,
    retries: Retries,
    saver: Option<Saver>,
    asker: Asker,
}

impl Helper {
    fn model(&self) -> Arc<dyn Model> {
        self.own.clone().unwrap_or_else(|| current(&self.session))
    }
}

impl Model for Helper {
    fn name(&self) -> &str {
        self.name
    }
    fn behind(&self) -> String {
        self.model().behind()
    }
    fn window(&self) -> Option<u64> {
        self.model().window()
    }
    fn is_local(&self) -> bool {
        self.model().is_local()
    }
    fn address(&self) -> Option<String> {
        self.model().address()
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let model = self.model();
        Box::pin(async move {
            Counts::is_done();
            let name = Some(self.name.into());
            let mut attempt = 0;
            let mut each = |Try { result, took, heard, .. }: Try<'_>| {
                attempt += 1;
                let (model, about, request) = (model.name(), About::Helper, &r);
                self.record.asked(name.as_ref(), Asked { model, about, attempt, request, result, took, heard });
            };
            let mut tries = Tries::default();
            let saver = self.saver.as_ref();
            let mut heard = |t: &str| heard(t);
            let ask = retry::ask(saver, model.as_ref(), r, &self.retries, &mut tries, &mut heard, &mut each);
            self.asker.clone().asks(ask).await
        })
    }
}

/// Any reviewer, which may ask a model too. What it waits for here takes nothing from the time that a review may take.
struct Ready(Arc<dyn Reviewer>, Option<Saver>, Asker);

impl Reviewer for Ready {
    fn model(&self) -> String {
        self.0.model()
    }
    fn review<'a>(&'a self, case: &'a Case) -> BoxFuture<'a, Option<Verdict>> {
        Box::pin(async move {
            if let Some(Err(e)) = OptionFuture::from(self.1.as_ref().map(Saver::ready)).await {
                return Some(Verdict::Failed(e.message));
            }
            self.2.clone().asks(self.0.review(case)).await
        })
    }
}

/// Holds back the named tools, and those that ask for it, and adds ToolSearch, if there is anything to find or can be later.
fn hold_back(tools: Vec<Arc<dyn Tool>>, names: &[String], shelves: Option<Arc<Shelves>>) -> Vec<Arc<dyn Tool>> {
    let held = |t: &Arc<dyn Tool>| t.deferred() || names.contains(&t.spec().name);
    let list: Vec<_> = tools.iter().filter(|t| held(t)).map(|t| (t.spec().clone(), t.kind())).collect();
    let hide = |t: Arc<dyn Tool>| if held(&t) { Arc::new(Held(t, Arc::default())) as Arc<dyn Tool> } else { t };
    let mut tools: Vec<_> = tools.into_iter().map(hide).collect();
    if !list.is_empty() || shelves.is_some() {
        tools.push(Arc::new(talk::ToolSearch::new(list, shelves)));
    }
    tools
}

fn wrong(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

fn damaged(e: serde_json::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("The saved session can't be read: {e}"))
}

/// A named model for what it is to do here.
fn taking(model: Arc<dyn Model>, part: Part) -> Arc<dyn Model> {
    model.taking(part).unwrap_or(model)
}

/// The model of this name, for an agent that names one.
fn named(models: &HashMap<String, Arc<dyn Model>>, name: Option<&String>) -> io::Result<Option<Arc<dyn Model>>> {
    let find = |n: &String| models.get(n).cloned().ok_or_else(|| wrong(format!("An agent names the model {n:?}, but there is none.")));
    name.map(find).transpose()
}

fn with_limits(options: &mut Options, role: &Role) {
    options.max_steps = role.max_steps.unwrap_or(options.max_steps);
    options.max_output = role.max_output.or(options.max_output);
    options.compact_at = role.compact_at.or(options.compact_at);
}

/// The tools that a role may use.
fn only(tools: Vec<Arc<dyn Tool>>, role: &Role) -> Vec<Arc<dyn Tool>> {
    let Some(names) = &role.tools else { return tools };
    tools.into_iter().filter(|t| names.iter().any(|n| n.eq_ignore_ascii_case(&t.spec().name))).collect()
}

/// The tools without those of what is switched off.
fn without(mut tools: Vec<Arc<dyn Tool>>, off: &[Feature]) -> Vec<Arc<dyn Tool>> {
    tools.retain(|t| !off.iter().any(|f| f.tools().contains(&t.spec().name.as_str())));
    tools
}

/// Takes over what the user said and what was refused.
fn restore(shared: &Shared, old: &Old) -> io::Result<()> {
    let (user, known) = (old.state("user")?.unwrap_or_default(), old.state("known")?.unwrap_or_default());
    shared.restore(user, known, &old.state("refused")?.unwrap_or_default());
    Ok(())
}

/// The state with the names of the MCP servers that were added while the session ran.
const SERVERS: &str = "servers";

/// What makes sub-agents of one role different.
struct SubAgent {
    folder: Option<layers::Agent>,
    model: Option<Arc<dyn Model>>,
    summaries: Option<Summaries>,
    reviewer: Option<Arc<dyn Reviewer>>,
    options: Options,
    /// Its system prompt, which a summary of the main agent's conversation renews.
    prompt: Arc<Mutex<Prompt>>,
    tools: Vec<Arc<dyn Tool>>,
    look: Vec<Arc<dyn Tool>>,
}

/// What the agent has to know when its session goes on.
fn since_then(
    old: &Old,
    next: Option<(u64, Vec<String>)>,
    agents: &[String],
    servers: &[String],
    worktree: Option<&PathBuf>,
    utc_offset: Option<i32>,
) -> String {
    let list = |all: &[String]| cut(&all.join(", "), 2_000).to_string();
    let mut text = format!(
        "This session goes on after the program was started anew. Today is {}. Read a file again before you change it. What was \
         approved before counts no longer, and what was declined or blocked still does.",
        layers::today(utc_offset)
    );
    if let Some((_, tasks)) = next.filter(|(_, tasks)| !tasks.is_empty()) {
        text += &format!(" These background tasks are gone, and their numbers mean nothing now: {}.", list(&tasks));
    }
    if !agents.is_empty() {
        text += &format!(" Your agents are gone: {}.", list(agents));
    }
    if !servers.is_empty() {
        let names = servers.iter().map(|n| cut(n, 100).to_string()).collect::<Vec<_>>();
        text += &format!(" These MCP servers, which were added while you worked, are gone with their tools: {}.", list(&names));
    }
    if let Some(p) = worktree {
        text += &format!(" You were in the worktree {}. Now you are back in the project folder. To go on there, enter it by its path.", display(p));
    }
    if old.begun.iter().any(|(_, r)| r.is_none()) {
        text += " A call was running when the program ended. Check what it did before you make it again.";
    }
    text
}

/// Stops the background tasks of a session that does not start, since a plugin may have started some already.
struct Unstarted(Option<Arc<jobs::Jobs>>);

impl Drop for Unstarted {
    fn drop(&mut self) {
        self.0.iter().for_each(|jobs| jobs.stop_all());
    }
}

/// The worktree that the session is in. `None` if that is not known yet: a call that was left behind may still make or
/// remove one, which can take git long. Nobody waits for that, and what was saved of it stays until that call has ended.
fn works_in(place: &worktree::Place) -> Option<Option<PathBuf>> {
    let place = match place.try_lock() {
        Ok(place) => place,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => return None,
    };
    Some(place.as_ref().map(|t| t.path().to_path_buf()))
}

/// Whether a session in this project can have its memory in this folder. If not, one with it does not start.
pub fn can_remember(folder: &Path, project: &Path) -> bool {
    memory::check(folder, project).is_ok()
}

pub async fn start(mut c: Config) -> io::Result<Agent> {
    // What there is of the session already.
    if let Some(s) = &c.store {
        let project = c.settings.project().canonicalize()?;
        if let Some(f) = [Some(s.folder()), s.server()].into_iter().flatten().find(|f| f.starts_with(&project)) {
            return Err(wrong(format!("Saved sessions must not lie in the project, but {} does.", display(f))));
        }
        c.settings.guard(s.folder());
        // Its password opens all sessions, and its files hold them.
        if let Some(folder) = s.server() {
            c.settings.lock_away(folder).map_err(wrong)?;
        }
    }
    if let Some(folder) = &c.memory {
        memory::check(folder, c.settings.project())?;
        c.settings.guard_instructions(folder);
        // The files hold what the tools would leave out.
        if c.place.as_ref().is_some_and(Place::is_shared) {
            c.settings.lock_away(folder).map_err(wrong)?;
        }
    }
    let hidden = c.settings.env.hidden.clone();
    if let Some(r) = &c.requests {
        let project = c.settings.project().canonicalize()?;
        if r.is_on() && r.folder().starts_with(&project) {
            return Err(wrong(format!("Kept requests must not lie in the project, but {} does.", display(r.folder()))));
        }
        c.settings.lock_away(r.folder()).map_err(wrong)?;
        r.hides(&hidden);
    }
    let file = c.record.file().map(Path::to_path_buf);
    let (saver, old) = match (&c.store, &c.resume) {
        (None, Some(_)) => return Err(wrong("To go on with a session, its store is needed.".into())),
        (None, None) => (None, None),
        (Some(s), Some(id)) => {
            let (s, which, events, file) = (s.clone(), id.clone(), c.options.events.clone(), file.clone());
            let resume = move || {
                // Its last agent may just have gone.
                s.until_saved(&which, &|| {
                    let why = format!("This program is still saving what the session {which} did last. It opens once that is done.");
                    events.iter().for_each(|l| l.hear(&Event::NotSaved { why: why.clone() }));
                });
                let resumed = s.resume(&which, hidden)?;
                file.iter().try_for_each(|f| s.note_record(&which, f))?;
                io::Result::Ok(resumed)
            };
            let (saver, old) = aside(resume).await??;
            let saver = saver.telling(c.options.events.clone());
            let project = project_name(c.settings.project());
            let session = old.session.as_ref().ok_or(io::ErrorKind::NotFound)?;
            if session.project != project {
                return Err(wrong(format!("The session {id} belongs to the project {}, not to {project}.", session.project)));
            }
            if c.agent.as_ref().is_some_and(|a| Some(a) != session.agent.as_ref()) {
                return Err(wrong(format!("The session {id} is not with this agent.")));
            }
            c.agent = session.agent.clone();
            (Some(Arc::new(saver)), Some(old))
        }
        (Some(_), None) if c.over.is_some() => (None, None),
        (Some(s), None) => {
            let (s, project, agent) = (s.clone(), c.settings.project().to_path_buf(), c.agent.clone());
            let (place, file) = (c.place.as_ref().map(|p| p.label().to_string()), file.clone());
            let saver = aside(move || s.begin_at(&project, agent.as_deref(), place.as_deref(), file, hidden)).await??;
            (Some(Arc::new(saver.telling(c.options.events.clone()))), None)
        }
    };

    let over = match (&c.store, &c.over) {
        (_, None) => None,
        (Some(s), Some(id)) if old.is_none() => {
            let (s, which) = (s.clone(), id.clone());
            let (session, over, talk) = aside(move || {
                let session = s.get(&which)?;
                file.iter().try_for_each(|f| s.note_record(&which, f))?;
                io::Result::Ok((session.clone(), s.read(session)?, s.talk(&which)?))
            }).await??;
            if session.project != project_name(c.settings.project()) {
                return Err(wrong(format!("The session {id} belongs to the project {}.", session.project)));
            }
            c.agent = session.agent.clone();
            Some((over, talk, id.clone()))
        }
        _ => return Err(wrong("To go over a session, its store is needed, and none to go on with.".into())),
    };
    let past = match (&over, &c.store) {
        (Some((_, _, id)), Some(s)) => Some(History::over(s, id, c.agent.clone(), c.settings.project()).at(c.place.clone())),
        _ => saver.as_ref().map(|s| History::of(s, c.agent.clone(), c.settings.project()).at(c.place.clone())),
    }
    .map(Arc::new);

    if let (Some(p), Some(before)) = (&c.place, old.as_ref().or(over.as_ref().map(|(o, ..)| o))) {
        p.has_recalled(before.state::<Vec<String>>(place::KEY)?.unwrap_or_default());
    }

    // Who the agent is, and which agents it can start.
    let me = match (&c.agents, &c.agent) {
        (_, None) => None,
        (None, Some(a)) => return Err(wrong(format!("The agent {a} needs the folder with the agents."))),
        (Some(folder), Some(a)) => Some(layers::Agent::load(folder, a)?),
    };
    let team_folders = c.agents.as_ref().map(|f| layers::Agent::all(f)).transpose()?.unwrap_or_default();
    if let Some(folder) = &c.agents {
        c.settings.guard_instructions(folder);
        team_folders.iter().chain(&me).for_each(|a| c.settings.guard(&a.folder.join("agent.toml")));
    }
    if c.layered {
        let project = c.settings.project().to_path_buf();
        layers::PROJECT.iter().for_each(|n| c.settings.guard_instructions(&project.join(n)));
    }
    let mut role = me.as_ref().map(|a| a.role.clone()).unwrap_or_default();
    if over.is_some() {
        role = Role { tools: role.tools, off: role.off, ..Role::default() };
    }
    let off = [&c.off[..], &role.off].concat();
    let summaries_of = |role: &Role, models: &HashMap<_, _>| -> io::Result<Option<Summaries>> {
        let model = named(models, role.summaries.as_ref())?;
        Ok(model.map(|model| Summaries { model, fall_back: role.summaries_may_fall_back }))
    };
    // The limits of this agent are not those of the ones it starts.
    let plain_options = c.options.clone();
    c.model = named(&c.models, role.model.as_ref())?.map_or(c.model, |m| taking(m, Part::Talks));
    c.summaries = summaries_of(&role, &c.models)?.or(c.summaries);
    c.page_reader = named(&c.models, role.page_reader.as_ref())?.or(c.page_reader);
    c.judge = named(&c.models, role.judge.as_ref())?.or(c.judge);
    if let Some(m) = named(&c.models, role.reviewer.as_ref())? {
        (c.reviewer, c.review) = (None, Some(Review::By(taking(m, Part::Reviews))));
    }
    with_limits(&mut c.options, &role);
    if let Some(a) = &me {
        c.skills.insert(0, a.skills());
    }

    // A copy of a session, or one that goes over it, has read what that one was told. So it is held to the same.
    let local_before = old.as_ref().or(over.as_ref().map(|(o, ..)| o)).map(LocalOnly::saved).transpose()?.flatten();
    let local = match c.reach {
        None => local_before.clone(),
        Some(Reach::Anywhere) => None,
        Some(Reach::LocalOnly(l)) => Some(l),
    };

    let questions = Arc::new(OneAtATime::new(c.approver));
    let user: Arc<dyn Approver> = questions.clone();
    let id = over.as_ref().map(|(_, _, id)| id.clone());
    let id = id.unwrap_or_else(|| saver.as_ref().map_or_else(new_id, |s| s.session().into()));
    let record = Arc::new(c.record.of(c.counts_as).about(&id, c.place.clone(), c.part_of.clone()));
    let shared = Shared::of(id, saver.as_ref().map(|s| s.outputs()).unwrap_or_default());
    let shared = shared.keeping(c.requests, Counts::of(&record, "reviewer")).only_local(local.clone()).heard_by(c.wire).sampling(c.sample);
    let shared = Arc::new(if over.is_some() { shared.asking_as(new_id()) } else { shared });
    shared.adopt(&c.refused);
    shared.knows_written(&c.written);
    let mut settings = Arc::new(c.settings);
    record.hides(&settings.env.hidden);
    let (notices, from) = jobs::Notices::new();
    let running = Arc::new(jobs::Jobs::counted_in(&record));
    let mut unstarted = Unstarted(Some(running.clone()));
    // Before a plugin can start a task, so that it gets no number of an earlier run.
    let jobs_before: Option<(u64, Vec<String>)> = old.as_ref().map(|o| o.state("jobs")).transpose()?.flatten();
    running.count_from(jobs_before.as_ref().map_or(1, |(n, _)| *n));
    let model: Slot = Arc::new(Mutex::new(c.model.clone()));
    let steer = Steer::default();
    let mut retries = c.options.retries.clone();
    retries.waits.truncate(2);
    // Without the lock of the session, which only the main agent holds.
    let for_others = saver.as_ref().map(|s| s.sub_agent(""));
    let helper = |name, own| {
        let (session, record, retries, saver) = (model.clone(), record.clone(), retries.clone(), for_others.clone());
        // It is as urgent as the turn that needs it.
        let asker = shared.asker(false);
        Arc::new(Helper { name, own, session, record, retries, saver, asker }) as Arc<dyn Model>
    };
    let ready = |r| Arc::new(Ready(r, for_others.clone(), shared.asker(false))) as Arc<dyn Reviewer>;
    let by_model = |review: Review| {
        let own = match review {
            Review::BySession => None,
            Review::By(m) => Some(m),
        };
        ready(Arc::new(ModelReviewer::new(helper("reviewer", own))))
    };
    let reviewer = c.reviewer.map(ready).or_else(|| c.review.map(by_model));

    let mut kept = BTreeMap::new();
    for (key, text) in old.iter().flat_map(|o| &o.states) {
        if let Some(name) = key.strip_prefix(STATE) {
            kept.insert(name.to_string(), serde_json::from_str(text).map_err(damaged)?);
        }
    }
    let (states, onlooker, judge) = (States::of(kept, saver.as_ref()), Onlooker::default(), c.judge.clone());
    let memory = match c.memory.filter(|_| !off.contains(&Feature::Memory)) {
        Some(folder) => Some(Arc::new(Memory::open(&folder, settings.project(), c.model.window(), shared.session(), c.place.clone())?)),
        None => None,
    };
    let shelves = Shelves::new(notices.clone());
    let mut plugins = Registry::new(Base {
        settings: settings.clone(),
        notices: notices.clone(),
        jobs: running.clone(),
        address: Address { steer: steer.clone(), shared: shared.clone(), saver: saver.as_ref().map(Arc::downgrade) },
        judge: helper("judge", c.judge),
        states: states.clone(),
        events: c.options.events.clone(),
        agent: me.as_ref().map(|a| a.folder.clone()),
        session: shared.session().into(),
        utc_offset: c.utc_offset.unwrap_or(0),
        memory: memory.clone(),
        place: c.place.clone(),
        offers: Offers::of(&questions),
        part_of: c.part_of.clone(),
        used: record.used(),
        onlooker: onlooker.clone(),
        shelves: shelves.clone(),
    });
    let tasks = todo::Tasks::default();
    if !off.contains(&Feature::Tasks) {
        plugins.base_hooks(todo::NAME, tasks.clone());
    }
    if let Some(m) = &memory {
        plugins.base_hooks(memory::NAME, memory::Carries(m.clone()));
    }
    if let Some(limits) = c.loops.filter(|_| !off.contains(&Feature::LoopGuard)) {
        plugins.base_hooks(loops::NAME, LoopGuard::new(limits));
    }
    let has_plugins = !c.plugins.is_empty();
    c.plugins.iter().try_for_each(|p| plugins.add(p.as_ref()))?;
    if let Some(m) = &memory {
        m.knows(std::mem::take(&mut plugins.kinds));
    }
    let say = plugins.take_say();
    if [plugins.guarded.len(), plugins.closed.len(), plugins.locked_away.len(), plugins.denied.len(), plugins.command_env.len(), plugins.hidden.len()] != [0; 6] {
        let mut guarded = Settings::clone(&settings);
        plugins.guarded.iter().for_each(|p| guarded.guard(p));
        plugins.hidden.iter().for_each(|p| guarded.hide(p));
        plugins.closed.iter().for_each(|p| guarded.close(p));
        plugins.locked_away.iter().try_for_each(|p| guarded.lock_away(p)).map_err(wrong)?;
        std::mem::take(&mut plugins.command_env).into_iter().for_each(|(name, value)| guarded.env.give(name, value));
        for rule in &plugins.denied {
            guarded = guarded.deny(rule).map_err(wrong)?;
        }
        settings = Arc::new(guarded);
        settings.folders().never(&plugins.guarded);
        settings.folders().never(&plugins.locked_away);
    }

    // What every agent of the session can use.
    let mut common = crate::tools::base();
    common.extend(todo::tools(&tasks));
    common.push(Arc::new(web::WebFetch::new(helper("page reader", c.page_reader))));
    common.extend(c.search.map(|s| Arc::new(web::WebSearch::new(s).only(local.clone())) as Arc<dyn Tool>));
    let servers = lsp::Servers::with(c.lsp, settings.env.clone());
    common.extend(lsp::Lsp::new(servers.clone()).map(|t| Arc::new(t) as Arc<dyn Tool>));
    let with_skills: Vec<_> = team_folders.iter().map(layers::Agent::skills).map(|s| s.is_dir().then_some(s)).collect();
    let (folders, more, rules) = (c.skills, std::mem::take(&mut plugins.skills), settings.clone());
    let find_skills = tokio::task::spawn_blocking(move || {
        let of = |own: Option<PathBuf>| {
            let is_own = own.is_none();
            let own: Vec<_> = own.into_iter().chain(folders.iter().cloned()).collect();
            // What an agent learned is its own.
            skill::Skill::with(&own, if is_own { &more } else { &[] }, &rules)
        };
        let theirs: Vec<_> = with_skills.into_iter().map(|own| own.map(|o| of(Some(o)))).collect();
        (of(None), theirs)
    });
    for server in &c.mcp {
        // A result can repeat what the server was sent.
        server.hide_keys(&settings.env.hidden);
    }
    let connecting = mcp::connect_with(&c.mcp, settings.project(), (&settings.env, local.as_ref()), c.store.as_ref(), c.model.window());
    let (found, (mut from_servers, mut failures)) = futures::join!(find_skills, connecting);
    let (skills, their_skills) = found?;
    let skills: Arc<dyn Tool> = Arc::new(skills);
    let (fine, held_back) = mcp::screened(from_servers, &say, user.as_ref(), &settings.env.hidden).await;
    from_servers = fine;
    failures.extend(held_back);
    let has_connectors = !from_servers.is_empty();
    let by_others: Vec<_> = from_servers.iter().chain([&skills]).map(mcp::about).collect();
    common.push(skills.clone());
    common.extend(from_servers);
    failures.into_iter().for_each(|f| notices.send(f));
    common.extend(plugins.tools.iter().cloned());

    let (mut sections, utc_offset) = (std::mem::take(&mut plugins.sections), c.utc_offset);
    if c.place.as_ref().is_some_and(Place::is_shared) {
        // It is on the user themselves, and written for the agent alone.
        let text = "Your user wrote something about themselves for you. It is left out here, since others can read this conversation.";
        sections.push(Section::new("About your user", "This comes with the harness.", 500, move || Some(text.into())).in_place_of(&["USER.md"]));
    }
    let of_plugins = sections.clone();
    let around = move |settings: &Settings, model: &Arc<dyn Model>, program: &str, plugins: &str, folder: Option<&layers::Agent>, sub: bool| {
        let a = Around { settings, model: model.name(), window: model.window(), program, plugins, sections: &of_plugins, utc_offset };
        if sub { layers::sub_prompt(folder, &a) } else { layers::prompt(folder, &a) }
    };
    let (layered, program, added) = (c.layered, c.options.system.clone(), plugins.instructions.clone());
    // Without the layers.
    let pieces = vec![Piece::Text(program.trim().into()), Piece::Sections, Piece::Text(added.trim().into())];
    let bare = |sub| Prompt {
        text: layers::join(&pieces, &layers::written(&sections, &settings, c.model.window(), sub, None)),
        pieces: if sections.is_empty() { vec![] } else { pieces.clone() },
        ..Prompt::default()
    };
    let prompt = match old.as_ref().map(|o| o.state::<Prompt>("prompt")).transpose()?.flatten() {
        Some(mut p) => {
            p.watch(settings.project());
            p
        }
        None if layered => around(&settings, &c.model, &program, &added, me.as_ref(), false)?,
        None => bare(false),
    };
    c.options.system = prompt.text.clone();

    let names: Vec<_> = team_folders.iter().map(|a| (a.name.clone(), a.about.clone())).collect();
    let of_team = team_folders.iter().map(|a| (format!("The agent {:?}", a.name), a.role.tools.clone().unwrap_or_default()));
    let wanted: Vec<_> =
        std::iter::once(("This agent".to_string(), role.tools.clone().unwrap_or_default())).chain(of_team).collect();
    let changes = |t: &Arc<dyn Tool>| matches!(t.spec().name.as_str(), "Edit" | "Write" | "NotebookEdit");
    let mut kinds = HashMap::new();
    // The prompts of the sub-agents, with the windows of their models.
    let mut their_prompts = vec![];
    let folders = team_folders.into_iter().zip(their_skills).map(|(a, s)| (Some(a), s)).chain([(None, None)]);
    for (folder, own_skills) in folders {
        let (role, mut options) = match &folder {
            Some(a) => (a.role.clone(), Options { events: None, ..plain_options.clone() }),
            // It can't do more than whoever starts it.
            None => (Role { tools: role.tools.clone(), ..Role::default() }, Options { events: None, ..plain_options.clone() }),
        };
        with_limits(&mut options, &role);
        let mut tools = common.clone();
        if let Some(own) = own_skills {
            let own: Arc<dyn Tool> = Arc::new(own);
            tools.iter_mut().filter(|t| Arc::ptr_eq(t, &skills)).for_each(|t| *t = own.clone());
        }
        let mut tools = without(only(tools, &role), &[&off[..], &role.off].concat());
        if c.tools.is_some() {
            tools = only(tools, &Role { tools: c.tools.clone(), ..Role::default() });
        }
        let model = named(&c.models, role.model.as_ref())?;
        let its = model.as_ref().unwrap_or(&c.model);
        let prompt = if layered { around(&settings, its, &program, &added, folder.as_ref(), true)? } else { bare(true) };
        let prompt = Arc::new(Mutex::new(prompt));
        their_prompts.push((prompt.clone(), its.window()));
        let kind = SubAgent {
            model,
            summaries: summaries_of(&role, &c.models)?.or_else(|| c.summaries.clone()),
            reviewer: named(&c.models, role.reviewer.as_ref())?.map(|m| by_model(Review::By(taking(m, Part::Reviews)))).or_else(|| reviewer.clone()),
            options,
            prompt,
            look: hold_back(tools.iter().filter(|t| !changes(t)).cloned().collect(), &c.hold_back, None),
            tools: hold_back(tools, &c.hold_back, None),
            folder,
        };
        kinds.insert(kind.folder.as_ref().map(|a| a.name.clone()), kind);
    }
    let tasks_before: Vec<String> = jobs_before.as_ref().map(|(_, tasks)| tasks.clone()).unwrap_or_default();
    // What all agents of the session know together. Each of them saves it, with the background tasks that run and those that
    // are given, which are gone or may be.
    let of_all = {
        let (shared, tasks, running, states) = (shared.clone(), tasks.clone(), running.clone(), states.clone());
        let told = local.is_some() || local_before.is_some();
        let place = c.place.clone();
        Arc::new(move |mut names: Vec<String>| {
            for (id, what) in running.running() {
                let name = format!("{id} ({what})");
                if !names.contains(&name) {
                    names.push(name);
                }
            }
            let mut all = states.saved();
            all.extend([
                ("refused".into(), json(&shared.refusals())),
                ("known".into(), json(&shared.known())),
                ("user".into(), json(&shared.user_messages())),
                ("tasks".into(), tasks.saved()),
                ("jobs".into(), json(&(running.next(), names))),
            ]);
            if told {
                all.push((local::KEY.into(), json(&shared.local())));
            }
            if let Some(recalled) = place.as_ref().map(Place::was_told).filter(|r| !r.is_empty()) {
                all.push((place::KEY.into(), json(&recalled)));
            }
            all
        })
    };
    let of_sub = {
        let of_all = of_all.clone();
        Arc::new(move |_: bool, saved: &Saved| {
            // A sub-agent only adds tasks to the list. Only the main agent knows whether its model heard of those of an earlier
            // run, and when it stops, all of them end before its sub-agents do.
            let last: Option<(u64, Vec<String>)> = saved.get("jobs").and_then(|t| serde_json::from_str(t).ok());
            of_all(last.map(|(_, names)| names).unwrap_or_default())
        })
    };
    // Without the plugins themselves, since they hold this, and the session holds them.
    let starts_onlooker = {
        let (model, shared, record, say, settings) = (model.clone(), shared.clone(), record.clone(), Arc::downgrade(&say), settings.clone());
        let looks = common.iter().filter(|t| LOOKS.contains(&t.spec().name.as_str())).cloned().collect();
        let looks = without(only(looks, &role), &off);
        let looks = only(looks, &Role { tools: c.tools.clone(), ..Role::default() });
        let (options, summaries) = (Options { events: None, ..plain_options.clone() }, c.summaries.clone());
        Box::new(move |system: &str, own: Vec<Arc<dyn Tool>>, max_steps: u32| {
            let guard = Guard::with(settings.clone(), Arc::new(Unasked), None, shared.clone()).plugins(say.upgrade()?);
            let options = Options { system: system.into(), max_steps, max_time: None, ..options.clone() };
            let tools = looks.iter().cloned().chain(own).collect();
            let agent = Agent::new(judge.clone().unwrap_or_else(|| current(&model)), tools, guard, record.clone(), options);
            Some(agent.sub_agent(JUDGE).helps().summaries(summaries.clone()))
        })
    };
    onlooker.makes(starts_onlooker);
    let make = {
        let (model, user, shared, record) = (model.clone(), user.clone(), shared.clone(), record.clone());
        let part_of = c.part_of.clone();
        let saver = for_others.clone();
        let (say, project) = (say.clone(), settings.project().to_path_buf());
        move |name: &str, input: &Value, settings: Arc<Settings>| {
            let role = input["subagent_type"].as_str().map(String::from);
            let kind = kinds.get(&role).or_else(|| kinds.get(&None)).expect("there is always one without a role");
            let model = kind.model.clone().unwrap_or_else(|| current(&model));
            let mut options = kind.options.clone();
            options.system = kind.prompt.lock().unwrap_or_else(PoisonError::into_inner).text.clone();
            // In another folder, the project's rules can be others.
            if layered && settings.project() != project {
                if let Ok(p) = around(&settings, &model, &program, &added, kind.folder.as_ref(), true) {
                    options.system = p.text;
                }
            }
            let mut guard = Guard::with(settings, user.clone(), kind.reviewer.clone(), shared.clone()).plugins(say.clone());
            guard.works_for("Agent", input);
            let tools = if kind.folder.is_none() && agents::only_looks(input) { &kind.look } else { &kind.tools };
            let agent = Agent::new(model, tools.clone(), guard, record.clone(), options).sub_agent(name).summaries(kind.summaries.clone());
            match &saver {
                Some(s) => agent.kept_by(Keep { saver: Arc::new(s.sub_agent(name)), more: of_sub.clone(), said: false, part_of: part_of.clone() }),
                None => agent,
            }
        }
    };
    let make: Arc<agents::Make> = Arc::new(make);
    let team = agents::Team::new(make.clone(), running.clone(), notices.clone());
    let place = worktree::Place::default();
    let keep: worktree::Keep = {
        let (saver, place) = (saver.as_ref().map(Arc::downgrade), place.clone());
        Arc::new(move || {
            if let Some(s) = saver.as_ref().and_then(Weak::upgrade) {
                // If that fails, the next step saves it.
                let place = place.clone();
                s.save_states(move || works_in(&place).map(|p| ("worktree".into(), json(&p))).into_iter().collect());
            }
        })
    };

    if let Some(s) = saver.as_ref().filter(|_| old.is_some() && local != local_before) {
        // The word of the user counts from now on, also if the program ends before anything else is saved.
        let shared = shared.clone();
        s.save_states(move || vec![(local::KEY.into(), json(&shared.local()))]);
    }

    let mut tools = common;
    let connected = background::shells(running.clone(), notices.clone());
    tools.retain(|t| connected.iter().all(|c| c.spec().name != t.spec().name));
    tools.extend(connected);
    let role_names = names.iter().map(|(n, _)| n.clone()).collect();
    tools.extend([
        Arc::new(agents::AgentTool::new(team.clone(), &names)) as Arc<dyn Tool>,
        Arc::new(agents::SendMessage::new(team.clone())),
        Arc::new(agents::ListAgents::new(team.clone())),
        Arc::new(jobs::TaskStop::new(running.clone())),
        Arc::new(talk::EnterPlanMode::new(shared.clone())),
        Arc::new(talk::ExitPlanMode::new(shared.clone())),
        Arc::new(talk::AskUserQuestion::new(user.clone())),
        Arc::new(worktree::EnterWorktree::new(place.clone(), running.clone(), keep.clone())),
        Arc::new(worktree::ExitWorktree::new(place.clone(), running.clone(), servers, team.clone(), keep)),
        Arc::new(workflow::Workflow::new(make, running.clone(), notices.clone(), settings.clone(), shared.clone(), role_names)),
    ]);
    tools.extend(c.screen.map(|s| Arc::new(computer::Computer::new(s, questions)) as Arc<dyn Tool>));
    tools.extend(c.findings.map(|to| Arc::new(findings::ReportFindings::new(to)) as Arc<dyn Tool>));
    tools.extend(memory.iter().flat_map(memory_tools::tools));
    tools.extend(past.iter().flat_map(|h| history::tools(h, &shared)));
    let mut adds = None;
    if c.mcp_add {
        let names = c.mcp.iter().map(|s| s.name.clone()).collect();
        let (user, say, shared, store) = (user.clone(), say.clone(), shared.clone(), c.store.clone());
        let (shelves, settings) = (shelves.clone(), settings.clone());
        let with = Arc::new(mcp_add::With { shelves, names, user, say, shared, settings, store });
        adds = Some(with.clone());
        tools.push(Arc::new(mcp_add::McpAdd::new(with)));
    }
    let added = |t: &Arc<dyn Tool>| plugins.tools.iter().any(|p| Arc::ptr_eq(p, t));
    plugins.check_names(tools.iter().filter(|t| !added(t)).map(|t| t.spec().name.as_str()))?;
    tools.extend(plugins.main_tools);
    let (sources, prompt) = (prompt.sources.clone(), Arc::new(Mutex::new(prompt)));
    // Also if the plugins that had some are gone, so that theirs go too.
    let has_some = !sections.is_empty() || !prompt.lock().unwrap_or_else(PoisonError::into_inner).pieces.is_empty();
    let renew = has_some.then(|| {
        let (prompt, settings, slot) = (prompt.clone(), settings.clone(), model.clone());
        Arc::new(move || {
            let again = |prompt: &Mutex<Prompt>, window: Option<u64>, sub: bool| {
                let mut prompt = prompt.lock().unwrap_or_else(PoisonError::into_inner);
                let now = layers::written(&sections, &settings, window, sub, Some(&prompt));
                prompt.renew(&now);
                prompt.text.clone()
            };
            their_prompts.iter().for_each(|(p, window)| drop(again(p, *window, true)));
            again(&prompt, current(&slot).window(), false)
        }) as Arc<Renew>
    });
    let mut guard = Guard::with(settings, user, reviewer, shared.clone()).plugins(say);
    if c.shapes_self {
        guard.may_shape_itself();
    }
    by_others.iter().for_each(|t| guard.saw(t));
    if has_connectors {
        shared.has_connectors();
    }
    let is_there = |n: &&String| tools.iter().any(|t| n.eq_ignore_ascii_case(&t.spec().name)) || n.starts_with("mcp__");
    let may_lack = |n: &&String| RESERVED.iter().any(|r| r.eq_ignore_ascii_case(n));
    for (who, names) in &wanted {
        if let Some(name) = names.iter().find(|n| !is_there(n) && !may_lack(n)) {
            return Err(wrong(format!("{who} may use the tool {name:?}, but there is none of that name.")));
        }
    }
    // Only for who may add some, so that all other sessions are as they were.
    let shelves = (c.mcp_add || plugins.has_shelf).then_some(shelves);
    if let Some(s) = &shelves {
        let (lists, off) = ([role.tools.clone(), c.tools.clone()], off.clone());
        let may = move |name: &str| {
            let listed = |l: &Vec<String>| l.iter().any(|n| n.eq_ignore_ascii_case(name));
            lists.iter().flatten().all(listed) && !off.iter().any(|f| f.tools().contains(&name))
        };
        // What it lacks can't come back as another tool of that name.
        let names = tools.iter().map(|t| t.spec().name.clone()).chain(RESERVED.iter().map(|n| n.to_string()));
        s.open(names, Box::new(may));
    }
    let mut tools = without(only(tools, &role), &off);
    if c.tools.is_some() {
        tools = only(tools, &Role { tools: c.tools, ..Role::default() });
    }
    let tools = hold_back(tools, &c.hold_back, shelves.clone());
    // From here on the agent stops the tasks when it goes away.
    unstarted.0 = None;
    let agent = Agent::new(c.model, tools, guard, record, c.options);
    let agent = agent.background(from, running.clone()).in_session(model, place.clone());
    let mut agent = agent.summaries(c.summaries).steered_by(steer).with_shelves(shelves.clone()).made_from(sources).renewed_by(renew);

    // As a note and not in the system prompt: it is neither the user's word nor the harness's.
    let mut remembered = memory.map(|m| m.index()).filter(|t| !t.is_empty());
    let hear = |old: Old| {
        let (shared, past) = (shared.clone(), past.clone());
        aside(move || {
            old.heard_others(&shared, past.as_deref());
            old
        })
    };
    let old = if let Some(old) = old { Some(hear(old).await?) } else { None };
    if let Some(old) = &old {
        // The conversation may have it already.
        remembered = remembered.filter(|t| !old.has_heard(t));
    }

    if let Some((over, talk, _)) = over {
        let over = hear(over).await?;
        restore(&shared, &over)?;
        shared.plan_mode.store(false, Ordering::SeqCst);
        shared.goes_over(talk);
    }

    // What is gone since an earlier run, for the states: the tasks, the worktree, and the agents.
    let (mut worktree_before, mut agents_before, mut servers_before) = (None, vec![], vec![]);
    if let Some(old) = old {
        let gone: Vec<String> = old.state("agents")?.unwrap_or_default();
        let worktree: Option<PathBuf> = old.state("worktree")?.flatten();
        // The model heard of these in an earlier run.
        let told: Vec<String> = old.state("gone")?.unwrap_or_default();
        let untold: Vec<_> = gone.iter().filter(|n| !told.contains(n)).cloned().collect();
        (worktree_before, agents_before) = (worktree.clone(), gone.clone());
        servers_before = old.state::<Vec<String>>(SERVERS)?.unwrap_or_default();
        // The user can have kept one, so that it is there from the start now.
        servers_before.retain(|n| c.mcp.iter().chain(c.mcp_agreed.iter().map(|a| &a.server)).all(|s| s.name != *n));
        if let Some(list) = old.state("tasks")? {
            tasks.restore(&list).map_err(damaged)?;
        }
        restore(&shared, &old)?;
        if let (Some(store), Some(s)) = (&c.store, &old.session) {
            let (store, id) = (store.clone(), s.id.clone());
            shared.told_before(aside(move || store.talk(&id)).await??);
        }
        let text = since_then(&old, jobs_before, &untold, &servers_before, worktree.as_ref(), c.utc_offset);
        team.were_there(gone);
        agent = agent.resume(old)?.hears_first(text);
    }
    if let Some(text) = remembered {
        agent = agent.hears_first(text);
    }
    if let Some(with) = adds {
        for text in mcp_add::adds(&with, std::mem::take(&mut c.mcp_agreed)).await {
            notices.send(text);
        }
    }
    let Some(saver) = saver else { return Ok(agent) };
    let (may_add, shelves) = (c.mcp_add, shelves.map(|s| Arc::downgrade(&s)));
    let prompt = move || json(&*prompt.lock().unwrap_or_else(PoisonError::into_inner));
    // Until the model has heard what is gone, that stays saved, so that the next run can tell it.
    let more = move |untold: bool, _: &Saved| {
        let mut place = works_in(&place);
        let mut all = of_all(if untold { tasks_before.clone() } else { vec![] });
        // Not the agent's own hold on them, so that they end with it and not with the last that is saved.
        let mut added: Vec<_> = shelves.iter().filter_map(Weak::upgrade).flat_map(|s| s.servers()).map(|s| s.name).collect();
        if may_add || !servers_before.is_empty() {
            added.extend(servers_before.iter().filter(|_| untold).cloned());
            all.push((SERVERS.into(), json(&added)));
        }
        if untold {
            place = place.map(|p| p.or_else(|| worktree_before.clone()));
        } else {
            // Not a name that a new agent has now: if that one is gone too in a later run, it has to be told.
            all.push(("gone".into(), json(&team.not_reused(&agents_before))));
        }
        all.extend([
            ("prompt".into(), prompt()),
            ("agents".into(), json(&team.names())),
        ]);
        all.extend(place.map(|p| ("worktree".into(), json(&p))));
        all
    };
    Ok(agent.kept_by(Keep { saver, more: Arc::new(more), said: has_plugins, part_of: c.part_of }))
}
