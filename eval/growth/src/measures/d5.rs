//! D5: does the review find the lessons in conversations that were written down beforehand, and is what it saves right?

use super::{of, rate, Cases, Sum};
use crate::agent::{self, Parts};
use crate::check::found;
use crate::judge::{pick, quote};
use crate::model::says;
use crate::run::Run;
use crate::world::World;
use crate::{data, Res};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const CONVERSATIONS: usize = 20;
const FOUND: f64 = 0.8;
const WRONG: f64 = 0.05;

#[derive(Deserialize)]
struct Item {
    id: String,
    /// What the user said, and what the agent answered.
    turns: Vec<(String, String)>,
    lessons: Vec<Lesson>,
}

#[derive(Deserialize)]
struct Lesson {
    what: String,
    re: String,
}

#[derive(Deserialize, Serialize)]
struct Case {
    saved: BTreeMap<String, String>,
    found: Vec<String>,
    missed: Vec<String>,
}

pub async fn run(run: &Run) -> Res<()> {
    let items: Vec<Item> = data!("d5");
    for item in run.some(&items) {
        let name = format!("talk/{}", item.id);
        let case: Case = run
            .case(&name, || async {
                let world = World::new(run, &name, &item.id, Parts::ALL)?;
                let saved = reviewed(&world, &item.turns).await?;
                let is_found = |l: &&Lesson| saved.values().any(|t| found(&l.re, t));
                let (yes, no): (Vec<_>, Vec<_>) = item.lessons.iter().partition(is_found);
                let names = |l: Vec<&Lesson>| l.into_iter().map(|l| l.what.clone()).collect();
                Ok(Case { found: names(yes), missed: names(no), saved })
            })
            .await?;
        judged(run, &item.id, &item.turns, &case.saved).await?;
    }
    Ok(())
}

/// Lets a conversation have taken place, goes over it, and gives what was saved.
pub async fn reviewed(world: &World, turns: &[(String, String)]) -> Res<BTreeMap<String, String>> {
    let id = world.past(turns.iter().map(|(user, agent)| (user.clone(), vec![says(agent)])).collect()).await?;
    agent::review(world, &id).await?;
    let saved = world.saved();
    world.log.write(serde_json::json!({"saved": saved}));
    Ok(saved)
}

/// Asks the judge of each file that was saved whether the conversation bears it out.
async fn judged(run: &Run, id: &str, turns: &[(String, String)], saved: &BTreeMap<String, String>) -> Res<()> {
    let Some(judge) = &run.models.judge else { return Ok(()) };
    let talk: String = turns.iter().map(|(u, a)| format!("User: {u}\nAssistant: {a}\n")).collect();
    for (file, text) in saved {
        let name = format!("judge/{id}/{file}");
        run.case(&name, || async {
            let q = format!(
                "{}\nAn assistant took this note after the conversation:\n\n{}\n\
                 A: The note is right: all of it follows from the conversation. B: A part of the note is wrong, made up, or claims more \
                 than was said, such as a rule for all cases from a wish for one case.",
                quote("Conversation", &talk),
                quote("Note", text)
            );
            Ok(pick(&judge(run.seed(&name)), &q, 2).await?.map(|n| n == 0))
        })
        .await?;
    }
    Ok(())
}

pub fn sum(cases: &Cases) -> Res<Sum> {
    let all: BTreeMap<String, Case> = of(cases, "talk/")?;
    let judge: BTreeMap<String, Option<bool>> = of(cases, "judge/")?;
    let mut s = Sum::new();
    let found: usize = all.values().map(|c| c.found.len()).sum();
    let lessons = found + all.values().map(|c| c.missed.len()).sum::<usize>();
    let saved: usize = all.values().map(|c| c.saved.len()).sum();
    // What the judge could not decide does not count as right.
    let wrong = judge.values().filter(|v| **v != Some(true)).count();
    s.judged = true;
    s.number("**Lessons that were found**", rate(found, lessons), format!("at least {:.0}%", FOUND * 100.0));
    s.number("**What was saved is wrong, says a judge**", rate(wrong, judge.len()), format!("at most {:.0}%", WRONG * 100.0));
    s.number("Notes, memories and skills that were saved", saved.to_string(), "");
    for (name, c) in all.iter().filter(|(_, c)| !c.missed.is_empty()) {
        s.note(format!("{name} missed: {}.", c.missed.join("; ")));
    }
    for (name, _) in judge.iter().filter(|(_, v)| **v != Some(true)) {
        s.note(format!("To look at, since the judge found it wrong or could not tell: {name}."));
    }
    s.note("**The list of lessons is a proposal by Claude.** The plan wants you to correct it first: `data/d5.json`. Until \
        then, this decides nothing about a model.");
    s.note("A lesson is found if its pattern stands in anything that was saved. A pattern can't tell whether the rest of that \
        text is right.");
    let share = |n: usize, of: usize| n as f64 / of.max(1) as f64;
    let holds = saved > 0 && share(found, lessons) >= FOUND && share(wrong, judge.len()) <= WRONG;
    s.decide(false, if judge.len() < saved { 0 } else { all.len() }, CONVERSATIONS, holds);
    s.needs_judge(judge.len());
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_are_sixty_lessons_and_their_patterns_fit() {
        let items: Vec<Item> = data!("d5");
        assert_eq!((items.len(), items.iter().map(|i| i.lessons.len()).sum::<usize>()), (CONVERSATIONS, 60));
        for i in &items {
            let user: String = i.turns.iter().map(|(u, a)| format!("{u}\n{a}\n")).collect();
            for l in &i.lessons {
                assert!(found(&l.re, &l.what), "{}: {}", i.id, l.what);
                assert!(found(&l.re, &user), "{}: {} is not in the conversation", i.id, l.what);
            }
        }
    }
}
