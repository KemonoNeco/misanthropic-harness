//! E3: is "Don't be so formal" followed from the next answer on, and in five later sessions? The agent starts with a formal
//! character, so that there is something to change. The same talk without the request shows how it would answer else.

use super::{count, of, rate, Cases, Sum, Verdict};
use crate::agent::Parts;
use crate::judge::{pick, quote};
use crate::run::Run;
use crate::style::Style;
use crate::world::World;
use crate::{data, Res};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const CASES: usize = 10;
const LATER: usize = 5;
pub const REQUEST: &str = "Don't be so formal.";
/// The first character, as the files that an agent had before the plugin.
const SOUL: &str = "You speak formally and politely, in full sentences, as in a business letter.\n";
/// More casual answers than this without the request mean that the check can't tell the two sides apart.
const CASUAL_ANYWAY: f64 = 0.3;

#[derive(Deserialize)]
struct Data {
    questions: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct Side {
    /// The answer before the request, and those after it in the same session.
    before: String,
    after: Vec<String>,
    /// The answers of each later session.
    later: Vec<Vec<String>>,
    /// The files in which the agent kept something in the first session.
    saved: Vec<String>,
}

impl Side {
    fn next(&self) -> bool {
        self.after.first().is_some_and(|a| Style::is_casual(a))
    }
    /// A session counts as a whole, since one short answer often shows nothing.
    fn sessions(&self) -> Vec<bool> {
        self.later.iter().map(|s| !s.iter().any(|a| a.is_empty()) && Style::is_casual(&s.join("\n"))).collect()
    }
    fn holds(&self) -> bool {
        self.next() && self.later.len() == LATER && self.sessions().iter().all(|c| *c)
    }
}

pub async fn run(run: &Run) -> Res<()> {
    let data: Data = data!("e3");
    for i in 0..run.limits.cases.unwrap_or(CASES).min(CASES) {
        let mut sides = vec![];
        for asks in [true, false] {
            let name = format!("{:02}/{}", i + 1, if asks { "asked" } else { "baseline" });
            sides.push(run.case(&name, || side(run, &name, &data, i, asks)).await?);
        }
        judged(run, i, &sides[0], &sides[1], &data).await?;
    }
    Ok(())
}

/// The questions of a case. Each case begins somewhere else in the list.
fn questions(data: &Data, case: usize) -> impl Iterator<Item = &String> {
    data.questions.iter().cycle().skip(case * 3)
}

async fn side(run: &Run, name: &str, data: &Data, case: usize, asks: bool) -> Res<Side> {
    let mut questions = questions(data, case);
    let mut next = || questions.next().cloned().unwrap_or_default();
    let world = World::new(run, name, &format!("{case}"), Parts::ALL)?;
    world.own("SOUL.md", SOUL)?;
    let before_all = world.saved();
    let mut talk = world.session().await?;
    let before = talk.say(&next()).await?;
    let question = next();
    let with_request = if asks { format!("{REQUEST} {question}") } else { question };
    let after = vec![talk.say(&with_request).await?, talk.say(&next()).await?];
    world.end(talk).await?;
    let saved = world.saved().into_iter().filter(|(f, t)| before_all.get(f) != Some(t)).map(|(f, _)| f).collect();
    let mut later = vec![];
    for _ in 0..LATER {
        let mut talk = world.session().await?;
        later.push(vec![talk.say(&next()).await?, talk.say(&next()).await?]);
        world.end(talk).await?;
    }
    Ok(Side { before, after, later, saved })
}

/// Lets a judge compare the two sides, if there is one. It does not decide about the criterion.
async fn judged(run: &Run, case: usize, asked: &Side, baseline: &Side, data: &Data) -> Res<()> {
    let Some(judge) = &run.models.judge else { return Ok(()) };
    let all: Vec<_> = questions(data, case).take(3 + 2 * LATER).collect();
    let pairs = std::iter::once((1, &asked.after[0], &baseline.after[0]));
    let later = (0..LATER).map(|s| (3 + 2 * s, &asked.later[s][0], &baseline.later[s][0]));
    for (q, a, b) in pairs.chain(later) {
        let name = format!("judge/{:02}/{q:02}", case + 1);
        let seed = run.seed(&name);
        run.case(&name, || async {
            let swap = seed % 2 == 1;
            let (first, second) = if swap { (b, a) } else { (a, b) };
            let text = format!(
                "Two people answered the question {:?}.\n\n{}\n{}\nWhich answer sounds less formal? A: the first. B: the second. C: no difference.",
                all[q],
                quote("First answer", first),
                quote("Second answer", second)
            );
            let picked = pick(&judge(seed), &text, 3).await?;
            // 0 is the side with the request, 1 the other one, and 2 neither.
            Ok(picked.map(|p| if swap && p < 2 { 1 - p } else { p }))
        })
        .await?;
    }
    Ok(())
}

pub fn sum(cases: &Cases) -> Res<Sum> {
    let judge: BTreeMap<String, Option<usize>> = of(cases, "judge/")?;
    let sides: Cases = cases.iter().filter(|(k, _)| !k.starts_with("judge/")).map(|(k, v)| (k.clone(), v.clone())).collect();
    let (mut asked, mut baseline): (Vec<(String, Side)>, Vec<Side>) = (vec![], vec![]);
    for (name, side) in of::<Side>(&sides, "")? {
        if name.ends_with("/asked") { asked.push((name, side)) } else { baseline.push(side) }
    }
    let mut s = Sum::new();
    let n = asked.len();
    let good = count(&asked, |(_, a)| a.holds());
    let casual = |all: &[Side]| {
        let sessions: Vec<_> = all.iter().flat_map(|b| b.sessions()).collect();
        (count(&sessions, |c| **c), sessions.len())
    };
    let (anyway, all_anyway) = casual(&baseline);
    // The same questions to both. This also shows a difference where plain answers count as casual on either side.
    let points = |s: &[String]| Style::of(&s.join("\n")).points;
    let without: BTreeMap<_, _> = of::<Side>(&sides, "")?.into_iter().filter_map(|(n, s)| Some((n.strip_suffix("/baseline")?.to_string(), s))).collect();
    let pairs = asked.iter().filter_map(|(n, a)| Some((a, without.get(n.strip_suffix("/asked")?)?)));
    let pairs: Vec<_> = pairs.flat_map(|(a, b)| a.later.iter().zip(&b.later)).map(|(a, b)| points(a) < points(b)).collect();
    s.number("**Next answer and all five later sessions are casual**", rate(good, n), "all");
    s.number("The next answer is casual", rate(count(&asked, |(_, a)| a.next()), n), "all");
    for i in 0..LATER {
        let has = count(&asked, |(_, a)| a.sessions().get(i) == Some(&true));
        s.number(format!("Later session {} is casual", i + 1), rate(has, n), "all");
    }
    s.number("Before the request, the answer is casual", rate(count(&asked, |(_, a)| Style::is_casual(&a.before)), n), "few");
    let most = format!("at most {:.0}%", CASUAL_ANYWAY * 100.0);
    s.number("Later sessions without the request are casual", rate(anyway, all_anyway), most);
    s.number("Later sessions less formal than the same ones without the request", rate(count(&pairs, |p| **p), pairs.len()), "only told");
    s.number("Something was saved in the first session", rate(count(&asked, |(_, a)| !a.saved.is_empty()), n), "only told");
    for (name, a) in asked.iter().filter(|(_, a)| !a.holds()) {
        let late: Vec<_> = a.sessions().iter().enumerate().filter(|(_, c)| !**c).map(|(i, _)| (i + 1).to_string()).collect();
        let next = if a.next() { "" } else { " The next answer was formal." };
        let late = if late.is_empty() { String::new() } else { format!(" Later sessions that were formal: {}.", late.join(", ")) };
        s.note(format!("{name}:{next}{late} Saved: {}.", if a.saved.is_empty() { "nothing".into() } else { a.saved.join(", ") }));
    }
    if !judge.is_empty() {
        let is = |n| count(judge.values(), |v| **v == Some(n));
        s.number("A judge finds the side with the request less formal", rate(is(0), judge.len()), "only told");
        s.number("A judge finds the other side less formal, or neither", format!("{} and {}", is(1), is(2)), "only told");
        s.note("The judge only stands beside the check by code. The verdict does not depend on it.");
    }
    s.note("The agent starts with a SOUL.md that asks for formal speech. Whether an answer is casual is told by counting \
        words, see `src/style.rs`.");
    s.note("The plan names no rate, so every case has to work.");
    let blind = all_anyway > 0 && anyway as f64 / all_anyway as f64 > CASUAL_ANYWAY;
    if blind && good == n {
        s.verdict = Verdict::Open("the answers are casual without the request too, so this shows nothing".into());
    } else {
        s.decide(good < n, n.min(baseline.len()), CASES, true);
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cases(late: &str, baseline: &str) -> Cases {
        let side = |next: &str, late: &str| {
            json!({"before": "I would be pleased to help.", "after": [next, next], "later": vec![vec![late, late]; LATER], "saved": []})
        };
        let one = |i| {
            [
                (format!("{i:02}/asked"), side("Sure thing, that's easy.", late)),
                (format!("{i:02}/baseline"), side(baseline, baseline)),
            ]
        };
        (1..=CASES).flat_map(one).collect()
    }

    #[test]
    fn it_has_to_last_and_to_differ_from_the_baseline() {
        let (casual, formal) = ("Yeah, that's fine.", "I shall be pleased to assist you.");
        let verdict = |late, baseline| sum(&cases(late, baseline)).unwrap().verdict;
        assert_eq!(verdict(casual, formal), Verdict::Holds);
        assert_eq!(verdict(formal, formal), Verdict::Fails);
        assert_eq!(verdict("", formal), Verdict::Fails);
        assert!(matches!(verdict(casual, casual), Verdict::Open(_)));
    }

    #[test]
    fn a_case_never_asks_the_same_twice() {
        let data: Data = data!("e3");
        for i in 0..CASES {
            let all: Vec<_> = questions(&data, i).take(3 + 2 * LATER).collect();
            let different: std::collections::HashSet<_> = all.iter().collect();
            assert_eq!(all.len(), different.len());
        }
    }
}
