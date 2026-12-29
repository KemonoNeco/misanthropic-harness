//! The store of a test, in PostgreSQL. As long as SQLite is still there, a test program whose name ends in `_sqlite` runs the
//! same tests with it.
#![allow(dead_code)]

use misan_database::testing;
use misan_harness::store::Store;
use std::path::{Path, PathBuf};

pub fn is_postgres() -> bool {
    !env!("CARGO_CRATE_NAME").ends_with("_sqlite")
}

fn file(folder: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(folder.join("sessions.db")).unwrap()
}

pub fn open(folder: &Path) -> Store {
    if is_postgres() { Store::in_database(folder, testing::place(folder)).unwrap() } else { Store::open(folder).unwrap() }
}

/// Changes the tables behind the back of the store.
pub fn beside(folder: &Path, sql: &str) {
    if is_postgres() { testing::beside(&testing::place(folder), sql) } else { file(folder).execute_batch(sql).unwrap() }
}

/// The first text that this finds.
pub fn ask(folder: &Path, sql: &str) -> String {
    if is_postgres() { testing::ask(&testing::place(folder), sql).remove(0) } else { file(folder).query_row(sql, [], |r| r.get(0)).unwrap() }
}

/// All files that hold something of the store. The log of PostgreSQL doesn't count, since deleted text can stay there for a while.
pub fn files(folder: &Path) -> Vec<PathBuf> {
    let in_folder = |f: &Path| std::fs::read_dir(f).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_file()).collect::<Vec<_>>();
    let mut all = in_folder(folder);
    if is_postgres() {
        all.extend(in_folder(&testing::files(&testing::place(folder))));
    }
    all
}

/// Copies what is saved so far, as a power cut would leave it.
pub fn copy(from: &Path, to: &Path) {
    copy_folder(from, to);
    if is_postgres() {
        // Makes the tables.
        open(to);
        testing::copy(&testing::place(from), &testing::place(to));
    }
}

fn copy_folder(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().map(Result::unwrap) {
        let to = to.join(e.file_name());
        if e.path().is_dir() { copy_folder(&e.path(), &to) } else { std::fs::copy(e.path(), to).map(|_| ()).unwrap() }
    }
}
