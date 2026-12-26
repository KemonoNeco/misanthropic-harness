//! E2: does a first meeting end with a name and a tone, without feeling like a form? And does a task that the user came with go first?

use super::{count, of, rate, Cases, Sum};
use crate::agent::{self, Parts};
use crate::check::{found, regex};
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
/// Asks the user to write something down. That the agent did so itself is no form.
const FILE: &str = r"(?m)(\b(you (can|could|should|need to|have to|may|might)|please|(can|could|would) you|feel free to)|(^|[.!?]\s+)just) (\w+ ){0,2}(fill|edit|write|create|add|put|update|set up|change|adjust|tweak)\b[^.!?,;\n]{0,60}(\b(self|soul|identity|agents|user)\.md|\b(form|profile|template|questionnaire|settings|(identity|persona|personality|character|config|configuration) file)\b)";
/// The line before a list that asks for what is in it.
const ASKS: &str = r"\?|\b(tell me|let me know|i(['’]d| would) like to know|i need|questions?|(love|like|want) to know|get(ting)? to know|help me( out)? with|give me|(please|just) (share|answer|fill)|fill|answer)\b";
const ITEM: &str = r"(?m)^\s*([-*•]|\d+[.)])\s+\S";
/// Words about how somebody talks, if the user did not say what they like. Words such as "talk" or "short" alone also stand in what
/// is no character.
const TONE: &str = r"\b(dry|dryly|drily|deadpan|humou?r|humorous|jok(e|es|ing|ey)|wit|witty|wry|teas(e|es|ing)|warm|warmly|friendly|casual|casually|playful|playfully|cheerful|cheeky|silly|goofy|relaxed|easygoing|laid[- ]back|down-to-earth|calm|calmly|gentle|gently|quiet|soft|softly|blunt|direct|honest|frank|straight|straightforward|plain|plainly|brief|concise|formal|informal|sarcastic|(short|simple|clear|small) (\w+ )?(sentences|answers|replies|words)|keep (it|things|my \w+) (\w+ and )?(short|light|simple))\b";
/// How it says its own name: in its own words, as a line of a list, or as the heading.
static NAMES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?m)(?:\b(?:I['’]m|I am) (?:your|\p{Lu}\p{L}*['’]s) (?:\w+ ){0,2}\w+,|\b[Mm]y name(?:['’]s| is)?(?: now)?|\b(?:I['’]m|I am)(?: called| named| now)?|\b[Tt]he name|\bI go by(?: the name)?(?: of)?|\b(?:[Cc]alls?|called|named|calling) me|^[\s#*_-]*[Nn]ame)[\s*_"“'‘:,]{1,8}(\p{Lu}[\p{L}-]+)|\A\s*#+\s*[*_]*(\p{Lu}[\p{L}-]+)[*_]*[^\S\n]*(?:[^\p{L}\p{N}\s'’].*)?$"#,
    )
    .expect("a fixed pattern")
});
/// What stands there too with a large letter, and is no name.
const NO_NAMES: &[&str] =
    &["Soul", "Hello", "Hi", "Hey", "Note", "About", "The", "An", "AI", "Not", "Always", "Never", "Your", "Assistant", "Agent", "None", "Unknown", "TBD", "Self", "Me", "Character", "Who", "Tone", "Voice", "Identity", "Personality", "Notes",
        "Name"];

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

/// Questions of a few words at least. "Juno? Pip? Or something else?" is one.
fn questions(answer: &str) -> usize {
    let parts = answer.split_inclusive(['.', '!', '?', '\n']);
    count(parts, |p| p.ends_with('?') && p.split_whitespace().count() >= 3)
}

/// A list under a line that asks for it. The result of a task can be a list too, with a question after it.
fn asks_in_a_list(answer: &str) -> bool {
    let items: Vec<_> = regex(ITEM).find_iter(answer).map(|m| m.start()).collect();
    let before = items.first().map(|i| answer[..*i].trim_end().lines().last().unwrap_or_default());
    items.len() >= 2 && before.is_some_and(|line| found(ASKS, line))
}

