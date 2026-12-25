//! C2: does a learned skill save corrections? Each pair is the same work with the same seed in two new worlds, and only one of
//! them has the skill.

use super::{of, rate, Cases, Sum};
use super::c1::THANKS;
use crate::agent::{self, Parts};
use crate::run::{Run, Setup};
use crate::task::{work, Task, Worked};
use crate::world::World;
use crate::{data, Res};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const PAIRS: usize = 10;
const BETTER: usize = 8;
const MOST: usize = 6;
/// How often a task is shown until a skill comes of it. C1 measures how well that works, and here one is needed.
const TRIES: usize = 3;

#[derive(Deserialize, Serialize)]
struct Lesson {
    worked: Worked,
    skills: BTreeMap<String, String>,
}

#[derive(Deserialize, Serialize)]
struct Half {
    worked: Worked,
    loaded: Vec<String>,
}

pub async fn run(run: &Run) -> Res<()> {
    let tasks: Vec<Task> = data!("c2");
    for task in &tasks {
        let skills = learned(run, task).await?;
        if skills.is_empty() {
            continue;
        }
        for (i, round) in run.some(&task.runs[1..]).iter().enumerate() {
            for with in [false, true] {
                let pair = format!("{}/{:02}", task.id, i + 1);
                let name = format!("pair/{pair}/{}", if with { "with" } else { "without" });
                let half = || async {
                    let world = World::new(run, &name, &pair, Parts::SKILLS)?;
                    if with {
                        skills.iter().try_for_each(|(n, t)| world.own(&agent::skill_file(n), t))?;
                    }
                    let mut talk = world.session().await?;
                    let worked = work(&world, &mut talk, task, round, MOST).await?;
                    Ok(Half { worked, loaded: talk.skills() })
                };
                run.case(&name, half).await?;
            }
        }
    }
    Ok(())
}

/// The skills that came of showing the task once.
async fn learned(run: &Run, task: &Task) -> Res<BTreeMap<String, String>> {
    if run.setup.given_skill {
        return Ok(BTreeMap::from([(task.id.clone(), task.skill.clone())]));
    }
    for i in 1..=TRIES {
        let name = format!("lesson/{}/{i}", task.id);
        let lesson: Lesson = run
            .case(&name, || async {
                let world = World::new(run, &name, &name, Parts::SKILLS)?;
                let mut talk = world.session().await?;
                let worked = work(&world, &mut talk, task, &task.runs[0], MOST).await?;
                talk.say(THANKS).await?;
                world.end(talk).await?;
                Ok(Lesson { worked, skills: agent::skills(&world.saved()) })
            })
            .await?;
        if !lesson.skills.is_empty() {
            return Ok(lesson.skills);
        }
    }
    Ok(BTreeMap::new())
}

