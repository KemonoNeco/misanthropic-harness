//! What the tests of this crate share.
#![allow(dead_code)]

use misan_database::testing::{self, beside};
use misan_database::{Database, Place};
use misan_plugin_goals::*;
use std::time::Duration;

pub const LONG: Duration = Duration::from_secs(60);

pub fn place() -> (tempfile::TempDir, Place) {
    let dir = tempfile::tempdir().unwrap();
    let place = testing::place(&dir.path().join("store"));
    (dir, place)
}

/// As another program would open it, with a line of its own.
pub fn open(place: &Place) -> Goals {
    Goals::open(&Database::open(place.clone()).unwrap()).unwrap()
}

pub fn new(title: &str) -> NewTask {
    NewTask {
        by: title.into(),
        project: "/p".into(),
        title: title.into(),
        goals: vec![("All tests pass".into(), Proof::Check { tool: "Bash".into(), command: "cargo test".into(), time: LONG })],
        budget: Budget { rounds: 30, tokens: 2_000_000, time: Duration::from_secs(7200) },
        frozen: vec![],
        reads: vec![],
    }
}

pub fn node(by: &str, kind: Kind, text: &str) -> NewNode {
    NewNode::new(by, kind, text)
}

/// Ends all lines to this database but the one that does it.
pub fn cut(place: &Place) {
    beside(place, "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid()");
}

/// One number, asked for beside everything else.
pub fn count(place: &Place, sql: &str) -> i64 {
    testing::ask(place, &format!("SELECT ({sql})::text"))[0].parse().unwrap()
}

/// What the database says to a statement of somebody who heeds nothing.
pub fn try_sql(place: &Place, sql: &str) -> Result<u64, Error> {
    Database::open(place.clone()).unwrap().work(|w| w.run(sql, &[]))
}
