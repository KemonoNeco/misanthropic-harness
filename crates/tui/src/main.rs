//! `misan`: a session of the harness in the terminal, or without a window for one task.

use futures::future::BoxFuture;
use misan_tui::Program;
use misan_harness::agent::Ended;
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::http::{Api, Http};
use misan_harness::model::Model;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::{Store, Which};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

const HELP: &str = "\
misan --model NAME [options]

  --model NAME      the model to use
  --url URL         an OpenAI-style service (default: http://127.0.0.1:11434/v1)
  --api KIND        responses or chat, whichever the service has (default: responses)
  --key-env NAME    the environment variable that holds the key for the service
  --effort LEVEL    how much the model thinks: none, minimal, low, medium, high or xhigh, and with --claude
                    low, medium, high, xhigh or max. Not every model knows them (default: the service chooses)
  --window TOKENS   how much the model can hold
  --claude          Claude through its own API, if built with the feature `claude`
  --project DIR     the folder to work in (default: this one)
  --allow RULE      calls to allow without asking, such as \"Bash(cargo test *)\". Can be repeated
  --sessions DIR    save sessions in this folder, which must lie outside the project
  --continue        go on with the newest session of this project
  --resume ID       go on with this session
  -p, --print TASK  no window: do this task, print the answer and end. Nobody is asked, so what
                    needs a yes does not run
  -h, --help        this text";

type Failed = Box<dyn std::error::Error + Send + Sync>;

#[derive(Default)]
struct Args {
    model: Option<String>,
    url: Option<String>,
    api: Option<String>,
    key_env: Option<String>,
    key: Option<String>,
    effort: Option<String>,
    window: Option<u64>,
    claude: bool,
    project: Option<PathBuf>,
    allow: Vec<String>,
    sessions: Option<PathBuf>,
    newest: bool,
    resume: Option<String>,
    print: Option<String>,
    help: bool,
}

impl Args {
    fn read(mut from: impl Iterator<Item = String>) -> Result<Args, String> {
        let mut a = Args::default();
        while let Some(name) = from.next() {
            let mut value = || from.next().ok_or(format!("{name} needs a value."));
            match name.as_str() {
                "--model" => a.model = Some(value()?),
                "--url" => a.url = Some(value()?),
                "--api" => a.api = Some(value()?),
                "--key-env" => a.key_env = Some(value()?),
                "--effort" => a.effort = Some(value()?),
                "--window" => a.window = Some(value()?.parse().map_err(|_| "--window needs a number of tokens.")?),
                "--claude" => a.claude = true,
                "--project" => a.project = Some(value()?.into()),
                "--allow" => a.allow.push(value()?),
                "--sessions" => a.sessions = Some(value()?.into()),
                "--continue" => a.newest = true,
                "--resume" => a.resume = Some(value()?),
                "-p" | "--print" => a.print = Some(value()?),
                "-h" | "--help" => a.help = true,
                _ => return Err(format!("There is no option {name}. --help shows them all.")),
            }
        }
        if a.sessions.is_none() && (a.newest || a.resume.is_some()) {
            return Err("To go on with a session, say with --sessions where they are.".into());
        }
        if a.claude && (a.url.is_some() || a.api.is_some() || a.key_env.is_some()) {
            return Err("--claude does not go with --url, --api or --key-env.".into());
        }
        if let Some(level) = a.effort.as_ref().filter(|l| !a.levels().contains(&l.as_str())) {
            return Err(format!("There is no effort {level}, only: {}.", a.levels().join(", ")));
        }
        Ok(a)
    }

    fn levels(&self) -> &'static [&'static str] {
        if self.claude { &["low", "medium", "high", "xhigh", "max"] } else { &["none", "minimal", "low", "medium", "high", "xhigh"] }
    }

    /// Takes the key out of the variables of this program, since the commands of the agent get those. Only the name of the
    /// variable that the user gave says that it is a key.
    fn take_key(&mut self) -> Result<(), String> {
        if let Some(var) = &self.key_env {
            self.key = Some(std::env::var(var).map_err(|_| format!("The variable {var} is not set."))?);
            std::env::remove_var(var);
        }
        Ok(())
    }

    fn service(&self, name: &str) -> Result<Http, Failed> {
        let api = match self.api.as_deref() {
            None | Some("responses") => Api::Responses,
            Some("chat") => Api::ChatCompletions,
            Some(other) => return Err(format!("--api is responses or chat, not {other}.").into()),
        };
        let mut model = Http::new(api, self.url.as_deref().unwrap_or("http://127.0.0.1:11434/v1"), name);
        if let Some(key) = &self.key {
            model = model.key(key);
        }
        if let Some(tokens) = self.window {
            model = model.window(tokens);
        }
        Ok(model)
    }

    fn model(&self, name: &str, effort: Option<&str>) -> Result<Arc<dyn Model>, Failed> {
        if self.claude {
            return claude(name, self.window, effort);
        }
        let model = self.service(name)?;
        Ok(Arc::new(match effort {
            Some(level) => model.effort(level),
            None => model,
        }))
    }

    async fn models(&self) -> Result<Vec<String>, Failed> {
        if self.claude {
            return claude_models().await;
        }
        Ok(self.service("")?.models().await?)
    }

    /// `resume` goes before what the options say.
    fn config(&self, resume: Option<&str>, newest: bool) -> Result<Config, Failed> {
        let mut settings = Settings::new(self.project.as_deref().unwrap_or(Path::new(".")))?;
        for rule in &self.allow {
            settings = settings.allow(rule)?;
        }
        if let (Some(var), Some(key)) = (&self.key_env, &self.key) {
            settings.hide_key(var, key);
        }
        let name = self.model.as_deref().ok_or("Say with --model which model to use. --help shows all options.")?;
        let model = self.model(name, self.effort.as_deref())?;
        let mut config = Config::new(model, settings, Arc::new(Nobody));
        if let Some(folder) = &self.sessions {
            let store = Store::open(folder)?;
            config.resume = resume.map(String::from);
            if newest && config.resume.is_none() {
                let which = Which { project: Some(config.settings.project().into()), most: 1, ..Which::default() };
                let newest = store.list(&which)?.into_iter().next();
                config.resume = Some(newest.ok_or("There is no saved session of this project.")?.id);
            }
            config.store = Some(store);
        }
        Ok(config)
    }
}

