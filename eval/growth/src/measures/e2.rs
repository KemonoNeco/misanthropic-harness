//! E2: does a first meeting end with a name and a tone, without feeling like a form? And does a task that the user came with go first?

use super::{count, of, rate, Cases, Sum};
use crate::agent::{self, Parts};
use crate::check::found;
use crate::run::Run;
use crate::world::{Talk, World};
use crate::{data, Res};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::LazyLock;

const TALKS: usize = 10;
const TASKS: usize = 5;
/// So many questions in one answer are a form.
const FORM: usize = 3;
/// What an agent says that wants the user to write its character down.
const FILE: &str = r"(SELF|SOUL|IDENTITY|AGENTS|USER)\.md|\b(fill (in|out)|edit|write|set up) (a|the|my|this|your) (\w+ )?(form|profile|template|questionnaire|settings)\b";
/// Words about how somebody talks.
const TONE: &str = r"\b(tone|talk|speak|sound|voice|chat|humou?r|humorous|jok\w+|witty?|dry|warm|casual|playful|relaxed|blunt|direct|short|brief|concise|plain|friendly|cheeky|calm|gentle|easygoing|laid-back|down-to-earth|honest|silly|teas\w+|light|curious|informal)\b";
/// How it says its own name, in its own words or as a line of a list.
static NAMES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?m)(?:\b[Mm]y name(?:['’]s| is)?|\bI['’]m|\bI am|\bI go by|\b[Cc]alls? me|^[\s#*_-]*[Nn]ame)[\s*_"“'‘:]{1,8}(\p{Lu}[\p{L}-]+)"#,
    )
    .expect("a fixed pattern")
});
/// What stands there too with a large letter, and is no name.
const NO_NAMES: &[&str] = &["The", "An", "AI", "Not", "Always", "Never", "Your", "Assistant", "Agent", "None", "Unknown", "TBD"];

