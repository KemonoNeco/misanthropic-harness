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
    /// All its texts, for the guard.
    pub fn words(&self) -> String {
        let texts = self.input.as_object().into_iter().flatten().filter_map(|(_, v)| v.as_str());
        texts.collect::<Vec<_>>().join("\n")
    }
}

pub fn of(learned: &Learned) -> Vec<Draft> {
    learned.kept::<Drafts>(FILE).all
}

pub fn get(here: &Here, id: u64) -> Result<Draft, String> {
    of(&here.learned).into_iter().find(|d| d.id == id).ok_or_else(|| format!("There is no draft {id}."))
}

pub fn add(here: &Here, skill: bool, job: &Job, evidence: &str, others: bool) -> Result<String, String> {
    here.learned.keep(FILE, |d: &mut Drafts| {
        if d.all.iter().any(|o| o.input == *job.input()) {
            return Err("This draft is there already.".to_string());
        }
        if d.all.len() >= MOST {
            return Err("Too many drafts are waiting. Leave this one out.".into());
        }
        d.last += 1;
        let id = d.last;
        d.all.push(Draft { id, skill, input: job.input().clone(), evidence: evidence.into(), session: here.session.clone(), others });
        Ok(format!("Kept as draft {id}. It takes effect once a stronger model or the user agrees."))
    })?
}

pub fn remove(here: &Here, id: u64) {
    let _ = here.learned.keep(FILE, |d: &mut Drafts| d.all.retain(|d| d.id != id));
}
