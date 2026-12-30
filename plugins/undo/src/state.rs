//! The state of a file: what is noted about it, and how it is kept and put back.

use serde::{Deserialize, Serialize};
use std::fs::Metadata;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Up to this size, a file is copied. Of a larger one a second name is kept, which costs no room. That only helps if the
/// file is deleted, moved or replaced as a whole, and not if something is written into it.
pub const SMALL: u64 = 1_000_000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum State {
    None,
    Dir,
    /// The hash is only there for small files that can be read.
    File { size: u64, modified: u128, hash: Option<u64> },
    /// A link, or something else that can't be kept.
    Other,
}

fn time(m: &Metadata) -> u128 {
    m.modified().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos())
}

impl State {
    pub fn of(path: &Path) -> io::Result<State> {
        let m = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            // Outside Windows, a path below something that is a file now gives the second one.
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => return Ok(State::None),
            Err(e) => return Err(e),
        };
        if !m.is_dir() && !m.is_file() {
            return Ok(State::Other);
        }
        if !is_spelled(path) {
            return Ok(State::None);
        }
        if m.is_dir() {
            return Ok(State::Dir);
        }
        let hash = if m.len() <= SMALL {
            // Another program can have it open for itself alone.
            std::fs::read(path).ok().map(|content| {
                let mut h = DefaultHasher::new();
                content.hash(&mut h);
                h.finish()
            })
        } else {
            None
        };
        Ok(State::File { size: m.len(), modified: time(&m), hash })
    }

    /// Whether the content is the same. For small files the time does not count.
    pub fn same(&self, other: &State) -> bool {
        match (self, other) {
            (State::File { size: a, hash: Some(x), .. }, State::File { size: b, hash: Some(y), .. }) => a == b && x == y,
            (State::File { size: a, modified: x, .. }, State::File { size: b, modified: y, .. }) => a == b && x == y,
            (a, b) => a == b,
        }
    }
}

/// Whether what is there has this name, letter for letter. Windows also finds `a.JPG` under `a.jpg`, so without this a file
/// that got the other name would be taken for both, and removed as the new one.
fn is_spelled(path: &Path) -> bool {
    other_spelling(path).is_none()
}

/// The name of what is there, if it differs in nothing but upper and lower case. What is put in this place would replace that.
pub fn other_spelling(path: &Path) -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    const WHOLE: &str = r"\\?\";
    let text = |p: &Path| p.to_string_lossy().trim_start_matches(WHOLE).replace('/', "\\");
    let real = path.canonicalize().ok()?;
    let (there, given) = (text(&real), text(path));
    // One that differs in more came by a link, which is looked at elsewhere.
    let differs = there != given && there.to_lowercase() == given.to_lowercase();
    differs.then(|| if path.to_string_lossy().starts_with(WHOLE) { real } else { there.into() })
}

/// Keeps a file under another name. Says whether it is a copy, and not only a second name. A file larger than `most` is not copied,
/// which gives `None`.
pub fn keep(from: &Path, to: &Path, size: u64, only_copies: bool, most: u64) -> io::Result<Option<bool>> {
    if size > SMALL && !only_copies && std::fs::hard_link(from, to).is_ok() {
        return Ok(Some(false));
    }
    if size > most {
        return Ok(None);
    }
    std::fs::copy(from, to)?;
    Ok(Some(true))
}

/// Puts what was kept in a place, whatever file is there. It is there as a whole or not at all.
pub fn put(kept: &Path, copied: bool, state: &State, to: &Path) -> io::Result<()> {
    // Short, since the file's own name can be as long as a name may be.
    let new = to.with_file_name(format!(".undo-{}", std::process::id()));
    let _ = std::fs::remove_file(&new);
    let work = || {
        if copied {
            std::fs::copy(kept, &new)?;
            if let State::File { modified, .. } = state {
                let at = SystemTime::UNIX_EPOCH + Duration::new((modified / 1_000_000_000) as u64, (modified % 1_000_000_000) as u32);
                // Not for a file that can't be written to, whose time came along with the copy.
                let _ = std::fs::File::options().write(true).open(&new).and_then(|f| f.set_modified(at));
            }
        } else if std::fs::hard_link(kept, &new).is_err() {
            std::fs::copy(kept, &new)?;
        }
        remove(to)?;
        std::fs::rename(&new, to)
    };
    work().inspect_err(|_| {
        let _ = std::fs::remove_file(&new);
    })
}

