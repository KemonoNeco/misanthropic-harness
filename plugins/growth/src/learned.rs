//! What an agent wrote about itself, with a journal of each change. Everything lies in the agent's folder as plain text that
//! the user can read, change and delete. The journal keeps each version, so that any of them can be brought back.

use misan_harness::layers::{clock, day};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use misan_harness::place::{with_labels, BEFORE};
use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const SELF: &str = "SELF.md";
/// The number begins like this of changes that only an undo takes back together: skills that were joined, or a passage that was to stay
/// for good and was let go with a change of the character.
pub const JOINED: &str = "with-";
const JOURNAL: &str = "learned/journal.jsonl";

/// Who made a change.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum By {
    /// The agent, while it talked with the user.
    Talk,
    Review,
    TidyUp,
    /// The user changed the file outside of the program.
    User,
    /// The program ended before a change reached the file.
    Interrupted,
}

/// One change of one file. What was there before is what the change before it left.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Change {
    pub id: u64,
    /// Seconds since 1970, and the same on the user's clock.
    pub at: u64,
    pub when: String,
    pub by: By,
    /// Its path in the agent's folder, with slashes.
    pub file: String,
    /// The whole new text. Nothing if the file is gone.
    pub after: Option<String>,
    pub reason: String,
    pub evidence: String,
    pub session: String,
    /// The conversation had text by others before this, such as a web page.
    pub others: bool,
    /// Changes with the same one were made together, and are taken back together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<String>,
    /// The change that this one took back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undoes: Option<u64>,
    /// It waited as a draft, and this is the conversation that the draft came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<String>,
    /// The labels of the places where it was learned.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub places: Vec<String>,
    /// The model that wrote it. Nothing for what the user or the harness changed, and for what is from before this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Why something is changed.
