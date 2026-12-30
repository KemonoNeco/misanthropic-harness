//! Terminals: shells that stay open, so that an agent can run programs that ask questions. See N60 in spec/NEXT_PHASE.md.
//!
//! - **The guard checks each line** as it checks a command, together with what the shell remembers and what was typed since the last
//!   command began. The user's rules that refuse a command, or that ask, hold here too. Those that allow one don't.
//! - **Passwords are typed by the user**, see [`Approver::secret`](misan_harness::guard::Approver::secret). The model never gets one,
//!   and it is taken out of what the terminal shows.
//! - **Nothing outlives a terminal.** All that its shell started ends with it, with the session, and when the harness is killed.
//!
//! As with Bash, a program that the user let run can do anything, and the look at a line is a guess from its text.

mod files;
mod line;
mod os;
mod screen;
mod terminal;

use futures::future::BoxFuture;
use misan_harness::guard::{Job, SecretAsk};
use misan_harness::plugin::{Plugin, Registry};
use misan_harness::tools::jobs::Jobs;
use misan_harness::tools::{args, cut, Access, Output, Plan, Spec, Tool, Typed};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};
use terminal::{Secrets, Terminal, Then};

/// Open at once.
const MOST: usize = 8;
const WAIT_MS: u64 = 10_000;
const LONGEST_MS: u64 = 600_000;
/// Bytes of output that the model gets from the start and from the end.
const KEEP: usize = 15_000;

/// Adds the tools for terminals to the main agent. They are held back until the model looks for them.
pub struct Terminals;

impl Plugin for Terminals {
    fn name(&self) -> &str {
        "terminal"
    }
    fn register(&self, to: &mut Registry) -> io::Result<()> {
        let all = Open { all: Arc::default(), jobs: to.jobs(), secrets: Arc::default(), since: SystemTime::now() };
        for what in [What::Open, What::Send, What::Read, What::Password, What::List, What::Close] {
            to.main_tool(TerminalTool { spec: what.spec(), what, open: all.clone() });
        }
        Ok(())
    }
}

/// The terminals of a session, by their numbers. These are those of background tasks, so none is used again.
#[derive(Clone)]
struct Open {
    all: Arc<Mutex<BTreeMap<u64, Arc<Terminal>>>>,
    jobs: Arc<Jobs>,
    secrets: Secrets,
    /// When the session began.
    since: SystemTime,
}

