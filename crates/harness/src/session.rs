//! Puts a session together: the tools, the guard and what they share.

use crate::agent::{Agent, Options, Slot};
use crate::guard::{Approver, Guard, Job, OneAtATime, Reviewer, Shared};
use crate::model::{Heard, Model, ModelError, Reply, Request};
use crate::plugin::{Plugin, Registry};
use crate::record::{Entry, Recorder};
use crate::settings::Settings;
use crate::tools::{agents, background, computer, findings, jobs, lsp, mcp, skill, talk, todo, web, workflow, worktree};
use crate::tools::{Output, Plan, Spec, Tool};
use futures::future::BoxFuture;
use misan_gate::XTool;
use serde_json::Value;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

/// Everything a session can be given. Only the first three have no default.
pub struct Config {
    pub model: Arc<dyn Model>,
    pub settings: Settings,
    pub approver: Arc<dyn Approver>,
    /// Decides on calls that no rule covers. Without one, the user is asked.
    pub reviewer: Option<Arc<dyn Reviewer>>,
    pub record: Recorder,
    pub options: Options,
    /// Tools whose schema the model only gets when it asks for it through ToolSearch. This keeps requests small. But
    /// each time a tool is loaded, the service can't use its cache for the next request, the whole conversation costs
    /// its full price once more, and Claude loses its reasoning so far. So hold back only what most conversations never
    /// need.
    pub hold_back: Vec<String>,
    /// Folders with skills. Of several with the same name, the first counts. Default: `.claude/skills` in the home
    /// folder and in the project.
    pub skills: Vec<PathBuf>,
    /// MCP servers to connect to when the session starts. One that fails is reported to the agent.
    pub mcp: Vec<mcp::Server>,
    /// Language servers for the LSP tool. Take these only from the user, never from a project.
    pub lsp: Vec<lsp::Server>,
    /// Reads web pages for the agents. Without one, the session's model does.
    pub page_reader: Option<Arc<dyn Model>>,
    /// Searches the web. Without one, there is no WebSearch.
    pub search: Option<Arc<dyn web::Search>>,
    /// The desktop that the agent may use. Sub-agents don't get it, since there is only one mouse.
    pub screen: Option<Arc<dyn computer::Screen>>,
    /// Gets what a code review found. The ReportFindings tool is only there when this is set.
    pub findings: Option<findings::Receiver>,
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
            options: Options::default(),
            hold_back: HELD.iter().map(|s| s.to_string()).collect(),
            skills,
            mcp: vec![],
            lsp: vec![],
            page_reader: None,
            search: None,
            screen: None,
            findings: None,
            plugins: vec![],
        }
    }
}

/// A tool whose schema is held back.
struct Held(Arc<dyn Tool>);

impl Tool for Held {
    fn spec(&self) -> &Spec {
        self.0.spec()
    }
    fn kind(&self) -> XTool {
        self.0.kind()
    }
    fn kind_for(&self, input: &Value) -> XTool {
        self.0.kind_for(input)
    }
    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        self.0.plan(input, project)
    }
    fn parallel(&self) -> bool {
        self.0.parallel()
    }
    fn deferred(&self) -> bool {
        true
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        self.0.run(job)
    }
}

