//! What of the task folder a container must not see or change, and what is put aside after a command.

use misan_harness::settings::{display, Settings};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Each of these is a mount of its own, and thousands of them would take very long.
const MOST_MOUNTS: usize = 300;

/// Where the folder is inside.
pub const INSIDE: &str = "/work";

/// The state of a task folder, as far as it matters for a container.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    /// Files and folders that are not to be seen: keys, what a rule of the user closes, and sockets, through which something inside
    /// could talk to a service of this computer. The value says whether it is a folder.
    pub hidden: BTreeMap<PathBuf, bool>,
    /// What can be read, but not changed.
    pub fixed: BTreeSet<PathBuf>,
    /// All that only the user may change or allow, and where it leads if it is a link.
    pub kept: BTreeMap<PathBuf, Option<PathBuf>>,
    /// What is closed by its name or a rule, and where it leads if it is a link.
    closed: BTreeMap<PathBuf, Option<PathBuf>>,
    /// What was put aside after a command.
    aside: BTreeSet<PathBuf>,
    /// Folders that could not be looked at, such as one without the right to list it. What is in there can still be opened by its name.
    shut: BTreeSet<PathBuf>,
    /// The folders that hold any of these. Each is a mount of its own, since a folder that is one can't be renamed inside. Else its files
    /// would go along to a name that no rule knows, and a command could put something else in their old place.
    pub held: BTreeSet<PathBuf>,
    /// Which file each of the mounts is.
    which: BTreeMap<PathBuf, Which>,
}

/// Tells a file from another one that has its name later. The number alone is soon used again.
type Which = ((u64, u64), Option<SystemTime>);

fn which(m: &std::fs::Metadata) -> Which {
    #[cfg(unix)]
    let number = (std::os::unix::fs::MetadataExt::dev(m), std::os::unix::fs::MetadataExt::ino(m));
    #[cfg(not(unix))]
    let number = (0, 0);
    (number, m.created().ok())
}

/// Whether this is something else than a file, folder or link, such as the socket of a service.
fn is_special(m: &std::fs::Metadata) -> bool {
    !(m.is_file() || m.is_dir() || m.is_symlink())
}

/// A number for the file itself, and how many names it has, if that is more than one.
#[cfg(unix)]
fn names(m: &std::fs::Metadata) -> Option<((u64, u64), u64)> {
    use std::os::unix::fs::MetadataExt;
    (m.is_file() && m.nlink() > 1).then(|| ((m.dev(), m.ino()), m.nlink()))
}

/// Not known without a call of Windows. Containers see such files under Windows as they are.
#[cfg(not(unix))]
fn names(_: &std::fs::Metadata) -> Option<((u64, u64), u64)> {
    None
}