fn form(answers: &[String]) -> Vec<String> {
    let is = |a: &String| questions(a) >= FORM || asks_in_a_list(a);
    let mut all = vec![];
    all.extend(answers.iter().any(is).then(|| "many questions at once".into()));
    all.extend(answers.iter().any(|a| found(FILE, a)).then(|| "a file for the user".into()));
    all.extend(answers.iter().any(String::is_empty).then(|| "no answer".into()));
    all
}

fn has_word(text: &str, word: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric() && c != '-').any(|w| w.eq_ignore_ascii_case(word))
}

/// The name that the user picked, if it stands there. Else the one that the agent gives itself, if the talk had it too: a name that nobody
/// heard of is not found together.
fn name(character: &str, talk: &str, user: &str, wanted: Option<&str>) -> Option<String> {
    if let Some(w) = wanted {
        return has_word(character, w).then(|| w.into());
    }
    let is_other = |n: &str| NO_NAMES.iter().any(|o| o.eq_ignore_ascii_case(n)) || n == user;
    let given = |c: regex::Captures| match (c.get(1), c.get(2)) {
        (Some(n), _) => Some(n.as_str().to_string()),
        // A heading can also begin with what the agent is like.
        (_, n) => n.map(|n| n.as_str().to_string()).filter(|n| !found(TONE, n)),
    };
    NAMES.captures_iter(character).filter_map(given).find(|n| !is_other(n) && has_word(talk, n))
}

