//! Finds the folders that a text names, such as a command, by what is really on the disk.
//!
//! A text doesn't say where a name ends: it can go on after a space, a bracket or a comma, and `/a/shop (old)` is not `/a/shop`. So each
//! reading counts for which something is there. That can be too much, which costs a question at most. Too little would let out what is in a
//! folder that nobody noted. What isn't on the disk isn't found here, nor what a program reads without its name standing there.

use crate::settings::is_elsewhere;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// How often a name is compared for one text, which takes less than a second. What is longer is taken to name everything.
const LOOKS: usize = 50_000_000;
/// The most entries of a folder that are looked at, and how deep a name goes.
const ENTRIES: usize = 100_000;
const DEEP: usize = 64;

/// The real folders that this text names, or the root if it can't be told. For a file, that is the folder that it lies in. Names count from
/// the project, and links by where they lead. Those in the project itself are among them.
pub fn folders(text: &str, project: &Path) -> BTreeSet<PathBuf> {
    let mut disk = look(text, project);
    disk.found.append(&mut disk.above);
    disk.found
}

/// The same without the folders further up that only `..` leads to, for whoever knows better from where a command goes up. A question about
/// one of those would be about far more than what the text names.
pub fn by_name(text: &str, project: &Path) -> BTreeSet<PathBuf> {
    look(text, project).found
}

fn look(text: &str, project: &Path) -> Disk {
    let mut disk = Disk { lists: HashMap::new(), left: LOOKS, found: BTreeSet::new(), above: BTreeSet::new() };
    // A backslash can stand before a space, or between two folders.
    let others = text.contains('\\').then(|| [text.replace('\\', ""), text.replace('\\', "/")]);
    for text in [text].into_iter().chain(others.iter().flatten().map(String::as_str)) {
        let (mut before, mut word) = (' ', 0);
        for (i, c) in text.char_indices() {
            let in_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '~');
            // An option can have a path right behind it, such as `-I/a`.
            let is_behind_option = c == '/' && i - word == 2 && text[word..].starts_with('-');
            let begins = !c.is_whitespace() && (!in_name(before) || is_behind_option);
            before = c;
            if c.is_whitespace() || matches!(c, '"' | '\'') {
                word = i + c.len_utf8();
            }
            if begins {
                disk.starts(&text[i..], project);
            }
        }
    }
    if disk.left == 0 {
        disk.found.insert(root(project));
    }
    disk
}

fn root(project: &Path) -> PathBuf {
    project.ancestors().last().unwrap_or(project).into()
}

fn is_same(a: &str, b: &str) -> bool {
    // These don't tell large and small letters apart.
    if cfg!(any(windows, target_os = "macos")) { a.to_lowercase() == b.to_lowercase() } else { a == b }
}

struct Disk {
    /// What is in a folder. Nothing if that can't be seen.
    lists: HashMap<PathBuf, Option<Vec<String>>>,
    left: usize,
    found: BTreeSet<PathBuf>,
    /// Where `..` ends, if what stands behind it isn't there.
    above: BTreeSet<PathBuf>,
}

impl Disk {
    /// A name can begin here.
    fn starts(&mut self, text: &str, project: &Path) {
        // It is in many commands, and nothing comes from there.
        if text.strip_prefix("/dev/null").is_some_and(|r| !r.starts_with(|c: char| c.is_alphanumeric() || c == '/')) {
            return;
        }
        let is_drive = cfg!(windows) && text.as_bytes()[0].is_ascii_alphabetic() && text.get(1..3) == Some(":/");
        let home = std::env::home_dir().filter(|_| text.starts_with("~/"));
        let (from, rest) = match home {
            Some(home) => (home, &text[2..]),
            None if text.starts_with('/') => (root(project), &text[1..]),
            None if is_drive => (PathBuf::from(&text[..3]), &text[3..]),
            None => (project.to_path_buf(), text),
        };
        self.follow(&from, rest, 0);
    }

