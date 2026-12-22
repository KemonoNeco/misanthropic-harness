//! The training folder: installed engines, datasets and runs. A run is a process of its own that goes on when the
//! session ends, so everything about it is read from its folder, never kept in memory.

use crate::settings::native;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SUPERVISE: &str = include_str!("supervise.py");
const WORKER: &str = include_str!("worker.py");
/// A supervisor that wrote nothing for this long is gone, for example after a power failure.
const SILENCE_MS: u64 = 60_000;

/// A model that a server on this computer keeps in graphics memory, such as llama-server.
#[derive(Clone, Debug, Serialize)]
pub struct LocalModel {
    /// The program and its arguments that end the server.
    pub stop: Vec<String>,
    /// The program and its arguments that start it. It is left running.
    pub start: Vec<String>,
    /// A web address that answers with status 200 once the model can be used.
    pub ready: String,
}

/// Where training happens, and with what. Take all of this only from the user, never from a project: it names programs.
#[derive(Clone, Debug)]
pub struct Lab {
    pub(super) home: PathBuf,
    python: PathBuf,
    /// The folder that the session's [`crate::record::Recorder`] writes to, if training may learn from it.
    pub records: Option<PathBuf>,
    /// Unloaded while a run needs the graphics card, and loaded again after it. If the agent itself works with this
    /// model, wrap it in [`super::Patient`].
    pub local_model: Option<LocalModel>,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Unsloth,
    Heretic,
}

impl Engine {
    pub fn name(self) -> &'static str {
        match self {
            Engine::Unsloth => "unsloth",
            Engine::Heretic => "heretic",
        }
    }
}

/// One thing that a run does.
#[derive(Debug, Default, Serialize)]
pub struct Step {
    pub say: String,
    pub run: Vec<String>,
    pub env: serde_json::Map<String, Value>,
    /// Web addresses, and the files they go to.
    pub fetch: Vec<(String, PathBuf)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Setup,
    Train,
    Ablate,
    Export,
    Compare,
}

/// What the supervisor is to do.
#[derive(Debug, Serialize)]
pub struct Work {
    pub kind: Kind,
    /// What the run is about, for lists.
    pub about: String,
    pub steps: Vec<Step>,
    /// Files that must be there at the end.
    pub expect: Vec<String>,
    /// Seconds that a step gets to save its work when it is stopped.
    pub grace: u32,
    /// The arguments for the worker, and what later calls need to know about the run.
    pub task: Value,
}

