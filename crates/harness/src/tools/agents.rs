//! Sub-agents: agents that do a task of their own and report back.

use super::jobs::{Jobs, Notices};
use super::*;
use crate::agent::{Agent, Ended};
use crate::model::stopped;
use crate::settings::{display, Settings};
use serde::Deserialize;
use serde_json::json;
use crate::steer::{Steer, When, Word};
use std::collections::{BTreeMap, BTreeSet};

/// Idle agents that are kept, with their conversations, for further messages.
const IDLE: usize = 50;

/// Makes a fresh agent for the call given, which works in the folder of these settings.
pub type Make = dyn Fn(&str, &Value, Arc<Settings>) -> Agent + Send + Sync;

/// The sub-agents of a session, by name.
pub struct Team {
    make: Arc<Make>,
    jobs: Arc<Jobs>,
    notices: Notices,
    members: Mutex<Members>,
}

#[derive(Default)]
struct Members {
    all: BTreeMap<String, Member>,
    /// The names of those that were stopped, had to make room, or worked in a worktree that was removed.
    gone: BTreeSet<String>,
    /// The names of those that were started since the program was, also if an earlier run had one of the same name.
    started: BTreeSet<String>,
    /// How often an agent became idle.
    rests: u64,
}

struct Member {
    task: String,
    /// The project folder that it works in.
    folder: PathBuf,
    /// Away while it works.
    agent: Option<Agent>,
    /// The background task in which it works.
    job: Option<u64>,
    /// The number of its last rest.
    rested: u64,
    /// The way to it while it works.
    steer: Option<Steer>,
}

/// What the agent's turn came to, for whoever gave it the task, and whether that is an error.
pub(super) fn report(end: Result<Ended, crate::model::ModelError>, agent: &Agent) -> (String, bool) {
    match end {
        Ok(Ended::Answer(t)) => (t, false),
        Ok(Ended::Refused(why)) => (stopped("this agent's last reply", &why), true),
        Ok(Ended::EndedBy { plugin, why }) => (format!("The plugin {plugin} ended its turn: {why}"), true),
        Ok(Ended::Stopped) => ("Its turn was stopped.".into(), true),
        Ok(Ended::CutOff) => ("Its answer was too long and got cut off. Ask for less at a time.".into(), true),
        Ok(Ended::StepLimit) => {
            let has = agent.last_words();
            let has = if has.is_empty() { String::new() } else { format!(" What it has:\n{has}") };
            (format!("It reached its limit of steps or time before it was done.{has}"), true)
        }
        Err(e) => (format!("It stopped on an error. {e}"), true),
    }
}

impl Members {
    fn remove(&mut self, name: &str) {
        if let Some((name, _)) = self.all.remove_entry(name) {
            self.gone.insert(name);
        }
    }

    /// Keeps an agent for further messages. If there are too many, the one that has been idle for longest leaves.
    fn rest(&mut self, name: &str, agent: Agent) {
        self.rests += 1;
        if let Some(m) = self.all.get_mut(name) {
            (m.agent, m.job, m.rested) = (Some(agent), None, self.rests);
        }
        let idle = || self.all.iter().filter(|(_, m)| m.agent.is_some());
        if idle().count() > IDLE {
            let oldest = idle().min_by_key(|(_, m)| m.rested).map(|(n, _)| n.clone());
            oldest.iter().for_each(|n| self.remove(n));
        }
    }
}

const SINCE: &str = "\n\nIts answer to what you sent it since:\n";

fn is_gone(name: &str) -> String {
    format!("{name} is gone with its conversation: it was stopped, its worktree was removed, the program was started \
             anew, or {IDLE} others became idle after it. Start a new agent.")
}

impl Team {
    pub fn new(make: Arc<Make>, jobs: Arc<Jobs>, notices: Notices) -> Arc<Team> {
        Arc::new(Team { make, jobs, notices, members: Mutex::default() })
    }

    fn members(&self) -> std::sync::MutexGuard<'_, Members> {
        self.members.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes idle agents off the team that worked in a folder which is no more. A new one in its place is not theirs.
    pub fn leave(&self, folder: &Path) {
        let mut members = self.members();
        let there = |m: &Member| m.agent.is_some() && m.folder.starts_with(folder);
        let names: Vec<_> = members.all.iter().filter(|(_, m)| there(m)).map(|(n, _)| n.clone()).collect();
        names.iter().for_each(|n| members.remove(n));
    }