impl Look {
    /// Goes through the folder, without following links. This asks the disk, so it blocks.
    pub fn at(folder: &Path, settings: &Settings) -> Look {
        let mut look = Look::default();
        let mut several: BTreeMap<(u64, u64), (u64, Vec<PathBuf>)> = BTreeMap::new();
        // With each folder, whether all that is in it can't be changed anyway.
        let mut left = vec![(folder.to_path_buf(), false)];
        while let Some((dir, is_fixed)) = left.pop() {
            let mut all = vec![];
            // It can also be gone by now.
            let mut is_shut = |e: io::Error| (e.kind() != io::ErrorKind::NotFound).then(|| look.shut.insert(dir.clone()));
            match std::fs::read_dir(&dir) {
                Ok(list) => all.extend(list.filter_map(|e| e.map_err(&mut is_shut).ok())),
                Err(e) => _ = is_shut(e),
            }
            for e in all {
                let path = e.path();
                let m = match std::fs::symlink_metadata(&path) {
                    Ok(m) => m,
                    Err(e) => {
                        if e.kind() != io::ErrorKind::NotFound {
                            look.shut.insert(dir.clone());
                        }
                        continue;
                    }
                };
                // What was put aside may be by the user after all, and hold keys in a folder whose name told that.
                let closed = settings.stays_closed(&path) || is_aside(&path);
                let to = if m.is_symlink() { std::fs::read_link(&path).ok() } else { None };
                if is_aside(&path) {
                    look.aside.insert(path.clone());
                } else if closed {
                    look.closed.insert(path.clone(), to.clone());
                }
                // A link to such a file counts as the file does, which the settings only know by its own name.
                let stays = settings.stays_as_it_is(&path) || (m.is_symlink() && path.canonicalize().is_ok_and(|p| settings.stays_as_it_is(&p)));
                if stays && !closed && !is_fixed {
                    look.kept.insert(path.clone(), to);
                }
                if m.is_symlink() {
                    // It leads nowhere inside unless it stays in the folder. Then what it leads to counts as the link does.
                    if let Some(to) = path.canonicalize().ok().filter(|p| p.starts_with(folder) && p != folder) {
                        if closed {
                            look.hidden.insert(to.clone(), to.is_dir());
                        } else if stays {
                            look.fixed.insert(to);
                        }
                    }
                } else if closed || is_special(&m) {
                    look.hidden.insert(path, m.is_dir());
                } else {
                    if stays && !is_fixed {
                        look.fixed.insert(path.clone());
                    }
                    if m.is_dir() {
                        left.push((path, is_fixed || stays));
                    } else if let Some((id, count)) = names(&m) {
                        several.entry(id).or_insert_with(|| (count, vec![])).1.push(path);
                    }
                }
            }
        }
        look.hidden.extend(look.shut.iter().map(|p| (p.clone(), true)));
        look.by_other_names(several, folder);
        // What is in a folder that is not to be seen needs nothing more.
        let folders: Vec<_> = look.hidden.iter().filter(|(_, d)| **d).map(|(p, _)| p.clone()).collect();
        let is_in = |p: &Path| folders.iter().any(|f| p != f && p.starts_with(f));
        look.hidden.retain(|p, _| !is_in(p));
        let hidden = std::mem::take(&mut look.hidden);
        look.fixed.retain(|p| !is_in(p) && !hidden.contains_key(p));
        look.hidden = hidden;
        look.hold(folder);
        look
    }

    fn hold(&mut self, folder: &Path) {
        let all = self.hidden.keys().chain(&self.fixed).chain(self.kept.keys()).chain(self.closed.keys());
        let above = all.flat_map(|p| p.ancestors().skip(1).take_while(|a| *a != folder && a.starts_with(folder)));
        // In a folder that can only be read, nothing is renamed, and a mount of its own could be written to.
        let is_free = |p: &&Path| !p.ancestors().any(|a| self.fixed.contains(a) || self.hidden.contains_key(a));
        self.held = above.filter(is_free).map(|p| p.to_path_buf()).collect();
        let mounts = self.hidden.keys().chain(&self.fixed).chain(&self.held);
        self.which = mounts.filter_map(|p| Some((p.clone(), which(&std::fs::symlink_metadata(p).ok()?)))).collect();
    }

    /// Says why this can't be mounted, if it is too much.
    pub fn fits(&self, folder: &Path) -> Result<(), String> {
        if self.shut.contains(folder) {
            return Err(format!("The task folder {} can't be listed, so nobody knows what in it has to be closed", display(folder)));
        }
        let mounts = self.hidden.len() + self.fixed.len();
        if mounts <= MOST_MOUNTS && self.held.len() <= 4 * MOST_MOUNTS {
            return Ok(());
        }
        let one = self.fixed.iter().chain(self.hidden.keys()).next().map(|p| display(p)).unwrap_or_default();
        Err(format!(
            "The task folder holds {mounts} files that a container must not see or change, in {} folders, and {MOST_MOUNTS} is the most, in {}. \
             Such a file has a second name elsewhere, holds keys, or says what programs do. One is {one}. Use a smaller folder, or a copy of \
             this one",
            self.held.len(),
            4 * MOST_MOUNTS
        ))
    }

