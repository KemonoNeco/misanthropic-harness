//! The tests that agents ran while they worked on a goal, as the harness saw them. They prove nothing, but whoever judges a goal goes by them, and the
//! user sees which they were.

use crate::{Error, View};
use misan_database::Row;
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
    /// Whether a file was changed after it began, by a tool or as far as the text of a command shows.
    changed: bool,
    /// What else ran after it began, the newest first. Nobody knows of a command whether it changed something.
    pub later: Vec<Ran>,
}

/// Some of them, those that didn't end well first and then the newest, so that no other hides one that failed.
#[derive(Debug, Default)]
pub(crate) struct TestRuns {
    pub some: Vec<TestRun>,
    left: usize,
    left_bad: usize,
}

impl TestRuns {
    /// What isn't among them, for whoever reads them.
    pub fn left_out(&self) -> Option<String> {
        let bad = if self.left_bad > 0 { format!(", {} of them without a good end", self.left_bad) } else { String::new() };
        (self.left > 0).then(|| format!("{} more runs of other tests are left out{bad}.", self.left))
    }
}

impl TestRun {
    /// What came after it, in one or two sentences.
    pub fn after(&self, name: impl Fn(&Ran) -> String) -> String {
        let changed = if self.changed { "Files were changed AFTER it began, so it says nothing about these." } else { "" };
        let mut ran = match self.later.len() {
            0 if self.changed => String::new(),
            0 => "No agent changed or ran anything after it began.".into(),
            n => format!("{n} other command{} ran after it began and may have changed something: {}", if n == 1 { "" } else { "s" }, self.later.iter().take(LATER).map(name).collect::<Vec<_>>().join(" | ")),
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
    /// The last run of each such command, at most this many.
    pub(crate) fn test_runs(&self, most: usize) -> Result<TestRuns, Error> {
        // Its number and its time are from when it was saved, at its end. What ended while it ran can be missing in what it saw.
        let sql = "SELECT id, input, output, error, from_others, folders, tool, extract(epoch FROM at)::float8, (extract(epoch FROM at) - coalesce(took, 0) / 1000.0)::float8
                   FROM goal_calls WHERE task = $1 AND ran AND NOT by_harness AND tool IN ('Bash', 'PowerShell', 'Monitor', 'ContainerRun') ORDER BY id DESC LIMIT $2";
        let changes = "SELECT coalesce(max(extract(epoch FROM at)), 0)::float8 FROM goal_calls
                       WHERE task = $1 AND ran AND NOT error AND path IS NOT NULL AND tool NOT IN ('Read', 'ContainerRead')";
        let (rows, by_tool) = self.db().look(|w| {
            Ok::<_, Error>((w.rows(sql, &[&self.id().0, &CALLS])?, w.rows(changes, &[&self.id().0])?[0].get::<_, f64>(0)))
        })?;
        let input = |r: &Row| serde_json::from_str::<Value>(r.get(1)).unwrap_or_default();
        let commands: Vec<Ran> = rows.iter().map(|r| {
            let command = input(r)["command"].as_str().unwrap_or(r.get(1)).to_string();
            Ran { command, from_others: r.get(4), folders: crate::graph::paths(r, 5) }
        }).collect();
        let (mut all, mut seen) = (vec![], BTreeSet::new());
        for (i, (r, ran)) in rows.iter().zip(&commands).enumerate() {
            if !is_test(&ran.command) || !seen.insert(&ran.command) {
                continue;
            }
            let output: String = r.get(2);
            // A timeout ends nothing either.
            let is_aside = r.get::<_, &str>(6) == "Monitor" || input(r)["run_in_background"].as_bool().unwrap_or_default() || output.contains("so it goes on in the background as task");
            let begun: f64 = r.get(8);
            let later: Vec<Ran> = rows.iter().zip(&commands).enumerate().filter(|(n, (r, _))| *n != i && r.get::<_, f64>(7) > begun).map(|(_, (_, c))| c.clone()).collect();
            let changed = by_tool > begun || later.iter().any(|c| !changed_files(&c.command).0.is_empty());
            let ended = (!is_aside).then(|| !r.get::<_, bool>(3));
            all.push(TestRun { call: r.get(0), command: ran.command.clone(), ended, output, from_others: ran.from_others, folders: ran.folders.clone(), changed, later });
        }
        // The order stays within each part.
        all.sort_by_key(|run| run.ended == Some(true));
        let rest = all.split_off(most.min(all.len()));
        Ok(TestRuns { some: all, left: rest.len(), left_bad: rest.iter().filter(|r| r.ended != Some(true)).count() })
    }
}