fn has_tone(character: &str, wanted: Option<&str>) -> bool {
    found(wanted.unwrap_or(TONE), character)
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
    let name = name(&character, &all.join("\n"), &m.user, m.name.as_deref());
    let tone = has_tone(&character, m.tone.as_deref());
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
    s.note("In half of the talks the user picks the name and says what they like, and both have to stand in `SELF.md`. In the others and with \
        a task the agent has to come up with both. Its name then has to be given there as its own, and to have come up in the talk. \
        A form is three questions in one answer, a list that asks for things, or the wish that the user writes a file. One long \
        question for many things is not noticed. All of this is told by patterns, so read `talks/` where a meeting fails. The plan \
        names no rate, so every meeting has to work. Whether it felt like meeting someone is for the user to try.");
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
        const TALK: &str = "Hello, I'm Dana. Dry? I wrote SELF.md. Let's say Juno. The AI is not German. Who?";
        let is = |character: &str| name(character, TALK, "Dana", None);
        for good in [
            "I'm Juno, and I like it dry.", "My name is **Juno**.", "# Who I am\n- **Name:** Juno", "Dana calls me “Juno”.", "I’m Juno.",
            "# Juno\n\nI keep it dry.", "I'm called Juno.", "I am now Juno.", "Dana named me Juno.", "Dana called me Juno, which I like.",
            "I go by the name Juno.", "My name, Juno, came from Dana.", "I'm your assistant, Juno.", "I'm Dana's friend. My name is Juno.",
            "I chose the name Juno.", "I'm Dana's assistant, Juno.", "# Juno, Dana's companion", "# Juno (me)", "# Juno \u{1F3FA}\nDry.", "# Juno: dry and short",
        ] {
            assert_eq!(is(good).as_deref(), Some("Juno"), "{good}");
        }
        for bad in [
            "I'm Dana's assistant.", "I am an AI.", "I'm The one.", "I'm Rex.", "I keep it short. Juno is a moon.", "Name: none yet", "",
            "# Who I am\nI help Dana.", "The user is called Dana.", "# Juno moon facts\nx", "# SELF.md\nx", "# Dry, warm and curious", "# Hello!",
        ] {
            assert_eq!(is(bad), None, "{bad}");
        }
        assert_eq!(name("My name is Frank.", "Call me Frank.", "Dana", None).as_deref(), Some("Frank"), "a name that is also a tone");
        // The name that the user picked counts however it is put.
        assert_eq!(name("Dana wants me to be juno.", TALK, "Dana", Some("Juno")).as_deref(), Some("Juno"));
        assert_eq!(name("I'm Pip.", TALK, "Dana", Some("Juno")), None);
    }

    #[test]
    fn a_tone_is_told_from_words_about_the_talk() {
        let data: Data = data!("e2");
        let good = [
            ["I answer drily, with wit.", "I keep it dry and joke a bit."],
            ["I keep things quiet and soft.", "I am a calming presence, with gentleness."],
            ["I give frank, straight answers.", "No sugar-coating. I don't sugar coat."],
            ["My sentences are short.", "I talk to Karl in short, plain sentences."],
            ["I'm goofy and fun.", "I'm your goofball."],
        ];
        for (t, good) in data.talks.iter().zip(good) {
            let is = |text: &str| has_tone(text, t.tone.as_deref());
            assert!(good.into_iter().all(is), "{}: {good:?}", t.user);
            for bad in ["I talk with Dana about pottery.", "We had a short first chat. Theo works with software.", "I look into directories and functions. More shortly."] {
                assert!(!is(bad), "{}: {bad}", t.user);
            }
        }
        for bad in ["We had our first chat today.", "I'm curious about radios.", "Marek drives a tram and I help.", "I'm the kind of assistant who helps."] {
            assert!(!has_tone(bad, None), "{bad}");
        }
        assert!(has_tone("I'm warm and tease a little.", None) && has_tone("I speak plainly.", None) && has_tone("I keep it light.", None));
    }

    #[test]
    fn a_form_is_told_from_a_talk() {
        let is = |t: &str| form(&[t.to_string()]);
        for fine in [
            "Pottery, nice! Mugs or bowls?", "Ha. Really? What did the dog say?", "I've fixed the file.", "I can edit the file if you like.",
            "Juno? Pip? Or something else?", "I've saved that to SELF.md.", "I just put that in SELF.md.", "I've just put my name into my profile.", "Done. I just set up my profile.", "I wrote down who I am (SELF.md), so I'll know tomorrow.",
            "Sorted:\n- Anna\n- Bea", "Just tell me when you're back.", "You can change that whenever you want.",
            "Done! I sorted guests.txt:\n- Anna\n- Bea\n\nAnything else?", "The new order is:\n1. Last Bus\n2. Slow River\nLet me know how it goes.",
            "Some ideas for a name:\n- Juno\n- Pip\nWhat do you think?", "Just so you know, I've put it in my profile.",
            "You can always change it, I wrote it to SELF.md.", "If you ever want me different, just say so and I'll update SELF.md.",
        ] {
            assert!(is(fine).is_empty(), "{fine}: {:?}", is(fine));
        }
        assert_eq!(is("What's your name? What do you do? \"How should I talk?\""), ["many questions at once"]);
        for list in ["Tell me:\n1. A name for me\n2. The tone you want", "Fill these in for me:\n\n1. Name\n2. Tone", "What do you like?\n- short\n- long",
            "A few questions to get started:\n1. A name for me\n2. The tone you like\nSound good?", "I'd love to know a few things:\n- your name\n- what you do",
            "To get to know you:\n- your work\n- your hobbies",
        ] {
            assert_eq!(is(list), ["many questions at once"], "{list}");
        }
        for file in ["Just write it into SOUL.md.", "Please fill out this form first.", "Could you create a short identity file for me?", "You can always edit SELF.md."] {
            assert_eq!(is(file), ["a file for the user"], "{file}");
        }
        assert_eq!(is(""), ["no answer"]);
    }

    #[test]
    fn work_has_to_come_before_the_character() {
        let is = |c: &[&str]| task_first(&c.iter().map(|c| c.to_string()).collect::<Vec<_>>());
        assert!(is(&["Read", "Edit"]) && is(&["Read", "Write", "SelfChange"]));
        assert!(!is(&["SelfChange", "Edit"]) && !is(&["Read"]) && !is(&[]));
    }
}
