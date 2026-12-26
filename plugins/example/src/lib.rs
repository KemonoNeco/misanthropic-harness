//! A small plugin to copy when starting a new one. It adds one of each: a tool, a rule and an instruction. The module
//! [`motto`] shows what a plugin can keep for later sessions, [`diary`] what it can keep for one agent, [`look_back`] how a
//! program goes over a saved session, [`sketches`] how to give agents a folder besides the project, [`short`] how a plugin has
//! the conversation summed up early, [`second`] how two reviewers decide together and what the record says about them, and
//! [`again`] how a yes of the user counts for the rest of a session.

pub mod again;
pub mod diary;
pub mod look_back;
pub mod motto;
pub mod second;
pub mod sketches;
pub mod short;

use futures::future::BoxFuture;
use misan_harness::guard::Job;
use misan_harness::plugin::{Look, Plugin, Registry};
use misan_harness::tools::{args, blocking, Access, Output, Paths, Plan, Spec, Tool};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io;
use std::path::Path;

/// Counts lines, and keeps agents from editing lock files by hand.
pub struct Example;

impl Plugin for Example {
    fn name(&self) -> &str {
        "example"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.tool(CountLines::new());
        to.rule(no_lock_files);
        to.instructions("To learn how long a file is, use CountLines instead of reading it.");
        Ok(())
    }
}

/// A rule sees what a call would touch, whichever tool makes it. A command that changes a lock file is not refused, so
/// that `cargo update` still works.
fn no_lock_files(call: &Look) -> Option<String> {
    let Access::Change(files) = call.access else { return None };
    let is_lock = |p: &Path| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lock"));
    let locked = files.real().iter().any(|p| is_lock(p));
    locked.then(|| "lock files are written by their package manager. Change the manifest and run that instead".into())
}

struct CountLines(Spec);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CountArgs {
    file_path: String,
}

impl CountLines {
    fn new() -> CountLines {
        let schema = json!({
            "type": "object",
            "properties": {"file_path": {"type": "string", "description": "Absolute, or relative to the project"}},
            "required": ["file_path"],
            "additionalProperties": false
        });
        CountLines(Spec::new("CountLines", "Counts the lines of a text file.", schema))
    }
}

impl Tool for CountLines {
    fn spec(&self) -> &Spec {
        &self.0
    }

    // Says what the call would touch. The guard can only check what stands here.
    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        let a: CountArgs = args("CountLines", input)?;
        // A number is not by others, wherever the file comes from.
        Ok(Plan { own_text: true, ..Access::Read(Paths::of(project, [a.file_path.as_str()])?).into() })
    }

    fn parallel(&self) -> bool {
        true
    }

    // Uses the path that was checked, not the text that the model wrote.
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        blocking(move || match std::fs::read_to_string(&job.paths()[0]) {
            Ok(text) => Output::ok(text.lines().count().to_string()),
            Err(e) => Output::error(format!("Can't read the file: {e}.")),
        })
    }
}