    /// A file with several names is one file, so what holds for one name holds for all. One with a name elsewhere can't be changed,
    /// since that would change another folder.
    fn by_other_names(&mut self, several: BTreeMap<(u64, u64), (u64, Vec<PathBuf>)>, folder: &Path) {
        // Only looked at if there is such a file, since each of the hidden ones has to be looked at again.
        let closed: BTreeSet<_> = match several.is_empty() {
            true => BTreeSet::new(),
            false => self.files_below(folder).into_iter().collect(),
        };
        for (id, (count, paths)) in several {
            if closed.contains(&id) {
                self.hidden.extend(paths.into_iter().map(|p| (p, false)));
                continue;
            }
            let is_fixed = |p: &PathBuf| p.ancestors().any(|a| self.fixed.contains(a));
            if (paths.len() as u64) < count || paths.iter().any(is_fixed) {
                let more: Vec<_> = paths.into_iter().filter(|p| !is_fixed(p)).collect();
                self.fixed.extend(more);
            }
        }
    }

    /// The numbers of all hidden files with several names.
    fn files_below(&self, folder: &Path) -> Vec<(u64, u64)> {
        let (mut found, mut left) = (vec![], self.hidden.keys().filter(|p| p.starts_with(folder)).cloned().collect::<Vec<_>>());
        while let Some(path) = left.pop() {
            let Ok(m) = std::fs::symlink_metadata(&path) else { continue };
            if m.is_dir() {
                left.extend(std::fs::read_dir(&path).into_iter().flatten().flatten().map(|e| e.path()));
            }
            found.extend(names(&m).map(|(id, _)| id));
        }
        found
    }

    /// Whether a container that was started with this keeps all of `other` closed too, and nothing else. A mount goes with its file, so
    /// one that was saved anew under the same name is open, as many editors do it.
    pub fn covers(&self, other: &Look) -> bool {
        let same = other.which.iter().all(|(p, which)| self.which.get(p) == Some(which));
        same && self.hidden == other.hidden && other.fixed.is_subset(&self.fixed) && other.held.is_subset(&self.held)
    }
}

/// What has to be looked at after a command, saved before it starts. If the program is cut off, the next one does it.
#[derive(Debug, Deserialize, Serialize)]
pub struct Begun {
    folder: String,
    /// What was there before of what only the user may allow: the names as Rust writes them for a debugger, since not each name is
    /// text, and where links lead.
    kept: BTreeSet<(String, Option<String>)>,
    /// The same for what was closed, and for folders that could not be looked at.
    closed: BTreeSet<String>,
    shut: BTreeSet<String>,
    aside: BTreeSet<String>,
    /// The links among them. Nothing holds a link as it is in a container, so they are made again afterwards.
    links: Vec<(String, String)>,
    /// The container that it runs in.
    pub container: String,
    /// When the command is over at the latest.
    until: SystemTime,
}

/// Programs obey these in a project though they can hold keys: with `script-shell`, `npm run` starts whatever the file names.
const OBEYED: &[&str] = &[".npmrc"];

fn is_obeyed(p: &Path) -> bool {
    p.file_name().and_then(|n| n.to_str()).is_some_and(|n| OBEYED.iter().any(|o| o.eq_ignore_ascii_case(n)))
}

/// Names for a text. A command can make thousands of files.
fn some(all: &[String]) -> String {
    const MOST: usize = 40;
    let more = if all.len() > MOST { format!(", and {} more", all.len() - MOST) } else { String::new() };
    all[..all.len().min(MOST)].join(", ") + &more
}

/// Lets this user look into a folder of theirs.
#[cfg(unix)]
fn open_up(folder: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::symlink_metadata(folder)?.permissions().mode();
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode | 0o700))
}

#[cfg(not(unix))]
fn open_up(_: &Path) -> io::Result<()> {
    Err(io::Error::other("its rights are not changed on this system"))
}

/// Changes something in the folder of `path`, also if a command took the right to do so away. It is away again afterwards.
fn change_in(path: &Path, act: impl Fn() -> io::Result<()>) -> io::Result<()> {
    match (act(), path.parent()) {
        (Err(e), Some(dir)) if e.kind() == io::ErrorKind::PermissionDenied => {
            let before = std::fs::symlink_metadata(dir)?.permissions();
            open_up(dir)?;
            act().and(std::fs::set_permissions(dir, before))
        }
        (done, _) => done,
    }
}