/// The parts of job.json that are read again.
#[derive(Clone, Debug, Deserialize)]
pub struct Job {
    pub kind: Kind,
    pub about: String,
    pub created: u64,
    #[serde(default)]
    pub pause: Option<Value>,
    pub task: Value,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct State {
    pub state: String,
    #[serde(default)]
    pub step: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub started: u64,
    #[serde(default)]
    pub updated: u64,
    #[serde(default)]
    pub ended: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct Run {
    pub name: String,
    pub dir: PathBuf,
    pub job: Job,
    pub state: State,
}

impl Run {
    pub fn is_active(&self) -> bool {
        self.state.ended.is_none() && self.state.state != "lost"
    }

    /// The last lines of a file in the run's folder.
    pub fn tail(&self, file: &str, bytes: usize) -> String {
        let text = fs::read(self.dir.join(file)).unwrap_or_default();
        let text = String::from_utf8_lossy(&text[text.len().saturating_sub(bytes)..]).into_owned();
        // Progress bars write one line again and again.
        text.lines().map(|l| l.rsplit('\r').find(|p| !p.trim().is_empty()).unwrap_or("")).collect::<Vec<_>>().join("\n")
    }

    /// The numbers that a step wrote down as it went, oldest first.
    pub fn progress(&self) -> Vec<Value> {
        let text = fs::read_to_string(self.dir.join("progress.jsonl")).unwrap_or_default();
        text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    pub fn result(&self) -> Option<Value> {
        serde_json::from_str(&fs::read_to_string(self.dir.join("result.json")).ok()?).ok()
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Names become folders, so they hold nothing that could lead elsewhere or that Windows reads in its own way.
pub fn good_name(name: &str) -> Result<(), String> {
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_';
    let device = ["con", "prn", "aux", "nul"].contains(&name)
        || (name.len() == 4 && (name.starts_with("com") || name.starts_with("lpt")));
    if name.is_empty() || name.len() > 60 || !name.chars().all(plain) || device {
        return Err(format!("{name:?} can't be a name. Use up to 60 lower-case letters, digits, - and _."));
    }
    Ok(())
}

/// The Python that runs the supervisor and that the engines are installed with. The one in WindowsApps only opens a shop.
fn find_python() -> Option<PathBuf> {
    let all = ["python3", "python"].into_iter().filter_map(|n| which::which_all_global(n).ok()).flatten();
    all.into_iter().find(|p| !p.components().any(|c| c.as_os_str().eq_ignore_ascii_case("WindowsApps")))
}

impl Lab {
    /// `home` takes models, engines and runs, which soon are many gigabytes. It is made if it is missing.
    pub fn new(home: &Path) -> io::Result<Lab> {
        let python = find_python().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Python was not found"))?;
        Lab::with_python(home, &python)
    }

    pub fn with_python(home: &Path, python: &Path) -> io::Result<Lab> {
        for part in ["envs", "data", "runs"] {
            fs::create_dir_all(home.join(part))?;
        }
        let home = native(&fs::canonicalize(home)?);
        Ok(Lab { home, python: python.into(), records: None, local_model: None })
    }

    pub fn python(&self) -> &Path {
        &self.python
    }

    pub fn env(&self, e: Engine) -> PathBuf {
        self.home.join("envs").join(e.name())
    }

    /// A program of an installed engine.
    pub fn program(&self, e: Engine, name: &str) -> PathBuf {
        let (folder, end) = if cfg!(windows) { ("Scripts", ".exe") } else { ("bin", "") };
        self.env(e).join(folder).join(format!("{name}{end}"))
    }

    /// Whether the engine's installation came to its end.
    pub fn is_installed(&self, e: Engine) -> bool {
        self.env(e).join("ready").is_file()
    }

    pub fn dataset(&self, name: &str) -> PathBuf {
        self.home.join("data").join(name)
    }

    /// Where models from Hugging Face are kept. The user's own setting counts, so that nothing is fetched twice.
    pub fn models(&self) -> PathBuf {
        std::env::var_os("HF_HOME").map_or_else(|| self.home.join("hf"), PathBuf::from)
    }

    /// Whether a model from Hugging Face is already here, at least in part.
    pub fn has_model(&self, id: &str) -> bool {
        let folder = self.models().join("hub").join(format!("models--{}", id.replace('/', "--"))).join("snapshots");
        fs::read_dir(folder).is_ok_and(|mut d| d.next().is_some())
    }

    pub fn run(&self, name: &str) -> Result<Run, String> {
        good_name(name)?;
        let dir = self.home.join("runs").join(name);
        let missing = |_| {
            let all: Vec<_> = self.runs().into_iter().map(|r| r.name).collect();
            let all = if all.is_empty() { "none".into() } else { all.join(", ") };
            format!("There is no run called {name}. Runs: {all}.")
        };
        let text = fs::read_to_string(dir.join("job.json")).map_err(missing)?;
        let job: Job = serde_json::from_str(&text).map_err(|e| format!("job.json of {name} can't be read: {e}."))?;
        let mut state =
            State { state: "starting".into(), started: job.created, updated: job.created, ..State::default() };
        if let Some(s) = fs::read_to_string(dir.join("state.json")).ok().and_then(|t| serde_json::from_str(&t).ok()) {
            state = s;
        }
        if state.ended.is_none() && now().saturating_sub(state.updated) > SILENCE_MS {
            state.state = "lost".into();
        }
        Ok(Run { name: name.into(), dir, job, state })
    }

    /// All runs, newest first.
    pub fn runs(&self) -> Vec<Run> {
        let names = fs::read_dir(self.home.join("runs")).into_iter().flatten().flatten();
        let mut all: Vec<_> = names.filter_map(|d| self.run(d.file_name().to_str()?).ok()).collect();
        all.sort_by_key(|r| std::cmp::Reverse(r.job.created));
        all
    }

    /// The run that has the graphics card now.
    pub fn busy(&self) -> Option<Run> {
        self.runs().into_iter().find(|r| r.is_active() && r.job.kind != Kind::Setup)
    }

    /// Makes a folder for a run. A number is added to a name that is taken.
    fn folder(&self, wish: &str) -> Result<(String, PathBuf), String> {
        for n in 1..10_000 {
            let name = if n == 1 { wish.to_string() } else { format!("{wish}-{n}") };
            let dir = self.home.join("runs").join(&name);
            match fs::create_dir(&dir) {
                Ok(()) => return Ok((name, dir)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(format!("No folder for the run could be made: {e}.")),
            }
        }
        Err(format!("Too many runs are called {wish}. Choose another name."))
    }

    /// Starts a run and comes back once it is on its way. Its steps work in the run's folder.
    pub fn start(&self, wish: &str, pause: bool, work: Work) -> Result<Run, String> {
        good_name(wish)?;
        if let Some(r) = self.busy().filter(|_| work.kind != Kind::Setup) {
            return Err(format!(
                "Run {} is using the graphics card. Wait until it ends, or stop it with TrainStop.",
                r.name
            ));
        }
        let (name, dir) = self.folder(wish)?;
        let lock = match work.kind {
            Kind::Setup => format!("setup-{wish}.lock"),
            _ => "gpu.lock".into(),
        };
        let mut job = serde_json::to_value(&work).map_err(|e| e.to_string())?;
        job["created"] = now().into();
        job["lock"] = self.home.join(lock).to_string_lossy().into();
        if let Some(m) = self.local_model.as_ref().filter(|_| pause) {
            job["pause"] = serde_json::to_value(m).map_err(|e| e.to_string())?;
        }
        let put = |file: &str, text: &str| fs::write(dir.join(file), text);
        put("supervise.py", SUPERVISE)
            .and_then(|()| put("worker.py", WORKER))
            .and_then(|()| put("task.json", &work.task.to_string()))
            .and_then(|()| put("job.json", &format!("{job:#}")))
            .map_err(|e| format!("The run could not be written down: {e}."))?;
        self.launch(&name)
    }

    /// Goes on with a run that was stopped or failed.
    pub fn resume(&self, name: &str) -> Result<Run, String> {
        let run = self.run(name)?;
        if run.is_active() {
            return Err(format!("Run {name} is still working."));
        }
        if run.state.state == "done" {
            return Err(format!("Run {name} is done, so there is nothing to go on with."));
        }
        if let Some(r) = self.busy() {
            return Err(format!("Run {} is using the graphics card.", r.name));
        }
        for old in ["stop", "state.json", "error.txt"] {
            match fs::remove_file(run.dir.join(old)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    return Err(format!("{old} could not be removed: {e}."))
                }
                _ => {}
            }
        }
        self.launch(name)
    }

    fn launch(&self, name: &str) -> Result<Run, String> {
        let dir = self.home.join("runs").join(name);
        let open = || fs::OpenOptions::new().create(true).append(true).open(dir.join("supervisor.txt"));
        let command = |flags: u32| {
            let mut c = Command::new(&self.python);
            c.args(["-I", "-X", "utf8"]).arg(dir.join("supervise.py")).arg(&dir).current_dir(&dir).stdin(Stdio::null());
            c.stdout(open()?).stderr(open()?);
            #[cfg(windows)]
            std::os::windows::process::CommandExt::creation_flags(&mut c, flags);
            #[cfg(not(windows))]
            let _ = flags;
            c.spawn()
        };
        // No window, a group of its own, and out of the job that ends with the program that runs the session. Not every
        // job lets go of its processes.
        let child = command(0x0800_0000 | 0x200 | 0x0100_0000).or_else(|_| command(0x0800_0000 | 0x200));
        let mut child = child.map_err(|e| format!("Python could not start: {e}."))?;
        for _ in 0..100 {
            if dir.join("state.json").is_file() {
                return self.run(name);
            }
            if let Ok(Some(s)) = child.try_wait() {
                let said = fs::read_to_string(dir.join("supervisor.txt")).unwrap_or_default();
                return Err(format!("The run ended at once with {s}.\n{}", said.trim()));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err(format!("Run {name} did not report back within 10 seconds. TrainStatus shows whether it still comes."))
    }

    pub fn stop(&self, name: &str) -> Result<(), String> {
        fs::write(self.run(name)?.dir.join("stop"), "").map_err(|e| format!("The run could not be told to stop: {e}."))
    }

    /// What this computer has. The keys are those of `check` in supervise.py.
    pub fn check(&self) -> Result<Value, String> {
        let script = self.home.join("supervise.py");
        fs::write(&script, SUPERVISE).map_err(|e| format!("The training folder can't be written to: {e}."))?;
        let mut c = Command::new(&self.python);
        c.args(["-I", "-X", "utf8"]).arg(script).arg("--check").arg(&self.home).stdin(Stdio::null());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
        let out = c.output().map_err(|e| format!("Python could not start: {e}."))?;
        let bad = || format!("The check failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        serde_json::from_slice(&out.stdout).map_err(|_| bad())
    }
}
