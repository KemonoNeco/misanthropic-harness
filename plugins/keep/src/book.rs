//! A list in a file that a user can read: a line on what it is, and then one line of JSON for each entry.

use serde::de::DeserializeOwned;
use serde::Serialize;
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::path::PathBuf;

#[derive(Clone)]
pub struct Book {
    pub file: PathBuf,
    /// The first line. With it the file is no JSON as a whole, whose paths the settings would take for files of a program that the user
    /// starts beside the agent, and close.
    pub head: &'static str,
}

impl Book {
    /// All entries. One that can't be read is an error, since the user has to know that a decision of theirs is lost.
    pub fn all<T: DeserializeOwned>(&self) -> Result<Vec<T>, String> {
        let failed = |e: String| format!("{} can't be read: {e}", self.file.display());
        let text = match std::fs::read_to_string(&self.file) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(failed(e.to_string())),
        };
        let lines = text.lines().skip(1).filter(|l| !l.trim().is_empty());
        lines.map(|l| serde_json::from_str(l).map_err(|e| failed(e.to_string()))).collect()
    }

    /// Several programs can do this at once.
    pub fn change<T: DeserializeOwned + Serialize>(&self, f: impl FnOnce(&mut Vec<T>)) -> Result<(), String> {
        let failed = |e: std::io::Error| format!("{} can't be written: {e}", self.file.display());
        let folder = self.file.parent().ok_or("It has no folder.")?;
        std::fs::create_dir_all(folder).map_err(failed)?;
        let lock = File::options().create(true).truncate(false).write(true).open(folder.join("lock")).map_err(failed)?;
        lock.lock().map_err(failed)?;
        let mut all = self.all()?;
        f(&mut all);
        let mut new = tempfile::NamedTempFile::new_in(folder).map_err(failed)?;
        let mut text = format!("{}\n", self.head);
        for one in &all {
            text += &(serde_json::to_string(one).map_err(|e| e.to_string())? + "\n");
        }
        new.write_all(text.as_bytes()).and_then(|()| new.as_file().sync_all()).map_err(failed)?;
        new.persist(&self.file).map(drop).map_err(|e| failed(e.error))
    }
}
