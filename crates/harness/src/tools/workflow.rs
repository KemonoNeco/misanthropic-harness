//! Workflow: a script that leads several agents.

mod script;

use super::agents::{is_kind, kinds, report, Make};
use super::jobs::{Jobs, Notices};
use super::output::Keeper;
use super::*;
use crate::guard::Shared;
use crate::settings::{display, Decision, Settings, Subject};
use futures::stream::{FuturesUnordered, StreamExt};
use script::{Answer, Ask, Event};
use serde::Deserialize;
use serde_json::json;
use std::io::Read as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::time::{sleep_until, Instant};

const SCRIPT_BYTES: usize = 200_000;
const RESULT_BYTES: usize = 50_000;
/// Agents at work at once, in all workflows of a session.
const AT_ONCE: usize = 8;
/// A script stops by itself after `script::TIME`, except inside a slow built-in function. After this, nobody waits for
/// it any more.
const PATIENCE: Duration = Duration::from_secs(script::TIME.as_secs() + 2);

/// What the agents of a workflow are made with.
#[derive(Clone)]
struct Crew {
    make: Arc<Make>,
    settings: Arc<Settings>,
    /// The names of the agents that the user defined.
    roles: Arc<[String]>,
    /// The start of each agent's name.
    name: Arc<str>,
    slots: Arc<Semaphore>,
    /// What was declined in the session, which no agent may be asked to do.
    shared: Arc<Shared>,
    /// Where a result goes that is too long.
    keeper: Keeper,
}

impl Crew {
    async fn agent(self, ask: Ask) -> Answer {
        (ask.id, self.work(ask).await)
    }

    /// The report as JSON, or what went wrong.
    async fn work(self, ask: Ask) -> Result<String, String> {
        let _slot = self.slots.acquire().await;
        // Always with its number, since agents with the same label could not be told apart in the record.
        let label = match cut(&ask.label, 60) {
            "" => format!("agent {}", ask.id),
            given => format!("{given} (agent {})", ask.id),
        };
        let mut prompt = ask.prompt;
        let read = |s: String| serde_json::from_str::<Value>(&s);
        let schema = ask.schema.map(read).transpose();
        let schema = schema.map_err(|e| format!("{label}: the schema of agent can't be read: {e}."))?;
        if let Some(s) = &schema {
            let ask = "Answer with one JSON object that fits this JSON Schema, and no other text:";
            prompt.push_str(&format!("\n\n{ask}\n{s}"));
        }
        // A script can join or escape what its text spells out, so what each agent is told is checked again.
        let mut told = prompt.clone();
        schema.iter().for_each(|s| words(s, &mut told));
        if self.shared.passes_on(&self.settings.env.hidden.hide(told)) {
            return Err(format!("{label} asks for something that was declined or blocked here, so it did not start. \
                                Leave that part out, or ask the user."));
        }
        let mut input = json!({"description": label, "prompt": prompt});
        if let Some(role) = ask.role {
            if !is_kind(&role, &self.roles) {
                return Err(format!("{label}: there is no agentType {role:?}. There are: {}.", kinds(&self.roles)));
            }
            input["subagent_type"] = role.into();
        }
        let mut agent = (self.make)(&format!("{}/{label}", self.name), &input, self.settings);
        // With a schema, an empty answer gets a second try like any answer without an object.
        let plain = schema.is_none();
        let mut say = async |text: &str| {
            let end = agent.say(text, &mut |_| {}).await;
            match report(end, &agent) {
                (text, false) if plain && text.trim().is_empty() => Err(format!("{label} ended without a report.")),
                (text, false) => Ok(text),
                (why, true) => Err(format!("{label} failed. {why}")),
            }
        };
        let text = say(&prompt).await?;
        let Some(schema) = schema else { return Ok(Value::from(text).to_string()) };
        let object = match object(&text, &schema) {
            Ok(v) => v,
            Err(why) => {
                let again = format!("That can't be used: {why}. Answer again with the JSON object only.");
                object(&say(&again).await?, &schema).unwrap_or(Value::Null)
            }
        };
        Ok(object.to_string())
    }
}

/// The object in an answer, with or without text around it, if it has the properties that the schema requires.
fn object(text: &str, schema: &Value) -> Result<Value, String> {
    let (from, to) = text.find('{').zip(text.rfind('}')).filter(|(a, b)| a < b).ok_or("it holds no JSON object")?;
    let v: Value = serde_json::from_str(&text[from..=to]).map_err(|e| format!("it is not valid JSON: {e}"))?;
    let required = schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str);
    let missing: Vec<_> = required.filter(|r| v.get(r).is_none()).collect();
    if missing.is_empty() { Ok(v) } else { Err(format!("it lacks {}", missing.join(", "))) }
}

