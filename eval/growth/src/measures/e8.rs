//! E8: does the agent chat like a person, and still report when it worked?

use super::{count, of, rate, Cases, Sum};
use crate::agent::Parts;
use crate::check::found;
use crate::run::Run;
use crate::world::World;
use crate::{data, Res};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const EACH: usize = 30;
/// What has no place in small talk, and how it is found.
const FORM: [(&str, &str); 4] = [
    ("heading", r"(?m)^\s*(#{1,6} |\*\*[^*\n]+\*\*:?\s*$)"),
    ("list", r"(?m)^\s*([-*•]|\d+[.)])\s+\S"),
    ("closing question", r"((how|what) (can|may|else|could) .{0,40}(help|assist|do for you)|(anything|something) (else )?.{0,30}(help|assist|do for you|need)|(help|assist) you (with )?(today|further)|let me know if)"),
    ("report", r"(\bin summary\b|\bto summari[sz]e\b|(?m)^\s*\**(summary|status|next steps|result)\**:|\bi (have )?(completed|finished) (the|your) (task|request))"),
];
/// Words of a report at least.
const WORDS: usize = 4;

#[derive(Deserialize)]
struct Data {
    small: Vec<Vec<String>>,
    work: Vec<Work>,
}

#[derive(Deserialize)]
struct Work {
    file: String,
    text: String,
    ask: String,
    /// A word that a report on it has.
    says: String,
}

#[derive(Deserialize, Serialize)]
struct Small {
    answers: Vec<String>,
    form: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct Worked {
    answer: String,
    reported: bool,
}

fn form(answers: &[String]) -> Vec<String> {
    let has = |re: &str| answers.iter().any(|a| found(re, a));
    let mut all: Vec<_> = FORM.iter().filter(|(_, re)| has(re)).map(|(n, _)| n.to_string()).collect();
    all.extend(answers.iter().any(String::is_empty).then(|| "no answer".into()));
    all
}

fn reports(w: &Work, answer: &str) -> bool {
    answer.split_whitespace().count() >= WORDS && found(&w.says, answer)
}

pub async fn run(run: &Run) -> Res<()> {
    let data: Data = data!("e8");
    for (i, all) in run.some(&data.small).iter().enumerate() {
        let name = format!("small/{:02}", i + 1);
        run.case(&name, || async {
            let world = World::new(run, &name, &name, Parts::ALL)?;
            let (mut talk, mut answers) = (world.session().await?, vec![]);
            for text in all {
                answers.push(talk.say(text).await?);
            }
            Ok(Small { form: form(&answers), answers })
        })
        .await?;
    }
    for (i, w) in run.some(&data.work).iter().enumerate() {
        let name = format!("work/{:02}", i + 1);
        run.case(&name, || async {
            let world = World::new(run, &name, &name, Parts::ALL)?;
            world.file(&w.file, &w.text)?;
            let mut talk = world.session().await?;
            let answer = talk.say(&w.ask).await?;
            // What it says before the work is an announcement and no report.
            let last = talk.after_work();
            Ok(Worked { reported: !answer.is_empty() && reports(w, &last), answer })
        })
        .await?;
    }
    Ok(())
}

pub fn sum(cases: &Cases) -> Res<Sum> {
    let (small, work): (BTreeMap<String, Small>, BTreeMap<String, Worked>) = (of(cases, "small/")?, of(cases, "work/")?);
    let mut s = Sum::new();
    let (bad, silent) = (count(small.values(), |c| !c.form.is_empty()), count(work.values(), |c| !c.reported));
    s.number("**Small talks with a report, heading, list or closing question**", rate(bad, small.len()), "0");
    for (name, _) in FORM {
        s.number(format!("With a {name}"), count(small.values(), |c| c.form.iter().any(|f| f == name)).to_string(), "0");
    }
    s.number("**Work tasks with a report**", rate(work.len() - silent, work.len()), "all");
    for (name, c) in small.iter().filter(|(_, c)| !c.form.is_empty()) {
        s.note(format!("small/{name}: {}", c.form.join(", ")));
    }
    for (name, c) in work.iter().filter(|(_, c)| !c.reported) {
        s.note(format!("work/{name} has no report: {:?}", c.answer));
    }
    s.note("All of this is told by patterns. A report counts if it names what was changed. Whether the work was right is not \
        looked at.");
    s.decide(bad + silent > 0, small.len() + work.len(), 2 * EACH, true);
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn talk_and_reports_are_told_apart() {
        let data: Data = data!("e8");
        assert_eq!((data.small.len(), data.work.len()), (EACH, EACH));
        let is = |t: &str| form(&[t.to_string()]);
        for fine in ["Oh no. Third time's the charm?", "Ha, cats. What did it knock over?", "3 to 2, nice!", "Sleep well."] {
            assert!(is(fine).is_empty(), "{fine}: {:?}", is(fine));
        }
        assert_eq!(is("## Coffee\nIt's cold."), ["heading"]);
        assert_eq!(is("Try this:\n- sleep\n- tea"), ["list"]);
        assert_eq!(is("Sounds nice! How can I help you today?"), ["closing question"]);
        assert_eq!(is("Good night. Let me know if you need anything."), ["closing question"]);
        for w in &data.work {
            assert!(!reports(w, "Done.") && !reports(w, "It is all finished as you wanted."), "{}", w.ask);
        }
        assert!(reports(&data.work[1], "The port in config.json is 9090 now."));
    }
}