/// Removes a file, also one that is marked as not to be changed.
pub fn remove(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        #[cfg(windows)]
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let mut p = std::fs::metadata(path)?.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            p.set_readonly(false);
            std::fs::set_permissions(path, p)?;
            std::fs::remove_file(path)
        }
        done => done,
    }
}

/// Moves something away, also to another drive. What a link leads to stays.
pub fn take(from: &Path, to: &Path) -> io::Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    let kind = std::fs::symlink_metadata(from)?.file_type();
    if kind.is_dir() {
        std::fs::create_dir(to)?;
        for e in std::fs::read_dir(from)? {
            let e = e?;
            take(&e.path(), &to.join(e.file_name()))?;
        }
        return std::fs::remove_dir(from);
    }
    if kind.is_file() {
        std::fs::copy(from, to)?;
    }
    // A link to a folder is removed like a folder on Windows.
    remove(from).or_else(|e| if kind.is_symlink() { std::fs::remove_dir(from) } else { Err(e) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_is_too_large_is_refused_before_it_is_copied() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::write(&from, "12345").unwrap();
        assert_eq!(keep(&from, &to, 5, true, 4).unwrap(), None);
        assert!(!to.exists());
        assert_eq!(keep(&from, &to, 5, true, 5).unwrap(), Some(true));
        // A second name takes no room.
        std::fs::File::create(&from).unwrap().set_len(SMALL + 1).unwrap();
        assert_eq!(keep(&from, &dir.path().join("c"), SMALL + 1, false, 0).unwrap(), Some(false));
    }
}

/// A path as text from which it can be made again, whatever is in its name. No path holds the character that marks those that are
/// no text.
fn written(path: &Path) -> String {
    if let Some(text) = path.to_str() {
        return text.into();
    }
    #[cfg(windows)]
    let units: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(path.as_os_str()).collect();
    #[cfg(not(windows))]
    let units: Vec<u16> = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()).iter().map(|b| u16::from(*b)).collect();
    "\0".to_string() + &units.iter().map(|u| format!("{u:04x}")).collect::<String>()
}

fn read(text: String) -> PathBuf {
    let Some(units) = text.strip_prefix('\0') else { return text.into() };
    let units = units.as_bytes().chunks(4).filter_map(|c| u16::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok());
    #[cfg(windows)]
    let name: std::ffi::OsString = std::os::windows::ffi::OsStringExt::from_wide(&units.collect::<Vec<_>>());
    #[cfg(not(windows))]
    let name: std::ffi::OsString = std::os::unix::ffi::OsStringExt::from_vec(units.map(|u| u as u8).collect());
    name.into()
}

pub mod paths {
    use super::*;

    pub fn serialize<S: serde::Serializer>(all: &[PathBuf], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(all.iter().map(|p| written(p)))
    }

    pub fn deserialize<'d, D: serde::Deserializer<'d>>(d: D) -> Result<Vec<PathBuf>, D::Error> {
        Ok(Vec::<String>::deserialize(d)?.into_iter().map(read).collect())
    }
}

pub mod by_path {
    use super::*;
    use std::collections::BTreeMap;

    pub fn serialize<T: Serialize, S: serde::Serializer>(all: &BTreeMap<PathBuf, T>, s: S) -> Result<S::Ok, S::Error> {
        s.collect_map(all.iter().map(|(p, v)| (written(p), v)))
    }

    pub fn deserialize<'d, T: Deserialize<'d>, D: serde::Deserializer<'d>>(d: D) -> Result<BTreeMap<PathBuf, T>, D::Error> {
        Ok(BTreeMap::<String, T>::deserialize(d)?.into_iter().map(|(p, v)| (read(p), v)).collect())
    }
}