    /// The same for the tools. Whoever was stopped is gone at once, though its work may take a moment to end. So is an idle
    /// one whose folder is away: what it wrote there would be in no worktree.
    fn current(&self) -> std::sync::MutexGuard<'_, Members> {
        let mut members = self.members();
        let stopped = |m: &Member| match m.agent {
            Some(_) => !m.folder.is_dir(),
            None => m.job.is_some_and(|id| !self.jobs.is_running(id)),
        };
        let names: Vec<_> = members.all.iter().filter(|(_, m)| stopped(m)).map(|(n, _)| n.clone()).collect();
        names.iter().for_each(|n| members.remove(n));
        members
    }

    /// The names that were given to agents so far.
    pub(crate) fn names(&self) -> Vec<String> {
        let members = self.members();
        members.all.keys().chain(&members.gone).cloned().collect()
    }

    /// Those of these names that no agent got since the program was started.
    pub(crate) fn not_reused(&self, names: &[String]) -> Vec<String> {
        let members = self.members();
        names.iter().filter(|n| !members.started.contains(*n)).cloned().collect()
    }

    /// Counts these agents of an earlier run as gone.
    pub(crate) fn were_there(&self, names: Vec<String>) {
        self.members().gone.extend(names);
    }

    /// Works through a message and any that arrive meanwhile. Returns all answers, and whether one of them is an error.
    async fn work(self: Arc<Team>, at: At, mut agent: Agent, text: String) -> (String, bool) {
        let mut end = agent.start_on(&text, &mut |_| {}).await;
        let (mut answers, mut failed) = (String::new(), false);
        loop {
            // What it had finished before a message came while it still worked.
            for done in agent.take_finished() {
                answers += &(done + SINCE);
            }
            let (answer, error) = report(end, &agent);
            let empty = answer.trim().is_empty();
            answers += if empty { "It ended without a report. Ask it with SendMessage." } else { &answer };
            failed |= error || empty;
            {
                let mut members = self.members();
                let Some(_) = members.all.get_mut(&at.name).filter(|m| m.job == at.job) else { return (answers, failed) };
                // Whoever sends one holds the list of members, so none is missed.
                if !agent.steer().has_any() {
                    members.rest(&at.name, agent);
                    return (answers, failed);
                }
            }
            answers += SINCE;
            end = agent.go_on(&mut |_| {}).await;
        }
    }

    /// Lets an agent work in the background for a call of this tool. A notice brings its answer.
    fn send_off(self: &Arc<Team>, tool: &'static str, name: String, agent: Agent, text: String) -> u64 {
        let id = self.jobs.number();
        if let Some(m) = self.members().all.get_mut(&name) {
            m.job = Some(id);
        }
        let (team, notices) = (self.clone(), self.notices.clone());
        self.jobs.start(id, format!("agent {name}"), async move {
            let at = At { name: name.clone(), job: Some(id) };
            let mut lost = Lost(Some((at.clone(), team.clone())));
            let (text, error) = team.clone().work(at, agent, text).await;
            lost.0 = None;
            if error {
                team.jobs.failed(tool, &text);
            }
            let how = if error { "did not finish" } else { "is done" };
            notices.send(format!("Agent {name} (task {id}) {how}. Its report:\n{text}"));
        });
        id
    }
}

/// Which agent works, and in which background task. A name alone could already be that of a new agent.
#[derive(Clone)]
struct At {
    name: String,
    job: Option<u64>,
}

/// Takes an agent off the team when it was stopped at work, since its conversation is gone. Emptied when it was not.
struct Lost(Option<(At, Arc<Team>)>);

impl Drop for Lost {
    fn drop(&mut self) {
        let Some((at, team)) = self.0.take() else { return };
        let mut members = team.members();
        if members.all.get(&at.name).is_some_and(|m| m.agent.is_none() && m.job == at.job) {
            members.remove(&at.name);
        }
    }
}