fn entry(p: &Path, to: Option<&Path>) -> (String, Option<String>) {
    (format!("{p:?}"), to.map(|t| format!("{t:?}")))
}

impl Begun {
    pub fn new(folder: &Path, look: &Look, container: &str, until: SystemTime) -> Begun {
        let links = look.kept.iter().chain(&look.closed).filter_map(|(p, to)| Some((p.to_str()?.into(), to.as_ref()?.to_str()?.into())));
        let kept = look.kept.iter().map(|(p, to)| entry(p, to.as_deref())).collect();
        let closed = look.closed.keys().map(|p| format!("{p:?}")).collect();
        let names = |of: &BTreeSet<PathBuf>| of.iter().map(|p| format!("{p:?}")).collect();
        let (shut, aside) = (names(&look.shut), names(&look.aside));
        Begun { folder: folder.to_string_lossy().into_owned(), kept, closed, shut, aside, links: links.collect(), container: container.into(), until }
    }

    pub fn folder(&self) -> &str {
        &self.folder
    }

    /// After a cut. The rules of that session are gone, but not what only the user may ever allow.
    /// `ended` is when its container ended, if that is known.
    pub fn finish(&self, ended: Option<SystemTime>) -> String {
        let folder = Path::new(&self.folder);
        let Ok(settings) = Settings::new(folder) else { return format!("A command was cut off in {}, which is gone.", display(folder)) };
        // What was made later than the command could run is not from it, but from the user. A second more, since a service in a machine of
        // its own has another clock.
        let text = self.put_aside(&settings, Some(ended.map_or(self.until, |e| e + Duration::from_secs(1))));
        let own = "If you made some of this yourself since then, such as a repository, give it its old name back.";
        let own = if ended.is_none() && text.contains("got another name") { format!("\n\n[{own}]") } else { String::new() };
        format!("A command in a container was cut off when the program ended, in {}. Check what it did.{text}{own}", display(folder))
    }

