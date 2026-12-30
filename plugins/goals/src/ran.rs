//! The tests that agents ran while they worked on a goal, as the harness saw them. They prove nothing, but whoever judges a goal goes by them, and the
//! user sees which they were.

use crate::{Error, View};
use misan_harness::effects::changed_files;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::PathBuf;

/// Calls that are gone through, the newest first.
const CALLS: i64 = 400;
/// Commands after a run that are named.
const LATER: usize = 5;

/// A command of an agent.
#[derive(Clone, Debug)]
pub(crate) struct Ran {
    pub command: String,
    pub from_others: bool,
    pub folders: Vec<PathBuf>,
}

/// The last run of one command that looks like tests.
#[derive(Clone, Debug)]
pub(crate) struct TestRun {
    pub call: i64,
    pub command: String,
    /// Whether it ended without an error, or nothing if it went on in the background.
    pub ended: Option<bool>,
    pub output: String,
    pub from_others: bool,
    pub folders: Vec<PathBuf>,
    /// Whether a file was changed after it, by a tool or as far as the text of a command shows.
    changed: bool,
    /// What else ran after it, the newest first. Nobody knows of a command whether it changed something.
    pub later: Vec<Ran>,
}

impl TestRun {
    /// What came after it, in one or two sentences.
    pub fn after(&self, name: impl Fn(&Ran) -> String) -> String {
        let changed = if self.changed { "Files were changed AFTER it, so it says nothing about these." } else { "" };
        let mut ran = match self.later.len() {
            0 if self.changed => String::new(),
            0 => "No agent changed or ran anything after it.".into(),
            n => format!("{n} other command{} ran after it and may have changed something: {}", if n == 1 { "" } else { "s" }, self.later.iter().take(LATER).map(name).collect::<Vec<_>>().join(" | ")),
        };
        if self.later.len() > LATER {
            ran += " | and earlier ones";
        }
        [changed, &ran].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ")
    }
}

/// Whether a command looks as if it ran tests. A guess, which only decides what is shown.
fn is_test(command: &str) -> bool {
    const WORDS: &[&str] = &["test", "tests", "pytest", "check", "spec", "ctest", "nextest", "tox", "jest", "vitest", "mocha", "phpunit", "rspec", "unittest", "bench", "verify"];
    // `test -f x` and its like look at a file.
    let is_look = command.trim_start().starts_with("test ") || command.trim_start().starts_with("[ ");
    !is_look && command.split(|c: char| !c.is_alphanumeric()).any(|w| WORDS.contains(&w.to_lowercase().as_str()))
}

impl View {
    /// The last run of each such command, the newest first.
    pub(crate) fn test_runs(&self, most: usize) -> Result<Vec<TestRun>, Error> {
        let sql = "SELECT id, input, output, error, from_others, folders FROM goal_calls WHERE task = $1 AND ran AND NOT by_harness
                   AND tool IN ('Bash', 'PowerShell', 'ContainerRun') ORDER BY id DESC LIMIT $2";
        let changes = "SELECT coalesce(max(id), 0) FROM goal_calls WHERE task = $1 AND ran AND NOT error AND path IS NOT NULL AND tool NOT IN ('Read', 'ContainerRead')";
        let (rows, changed) = self.db().look(|w| {
            Ok::<_, Error>((w.rows(sql, &[&self.id().0, &CALLS])?, w.rows(changes, &[&self.id().0])?[0].get::<_, i64>(0)))
        })?;
        let (mut out, mut later, mut seen, mut by_command) = (vec![], Vec::<Ran>::new(), BTreeSet::new(), false);
        for r in &rows {
            let input: Value = serde_json::from_str(r.get(1)).unwrap_or_default();
            let command = input["command"].as_str().unwrap_or(r.get(1)).to_string();
            let output: String = r.get(2);
            // A timeout ends nothing either.
            let is_aside = input["run_in_background"].as_bool().unwrap_or_default() || output.contains("so it goes on in the background as task");
            let (call, from_others, folders) = (r.get(0), r.get(4), crate::graph::paths(r, 5));
            if is_test(&command) && seen.insert(command.clone()) {
                let run = TestRun { call, command: command.clone(), ended: (!is_aside).then(|| !r.get::<_, bool>(3)), output, from_others, folders: folders.clone(), changed: changed > call || by_command, later: later.clone() };
                out.push(run);
                if out.len() == most {
                    break;
                }
            }
            by_command |= !changed_files(&command).0.is_empty();
            later.push(Ran { command, from_others, folders });
        }
        Ok(out)
    }
}
