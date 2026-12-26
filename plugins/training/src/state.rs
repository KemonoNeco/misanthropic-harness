//! What is kept between rounds: one small file, and locks for the programs that use it.

use crate::example::For;
use misan_harness::settings::native;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const STATE: &str = "training.json";
/// How long to wait for another program that changes the state, which takes only a moment.
const PATIENCE: Duration = Duration::from_secs(2);

/// What the user found in the terms of a service.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Terms {
    /// Whether answers of its models may be used to train another one.
    pub may_train: bool,
    /// What was read, and where.
    pub note: String,
    /// Milliseconds since 1970.
    pub at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct State {
    /// The examples that the user took out: their ids, with the numbers of their texts.
    pub taken_out: BTreeMap<String, String>,
    /// Those that held a fact once. They stay out also when the fact is deleted from the memory.
    pub had_fact: BTreeMap<String, String>,
    pub terms: BTreeMap<String, Terms>,
    /// The number of the last round.
    pub last: u32,
    /// The round that is running. Still there when a program begins: the last one crashed.
    pub running: Option<String>,
    /// The local model was stopped, or runs with something else than usual. Written before that happens.
    pub model_down: bool,
    /// The adapters that were switched on, the one that is on last.
    pub on: BTreeMap<For, Vec<String>>,
    /// The last round when the user was told that there is enough to train on, and how much that was.
    pub told: (String, usize),
    /// The guard that judges along without any effect.
    pub beside: Option<String>,
}

impl State {
    pub fn is_taken_out(&self, id: &str, content: &str) -> bool {
        self.taken_out.contains_key(id) || self.taken_out.values().any(|c| c == content)
    }

    pub fn had_fact(&self, id: &str, content: &str) -> bool {
        self.had_fact.contains_key(id) || self.had_fact.values().any(|c| c == content)
    }

    pub fn may_use(&self, service: &str) -> bool {
        self.terms.get(service).is_some_and(|t| t.may_train)
    }
}

/// The folder with the state. The system lets go of each lock if a program ends, however it does.
pub(crate) struct Files {
    pub folder: PathBuf,
}

impl Files {
    pub fn open(folder: &Path) -> Result<Files, String> {
        private_folder(&folder.join("rounds")).map_err(cant)?;
        // Without the prefix of Windows, since other programs get paths in it.
        Ok(Files { folder: native(&folder.canonicalize().map_err(cant)?) })
    }

    /// The right to stop and start the local model, for as long as this is kept. Nothing if another program has it.
    pub fn work(&self) -> Result<Option<File>, String> {
        let file = lock_file(&self.folder.join("work.lock")).map_err(cant)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(cant(e)),
        }
    }

    /// The state as it is now. It is replaced as a whole, so this needs no lock.
    pub fn read(&self) -> Result<State, String> {
        let since = Instant::now();
        loop {
            match std::fs::read(self.folder.join(STATE)) {
                Ok(text) => return self.parse(&text),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(State::default()),
                // On Windows, a file can't be opened in the moment in which it is replaced.
                Err(e) if since.elapsed() > PATIENCE => return Err(cant(e)),
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }

    /// Starting anew would bring back what the user took out, so only they can decide that.
    fn parse(&self, text: &[u8]) -> Result<State, String> {
        let file = self.folder.join(STATE);
        serde_json::from_slice(text).map_err(|e| format!("The state of the training in {} is damaged: {e}. Repair or delete it.", file.display()))
    }

    /// Reads the state, changes it and saves it if it is another one then. No other program can do so in between.
    pub fn change<T>(&self, change: impl FnOnce(&mut State) -> T) -> Result<T, String> {
        let _alone = self.hold()?;
        let mut state = self.read()?;
        let before = serde_json::to_vec_pretty(&state).map_err(|e| cant(e.into()))?;
        let done = change(&mut state);
        let after = serde_json::to_vec_pretty(&state).map_err(|e| cant(e.into()))?;
        if after != before {
            write_whole(&self.folder.join(STATE), &after).map_err(cant)?;
        }
        Ok(done)
    }

    /// Nobody else changes the state or what is kept of a round while this is held.
    pub fn hold(&self) -> Result<File, String> {
        let file = lock_file(&self.folder.join("state.lock")).map_err(cant)?;
        let since = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::Error(e)) => return Err(cant(e)),
                Err(TryLockError::WouldBlock) if since.elapsed() > PATIENCE => {
                    return Err("Another program is changing the state of the training and does not finish.".into());
                }
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }
}

fn private_folder(path: &Path) -> io::Result<()> {
    let mut new = std::fs::DirBuilder::new();
    new.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut new, 0o700);
    new.create(path)
}

fn lock_file(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).truncate(false).write(true).open(path)
}

/// Writes a file so that it is there whole or not at all, whatever happens meanwhile.
pub(crate) fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut new = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    new.write_all(bytes)?;
    new.as_file().sync_all()?;
    new.persist(path).map(drop).map_err(|e| e.error)
}

pub(crate) fn write_lines<T: Serialize>(path: &Path, all: impl IntoIterator<Item = T>) -> io::Result<()> {
    let mut text = vec![];
    for one in all {
        serde_json::to_writer(&mut text, &one)?;
        text.push(b'\n');
    }
    write_whole(path, &text)
}

pub(crate) fn read_lines<T: DeserializeOwned>(path: &Path) -> io::Result<Vec<T>> {
    let text = std::fs::read(path)?;
    text.split(|b| *b == b'\n').filter(|l| !l.is_empty()).map(|l| serde_json::from_slice(l).map_err(io::Error::from)).collect()
}

pub(crate) fn cant(e: io::Error) -> String {
    format!("Can't use the folder of the training: {e}.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_state_is_never_replaced_by_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let files = Files::open(dir.path()).unwrap();
        files.change(|s| s.last = 7).unwrap();
        assert_eq!(files.read().unwrap().last, 7);
        std::fs::write(dir.path().join(STATE), "{\"last\": ").unwrap();
        assert!(files.change(|s| s.last = 1).unwrap_err().contains("damaged"));
        assert_eq!(std::fs::read(dir.path().join(STATE)).unwrap(), b"{\"last\": ");
    }
}
