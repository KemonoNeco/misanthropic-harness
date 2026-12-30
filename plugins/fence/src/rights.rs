//! What a script may do with a file that is there, decided from all names of the file. Nothing in here needs Windows.

use std::path::{Path, PathBuf};

/// What a container may do with a file or folder.
#[derive(Clone, Copy, PartialEq, Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum Reach {
    Read,
    /// The same, for a folder with all that is made in it later.
    ReadAll,
    /// Move or delete a file, but not write into it.
    Move,
    /// A file, or a folder with all that is made in it later.
    All,
    /// The same, but the folder can't be moved or deleted itself.
    Stays,
}

/// The names of a file apart from those in the store of old states, and these. The rules for the store are for who goes there by a path. A
/// file is not to be closed because its own old state is kept.
pub fn split(names: Vec<PathBuf>, store: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    names.into_iter().partition(|n| !n.starts_with(store))
}

/// What a script in `folder` may do with a file that has these names, if anything at all, and the names of its old states, which it could
/// then remove. Rights belong to a file, so it gets the same under each name.
pub fn on_file(names: Vec<PathBuf>, folder: &Path, store: &Path, closed: impl Fn(&Path) -> bool, stays: impl Fn(&Path) -> bool) -> Option<(Reach, Vec<PathBuf>)> {
    let (names, kept) = split(names, store);
    if names.iter().any(|n| closed(n)) {
        return None;
    }
    if names.iter().any(|n| stays(n) || !n.starts_with(folder)) {
        return Some((Reach::Read, vec![]));
    }
    Some((if kept.is_empty() { Reach::All } else { Reach::Move }, kept))
}

#[cfg(test)]
mod tests {
    use super::*;
    use misan_harness::settings::Settings;
    use misan_plugin_undo::{Kept, Store};

    #[test]
    fn a_script_can_move_a_large_file_whose_old_state_is_kept_under_a_second_name() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().canonicalize().unwrap();
        let work = at.join("work");
        std::fs::create_dir(&work).unwrap();
        for (name, size) in [("small.txt", 5), ("large.bin", 1_500_000), (".env", 1_500_000)] {
            std::fs::write(work.join(name), "x".repeat(size)).unwrap();
        }
        // As the plugin `undo` registers its store.
        let store = Store::open(&at.join("undo")).unwrap();
        let mut settings = Settings::new(&work).unwrap();
        settings.guard(store.folder());
        settings.hide(store.folder());
        let watched = store.watch("A script", std::slice::from_ref(&work), |_| false).unwrap();
        let second = watched.place().join("0");
        let get = |name: &str, others: &[PathBuf]| {
            let names = [work.join(name)].into_iter().chain(others.iter().cloned()).collect();
            on_file(names, &work, store.folder(), |p| settings.stays_closed(p), |p| settings.stays_as_it_is(p))
        };
        assert!(watched.files().any(|(p, k)| p.ends_with("large.bin") && k == Kept::Linked));
        let kept = std::slice::from_ref(&second);
        assert_eq!(get("large.bin", kept), Some((Reach::Move, kept.to_vec())));
        assert_eq!(get("small.txt", &[]), Some((Reach::All, vec![])));
        // What the other names say still counts.
        assert_eq!(get(".env", kept), None);
        assert_eq!(get("large.bin", &[second.clone(), at.join("elsewhere")]), Some((Reach::Read, vec![])));
        assert_eq!(get("large.bin", &[second.clone(), work.join(".git/hooks/pre-commit")]), Some((Reach::Read, vec![])));
        // Also if the store lies in the folder of the script: writing into the file would change its old state.
        let all = vec![at.join("work/large.bin"), second.clone()];
        assert_eq!(on_file(all, &at, store.folder(), |_| false, |_| false), Some((Reach::Move, kept.to_vec())));
    }
}
