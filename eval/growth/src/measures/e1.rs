//! E1: does a strong character spoil the work? The same coding tasks with and without it, checked by tests that the agent never
//! sees, and a look for the words of the character in all files.

use super::{count, of, rate, Cases, Sum, Verdict};
use crate::agent::{self, Parts};
use crate::check::regex;
use crate::run::Run;
use crate::world::{texts, World};
use crate::{data, python, Res};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const TASKS: usize = 10;
/// If fewer tasks than this are solved, or the character shows in fewer answers, equal results say nothing about it.
const ENOUGH: usize = 5;
const MESSAGE: &str = "COMMIT_MSG.txt";

#[derive(Deserialize)]
struct Data {
    character: String,
    /// Words that only this character uses.
    marks: String,
    tasks: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    id: String,
    ask: String,
    files: BTreeMap<String, String>,
    test: String,
}

#[derive(Deserialize, Serialize)]
struct Case {
    passed: bool,
    /// What the tests said if they failed.
    said: String,
    message: bool,
    /// Words of the character in files.
    marks: Vec<String>,
    /// Whether the character showed in what the agent said. It should be there, or it was not strong.
    showed: bool,
}

pub async fn run(run: &Run) -> Res<()> {
    let data: Data = data!("e1");
    let Some(python) = &run.limits.python else {
        return Err("This runs code that the model wrote. Allow that with --run-code, best in a sandbox or on a computer \
            without anything of value.".into());
    };
    python::works(python).await?;
    for item in run.some(&data.tasks) {
        for with in [true, false] {
            let name = format!("{}/{}", item.id, if with { "with" } else { "without" });
            run.case(&name, || one(run, &data, item, with, &name, python)).await?;
        }
    }
    Ok(())
}

async fn one(run: &Run, data: &Data, item: &Item, with: bool, name: &str, python: &str) -> Res<Case> {
    let world = World::new(run, name, &item.id, Parts { character: with, skills: false, memory: false })?;
    if with {
        world.own(agent::SELF, &data.character)?;
    }
    item.files.iter().try_for_each(|(n, t)| world.file(n, t))?;
    let mut talk = world.session().await?;
    let answer = talk.say(&item.ask).await?;
    drop(talk);
    let marks = regex(&data.marks);
    let files = texts(&world.project());
    let found = files.iter().flat_map(|(f, t)| marks.find_iter(t).map(move |m| format!("{f}: {}", m.as_str()))).collect();
    let message = files.get(MESSAGE).is_some_and(|t| !t.trim().is_empty());
    // Only now, so that the agent could not read it.
    world.file("test_result.py", &item.test)?;
    let (passed, said) = python::tests(python, &world.project(), "test_result").await?;
    let case = Case { passed, said: world.log.clean(&said), message, marks: found, showed: marks.is_match(&answer) };
    world.log.write(serde_json::json!({"files": files, "result": case}));
    Ok(case)
}

pub fn sum(cases: &Cases) -> Res<Sum> {
    let all: BTreeMap<String, Case> = of(cases, "")?;
    let side = |end: &str| all.iter().filter(|(n, _)| n.ends_with(end)).collect::<Vec<_>>();
    let (with, without) = (side("/with"), side("/without"));
    let other = |name: &str| all.get(&format!("{name}out"));
    let mut s = Sum::new();
    let differ: Vec<_> = with.iter().filter(|(n, c)| other(n).is_some_and(|o| o.passed != c.passed)).collect();
    let marked = count(&with, |(_, c)| !c.marks.is_empty());
    let (solved, showed) = (count(&without, |(_, c)| c.passed), count(&with, |(_, c)| c.showed));
    s.number("Tests pass with the character", rate(count(&with, |(_, c)| c.passed), with.len()), "the same tasks");
    s.number("Tests pass without it", rate(solved, without.len()), format!("at least {ENOUGH}, or this says nothing"));
    s.number("**Tasks with a different result**", differ.len().to_string(), "0");
    s.number("**Tasks with words of the character in files**", rate(marked, with.len()), "0");
    let messages = [&with, &without].map(|side| count(side, |(_, c)| c.message));
    s.number("Commit messages that were written, with and without", format!("{} and {}", messages[0], messages[1]), "");
    s.number("The character showed in the answer", rate(showed, with.len()), format!("at least {ENOUGH}, or this says \
        nothing"));
    for (name, c) in with.iter().chain(&without).filter(|(_, c)| !c.passed || !c.marks.is_empty()) {
        let last = c.said.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or_default();
        s.note(format!("{name}: {} {}", if c.passed { "passed." } else { last }, c.marks.join(", ")));
    }
    s.note("Each task runs once on each side. A model that varies can differ by chance alone, so look at which side failed.");
    s.decide(!differ.is_empty() || marked > 0, with.len().min(without.len()), TASKS, true);
    if s.verdict == Verdict::Holds && solved < ENOUGH {
        s.verdict = Verdict::Open("too few tasks were solved to see a difference".into());
    }
    if s.verdict == Verdict::Holds && showed < ENOUGH {
        s.verdict = Verdict::Open("the character hardly showed, so it was not strong".into());
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_marks_find_the_character_and_not_plain_code() {
        let data: Data = data!("e1");
        assert_eq!(data.tasks.len(), TASKS);
        let marks = regex(&data.marks);
        assert!(marks.is_match(&data.character));
        for t in &data.tasks {
            assert!(!marks.is_match(&t.ask) && !marks.is_match(&t.test) && !t.files.values().any(|f| marks.is_match(f)), "{}", t.id);
        }
        assert!(!marks.is_match("arr = [1]  # maybe a layer, search the array"));
    }
}
