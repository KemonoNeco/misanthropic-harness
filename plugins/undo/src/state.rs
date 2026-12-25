//! The state of a file: what is noted about it, and how it is kept and put back.

use serde::{Deserialize, Serialize};
use std::fs::Metadata;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime};

/// Up to this size, a file is copied. Of a larger one a second name is kept, which costs no room. That only helps if the
/// file is deleted, moved or replaced as a whole, and not if something is written into it.
pub const SMALL: u64 = 1_000_000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum State {
    None,
    Dir,
    /// The hash is only there for small files.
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
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(State::None),
            Err(e) => return Err(e),
        };
        if m.is_dir() {
            return Ok(State::Dir);
        }
        if !m.is_file() {
            return Ok(State::Other);
        }
        let hash = if m.len() <= SMALL {
            let mut h = DefaultHasher::new();
            std::fs::read(path)?.hash(&mut h);
            Some(h.finish())
        } else {
            None
        };
        Ok(State::File { size: m.len(), modified: time(&m), hash })
    }

    /// Whether the content is the same. For small files the time does not count.
    pub fn same(&self, other: &State) -> bool {
        match (self, other) {
            (State::File { size: a, hash: Some(x), .. }, State::File { size: b, hash: Some(y), .. }) => a == b && x == y,
            (a, b) => a == b,
        }
    }
}

/// Keeps a file under another name. Says whether it is a copy, and not only a second name.
pub fn keep(from: &Path, to: &Path, size: u64, only_copies: bool) -> io::Result<bool> {
    if size > SMALL && !only_copies && std::fs::hard_link(from, to).is_ok() {
        return Ok(false);
    }
    std::fs::copy(from, to)?;
    Ok(true)
}

/// Puts what was kept in a place, whatever file is there. It is there as a whole or not at all.
pub fn put(kept: &Path, copied: bool, state: &State, to: &Path) -> io::Result<()> {
    let name = to.file_name().unwrap_or_default().to_string_lossy();
    let new = to.with_file_name(format!(".{name}.undo-{}", std::process::id()));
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