#[derive(Clone, Debug)]
pub struct Why {
    pub by: By,
    pub reason: String,
    pub evidence: String,
    pub session: String,
    pub others: bool,
    pub batch: Option<String>,
    pub draft: Option<String>,
    /// The labels of where it was learned. Nothing for what the harness or the user does to a text that is there, which keeps those that it has.
    pub places: Option<Vec<String>>,
    /// The model that wants it.
    pub model: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Learned {
    folder: PathBuf,
    utc_offset: i32,
    may: May,
}

/// Which files outside of the agent's folder may be changed, where the user has a link to one.
#[derive(Clone, Debug)]
enum May {
    /// Those that the user agreed to.
    These(Vec<PathBuf>),
    All,
}

/// The path of a file with links followed, also if it is gone.
pub fn real(path: &Path) -> PathBuf {
    let whole = path.ancestors().find_map(|a| Some((a, a.canonicalize().ok()?)));
    whole.and_then(|(a, real)| Some(real.join(path.strip_prefix(a).ok()?))).unwrap_or_else(|| path.into())
}

pub fn seconds(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Whether this can be the name of a note, topic or skill. It is one on every system, and leads to no other folder.
pub fn is_name(name: &str) -> bool {
    let fits = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    let device = |n: &str| {
        let numbered = |p| n.strip_prefix(p).is_some_and(|r: &str| r.len() == 1 && r.chars().all(|c| c.is_ascii_digit()));
        ["con", "prn", "aux", "nul"].contains(&n) || numbered("com") || numbered("lpt")
    };
    (1..=60).contains(&name.len()) && name.chars().all(fits) && !name.starts_with('-') && !device(name)
}

fn said(what: &str, path: &Path, e: impl std::fmt::Display) -> String {
    format!("Can't {what} {}: {e}.", path.display())
}

/// The files, and the last change that was made together with this one.
fn back(journal: &[Change], id: u64, keep: bool) -> Result<(BTreeMap<String, Option<String>>, u64), String> {
    let Some(which) = journal.iter().find(|c| c.id == id) else { return Err(format!("There is no change {id}.")) };
    let mut back: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut last = id;
    // Going back to one of several skills that were joined says nothing about the others, which can be there anew. The same for what stays for good.
    let batch = which.batch.as_ref().filter(|b| !(keep && b.starts_with(JOINED)));
    for c in journal.iter().filter(|c| c.id == id || (batch.is_some() && c.batch.as_ref() == batch)) {
        last = last.max(c.id);
        if keep {
            back.insert(c.file.clone(), c.after.clone());
        } else if !back.contains_key(&c.file) {
            let before = journal.iter().rev().find(|b| b.file == c.file && b.id < c.id);
            back.insert(c.file.clone(), before.and_then(|b| b.after.clone()));
        }
    }
    Ok((back, last))
}

/// For the line about a text that no change in the journal left.
fn outside(by: By, why: &Why) -> Why {
    let reason = if by == By::User { "Changed outside of the program." } else { "The change before this was cut off." };
    Why { by, reason: reason.into(), evidence: String::new(), others: false, batch: None, draft: None, places: Some(vec![]), model: None, ..why.clone() }
}

/// The labels of the files, as the journal has them.
pub struct Places {
    all: HashMap<String, Vec<String>>,
    last: HashMap<String, Option<String>>,
}

impl Places {
    /// The labels of a file with this text.
    pub fn of(&self, file: &str, text: Option<&str>) -> Vec<String> {
        let mut labels = self.all.get(file).cloned().unwrap_or_default();
        let is_known = self.last.get(file).is_some_and(|l| l.as_deref() == text);
        if !is_known && text.is_some() {
            labels = with_labels(labels, [BEFORE.to_string()]);
        }
        labels
    }
}

impl Learned {
    pub fn new(agent: &Path, utc_offset: i32) -> Learned {
        Learned { folder: agent.into(), utc_offset, may: May::These(vec![]) }
    }

    /// The same after a yes of the user to changes of these files, wherever they lie.
    pub fn with_yes(&self, files: &[PathBuf]) -> Learned {
        Learned { may: May::These(files.to_vec()), ..self.clone() }
    }

    /// The same for what the user does without the agent.
    pub fn by_the_user(&self) -> Learned {
        Learned { may: May::All, ..self.clone() }
    }

    /// Where the text of a file is really written. The user can keep it elsewhere, with a link here.
    fn target(&self, file: &str) -> PathBuf {
        let path = self.path(file);
        let leads = || Some(real(&path.parent()?.join(std::fs::read_link(&path).ok()?)));
        path.canonicalize().ok().or_else(leads).unwrap_or_else(|| real(&path))
    }

    /// What is removed with a file: a link itself, and not what it leads to.
    fn removed(&self, file: &str) -> PathBuf {
        let path = self.path(file);
        path.parent().zip(path.file_name()).map_or(path.clone(), |(folder, name)| real(folder).join(name))
    }

    /// Those that a change of these files can change outside of the agent's folder.
    pub fn outside(&self, files: &[String]) -> Vec<PathBuf> {
        let mut all: Vec<_> = files.iter().flat_map(|f| [self.target(f), self.removed(f)]).filter(|p| !p.starts_with(real(&self.folder))).collect();
        all.sort();
        all.dedup();
        all
    }

    /// Without a yes, an agent changes nothing outside of its folder.
    fn may_change(&self, file: &str, after: Option<&str>) -> Result<(), String> {
        let at = if after.is_some() { self.target(file) } else { self.removed(file) };
        let is_fine = at.starts_with(real(&self.folder)) || match &self.may { May::All => true, May::These(all) => all.contains(&at) };
        let why = || format!("{file} leads to {}, outside of the agent's folder, and the user did not agree to a change there. It stays as it is.", at.display());
        if is_fine { Ok(()) } else { Err(why()) }
    }

    pub fn path(&self, file: &str) -> PathBuf {
        self.folder.join(file)
    }

    pub fn today(&self) -> String {
        day(SystemTime::now(), self.utc_offset)
    }

    /// The text of a file. Nothing if there is none or it can't be read.
    pub fn read(&self, file: &str) -> Option<String> {
        std::fs::read_to_string(self.path(file)).ok()
    }

    /// Whether there is a file that can't be read as text, such as one that the user saved in an older encoding. Nothing may write
    /// over it, since its text would be in no journal.
    fn is_odd(&self, file: &str) -> bool {
        std::fs::read_to_string(self.path(file)).is_err_and(|e| e.kind() != io::ErrorKind::NotFound)
    }

    /// Whether one of these files was last changed in a conversation with text by others.
    pub fn had_others(&self, files: &[String]) -> bool {
        self.journal().iter().any(|c| c.others && files.contains(&c.file))
    }

    /// The names of the files in a folder that end like this, or of the folders in it.
    pub fn names(&self, folder: &str, end: Option<&str>) -> Vec<String> {
        let of = |e: std::fs::DirEntry| {
            let name = e.file_name().into_string().ok()?;
            let name = match end {
                Some(end) => name.strip_suffix(end)?.to_string(),
                None => e.path().is_dir().then_some(name)?,
            };
            is_name(&name).then_some(name)
        };
        let mut all: Vec<_> = std::fs::read_dir(self.path(folder)).into_iter().flatten().flatten().filter_map(of).collect();
        all.sort();
        all
    }

    /// Keeps other programs away until it is dropped.
    pub fn hold(&self) -> Result<File, String> {
        let path = self.path("learned/.lock");
        let open = || {
            std::fs::create_dir_all(self.path("learned"))?;
            let f = OpenOptions::new().create(true).truncate(false).write(true).open(&path)?;
            f.lock()?;
            Ok::<_, io::Error>(f)
        };
        open().map_err(|e| said("lock", &path, e))
    }

    /// Writes a file so that it is either whole or as it was.
    pub fn write(&self, file: &str, text: &str) -> Result<(), String> {
        // A link stays, and so does who may read the file.
        let path = self.target(file);
        let write = || {
            let folder = path.parent().unwrap_or(Path::new("."));
            std::fs::create_dir_all(folder)?;
            let mut new = tempfile::NamedTempFile::new_in(folder)?;
            if let Ok(old) = std::fs::metadata(&path) {
                new.as_file().set_permissions(old.permissions())?;
            }
            new.write_all(text.as_bytes())?;
            new.as_file().sync_all()?;
            new.persist(&path).map_err(|e| e.error)?;
            Ok::<_, io::Error>(())
        };
        write().map_err(|e| said("write", &path, e))
    }

    fn put(&self, file: &str, text: Option<&str>) -> Result<(), String> {
        let path = self.path(file);
        match text {
            Some(t) => self.write(file, t),
            None => match std::fs::remove_file(&path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(said("remove", &path, e)),
                _ => {
                    // The folder of a skill goes with it, if nothing else is in there.
                    if file.ends_with("/SKILL.md") {
                        let _ = std::fs::remove_dir(path.parent().unwrap_or(&path));
                    }
                    Ok(())
                }
            },
        }
    }

    /// All changes, oldest first. A line that was cut short by a power failure is left out.
    pub fn journal(&self) -> Vec<Change> {
        let text = std::fs::read(self.path(JOURNAL)).unwrap_or_default();
        text.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice(l).ok()).collect()
    }

    /// Where what is in each file was learned. One that anything unlabelled went into counts as learned in private, and so does one that the
    /// user changed by hand.
    pub fn places(&self) -> Places {
        let (mut all, mut last) = (HashMap::<String, Vec<String>>::new(), HashMap::new());
        for c in self.journal() {
            let of_it = all.entry(c.file.clone()).or_default();
            let new = if c.places.is_empty() { vec![BEFORE.to_string()] } else { c.places };
            *of_it = with_labels(std::mem::take(of_it), new);
            last.insert(c.file, c.after);
        }
        Places { all, last }
    }

    fn note(&self, changes: &[Change]) -> Result<(), String> {
        let path = self.path(JOURNAL);
        let write = || {
            let mut f = OpenOptions::new().create(true).read(true).append(true).open(&path)?;
            let mut text = vec![];
            if f.seek(SeekFrom::End(0))? > 0 {
                f.seek(SeekFrom::End(-1))?;
                let mut last = [0];
                f.read_exact(&mut last)?;
                if last != [b'\n'] {
                    text.push(b'\n');
                }
            }
            for c in changes {
                text.extend(serde_json::to_vec(c)?);
                text.push(b'\n');
            }
            f.write_all(&text)?;
            f.sync_all()
        };
        write().map_err(|e| said("write", &path, e))
    }

    /// Whether the user ever wrote or changed this file. It stays theirs, also after a change that they agreed to.
    pub fn is_the_users(&self, file: &str) -> bool {
        if self.is_odd(file) {
            return true;
        }
        let journal = self.journal();
        let was_theirs = || journal.iter().any(|c| c.file == file && c.by == By::User && c.after.is_some());
        self.read(file).is_some() && (self.unseen(&journal, file) == Some(By::User) || was_theirs())
    }

    /// Who changed a file since the last change in the journal, if anyone did.
    fn unseen(&self, journal: &[Change], file: &str) -> Option<By> {
        let now = self.read(file);
        let mut of_it = journal.iter().rev().filter(|c| c.file == file);
        let last = of_it.next();
        if now == last.and_then(|c| c.after.clone()) {
            return None;
        }
        let before = of_it.next().and_then(|c| c.after.clone());
        Some(if last.is_some() && now == before { By::Interrupted } else { By::User })
    }

    fn entry(&self, id: u64, at: SystemTime, file: &str, after: Option<String>, why: &Why, undoes: Option<u64>) -> Change {
        let Why { by, reason, evidence, session, others, batch, draft, places, model } = why.clone();
        let places = places.unwrap_or_else(|| self.places().of(file, self.read(file).as_deref()));
        let (at, when) = (seconds(at), clock(at, self.utc_offset));
        Change { id, at, when, by, file: file.into(), after, reason, evidence, session, others, batch, undoes, draft, places, model }
    }

    /// Changes files, each noted in the journal first. Fails without a change if nothing would be different.
    pub fn change(&self, new: Vec<(String, Option<String>)>, why: &Why) -> Result<Vec<Change>, String> {
        let _held = self.hold()?;
        self.change_held(new, why, None)
    }

    /// The same for one that holds the lock.
    pub fn change_held(&self, new: Vec<(String, Option<String>)>, why: &Why, undoes: Option<u64>) -> Result<Vec<Change>, String> {
        if let Some((file, _)) = new.iter().find(|(f, _)| self.is_odd(f)) {
            let path = self.path(file);
            return Err(format!("{} can't be read as text. Ask the user to save it as UTF-8. Until then it stays as it is.", path.display()));
        }
        let journal = self.journal();
        let now = SystemTime::now();
        let mut id = journal.last().map_or(0, |c| c.id);
        let new: Vec<_> = new.into_iter().map(|(file, after)| (self.read(&file), file, after)).filter(|(now, _, after)| now != after).collect();
        new.iter().try_for_each(|(_, file, after)| self.may_change(file, after.as_deref()))?;
        let mut entry = |file: &str, after: Option<String>, why: &Why, undoes| {
            id += 1;
            self.entry(id, now, file, after, why, undoes)
        };
        let (mut unseen, mut made) = (vec![], vec![]);
        for (now, file, after) in new {
            if let Some(by) = self.unseen(&journal, &file) {
                unseen.push(entry(&file, now, &outside(by, why), None));
            }
            made.push(entry(&file, after, why, undoes));
        }
        if made.is_empty() {
            return Err("That changes nothing: it is like this already.".into());
        }
        unseen.extend(made.iter().cloned());
        self.note(&unseen)?;
        made.iter().try_for_each(|c| self.put(&c.file, c.after.as_deref()))?;
        Ok(made)
    }

    /// A new number for changes that are taken back together.
    pub fn next_joined(&self) -> String {
        format!("{JOINED}{}", self.journal().last().map_or(0, |c| c.id) + 1)
    }

    /// What the files of a change were before it, or with `keep` right after it. Those that were made together count as one.
    pub fn back(&self, id: u64, keep: bool) -> Result<BTreeMap<String, Option<String>>, String> {
        Ok(back(&self.journal(), id, keep)?.0)
    }

    /// Takes a change back, with all that were made together with it. Each file is then as it was before, or with `keep`, as
    /// it was right after. Changes that came later to the same files go too, and are the second part of the result.
    pub fn undo(&self, id: u64, keep: bool, why: &Why) -> Result<(Vec<Change>, Vec<Change>), String> {
        let _held = self.hold()?;
        let journal = self.journal();
        let (back, last) = back(&journal, id, keep)?;
        let later = journal.iter().filter(|c| c.id > last && c.undoes.is_none() && back.contains_key(&c.file));
        let mut later: Vec<_> = later.cloned().collect();
        // Several files come back together once more if this is taken back too.
        let batch = (back.len() > 1).then(|| format!("undo-{}", journal.last().map_or(0, |c| c.id)));
        let why = Why { batch, ..why.clone() };
        let made = self.change_held(back.into_iter().collect(), &why, Some(id))?;
        // What the user wrote by hand since got its line in the journal only now.
        let newest = journal.last().map_or(0, |c| c.id);
        later.extend(self.journal().into_iter().filter(|c| c.id > newest && c.by == By::User));
        Ok((made, later))
    }

    /// Puts texts back that were tried in place of others: each file with the old text and the tried one. The tried one gets a line in the
    /// journal if it has none, since whoever wrote it there did so for the trial. An old one that is in no journal is the user's, and stays so.
    pub fn put_back(&self, files: Vec<(String, Option<String>, Option<String>)>, why: &Why) -> Result<(), String> {
        self.end_trial(files, why, true)
    }

    /// The same once something else has put the texts back. Only the journal still has to hear of it.
    pub fn was_put_back(&self, files: Vec<(String, Option<String>, Option<String>)>, why: &Why) -> Result<(), String> {
        self.end_trial(files, why, false)
    }

    fn end_trial(&self, files: Vec<(String, Option<String>, Option<String>)>, why: &Why, write: bool) -> Result<(), String> {
        let _held = self.hold()?;
        let batch = Some(format!("tried-{}", self.journal().last().map_or(0, |c| c.id)));
        let why = Why { batch, ..why.clone() };
        for (file, old, tried) in files.into_iter().filter(|(_, old, tried)| old != tried) {
            let (journal, at) = (self.journal(), SystemTime::now());
            let id = journal.last().map_or(0, |c| c.id) + 1;
            let last = journal.iter().rev().find(|c| c.file == file);
            let ends_with_tried = last.map_or(tried.is_none(), |c| c.after == tried);
            let is_the_users = old.is_some() && !journal.iter().any(|c| c.file == file && c.after == old);
            let now = self.read(&file);
            if now == old {
                if let Some(c) = last.filter(|_| ends_with_tried && !is_the_users) {
                    self.note(&[self.entry(id, at, &file, old, &why, Some(c.id))])?;
                }
                continue;
            }
            if !write {
                continue;
            }
            let mut new = vec![];
            if is_the_users {
                new.push(self.entry(id, at, &file, old.clone(), &outside(By::User, &why), None));
            }
            if now == tried && (is_the_users || !ends_with_tried) {
                let trial = Why { reason: "Tried in a proof.".into(), batch: None, draft: None, ..why.clone() };
                new.push(self.entry(id + new.len() as u64, at, &file, tried, &trial, None));
            }
            self.note(&new)?;
            // What comes back came from the changes before.
            let last = self.journal().iter().rev().find(|c| c.file == file).map(|c| c.id);
            self.change_held(vec![(file, old)], &why, last)?;
        }
        Ok(())
    }

    /// Reads a value that the harness keeps beside the texts, such as how often a skill was used.
    pub fn kept<T: DeserializeOwned + Default>(&self, name: &str) -> T {
        self.read(&format!("learned/{name}.json")).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// Changes such a value while no other program does.
    pub fn keep<T: DeserializeOwned + Default + Serialize, R>(&self, name: &str, change: impl FnOnce(&mut T) -> R) -> Result<R, String> {
        let _held = self.hold()?;
        let (file, mut value) = (format!("learned/{name}.json"), self.kept(name));
        let is_whole = |t: String| serde_json::from_str::<T>(&t).is_ok();
        if self.path(&file).exists() && !self.read(&file).is_some_and(is_whole) {
            // It is put aside, so that nothing in it is lost.
            let aside = self.path(&format!("{file}.unreadable"));
            std::fs::rename(self.path(&file), &aside).map_err(|e| said("rename", &aside, e))?;
        }
        let result = change(&mut value);
        self.write(&file, &serde_json::to_string_pretty(&value).unwrap_or_default())?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn why(by: By, batch: Option<&str>) -> Why {
        Why { by, reason: "r".into(), evidence: String::new(), session: "s".into(), others: false, batch: batch.map(Into::into), draft: None, places: None, model: None }
    }

    #[test]
    fn undo_brings_files_back_to_the_byte() {
        let dir = tempfile::tempdir().unwrap();
        let l = Learned::new(dir.path(), 0);
        let set = |file: &str, text: &str| l.change(vec![(file.into(), Some(text.into()))], &why(By::Talk, None));
        let first = "First. ü\r\n\n  end";
        assert_eq!(set(SELF, first).unwrap()[0].id, 1);
        set(SELF, "Second.").unwrap();
        set(SELF, "Third.").unwrap();
        assert!(set(SELF, "Third.").is_err());
        let (_, later) = l.undo(2, false, &why(By::Talk, None)).unwrap();
        assert_eq!((l.read(SELF).as_deref(), later.len()), (Some(first), 1));
        // An undo can be undone, and the first version is always there.
        l.undo(4, false, &why(By::Talk, None)).unwrap();
        assert_eq!(l.read(SELF).as_deref(), Some("Third."));
        l.undo(1, true, &why(By::Talk, None)).unwrap();
        assert_eq!(l.read(SELF).as_deref(), Some(first));
        l.undo(1, false, &why(By::Talk, None)).unwrap();
        assert_eq!(l.read(SELF), None);
        assert!(l.undo(99, false, &why(By::Talk, None)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_the_user_keeps_elsewhere_stays_there() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, elsewhere) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (l, real) = (Learned::new(dir.path(), 0), elsewhere.path().join("card.md"));
        std::fs::write(&real, "one").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink(&real, l.path(SELF)).unwrap();
        let two = || vec![(SELF.to_string(), Some("two".to_string()))];
        // Only with a yes to that file.
        let refused = l.with_yes(&[elsewhere.path().join("other.md")]).change(two(), &why(By::Talk, None)).unwrap_err();
        assert!(refused.contains("did not agree") && l.journal().is_empty() && std::fs::read_to_string(&real).unwrap() == "one", "{refused}");
        assert_eq!(l.outside(&[SELF.into(), "learned/notes/a.md".into()]), [real.canonicalize().unwrap()]);
        l.with_yes(&l.outside(&[SELF.into()])).change(two(), &why(By::Talk, None)).unwrap();
        assert!(l.path(SELF).is_symlink() && std::fs::read_to_string(&real).unwrap() == "two");
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o644);
    }

    #[cfg(unix)]
    #[test]
    fn nothing_is_made_or_removed_behind_a_link_without_a_yes() {
        let (dir, elsewhere) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (l, there) = (Learned::new(dir.path(), 0), elsewhere.path().canonicalize().unwrap());
        std::fs::create_dir(dir.path().join("learned")).unwrap();
        std::fs::write(there.join("a.md"), "theirs").unwrap();
        // A folder that leads elsewhere, and a link to what is not there.
        std::os::unix::fs::symlink(&there, l.path("learned/notes")).unwrap();
        std::os::unix::fs::symlink(there.join("new.md"), l.path("learned/together.md")).unwrap();
        let set = |file: &str, text: Option<&str>| l.change(vec![(file.into(), text.map(String::from))], &why(By::Talk, None));
        assert!(set("learned/notes/a.md", None).is_err() && set("learned/notes/b.md", Some("b")).is_err());
        assert!(set("learned/together.md", Some("x")).is_err());
        assert!(l.is_the_users("learned/notes/a.md") && std::fs::read_dir(&there).unwrap().count() == 1);
        // The link itself is the agent's.
        std::fs::remove_file(l.path("learned/together.md")).unwrap();
        std::os::unix::fs::symlink(there.join("a.md"), l.path("learned/together.md")).unwrap();
        set("learned/together.md", None).unwrap();
        assert!(!l.path("learned/together.md").is_symlink() && there.join("a.md").exists());
    }

    #[test]
    fn what_was_made_together_is_taken_back_together() {
        let dir = tempfile::tempdir().unwrap();
        let l = Learned::new(dir.path(), 0);
        let set = |all: &[(&str, Option<&str>)], batch| {
            let all = all.iter().map(|(f, t)| (f.to_string(), t.map(String::from))).collect();
            l.change(all, &why(By::TidyUp, batch)).unwrap()
        };
        set(&[("learned/notes/a.md", Some("a")), ("learned/skills/x/SKILL.md", Some("x"))], None);
        set(&[("learned/notes/a.md", Some("a2"))], Some("t"));
        set(&[("learned/skills/x/SKILL.md", None), ("learned/notes/a.md", Some("a3"))], Some("t"));
        assert!(!l.path("learned/skills/x").exists());
        l.undo(4, false, &why(By::Talk, None)).unwrap();
        assert_eq!(l.read("learned/notes/a.md").as_deref(), Some("a"));
        assert_eq!(l.read("learned/skills/x/SKILL.md").as_deref(), Some("x"));
    }

    #[test]
    fn what_the_user_changes_is_noticed_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let l = Learned::new(dir.path(), 0);
        let set = |text: &str| l.change(vec![(SELF.into(), Some(text.into()))], &why(By::Talk, None)).unwrap();
        set("one");
        assert!(!l.is_the_users(SELF));
        std::fs::write(l.path(SELF), "by hand").unwrap();
        assert!(l.is_the_users(SELF));
        assert_eq!(set("two")[0].id, 3);
        assert!(l.is_the_users(SELF), "also after a change that they agreed to");
        l.undo(3, false, &why(By::Talk, None)).unwrap();
        assert_eq!(l.read(SELF).as_deref(), Some("by hand"));
        std::fs::write(l.path("new.md"), "x").unwrap();
        assert!(l.is_the_users("new.md"));
    }

    #[test]
    fn a_change_that_was_cut_off_loses_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let l = Learned::new(dir.path(), 0);
        let set = |text: &str| l.change(vec![(SELF.into(), Some(text.into()))], &why(By::Talk, None)).unwrap();
        set("one");
        set("two");
        // The journal has it, the file not, and then a line is cut in half.
        std::fs::write(l.path(SELF), "one").unwrap();
        let journal = l.path(JOURNAL);
        let mut text = std::fs::read(&journal).unwrap();
        text.extend(b"{\"id\":3,\"at\"");
        std::fs::write(&journal, text).unwrap();
        assert!(!l.is_the_users(SELF));
        set("three");
        let by: Vec<_> = l.journal().iter().map(|c| c.by).collect();
        assert_eq!(by, [By::Talk, By::Talk, By::Interrupted, By::Talk]);
        assert_eq!(l.read(SELF).as_deref(), Some("three"));
    }

    #[test]
    fn names_lead_nowhere_else() {
        assert!(is_name("short-answers2"));
        for bad in ["", "..", "a/b", "a\\b", "a:b", "A", "con", "com1", "-a", "ü", &"a".repeat(61)] {
            assert!(!is_name(bad), "{bad}");
        }
    }
}
