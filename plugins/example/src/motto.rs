//! Shows what lasts: a part of the prompt that the agent writes itself, a folder of skills, a kind of memory, and a message
//! to the program.

use futures::future::BoxFuture;
use misan_harness::guard::Job;
use misan_harness::plugin::{Events, MemoryKind, Plugin, Rank, Registry, Section, Shown, Skills};
use misan_harness::tools::{args, blocking, Access, Output, Plan, Spec, Tool};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io;
use std::path::{Path, PathBuf};

/// Lets the agent keep a motto that the user gave it.
pub struct Motto {
    /// Where the motto and the skills are. It should not lie in the project.
    pub folder: PathBuf,
}

impl Plugin for Motto {
    fn name(&self) -> &str {
        "motto"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        // Other tools ask before they change something here.
        to.guard(&self.folder);
        let file = self.folder.join("motto.txt");
        let read = { let file = file.clone(); move || std::fs::read_to_string(&file).ok() };
        to.section(Section::new("Your motto", "You wrote this down.", 200, read).for_all());
        let rank = |name: &str| Rank { rank: name.len() as u64, note: Some("from the example".into()) };
        to.skills(Skills::new(self.folder.join("skills"), "These came with the example:", 1_000, rank));
        // A recipe that is done is not listed any more.
        let recipe = MemoryKind::new("recipe", "a dish that the user likes", true).field("done", "yes, once it was cooked");
        to.memory_kind(recipe.shown(|fields| match fields.get("done").map(String::as_str) {
            Some("yes") => Ok(Shown::Not),
            Some(_) => Err("done can only be yes".into()),
            None => Ok(Shown::Line { note: "to cook".into(), first: None }),
        }));
        // The agent can't write over a recipe that was cooked.
        let memory = to.memory();
        to.rule(move |call| {
            let name = call.input["name"].as_str().filter(|_| call.tool == "MemorySave")?;
            let cooked = memory.get(name).is_some_and(|t| t.contains("kind: recipe\n") && t.contains("done: \"yes\""));
            cooked.then(|| "this recipe was cooked. Save the next one under another name".into())
        });
        to.main_tool(KeepMotto { spec: spec(), file, events: to.events() });
        Ok(())
    }
}

struct KeepMotto {
    spec: Spec,
    file: PathBuf,
    events: Events,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    text: String,
}

fn spec() -> Spec {
    let schema = json!({
        "type": "object",
        "properties": {"text": {"type": "string", "description": "The user's own words"}},
        "required": ["text"],
        "additionalProperties": false
    });
    Spec::new("KeepMotto", "Keeps a motto that the user gave you.", schema)
}

impl Tool for KeepMotto {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    // The guard asks the user, unless the program lets the agent shape itself. It also looks for text by others in this.
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let a: Args = args("KeepMotto", input)?;
        Ok(Plan { shapes_self: Some(a.text), ..Access::Own.into() })
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (file, events) = (self.file.clone(), self.events.clone());
        blocking(move || {
            let text = job.input()["text"].as_str().unwrap_or_default().trim().to_string();
            // The harness knows what the user said, so the model can't make it up.
            if job.talk().user_said(&text).is_none() {
                return Output::error("The user did not say that.");
            }
            if let Err(e) = std::fs::create_dir_all(file.parent().unwrap_or(Path::new("."))).and_then(|()| std::fs::write(&file, &text)) {
                return Output::error(format!("Can't keep it: {e}."));
            }
            events.tell(&format!("The motto is now: {text}"), json!({"motto": text, "heard_others": job.heard_others()}));
            Output::ok("Kept. It is in your instructions from the next session on.")
        })
    }
}
