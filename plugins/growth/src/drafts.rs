//! Changes by a model that has not shown yet that it judges well. They wait until such a model or the user agrees.

use crate::learned::Learned;
use crate::Here;
use misan_harness::guard::Job;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Draft {
    pub id: u64,
    /// For `SkillSave`, otherwise for `SelfChange`.
    pub skill: bool,
    pub input: Value,
    /// Already checked against the conversation.
    pub evidence: String,
    pub session: String,
    /// The conversations that a tidy-up took it from. Without this, it is from the session itself.
    #[serde(default)]
    pub rests_on: Option<Vec<String>>,
    pub others: bool,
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

    /// The conversations whose words it holds.
    pub fn sessions(&self) -> Vec<&str> {
        self.rests_on.as_ref().map_or(vec![self.session.as_str()], |all| all.iter().map(String::as_str).collect())
    }

    /// For the user and the agent.
    pub fn says(&self) -> String {
        let careful = if self.others { " Careful: that conversation had read text by others before." } else { "" };
        let words = misan_harness::tools::cut(&crate::topics::line(&self.words()), 300).to_string();
        format!("Draft {}, because of {}:{careful} {words}", self.id, self.evidence)
    }

    /// All its texts, for the guard.
    pub fn words(&self) -> String {
        let texts = self.input.as_object().into_iter().flatten().filter_map(|(_, v)| v.as_str());
        texts.collect::<Vec<_>>().join("\n")
    }
}

pub fn of(learned: &Learned) -> Vec<Draft> {
    learned.kept::<Drafts>(FILE).all
}

/// Those of the parts that are on.
pub fn waiting(here: &Here) -> Vec<Draft> {
    of(&here.learned).into_iter().filter(|d| d.is_on(here.character, here.skills)).collect()
}

pub fn get(here: &Here, id: u64) -> Result<Draft, String> {
    waiting(here).into_iter().find(|d| d.id == id).ok_or_else(|| format!("There is no draft {id}."))
}

pub fn add(here: &Here, skill: bool, job: &Job, evidence: &str, rests_on: Option<Vec<String>>, others: bool) -> Result<String, String> {
    here.learned.keep(FILE, |d: &mut Drafts| {
        if d.all.iter().any(|o| o.input == *job.input()) {
            return Err("This draft is there already.".to_string());
        }
        if d.all.len() >= MOST {
            return Err("Too many drafts are waiting. Leave this one out.".into());
        }
        d.last += 1;
        let id = d.last;
        d.all.push(Draft { id, skill, input: job.input().clone(), evidence: evidence.into(), session: here.session.clone(), rests_on, others });
        Ok(format!("Kept as draft {id}. It takes effect once a stronger model or the user agrees."))
    })?
}

pub fn remove(here: &Here, id: u64) {
    let _ = here.learned.keep(FILE, |d: &mut Drafts| d.all.retain(|d| d.id != id));
}