impl Open {
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<u64, Arc<Terminal>>> {
        self.all.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get(&self, id: u64) -> Result<Arc<Terminal>, String> {
        let all = self.lock();
        all.get(&id).cloned().ok_or_else(|| {
            let known: Vec<_> = all.keys().map(u64::to_string).collect();
            let known = if known.is_empty() { "None is open".into() } else { format!("These are open: {}", known.join(", ")) };
            format!("There is no terminal {id}. {known}. TerminalOpen opens one.")
        })
    }
}

/// Ends the shell when the task of the terminal does: when it is closed or stopped, with the session, and after the shell itself.
struct Closes(Arc<Terminal>);

impl Drop for Closes {
    fn drop(&mut self) {
        let terminal = self.0.clone();
        std::thread::spawn(move || terminal.end());
    }
}

#[derive(Clone, Copy, PartialEq)]
enum What {
    Open,
    Send,
    Read,
    Password,
    List,
    Close,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OneArgs {
    terminal: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    terminal: u64,
    wait_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretArgs {
    terminal: u64,
    what: String,
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Key {
    CtrlC,
    CtrlD,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendArgs {
    terminal: u64,
    command: Option<String>,
    #[serde(default)]
    answers: Vec<String>,
    key: Option<Key>,
    wait_ms: Option<u64>,
}

impl SendArgs {
    /// The lines that are typed.
    fn lines(&self) -> Result<Vec<String>, String> {
        match (&self.command, self.key) {
            (Some(c), None) => Ok(std::iter::once(c).chain(&self.answers).cloned().collect()),
            (None, Some(_)) if self.answers.is_empty() => Ok(vec![]),
            _ => Err("Give either command, with answers if you know them, or key.".into()),
        }
    }
}

/// How long to wait at most.
fn wait(ms: Option<u64>) -> Result<u64, String> {
    match ms.unwrap_or(WAIT_MS) {
        ms if ms > LONGEST_MS => Err(format!("wait_ms must be 0 to {LONGEST_MS}.")),
        ms => Ok(ms),
    }
}

impl What {
    fn spec(self) -> Spec {
        let shell = if cfg!(windows) { "PowerShell" } else { "Bash" };
        let number = json!({"type": "integer"});
        let wait = json!({"type": "integer", "description": "How long to wait at most, in milliseconds, up to 600000. Default: 10000"});
        let (name, text, properties, required) = match self {
            What::Open => (
                "TerminalOpen",
                format!(
                    "Opens a {shell} that stays open, in the project folder. For programs that ask questions, or that need a terminal. For all else, \
                     {shell} without a terminal is simpler."
                ),
                json!({}),
                vec![],
            ),
            What::Send => (
                "TerminalSend",
                "Sends a command to an open terminal, or a line to the program that runs there, and gives the output until it ends or waits for more. \
                 The folder, variables and functions stay from one command to the next."
                    .into(),
                json!({
                    "terminal": number,
                    "command": {"type": "string", "description": "The command, or the line for the program. Empty is only Enter"},
                    "answers": {"type": "array", "items": {"type": "string"}, "description": "Lines to type after it, each time the program waits. \
                        Give all that you know, since the user then decides about them once. What it doesn't ask for is not typed"},
                    "key": {"type": "string", "enum": ["ctrl_c", "ctrl_d"], "description": "Instead of command: stop the program, or end its input"},
                    "wait_ms": wait,
                }),
                vec!["terminal"],
            ),
            What::Read => (
                "TerminalRead",
                "Gives what a terminal showed since you last looked, and says whether something still runs there.".into(),
                json!({"terminal": number, "wait_ms": wait}),
                vec!["terminal"],
            ),
            What::Password => (
                "TerminalPassword",
                "Lets the user type a password for the program that asks for it in a terminal. You don't get to see it. Never ask for one in another way."
                    .into(),
                json!({"terminal": number, "what": {"type": "string", "description": "What the password is for, for the user"}}),
                vec!["terminal", "what"],
            ),
            What::List => ("TerminalList", "Lists the open terminals, and what runs in each.".into(), json!({}), vec![]),
            What::Close => (
                "TerminalClose",
                "Closes a terminal and stops all that was started in it.".into(),
                json!({"terminal": number}),
                vec!["terminal"],
            ),
        };
        Spec::new(name, text, json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false}))
    }
}

struct TerminalTool {
    spec: Spec,
    what: What,
    open: Open,
}

impl Tool for TerminalTool {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn deferred(&self) -> bool {
        true
    }

    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        let name = self.spec.name.as_str();
        // Without a line, so that only a rule against all commands stops it.
        let own = || Plan { typed: Some(Typed { shell: os::KIND, line: String::new(), also: vec![] }), own_text: true, ..Access::Own.into() };
        match self.what {
            What::Open | What::List => args::<NoArgs>(name, input).map(|_| own()),
            What::Close => self.open.get(args::<OneArgs>(name, input)?.terminal).map(|_| own()),
            What::Read => {
                let a: ReadArgs = args(name, input)?;
                self.open.get(a.terminal)?;
                Ok(Plan { timeout_ms: Some(wait(a.wait_ms)?), ..own() })
            }
            What::Password => {
                let a: SecretArgs = args(name, input)?;
                if a.what.trim().is_empty() || a.what.len() > 500 {
                    return Err("Say in what, in up to 500 bytes, what the password is for.".into());
                }
                self.open.get(a.terminal)?.wants_secret().map(|_| own())
            }
            What::Send => {
                let a: SendArgs = args(name, input)?;
                let terminal = self.open.get(a.terminal)?;
                let (new, ms) = (a.lines()?, wait(a.wait_ms)?);
                if a.key == Some(Key::CtrlC) {
                    return Ok(own());
                }
                // To end the input can start what was typed before, and is checked as an empty line is.
                let (new, ends) = if a.key.is_some() { (vec![String::new()], true) } else { (new, false) };
                let (c, says) = terminal.check(&new, project, &input.to_string())?;
                let says = if ends { says.replacen("(only Enter)", "(the end of its input)", 1) } else { says };
                let typed = Some(Typed { shell: os::KIND, line: c.line, also: c.also });
                Ok(Plan { typed, says: Some(says), timeout_ms: Some(ms), ..Access::Shell(c.whole).into() })
            }
        }
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (what, open, name) = (self.what, self.open.clone(), self.spec.name.clone());
        Box::pin(async move { run(what, open, &name, job).await.unwrap_or_else(Output::error) })
    }
}

async fn run(what: What, open: Open, name: &str, job: Job) -> Result<Output, String> {
    let input = job.input().clone();
    match what {
        What::Open => start(open, job).await,
        What::List => {
            let all: Vec<_> = open.lock().values().map(|t| format!("{}: {}", t.id, t.stands())).collect();
            Ok(Output::ok(if all.is_empty() { "No terminal is open.".into() } else { all.join("\n") }))
        }
        What::Close => {
            let terminal = open.get(args::<OneArgs>(name, &input)?.terminal)?;
            let ended = terminal.clone();
            let all_gone = tokio::task::spawn_blocking(move || ended.end()).await.unwrap_or(false);
            open.jobs.stop(terminal.id);
            open.lock().remove(&terminal.id);
            let gone = if all_gone { "All that ran in it has ended, as far as it can be found." } else { "Something that ran in it did not end. Tell the user." };
            Ok(gives(&terminal, &job, &format!("Terminal {} is closed. {gone}", terminal.id)))
        }
        What::Read => {
            let a: ReadArgs = args(name, &input)?;
            let terminal = open.get(a.terminal)?;
            let until = Instant::now() + Duration::from_millis(wait(a.wait_ms)?);
            if !terminal.has_news() || a.wait_ms.is_some() {
                terminal.settles(until, false).await;
            }
            let output = gives(&terminal, &job, &terminal.stands());
            forget(&open, &terminal);
            Ok(output)
        }
        What::Password => {
            let a: SecretArgs = args(name, &input)?;
            let terminal = open.get(a.terminal)?;
            let wants = terminal.wants_secret()?;
            let agent_wrote = files::may_run(&wants.runs, &wants.folder, job.settings().project(), open.since);
            let ask = SecretAsk { what: a.what, program: wants.program, sent: wants.sent, agent_wrote, may_show: wants.may_show, heard_others: false };
            let Some(secret) = job.secret(ask).await else {
                return Err("No password was typed: the user didn't want to, or nobody is there who could. Don't ask for it in another way. Press ctrl_c or \
                            close the terminal, and tell the user what is left for them to do."
                    .into());
            };
            // Also for whatever shows it elsewhere, if it is long enough to be told from other words.
            for text in [secret.reveal(), secret.reveal().trim()] {
                job.settings().hide_key("password", text);
            }
            terminal.type_secret(secret.reveal(), wants.step)?;
            drop(secret);
            terminal.settles(Instant::now() + Duration::from_millis(WAIT_MS), false).await;
            Ok(gives(&terminal, &job, &format!("The user typed the password. {}", terminal.stands())))
        }
        What::Send => {
            let a: SendArgs = args(name, &input)?;
            let terminal = open.get(a.terminal)?;
            let until = Instant::now() + Duration::from_millis(wait(a.wait_ms)?);
            let lines = a.lines()?;
            let mut left: Option<(usize, String)> = None;
            match a.key {
                Some(key) => terminal.key(key == Key::CtrlC)?,
                None => terminal.send(&lines[0], &input.to_string(), job.brings_text())?,
            }
            for (i, answer) in lines.iter().enumerate().skip(1) {
                let why = match terminal.settles(until, true).await {
                    Then::Asks => terminal.answer(answer).err(),
                    Then::Done => Some("the program had ended".into()),
                    Then::Late => Some("the time was over and the program did not wait for it yet".into()),
                };
                if let Some(why) = why {
                    left = Some((i, why));
                    break;
                }
            }
            if left.is_none() {
                terminal.settles(until, false).await;
            }
            let mut stands = terminal.stands();
            if let Some((i, why)) = left {
                let list = lines[i..].iter().map(|l| format!("{l:?}")).collect::<Vec<_>>().join(", ");
                stands += &format!(" These answers were not typed, since {}: {list}.", why.trim_end_matches('.'));
            }
            let output = gives(&terminal, &job, &stands);
            forget(&open, &terminal);
            Ok(output)
        }
    }
}

/// Takes a terminal whose shell has ended off the list, once its last output was given.
fn forget(open: &Open, terminal: &Terminal) {
    if terminal.is_over() {
        open.lock().remove(&terminal.id);
    }
}

async fn start(open: Open, job: Job) -> Result<Output, String> {
    if open.lock().len() >= MOST {
        return Err(format!("{MOST} terminals are open, which is the most. Close one first."));
    }
    let (id, settings, secrets) = (open.jobs.number(), job.shared_settings(), open.secrets.clone());
    let opened = tokio::task::spawn_blocking(move || Terminal::open(id, &settings, secrets)).await;
    let terminal = opened.map_err(|_| io::Error::other("it stopped unexpectedly")).flatten().map_err(|e| format!("The terminal could not be opened: {e}."))?;
    let terminal = Arc::new(terminal);
    // If the turn is stopped here, dropping it ends the shell.
    terminal.starts().await?;
    open.lock().insert(id, terminal.clone());
    let closes = Closes(terminal.clone());
    let ends = terminal.over.clone();
    open.jobs.start(id, format!("terminal {id}"), async move {
        let _closes = closes;
        ends.notified().await;
    });
    let text = format!("Terminal {id} is open. {}", terminal.stands());
    Ok(Output { started: vec![id], ..Output::ok(text) })
}

/// The new output, and after it how the terminal stands.
fn gives(terminal: &Terminal, job: &Job, stands: &str) -> Output {
    let (text, by_others) = terminal.news();
    let shown = if text.len() > 2 * KEEP {
        let (start, mut end) = (cut(&text, KEEP), text.len() - KEEP);
        while !text.is_char_boundary(end) {
            end += 1;
        }
        let whole = job.keeper().keep(&text, by_others);
        format!("{start}\n[{} bytes left out here. {whole}]\n{}", end - start.len(), &text[end..])
    } else {
        text
    };
    let line = if shown.is_empty() || shown.ends_with('\n') { "" } else { "\n" };
    let shown = if shown.is_empty() { "[No new output]\n".into() } else { shown };
    Output { by_others, ..Output::ok(format!("{shown}{line}[{stands}]")) }
}
