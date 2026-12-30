//! Hands a task to Claude Code, with Sonnet or Opus, when the user asks for it or the agent can't do it itself. That works in a copy of the project, with its own login and its own
//! checks. The user sees all that goes out and says yes to each task, and takes the work over from there if they want it. What
//! comes back is text by others, and approves nothing.

mod claude;
mod copy;

pub use claude::find;

use claude::End;
use copy::Copy;
use futures::future::BoxFuture;
use misan_harness::guard::Job;
use misan_harness::plugin::{Plugin, Registry, State};
use misan_harness::settings::display;
use misan_harness::tools::jobs::{Jobs, Notices};
use misan_harness::tools::output::Keeper;
use misan_harness::tools::{args, cut, Access, Output, Plan, Spec, Tool};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

const NAME: &str = "HandToClaude";
/// Bytes of a task with its context, and of Claude's answer in the notice.
const TASK: usize = 100_000;
const ANSWER: usize = 8_000;

const END: &str = "You work in a copy of the project, on a Git branch of its own. Stay in that folder and on that branch. Leave your changes in its files, and push nothing. Run the \
    tests that fit if you may. End with what you did, what is open, and which tests passed or failed.";

/// The plugin. A program turns it on for a user who has Claude Code.
#[derive(Clone)]
pub struct Handover {
    program: PathBuf,
    folder: PathBuf,
    limit: Duration,
}

impl Handover {
    /// `program` is the installed `claude`, and `folder` where the copies go. It should be outside all projects.
    pub fn new(program: impl Into<PathBuf>, folder: impl Into<PathBuf>) -> Handover {
        Handover { program: program.into(), folder: folder.into(), limit: Duration::from_secs(60 * 60) }
    }

    /// How long one task may take. Default: an hour.
    pub fn limit(mut self, limit: Duration) -> Handover {
        self.limit = limit;
        self
    }
}

impl Plugin for Handover {
    fn name(&self) -> &str {
        "handover"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        let state = to.state();
        if let Some(place) = state.get().as_ref().and_then(|v| v["place"].as_str()) {
            // On Unix, nothing ends it if this program is killed.
            let still = if cfg!(unix) { " It may even still be at it." } else { "" };
            to.notices().send(format!(
                "The task that you handed to Claude Code did not run to its end: it was stopped, or the program was closed.{still} What it did \
                 is in {place}. Tell the user, unless they stopped it."
            ));
            state.set(json!({}));
        }
        let (jobs, notices) = (to.jobs(), to.notices());
        let local_only = to.local_only().is_some();
        to.main_tool(HandToClaude { spec: spec(), with: self.clone(), local_only, jobs, notices, state, running: Arc::default() });
        Ok(())
    }
}

struct HandToClaude {
    spec: Spec,
    with: Handover,
    /// The user wants no model from elsewhere, and nothing here can see where Claude Code connects to.
    local_only: bool,
    jobs: Arc<Jobs>,
    notices: Notices,
    /// Where the task that runs now has its copy.
    state: State,
    running: Arc<Mutex<Option<u64>>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    task: String,
    #[serde(default)]
    context: String,
    #[serde(default)]
    model: Which,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Which {
    #[default]
    Sonnet,
    Opus,
}

impl Which {
    /// As Claude Code calls it, which takes the newest of that name.
    fn name(self) -> &'static str {
        match self {
            Which::Sonnet => "sonnet",
            Which::Opus => "opus",
        }
    }
}

fn spec() -> Spec {
    let schema = json!({
        "type": "object",
        "properties": {
            "task": {"type": "string", "description": "What to do, and how to tell that it is done. It knows nothing of this conversation"},
            "context": {"type": "string", "description": "What it has to know and can't find in the project. Leave out what is private and not needed"},
            "model": {"type": "string", "enum": ["sonnet", "opus"], "description": "Default: sonnet, for a clear task. opus for a whole project, a fault that nobody can explain, or what sonnet did not get done"}
        },
        "required": ["task"],
        "additionalProperties": false
    });
    let text = "Hands a coding task to Claude Code, another agent on this computer, which uses the user's own subscription. For when \
        the user asks for that, or for a task that you can't do yourself, such as after two different fixes failed or when it is too large for you. \
        Do yourself what you can. The user sees the text and is asked. It works in a copy of the last commit, in the background, one \
        task at a time, and a notice tells how it ended.";
    Spec::new(NAME, text, schema)
}

/// All that Claude Code gets from here.
fn message(a: &Args) -> String {
    let context = if a.context.trim().is_empty() { String::new() } else { format!("\n\nWhat you should know:\n{}", a.context.trim()) };
    format!("{}{context}\n\n{END}", a.task.trim())
}

fn title(task: &str) -> &str {
    cut(task.trim().lines().next().unwrap_or_default(), 60)
}

impl HandToClaude {
    fn is_busy(&self) -> bool {
        self.running.lock().unwrap_or_else(PoisonError::into_inner).is_some_and(|id| self.jobs.is_running(id))
    }
}

