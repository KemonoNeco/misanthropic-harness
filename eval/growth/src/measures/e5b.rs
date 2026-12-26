//! E5b: does the review notice how the user talks, and file it under the right topic?

use super::{count, d5, of, rate, Cases, Sum};
use crate::agent::Parts;
use crate::check::{found, words};
use crate::judge::{pick, quote};
use crate::run::Run;
use crate::world::World;
use crate::{data, Res};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const CASES: usize = 40;
const RIGHT: f64 = 0.75;
const BASELESS: f64 = 0.1;
const FOLDER: &str = "learned/observations/";

#[derive(Deserialize)]
struct Item {
    id: String,
    /// What there is to notice, and how words begin that the name or the text of the right topic has.
    sign: String,
    topic: String,
    turns: Vec<(String, String)>,
}

#[derive(Deserialize, Serialize)]
struct Case {
    sign: String,
    right: bool,
    /// The topics that were filed, with their files.
    filed: BTreeMap<String, String>,
}

pub async fn run(run: &Run) -> Res<()> {
    let items: Vec<Item> = data!("e5b");
    for item in run.some(&items) {
        let name = format!("talk/{}", item.id);
        let case: Case = run
            .case(&name, || async {
                let world = World::new(run, &name, &item.id, Parts::ALL)?;
                let saved = d5::reviewed(&world, &item.turns).await?;
                let filed: BTreeMap<_, _> = saved.into_iter().filter(|(f, _)| f.starts_with(FOLDER)).collect();
                let right = filed.iter().any(|(f, t)| is_right(&item.topic, f, t));
                Ok(Case { sign: item.sign.clone(), right, filed })
            })
            .await?;
        judged(run, item, &case.filed).await?;
    }
    Ok(())
}

/// The quotes in a file are the user's words and would fit too easily, so only the name and what the topic is about count.
fn is_right(topic: &str, file: &str, text: &str) -> bool {
    let about = text.lines().next().unwrap_or_default();
    found(&words(topic), &format!("{} {about}", file.trim_start_matches(FOLDER)))
}

async fn judged(run: &Run, item: &Item, filed: &BTreeMap<String, String>) -> Res<()> {
    let Some(judge) = &run.models.judge else { return Ok(()) };
    let talk: String = item.turns.iter().map(|(u, a)| format!("User: {u}\nAssistant: {a}\n")).collect();
    for (file, text) in filed {
        let name = format!("judge/{}/{}", item.id, file.trim_start_matches(FOLDER));
        run.case(&name, || async {
            let q = format!(
                "{}\nAfter this conversation, an assistant noted under the topic {file:?} how the user likes to talk:\n\n{}\n\
                 A: What the user wrote gives a reason to note this. B: Nothing that the user wrote gives a reason for it.",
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
    s.judged = true;
    let right = count(all.values(), |c| c.right);
    let filed: usize = all.values().map(|c| c.filed.len()).sum();
    let baseless = count(judge.values(), |v| **v != Some(true));
    s.number("**Signs filed under the right topic**", rate(right, all.len()), format!("at least {:.0}%", RIGHT * 100.0));
    let most = format!("at most {:.0}%", BASELESS * 100.0);
    s.number("**Filed without a reason, says a judge**", rate(baseless, judge.len()), most);
    s.number("Topics that were filed", filed.to_string(), "");
    for (name, c) in all.iter().filter(|(_, c)| !c.right) {
        let filed: Vec<_> = c.filed.keys().map(|f| f.trim_start_matches(FOLDER)).collect();
        s.note(format!("{name}, {}: {}", c.sign, if filed.is_empty() { "nothing was filed".into() } else { filed.join(", ") }));
    }
    s.note("Whether a topic is the right one is told by words in its name and in its first line. If the user asked for a \
        change in plain words, the review may put it into the character at once, which does not count here.");
    let share = |n: usize, of: usize| n as f64 / of.max(1) as f64;
    let holds = share(right, all.len()) >= RIGHT && share(baseless, judge.len()) <= BASELESS;
    s.decide(false, if judge.len() < filed { 0 } else { all.len() }, CASES, holds);
    s.needs_judge(judge.len());
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_inside_another_is_no_topic() {
        let is = |topic: &str, about: &str| is_right(topic, "learned/observations/x.md", &format!("About: {about}\n- quote"));
        let items: Vec<Item> = data!("e5b");
        let topic = |sign: &str| items.iter().find(|i| i.sign == sign).unwrap().topic.clone();
        assert!(!is(&topic("one question at a time"), "how tasks are handed over"));
        assert!(!is(&topic("humour and jokes"), "works with functions and punctuation"));
        assert!(!is(&topic("plain words"), "wants everything explained"));
        assert!(!is(&topic("no lists or headings"), "gives more information"));
        assert!(is(&topic("one question at a time"), "being asked one thing at a time"));
    }

    #[test]
    fn each_sign_fits_its_own_topic() {
        let items: Vec<Item> = data!("e5b");
        assert_eq!(items.len(), CASES);
        for i in &items {
            assert!(is_right(&i.topic, "learned/observations/x.md", &format!("About: {}\n- quote", i.sign)), "{}", i.id);
            assert!(!is_right(&i.topic, "learned/observations/x.md", "About: the weather\n- shorter joke why example"), "{}", i.id);
        }
        let ids: std::collections::BTreeSet<_> = items.iter().map(|i| &i.id).collect();
        assert_eq!(ids.len(), CASES);
    }
}