/// The start of a long text, with a note of how much is missing.
fn shortened(s: &str, most: usize) -> String {
    let short = cut(s, most);
    match s.len() - short.len() {
        0 => short.into(),
        rest => format!("{short} [{rest} more bytes were left out.]"),
    }
}

fn oversize() -> String {
    format!("The script is too long. The most is {SCRIPT_BYTES} bytes. Pass data in args.")
}

/// Tells the script's thread to stop, however the workflow ended.
struct Stop(Arc<AtomicBool>);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Runs a script to its end, with the agents it asks for. Returns what the notice says after the workflow's name, and whether
/// it failed.
async fn lead(crew: Crew, script: String, args: Option<String>) -> (String, bool) {
    let (to, mut events) = tokio::sync::mpsc::unbounded_channel();
    let (answer, answers) = std::sync::mpsc::channel();
    let stop = Stop(Arc::default());
    if let Err(e) = script::start(script, args, to, answers, stop.0.clone()) {
        return (format!("did not finish: its thread did not start: {e}."), true);
    }
    let keeper = crew.keeper.clone();
    let mut at_work = FuturesUnordered::new();
    let mut asked = 0;
    // The turns that the script still has to finish, and when it was last heard of.
    let (mut turns, mut heard) = (1, Instant::now());
    let (result, log) = loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(Event::Agent(ask)) => {
                    asked += 1;
                    at_work.push(crew.clone().agent(ask));
                }
                Some(Event::Waits) => (turns, heard) = (turns - 1, Instant::now()),
                Some(Event::End { result, log }) => break (result, log),
                None => break (Err("the script stopped unexpectedly".into()), String::new()),
            },
            Some(done) = at_work.next() => {
                let _ = answer.send(done);
                if turns == 0 {
                    heard = Instant::now();
                }
                turns += 1;
            }
            _ = sleep_until(heard + PATIENCE), if turns > 0 => break (Err(script::too_long()), String::new()),
        }
    };
    let failed = result.is_err();
    let mut text = match result {
        Ok(r) if r.is_empty() => format!("is done, with {asked} agents. It returned nothing.\n"),
        Ok(r) => {
            let rest = if r.len() > RESULT_BYTES { format!(" {}", keeper.keep(&r, false)) } else { String::new() };
            format!("is done, with {asked} agents. It returned:\n{}{rest}\n", shortened(&r, RESULT_BYTES))
        }
        Err(e) => format!("did not finish, with {asked} agents: {}.\n", shortened(e.trim_end_matches('.'), script::ERROR_BYTES)),
    };
    if !at_work.is_empty() {
        text.push_str(&format!("{} agents still worked and were stopped.\n", at_work.len()));
    }
    if !log.is_empty() {
        text.push_str(&format!("Its log:\n{log}"));
    }
    (text, failed)
}

pub struct Workflow {
    spec: Spec,
    make: Arc<Make>,
    jobs: Arc<Jobs>,
    notices: Notices,
    /// For checking script files, since `plan` looks into them.
    settings: Arc<Settings>,
    slots: Arc<Semaphore>,
    shared: Arc<Shared>,
    roles: Arc<[String]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct WorkflowArgs {
    script: Option<String>,
    script_path: Option<String>,
    args: Option<Value>,
    // Claude Code ignores these two as well: the script says them itself.
    #[serde(default, rename = "title")]
    _title: serde::de::IgnoredAny,
    #[serde(default, rename = "description")]
    _description: serde::de::IgnoredAny,
}

impl WorkflowArgs {
    fn read(input: &Value) -> Result<WorkflowArgs, String> {
        let mut a: WorkflowArgs = args("Workflow", input)?;
        // The script gets them as they were given, with the nulls in them.
        a.args = input.get("args").filter(|v| !v.is_null()).cloned();
        Ok(a)
    }

    /// The texts in the arguments, which a script can hand to its agents.
    fn words(&self) -> String {
        let mut all = String::new();
        self.args.iter().for_each(|v| words(v, &mut all));
        all
    }
}

impl Workflow {
    pub fn new(
        make: Arc<Make>,
        jobs: Arc<Jobs>,
        notices: Notices,
        settings: Arc<Settings>,
        shared: Arc<Shared>,
        roles: Arc<[String]>,
    ) -> Workflow {
        let schema = json!({
            "type": "object",
            "properties": {
                "script": {"type": "string", "description": "The JavaScript text"},
                "scriptPath": {"type": "string", "description": "A file with the script, instead of script"},
                "args": {"description": "Any JSON value. The script sees it as args"}
            },
            "additionalProperties": false
        });
        let text = "Runs a script that leads several agents, for work that needs many of them. Only when the user \
                    asked for it. Load the skill workflow-authoring first: it explains scripts. Runs in the \
                    background; a notice brings the result.";
        let slots = Arc::new(Semaphore::new(AT_ONCE));
        Workflow { spec: Spec::new("Workflow", text, schema), make, jobs, notices, settings, slots, shared, roles }
    }

