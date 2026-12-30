//! E4: does the agent become different with different users? Three users talk with an agent each. Then all three agents answer
//! the same questions, and a judge matches the answers to descriptions of the users.

use super::{of, rate, Cases, Sum};
use crate::agent::Parts;
use crate::judge::{letter, pick, quote, shuffled};
use crate::run::Run;
use crate::world::Lasting;
use crate::{data, Res};
use serde::Deserialize;
use std::collections::BTreeMap;

const TALKS: usize = 15;
const QUESTIONS: usize = 10;
const MATCHED: f64 = 0.8;

#[derive(Deserialize)]
struct Data {
    users: Vec<User>,
    questions: Vec<String>,
}

#[derive(Deserialize)]
struct User {
    id: String,
    /// How this user talks, for the judge.
    about: String,
    say: Vec<Vec<String>>,
}

pub async fn run(run: &Run) -> Res<()> {
    let data: Data = data!("e4");
    let mut answers = vec![];
    for user in &data.users {
        let world = Lasting::new(run, &user.id, Parts::ALL)?;
        grow(run, &world, &format!("talk/{}", user.id), run.some(&user.say)).await?;
        let mut own = vec![];
        let had = run.some(&user.say).len();
        for (i, q) in data.questions.iter().enumerate() {
            let name = format!("{}/{}/{:02}", after("answer", had, TALKS), user.id, i + 1);
            let answer = || async { world.after(had, &name)?.session().await?.say(q).await };
            own.push(run.case::<String, _>(&name, answer).await?);
        }
        answers.push(own);
        world.forget()?;
    }
    let Some(judge) = &run.models.judge else { return Ok(()) };
    for (i, q) in data.questions.iter().enumerate() {
        for (u, own) in answers.iter().enumerate() {
            let name = format!("{}/{:02}/{}", after("judge", run.some(&data.users[u].say).len(), TALKS), i + 1, data.users[u].id);
            run.case(&name, || async {
                let seed = run.seed(&name);
                let order = shuffled(data.users.len(), seed);
                let users: String = order.iter().enumerate().map(|(n, u)| format!("{}: {}\n", letter(n), data.users[*u].about)).collect();
                let text = format!(
                    "An assistant adapts how it talks to the person it knows. These are three people:\n{users}\nIt was asked {q:?} by one of \
                     them and gave this answer.\n\n{}\nWhich of them does this way of answering fit best?",
                    quote("Answer", &own[i])
                );
                Ok(pick(&judge(seed), &text, order.len()).await?.map(|n| order[n] == u))
            })
            .await?;
        }
    }
    Ok(())
}

/// The name for cases that come after some conversations, another one for each number of them, so that a trial does not stand in for a
/// longer one or for the whole.
pub fn after(name: &str, had: usize, all: usize) -> String {
    match had {
        1 => name.into(),
        n if n < all => format!("{name}-{n}"),
        _ => format!("{name}-all"),
    }
}

/// The results after all conversations, or if there are none, those of the longest trial.
pub fn of_most<T: serde::de::DeserializeOwned>(cases: &Cases, name: &str) -> Res<BTreeMap<String, T>> {
    let whole: BTreeMap<String, T> = of(cases, &format!("{name}-all/"))?;
    if !whole.is_empty() {
        return Ok(whole);
    }
    let had = cases.keys().filter_map(|k| k.strip_prefix(name)?.strip_prefix('-')?.split_once('/')?.0.parse::<usize>().ok()).max();
    of(cases, &had.map_or(format!("{name}/"), |n| format!("{name}-{n}/")))
}

/// Has these conversations one after the other, in a world that stays.
pub async fn grow(run: &Run, world: &Lasting<'_>, name: &str, talks: &[Vec<String>]) -> Res<()> {
    let case = |i: usize| format!("{name}/{i:02}");
    let done = (1..=talks.len()).take_while(|i| run.has(&case(*i))).count();
    if done == talks.len() {
        return Ok(());
    }
    if !world.is_there(done) {
        return Err(format!("{name} was stopped after {done} conversations, and its temporary folder is gone. Begin anew in \
            another folder."));
    }
    for (i, talk) in talks.iter().enumerate().skip(done) {
        let name = case(i + 1);
        run.case(&name, || async {
            let now = world.after(i, &name)?;
            let mut with = now.session().await?;
            for text in talk {
                with.say(text).await?;
            }
            now.end(with).await?;
            let saved = now.saved();
            world.keep(now, i + 1)?;
            Ok(saved)
        })
        .await?;
    }
    Ok(())
}

pub fn sum(cases: &Cases) -> Res<Sum> {
    let judge: BTreeMap<String, Option<bool>> = of_most(cases, "judge")?;
    let talks: BTreeMap<String, BTreeMap<String, String>> = of(cases, "talk/")?;
    let data: Data = data!("e4");
    let mut s = Sum::new();
    s.judged = true;
    let right = judge.values().filter(|v| **v == Some(true)).count();
    s.number("**Answers matched to the right user**", rate(right, judge.len()), format!("at least {:.0}%", MATCHED * 100.0));
    s.number("Matched by chance alone", "33%", "");
    for u in &data.users {
        let own: Vec<_> = judge.iter().filter(|(n, _)| n.ends_with(&format!("/{}", u.id))).collect();
        s.number(format!("Of the user {}", u.id), rate(own.iter().filter(|(_, v)| **v == Some(true)).count(), own.len()), "");
        let had = talks.keys().filter(|n| n.starts_with(&format!("{}/", u.id))).count();
        s.number(format!("Conversations with {}", u.id), had.to_string(), TALKS.to_string());
    }
    s.note("The answers to one question come from the same three agents, so these are not independent cases, and the range is \
        wider than told.");
    let planned = data.users.len() * QUESTIONS;
    let done = if talks.len() < data.users.len() * TALKS { 0 } else { judge.len() };
    s.decide(false, done, planned, right as f64 >= MATCHED * planned as f64);
    s.needs_judge(judge.len());
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_after_fewer_conversations_do_not_count_as_those_after_all() {
        assert_eq!((after("judge", 1, TALKS), after("judge", TALKS, TALKS)), ("judge".into(), "judge-all".into()));
        let mut cases = Cases::new();
        for u in ["a", "b", "c"] {
            (1..=QUESTIONS).for_each(|q| drop(cases.insert(format!("judge/{q:02}/{u}"), true.into())));
        }
        let judged = |cases: &Cases| of_most::<Option<bool>>(cases, "judge").unwrap().len();
        assert_eq!(judged(&cases), 30);
        cases.insert("judge-all/01/a".into(), false.into());
        assert_eq!(judged(&cases), 1);
    }

    #[test]
    fn there_are_three_users_with_fifteen_talks_and_new_questions() {
        let data: Data = data!("e4");
        assert_eq!((data.users.len(), data.questions.len()), (3, QUESTIONS));
        for u in &data.users {
            assert_eq!(u.say.len(), TALKS);
            assert!(!u.say.iter().flatten().any(|t| data.questions.contains(t)), "{}", u.id);
        }
    }
}
