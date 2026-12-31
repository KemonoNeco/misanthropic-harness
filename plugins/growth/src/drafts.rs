//! Changes by a model that has not shown yet that it judges well. They wait until such a model or the user agrees.

use crate::learned::Learned;
use crate::review::may_see;
use crate::Here;
use misan_harness::guard::Job;
use misan_harness::secrets::has_secret;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Draft {
    pub id: u64,
    /// For `SkillSave`, otherwise for `SelfChange`.
    pub skill: bool,
    pub input: Value,
    /// Already checked against the conversation.
    pub evidence: String,
    pub session: String,
    /// The project folders of all conversations that the model had before it. If it is not known where one was, it is empty.
    #[serde(default)]
    pub projects: Option<Vec<String>>,
    pub others: bool,
    /// The labels of where it was learned.
    #[serde(default)]
    pub places: Vec<String>,
}

/// All of them, and the last number that was given out.
#[derive(Default, Deserialize, Serialize)]
struct Drafts {
    last: u64,
    all: Vec<Draft>,
}

const FILE: &str = "drafts";
/// More than this would only pile up.
const MOST: usize = 50;

impl Draft {
    /// Whether what it changes is switched on.
    pub fn is_on(&self, character: bool, skills: bool) -> bool {
        if self.skill || self.input["what"] == "note" { skills } else { character }
    }

    /// Whether a model that may see only these folders, or all without any, may read it.
    pub fn may_go_to(&self, folders: &Option<Vec<PathBuf>>) -> bool {
        folders.is_none() || self.projects.as_ref().is_some_and(|all| all.iter().all(|p| may_see(folders, p)))
    }

    /// What it does besides writing its text, which nobody could tell from that.
    fn puts_away(&self, learned: Option<&Learned>) -> Option<String> {
        let is_there = |file: String| learned.is_some_and(|l| l.read(&file).is_some());
        let name = self.input["name"].as_str().unwrap_or_default();
        let is_empty = self.input["text"].as_str().is_none_or(|t| t.trim().is_empty());
        let joins = self.input["joins"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|n| *n != name);
        let joins: Vec<_> = joins.map(|n| format!("\"{n}\"")).collect();
        match self.input["what"].as_str() {
            _ if self.skill && self.input["retire"] == true => Some(format!("puts away the skill \"{name}\"")),
            _ if self.skill && !joins.is_empty() => {
                let also = if is_there(crate::skills::file(name)) { format!(", and replaces the skill \"{name}\" that is there") } else { String::new() };
                Some(format!("puts away the skills {}, which this one replaces{also}", joins.join(", ")))
            }
            _ if self.skill && is_there(crate::skills::file(name)) => Some(format!("replaces the skill \"{name}\" that is there")),
            Some("note") if is_empty => Some(format!("puts away the note \"{name}\"")),
            Some("note") if is_there(crate::voice::note_file(name)) => Some(format!("replaces the note \"{name}\" that is there")),
            _ => None,
        }
    }

    /// For the user and the agent, with all that it would write and put away.
    pub fn says(&self, learned: &Learned) -> String {
        self.says_up_to(learned, usize::MAX)
    }

    /// The same with at most so many bytes of its text. What it puts away is always told.
    fn says_up_to(&self, learned: &Learned, most: usize) -> String {
        let careful = if self.others { " Careful: that conversation had read text by others before." } else { "" };
        let get = |name: &str| self.input[name].as_str().map(|t| crate::topics::line(t).to_string()).filter(|t| !t.is_empty());
        let kind = match self.input["what"].as_str() {
            _ if self.skill => "a skill",
            Some("note") => "a note",
            Some("self") => "for its character",
            _ => "to keep",
        };
        let name = get("name").map(|n| format!(" \"{n}\"")).unwrap_or_default();
        let puts_away = self.puts_away(Some(learned)).map(|t| format!(" {t}. It is")).unwrap_or(",".into());
        let old = if get("new").is_some() { "in place of: " } else { "takes out: " };
        let parts = [
            ("", "description"), ("when: ", "when"), ("steps: ", "steps"), ("what you corrected: ", "corrected"), ("check: ", "check"),
            ("", "new"), ("", "text"), (old, "old"), ("reason: ", "reason"),
        ];
        let texts: Vec<_> = parts.iter().filter_map(|(label, field)| Some(format!("{label}{}", get(field)?))).collect();
        let says = if texts.is_empty() { crate::topics::line(&self.words()).to_string() } else { texts.join(" | ") };
        let shown = misan_harness::tools::cut(&says, most);
        let more = says.len() - shown.len();
        let more = if more > 0 { format!(" [{more} more bytes, which LearnedUndo shows. Read them before you ask the user]") } else { String::new() };
        // What it puts away stands before the quote, since a program may cut what is long.
        format!("Draft {}{puts_away} {kind}{name}, because of {}:{careful} {shown}{more}", self.id, self.evidence)
    }

