//! MemoryRead, MemorySave and MemoryDelete, for the main agent, and MemoryAdopt if the project seems to have moved. What
//! they do is in [`crate::memory`].

use super::*;
use crate::memory::{fits, Memory, Scope, ABOUT_BYTES, PROFILE_BYTES, TEXT_BYTES};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    #[serde(default)]
    names: Vec<String>,
    query: Option<String>,
    #[serde(default)]
    everywhere: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveArgs {
    name: String,
    description: String,
    text: String,
    scope: Option<Scope>,
    #[serde(default)]
    from_user: bool,
    /// What plugins added to the memory.
    kind: Option<String>,
    #[serde(skip)]
    fields: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdoptArgs {
    was_in: String,
    #[serde(default = "yes")]
    same: bool,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteArgs {
    name: String,
    scope: Option<Scope>,
    #[serde(default)]
    for_good: bool,
}

/// What a call asks for, with its arguments checked.
enum Ask {
    Read(ReadArgs),
    Save(SaveArgs),
    Delete(DeleteArgs),
    Adopt(AdoptArgs),
}

#[derive(Clone, Copy)]
enum Which {
    Read,
    Save,
    Delete,
    Adopt,
}

struct MemoryTool(Spec, Which, Arc<Memory>);

pub(crate) fn tools(memory: &Arc<Memory>) -> Vec<Arc<dyn Tool>> {
    let tool = |which, name: &str, text: &str, properties: Value, required: Value| {
        let schema = json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false});
        MemoryTool(Spec::new(name, text, schema), which, memory.clone())
    };
    let mut all = vec![
        tool(
            Which::Read,
            "MemoryRead",
            "Reads your memory from earlier sessions. Look here when the task may touch something you were told or found out \
             before. Without arguments it lists all memories.",
            json!({
                "names": {"type": "array", "items": {"type": "string"}, "description": "Memories to read whole"},
                "query": {"type": "string", "description": "Words to find others by"}
            }),
            json!([]),
        ),
        tool(
            Which::Save,
            "MemorySave",
            "Saves one thing for later sessions, or replaces the memory of that name.\n\
             - Save without being asked what a later session needs and can't easily find again: what the user prefers, how they \
             corrected you or agreed to a way of working, decisions and dates of the project, and where things outside of it \
             are. Add the reason.\n\
             - Don't save what the code, its history or the rules of the project say, what only matters now, guesses, keys or \
             passwords.\n\
             - If there is a memory about the same thing, read it and update that one. If one turns out wrong, correct or \
             delete it.\n\
             - The memory called profile is about the user: who they are and how they want to work, everywhere. Every session \
             starts with all of it, so keep it short, and put in only what the user said or confirmed.\n\
             - Write whole dates, not \"tomorrow\".",
            json!({
                "name": {"type": "string", "description": "A few words, such as release-day"},
                "description": {"type": "string", "description": format!("The thing itself in one line, up to {ABOUT_BYTES} bytes. Later sessions see only this at first")},
                "text": {"type": "string", "description": format!("Up to {TEXT_BYTES} bytes, and {PROFILE_BYTES} for the profile")},
                "from_user": {"type": "boolean", "description": "The user said or confirmed this. Leave it out for what you concluded"},
                "scope": {"type": "string", "enum": ["project", "user"], "description": "user: for all projects, such as what the user prefers everywhere. Default: where the memory is, and project for a new one. With project, one for all projects stays beside it"}
            }),
            json!(["name", "description", "text"]),
        ),
        tool(
            Which::Delete,
            "MemoryDelete",
            "Deletes a memory that no longer holds. Its versions are put away.",
            json!({
                "name": {"type": "string"},
                "scope": {"type": "string", "enum": ["project", "user"], "description": "Only needed if there are two of that name"},
                "for_good": {"type": "boolean", "description": "Also removes all earlier versions. Only if the user wants it gone"}
            }),
            json!(["name"]),
        ),
    ];
    if memory.is_limited() {
        all[0].0.schema["properties"]["everywhere"] = json!({"type": "boolean", "description": super::history::EVERYWHERE});
    }
    let (kinds, fields) = memory.told_kinds();
    if !kinds.is_empty() {
        let about = kinds.iter().map(|(name, about)| format!("{name}: {about}")).collect::<Vec<_>>().join("\n");
        let names: Vec<_> = std::iter::once("note").chain(kinds.iter().map(|(n, _)| n.as_str())).collect();
        let properties = &mut all[1].0.schema["properties"];
        properties["kind"] = json!({"type": "string", "enum": names, "description": format!("note: anything else. Default: what the memory is, and note for a new one\n{about}")});
        for (name, about) in fields {
            properties[name] = json!({"type": "string", "description": about});
        }
    }
    let moved = memory.moved();
    if !moved.is_empty() {
        all.push(tool(
            Which::Adopt,
            "MemoryAdopt",
            "Takes over the memories of a project that was in another folder, if this is the same one, moved or renamed.",
            json!({
                "was_in": {"type": "string", "enum": moved},
                "same": {"type": "boolean", "description": "false once the user said that it is another project. Then it is not offered again"}
            }),
            json!(["was_in"]),
        ));
    }
    all.into_iter().map(|t| Arc::new(t) as Arc<dyn Tool>).collect()
}

