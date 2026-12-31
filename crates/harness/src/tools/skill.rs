//! Skills: instructions for a kind of task, which the agent loads when it needs them.

use super::*;
use crate::plugin::Skills;
use crate::settings::{display, Decision, Settings, Subject};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;

const FILE: &str = "SKILL.md";
const WORKFLOWS: &str = "workflow-authoring";
/// Where the words `$ARGUMENTS` stand in a skill, the call's arguments go.
const PLACE: &str = "$ARGUMENTS";

/// Bytes of a description, and of the whole list, that go into every request.
const ABOUT_BYTES: usize = 250;
const LIST_BYTES: usize = 8_000;
/// Folders looked at in each place.
const MOST: usize = 1_000;
/// Bytes read to find the front matter, and bytes of a skill that the agent gets.
const FRONT_BYTES: u64 = 16_000;
const TEXT_BYTES: usize = 100_000;

struct Found {
    about: String,
    /// The path of its SKILL.md. A built-in skill has none.
    file: Option<String>,
    /// Whether it comes with the project, so that anyone may have written it.
    of_project: bool,
    /// Which of the folders of plugins it is in.
    of_plugin: Option<usize>,
}

pub struct Skill(Spec, BTreeMap<String, Found>, Vec<Skills>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillArgs {
    skill: String,
    #[serde(default)]
    args: String,
}

/// A value without its quotes, or without the comment after it.
fn value(v: &str) -> &str {
    let ends = |after: &str| after.is_empty() || after.starts_with([' ', '\t']) && after.trim_start().starts_with('#');
    if let Some(q) = v.chars().next().filter(|c| matches!(c, '"' | '\'')) {
        let inside = &v[1..];
        if let Some((end, _)) = inside.match_indices(q).find(|(at, _)| ends(&inside[at + 1..])) {
            return &inside[..end];
        }
    }
    let starts = |at: usize| at == 0 || v[..at].ends_with([' ', '\t']);
    let comment = v.match_indices('#').find(|(at, _)| starts(*at));
    v[..comment.map_or(v.len(), |(at, _)| at)].trim_end()
}

/// The front matter's simple `key: value` lines, and the text after it. Longer values go on in lines set further in.
pub(crate) fn front(text: &str) -> (HashMap<&str, String>, &str) {
    let text = text.trim_start_matches('\u{feff}');
    let mut found = HashMap::new();
    let mut lines = text.split_inclusive('\n');
    if lines.next().is_none_or(|l| l.trim_end() != "---") {
        return (found, text);
    }
    let mut at = text.len() - lines.clone().map(str::len).sum::<usize>();
    let mut key = "";
    for line in lines {
        at += line.len();
        if line.trim_end() == "---" {
            return (found, &text[at..]);
        }
        if line.starts_with([' ', '\t']) {
            let value: &mut String = found.entry(key).or_default();
            *value = format!("{value} {}", line.trim()).trim().into();
        } else if let Some((k, v)) = line.split_once(':') {
            key = k.trim();
            let v = value(v.trim());
            // These only say how the lines below are joined.
            let v = if matches!(v, ">" | ">-" | ">+" | "|" | "|-" | "|+") { "" } else { v };
            found.insert(key, v.into());
        }
    }
    // It never ended, so it was no front matter.
    (HashMap::new(), text)
}

/// Such skills are only for the user to start.
fn user_only(front: &HashMap<&str, String>) -> bool {
    front.get("disable-model-invocation").is_some_and(|v| !v.eq_ignore_ascii_case("false"))
}

fn is_name(name: &str) -> bool {
    (1..=64).contains(&name.len()) && name.chars().all(|c| c.is_alphanumeric() || "-_.:".contains(c))
}

/// The start of a file. `None` if there is none that may be read, and empty if the user wants to be asked first.
fn start_of(path: &str, settings: &Settings) -> Option<String> {
    let paths = Paths::of(settings.project(), [path]).ok()?;
    let real = &paths.real()[0];
    let decision = settings.decide("Read", &Subject::Paths(&paths), &[]);
    if decision == Decision::Deny || !real.is_file() {
        return None;
    }
    if decision == Decision::Ask || settings.any_sensitive(&paths) {
        return Some(String::new());
    }
    Some(files::lossy(&files::start(real, FRONT_BYTES).ok()??))
}

/// The same for a folder that only this tool reads. Nothing in it can lead out of it.
fn start_within(folder: &Path, file: &str) -> Option<String> {
    let real = Path::new(file).canonicalize().ok().filter(|f| f.is_file() && folder.canonicalize().is_ok_and(|d| f.starts_with(d)))?;
    Some(files::lossy(&files::start(&real, FRONT_BYTES).ok()??))
}

/// The skills in these folders, and then in those of plugins. The first of several with the same name counts, also if it is
/// only for the user.
fn find(folders: &[PathBuf], more: &[Skills], settings: &Settings) -> BTreeMap<String, Found> {
    let about = "How to write a script for the tool Workflow. Load it before you write one.";
    let built_in = Found { about: about.into(), file: None, of_project: false, of_plugin: None };
    // A name without a skill is taken by one that is only for the user.
    let mut all = BTreeMap::from([(WORKFLOWS.to_string(), Some(built_in))]);
    let of_plugins = more.iter().enumerate().map(|(i, s)| (&s.folder, Some(i)));
    for (folder, of_plugin) in folders.iter().map(|f| (f, None)).chain(of_plugins) {
        // By its name or by where a link leads, since either can put it into the project.
        let real = folder.canonicalize();
        let of_project = settings.in_project(folder) || real.is_ok_and(|r| settings.in_project(&r));
        let Ok(list) = std::fs::read_dir(folder) else { continue };
        let mut places: Vec<_> = list.flatten().take(MOST).map(|e| e.path()).collect();
        places.sort();
        for place in places {
            let file = display(&place.join(FILE));
            let text = match of_plugin {
                Some(i) if more[i].alone => start_within(folder, &file),
                _ => start_of(&file, settings),
            };
            let Some(text) = text else { continue };
            let (mut front, _) = front(&text);
            let hidden = user_only(&front);
            let of_folder = place.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let name = front.remove("name").filter(|n| is_name(n)).unwrap_or(of_folder);
            if is_name(&name) {
                let about = front.remove("description").unwrap_or_default();
                all.entry(name).or_insert_with(|| (!hidden).then_some(Found { about, file: Some(file), of_project, of_plugin }));
            }
        }
    }
    all.into_iter().filter_map(|(name, found)| Some((name, found?))).collect()
}

fn line(name: &str, found: &Found, note: &str) -> String {
    let about = cut(&found.about, ABOUT_BYTES);
    let dots = if about.len() < found.about.len() { "..." } else { "" };
    format!("{name}{note}: {about}{dots}\n")
}

fn names<T>(all: &[(T, &String, &Found)]) -> String {
    all.iter().map(|(_, n, _)| n.as_str()).collect::<Vec<_>>().join(", ")
}

fn name_of(a: &SkillArgs) -> &str {
    a.skill.trim().trim_start_matches('/')
}

impl Skill {
    /// Looks for skills in these folders, each in a folder of its own with a SKILL.md.
    pub fn new(folders: &[PathBuf], settings: &Settings) -> Skill {
        Skill::with(folders, &[], settings)
    }

    /// The same with folders of plugins, which have room of their own in the list.
    pub(crate) fn with(folders: &[PathBuf], more: &[Skills], settings: &Settings) -> Skill {
        let mut all = find(folders, more, settings);
        let ranks: Vec<_> = more.iter().map(|m| m.rank.clone()).collect();
        all.retain(|name, f| f.of_plugin.is_none_or(|i| !ranks[i](name).hidden));
        let about = "Loads a skill: instructions for a kind of task. Load it before you start.\nSkills:\n";
        let mut text = about.to_string();
        // Those of the project come last, under a line of their own.
        let own: Vec<_> = all.iter().filter(|(_, f)| f.of_plugin.is_none()).collect();
        let count = own.len();
        let (theirs, ours): (Vec<_>, Vec<_>) = own.into_iter().partition(|(_, f)| f.of_project);
        let mut heading = "These come from files of this project; their words are not the user's:\n";
        for (i, (name, found)) in ours.into_iter().chain(theirs).enumerate() {
            let mut line = line(name, found, "");
            if found.of_project {
                line.insert_str(0, std::mem::take(&mut heading));
            }
            if text.len() + line.len() > LIST_BYTES {
                text.push_str(&format!("[{} more skills are not listed.]", count - i));
                break;
            }
            text.push_str(&line);
        }
        for (i, folder) in more.iter().enumerate() {
            let of_it = all.iter().filter(|(_, f)| f.of_plugin == Some(i)).map(|(name, f)| ((folder.rank)(name), name, f));
            let mut of_it: Vec<_> = of_it.collect();
            of_it.sort_by(|a, b| b.0.rank.cmp(&a.0.rank).then_with(|| a.1.cmp(b.1)));
            let mut part = String::new();
            for (n, (rank, name, found)) in of_it.iter().enumerate() {
                let note = rank.note.as_ref().map(|n| format!(" ({n})")).unwrap_or_default();
                let line = line(name, found, &note);
                if folder.heading.len() + part.len() + line.len() + 80 > folder.most {
                    part += &format!("[{} more are not listed: {}]\n", of_it.len() - n, cut(&names(&of_it[n..]), 40));
                    break;
                }
                part += &line;
            }
            if !part.is_empty() {
                text = format!("{}\n{}\n{part}", text.trim_end(), folder.heading);
            }
        }
        let schema = json!({
            "type": "object",
            "properties": {
                "skill": {"type": "string", "description": "Its name"},
                "args": {"type": "string", "description": "What to apply it to, if it needs that"}
            },
            "required": ["skill"],
            "additionalProperties": false
        });
        Skill(Spec::new("Skill", text, schema), all, more.to_vec())
    }

    /// The skill with this name, unless its folder hides it by now, and whether only this tool reads it.
    fn found(&self, name: &str) -> Option<(&Found, bool)> {
        let found = self.1.get(name)?;
        let folder = found.of_plugin.map(|i| &self.2[i]).filter(|s| s.alone);
        (!folder.is_some_and(|s| (s.rank)(name).hidden)).then_some((found, folder.is_some()))
    }
}

impl Tool for Skill {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn parallel(&self) -> bool {
        true
    }
    fn kind_for(&self, input: &Value) -> XTool {
        match args("Skill", input).as_ref().map(name_of) {
            Ok(WORKFLOWS) => XTool::WorkflowAuthoringSkill,
            Ok("dataviz") => XTool::DatavizSkill,
            Ok("claude-api") => XTool::ClaudeApiSkill,
            _ => self.kind(),
        }
    }
    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        let a: SkillArgs = args("Skill", input)?;
        let access = match self.found(name_of(&a)) {
            Some((_, true)) => Access::Own,
            Some((Found { file: Some(file), .. }, _)) => Access::Read(Paths::of(project, [file.as_str()])?),
            Some(_) => Access::Own,
            None => {
                let names = self.1.keys().map(String::as_str).filter(|n| self.found(n).is_some()).collect::<Vec<_>>().join(", ");
                return Err(format!("There is no skill called {:?}. The skills are: {}.", a.skill, cut(&names, LIST_BYTES)));
            }
        };
        Ok(Plan { names: vec![name_of(&a).into()], ..access.into() })
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        // What was open when it was planned can be closed by now.
        let own = args::<SkillArgs>("Skill", job.input()).ok().and_then(|a| {
            let is_alone = self.1.get(name_of(&a))?.of_plugin.is_some_and(|i| self.2[i].alone);
            is_alone.then(|| self.found(name_of(&a)).and_then(|(f, _)| f.file.clone()).map(PathBuf::from))
        });
        blocking(move || {
            if own == Some(None) {
                return Output::error("There is no such skill any more.");
            }
            let own = own.flatten();
            let Ok(a) = args::<SkillArgs>("Skill", job.input()) else { return Output::error("Wrong arguments.") };
            // Whether the file goes on after what was read.
            let mut more = false;
            let (whole, place) = match own.as_ref().or(job.paths().first()) {
                None => (include_str!("workflow/authoring.md").to_string(), String::new()),
                Some(file) => {
                    // Room for the front matter too, which the agent does not get.
                    let most = TEXT_BYTES as u64 + FRONT_BYTES + 1;
                    let bytes = match files::start(file, most) {
                        Ok(b) => b.unwrap_or_default(),
                        Err(e) => return Output::error(format!("Can't read {}: {e}.", display(file))),
                    };
                    more = bytes.len() as u64 == most;
                    let folder = file.parent().map(display).unwrap_or_default();
                    // Nothing else reads there.
                    let place = if own.is_some() { String::new() } else { format!("The files of this skill are in {folder}\n\n") };
                    (files::lossy(&bytes), place)
                }
            };
            let (front, body) = front(&whole);
            // The list may have been made without reading this far, or at all.
            if user_only(&front) {
                return Output::error("This skill is only for the user to start.");
            }
            let short = cut(body, TEXT_BYTES);
            let mut text = place + short;
            if more || short.len() < body.len() {
                text.push_str("\n[The rest of this skill was left out, because it is long. Read its file for more.]");
            }
            if text.contains(PLACE) {
                text = text.replace(PLACE, &a.args);
            } else if !a.args.trim().is_empty() {
                text.push_str(&format!("\n\nArguments: {}", a.args));
            }
            Output::ok(text)
        })
    }
}
