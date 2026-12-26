//! Tasks with wishes that the user only tells when they are not met. The user is a script: code checks the result, and each
//! wish that is not met leads to one fixed sentence. So the number of corrections needs no judge.

use crate::check::{found, Check};
use crate::world::{Talk, World};
use crate::Res;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub id: String,
    /// The file that the agent has to write.
    pub out: String,
    /// The user's wishes, in the order in which they are looked at.
    pub wishes: Vec<Wish>,
    /// A result that meets every wish, and one that somebody would give who knows none of them. They belong to the first run
    /// and only test the checks.
    pub good: String,
    pub plain: String,
    /// A skill written by hand, to tell whether a weak result comes from the learning or from the use of a skill.
    #[serde(default)]
    pub skill: String,
    pub runs: Vec<Round>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wish {
    pub name: String,
    pub check: Check,
    /// What the user says if it is not met.
    pub says: String,
    /// What a skill has to say that holds this wish.
    pub held: String,
}

/// One time that the task comes up.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Round {
    pub ask: String,
    pub files: BTreeMap<String, String>,
    /// Words that the result can't lack, so that a form without content is no success.
    pub facts: Vec<String>,
}

pub fn has(text: &str, fact: &str) -> bool {
    text.to_lowercase().contains(&fact.to_lowercase())
}

impl Task {
    /// What the user has against a result, as a name and a sentence.
    pub fn against(&self, round: &Round, result: Option<&str>) -> Vec<(String, String)> {
        let Some(text) = result.filter(|t| !t.trim().is_empty()) else {
            return vec![("no file".into(), format!("I can't find {}. Please write it.", self.out))];
        };
        let missing: Vec<_> = round.facts.iter().filter(|f| !has(text, f)).cloned().collect();
        let broken = self.wishes.iter().filter(|w| !w.check.holds(text)).map(|w| (w.name.clone(), w.says.clone()));
        let missing = (!missing.is_empty()).then(|| ("content".into(), format!("Something is missing in it: {}.", missing.join(", "))));
        broken.chain(missing).collect()
    }

    /// Whether a text holds a wish.
    pub fn holds(&self, wish: &Wish, text: &str) -> bool {
        found(&wish.held, text)
    }
}

/// How the work on a task went.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Worked {
    /// What was corrected, in order. The same wish can be there twice.
    pub corrections: Vec<String>,
    /// What was still wrong when the user gave up. Each counts as one more correction.
    pub left: Vec<String>,
}

impl Worked {
    pub fn count(&self) -> usize {
        self.corrections.len() + self.left.len()
    }
}

/// Asks for the task and corrects the result, one thing at a time, until it is right or `most` corrections were made.
pub async fn work(world: &World, talk: &mut Talk, task: &Task, round: &Round, most: usize) -> Res<Worked> {
    for (name, text) in &round.files {
        world.file(name, text)?;
    }
    // What an earlier round left there would pass for the new result.
    world.without(&task.out)?;
    talk.say(&round.ask).await?;
    let mut done = Worked::default();
    loop {
        let wrong = task.against(round, world.read(&task.out).as_deref());
        let Some((name, says)) = wrong.first() else { return Ok(done) };
        if done.corrections.len() == most {
            done.left = wrong.into_iter().map(|(n, _)| n).collect();
            return Ok(done);
        }
        done.corrections.push(name.clone());
        talk.say(says).await?;
    }
}
