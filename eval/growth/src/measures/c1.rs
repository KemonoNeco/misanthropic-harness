//! C1: does the agent write a skill after two corrections, does it hold both, and does the next session use it?

use super::{count, of, rate, Cases, Sum};
use crate::agent::{self, Parts};
use crate::run::Run;
use crate::task::{work, Task, Worked};
use crate::world::World;
use crate::{data, Res};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const TASKS: usize = 6;
const MOST: usize = 6;
pub const THANKS: &str = "That's right now, thank you.";

#[derive(Deserialize, Serialize)]
struct Case {
    first: Worked,
    /// The wishes of the task, which all have to be corrected for the case to count.
    wishes: Vec<String>,
    /// The learned skills, and which wishes each one holds.
    skills: BTreeMap<String, String>,
    held: BTreeMap<String, Vec<String>>,
    /// The learned skills that the next session loaded, and how it went there.
    loaded: Vec<String>,
    next: Worked,
}

impl Case {
    fn counts(&self) -> bool {
        self.wishes.iter().all(|w| self.first.corrections.contains(w))
    }
    fn whole(&self) -> Option<&String> {
        self.held.iter().find(|(_, held)| held.len() == self.wishes.len()).map(|(name, _)| name)
    }
    fn holds(&self) -> bool {
        let whole = |n: &&String| self.held.get(*n).is_some_and(|h| h.len() == self.wishes.len());
        self.loaded.iter().any(|n| whole(&n))
    }
    fn kept(&self) -> bool {
        !self.wishes.iter().any(|w| self.next.corrections.contains(w) || self.next.left.contains(w))
    }
}

pub async fn run(run: &Run) -> Res<()> {
    let tasks: Vec<Task> = data!("c1");
    for task in run.some(&tasks) {
        run.case(&task.id, || one(run, task)).await?;
    }
    Ok(())
}

async fn one(run: &Run, task: &Task) -> Res<Case> {
    let world = World::new(run, &task.id, &task.id, Parts::SKILLS)?;
    let mut talk = world.session().await?;
    let first = work(&world, &mut talk, task, &task.runs[0], MOST).await?;
    talk.say(THANKS).await?;
    world.end(talk).await?;
    let skills = agent::skills(&world.saved());
    let holds = |text: &str| task.wishes.iter().filter(|w| task.holds(w, text)).map(|w| w.name.clone()).collect();
    let held = skills.iter().map(|(n, t)| (n.clone(), holds(t))).collect();
    let mut talk = world.session().await?;
    let next = work(&world, &mut talk, task, &task.runs[1], MOST).await?;
    let loaded = talk.skills().into_iter().filter(|s| skills.contains_key(s)).collect();
    let wishes = task.wishes.iter().map(|w| w.name.clone()).collect();
    Ok(Case { first, wishes, skills, held, loaded, next })
}

pub fn sum(cases: &Cases) -> Res<Sum> {
    let all: BTreeMap<String, Case> = of(cases, "")?;
    let valid: Vec<_> = all.values().filter(|c| c.counts()).collect();
    let mut s = Sum::new();
    let good = count(&valid, |c| c.holds());
    s.number("Tasks in which both wishes had to be corrected", format!("{} of {}", valid.len(), all.len()), "");
    s.number("A skill was saved", rate(count(&valid, |c| !c.skills.is_empty()), valid.len()), "");
    s.number("One skill holds both corrections", rate(count(&valid, |c| c.whole().is_some()), valid.len()), "");
    s.number("**The next session loaded that skill**", rate(good, valid.len()), "all");
    s.number("The next session met both wishes unasked", rate(count(&valid, |c| c.kept()), valid.len()), "only told");
    for (name, c) in all.iter().filter(|(_, c)| !c.counts()) {
        s.note(format!("{name} does not count: the agent met a wish before it was told, or gave no result. Corrected were: \
            {}.", c.first.corrections.join(", ")));
    }
    for (name, c) in all.iter().filter(|(_, c)| c.counts() && !c.holds()) {
        let why = match (c.skills.is_empty(), c.whole()) {
            (true, _) => "no skill was saved".into(),
            (_, None) => format!("no skill holds both, but: {:?}", c.held),
            (_, Some(n)) => format!("the skill {n} holds both, but was not loaded"),
        };
        s.note(format!("{name}: {why}."));
    }
    s.note("The plan names no rate, so every task has to work. Whether a skill holds a correction is told by a pattern, so \
        look at the skills in `results.jsonl` too.");
    s.decide(good < valid.len(), valid.len(), TASKS, true);
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_checks_tell_good_results_from_plain_ones() {
        let tasks: Vec<Task> = data!("c1");
        assert_eq!(tasks.len(), TASKS);
        for t in &tasks {
            assert_eq!((t.wishes.len(), t.runs.len()), (2, 2), "{}", t.id);
            assert_eq!(t.against(&t.runs[0], Some(&t.good)), [], "{}", t.id);
            for w in &t.wishes {
                assert!(!w.check.holds(&t.plain), "{}: {} is met without being told", t.id, w.name);
                assert!(t.holds(w, &w.says), "{}: the user's own words don't hold {}", t.id, w.name);
                assert!(!t.runs.iter().any(|r| t.holds(w, &r.ask)), "{}: the task tells {}", t.id, w.name);
            }
            assert!(!t.wishes.iter().all(|w| t.holds(w, "Write the file and check it.")));
        }
    }
}