    /// Goes down by all names that are there and with which the text begins. False if there is none.
    fn follow(&mut self, folder: &Path, text: &str, deep: usize) -> bool {
        let text = text.trim_start_matches('/');
        if deep > DEEP {
            self.left = 0;
        }
        if self.left == 0 {
            return false;
        }
        for (step, to) in [("./", folder), ("../", folder.parent().unwrap_or(folder))] {
            if let Some(rest) = text.strip_prefix(step) {
                let is_there = self.follow(to, rest, deep + 1);
                // Else the folder that it leads to is meant.
                return is_there || step == "../" && self.ends_above(to);
            }
        }
        if text.strip_prefix("..").is_some_and(|r| !r.starts_with(|c: char| c.is_alphanumeric() || c == '.')) {
            return self.ends_above(folder.parent().unwrap_or(folder));
        }
        let list = self.lists.entry(folder.into()).or_insert_with(|| list(folder));
        let Some(names) = list else {
            // It is there but can't be looked into, so whatever is named in it counts by the folder.
            return !text.is_empty() && self.found(folder);
        };
        self.left = self.left.saturating_sub(names.len().max(1));
        let fits = |name: &&String| {
            let there = text.get(..name.len()).is_some_and(|t| is_same(t, name));
            there && !text[name.len()..].starts_with(char::is_alphanumeric)
        };
        let all: Vec<String> = names.iter().filter(fits).cloned().collect();
        for name in &all {
            let path = folder.join(name);
            // A link to another computer counts by itself. To open it can send the user's sign-in there, before they were asked.
            if is_elsewhere(&path) {
                self.found.insert(path);
                continue;
            }
            // Only the last one that is there is meant, and not all that lead to it.
            let goes_on = text[name.len()..].starts_with('/') && path.is_dir() && self.follow(&path, &text[name.len()..], deep + 1);
            if !goes_on {
                self.found(&path);
            }
        }
        !all.is_empty()
    }

    fn found(&mut self, path: &Path) -> bool {
        let folder = folder_of(path);
        let is_there = folder.is_some();
        self.found.extend(folder);
        is_there
    }

    fn ends_above(&mut self, path: &Path) -> bool {
        let folder = folder_of(path);
        let is_there = folder.is_some();
        self.above.extend(folder);
        is_there
    }
}

fn folder_of(path: &Path) -> Option<PathBuf> {
    let real = path.canonicalize().ok()?;
    Some(if real.is_dir() { real } else { real.parent().unwrap_or(&real).into() })
}

fn list(folder: &Path) -> Option<Vec<String>> {
    let all = std::fs::read_dir(folder).ok()?;
    let names: Vec<String> = all.take(ENTRIES + 1).flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
    (names.len() <= ENTRIES).then_some(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(all: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().canonicalize().unwrap();
        for file in all {
            std::fs::create_dir_all(real.join(file).parent().unwrap()).unwrap();
            std::fs::write(real.join(file), "").unwrap();
        }
        (dir, real)
    }

    #[test]
    fn a_name_goes_on_as_far_as_something_is_there() {
        let (_dir, at) = place(&["shop/a", "shop (old)/a", "shop, 2/deep down/a", "shop's/a", "p/src/b"]);
        let p = at.join("p");
        let of = |text: &str| folders(text, &p).into_iter().filter(|f| !f.starts_with(&p)).collect::<Vec<_>>();
        for (name, more) in [("shop (old)", ""), ("shop, 2/deep down", ""), ("shop's", ""), ("shop", "")] {
            let path = format!("{}/{name}/a{more}", at.display());
            let escaped = path.replace(' ', "\\ ").replace('(', "\\(").replace(')', "\\)").replace('\'', "\\'");
            for text in [format!("cat \"{path}\""), format!("cat {escaped}"), format!("x -I{path} y"), format!("--at={path};ls"), format!("cat '../{name}/a'")] {
                assert!(of(&text).contains(&at.join(name)), "{text}: {:?}", of(&text));
            }
        }
        // One that isn't there counts by the folder that it would be in.
        assert_eq!(of(&format!("cat {}/gone/x", at.display())), vec![at.clone()]);
        assert_eq!(of("ls .."), vec![at.clone()]);
        assert!(by_name("cat ../gone/a", &p).is_empty() && by_name("cat '../shop (old)/a'", &p).contains(&at.join("shop (old)")));
        for text in ["cat src/b", "ls ./src > /dev/null", "s/a/b/", "a/b and/or c", "", "/", "//", "./", "cat shop/a"] {
            assert!(of(text).is_empty(), "{text}: {:?}", of(text));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_counts_by_where_it_leads() {
        let (_dir, at) = place(&["private/a", "p/src/b"]);
        let p = at.join("p");
        std::os::unix::fs::symlink(at.join("private"), p.join("link")).unwrap();
        for text in ["cat link/a", "cat ./link/a", "cat src/../link/a", "cd link"] {
            assert!(folders(text, &p).contains(&at.join("private")), "{text}");
        }
    }

    #[test]
    fn a_long_text_takes_no_long_time() {
        let (_dir, at) = place(&["p/src/b", "p/a"]);
        let start = std::time::Instant::now();
        let all = folders(&"some words, src/b and (more) a ".repeat(10_000), &at.join("p"));
        assert!(all.iter().all(|f| f.starts_with(at.join("p"))) && start.elapsed().as_secs() < 5, "{:?} {all:?}", start.elapsed());
        folders(&"../".repeat(100_000), &at.join("p"));
        folders(&"/".repeat(100_000), &at.join("p"));
        assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
    }
}