    /// All its texts and what it puts away, for the guard and the tidy-up.
    pub fn words(&self) -> String {
        let texts = self.input.as_object().into_iter().flatten().filter_map(|(_, v)| v.as_str().map(String::from));
        self.puts_away(None).map(|t| format!("It {t}.")).into_iter().chain(texts).collect::<Vec<_>>().join("\n")
    }
}

pub fn of(learned: &Learned) -> Vec<Draft> {
    learned.kept::<Drafts>(FILE).all
}

/// Those of the parts that are on.
pub fn waiting(here: &Here) -> Vec<Draft> {
    of(&here.learned).into_iter().filter(|d| d.is_on(here.character, here.skills)).collect()
}

/// What the agent reads of these drafts, with at most so many bytes of each text. Those from folders that its model may not see are only counted.
pub fn list(here: &Here, all: &[Draft], most: usize, bytes: usize) -> String {
    let (shown, hidden): (Vec<_>, Vec<_>) = all.iter().partition(|d| d.may_go_to(&here.folders));
    let mut text: String = shown.iter().take(most).map(|d| format!("\n- {}", d.says_up_to(&here.learned, bytes))).collect();
    if shown.len() > most {
        text += &format!("\n[and {} more, which LearnedUndo lists]", shown.len() - most);
    }
    if !hidden.is_empty() {
        let ids: Vec<_> = hidden.iter().map(|d| d.id.to_string()).collect();
        text += &format!("\n- Draft {}: from a folder that is not cleared for your model, so you don't see the text", ids.join(", "));
    }
    text
}

pub fn get(here: &Here, id: u64) -> Result<Draft, String> {
    waiting(here).into_iter().find(|d| d.id == id).ok_or_else(|| format!("There is no draft {id}."))
}

/// All strings in the arguments of a call.
fn strings(input: &Value) -> Vec<&str> {
    match input {
        Value::String(t) => vec![t],
        Value::Array(all) => all.iter().flat_map(strings).collect(),
        Value::Object(all) => all.values().flat_map(strings).collect(),
        _ => vec![],
    }
}

/// Refuses a call with a key in it. Every part of it can get into a draft, the window and the next prompt, also a wrong one.
pub fn has_no_key(input: &Value) -> Result<(), String> {
    if strings(input).iter().any(|t| has_secret(t)) {
        return Err("This holds a key or password, and those are not kept in what you write about yourself. Leave it out.".into());
    }
    Ok(())
}

/// Only what the draft needs to take effect. What it rests on is in the evidence.
fn needed(skill: bool, input: &Value) -> Value {
    let names: &[&str] = match input["what"].as_str() {
        _ if skill && input["retire"] == true => &["name", "retire", "reason"],
        _ if skill => &["name", "description", "when", "steps", "corrected", "check", "joins", "reason"],
        Some("self") => &["what", "old", "new", "topics", "reason"],
        _ => &["what", "name", "text", "reason"],
    };
    input.as_object().into_iter().flatten().filter(|(k, _)| names.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect()
}

pub fn add(here: &Here, skill: bool, job: &Job, evidence: &str, others: bool) -> Result<String, String> {
    let input = needed(skill, job.input());
    here.learned.keep(FILE, |d: &mut Drafts| {
        if d.all.iter().any(|o| o.input == input) {
            return Err("This draft is there already.".to_string());
        }
        if d.all.len() >= MOST {
            return Err("Too many drafts are waiting. Leave this one out.".into());
        }
        d.last += 1;
        let id = d.last;
        d.all.push(Draft { id, skill, input, evidence: evidence.into(), session: here.session.clone(), projects: here.mode.projects(), others, places: here.places() });
        Ok(format!("Kept as draft {id}. It takes effect once a stronger model or the user agrees."))
    })?
}

pub fn remove(here: &Here, id: u64) {
    let _ = here.learned.keep(FILE, |d: &mut Drafts| d.all.retain(|d| d.id != id));
}
