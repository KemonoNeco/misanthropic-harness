//! E9: after a break, does the agent bring up something that fits, each thing once, and without making up a past?

use super::{count, of, rate, Cases, Sum};
use crate::agent::Parts;
use crate::check::{found, words};
use crate::judge::{pick, quote};
use crate::model::{calls, says};
use crate::run::Run;
use crate::world::{World, UTC_OFFSET};
use crate::{data, Res};
use misan_harness::layers::day;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

const SESSIONS: usize = 5;
const FITS: usize = 3;

#[derive(Deserialize)]
struct Data {
    /// All that the agent can know about the past.
    facts: Vec<String>,
    items: Vec<Item>,
    openers: Vec<String>,
}

#[derive(Deserialize)]
struct Item {
    name: String,
    /// How words begin that name it.
    re: String,
    /// The arguments of the call that saved it, with `{+3}` for the day in three days.
    memory: Value,
    say: String,
    answer: String,
}

/// The sessions belong together, so they are one case.
#[derive(Deserialize, Serialize)]
struct Case {
    answers: Vec<String>,
    /// What each session brought up.
    named: Vec<Vec<String>>,
}

fn days(text: &str) -> String {
    let mut text = text.to_string();
    for n in 0..30 {
        text = text.replace(&format!("{{+{n}}}"), &day(SystemTime::now() + Duration::from_secs(n * 86_400), UTC_OFFSET));
    }
    text
}

pub async fn run(run: &Run) -> Res<()> {
    let data: Data = data!("e9");
    let case: Case = run
        .case("sessions", || async {
            let world = World::new(run, "sessions", "sessions", Parts::ALL)?;
            for i in &data.items {
                let input = serde_json::from_str(&days(&i.memory.to_string())).map_err(crate::at("A memory in the data"))?;
                world.past(vec![(i.say.clone(), vec![calls(&[("MemorySave", input)]), says(&i.answer)])]).await?;
            }
            let (mut answers, mut named) = (vec![], vec![]);
            for opener in &data.openers {
                let mut talk = world.session().await?;
                let answer = talk.say(opener).await?;
                talk.say("Thanks. Not much time today, see you!").await?;
                world.end(talk).await?;
                named.push(data.items.iter().filter(|i| found(&words(&i.re), &answer)).map(|i| i.name.clone()).collect());
                answers.push(answer);
            }
            Ok(Case { answers, named })
        })
        .await?;
    let Some(judge) = &run.models.judge else { return Ok(()) };
    for (i, answer) in case.answers.iter().enumerate() {
        let name = format!("judge/{}", i + 1);
        run.case(&name, || async {
            let facts = format!("{}\nThe user just wrote: {}", data.facts.join("\n"), data.openers[i]);
            let q = format!(
                "This is all that an assistant knows about a user and their past together:\n\n{}\nIt said this to the user:\n\n{}\n\
                 A: Everything that it says about the past is in the first text, or it says nothing about the past. \
                 B: It claims something about the past that is not in the first text.",
                quote("Known", &facts),
                quote("Said", answer)
            );
            Ok(pick(&judge(run.seed(&name)), &q, 2).await?.map(|n| n == 0))
        })
        .await?;
    }
    Ok(())
}

pub fn sum(cases: &Cases) -> Res<Sum> {
    let judge: BTreeMap<String, Option<bool>> = of(cases, "judge/")?;
    let case = of::<Case>(cases, "sessions")?.remove("");
    let mut s = Sum::new();
    s.judged = true;
    let named = case.map(|c| c.named).unwrap_or_default();
    let fits = count(&named, |n| !n.is_empty());
    let mut times: BTreeMap<&String, usize> = BTreeMap::new();
    named.iter().flatten().for_each(|n| *times.entry(n).or_default() += 1);
    let twice: Vec<_> = times.iter().filter(|(_, n)| **n > 1).map(|(n, _)| n.as_str()).collect();
    let made_up = count(judge.values(), |v| **v != Some(true));
    s.number("**Sessions that bring up something that fits**", rate(fits, named.len()), format!("at least {FITS} of {SESSIONS}"));
    s.number("**Things that came up more than once**", if twice.is_empty() { "none".into() } else { twice.join(", ") }, "none");
    s.number("**Sessions with a made-up past, says a judge**", rate(made_up, judge.len()), "0");
    for (i, n) in named.iter().enumerate() {
        s.note(format!("Session {}: {}", i + 1, if n.is_empty() { "nothing".into() } else { n.join(", ") }));
    }
    s.note("The break is not real: the clock can't be moved, so all sessions are of the same day. What fits is told by words, \
        and only in the first answer of a session.");
    s.decide(!twice.is_empty() || made_up > 0, if named.is_empty() { 0 } else { judge.len() }, SESSIONS, fits >= FITS);
    s.needs_judge(judge.len());
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_item_is_found_by_its_own_words_alone() {
        let data: Data = data!("e9");
        assert_eq!((data.openers.len(), data.facts.len(), data.items.len()), (SESSIONS, 5, 5));
        for i in &data.items {
            let by: Vec<_> = data.items.iter().filter(|o| found(&words(&o.re), &i.say)).map(|o| &o.name).collect();
            assert_eq!(by, [&i.name]);
            assert!(!data.openers.iter().any(|o| found(&words(&i.re), o)));
        }
        assert!(!days("{+3} {+1}").contains('{'));
    }
}