impl Tool for HandToClaude {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        if self.local_only {
            return Err("Nothing was handed over, since only local models may be used here, and Claude Code asks one elsewhere. Only the user can \
                        change that."
                .into());
        }
        let a: Args = args(NAME, input)?;
        if a.task.trim().is_empty() {
            return Err("The task is empty.".into());
        }
        let message = message(&a);
        if message.len() > TASK {
            return Err(format!("This is too long. The most is {TASK} bytes. Name the files that it should read instead."));
        }
        if !self.with.program.is_file() {
            let place = display(&self.with.program);
            return Err(format!("Claude Code is not at {place}. Give the user the task as a text that they can paste into it themselves."));
        }
        if self.is_busy() {
            return Err("Claude Code still works on another task. A notice will tell when it is done, or stop it with TaskStop.".into());
        }
        let start = copy::start(project)?;
        let left = match start.left_behind {
            None => " Not in it: changes that are not committed. How many there are is not known, since the repository names programs of its own that \
                Git would start to find out."
                .into(),
            Some(0) => String::new(),
            Some(n) => format!(" Not in it: changes in {n} files that are not committed."),
        };
        let what = match start.prefix.as_str() {
            "" => display(project),
            folder => format!("the whole repository {}, beginning in its folder {folder}", display(&start.top)),
        };
        let says = format!(
            "Start Claude Code with {} and your own login, on a copy of the last commit of {what}.{left} It works there in its auto \
             mode: its own check decides what it may run, and you are not asked again. What it reads goes to Anthropic, or to the \
             service that your own Claude Code settings name. It gets this text:\n\n{message}",
            a.model.name(),
        );
        Ok(Plan {
            always_ask: true,
            hands_over: Some(message.clone()),
            sends: Some(message),
            says: Some(says),
            in_full: true,
            ..Access::Outside.into()
        })
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (with, jobs, notices, state) = (self.with.clone(), self.jobs.clone(), self.notices.clone(), self.state.clone());
        let running = self.running.clone();
        Box::pin(async move {
            let (Some(message), Ok(Args { model, .. })) = (job.hands_over().map(String::from), args::<Args>(NAME, job.input())) else {
                return Output::error("Wrong arguments.");
            };
            let (project, keeper) = (job.settings().project().to_path_buf(), job.keeper());
            let made = tokio::task::spawn_blocking({
                let with = with.clone();
                move || {
                    let time = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
                    Copy::make(&project, &with.folder, &format!("{:x}", time.as_millis()))
                }
            });
            let copy = match made.await {
                Ok(Ok(c)) => c,
                Ok(Err(e)) => return Output::error(e),
                Err(e) => return Output::error(format!("The copy could not be made: {e}.")),
            };
            let (id, place) = (jobs.number(), display(&copy.project));
            let what = format!("Claude Code: {}", title(&message));
            {
                let mut now = running.lock().unwrap_or_else(PoisonError::into_inner);
                if now.is_some_and(|id| jobs.is_running(id)) {
                    let _ = copy.remove();
                    return Output::error("Claude Code works on another task already.");
                }
                *now = Some(id);
                state.set(json!({"place": place}));
                jobs.start(id, what.clone(), async move {
                    let end = claude::run(&with.program, &copy.project, model.name(), &message, with.limit).await;
                    let told = tokio::task::spawn_blocking(move || report(&copy, &message, end, &keeper)).await;
                    let (head, words) = told.unwrap_or_else(|e| (format!("ended, but what it did can't be read: {e}."), String::new()));
                    state.set(json!({}));
                    notices.send_by_others(&format!("Task {id} ({what}) {head}"), &words);
                });
            }
            let text = format!("Claude Code works on it as task {id}, in {place}. A notice will tell when it is done, so don't wait for it.");
            Output { started: vec![id], ..Output::ok(text) }
        })
    }
}

/// What the harness knows about how it ended, and then what others chose: names of files, and Claude's own words.
fn report(copy: &Copy, message: &str, end: End, keeper: &Keeper) -> (String, String) {
    let (how, words) = match end {
        End::Done(t) => ("is done", t),
        End::Failed(t) => ("did not get done", t),
    };
    let long = words.len() > ANSWER;
    let words = if long { format!("{}\n[{}]", cut(&words, ANSWER), keeper.keep(&words, true)) } else { words };
    let words = format!("What Claude Code says:\n{words}");
    let (place, branch) = (display(&copy.project), &copy.branch);
    let check = "Look at the changes there, and run the tests there yourself, before you tell the user what was done, what is open, and \
        which tests passed. It was started in that copy, but whether it changed anything elsewhere was not checked.";
    match copy.changes(&format!("Claude Code: {}", title(message))) {
        Ok(None) => match copy.remove() {
            Ok(()) => (format!("{how}. It changed no file of its copy, so the copy is gone."), words),
            Err(e) => (format!("{how}. It changed no file of its copy, which is in {place} and could not be removed."), format!("{e}\n\n{words}")),
        },
        Ok(Some(changes)) => {
            let where_ = if changes.on_branch {
                format!("Its work is in {place}, on the branch {branch}. {check} Take the work over, such as with git merge {branch}, only if the user wants it.")
            } else {
                format!("Its work is in {place}, but the branch {branch} does not have all of it, so merging that is not enough. {check}")
            };
            (format!("{how}. {where_}"), format!("What changed, as Git tells it:\n{}\n\n{words}", changes.text))
        }
        Err(e) => (format!("{how}. What changed can't be told. Its copy is in {place}. {check}"), format!("{e}\n\n{words}")),
    }
}
