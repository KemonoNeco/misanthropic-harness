//! The store of a test.
#![allow(dead_code)]

use misan_database::testing;
use misan_harness::store::Store;
use std::path::{Path, PathBuf};

pub fn open(folder: &Path) -> Store {
    Store::in_database(folder, testing::place(folder)).unwrap()
}

/// Changes the tables behind the back of the store.
pub fn beside(folder: &Path, sql: &str) {
    testing::beside(&testing::place(folder), sql);
}

/// The first text that this finds.
pub fn ask(folder: &Path, sql: &str) -> String {
    all(folder, sql).remove(0)
}

/// All texts that this finds.
pub fn all(folder: &Path, sql: &str) -> Vec<String> {
    testing::ask(&testing::place(folder), sql)
}

/// All files that hold something of the store. The log of PostgreSQL doesn't count, since deleted text can stay there for a while.
pub fn files(folder: &Path) -> Vec<PathBuf> {
    let in_folder = |f: &Path| std::fs::read_dir(f).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_file()).collect::<Vec<_>>();
    let mut all = in_folder(folder);
    all.extend(in_folder(&testing::files(&testing::place(folder))));
    all
}

/// Copies what is saved so far, as a power cut would leave it.
pub fn copy(from: &Path, to: &Path) {
    copy_folder(from, to);
    // Makes the tables.
    open(to);
    testing::copy(&testing::place(from), &testing::place(to));
}

fn copy_folder(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().map(Result::unwrap) {
        let to = to.join(e.file_name());
        if e.path().is_dir() { copy_folder(&e.path(), &to) } else { std::fs::copy(e.path(), to).map(|_| ()).unwrap() }
    }
}