/// The last is the names of the roles.
pub struct AgentTool(Spec, Arc<Team>, Vec<String>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentArgs {
    description: String,
    prompt: String,
    name: Option<String>,
    #[serde(default)]
    run_in_background: bool,
    /// A role of the user's. Models that know Claude Code also send its kinds, which are not in the schema.
    subagent_type: Option<String>,
}

/// Whether the call is for one of Claude Code's agents that only look, which don't get the tools that change files.
pub fn only_looks(input: &Value) -> bool {
    input["subagent_type"].as_str().is_some_and(|k| ["explore", "plan"].contains(&k.to_lowercase().as_str()))
}

impl AgentTool {
    /// `roles` are the names of agents that the user defined, each with what it is for.
    pub fn new(team: Arc<Team>, roles: &[(String, String)]) -> AgentTool {
        let mut schema = json!({
            "type": "object",
            "properties": {
                "description": {"type": "string", "description": "The task in 3 to 5 words"},
                "prompt": {"type": "string", "description": "The whole task. The agent knows nothing else"},
                "name": {"type": "string", "description": "For SendMessage. Default: made up"},
                "run_in_background": {"type": "boolean", "description": "Go on at once; a notice brings the report"}
            },
            "required": ["description", "prompt"],
            "additionalProperties": false
        });
        let text = "Starts an agent with a fresh conversation for a task of its own, and returns its report. Several calls \
                    in one reply run at the same time.";
        if !roles.is_empty() {
            let list: Vec<_> = roles.iter().map(|(n, about)| if about.is_empty() { n.clone() } else { format!("{n} ({about})") }).collect();
            let about = format!("A role for the agent, of: {}. Default: none", cut(&list.join("; "), 4_000));
            schema["properties"]["subagent_type"] = json!({"type": "string", "description": about});
        }
        AgentTool(Spec::new("Agent", text, schema), team, roles.iter().map(|(n, _)| n.clone()).collect())
    }
}

/// Claude Code's kinds of agents, which are all the same here. Their names count in any letter case.
const KINDS: [&str; 4] = ["general-purpose", "claude", "Explore", "Plan"];

/// Whether the tool Agent and a workflow take this as the kind of an agent, given the roles that the user defined.
pub(super) fn is_kind(name: &str, roles: &[String]) -> bool {
    roles.iter().any(|r| r == name) || KINDS.iter().any(|known| name.eq_ignore_ascii_case(known))
}

/// All such names, for an error.
pub(super) fn kinds(roles: &[String]) -> String {
    KINDS.into_iter().chain(roles.iter().map(String::as_str)).collect::<Vec<_>>().join(", ")
}

impl Tool for AgentTool {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn parallel(&self) -> bool {
        true
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let a: AgentArgs = args("Agent", input)?;
        if a.prompt.trim().is_empty() {
            return Err("prompt is empty.".into());
        }
        if let Some(k) = a.subagent_type.filter(|k| !is_kind(k, &self.2)) {
            let why = if k == "fork" { " An agent here never knows this conversation, so put all it needs into prompt." } else { "" };
            return Err(format!("There is no subagent_type {k:?}. There are: {}.{why}", kinds(&self.2)));
        }
        if let Some(n) = a.name.filter(|n| n.trim().is_empty() || self.1.current().all.contains_key(n)) {
            return Err(format!("The name {n:?} is empty or taken. Use SendMessage to go on with an agent."));
        }
        Ok(Plan { hands_over: Some(a.prompt), ..Access::Own.into() })
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let team = self.1.clone();
        Box::pin(async move {
            let Ok(a) = args::<AgentArgs>("Agent", job.input()) else { return Output::error("Wrong arguments.") };
            let folder = job.settings().project().into();
            let member = Member { task: a.description.clone(), folder, agent: None, job: None, rested: 0, steer: None };
            let name = {
                let mut members = team.current();
                let free = |n: &String| !members.all.contains_key(n) && !members.gone.contains(n);
                let made_up = || (1..).map(|n| format!("agent-{n}")).find(free);
                let Some(name) = a.name.or_else(made_up) else { return Output::error("No name is free.") };
                if members.all.contains_key(&name) {
                    return Output::error(format!("The name {name:?} was just taken."));
                }
                members.gone.remove(&name);
                members.started.insert(name.clone());
                members.all.insert(name.clone(), member);
                name
            };
            let agent = (team.make)(&name, job.input(), job.shared_settings());
            if let Some(m) = team.members().all.get_mut(&name) {
                m.steer = Some(agent.steer());
            }
            if a.run_in_background {
                let id = team.send_off("Agent", name.clone(), agent, a.prompt);
                let text = format!("Agent {name} works in the background as task {id}. A notice will bring its report.");
                return Output { started: vec![id], ..Output::ok(text) };
            }
            let at = At { name: name.clone(), job: None };
            let mut lost = Lost(Some((at.clone(), team.clone())));
            let (text, error) = team.work(at, agent, a.prompt).await;
            lost.0 = None;
            Output { error, ..Output::ok(format!("Report of agent {name}:\n{text}")) }
        })
    }
}

pub struct SendMessage(Spec, Arc<Team>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendArgs {
    to: String,
    message: String,
    #[serde(default)]
    wait: bool,
    /// For the display in Claude Code.
    #[serde(default, rename = "summary")]
    _summary: serde::de::IgnoredAny,
}

impl SendMessage {
    pub fn new(team: Arc<Team>) -> SendMessage {
        let schema = json!({
            "type": "object",
            "properties": {
                "to": {"type": "string", "description": "The agent's name"},
                "message": {"type": "string"},
                "wait": {"type": "boolean", "description": "Don't interrupt its work; it reads this when it is done"}
            },
            "required": ["to", "message"],
            "additionalProperties": false
        });
        let text = "Sends a message to an agent you started. It remembers its conversation, goes on in the background, and a \
                    notice brings its report.";
        SendMessage(Spec::new("SendMessage", text, schema), team)
    }
}

impl Tool for SendMessage {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let a: SendArgs = args("SendMessage", input)?;
        let members = self.1.current();
        if members.gone.contains(&a.to) {
            return Err(is_gone(&a.to));
        }
        if !members.all.contains_key(&a.to) {
            let names: Vec<_> = members.all.keys().cloned().collect();
            let names = if names.is_empty() { "none".into() } else { names.join(", ") };
            return Err(format!("There is no agent called {}. The agents are: {names}.", a.to));
        }
        if a.message.trim().is_empty() {
            return Err("message is empty.".into());
        }
        Ok(Plan { hands_over: Some(a.message), ..Access::Own.into() })
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let team = self.1.clone();
        Box::pin(async move {
            let Ok(a) = args::<SendArgs>("SendMessage", job.input()) else { return Output::error("Wrong arguments.") };
            let (agent, place) = match team.current().all.get_mut(&a.to) {
                None => return Output::error(is_gone(&a.to)),
                Some(m) => {
                    let here = m.folder == job.settings().project();
                    let place = format!(" It works in {}, another folder than you do now.", display(&m.folder));
                    let place = if here { String::new() } else { place };
                    match m.agent.take() {
                        Some(agent) => (agent, place),
                        None => {
                            let Some(steer) = &m.steer else { return Output::error(format!("{} just starts. Try again.", a.to)) };
                            let (when, gets) = match a.wait {
                                true => (When::Later, "gets this message next, when it is done with what it does now"),
                                false => (When::Now, "gets this message before its next step"),
                            };
                            steer.add(when, Word::Said(a.message));
                            return Output::ok(format!("{} is at work and {gets}.{place}", a.to));
                        }
                    }
                }
            };
            let id = team.send_off("SendMessage", a.to.clone(), agent, a.message);
            Output { started: vec![id], ..Output::ok(format!("{} goes on as task {id}.{place}", a.to)) }
        })
    }
}

pub struct ListAgents(Spec, Arc<Team>);

impl ListAgents {
    pub fn new(team: Arc<Team>) -> ListAgents {
        let schema = json!({"type": "object", "properties": {}, "additionalProperties": false});
        ListAgents(Spec::new("ListAgents", "Lists the agents you started.", schema), team)
    }
}

impl Tool for ListAgents {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, _: &Value, _: &Path) -> Result<Plan, String> {
        Ok(Access::Own.into())
    }
    fn run(&self, _: Job) -> BoxFuture<'static, Output> {
        let line = |(name, m): (&String, &Member)| {
            let state = if m.agent.is_some() { "idle" } else { "at work" };
            format!("{name}: {} ({state})\n", cut(&m.task, 100))
        };
        let text: String = self.1.current().all.iter().map(line).collect();
        Box::pin(async move { Output::ok(if text.is_empty() { "No agents.".into() } else { text }) })
    }
}
