//! Tools for making models: LoRA adapters and finetunes with Unsloth, and ablations with Heretic.
//!
//! Both are programs of others, installed into the user's training folder and run there as processes of their own. The
//! work takes hours, so a run goes on when the session ends, and a later session can look at it, stop it or go on with
//! it. See docs/training.md.

pub mod data;
pub mod lab;

use super::jobs::Notices;
use super::*;
use crate::model::{Heard, Model, ModelError, Reply, Request};
use crate::settings::{display, Decision, Settings, Subject};
use lab::{good_name, Engine, Job as RunJob, Kind, Run, Step, Work};
pub use lab::{Lab, LocalModel};
use misan_gate::XEffect;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::time::Duration;

/// The versions that the worker was written for.
const UNSLOTH: &str = "2026.12.14";
const HERETIC: &str = "2.1.0";
/// The behaviours that Heretic has settings for, and the names of those files.
const CHANGES: &[(&str, &str)] = &[
    ("refusals", "config.default.toml"),
    ("slop", "config.noslop.toml"),
    ("humor", "config.nohumor.toml"),
    ("sycophancy", "config.nosyco.toml"),
    ("length", "config.terse.toml"),
];
/// How often a watcher looks at its run.
const LOOK: Duration = Duration::from_secs(2);
/// The largest file that goes into a dataset.
const DATA_BYTES: u64 = 500_000_000;

/// What the tools of one session share.
struct Desk {
    lab: Arc<Lab>,
    notices: Notices,
    /// The runs that this session started. It may stop them without asking.
    mine: Mutex<HashSet<String>>,
}

impl Desk {
    /// Tells the agent when the run ends. Stops looking when the agent is gone, while the run goes on.
    fn watch(&self, run: &Run) {
        let (lab, notices, name) = (self.lab.clone(), self.notices.clone(), run.name.clone());
        tokio::spawn(async move {
            while !notices.is_closed() {
                tokio::time::sleep(LOOK).await;
                let (lab, name) = (lab.clone(), name.clone());
                match tokio::task::spawn_blocking(move || lab.run(&name)).await {
                    Ok(Ok(run)) if run.is_active() => {}
                    Ok(Ok(run)) => return notices.send(details(&run)),
                    _ => return,
                }
            }
        });
    }

    fn started(&self, run: Result<Run, String>, pauses: bool) -> Output {
        let run = match run {
            Ok(r) => r,
            Err(e) => return Output::error(e),
        };
        self.mine.lock().unwrap_or_else(PoisonError::into_inner).insert(run.name.clone());
        self.watch(&run);
        let unloads = if pauses { " The local model is unloaded until it ends." } else { "" };
        Output::ok(format!(
            "Run {} has started: {}. It goes on without you, and also when this session ends.{unloads} A notice will tell when \
             it ends, so don't wait for it. TrainStatus shows how it goes.",
            run.name, run.job.about
        ))
    }
}

/// The tools, for the main agent of a session. Runs that are still at work from an earlier session are watched again.
pub fn all(lab: Arc<Lab>, notices: Notices) -> Vec<Arc<dyn Tool>> {
    let desk = Arc::new(Desk { lab, notices, mine: Mutex::default() });
    desk.lab.runs().iter().filter(|r| r.is_active()).for_each(|r| desk.watch(r));
    let make = |what| Arc::new(Train { spec: spec(what), what, desk: desk.clone() }) as Arc<dyn Tool>;
    [
        What::Check,
        What::Setup,
        What::Data,
        What::Start,
        What::Ablate,
        What::Export,
        What::Compare,
        What::Status,
        What::Stop,
    ]
    .map(make)
    .into()
}

/// The names of all these tools, for [`crate::session::Config::hold_back`].
pub const NAMES: &[&str] = &[
    "TrainCheck",
    "TrainSetup",
    "TrainData",
    "TrainStart",
    "TrainAblate",
    "TrainExport",
    "TrainCompare",
    "TrainStatus",
    "TrainStop",
];

#[derive(Clone, Copy, PartialEq)]
enum What {
    Check,
    Setup,
    Data,
    Start,
    Ablate,
    Export,
    Compare,
    Status,
    Stop,
}