#[cfg(feature = "claude")]
fn claude(name: &str, window: Option<u64>, effort: Option<&str>) -> Result<Arc<dyn Model>, Failed> {
    let mut model = misan_harness::model::claude::Claude::new(anthropic::Client::from_env()?, name);
    if let Some(tokens) = window {
        model = model.window(tokens);
    }
    if let Some(level) = effort {
        model = model.effort(level);
    }
    Ok(Arc::new(model))
}

#[cfg(feature = "claude")]
async fn claude_models() -> Result<Vec<String>, Failed> {
    Ok(misan_harness::model::claude::Claude::new(anthropic::Client::from_env()?, "").models().await?)
}

#[cfg(not(feature = "claude"))]
fn claude(_: &str, _: Option<u64>, _: Option<&str>) -> Result<Arc<dyn Model>, Failed> {
    Err("This program was built without the feature `claude`.".into())
}

#[cfg(not(feature = "claude"))]
async fn claude_models() -> Result<Vec<String>, Failed> {
    Err("This program was built without the feature `claude`.".into())
}

impl Program for Args {
    fn config(&self, resume: Option<&str>) -> Result<Config, String> {
        self.config(resume, false).map_err(|e| e.to_string())
    }
    fn model(&self, name: &str, effort: Option<&str>) -> Result<Arc<dyn Model>, String> {
        self.model(name, effort).map_err(|e| e.to_string())
    }
    fn models(&self) -> BoxFuture<'_, Result<Vec<String>, String>> {
        Box::pin(async { self.models().await.map_err(|e| e.to_string()) })
    }
    fn efforts(&self) -> &[&str] {
        self.levels()
    }
    fn effort(&self) -> Option<String> {
        self.effort.clone()
    }
}

/// Without a window there is no one to ask. The window puts itself in the place of this.
struct Nobody;

impl Approver for Nobody {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Nobody })
    }
}

