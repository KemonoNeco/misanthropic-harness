//! A container for a worker: each of its tool calls runs in there, also reading, writing and searching files. It has the folder of
//! the task and nothing else of this computer, and no network unless the user turned it on for the task. The worker itself, its model,
//! the keys and the database stay outside.
//!
//! Nothing of ours is put into the image. The tools use the shell of the image and a few programs that every small Linux has, such as
//! `cat`, `find` and `grep`. The user names the image, and none is ever fetched here.
//!
//! All containers of a user on this computer are in one line, whatever program and plugin starts them ([`place`]): commands in one folder take
//! turns, and all that run at once take no more memory and processors than the computer has.
//!
//! The program joins it like this. Where [`Containers::find`] fails, the worker gets the usual tools instead, which ask.
//!
//! ```no_run
//! # use misan_plugin_containers::{Containers, TOOLS}; use std::sync::Arc;
//! # async fn join(mut config: misan_harness::session::Config) -> Result<(), String> {
//! let containers = Containers::find("alpine:3").await?;
//! config.tools = Some(TOOLS.iter().map(|t| t.to_string()).collect());
//! config.plugins.push(Arc::new(containers.room("task-7", false)));
//! # Ok(()) }
//! ```

mod engine;
mod folder;
mod room;
mod tools;

use engine::{Engine, Way};
use misan_harness::plugin::{Look, Plugin, Registry};
use misan_harness::settings::{display, Decision, Settings, Subject};
use misan_harness::tools::{Access, Output};
pub use room::{Beside, Talk};
use serde_json::Value;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// The tools that run inside, for [`Config::tools`](misan_harness::session::Config::tools). All others that touch files, run
/// commands or reach out are refused in such a session anyway, so the worker should not be offered them.
pub const TOOLS: [&str; 6] = [READ, WRITE, EDIT, GLOB, GREP, RUN];
const READ: &str = "ContainerRead";
const WRITE: &str = "ContainerWrite";
const EDIT: &str = "ContainerEdit";
const GLOB: &str = "ContainerGlob";
const GREP: &str = "ContainerGrep";
/// The tool for commands. It takes the text in `command` and the time in `seconds`.
pub const RUN: &str = "ContainerRun";

/// Tools that only run a script, which reaches nothing but by calls of other tools. Each of those calls is looked at by itself, and only what runs
/// inside is let through, see [`instead`].
fn only_calls(tool: &str) -> bool {
    tool == "ToolScript" || tool.starts_with("own_")
}

/// The call in the container for one that a script makes with the name of a usual tool. Nothing for those that the container has not.
/// What it can't do as asked, it says itself.
pub fn instead(tool: &str, input: &Value) -> Option<(String, Value)> {
    let mut input = input.clone();
    let name = match tool {
        "Read" => READ,
        "Write" => WRITE,
        "Edit" => EDIT,
        "Glob" => GLOB,
        "Grep" => {
            let all = input.as_object_mut()?;
            // Lines always have their numbers.
            all.remove("-n");
            let is_only = |mode: &Value| mode == "files_with_matches";
            // Without a word about it, the usual tool gives only the names of the files.
            let files_only = all.get("output_mode").is_none_or(is_only);
            if files_only || all["output_mode"] == "content" {
                all.remove("output_mode");
            }
            all.insert("files_only".into(), files_only.into());
            for (from, to) in [("-i", "ignore_case"), ("-C", "context")] {
                if let Some(v) = all.remove(from) {
                    all.insert(to.into(), v);
                }
            }
            GREP
        }
        "Bash" => {
            let all = input.as_object_mut()?;
            all.remove("description");
            if let Some(ms) = all.remove("timeout").and_then(|t| t.as_u64()) {
                all.insert("seconds".into(), ms.div_ceil(1_000).into());
            }
            RUN
        }
        _ => return None,
    };
    Some((name.into(), input))
}

/// Where all programs of this user keep what they have to know of each other's containers. It is the same for each of them, whatever home of its
/// own a program has. Two places would not know of each other, and commands of both could run in one task folder at once.
pub fn place() -> Result<PathBuf, String> {
    let home = std::env::home_dir().filter(|h| h.is_absolute()).ok_or("Nobody knows where your own folder is, so there is no place for containers.")?;
    Ok(home.join(".misan").join("containers"))
}