struct Train {
    spec: Spec,
    what: What,
    desk: Arc<Desk>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetupArgs {
    engine: Engine,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DataArgs {
    name: String,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    records: bool,
    test_share: Option<f64>,
}

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Method {
    Lora,
    Qlora,
    Gguf,
    Full,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartArgs {
    model: Option<String>,
    data: Option<String>,
    method: Option<Method>,
    gguf_file: Option<String>,
    name: Option<String>,
    steps: Option<u32>,
    epochs: Option<f64>,
    learning_rate: Option<f64>,
    rank: Option<u32>,
    max_length: Option<u32>,
    batch_size: Option<u32>,
    accumulate: Option<u32>,
    seed: Option<u32>,
    /// Handled before the rest is read, see `Train::resumed`.
    #[serde(rename = "resume")]
    _resume: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AblateArgs {
    model: Option<String>,
    change: Option<String>,
    config: Option<String>,
    trials: Option<u32>,
    #[serde(default)]
    quantize: bool,
    name: Option<String>,
    /// Handled before the rest is read, see `Train::resumed`.
    #[serde(rename = "resume")]
    _resume: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Format {
    AdapterGguf,
    MergedGguf,
    Merged,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportArgs {
    run: String,
    format: Format,
    quantization: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompareArgs {
    run: String,
    data: Option<String>,
    examples: Option<u32>,
    answers: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusArgs {
    run: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StopArgs {
    run: String,
}

fn spec(what: What) -> Spec {
    let object = |properties: Value, required: Value| json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false});
    let model = json!({"type": "string", "description": "A Hugging Face name such as Qwen/Qwen3.5-4B, or the full path of a \
                                                        model folder or .gguf file"});
    let name = json!({"type": "string", "description": "A name for the run: lower-case letters, digits, - and _"});
    let resume =
        json!({"type": "string", "description": "A stopped, failed or lost run to go on with. Give nothing else"});
    match what {
        What::Check => Spec::new(
            "TrainCheck",
            "Shows whether this computer is ready to train models: graphics card, memory, disk, installed engines, datasets \
             and runs. Call it before other Train tools.",
            object(json!({}), json!([])),
        ),
        What::Setup => Spec::new(
            "TrainSetup",
            "Installs an engine into the user's training folder: unsloth for TrainStart, TrainExport and TrainCompare, or \
             heretic for TrainAblate. Each is a download of several gigabytes.",
            object(json!({"engine": {"type": "string", "enum": ["unsloth", "heretic"]}}), json!(["engine"])),
        ),
        What::Data => Spec::new(
            "TrainData",
            "Makes a dataset for training. Reads .jsonl and .json with messages, prompt and completion, instruction and \
             output, or text, and plain .txt and .md. With records, it uses this harness's own past sessions, so that a model \
             learns to work with these tools. Repeats and examples with keys or passwords are left out, and some examples are \
             set aside for testing.",
            object(
                json!({
                    "name": {"type": "string", "description": "A new name for the dataset: lower-case letters, digits, - and _"},
                    "files": {"type": "array", "items": {"type": "string"}},
                    "records": {"type": "boolean", "description": "Use past sessions. Default: false"},
                    "test_share": {"type": "number", "description": "0 to 0.5. Default: 0.1"}
                }),
                json!(["name"]),
            ),
        ),
        What::Start => Spec::new(
            "TrainStart",
            "Trains a model on a dataset from TrainData, in the background. Methods: lora, the default, trains a small adapter \
             at 16 bits. qlora needs less memory, but costs quality on some models, such as Qwen3.5. gguf trains an adapter on \
             a GGUF file and moves layers to main memory, for models that don't fit on the card. full changes the whole model \
             and needs about four times the memory of lora. Try a run of 10 to 30 steps before a long one.",
            object(
                json!({
                    "model": model,
                    "data": {"type": "string", "description": "The dataset's name"},
                    "method": {"type": "string", "enum": ["lora", "qlora", "gguf", "full"]},
                    "gguf_file": {"type": "string", "description": "With gguf and a Hugging Face name: the file there, or its first part"},
                    "name": name,
                    "steps": {"type": "integer", "description": "Instead of epochs"},
                    "epochs": {"type": "number", "description": "Default: 1"},
                    "learning_rate": {"type": "number", "description": "Default: 0.0002, or 0.00002 with full"},
                    "rank": {"type": "integer", "description": "Size of the adapter, 1 to 256. Default: 16"},
                    "max_length": {"type": "integer", "description": "Longest example in tokens. More needs more memory. Default: 2048"},
                    "batch_size": {"type": "integer", "description": "Default: 1"},
                    "accumulate": {"type": "integer", "description": "Batches for each step. Default: 4"},
                    "seed": {"type": "integer"},
                    "resume": resume
                }),
                json!([]),
            ),
        ),
        What::Ablate => Spec::new(
            "TrainAblate",
            "Weakens one behaviour of a model without training, by changing the weights that carry it, and saves the changed \
             model. Runs in the background and tries many variants, for the least change to everything else. Say which \
             behaviour, or give a Heretic settings file for one of your own.",
            object(
                json!({
                    "model": model,
                    "change": {"type": "string", "enum": CHANGES.iter().map(|c| c.0).collect::<Vec<_>>()},
                    "config": {"type": "string", "description": "A Heretic 2 settings file (.toml), instead of change"},
                    "trials": {"type": "integer", "description": "Variants to try. Default: 100"},
                    "quantize": {"type": "boolean", "description": "Work at 4 bits to need less graphics memory. Default: false"},
                    "name": name,
                    "resume": resume
                }),
                json!([]),
            ),
        ),
        What::Export => Spec::new(
            "TrainExport",
            "Turns the result of a finished run into files for other programs. adapter_gguf: a small file for llama.cpp's \
             --lora, used with the same base model. merged_gguf: one complete model for llama.cpp. merged: a complete model at \
             16 bits for other programs.",
            object(
                json!({
                    "run": {"type": "string"},
                    "format": {"type": "string", "enum": ["adapter_gguf", "merged_gguf", "merged"]},
                    "quantization": {"type": "string", "description": "For GGUF, such as q8_0, the default, or q4_k_m"}
                }),
                json!(["run", "format"]),
            ),
        ),
        What::Compare => Spec::new(
            "TrainCompare",
            "Compares a finished run with the model it began from, on test examples that it did not learn from: the loss of \
             both, where lower is better, and answers of both to read side by side.",
            object(
                json!({
                    "run": {"type": "string"},
                    "data": {"type": "string", "description": "A dataset. Default: the one that the run learned from"},
                    "examples": {"type": "integer", "description": "For the loss, up to 500. Default: 50"},
                    "answers": {"type": "integer", "description": "Answers to write, up to 50. Default: 5"}
                }),
                json!(["run"]),
            ),
        ),
        What::Status => Spec::new(
            "TrainStatus",
            "Shows how a run goes, with its numbers and the end of its log, or lists all runs. A notice tells when a run ends, \
             so don't call this again and again.",
            object(json!({"run": {"type": "string"}}), json!([])),
        ),
        What::Stop => Spec::new(
            "TrainStop",
            "Stops a run. Training saves its state first, and TrainStart can go on from there with resume.",
            object(json!({"run": {"type": "string"}}), json!(["run"])),
        ),
    }
}

/// Where a model comes from.
enum Source {
    Here(Paths),
    HuggingFace(String),
}

fn source(text: &str, project: &Path) -> Result<Source, String> {
    let path = Path::new(text);
    if path.is_absolute() || text.starts_with('.') || text.starts_with('~') {
        let paths = Paths::of(project, [text])?;
        return if paths.real()[0].exists() { Ok(Source::Here(paths)) } else { Err(format!("There is no {text}.")) };
    }
    let plain = |p: &str| {
        let fits = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
        !p.is_empty() && !p.starts_with(['.', '-']) && p.chars().all(fits)
    };
    match text.split_once('/') {
        Some((a, b)) if plain(a) && plain(b) => Ok(Source::HuggingFace(text.into())),
        _ => Err(format!(
            "{text:?} is neither a Hugging Face name such as Qwen/Qwen3.5-4B nor the full path of a model."
        )),
    }
}

/// The user's rules for reading also hold for files that a run will read.
fn may_read(settings: &Settings, paths: &Paths) -> Result<(), String> {
    let denied = settings.decide("Read", &Subject::Paths(paths), &[]) == Decision::Deny;
    if denied || settings.any_sensitive(paths) {
        return Err(format!(
            "{} may not be read.",
            paths.real().iter().map(|p| display(p)).collect::<Vec<_>>().join(", ")
        ));
    }
    Ok(())
}

fn within<T: PartialOrd + std::fmt::Display>(name: &str, v: T, least: T, most: T) -> Result<T, String> {
    if v >= least && v <= most {
        Ok(v)
    } else {
        Err(format!("{name} must be between {least} and {most}."))
    }
}

/// A run that is worked out, but not started.
struct Ready {
    wish: String,
    work: Work,
    effects: Vec<XEffect>,
    /// Files of the user that the run will read.
    reads: Vec<Paths>,
}

fn text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

impl Train {
    fn lab(&self) -> &Lab {
        &self.desk.lab
    }

    fn needs(&self, e: Engine) -> Result<(), String> {
        if self.lab().is_installed(e) {
            return Ok(());
        }
        Err(format!("{0} is not installed. TrainSetup with engine {0} installs it.", e.name()))
    }

    fn dataset(&self, name: &str) -> Result<PathBuf, String> {
        good_name(name)?;
        let dir = self.lab().dataset(name);
        if dir.join("train.jsonl").is_file() {
            Ok(dir)
        } else {
            Err(format!("There is no dataset {name}. TrainData makes one."))
        }
    }

    /// The name that the program will load, and what fetching it means.
    fn model(&self, name: &str, project: &Path, ready: &mut Ready) -> Result<String, String> {
        match source(name, project)? {
            Source::Here(paths) => {
                let path = display(&paths.real()[0]);
                ready.reads.push(paths);
                Ok(path)
            }
            Source::HuggingFace(id) => {
                if !self.lab().has_model(&id) {
                    ready.effects.push(XEffect::Download);
                    ready.work.about += &format!(". Downloads {id} from Hugging Face first");
                }
                Ok(id)
            }
        }
    }

    fn finished(&self, name: &str) -> Result<(Run, PathBuf), String> {
        let run = self.lab().run(name)?;
        let places = [run.dir.join("out/adapter"), run.dir.join("out/model")];
        match places.into_iter().find(|p| p.is_dir()) {
            Some(p) if run.state.state == "done" => Ok((run, p)),
            _ if matches!(run.job.kind, Kind::Train | Kind::Ablate) => {
                Err(format!("Run {name} has no result yet. Its state is: {}.", run.state.state))
            }
            _ => Err(format!("Run {name} made no model. Name the run that did.")),
        }
    }

    /// The step in which the worker does what task.json says.
    fn worker(&self, say: &str) -> Step {
        let python = text(&self.lab().program(Engine::Unsloth, "python"));
        let run = [python.as_str(), "-I", "-u", "-X", "utf8", "worker.py"].map(String::from).into();
        Step { say: say.into(), run, env: self.env(), ..Step::default() }
    }

    fn env(&self) -> serde_json::Map<String, Value> {
        let lab = self.lab();
        let all = [
            ("HF_HOME", text(&lab.models())),
            ("HF_HUB_DISABLE_TELEMETRY", "1".into()),
            ("UNSLOTH_DISABLE_STATISTICS", "1".into()),
            ("UV_CACHE_DIR", text(&lab.home.join("cache"))),
            ("PYTHONUTF8", "1".into()),
        ];
        all.into_iter().map(|(k, v)| (k.into(), v.into())).collect()
    }

    fn setup(&self, a: &SetupArgs) -> Result<Ready, String> {
        let (lab, e) = (self.lab(), a.engine);
        if lab.is_installed(e) {
            return Err(format!("{} is installed already.", e.name()));
        }
        if lab.runs().iter().any(|r| r.is_active() && r.job.kind == Kind::Setup) {
            return Err("An installation is at work already.".into());
        }
        let python = text(&lab.program(e, "python"));
        let step = |say: &str, run: &[&str]| Step {
            say: say.into(),
            run: run.iter().map(|s| s.to_string()).collect(),
            env: self.env(),
            ..Step::default()
        };
        let install = |say: &str, what: &[&str]| {
            let first = [&python, "-I", "-m", "uv", "pip", "install", "--python", &python];
            step(say, &[&first[..], what].concat())
        };
        let own = text(lab.python());
        let mut steps = vec![
            step("making a Python environment", &[&own, "-I", "-m", "venv", "--clear", &text(&lab.env(e))]),
            step(
                "fetching the installer",
                &[&python, "-I", "-m", "pip", "install", "--disable-pip-version-check", "uv"],
            ),
        ];
        let try_it = match e {
            Engine::Unsloth => {
                if cfg!(windows) {
                    // Together with the rest, an old Unsloth would be chosen, since PyTorch's own index lacks this one.
                    steps.push(install("installing torchao", &["torchao"]));
                }
                let package = format!("unsloth=={UNSLOTH}");
                steps.push(install(
                    "installing Unsloth",
                    &[&package, "gguf>=0.17.0", "tiktoken", "--torch-backend=auto"],
                ));
                "import unsloth, trl, datasets"
            }
            Engine::Heretic => {
                let package = format!("heretic-llm=={HERETIC}");
                steps.push(install("installing Heretic", &[&package, "--torch-backend=auto"]));
                let from = |f: &str| format!("https://raw.githubusercontent.com/p-e-w/heretic/v{HERETIC}/{f}");
                let to = |f: &str| lab.env(e).join("settings").join(f);
                steps.push(Step {
                    say: "fetching its settings".into(),
                    fetch: CHANGES.iter().map(|(_, f)| (from(f), to(f))).collect(),
                    ..Step::default()
                });
                "import heretic"
            }
        };
        let last = format!("import pathlib, sys, torch; {try_it}; pathlib.Path(sys.prefix, 'ready').write_text('')");
        steps.push(step("trying it out", &[&python, "-I", "-c", &last]));
        let about = format!("installs {} with PyTorch into {}, several gigabytes", e.name(), text(&lab.env(e)));
        let work =
            Work { kind: Kind::Setup, about, steps, expect: vec![], grace: 0, task: json!({"engine": e.name()}) };
        let effects = vec![XEffect::InstallThirdPartyCode, XEffect::Download];
        Ok(Ready { wish: format!("setup-{}", e.name()), work, effects, reads: vec![] })
    }

    fn train(&self, a: &StartArgs, project: &Path) -> Result<Ready, String> {
        let missing = "Give model and data, or resume.";
        let (model, data) = (a.model.as_deref().ok_or(missing)?, a.data.as_deref().ok_or(missing)?);
        self.needs(Engine::Unsloth)?;
        let is_file = model.to_lowercase().ends_with(".gguf");
        let method = a.method.unwrap_or(if is_file || a.gguf_file.is_some() { Method::Gguf } else { Method::Lora });
        let named = match method {
            Method::Lora => "lora",
            Method::Qlora => "qlora",
            Method::Gguf => "gguf",
            Method::Full => "full",
        };
        if (is_file || a.gguf_file.is_some()) && method != Method::Gguf {
            return Err(format!("A GGUF file can only be trained with method gguf, not {named}."));
        }
        if a.steps.is_some() && a.epochs.is_some() {
            return Err("Give steps or epochs, not both.".into());
        }
        let rate = if method == Method::Full { 2e-5 } else { 2e-4 };
        let steps = a.steps.map(|s| within("steps", s, 1, 1_000_000)).transpose()?;
        let length = steps.map_or(format!("{} epochs", a.epochs.unwrap_or(1.0)), |s| format!("{s} steps"));
        let mut task = json!({
            "do": "train", "method": named, "data": text(&self.dataset(data)?), "dataset": data, "steps": steps,
            "epochs": within("epochs", a.epochs.unwrap_or(1.0), 0.01, 1000.0)?,
            "learning_rate": within("learning_rate", a.learning_rate.unwrap_or(rate), 1e-8, 0.1)?,
            "rank": within("rank", a.rank.unwrap_or(16), 1, 256)?,
            "max_length": within("max_length", a.max_length.unwrap_or(2048), 16, 1_000_000)?,
            "batch_size": within("batch_size", a.batch_size.unwrap_or(1), 1, 1024)?,
            "accumulate": within("accumulate", a.accumulate.unwrap_or(4), 1, 1024)?,
            "seed": a.seed.unwrap_or(3407), "save_steps": 50,
        });
        let about = format!("trains {model} on {data} with {named} for {length}");
        let place = if method == Method::Full { "out/model" } else { "out/adapter" };
        let work = Work {
            kind: Kind::Train,
            about,
            steps: vec![self.worker("training")],
            expect: vec![format!(
                "{place}/{}",
                if method == Method::Full { "config.json" } else { "adapter_config.json" }
            )],
            grace: 600,
            task: Value::Null,
        };
        let wish = a.name.clone().unwrap_or_else(|| format!("{data}-{named}"));
        good_name(&wish)?;
        let mut ready = Ready { wish, work, effects: vec![], reads: vec![] };
        let found = self.model(model, project, &mut ready)?;
        (task["model"], task["gguf_file"]) = match (&a.gguf_file, Path::new(&found)) {
            (Some(f), _) if is_file => {
                return Err(format!("model names a GGUF file already, so leave out gguf_file {f}."))
            }
            (Some(f), _) => (found.into(), f.as_str().into()),
            (None, p) if is_file => match (p.parent(), p.file_name()) {
                (Some(dir), Some(file)) => (text(dir).into(), file.to_string_lossy().into()),
                _ => return Err(format!("{found} is no file.")),
            },
            (None, _) if method == Method::Gguf => {
                return Err("Method gguf needs the name of the file in gguf_file.".into())
            }
            (None, _) => (found.into(), Value::Null),
        };
        ready.work.task = task;
        Ok(ready)
    }

    fn ablate(&self, a: &AblateArgs, project: &Path) -> Result<Ready, String> {
        let model = a.model.as_deref().ok_or("Give model, and change or config, or give resume.")?;
        self.needs(Engine::Heretic)?;
        let mut ready = Ready {
            wish: String::new(),
            work: Work {
                kind: Kind::Ablate,
                about: String::new(),
                steps: vec![],
                expect: vec!["out/model/config.json".into()],
                grace: 0,
                task: Value::Null,
            },
            effects: vec![],
            reads: vec![],
        };
        let (what, config) = match (&a.change, &a.config) {
            (Some(c), None) => {
                let (_, file) = CHANGES.iter().find(|(n, _)| n == c).ok_or_else(|| {
                    let all: Vec<_> = CHANGES.iter().map(|c| c.0).collect();
                    format!("change must be one of: {}.", all.join(", "))
                })?;
                (c.as_str(), self.lab().env(Engine::Heretic).join("settings").join(file))
            }
            (None, Some(f)) => {
                let paths = Paths::of(project, [f.as_str()])?;
                let path = paths.real()[0].clone();
                if !path.is_file() {
                    return Err(format!("There is no file {f}."));
                }
                ready.reads.push(paths);
                ("custom", crate::settings::native(&path))
            }
            _ => return Err("Give either change or config.".into()),
        };
        let trials = within("trials", a.trials.unwrap_or(100), 1, 10_000)?;
        ready.wish = a.name.clone().unwrap_or_else(|| format!("ablate-{what}"));
        good_name(&ready.wish)?;
        ready.work.about = format!("weakens {what} in {model} with {trials} trials");
        let found = self.model(model, project, &mut ready)?;
        // Heretic measures with sets of prompts from Hugging Face.
        if !ready.effects.iter().any(|e| matches!(e, XEffect::Download)) {
            ready.effects.push(XEffect::Download);
        }
        ready.work.about += ". Heretic downloads the sets of prompts it measures with";
        let trials = trials.to_string();
        let mut run = vec![text(&self.lab().program(Engine::Heretic, "heretic"))];
        let options = [
            ("--model", found.as_str()),
            ("--n-trials", &trials),
            ("--quantization", if a.quantize { "bnb_4bit" } else { "none" }),
            ("--study-checkpoint-dir", "out/checkpoints"),
            // Without answers to all of these, Heretic asks at the keyboard. The first result is the one with the least
            // of the behaviour.
            ("--checkpoint-action", "continue"),
            ("--trial-index", "0"),
            ("--model-action", "save"),
            ("--export-strategy", "merge"),
            ("--save-directory", "out/model"),
        ];
        run.extend(options.iter().flat_map(|(k, v)| [k.to_string(), v.to_string()]));
        let mut env = self.env();
        env.insert("HERETIC_CONFIG_FILE".into(), text(&config).into());
        ready.work.steps = vec![Step { say: "trying variants".into(), run, env, ..Step::default() }];
        ready.work.task = json!({"do": "ablate", "method": "lora", "model": found, "change": what, "max_length": 2048});
        Ok(ready)
    }

    /// What export and compare begin from: the run's own task, turned to the new purpose.
    fn follow_up(&self, run: &str, kind: Kind, about: String, changes: Value) -> Result<Ready, String> {
        self.needs(Engine::Unsloth)?;
        let (from, place) = self.finished(run)?;
        let mut task = from.job.task;
        task["from"] = text(&place).into();
        if let Value::Object(changes) = changes {
            changes.into_iter().for_each(|(k, v)| task[k.as_str()] = v);
        }
        let (word, say) = if kind == Kind::Export { ("export", "exporting") } else { ("compare", "comparing") };
        let steps = vec![self.worker(say)];
        let work = Work { kind, about, steps, expect: vec!["result.json".into()], grace: 0, task };
        Ok(Ready { wish: format!("{}-{word}", cut(run, 50)), work, effects: vec![], reads: vec![] })
    }

    fn export(&self, a: &ExportArgs) -> Result<Ready, String> {
        let size = a.quantization.as_deref().unwrap_or("q8_0");
        if !size.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(format!("{size:?} is no quantization. Try q8_0 or q4_k_m."));
        }
        let changes = json!({"do": "export", "format": a.format, "quantization": size});
        let named = changes["format"].as_str().unwrap_or("").to_string();
        let mut ready = self.follow_up(&a.run, Kind::Export, format!("exports {} as {named}", a.run), changes)?;
        if a.format == Format::AdapterGguf && !text(&self.finished(&a.run)?.1).ends_with("adapter") {
            return Err(format!("Run {} made a complete model, not an adapter. Use merged_gguf.", a.run));
        }
        if a.format != Format::Merged {
            // Unsloth fetches llama.cpp for this if it is not there.
            ready.effects.push(XEffect::Download);
            ready.work.about += ". Unsloth may download llama.cpp for it";
        }
        Ok(ready)
    }

    fn compare(&self, a: &CompareArgs) -> Result<Ready, String> {
        let own = self.lab().run(&a.run)?.job.task["dataset"].as_str().map(String::from);
        let data = a.data.clone().or(own).ok_or("Name a dataset in data, since this run did not learn from one.")?;
        let changes = json!({
            "do": "compare", "data": text(&self.dataset(&data)?), "answer_tokens": 256,
            "examples": within("examples", a.examples.unwrap_or(50), 1, 500)?,
            "answers": within("answers", a.answers.unwrap_or(5), 0, 50)?,
        });
        let about = format!("compares {} with the model it began from, on {data}", a.run);
        self.follow_up(&a.run, Kind::Compare, about, changes)
    }

    fn resumed(&self, input: &Value, kind: Kind) -> Result<Option<Run>, String> {
        let Some(name) = input.get("resume").and_then(Value::as_str) else { return Ok(None) };
        if input.as_object().is_some_and(|o| o.values().filter(|v| !v.is_null()).count() > 1) {
            return Err("With resume, everything else stays as it was, so give nothing else.".into());
        }
        let run = self.lab().run(name)?;
        if run.job.kind != kind {
            return Err(format!("Run {name} was not started with this tool."));
        }
        Ok(Some(run))
    }

    /// Works out a run. Nothing is changed or fetched yet.
    fn ready(&self, input: &Value, project: &Path) -> Result<Ready, String> {
        let name = self.spec.name.as_str();
        match self.what {
            What::Setup => self.setup(&args(name, input)?),
            What::Start => self.train(&args(name, input)?, project),
            What::Ablate => self.ablate(&args(name, input)?, project),
            What::Export => self.export(&args(name, input)?),
            _ => self.compare(&args(name, input)?),
        }
    }

    fn data_paths(&self, a: &DataArgs, project: &Path) -> Result<Paths, String> {
        good_name(&a.name)?;
        within("test_share", a.test_share.unwrap_or(0.1), 0.0, 0.5)?;
        if self.lab().dataset(&a.name).exists() {
            return Err(format!("There is a dataset {} already. Choose another name.", a.name));
        }
        if a.files.is_empty() && !a.records {
            return Err("Give files, or set records.".into());
        }
        let mut all: Vec<String> = a.files.clone();
        if a.records {
            let none = "The user has not set a folder with records for training.";
            all.push(display(self.lab().records.as_deref().ok_or(none)?));
        }
        Paths::of(project, all.iter().map(String::as_str))
    }
}

/// Reads the files and folders of a call, and writes the dataset.
fn make_data(lab: &Lab, a: &DataArgs, paths: &[PathBuf]) -> Result<String, String> {
    let mut found = data::Found::default();
    let mut texts = 0;
    let read = |p: &Path| {
        let size = fs::metadata(p).map_err(|e| format!("{} can't be read: {e}.", display(p)))?.len();
        if size > DATA_BYTES {
            return Err(format!("{} is larger than 500 MB.", display(p)));
        }
        fs::read(p).map_err(|e| format!("{} can't be read: {e}.", display(p)))
    };
    for p in &paths[..a.files.len()] {
        found.join(data::from_file(p, &read(p)?).map_err(|e| format!("{} {e}.", display(p)))?);
        texts += 1;
    }
    if let Some(dir) = paths.get(a.files.len()) {
        let mut files: Vec<_> = fs::read_dir(dir)
            .map_err(|e| format!("The records can't be read: {e}."))?
            .flatten()
            .map(|f| f.path())
            .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
            .collect();
        files.sort();
        texts += files.len();
        for f in files {
            found.join(data::from_record(&read(&f)?));
        }
    }
    let (train, test, left_out) = found.split(a.test_share.unwrap_or(0.1));
    let list = |m: &std::collections::BTreeMap<String, usize>| {
        m.iter().map(|(why, n)| format!("\n- {n}: {why}")).collect::<String>()
    };
    let left = if left_out.is_empty() { String::new() } else { format!("\nLeft out:{}", list(&left_out)) };
    let Some(first) = train.first() else {
        return Err(format!("Nothing in {texts} files can be learned from, so no dataset was made.{left}"));
    };
    // Under another name until it is complete.
    let (dir, part) = (lab.dataset(&a.name), lab.dataset(&format!("{}.part", a.name)));
    let write = || -> std::io::Result<()> {
        fs::create_dir_all(&part)?;
        for (file, rows) in [("train.jsonl", &train), ("test.jsonl", &test)] {
            let mut out = std::io::BufWriter::new(fs::File::create(part.join(file))?);
            for r in rows {
                writeln!(out, "{r}")?;
            }
            out.flush()?;
        }
        fs::rename(&part, &dir)
    };
    write().map_err(|e| format!("The dataset could not be written: {e}."))?;
    let mut sizes: Vec<_> = train.iter().map(|r| r.to_string().len() / 4).collect();
    sizes.sort();
    let at = |q: usize| sizes[(sizes.len() - 1) * q / 100];
    Ok(format!(
        "Made dataset {} from {texts} files: {} examples to learn from, {} to test with. Rough length in tokens: half have up \
         to {}, the longest {}. Examples longer than max_length are not learned from.{left}\nThe first example begins:\n{}",
        a.name, train.len(), test.len(), at(50), at(100), cut(&first.to_string(), 1000)
    ))
}

fn ago(ms: u64) -> String {
    match ms / 60_000 {
        0 => format!("{} s", ms / 1000),
        m @ 1..=119 => format!("{m} min"),
        m => format!("{} h {} min", m / 60, m % 60),
    }
}

fn state_line(r: &Run) -> String {
    let s = &r.state;
    let took = ago(s.ended.unwrap_or_else(lab::now).saturating_sub(s.started));
    let how = match s.state.as_str() {
        "lost" => "lost: its process is gone. TrainStart or TrainAblate can go on with it with resume".into(),
        "done" => format!("done after {took}"),
        "failed" | "stopped" => format!("{} after {took}", s.state),
        state if s.step.is_empty() => format!("{state} for {took}"),
        state => format!("{state} for {took}, now {}", s.step),
    };
    format!("Run {} ({}) is {how}.", r.name, r.job.about)
}

/// Everything about a run that is worth telling.
fn details(r: &Run) -> String {
    let mut all = state_line(r);
    if let Some(e) = &r.state.error {
        all += &format!("\nError: {e}");
    }
    let progress = r.progress();
    let losses: Vec<_> = progress.iter().filter(|p| p["loss"].is_number()).collect();
    if let (Some(first), Some(last)) = (losses.first(), losses.last()) {
        let (step, of) = (last["step"].as_u64().unwrap_or(0), last["of"].as_u64().unwrap_or(0));
        all += &format!("\nStep {step} of {of}. Loss: {} at first, {} now.", first["loss"], last["loss"]);
        let times = [first, last].map(|p| p["at"].as_u64().unwrap_or(0));
        let steps = step.saturating_sub(first["step"].as_u64().unwrap_or(0));
        if let (true, Some(each)) = (r.is_active(), times[1].saturating_sub(times[0]).checked_div(steps)) {
            all += &format!(" About {} left.", ago(each * of.saturating_sub(step)));
        }
    }
    if let Some(v) = r.result() {
        all += &format!("\nResult: {v}");
    }
    let folder = r.dir.join("out");
    if r.state.state == "done" && folder.is_dir() {
        all += &format!("\nFiles: {}", display(&folder));
    } else if r.state.error.is_none() {
        let log = r.tail("log.txt", 1500);
        all += &format!("\nThe end of its log:\n{}", log.trim());
    }
    all
}

fn gb(v: &Value) -> String {
    format!("{:.0} GB", v.as_f64().unwrap_or(0.0) / 1e9)
}

fn check(lab: &Lab) -> Result<String, String> {
    let c = lab.check()?;
    let mut all = vec![];
    for g in c["gpus"].as_array().into_iter().flatten() {
        let (name, total, free) = (&g[0], &g[1], &g[2]);
        let n = |v: &Value| v.as_str().and_then(|t| t.parse::<f64>().ok()).unwrap_or(0.0) / 1024.0;
        let name = name.as_str().unwrap_or("?");
        all.push(format!("Graphics card: {name}, {:.1} of {:.1} GB free", n(free), n(total)));
    }
    if all.is_empty() {
        all.push("Graphics card: none by NVIDIA was found. Training needs one here.".into());
    }
    all.push(format!("Memory: {} of {} free", gb(&c["memory_free"]), gb(&c["memory"])));
    all.push(format!("Training folder: {}, {} free on its disk", display(&lab.home), gb(&c["disk_free"])));
    all.push(format!("Python: {} at {}", c["python"].as_str().unwrap_or("?"), display(lab.python())));
    for e in [Engine::Unsloth, Engine::Heretic] {
        let state =
            if lab.is_installed(e) { format!("installed, {}", c["engines"][e.name()]) } else { "not installed".into() };
        all.push(format!("{}: {state}", e.name()));
    }
    if lab.local_model.is_some() {
        all.push(
            "A local model is set. It is unloaded while a run works, so its graphics memory counts as free.".into(),
        );
    }
    let mut names: Vec<_> = fs::read_dir(lab.home.join("data")).into_iter().flatten().flatten().collect();
    names.retain(|d| d.path().join("train.jsonl").is_file());
    let names: Vec<_> = names.iter().map(|d| d.file_name().to_string_lossy().into_owned()).collect();
    all.push(format!("Datasets: {}", if names.is_empty() { "none".into() } else { names.join(", ") }));
    all.push(list_runs(lab));
    Ok(all.join("\n"))
}

fn list_runs(lab: &Lab) -> String {
    let runs = lab.runs();
    if runs.is_empty() {
        return "Runs: none".into();
    }
    let more = runs.len().saturating_sub(20);
    let mut all: Vec<_> = runs.iter().take(20).map(state_line).collect();
    if more > 0 {
        all.push(format!("[{more} older runs left out]"));
    }
    all.join("\n")
}

impl Tool for Train {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        let name = self.spec.name.as_str();
        match self.what {
            What::Check => args::<NoArgs>(name, input).map(|_| Access::Own.into()),
            What::Status => {
                let a: StatusArgs = args(name, input)?;
                a.run.map(|r| self.lab().run(&r)).transpose().map(|_| Access::Own.into())
            }
            What::Data => Ok(Access::Read(self.data_paths(&args(name, input)?, project)?).into()),
            What::Stop => {
                let a: StopArgs = args(name, input)?;
                let run = self.lab().run(&a.run)?;
                if !run.is_active() {
                    return Err(format!("Run {} is not at work.", a.run));
                }
                if self.desk.mine.lock().unwrap_or_else(PoisonError::into_inner).contains(&a.run) {
                    return Ok(Access::Own.into());
                }
                let says = Some(format!("Stops run {}, which another session started: {}", a.run, run.job.about));
                Ok(Plan { effects: vec![XEffect::StopForeignProcess], says, ..Access::Outside.into() })
            }
            _ => {
                let kind = if self.what == What::Start { Kind::Train } else { Kind::Ablate };
                let resumes = matches!(self.what, What::Start | What::Ablate);
                let resumed = if resumes { self.resumed(input, kind)? } else { None };
                let (about, effects) = match resumed {
                    // Before their type is checked, since the rest is missing on purpose.
                    Some(run) => (format!("Goes on with run {}, which {}", run.name, run.job.about), vec![]),
                    None => {
                        let r = self.ready(input, project)?;
                        (format!("Starts a run that {}", r.work.about), r.effects)
                    }
                };
                let pauses = if self.pauses() { ". The local model is unloaded meanwhile" } else { "" };
                Ok(Plan { effects, says: Some(format!("{about}{pauses}.")), ..Access::Outside.into() })
            }
        }
    }

    fn parallel(&self) -> bool {
        matches!(self.what, What::Check | What::Status)
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let me = Train { spec: self.spec.clone(), what: self.what, desk: self.desk.clone() };
        // Watching a run needs the runtime, which stays within reach on a thread for blocking work.
        blocking(move || {
            let (input, settings) = (job.input(), job.settings());
            let name = me.spec.name.as_str();
            match me.what {
                What::Check => check(me.lab()).into(),
                What::Status => match args::<StatusArgs>(name, input) {
                    Ok(StatusArgs { run: Some(r) }) => me.lab().run(&r).map(|r| details(&r)).into(),
                    Ok(_) => Output::ok(list_runs(me.lab())),
                    Err(e) => Output::error(e),
                },
                What::Data => args(name, input).and_then(|a| make_data(me.lab(), &a, job.paths())).into(),
                What::Stop => {
                    let stop = |a: StopArgs| me.lab().stop(&a.run).map(|()| a.run);
                    let said = |r| {
                        format!("Run {r} was told to stop. A run that trains saves its state first. A notice follows.")
                    };
                    args(name, input).and_then(stop).map(said).into()
                }
                _ => {
                    if let Some(old) = input.get("resume").and_then(Value::as_str) {
                        return me.desk.started(me.lab().resume(old), me.pauses());
                    }
                    let ready = match me.ready(input, settings.project()) {
                        Ok(r) => r,
                        Err(e) => return Output::error(e),
                    };
                    if let Err(e) = ready.reads.iter().try_for_each(|p| may_read(settings, p)) {
                        return Output::error(e);
                    }
                    me.desk.started(me.lab().start(&ready.wish, me.pauses(), ready.work), me.pauses())
                }
            }
        })
    }
}

impl Train {
    /// Whether this tool's runs unload the local model.
    fn pauses(&self) -> bool {
        self.what != What::Setup && self.lab().local_model.is_some()
    }
}

/// For an agent that works with the local model itself: while a run has that model unloaded, its requests wait until the
/// run has ended and the model is back.
pub struct Patient {
    model: Arc<dyn Model>,
    lab: Arc<Lab>,
}

impl Patient {
    pub fn new(model: Arc<dyn Model>, lab: Arc<Lab>) -> Patient {
        Patient { model, lab }
    }
}

impl Model for Patient {
    fn name(&self) -> &str {
        self.model.name()
    }

    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(async move {
            loop {
                let lab = self.lab.clone();
                let unloaded = |r: Run| matches!(r.job, RunJob { pause: Some(_), .. });
                let waits = tokio::task::spawn_blocking(move || lab.busy().is_some_and(unloaded)).await;
                if !waits.unwrap_or(false) {
                    return self.model.reply(r, heard).await;
                }
                tokio::time::sleep(LOOK).await;
            }
        })
    }
}