/// The model that a session uses now.
fn current(slot: &Slot) -> Arc<dyn Model> {
    slot.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Reads web pages: with a model of its own, or with the one of the session. The record shows what that costs.
struct PageReader {
    own: Option<Arc<dyn Model>>,
    session: Slot,
    record: Arc<Recorder>,
}

impl Model for PageReader {
    fn name(&self) -> &str {
        "page reader"
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let model = self.own.clone().unwrap_or_else(|| current(&self.session));
        Box::pin(async move {
            let start = Instant::now();
            let result = model.reply(r, &mut |t: &str| heard(t)).await;
            let took = start.elapsed();
            self.record.write_for(Some(&self.name().into()), || Entry::reply(model.name(), &result, took));
            result
        })
    }
}

/// Holds back the named tools, and those that ask for it, and adds ToolSearch, if there is anything to find.
fn hold_back(tools: Vec<Arc<dyn Tool>>, names: &[String]) -> Vec<Arc<dyn Tool>> {
    let held = |t: &Arc<dyn Tool>| t.deferred() || names.contains(&t.spec().name);
    let list: Vec<_> = tools.iter().filter(|t| held(t)).map(|t| (t.spec().clone(), t.kind())).collect();
    let hide = |t: Arc<dyn Tool>| if held(&t) { Arc::new(Held(t)) as Arc<dyn Tool> } else { t };
    let mut tools: Vec<_> = tools.into_iter().map(hide).collect();
    if !list.is_empty() {
        tools.push(Arc::new(talk::ToolSearch::new(list)));
    }
    tools
}

/// Stops the background tasks of a session that does not start, since a plugin may have started some already.
struct Unstarted(Option<Arc<jobs::Jobs>>);

impl Drop for Unstarted {
    fn drop(&mut self) {
        self.0.iter().for_each(|jobs| jobs.stop_all());
    }
}

pub async fn start(mut c: Config) -> io::Result<Agent> {
    let questions = Arc::new(OneAtATime::new(c.approver));
    let user: Arc<dyn Approver> = questions.clone();
    let shared = Arc::new(Shared::default());
    let settings = Arc::new(c.settings);
    let record = Arc::new(c.record);
    let (notices, from) = jobs::Notices::new();
    let running = Arc::new(jobs::Jobs::default());
    let mut unstarted = Unstarted(Some(running.clone()));
    let model: Slot = Arc::new(Mutex::new(c.model.clone()));

    let mut plugins = Registry::new(settings.clone(), notices.clone(), running.clone());
    c.plugins.iter().try_for_each(|p| plugins.add(p.as_ref()))?;
    let plugin_rules = plugins.take_rules();
    if !plugins.instructions.is_empty() {
        let system = &mut c.options.system;
        *system = [system.as_str(), &plugins.instructions].join("\n\n").trim_start().into();
    }

    // What every agent of the session can use.
    let mut common = crate::tools::base();
    common.extend(todo::all());
    let reader = PageReader { own: c.page_reader, session: model.clone(), record: record.clone() };
    common.push(Arc::new(web::WebFetch::new(Arc::new(reader))));
    common.extend(c.search.map(|s| Arc::new(web::WebSearch::new(s)) as Arc<dyn Tool>));
    let servers = lsp::Servers::new(c.lsp);
    common.extend(lsp::Lsp::new(servers.clone()).map(|t| Arc::new(t) as Arc<dyn Tool>));
    let (folders, rules) = (c.skills, settings.clone());
    let find_skills = tokio::task::spawn_blocking(move || skill::Skill::new(&folders, &rules));
    let (skills, (from_servers, failures)) = futures::join!(find_skills, mcp::connect(&c.mcp, settings.project()));
    let skills: Arc<dyn Tool> = Arc::new(skills?);
    let texts = |t: &Arc<dyn Tool>| format!("{}\n{}", t.spec().description, t.spec().schema);
    let by_others: Vec<_> = from_servers.iter().chain([&skills]).map(texts).collect();
    common.push(skills);
    common.extend(from_servers);
    failures.into_iter().for_each(|f| notices.send(f));
    common.extend(plugins.tools.iter().cloned());

    let make = {
        let (model, user, shared) = (model.clone(), user.clone(), shared.clone());
        let (reviewer, record, options) = (c.reviewer.clone(), record.clone(), c.options.clone());
        let changes = |t: &Arc<dyn Tool>| matches!(t.spec().name.as_str(), "Edit" | "Write" | "NotebookEdit");
        let look = hold_back(common.iter().filter(|t| !changes(t)).cloned().collect(), &c.hold_back);
        let common = hold_back(common.clone(), &c.hold_back);
        let plugin_rules = plugin_rules.clone();
        move |name: &str, input: &Value, settings: Arc<Settings>| {
            let mut guard = Guard::with(settings, user.clone(), reviewer.clone(), shared.clone()).plugin_rules(plugin_rules.clone());
            guard.works_for("Agent", input);
            let tools = if agents::only_looks(input) { &look } else { &common };
            Agent::new(current(&model), tools.clone(), guard, record.clone(), options.clone()).sub_agent(name)
        }
    };
    let make: Arc<agents::Make> = Arc::new(make);
    let team = agents::Team::new(make.clone(), running.clone(), notices.clone());
    let place = worktree::Place::default();

    let mut tools = common;
    let connected = background::shells(running.clone(), notices.clone());
    tools.retain(|t| connected.iter().all(|c| c.spec().name != t.spec().name));
    tools.extend(connected);
    tools.extend([
        Arc::new(agents::AgentTool::new(team.clone())) as Arc<dyn Tool>,
        Arc::new(agents::SendMessage::new(team.clone())),
        Arc::new(agents::ListAgents::new(team.clone())),
        Arc::new(jobs::TaskStop::new(running.clone())),
        Arc::new(talk::EnterPlanMode::new(shared.clone())),
        Arc::new(talk::ExitPlanMode::new(shared.clone())),
        Arc::new(talk::AskUserQuestion::new(user.clone())),
        Arc::new(worktree::EnterWorktree::new(place.clone(), running.clone())),
        Arc::new(worktree::ExitWorktree::new(place.clone(), running.clone(), servers, team)),
        Arc::new(workflow::Workflow::new(make, running.clone(), notices, settings.clone(), shared.clone())),
    ]);
    tools.extend(c.screen.map(|s| Arc::new(computer::Computer::new(s, questions)) as Arc<dyn Tool>));
    tools.extend(c.findings.map(|to| Arc::new(findings::ReportFindings::new(to)) as Arc<dyn Tool>));
    let added = |t: &Arc<dyn Tool>| plugins.tools.iter().any(|p| Arc::ptr_eq(p, t));
    plugins.check_names(tools.iter().filter(|t| !added(t)).map(|t| t.spec().name.as_str()))?;
    tools.extend(plugins.main_tools);
    let guard = Guard::with(settings, user, c.reviewer, shared).plugin_rules(plugin_rules);
    by_others.iter().for_each(|t| guard.saw(t));
    let tools = hold_back(tools, &c.hold_back);
    // From here on the agent stops the tasks when it goes away.
    unstarted.0 = None;
    Ok(Agent::new(c.model, tools, guard, record, c.options).background(from, running).in_session(model, place))
}