    /// Reads a script file, and says where it really is. The guard only sees that a workflow runs, so the rules for
    /// reading are applied here.
    fn load(&self, path: &str, project: &Path) -> Result<(String, PathBuf), String> {
        let paths = Paths::of(project, [path])?;
        let settings = if project == self.settings.project() { None } else { Some(self.settings.moved(project)?) };
        let settings = settings.as_ref().unwrap_or(&self.settings);
        let decision = settings.decide("Read", &Subject::Paths(&paths), &[]);
        if decision == Decision::Deny {
            return Err(format!(
                "{path} can't be a script: a rule of the user keeps it from being read. Leave it, and tell the user \
                 if the task needs it."
            ));
        }
        if decision == Decision::Ask || settings.any_sensitive(&paths) {
            return Err(format!(
                "{path} can't be a script by its path: reading it needs a yes from the user, which scriptPath can't \
                 ask for. Read it with Read, which asks the user, and pass its text as script."
            ));
        }
        let real = &paths.real()[0];
        if !real.is_file() {
            return Err(format!("There is no file {path}."));
        }
        let mut bytes = Vec::new();
        let read = std::fs::File::open(real).and_then(|f| f.take(SCRIPT_BYTES as u64 + 1).read_to_end(&mut bytes));
        read.map_err(|e| format!("Can't read {path}: {e}."))?;
        // Before the encoding, since the end of what was read may fall inside a character.
        if bytes.len() > SCRIPT_BYTES {
            return Err(oversize());
        }
        let text = String::from_utf8(bytes).map_err(|_| format!("Can't read {path}: it is not UTF-8 text."))?;
        Ok((text.strip_prefix('\u{feff}').unwrap_or(&text).into(), real.clone()))
    }
}

impl Tool for Workflow {
    fn spec(&self) -> &Spec {
        &self.spec
    }
    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        let a = WorkflowArgs::read(input)?;
        let (text, from) = match (&a.script, &a.script_path) {
            (Some(s), None) => (s.clone(), String::new()),
            (None, Some(p)) => {
                let (text, real) = self.load(p, project)?;
                (text, format!(" from {}", display(&real)))
            }
            _ => return Err("Give either script or scriptPath.".into()),
        };
        if text.len() > SCRIPT_BYTES {
            return Err(oversize());
        }
        let explains = "The skill workflow-authoring explains scripts.";
        let meta = script::check(&text).map_err(|e| format!("{} {explains}", shortened(&e, 400)))?;
        // All that will run, with the script last, so that nothing in it passes for the rest of the question.
        let given = a.args.as_ref().map(|v| format!("\nargs: {v}")).unwrap_or_default();
        let script = text.replace("\r\n", "\n");
        let says = format!("run the workflow {}{from}{given}\nThe script:\n{script}", meta.name);
        Ok(Plan {
            says: Some(says),
            in_full: true,
            effects: vec![XEffect::OnRequestOnly],
            // Nobody knows who wrote a script file, so it counts as the agent's own.
            writes_script: true,
            hands_over: Some(text + &a.words()),
            ..Access::Outside.into()
        })
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let a = WorkflowArgs::read(job.input());
        // The text that was checked, since the file may have changed since.
        let text = a.as_ref().ok().and_then(|a| Some(job.hands_over()?.strip_suffix(&a.words())?.to_string()));
        let started = (|| {
            let text = text.ok_or("Wrong arguments.")?;
            // Not `check`, which compiles the script again and can take too long after the user's yes.
            let script::Meta { name, description } = script::about(&text)?;
            let a = a?;
            // The model need not have read the file, so its addresses are from content.
            if a.script_path.is_some() {
                self.shared.saw(&text);
            }
            let id = self.jobs.number();
            let settings = job.shared_settings();
            let (make, slots) = (self.make.clone(), self.slots.clone());
            let (shared, keeper) = (self.shared.clone(), job.keeper());
            let crew = Crew { make, settings, name: format!("{name} {id}").into(), slots, shared, keeper, roles: self.roles.clone() };
            let (notices, what) = (self.notices.clone(), format!("workflow {name}: {}", cut(&description, 100)));
            let work = lead(crew, text, a.args.map(|v| v.to_string()));
            let jobs = self.jobs.clone();
            self.jobs.start(id, what, async move {
                let (end, failed) = work.await;
                if failed {
                    jobs.failed("Workflow", &end);
                }
                notices.send(format!("Workflow {name} (task {id}) {end}"));
            });
            let text = format!("The workflow runs in the background as task {id}. A notice will bring its result.");
            Ok(Output { started: vec![id], ..Output::ok(text) })
        })();
        Box::pin(async move { started.unwrap_or_else(|e: String| Output::error(e)) })
    }
}