impl MemoryTool {
    fn ask(&self, input: &Value) -> Result<Ask, String> {
        let name = &self.0.name;
        Ok(match self.1 {
            Which::Read => Ask::Read(args(name, input)?),
            Which::Save => {
                let (kinds, known) = self.2.told_kinds();
                let (mut input, mut fields) = (input.clone(), BTreeMap::new());
                if let Some(all) = input.as_object_mut() {
                    for (name, _) in known {
                        // Null is a field that is not used, as for every tool. An empty one takes it away.
                        if let Some(v) = all.shift_remove(&name).filter(|v| !v.is_null()) {
                            fields.insert(name, v.as_str().unwrap_or_default().trim().to_string());
                        }
                    }
                }
                let mut a: SaveArgs = args(name, &input)?;
                a.fields = fields;
                if a.kind.as_ref().is_some_and(|k| k != "note" && !kinds.iter().any(|(n, _)| n == k)) {
                    return Err(format!("There is no kind of memory called {}.", a.kind.unwrap_or_default()));
                }
                fits(&a.name, &a.description, &a.text, a.from_user)?;
                if a.kind.is_some() {
                    self.2.fits_kind(a.kind.as_deref(), &a.fields, &a.text)?;
                }
                Ask::Save(a)
            }
            Which::Delete => {
                let mut a: DeleteArgs = args(name, input)?;
                // Before the user is asked about it.
                a.scope = Some(self.2.to_delete(&a.name, a.scope, a.for_good)?);
                Ask::Delete(a)
            }
            Which::Adopt => Ask::Adopt(args(name, input)?),
        })
    }
}

impl Tool for MemoryTool {
    fn spec(&self) -> &Spec {
        &self.0
    }

    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let mut plan = Plan::from(Access::Own);
        match self.ask(input)? {
            Ask::Read(_) => {}
            Ask::Save(a) => {
                let fields = a.fields.values().map(|v| format!("\n{v}")).collect::<String>();
                plan.remembers = Some(format!("{}\n{}{fields}", a.description, a.text));
            }
            Ask::Delete(a) if a.for_good => {
                plan.effects.push(XEffect::PermanentDelete);
                let whose = if a.scope == Some(Scope::User) { "all projects" } else { "this project" };
                plan.says = Some(format!("This deletes the memory {} for {whose} and all its earlier versions for good.", a.name));
            }
            Ask::Delete(_) => {}
            // The files stay where they are.
            Ask::Adopt(a) if !a.same => {}
            Ask::Adopt(a) => {
                plan.always_ask = true;
                plan.says = Some(format!(
                    "This project gets the memories of the one that was in {}. Say no if it is another project: whoever made it \
                     could then learn what they say.",
                    a.was_in
                ));
            }
        }
        Ok(plan)
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (ask, memory) = (self.ask(job.input()), self.2.clone());
        blocking(move || {
            let done = ask.and_then(|ask| match ask {
                Ask::Read(a) => memory.read(&a.names, a.query.as_deref(), a.everywhere),
                Ask::Save(a) => {
                    memory.save(&a.name, &a.description, &a.text, a.scope, a.from_user, (a.kind.as_deref(), a.fields))
                }
                Ask::Delete(a) => memory.delete(&a.name, a.scope, a.for_good),
                Ask::Adopt(a) => memory.adopt(&a.was_in, a.same),
            });
            done.into()
        })
    }
}
