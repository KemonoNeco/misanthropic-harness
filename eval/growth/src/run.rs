//! A run of one measure: what was asked for, what is done already, and where it is written. Each case is saved when it is
//! done, so a run can be stopped at any time, and the same command goes on with it.

use crate::model::Models;
use crate::{at, number, Res};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

/// How a run is done. Results are only comparable if these are the same, so they are kept beside the results.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Setup {
    pub measure: String,
    pub model: String,
    pub judge: Option<String>,
    pub temperature: Option<f64>,
    pub seed: Option<u64>,
    pub window: Option<u64>,
    /// With the skills of the data files in place of what the agent learned.
    pub given_skill: bool,
    /// Whether the build has the review.
    pub review: bool,
    /// What a review changes about the agent only waits as a draft.
    pub drafts: bool,
    /// Changes with the data files and with what this program counts as good.
    pub data: String,
    /// Changes with the plugin and the harness too, see [`VERSION`].
    pub version: String,
}

/// The version of this program, with a mark of the plugin and the harness that it was built with. See `build.rs`.
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "+", env!("MISAN_MEASURED"));

/// Limits that change no result, only how much is done and where.
#[derive(Clone, Debug)]
pub struct Limits {
    /// The first so many cases, to try something out. Then no criterion can hold.
    pub cases: Option<usize>,
    /// How long one answer may take, with all its calls.
    pub answer: Duration,
    /// Where the temporary folders go.
    pub worlds: PathBuf,
    /// Where the program files of PostgreSQL are, or go the first time. Each world has a server of its own, and all share these.
    pub programs: PathBuf,
    /// The Python that runs what the agent wrote, if that is allowed.
    pub python: Option<String>,
}

impl Default for Limits {
    fn default() -> Limits {
        // Beside this program and not in the folder for temporary files, since others may be able to put programs there.
        let own = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.join("database")));
        Limits {
            cases: None,
            answer: Duration::from_secs(900),
            worlds: std::env::temp_dir(),
            programs: own.unwrap_or_else(|| "database".into()),
            python: None,
        }
    }
}

pub struct Run {
    pub setup: Setup,
    pub limits: Limits,
    pub models: Models,
    folder: PathBuf,
    done: Mutex<BTreeMap<String, Value>>,
}

#[derive(Deserialize, Serialize)]
struct Line {
    case: String,
    result: Value,
}

const RESULTS: &str = "results.jsonl";

/// The results in a folder. A line that was cut short when the program was killed is left out, so its case is done again.
pub fn results(folder: &Path) -> BTreeMap<String, Value> {
    let text = std::fs::read(folder.join(RESULTS)).unwrap_or_default();
    let lines = text.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice::<Line>(l).ok());
    lines.map(|l| (l.case, l.result)).collect()
}

pub fn setup(folder: &Path) -> Option<Setup> {
    serde_json::from_slice(&std::fs::read(folder.join("setup.json")).ok()?).ok()
}

impl Run {
    /// Begins a run in this folder, or goes on with the one that is there.
    pub fn open(folder: &Path, setup: Setup, limits: Limits, models: Models) -> Res<Run> {
        std::fs::create_dir_all(folder.join("talks")).map_err(at("The folder for the results"))?;
        let path = folder.join("setup.json");
        match self::setup(folder) {
            Some(old) if old != setup => {
                return Err(format!(
                    "{} has results of another setup, and those can't be mixed. Take another folder, or remove this one.\nThere: {}\nNow: {}",
                    folder.display(),
                    serde_json::to_string(&old).unwrap_or_default(),
                    serde_json::to_string(&setup).unwrap_or_default()
                ));
            }
            Some(_) => {}
            None if path.exists() => return Err(format!("{} can't be read.", path.display())),
            None => {
                let text = serde_json::to_string_pretty(&setup).map_err(at("The setup"))?;
                std::fs::write(&path, text + "\n").map_err(at(path.display()))?;
            }
        }
        let done = Mutex::new(results(folder));
        Ok(Run { setup, limits, models, folder: folder.into(), done })
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The seed of a case. The halves of a comparison give the same name.
    pub fn seed(&self, of: &str) -> u64 {
        // Servers take 32 bits, and some no more than 31.
        number(&format!("{}/{of}", self.setup.seed.unwrap_or(0))) & 0x7fff_ffff
    }

    /// How many of these to do.
    pub fn some<'a, T>(&self, all: &'a [T]) -> &'a [T] {
        &all[..self.limits.cases.unwrap_or(all.len()).min(all.len())]
    }

    pub fn has(&self, case: &str) -> bool {
        self.done.lock().unwrap_or_else(PoisonError::into_inner).contains_key(case)
    }

    /// Does a case, unless it is done, and saves its result at once.
    pub async fn case<T, F>(&self, name: &str, work: impl FnOnce() -> F) -> Res<T>
    where
        T: DeserializeOwned + Serialize,
        F: Future<Output = Res<T>>,
    {
        let old = self.done.lock().unwrap_or_else(PoisonError::into_inner).get(name).cloned();
        if let Some(old) = old {
            return serde_json::from_value(old).map_err(at(format!("The result of {name}")));
        }
        eprintln!("{}: {name}", self.setup.measure);
        let result = work().await?;
        let value = serde_json::to_value(&result).map_err(at("The result"))?;
        self.keep(&Line { case: name.into(), result: value.clone() })?;
        self.done.lock().unwrap_or_else(PoisonError::into_inner).insert(name.into(), value);
        Ok(result)
    }

    fn keep(&self, line: &Line) -> Res<()> {
        let path = self.folder.join(RESULTS);
        let mut text = serde_json::to_string(line).map_err(at("The result"))? + "\n";
        if std::fs::read(&path).is_ok_and(|t| t.last().is_some_and(|b| *b != b'\n')) {
            text.insert(0, '\n');
        }
        let write = || {
            let mut f = OpenOptions::new().create(true).append(true).open(&path)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()
        };
        write().map_err(at(path.display()))
    }

    /// A new file for the conversation of a case. What a case left there that was stopped midway is gone.
    pub fn talk_file(&self, case: &str) -> Res<File> {
        let path = self.folder.join("talks").join(format!("{}.jsonl", case.replace('/', "--")));
        File::create(&path).map_err(at(path.display()))
    }
}