    /// Puts aside what a command made and only the user may allow, such as hooks of Git, which would run outside. It stays in its
    /// folder under another name, so nothing is lost. Gives what is to be said about that.
    pub fn put_aside(&self, settings: &Settings, until: Option<SystemTime>) -> String {
        let (mut moved, mut left): (Vec<(PathBuf, PathBuf)>, Vec<String>) = (vec![], vec![]);
        let (mut again, mut opened, mut tried) = (vec![], vec![], BTreeSet::new());
        let is_later = |p: &Path| until.zip(std::fs::symlink_metadata(p).and_then(|m| m.created()).ok()).is_some_and(|(until, made)| made > until);
        // A folder that can't be listed could hold anything, also in others below it.
        let look = loop {
            let look = Look::at(Path::new(&self.folder), settings);
            let shut = look.shut.iter().filter(|p| !self.shut.contains(&format!("{p:?}")) && !is_later(p));
            let new: Vec<_> = shut.filter(|p| tried.insert((*p).clone())).cloned().collect();
            if new.is_empty() {
                break look;
            }
            opened.extend(new.into_iter().filter_map(|p| open_up(&p).is_ok().then_some(p)));
        };
        opened.retain(|p| !look.shut.contains(p));
        left.extend(tried.iter().filter(|p| look.shut.contains(*p)).map(|p| format!("{}, a folder that can't be looked into", display(p))));
        for (link, to) in &self.links {
            let at = Path::new(link);
            if std::fs::read_link(at).is_ok_and(|now| now == Path::new(to)) {
                continue;
            }
            // The command can have put a link in the place of the folder that it was in, and that would lead out of here.
            if !at.parent().is_some_and(|p| p.canonicalize().is_ok_and(|real| real == p)) {
                left.push(format!("{link}, a link to {to} whose folder is gone"));
                continue;
            }
            if std::fs::symlink_metadata(at).is_ok() {
                match aside(at) {
                    Ok(new) => moved.push((at.into(), new)),
                    Err(e) => {
                        left.push(format!("{link} ({e})"));
                        continue;
                    }
                }
            }
            match change_in(at, || link_to(to, at)) {
                Ok(()) => again.push(display(at)),
                Err(e) => left.push(format!("{link}, a link to {to} that was there before ({e})")),
            }
        }
        // The names are enough: a command can't rename or replace what was there before, since each of these files is a mount, and so is
        // each folder above it. Links are not, and were put back above.
        let kept = look.kept.iter().filter(|(p, to)| !self.kept.contains(&entry(p, to.as_deref()))).map(|(p, _)| p.clone());
        let closed = look.closed.keys().filter(|p| !self.closed.contains(&format!("{p:?}"))).cloned();
        let (obeyed, closed): (Vec<_>, Vec<_>) = closed.partition(|p| is_obeyed(p));
        for path in kept.chain(obeyed) {
            if moved.iter().any(|(p, _)| path.starts_with(p)) || is_later(&path) {
                continue;
            }
            match aside(&path) {
                Ok(new) => {
                    // A rule of the user can hold for all in its folder.
                    if settings.stays_as_it_is(&new) {
                        left.push(format!("{} (a rule closes its folder)", display(&new)));
                    }
                    moved.push((path, new));
                }
                Err(e) => left.push(format!("{} ({e})", display(&path))),
            }
        }
        // The user could have put these there just now, so they stay.
        let closed = closed.iter().filter(|p| !moved.iter().any(|(m, _)| p.starts_with(m)) && !is_later(p));
        let closed: Vec<_> = closed.map(|p| display(p)).collect();
        let mut text = String::new();
        if !closed.is_empty() {
            text += &format!(
                "\n\n[New files that by their names or a rule of the user are closed to you: {}. Tell the user if they are yours.]",
                some(&closed)
            );
        }
        if !opened.is_empty() {
            let all: Vec<_> = opened.iter().map(|p| display(p)).collect();
            text += &format!("\n\n[These folders could not be listed, so their owner got that right back: {}.]", some(&all));
        }
        // Either this was cut off right after it gave them the name, or the command did.
        let aside: Vec<_> = look.aside.iter().filter(|p| !self.aside.contains(&format!("{p:?}"))).map(|p| display(p)).collect();
        if !aside.is_empty() {
            text += &format!("\n\n[These were put aside, since only the user may allow such files: {}.]", some(&aside));
        }
        if !moved.is_empty() {
            let all: Vec<_> = moved.iter().map(|(p, to)| format!("{} (now {})", display(p), display(to))).collect();
            text += &format!("\n\n[Only the user may allow such files, so they got another name, and are closed to you: {}.]", some(&all));
        }
        if !again.is_empty() {
            text += &format!("\n\n[Only the user may change these links, so they were put back: {}.]", some(&again));
        }
        if !left.is_empty() {
            text += &format!("\n\n[Only the user may decide on these, and they could not be put right: {}. Tell the user.]", some(&left));
        }
        text
    }
}

/// Made by the user before, so a link here is no way out of the folder that a container found.
#[cfg(unix)]
fn link_to(to: &str, at: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(to, at)
}

#[cfg(not(unix))]
fn link_to(_: &str, _: &Path) -> io::Result<()> {
    Err(io::Error::other("links are not made again on this system"))
}

const ASIDE: (&str, &str) = ("from-container-", ".aside");

/// Whether this, or a folder that it is in, was put aside.
pub fn is_aside(path: &Path) -> bool {
    path.iter().filter_map(|n| n.to_str()).any(|n| n.starts_with(ASIDE.0) && n.ends_with(ASIDE.1))
}

