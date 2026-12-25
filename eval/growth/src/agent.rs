//! The only place that knows `plugins/growth`. What the plugin offers can change, and then only this file has to follow.

use crate::world::World;
use crate::{at, Res};
use misan_harness::plugin::Plugin;
use misan_plugin_growth::Growth;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

/// The name of the agent's folder.
pub const NAME: &str = "pal";
/// Whether this build can go over a conversation afterwards.
pub const REVIEWS: bool = cfg!(feature = "review");
pub const NO_REVIEW: &str = "This needs the review of plugins/growth. Build with `--features review`.";

/// Which parts of the plugin are on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Parts {
    pub character: bool,
    pub skills: bool,
    pub memory: bool,
}

impl Parts {
    pub const ALL: Parts = Parts { character: true, skills: true, memory: true };
    pub const SKILLS: Parts = Parts { character: false, skills: true, memory: false };
}

fn growth(p: Parts) -> Growth {
    Growth { character: p.character, skills: p.skills, memory: p.memory, ..Growth::default() }
}

pub fn plugin(p: Parts) -> Arc<dyn Plugin> {
    Arc::new(growth(p))
}

/// The tools of a session: files in the project, and what the agent knows. Nothing that reaches outside, and no commands.
/// Those that a part of the plugin does not add are not there.
pub const TOOLS: &[&str] = &[
    "Read",
    "Write",
    "Edit",
    "Glob",
    "Grep",
    "Skill",
    "ToolSearch",
    "MemoryRead",
    "MemorySave",
    "MemoryDelete",
    "HistorySearch",
    "HistoryRead",
    "SelfChange",
    "SkillSave",
    "LearnedUndo",
];

/// Where the character stands in the agent's folder.
pub const SELF: &str = "SELF.md";
/// The traits that stay for good, and what the two did together.
pub const KEEP: &str = "learned/keep.md";
pub const TOGETHER: &str = "learned/together.md";
const SKILLS: &str = "learned/skills";

pub fn skill_file(name: &str) -> String {
    format!("{SKILLS}/{name}/SKILL.md")
}

/// The learned skills among these files, by name.
pub fn skills(files: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let name = |f: &str| Some(f.strip_prefix(SKILLS)?.strip_prefix('/')?.strip_suffix("/SKILL.md")?.to_string());
    files.iter().filter_map(|(f, t)| Some((name(f)?, t.clone()))).collect()
}

/// Whether a file in the agent's folder holds what the agent learned. The journal has the user's words as evidence, and the
/// rest is counted by the harness.
pub fn is_learned(file: &str) -> bool {
    file == SELF || (file.starts_with("learned/") && file.ends_with(".md")) || file == "learned/drafts.json"
}

/// Lets the agent have been different on earlier days, the oldest first. The last one is what it is now.
pub fn earlier_selves(folder: &Path, versions: &[(u64, &str)]) -> Res<()> {
    use misan_plugin_growth::learned::{seconds, By, Change};
    let now = std::time::SystemTime::now();
    let mut journal = String::new();
    for (i, (days, text)) in versions.iter().enumerate() {
        let then = now - std::time::Duration::from_secs(days * 86_400);
        let change = Change {
            id: i as u64 + 1,
            at: seconds(then),
            when: misan_harness::layers::clock(then, crate::world::UTC_OFFSET),
            by: By::TidyUp,
            file: SELF.into(),
            after: Some(text.to_string()),
            reason: "Worked in what I noticed in our conversations.".into(),
            evidence: String::new(),
            session: format!("earlier-{i}"),
            others: false,
            batch: None,
            undoes: None,
            draft: None,
        };
        journal += &serde_json::to_string(&change).map_err(at("The journal"))?;
        journal.push('\n');
    }
    std::fs::create_dir_all(folder.join("learned")).map_err(at("The agent's folder"))?;
    std::fs::write(folder.join("learned/journal.jsonl"), journal).map_err(at("The journal"))?;
    // The agent and the user know of these, so they are no news.
    std::fs::write(folder.join("learned/told.json"), format!("{{\"last\": {}}}", versions.len())).map_err(at("The journal"))?;
    let last = versions.last().map(|(_, t)| *t).unwrap_or_default();
    std::fs::write(folder.join(SELF), last).map_err(at("The character"))
}

/// What happens after a conversation in this build: the review, and the tidy-up if it is due. Without them, nothing.
pub async fn after_talk(world: &World, session: &str) -> Res<()> {
    if REVIEWS {
        review(world, session).await?;
        tidy(world).await?;
    }
    Ok(())
}

/// Goes over a saved conversation.
#[cfg(feature = "review")]
pub async fn review(world: &World, session: &str) -> Res<()> {
    let (growth, how) = (growth(world.parts), reviews(world));
    let work = misan_plugin_growth::review(world.config(world.model.clone())?, &growth, session, &how);
    note(world, "review", tokio::time::timeout(world.answer, work).await)
}

/// Works what the agent noticed into its character, if that is due.
#[cfg(feature = "review")]
async fn tidy(world: &World) -> Res<()> {
    let (growth, how, now) = (growth(world.parts), reviews(world), std::time::SystemTime::now());
    let agents = world.agent().parent().map(Path::to_path_buf).unwrap_or_default();
    if misan_plugin_growth::tidy_due(&world.store()?, &agents, NAME, &growth, &how, now).is_none() {
        return Ok(());
    }
    let work = misan_plugin_growth::tidy_up(world.config(world.model.clone())?, &growth, &how);
    note(world, "tidy-up", tokio::time::timeout(world.answer, work).await)
}

/// What a model changes counts at once unless the run asks for drafts, since those would only show that they wait.
#[cfg(feature = "review")]
fn reviews(world: &World) -> misan_plugin_growth::Reviews {
    misan_plugin_growth::Reviews { passed: !world.drafts, ..Default::default() }
}

/// Writes down how it went. If the model did not get it done, that counts against it, while a server that does not work or
/// does not take the requests stops the run.
#[cfg(feature = "review")]
fn note(
    world: &World,
    what: &str,
    ended: Result<Result<misan_plugin_growth::Done, misan_plugin_growth::Failed>, tokio::time::error::Elapsed>,
) -> Res<()> {
    let text = match ended {
        Ok(Ok(d)) => serde_json::json!({what: d.said, "tokens": d.tokens, "changes": d.changes}),
        Ok(Err(e)) if e.is_passing || world.model.refused().is_some() => return Err(e.why),
        Ok(Err(e)) => serde_json::json!({what: null, "failed": e.why}),
        Err(_) => serde_json::json!({what: null, "failed": "It took too long."}),
    };
    world.log.write(text);
    Ok(())
}

#[cfg(not(feature = "review"))]
pub async fn review(_: &World, _: &str) -> Res<()> {
    Err(NO_REVIEW.into())
}

#[cfg(not(feature = "review"))]
async fn tidy(_: &World) -> Res<()> {
    Err(NO_REVIEW.into())
}
