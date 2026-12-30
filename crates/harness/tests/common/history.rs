//! What the tests of the approval history share.
#![allow(dead_code)] // No test program needs all of it.

use crate::common::*;
use crate::stores;
use futures::future::BoxFuture;
use misan_harness::agent::{Agent, Ended};
use misan_harness::decisions::{Decider, Decision, Format, Outcome, Wanted};
use misan_harness::guard::{Case, Reviewer, Verdict};
use misan_harness::model::*;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::{Store, Which};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub struct Place {
    pub _dir: tempfile::TempDir,
    pub root: PathBuf,
    pub folder: PathBuf,
    pub user: Arc<Script>,
}

pub fn place() -> Place {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("p");
    std::fs::create_dir(&root).unwrap();
    Place { folder: dir.path().join("store"), root, user: Arc::default(), _dir: dir }
}

impl Place {
    pub fn config(&self, replies: Vec<Result<Reply, ModelError>>) -> Config {
        let model = Arc::new(Fake { replies: Mutex::new(replies), ..Fake::default() });
        let mut c = Config::new(model, Settings::new(&self.root).unwrap(), self.user.clone());
        c.skills.clear();
        c.options = no_retries();
        c.store = Some(self.store());
        c
    }
    pub fn store(&self) -> Store {
        stores::open(&self.folder)
    }
    /// Runs one turn in which the model makes these calls one after the other.
    pub async fn does(&self, list: Vec<(&str, Value)>, change: impl FnOnce(&mut Config)) -> Agent {
        let replies = list.into_iter().map(|one| calls(&[one])).chain([says("done")]).collect();
        let mut c = self.config(replies);
        change(&mut c);
        let mut a = session::start(c).await.unwrap();
        assert_eq!(a.say("do the work", &mut |_| {}).await.unwrap(), Ended::Answer("done".into()));
        a
    }
    /// The oldest first.
    pub fn all(&self) -> Vec<Decision> {
        self.found(&Wanted::default())
    }
    pub fn found(&self, wanted: &Wanted) -> Vec<Decision> {
        let mut all = self.store().decisions(wanted, None, 100).unwrap();
        all.reverse();
        all
    }
    pub fn export(&self, wanted: &Wanted, format: Format) -> String {
        let mut out = vec![];
        self.store().export_decisions(wanted, &mut out, format).unwrap();
        String::from_utf8(out).unwrap()
    }
    pub fn ids(&self) -> Vec<String> {
        self.store().list(&Which::default()).unwrap().into_iter().map(|s| s.id).collect()
    }
}

/// Fails if a file of this folder holds the text, or of the store that is there.
pub fn nowhere_in(folder: &std::path::Path, text: &str) {
    for f in stores::files(folder) {
        assert!(!String::from_utf8_lossy(&std::fs::read(&f).unwrap()).contains(text), "{text} in {f:?}");
    }
}

pub fn bash(command: &str) -> (&'static str, Value) {
    ("Bash", json!({"command": command}))
}

pub fn who(all: &[Decision]) -> Vec<(Decider, Outcome)> {
    all.iter().map(|d| (d.decider, d.decided)).collect()
}

/// Allows what holds "fine", blocks what holds "bad", and has no verdict on anything else.
pub struct Judge;

impl Reviewer for Judge {
    fn review<'a>(&'a self, case: &'a Case) -> BoxFuture<'a, Option<Verdict>> {
        let command = case.input["command"].as_str().unwrap_or_default();
        let verdict = match command {
            c if c.contains("fine") => Some(Verdict::Allow),
            c if c.contains("bad") => Some(Verdict::Block("it is bad".into())),
            c if c.contains("ask") => Some(Verdict::Ask("may it?".into())),
            c if c.contains("broken") => Some(Verdict::Failed("the model is down".into())),
            _ => None,
        };
        Box::pin(async move { verdict })
    }
    fn model(&self) -> String {
        "judge-1".into()
    }
}

/// Reads CSV as a program for tables does.
pub fn cells(csv: &str) -> Vec<Vec<String>> {
    let (mut rows, mut row, mut cell, mut quoted) = (vec![], vec![], String::new(), false);
    let mut all = csv.chars().peekable();
    while let Some(c) = all.next() {
        match c {
            '"' if quoted && all.peek() == Some(&'"') => cell.push(all.next().unwrap()),
            '"' => quoted = !quoted,
            ',' if !quoted => row.push(std::mem::take(&mut cell)),
            '\r' if !quoted => {}
            '\n' if !quoted => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            c => cell.push(c),
        }
    }
    assert!(!quoted && cell.is_empty() && row.is_empty(), "it ends in the middle");
    rows
}