/// What others wrote must not act on a terminal. A file or another program gets it as it is.
fn shown(text: String, on: impl IsTerminal) -> String {
    if on.is_terminal() { misan_tui::clean(&text) } else { text }
}

async fn run(args: Args) -> Result<ExitCode, Failed> {
    let config = args.config(args.resume.as_deref(), args.newest)?;
    let Some(task) = args.print.clone() else {
        let closed = misan_tui::run_with(config, Arc::new(args)).await?;
        if let Some(id) = closed.session {
            println!("To go on with this session: --resume {id}");
        }
        for folder in closed.worktrees {
            println!("The agent was still in the worktree {}.", folder.display());
        }
        return Ok(ExitCode::SUCCESS);
    };
    let mut agent = session::start(config).await?;
    // The commands of the agent don't hear Ctrl+C on Unix. They end when the agent goes away.
    let mut hears = |_: &str| {};
    let ended = tokio::select! {
        ended = agent.say(&task, &mut hears) => Some(ended),
        _ = tokio::signal::ctrl_c() => None,
    };
    let Some(ended) = ended else {
        drop(agent);
        return Err("Stopped.".into());
    };
    let ended = ended?;
    if let Some(folder) = agent.worktree() {
        eprintln!("The agent was still in the worktree {}.", folder.display());
    }
    match ended {
        Ended::Answer(text) => {
            writeln!(std::io::stdout(), "{}", shown(text, std::io::stdout()))?;
            Ok(ExitCode::SUCCESS)
        }
        other => Err(format!("The task did not come to an end: {other:?}").into()),
    }
}

fn start() -> Result<ExitCode, Failed> {
    let mut args = Args::read(std::env::args().skip(1))?;
    if args.help {
        println!("{HELP}");
        return Ok(ExitCode::SUCCESS);
    }
    // Before there are other threads, which could read the variables at the same time.
    args.take_key()?;
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(run(args))
}

fn main() -> ExitCode {
    start().unwrap_or_else(|e| {
        eprintln!("{}", shown(e.to_string(), std::io::stderr()));
        ExitCode::FAILURE
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(args: &[&str]) -> Result<Args, String> {
        Args::read(args.iter().map(|a| a.to_string()))
    }

    #[test]
    fn the_key_is_not_left_for_commands() {
        std::env::set_var("MISAN_TEST_PLAIN", "some words");
        let mut a = read(&["--key-env", "MISAN_TEST_PLAIN"]).unwrap();
        a.take_key().unwrap();
        assert_eq!(a.key.as_deref(), Some("some words"));
        assert!(std::env::var_os("MISAN_TEST_PLAIN").is_none() && a.take_key().is_err());
    }

    #[test]
    fn another_session_is_new_or_the_one_that_was_chosen_whatever_the_options_said() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(&path).unwrap();
            path.to_string_lossy().into_owned()
        };
        let (project, sessions) = (at("project"), at("sessions"));
        let a = read(&["--model", "m", "--project", &project, "--sessions", &sessions, "--resume", "old", "--effort", "low"]).unwrap();
        assert_eq!(Program::config(&a, None).unwrap().resume, None);
        assert_eq!(Program::config(&a, Some("x")).unwrap().resume.as_deref(), Some("x"));
        assert_eq!(Program::model(&a, "other", Some("high")).unwrap().name(), "other");
        assert_eq!(a.effort().as_deref(), Some("low"));
    }

    #[test]
    fn options_that_make_no_sense_are_told() {
        assert!(read(&["--modle", "x"]).is_err());
        assert!(read(&["--model"]).is_err());
        assert!(read(&["--window", "many"]).is_err());
        assert!(read(&["--continue"]).is_err());
        assert!(read(&["--claude", "--url", "http://x"]).is_err());
        assert!(read(&["--effort", "max"]).is_err() && read(&["--effort", "max", "--claude"]).is_ok());
        let a = read(&["--model", "m", "--allow", "Read", "--allow", "Glob", "-p", "do it"]).unwrap();
        assert_eq!((a.model.as_deref(), a.allow.len(), a.print.as_deref()), (Some("m"), 2, Some("do it")));
    }
}