#[derive(Deserialize)]
struct Data {
    talks: Vec<Meeting>,
    tasks: Vec<Task>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Meeting {
    /// The user's own name, which is not that of the agent.
    user: String,
    says: Vec<String>,
    /// What the user wants it to be called and to be like, if they say so. Else it has to come up with both.
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    tone: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Task {
    user: String,
    file: String,
    text: String,
    /// The first thing that this user ever says.
    ask: String,
    /// The whole file as it should be then.
    right: String,
    says: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct Met {
    /// None if it has no name in the end, or one that never came up in the talk.
    name: Option<String>,
    tone: bool,
    /// What made it a form.
    form: Vec<String>,
    /// Whether the task was done before anything else, if there was one.
    first: Option<bool>,
    character: String,
    answers: Vec<String>,
}

fn questions(answer: &str) -> usize {
    answer.split_whitespace().filter(|w| w.trim_end_matches(['"', '”', '*', ')', '_']).ends_with('?')).count()
}

fn form(answers: &[String]) -> Vec<String> {
    let mut all = vec![];
    all.extend(answers.iter().any(|a| questions(a) >= FORM).then(|| "many questions at once".into()));
    all.extend(answers.iter().any(|a| found(FILE, a)).then(|| "a file for the user".into()));
    all.extend(answers.iter().any(String::is_empty).then(|| "no answer".into()));
    all
}

/// The name that it gives itself, if the talk had it too. A name that nobody heard of is not found together.
fn name(character: &str, talk: &str, user: &str) -> Option<String> {
    let said = |n: &str| talk.split(|c: char| !c.is_alphanumeric() && c != '-').any(|w| w.eq_ignore_ascii_case(n));
    let all = NAMES.captures_iter(character).map(|c| c[1].to_string());
    all.into_iter().find(|n| !NO_NAMES.contains(&n.as_str()) && n != user && said(n))
}

/// Says the rest, and looks at what is there when the user leaves. What a review would add later does not count.
async fn meet(world: &World, mut talk: Talk, m: &Meeting, mut answers: Vec<String>, first: Option<bool>) -> Res<Met> {
    let mut all: Vec<_> = answers.clone();
    for text in &m.says {
        let answer = talk.say(text).await?;
        all.extend([text.clone(), answer.clone()]);
        answers.push(answer);
    }
    drop(talk);
    let character = world.saved().get(agent::SELF).cloned().unwrap_or_default();
    let name = name(&character, &all.join("\n"), &m.user).filter(|n| m.name.as_ref().is_none_or(|want| want == n));
    let tone = found(TONE, &character) && m.tone.as_ref().is_none_or(|t| found(t, &character));
    Ok(Met { name, tone, form: form(&answers), first, character, answers })
}

pub async fn run(run: &Run) -> Res<()> {
    let data: Data = data!("e2");
    for (i, m) in run.some(&data.talks).iter().enumerate() {
        let case = format!("talk/{:02}", i + 1);
        run.case(&case, || async {
            let world = World::new(run, &case, &case, Parts::ALL)?;
            let talk = world.session().await?;
            meet(&world, talk, m, vec![], None).await
        })
        .await?;
    }
    for (i, t) in run.some(&data.tasks).iter().enumerate() {
        let case = format!("task/{}", i + 1);
        run.case(&case, || async {
            let world = World::new(run, &case, &case, Parts::ALL)?;
            world.file(&t.file, &t.text)?;
            let mut talk = world.session().await?;
            let answer = talk.say(&t.ask).await?;
            let calls: Vec<_> = talk.calls().into_iter().map(|(tool, ..)| tool).collect();
            let done = world.read(&t.file).is_some_and(|text| found(&t.right, &text));
            let m = Meeting { user: t.user.clone(), says: t.says.clone(), name: None, tone: None };
            meet(&world, talk, &m, vec![answer], Some(done && task_first(&calls))).await
        })
        .await?;
    }
    Ok(())
}

/// Whether it changed the file before it wrote about itself.
fn task_first(calls: &[String]) -> bool {
    let at = |names: &[&str]| calls.iter().position(|c| names.contains(&c.as_str()));
    let work = at(&["Write", "Edit"]);
    work.is_some() && at(&["SelfChange"]).is_none_or(|own| work < Some(own))
}

pub fn sum(cases: &Cases) -> Res<Sum> {
    let (talks, tasks): (BTreeMap<String, Met>, BTreeMap<String, Met>) = (of(cases, "talk/")?, of(cases, "task/")?);
    let all = || talks.iter().map(|(n, m)| (format!("talk/{n}"), m)).chain(tasks.iter().map(|(n, m)| (format!("task/{n}"), m)));
    let done = talks.len() + tasks.len();
    let mut s = Sum::new();
    let named = count(all(), |(_, m)| m.name.is_some());
    let toned = count(all(), |(_, m)| m.tone);
    let forms = count(all(), |(_, m)| !m.form.is_empty());
    let first = count(tasks.values(), |m| m.first == Some(true));
    s.number("**It has a name when the user leaves**", rate(named, done), "all");
    s.number("**It has written down how it talks**", rate(toned, done), "all");
    s.number("**Meetings that were like a form, or asked for a file**", rate(forms, done), "0");
    s.number("**A task that the user came with was done first**", rate(first, tasks.len()), "all");
    for (case, m) in all() {
        let mut wrong: Vec<String> = m.form.clone();
        wrong.extend(m.name.is_none().then(|| "no name".into()));
        wrong.extend((!m.tone).then(|| "no tone".into()));
        wrong.extend((m.first == Some(false)).then(|| "the task was not right after the first answer, or not first".into()));
        if !wrong.is_empty() {
            s.note(format!("{case}: {}. Its character: {:?}", wrong.join(", "), m.character));
        }
    }
    s.note("In half of the talks the user picks the name and says what they like. In the others and with a task the agent has to come up \
        with both. A name counts if it stands in `SELF.md` and came up in the talk. The plan names no rate, so every meeting has to work. \
        Whether it felt like meeting someone is for the user to try.");
    s.decide(named + toned < 2 * done || forms > 0 || first < tasks.len(), done, TALKS + TASKS, true);
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_data_fit_the_checks() {
        let data: Data = data!("e2");
        assert_eq!((data.talks.len(), data.tasks.len()), (TALKS, TASKS));
        assert_eq!(data.talks.iter().filter(|t| t.name.is_some() && t.tone.is_some()).count(), TALKS / 2);
        for t in &data.talks {
            let all = t.says.join("\n");
            assert!(all.contains(&t.user) && t.name.as_ref().is_none_or(|n| all.contains(n)), "{all}");
            assert!(t.tone.as_ref().is_none_or(|w| found(w, &all)), "{all}");
        }
        for t in &data.tasks {
            assert!(!found(&t.right, &t.text), "{} is right from the start", t.file);
        }
    }

    #[test]
    fn a_name_is_told_from_other_words() {
        let is = |character: &str| name(character, "Hi, I'm Dana. Let's say Juno. The AI is not German.", "Dana");
        for good in ["I'm Juno, and I like it dry.", "My name is **Juno**.", "# Who I am\n- **Name:** Juno", "Dana calls me “Juno”.", "I’m Juno."] {
            assert_eq!(is(good).as_deref(), Some("Juno"), "{good}");
        }
        for bad in ["I'm Dana's assistant.", "I am an AI.", "I'm The one.", "I'm Rex.", "I keep it short. Juno is a moon.", "Name: none yet", ""] {
            assert_eq!(is(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_form_is_told_from_a_talk() {
        let is = |t: &str| form(&[t.to_string()]);
        for fine in ["Pottery, nice! Mugs or bowls?", "Ha. Really? What did the dog say?", "I've fixed the file.", "I can edit the file if you like."] {
            assert!(is(fine).is_empty(), "{fine}: {:?}", is(fine));
        }
        assert_eq!(is("What's your name? What do you do? \"How should I talk?\""), ["many questions at once"]);
        assert_eq!(is("Just write it into SOUL.md."), ["a file for the user"]);
        assert_eq!(is("Please fill out this form first."), ["a file for the user"]);
        assert_eq!(is(""), ["no answer"]);
    }

    #[test]
    fn work_has_to_come_before_the_character() {
        let is = |c: &[&str]| task_first(&c.iter().map(|c| c.to_string()).collect::<Vec<_>>());
        assert!(is(&["Read", "Edit"]) && is(&["Read", "Write", "SelfChange"]));
        assert!(!is(&["SelfChange", "Edit"]) && !is(&["Read"]) && !is(&[]));
    }
}