/// What a container may use at most. All that run at once share what the computer has, so on a small one each gets less.
#[derive(Clone, Debug)]
pub struct Limits {
    pub memory_mb: u32,
    pub processors: f32,
    pub processes: u32,
    /// For `/tmp`, which counts as memory.
    pub temporary_mb: u32,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { memory_mb: 4096, processors: 2.0, processes: 512, temporary_mb: 1024 }
    }
}

/// Docker or Podman, with an image that has what the tools need.
#[derive(Clone)]
pub struct Containers(Arc<Engine>);

impl Containers {
    /// Looks for Docker, then for Podman, and tries the image out. Containers of programs that were cut off are removed here.
    ///
    /// An error means that no worker can have a container here, and says why.
    pub async fn find(image: &str) -> Result<Containers, String> {
        Self::find_in(&place()?, image).await
    }

    /// The same with another place than [`place`]. Only for tests, since those who use different places don't take turns.
    #[doc(hidden)]
    pub async fn find_in(folder: &Path, image: &str) -> Result<Containers, String> {
        Self::find_by(&["docker", "podman"], folder, image).await
    }

    /// The same with these programs, of which the first that works is taken. Only for tests too.
    #[doc(hidden)]
    pub async fn find_by(programs: &[&str], folder: &Path, image: &str) -> Result<Containers, String> {
        let made = std::fs::create_dir_all(folder).and_then(|()| folder.canonicalize());
        let own = made.map_err(|e| format!("The folder {} can't be used for containers: {e}", display(folder)))?;
        let mut why = vec![];
        for program in programs {
            match Engine::new(program, &own, image).await {
                Ok(engine) => return Ok(Containers(engine)),
                Err(e) => why.push(e),
            }
        }
        Err(format!("Workers can't have containers here. {}", why.join(". ")))
    }

    /// What commands left behind that were cut off or stopped, with the folder of the task, for the user. Each text is given once. The next
    /// worker of a folder hears of it by itself, but there may be none any more, so a program asks for the rest here.
    pub fn told(&self) -> Vec<(String, String)> {
        let mut found = vec![];
        self.0.told(None, |all| found = all);
        found
    }

    /// The container of one worker. It is made when the first tool runs, for the project folder of the session, and removed with the
    /// session. `network` is for the user to turn on in the settings of the task, never for a model.
    pub fn room(&self, task: &str, network: bool) -> Room {
        let way = Way { task: task.into(), network, limits: Limits::default(), shown: vec![], env: vec![] };
        Room { engine: self.0.clone(), way, only_commands: false }
    }
}

/// The plugin for the session of one worker.
#[derive(Clone)]
pub struct Room {
    engine: Arc<Engine>,
    way: Way,
    /// Files are read outside as usual, and nothing else is done there.
    only_commands: bool,
}

impl Room {
    pub fn limits(mut self, limits: Limits) -> Room {
        self.way.limits = limits;
        self
    }

    /// For a session that only looks at the work of others and runs their code to test it: just commands run in the container, with [`RUN`]. Files can be
    /// read outside, by the rules of the user, and nothing outside can be changed or started.
    pub fn only_commands(mut self) -> Room {
        self.only_commands = true;
        self
    }

    /// Checks that the project folder of this session can be a task folder, and tells the agent what earlier commands left there.
    fn joins(&self, to: &mut Registry) -> io::Result<()> {
        let settings = to.settings().clone();
        let (folder, own) = (settings.project().to_path_buf(), self.engine.own());
        let is_home = std::env::home_dir().and_then(|h| h.canonicalize().ok()).is_some_and(|h| h.starts_with(&folder));
        let why = if folder.parent().is_none() || is_home {
            "is a whole drive or holds the home folder"
        } else if own.starts_with(&folder) || folder.starts_with(own) {
            "holds the folder for containers, or is in it"
        } else if folder.to_str().is_none() {
            "has a name that is not text"
        } else {
            ""
        };
        if !why.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("the task folder {} {why}, so no worker can have it", display(&folder))));
        }
        to.guard(own);
        self.engine.told(folder.to_str(), |all| all.into_iter().for_each(|(_, text)| to.notices().send(text)));
        Ok(())
    }

    /// A container for a plugin that has a tool of its own for commands, and brings what they may talk to. It has no network, whatever
    /// this room says. `shown` are files of this computer that can be read inside, with their place there, and `env` variables for all in it.
    /// Such a plugin calls this in its `register`, for the session that is about to start.
    pub fn runner(&self, to: &mut Registry, shown: Vec<(PathBuf, String)>, env: Vec<(String, String)>) -> io::Result<Runner> {
        self.joins(to)?;
        let way = Way { network: false, shown, env, ..self.way.clone() };
        Ok(Runner(room::Inner::new(self.engine.clone(), way)))
    }
}