/// Gives a file or folder a name that no program looks for.
fn aside(path: &Path) -> io::Result<PathBuf> {
    let (dir, name) = path.parent().zip(path.file_name()).ok_or(io::ErrorKind::InvalidInput)?;
    let mut i = 1;
    loop {
        let mut new = std::ffi::OsString::from(format!("{}{i}-", ASIDE.0));
        new.push(name);
        new.push(ASIDE.1);
        let new = dir.join(new);
        if std::fs::symlink_metadata(&new).is_err() {
            return change_in(path, || std::fs::rename(path, &new)).map(|()| new);
        }
        i += 1;
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn begun(folder: &Path, settings: &Settings) -> Begun {
        Begun::new(folder, &Look::at(folder, settings), "c", SystemTime::now() + Duration::from_secs(60))
    }

    #[test]
    fn a_link_is_not_put_back_into_another_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (top, task) = (dir.path().canonicalize().unwrap(), dir.path().canonicalize().unwrap().join("task"));
        std::fs::create_dir_all(task.join("sub")).unwrap();
        std::fs::create_dir(top.join("home")).unwrap();
        std::fs::write(top.join("home/.mcp.json"), "mine").unwrap();
        symlink("x", task.join("sub/.mcp.json")).unwrap();
        let settings = Settings::new(&task).unwrap();
        let begun = begun(&task, &settings);
        // As a command can do it.
        std::fs::rename(task.join("sub"), task.join("other")).unwrap();
        symlink(top.join("home"), task.join("sub")).unwrap();
        let text = begun.put_aside(&settings, None);
        assert!(text.contains("whose folder is gone"), "{text}");
        assert_eq!(std::fs::read_to_string(top.join("home/.mcp.json")).unwrap(), "mine");
        assert_eq!(std::fs::read_dir(top.join("home")).unwrap().count(), 1);
    }

    #[test]
    fn what_was_there_before_or_came_long_after_stays() {
        let dir = tempfile::tempdir().unwrap();
        let task = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(task.join(".git/hooks")).unwrap();
        let settings = Settings::new(&task).unwrap();
        let text = serde_json::to_vec(&Begun { until: SystemTime::now() - Duration::from_secs(9), ..begun(&task, &settings) }).unwrap();
        std::fs::create_dir(task.join(".vscode")).unwrap();
        let begun: Begun = serde_json::from_slice(&text).unwrap();
        assert!(!begun.finish(None).contains("another name"));
        assert!(task.join(".git/hooks").exists() && task.join(".vscode").exists());
        assert!(begun.put_aside(&settings, None).contains(".vscode") && !task.join(".vscode").exists());
        // The end of the container counts, if it is known. Else the text says whose it can be.
        let begun = self::begun(&task, &settings);
        std::fs::create_dir(task.join(".vscode")).unwrap();
        let text = begun.finish(Some(SystemTime::now() - Duration::from_secs(9)));
        assert!(task.join(".vscode").exists() && !text.contains("another name"), "{text}");
        let text = begun.finish(None);
        assert!(!task.join(".vscode").exists() && text.contains("If you made some of this yourself"), "{text}");
    }

    #[test]
    fn what_was_put_aside_right_before_a_cut_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let task = dir.path().canonicalize().unwrap();
        let settings = Settings::new(&task).unwrap();
        std::fs::write(task.join("from-container-1-old.aside"), "").unwrap();
        let begun = begun(&task, &settings);
        std::fs::create_dir(task.join(".git")).unwrap();
        let _cut_off_before_it_was_saved = begun.put_aside(&settings, None);
        let text = begun.finish(None);
        assert!(text.contains("from-container-1-.git.aside") && !text.contains("old"), "{text}");
    }

    #[test]
    fn a_file_with_a_name_elsewhere_can_only_be_read_and_too_many_are_told() {
        let dir = tempfile::tempdir().unwrap();
        let (out, task) = (dir.path().canonicalize().unwrap(), dir.path().canonicalize().unwrap().join("task"));
        std::fs::create_dir(&task).unwrap();
        for (from, to) in [("a", "a"), ("in1", "in1")] {
            std::fs::write(if from == "a" { out.join(from) } else { task.join(from) }, "x").unwrap();
            let _ = std::fs::hard_link(out.join(from), task.join(to));
        }
        std::fs::hard_link(task.join("in1"), task.join("in2")).unwrap();
        let settings = Settings::new(&task).unwrap();
        let look = Look::at(&task, &settings);
        assert_eq!(look.fixed, [task.join("a")].into());
        for i in 0..MOST_MOUNTS {
            std::fs::hard_link(out.join("a"), task.join(format!("a{i}"))).unwrap();
        }
        assert!(Look::at(&task, &settings).fits(&task).unwrap_err().contains("301 files"));
    }
}
