//! Shows what a plugin can keep for one agent: a diary in its folder, which takes the place of a file by the user, and a plan
//! for the project that every session starts with.

use futures::future::BoxFuture;
use misan_harness::guard::Job;
use misan_harness::layers::{clock, day};
use misan_harness::plugin::{MemoryKind, Plugin, Registry, Section};
use misan_harness::tools::{args, blocking, Access, Output, Plan, Spec, Tool};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Lets an agent with a folder write a diary.
pub struct Diary;

impl Plugin for Diary {
    fn name(&self) -> &str {
        "diary"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.memory_kind(MemoryKind::new("plan", "what this project is to become", false).whole(500));
        // An agent without a folder has no place for a diary.
        let Some(folder) = to.agent_folder().map(Path::to_path_buf) else { return Ok(()) };
        let file = folder.join("diary.md");
        to.guard(&file);
        let read = { let file = file.clone(); move || std::fs::read_to_string(&file).ok() };
        // Who writes a diary shows there who it is. Until there is one, and without the plugin, SOUL.md counts.
        to.section(Section::new("Your diary", "You wrote it.", 2_000, read).in_place_of(&["SOUL.md"]));
        to.main_tool(WriteDiary { spec: spec(), file, session: to.session().into(), utc_offset: to.utc_offset() });
        Ok(())
    }
}

struct WriteDiary {
    spec: Spec,
    file: PathBuf,
    session: String,
    utc_offset: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    text: String,
}

fn spec() -> Spec {
    let schema = json!({
        "type": "object",
        "properties": {"text": {"type": "string"}},
        "required": ["text"],
        "additionalProperties": false
    });
    Spec::new("WriteDiary", "Adds to your diary.", schema)
}

/// A line with the user's own time, and a heading for each new day.
fn entry(before: &str, now: SystemTime, utc_offset: i32, session: &str, text: &str) -> String {
    let (day, clock) = (day(now, utc_offset), clock(now, utc_offset));
    let heading = format!("## {day}\n");
    let heading = if before.contains(&heading) { "" } else { &heading };
    format!("{heading}- {} (session {session}): {}\n", clock.split('T').nth(1).unwrap_or_default(), text.trim())
}

impl Tool for WriteDiary {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let a: Args = args("WriteDiary", input)?;
        Ok(Plan { shapes_self: Some(a.text), ..Access::Own.into() })
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (file, session, utc_offset) = (self.file.clone(), self.session.clone(), self.utc_offset);
        blocking(move || {
            let text = job.input()["text"].as_str().unwrap_or_default();
            let before = std::fs::read_to_string(&file).unwrap_or_default();
            let new = entry(&before, SystemTime::now(), utc_offset, &session, text);
            let open = std::fs::OpenOptions::new().create(true).append(true).open(&file);
            match open.and_then(|mut f| f.write_all(new.as_bytes())) {
                Ok(()) => Output::ok("Written."),
                Err(e) => Output::error(format!("Can't write the diary: {e}.")),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn a_late_entry_belongs_to_the_users_day() {
        let late = UNIX_EPOCH + Duration::from_secs(1_798_068_600);
        assert_eq!(entry("", late, 0, "a", " x "), "## 2026-12-23\n- 23:30 (session a): x\n");
        assert_eq!(entry("## 2026-12-23\n", late, 60, "a", "x"), "## 2026-12-24\n- 00:30 (session a): x\n");
        assert_eq!(entry("## 2026-12-24\n", late, 60, "a", "x"), "- 00:30 (session a): x\n");
    }
}