/// Runs the commands of another plugin, each in the container of the session. That is made at the first one and removed with this.
pub struct Runner(room::Inner);

impl Runner {
    /// How long a command may run if nobody says so, and at most, in seconds.
    pub const SECONDS: (u64, u64) = tools::SECONDS;

    /// Runs a command with the shell of the image. The guard must have let it through already.
    pub async fn command(&self, settings: &Arc<Settings>, command: &str, seconds: u64, beside: Beside<'_>) -> Output {
        let most = Duration::from_secs(seconds.clamp(1, tools::SECONDS.1));
        let done = self.0.command(settings, command, most, tools::SAID, Some(beside)).await;
        done.map_or_else(Output::error, |done| tools::shown(done, most.as_secs()))
    }
}

/// What the user's rules for `Bash` say about this command, for a tool of another name that runs it.
pub fn by_rules(settings: &Settings, command: &str) -> Decision {
    settings.decide("Bash", &Subject::Command(command), &[])
}

impl Plugin for Room {
    fn name(&self) -> &str {
        "containers"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        let (settings, folder) = (to.settings().clone(), to.settings().project().to_path_buf());
        self.joins(to)?;
        let mut text = format!(
            "You work in a container. It has the folder {} as {}, and nothing else of this computer. Paths are relative to it. The files that \
             hold keys, or that only the user may change, such as .git, are closed or can only be read there, and the \
             folders that hold them can't be renamed or removed.",
            display(&folder),
            folder::INSIDE
        );
        text += if self.way.network { " It has a network." } else { " It has no network, and nothing that you do can turn it on. If the task needs one, say so." };
        to.instructions(&text);

        let (network, only_commands) = (self.way.network, self.only_commands);
        let rules = settings.clone();
        to.rule(move |look| match look.access {
            Access::Read(_) if only_commands && !TOOLS.contains(&look.tool) => None,
            _ => refuses(look, network, &rules),
        });
        // What the user wants to be asked about for a command, they are asked about here too.
        to.asks(move |look| {
            let command = look.input["command"].as_str().filter(|_| look.tool == RUN)?;
            let asks = settings.decide("Bash", &Subject::Command(command), &[]) == Decision::Ask;
            asks.then(|| "A rule of yours wants a question before such a command. It would run in a container.".into())
        });
        tools::add(to, Arc::new(room::Inner::new(self.engine.clone(), self.way.clone())), self.only_commands);
        Ok(())
    }
}

/// Why a call must not run in the session of a worker. The names of the tools here are not those that the user's rules for files and
/// commands know, so these rules are looked at here.
fn refuses(look: &Look, network: bool, rules: &misan_harness::settings::Settings) -> Option<String> {
    if !TOOLS.contains(&look.tool) {
        // Such as the task list, or handing in a result.
        let own = matches!(look.access, Access::Own) || only_calls(look.tool);
        return (!own).then(|| format!("it would run on the computer itself, and here all work is done in the container. Use {}", TOOLS.join(", ")));
    }
    let changes = matches!(look.access, Access::Change(_));
    if let Access::Read(p) | Access::Change(p) = look.access {
        let closed = p.real().iter().find(|p| rules.stays_closed(p));
        if let Some(p) = closed {
            return Some(format!("{} holds keys, or a rule of the user closes it, so it is not in the container", display(p)));
        }
        let fixed = p.real().iter().find(|p| changes && rules.stays_as_it_is(p));
        return fixed.map(|p| format!("only the user may change {}, so it can only be read in the container", display(p)));
    }
    let command = look.input["command"].as_str().unwrap_or_default();
    // Who wants no commands at all is asked about each script that is held in a folder, by the guard.
    let none_at_all = !network && rules.decide("Bash", &Subject::Nothing, &[]) == Decision::Deny;
    let denied = !none_at_all && rules.decide("Bash", &Subject::Command(command), &[]) == Decision::Deny;
    denied.then(|| "the user's rules don't allow this command, also not in a container".into())
}
