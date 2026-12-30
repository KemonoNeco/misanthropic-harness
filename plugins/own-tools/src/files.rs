//! The folder with the tools. Each version has two files that a user can read: `own_count/1.js` is the script, and `own_count/1.json`
//! says the rest. No file is ever changed or taken away here.

use crate::text::{check_name, Text, META, PREFIX, SCRIPT};
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

/// How often a number that another session just took is counted on.
const TRIES: u64 = 100;

#[derive(Clone)]
pub struct Files {
    pub folder: PathBuf,
    /// Whether tools may change things and run commands.
    pub acts: bool,
}

/// Reads a file, but not more than it may have.
fn read(path: &Path, most: usize) -> Result<String, String> {
    let mut bytes = vec![];
    // Opening a pipe would wait for whoever writes to it.
    if !std::fs::metadata(path).map_err(|e| e.to_string())?.is_file() {
        return Err("it is no plain file".into());
    }
    let file = File::open(path).map_err(|e| e.to_string())?;
    file.take(most as u64 + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    if bytes.len() > most {
        return Err(format!("the file is longer than {most} bytes"));
    }
    String::from_utf8(bytes).map_err(|_| "the file is not plain text".into())
}

/// Writes a file that is there as a whole or not at all, and only if there is none yet.
fn write(path: &Path, text: &str) -> io::Result<()> {
    let folder = path.parent().ok_or(ErrorKind::InvalidInput)?;
    let mut new = tempfile::NamedTempFile::new_in(folder)?;
    new.write_all(text.as_bytes())?;
    new.as_file().sync_all()?;
    new.persist_noclobber(path).map(drop).map_err(|e| e.error)
}

impl Files {
    fn of(&self, name: &str) -> PathBuf {
        self.folder.join(format!("{PREFIX}{name}"))
    }

    /// The names of all tools, without the prefix, in order.
    pub fn names(&self) -> Vec<String> {
        let entries = std::fs::read_dir(&self.folder).into_iter().flatten().flatten();
        let names = entries.filter_map(|e| Some(e.file_name().to_str()?.strip_prefix(PREFIX)?.to_string()));
        let mut names: Vec<_> = names.filter(|n| check_name(n).is_ok() && !self.versions(n).is_empty()).collect();
        names.sort();
        names
    }

    /// The numbers that are taken, and whether both files are there. The second one is written last.
    fn numbers(&self, name: &str) -> Vec<(u64, bool)> {
        let entries = std::fs::read_dir(self.of(name)).into_iter().flatten().flatten();
        let files: Vec<_> = entries.filter_map(|e| e.file_name().into_string().ok()).collect();
        let plain = |n: &str| n.parse::<u64>().ok().filter(|v| v.to_string() == n && *v > 0);
        let ends = |end: &'static str| files.iter().filter_map(move |f| plain(f.strip_suffix(end)?)).collect::<Vec<_>>();
        let (scripts, metas) = (ends(".js"), ends(".json"));
        let mut all: Vec<_> = scripts.iter().chain(&metas).map(|n| (*n, scripts.contains(n) && metas.contains(n))).collect();
        all.sort();
        all.dedup();
        all
    }

    /// The versions of a tool, the newest last.
    pub fn versions(&self, name: &str) -> Vec<u64> {
        self.numbers(name).into_iter().filter(|(_, whole)| *whole).map(|(n, _)| n).collect()
    }

    pub fn read(&self, name: &str, version: u64) -> Result<Text, String> {
        let folder = self.of(name);
        if !folder.is_dir() {
            return Err(format!("The tool {PREFIX}{name} is not there any more. The user may have taken it away."));
        }
        let meta = read(&folder.join(format!("{version}.json")), META);
        let script = read(&folder.join(format!("{version}.js")), SCRIPT);
        let text = meta.and_then(|m| Text::read(m, script?, self.acts));
        let text = text.and_then(|t| if t.about.name == name { Ok(t) } else { Err("its name is another one".into()) });
        text.map_err(|e| format!("Version {version} of {PREFIX}{name} can't be read: {e}"))
    }

    /// Keeps a text as the newest version, and gives its number.
    pub fn save(&self, text: &Text) -> Result<u64, String> {
        let failed = |e: io::Error| format!("The tool could not be saved in {}: {e}", self.folder.display());
        let folder = self.of(&text.about.name);
        std::fs::create_dir_all(&folder).map_err(failed)?;
        let first = self.numbers(&text.about.name).last().map_or(1, |(n, _)| n.saturating_add(1));
        for n in first..first.saturating_add(TRIES) {
            // This takes the number, also from another session that saves now.
            match write(&folder.join(format!("{n}.js")), &text.script) {
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                other => other.map_err(failed)?,
            }
            write(&folder.join(format!("{n}.json")), &text.meta).map_err(failed)?;
            return Ok(n);
        }
        Err(failed(ErrorKind::AlreadyExists.into()))
    }
}