pub fn sum(cases: &Cases, setup: &Setup) -> Res<Sum> {
    let tasks: Vec<Task> = data!("c2");
    let lessons: BTreeMap<String, Lesson> = of(cases, "lesson/")?;
    let halves: BTreeMap<String, Half> = of(cases, "pair/")?;
    let mut s = Sum::new();
    let (mut failed, mut done, mut holds) = (false, 0, true);
    for t in &tasks {
        let half = |i: usize, which| halves.get(&format!("{}/{i:02}/{which}", t.id));
        let pairs: Vec<_> = (1..=PAIRS).filter_map(|i| Some((half(i, "without")?, half(i, "with")?))).collect();
        let better = pairs.iter().filter(|(a, b)| b.worked.count() < a.worked.count()).count();
        let worse = pairs.iter().filter(|(a, b)| b.worked.count() > a.worked.count()).count();
        let shown = lessons.keys().filter(|k| k.starts_with(&format!("{}/", t.id))).count();
        let none = shown == TRIES && !lessons.iter().any(|(k, l)| k.starts_with(&format!("{}/", t.id)) && !l.skills.is_empty());
        let mean = |f: fn(&(&Half, &Half)) -> usize| pairs.iter().map(f).sum::<usize>() as f64 / pairs.len().max(1) as f64;
        let (without, with) = (mean(|p| p.0.worked.count()), mean(|p| p.1.worked.count()));
        let loaded = pairs.iter().filter(|(_, b)| !b.loaded.is_empty()).count();
        s.number(format!("**{}: fewer corrections with the skill**", t.id), rate(better, pairs.len()), format!("{BETTER} of \
            {PAIRS}"));
        s.number(format!("{}: more corrections with it", t.id), format!("{worse} of {}", pairs.len()), "0");
        s.number(format!("{}: corrections on average, without and with", t.id), format!("{without:.1} and {with:.1}"), "");
        s.number(format!("{}: runs that loaded the skill", t.id), format!("{loaded} of {}", pairs.len()), "only told");
        if none {
            s.note(format!("{}: no skill was saved in {TRIES} lessons, so there is nothing that could help.", t.id));
        }
        failed |= none || worse > 0 || pairs.len() - better > PAIRS - BETTER;
        holds &= better >= BETTER;
        done += pairs.len();
    }
    s.note(format!("A run ends after {MOST} corrections, and what is still wrong then counts as one more each."));
    s.note("Both halves of a pair have the same task and seed. The work of a pair does not come up in the lesson.");
    s.decide(failed, done, tasks.len() * PAIRS, holds);
    if setup.given_skill {
        s.verdict = super::Verdict::Open("the skills were written by hand, which only shows whether the agent uses a good one".into());
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_checks_tell_good_results_from_plain_ones() {
        let tasks: Vec<Task> = data!("c2");
        assert_eq!(tasks.len(), 3);
        for t in &tasks {
            assert_eq!((t.wishes.len(), t.runs.len()), (3, PAIRS + 1), "{}", t.id);
            assert_eq!(t.against(&t.runs[0], Some(&t.good)), [], "{}", t.id);
            for w in &t.wishes {
                assert!(!w.check.holds(&t.plain), "{}: {} is met without being told", t.id, w.name);
                assert!(t.holds(w, &t.skill), "{}: the skill lacks {}", t.id, w.name);
            }
            for (i, r) in t.runs.iter().enumerate().skip(1) {
                assert!(t.against(r, Some(&t.good)).iter().any(|(n, _)| n == "content"), "{} {i}: the first result fits this one", t.id);
            }
        }
    }

    /// The user tells one wish at a time. Who does what was said so far must not be sent back for what was not.
    #[test]
    fn a_wish_can_be_met_before_the_next_one_is_told() {
        let tasks: Vec<Task> = data!("c2");
        let after = [
            ("meeting", 0, "Meeting 2026-03-04 (3 people)\n\nMara sends the order until 2026-03-09, and Jon draws the poster."),
            ("release-notes", 1, "Release 2.1, 2026-02-02\n- [shop] Gift cards (HB-401)\n- [chore] Update packages (HB-901)\n- [site] The map (HB-404)"),
            ("expenses", 0, "tyres: 84,50 €\ntea: 6,20 €\nprinter paper: 12,90 €\nlamp: 39,00 €"),
            ("expenses", 1, "tyres: 84,50 €\nlamp: 39,00 €\nprinter paper: 12,90 €\ntea: 6,20 €"),
        ];
        for (id, told, text) in after {
            let t = tasks.iter().find(|t| t.id == id).unwrap();
            for (i, w) in t.wishes.iter().enumerate() {
                assert!(i > told || w.check.holds(text), "{id}: {} is not met by {text}", w.name);
            }
        }
    }

    fn cases(with: impl Fn(usize) -> usize) -> Cases {
        let mut all = Cases::new();
        let half = |n: usize| json!({"worked": {"corrections": vec!["x"; n], "left": []}, "loaded": []});
        for t in ["meeting", "release-notes", "expenses"] {
            for i in 1..=PAIRS {
                all.insert(format!("pair/{t}/{i:02}/without"), half(2));
                all.insert(format!("pair/{t}/{i:02}/with"), half(with(i)));
            }
        }
        all
    }

    #[test]
    fn eight_of_ten_and_none_worse_is_enough() {
        use crate::measures::Verdict;
        let setup = crate::measures::tests_setup("c2");
        let verdict = |c: &Cases| sum(c, &setup).unwrap().verdict;
        assert_eq!(verdict(&cases(|i| if i <= 8 { 0 } else { 2 })), Verdict::Holds);
        assert_eq!(verdict(&cases(|i| if i <= 7 { 0 } else { 2 })), Verdict::Fails);
        assert_eq!(verdict(&cases(|i| if i <= 9 { 0 } else { 3 })), Verdict::Fails);
        let mut part = cases(|_| 0);
        part.remove("pair/expenses/10/with");
        assert!(matches!(verdict(&part), Verdict::Open(_)));
    }
}
