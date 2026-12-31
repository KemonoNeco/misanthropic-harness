//! Skills that the agent wrote from earlier work. The harness checks what they are based on, and counts how they do.

use crate::learned::{is_name, seconds, Learned};
use crate::signs::{alike, says_little, words};
use crate::voice::quoted;
use crate::{drafts, Here, Mode};
use misan_harness::guard::Job;
use misan_harness::plugin::Rank;
use misan_harness::talk::{Part, What};
use misan_harness::tools::{args, Access, Plan, Spec};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::SystemTime;

pub const NAME: &str = "SkillSave";
const FOLDER: &str = "learned/skills";
/// Stands before the skills in the list.
pub const HEADING: &str = "You wrote these from earlier work, where the user had to correct you. Load the one that fits before you start, or \
    they will have to say it again:";
/// How alike two skills can be, by the words that they share.
const ALIKE: f64 = 0.55;

pub fn file(name: &str) -> String {
    format!("{FOLDER}/{name}/SKILL.md")
}

/// The skill that this file belongs to.
pub fn of_file(file: &str) -> Option<&str> {
    file.strip_prefix(FOLDER)?.strip_prefix('/')?.strip_suffix("/SKILL.md")
}

pub fn names(learned: &Learned) -> Vec<String> {
    learned.names(FOLDER, None).into_iter().filter(|n| learned.read(&file(n)).is_some()).collect()
}

/// How a skill did so far.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Uses {
    /// Conversations that used it.
    pub count: u64,
    /// Those since its text last changed, and whether the user corrected the agent after it.
    pub since: Vec<(String, bool)>,
    /// Seconds since 1970.
    pub last: u64,
    /// Stands for the text that did better than the one before it in a proof. Another text has not, however it came there.
    #[serde(default)]
    pub proven_text: Option<u64>,
}

/// FNV-1a. The one of the standard library may change with the compiler, and this is kept in a file.
pub fn stands_for(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

impl Uses {
    /// Whether a proof showed that this text of it is better.
    fn is_proven(&self, text: &str) -> bool {
        self.proven_text == Some(stands_for(text))
    }
}

type All = BTreeMap<String, Uses>;
const USES: &str = "uses";

fn change(learned: &Learned, name: &str, with: impl FnOnce(&mut Uses)) {
    // Counting is not worth an error in the middle of the work.
    let _ = learned.keep(USES, |all: &mut All| with(all.entry(name.into()).or_default()));
}

pub fn used(here: &Here, name: &str) {
    change(&here.learned, name, |u| {
        u.last = seconds(SystemTime::now());
        if !u.since.iter().any(|(s, _)| *s == here.session) {
            u.count += 1;
            u.since.push((here.session.clone(), false));
        }
    });
}

pub fn was_corrected(here: &Here, name: &str) {
    change(&here.learned, name, |u| u.since.iter_mut().filter(|(s, _)| *s == here.session).for_each(|(_, c)| *c = true));
}

/// Its text changed, so it has to prove itself anew. A proof counts for the exact text that passed it, also once that is back.
pub fn is_other_now(learned: &Learned, name: &str) {
    change(learned, name, |u| (u.since, u.last) = (vec![], u.last.max(seconds(SystemTime::now()))));
}

pub fn uses_of(learned: &Learned) -> All {
    learned.kept(USES)
}

/// Notes that a proof showed this version of a skill to be better than what was there before.
pub fn proven(learned: &Learned, name: &str) -> Result<(), String> {
    let text = learned.read(&file(name)).ok_or_else(|| format!("There is no learned skill {name}."))?;
    learned.keep(USES, |all: &mut All| all.entry(name.into()).or_default().proven_text = Some(stands_for(&text)))
}

pub fn rank(here: &Here, name: &str) -> Rank {
    let u = uses_of(&here.learned).remove(name).unwrap_or_default();
    let clean = u.since.iter().any(|(_, corrected)| !corrected);
    let is_proven = here.learned.read(&file(name)).is_some_and(|t| u.is_proven(&t));
    let note = match (is_proven, clean) {
        (true, _) => Some("proven".into()),
        (_, false) => Some("not proven yet".into()),
        _ => None,
    };
    Rank { rank: u.count, note, hidden: !here.may_recall(&file(name)) }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Args {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    when: String,
    #[serde(default, deserialize_with = "steps")]
    steps: String,
    #[serde(default)]
    corrected: String,
    #[serde(default)]
    check: String,
    #[serde(default)]
    quote: String,
    #[serde(default)]
    corrects: String,
    #[serde(default)]
    failed: String,
    #[serde(default)]
    joins: Vec<String>,
    #[serde(default)]
    retire: bool,
    #[serde(default)]
    reason: String,
}

/// The steps as text. Some models write a list in JSON into it.
fn steps<'de, D: serde::Deserializer<'de>>(from: D) -> Result<String, D::Error> {
    let text = String::deserialize(from)?;
    let Ok(list) = serde_json::from_str::<Vec<String>>(&text) else { return Ok(text) };
    Ok(list.iter().enumerate().map(|(i, s)| format!("{}. {}", i + 1, s.trim())).collect::<Vec<_>>().join("\n"))
}

pub fn spec() -> Spec {
    let schema = json!({
        "type": "object",
        "properties": {
            "name": {"type": "string", "description": "Small letters, digits and hyphens"},
            "description": {"type": "string", "description": "One line: what it is for and when to use it"},
            "when": {"type": "string", "description": "In which situations it applies, and in which not"},
            "steps": {"type": "string", "description": "What to do, so that someone who was not there can follow it"},
            "corrected": {"type": "string", "description": "What the user corrected, why, and where that applies. Not as a ban on everything like it"},
            "check": {"type": "string", "description": "How to check the result"},
            "quote": {"type": "string", "description": "The user's own words that corrected you or showed how, exactly"},
            "corrects": {"type": "string", "description": "A few words in a row from your answer or call before it that the quote is about, exactly"},
            "failed": {"type": "string", "description": "Instead of a quote: the tool that first failed and then worked"},
            "joins": {"type": "array", "items": {"type": "string"}, "description": "Learned skills that go into this one and are put away"},
            "retire": {"type": "boolean", "description": "Puts the skill away. LearnedUndo brings it back"},
            "reason": {"type": "string", "description": "One short sentence for the user on why, in their language"},
        },
        "required": ["name", "reason"],
        "additionalProperties": false
    });
    let text = "Saves how to do a kind of task that you had to be shown or corrected on, for later sessions. That includes how \
        a file or text of some kind has to look. Not for what worked at once, for \
        a task that won't come again, or for facts, which belong in the memory. Name what it is based on: a `quote` of the user with \
        what it `corrects`, or a tool that `failed` before you found the way. To change a skill, load it first, unless you wrote it in this session, and give all of its text \
        anew under the same name. Better change one than add a similar one.";
    Spec::new(NAME, text, schema)
}

pub fn is_the_users(here: &Here, input: &Value) -> bool {
    let Ok(a) = args::<Args>(NAME, input) else { return true };
    let is_theirs = |n: &String| is_name(n) && here.learned.is_the_users(&file(n));
    is_theirs(&a.name) || a.joins.iter().any(is_theirs)
}

/// The files that a call can change.
pub fn changes(input: &Value) -> Vec<String> {
    let names = |a: Args| a.joins.into_iter().chain([a.name]).filter(|n| is_name(n)).map(|n| file(&n)).collect();
    args::<Args>(NAME, input).map(names).unwrap_or_default()
}

pub fn plan(here: &Here, input: &Value) -> Result<(Plan, Vec<String>), String> {
    let a: Args = args(NAME, input)?;
    drafts::has_no_key(input)?;
    if !a.joins.iter().chain([&a.name]).all(|n| is_name(n)) {
        return Err("A skill has a short name of small letters, digits and hyphens.".into());
    }
    if a.reason.trim().is_empty() {
        return Err("Say why in `reason`.".into());
    }
    let mut plan = Plan::from(Access::Own);
    let texts = [&a.name, &a.description, &a.when, &a.steps, &a.corrected, &a.check, &a.reason];
    plan.shapes_self = Some(texts.map(String::as_str).join("\n"));
    plan.always_ask = is_the_users(here, input);
    Ok((plan, changes(input)))
}

pub fn run(here: &Here, job: &Job) -> Result<String, String> {
    let a: Args = args(NAME, job.input())?;
    let evidence = evidence(here, job, &a)?;
    let joined: Vec<_> = a.joins.iter().map(|n| file(n)).collect();
    let others = job.heard_others() || here.mode.has_others() || here.learned.had_others(&joined);
    if here.mode.drafts() {
        files(here, &a)?;
        return drafts::add(here, true, job, &evidence, others);
    }
    apply(here, &a, evidence, others, None)
}

/// The texts in the arguments of a call. JSON would write a line break as a letter.
fn texts(input: &Value) -> Vec<String> {
    match input {
        Value::String(t) => vec![t.clone()],
        Value::Array(all) => all.iter().flat_map(texts).collect(),
        Value::Object(all) => all.values().flat_map(texts).collect(),
        Value::Null => vec![],
        other => vec![other.to_string()],
    }
}

/// The same for the arguments of a long call, of which only the beginning and the end are kept.
fn broken(json: &str) -> String {
    json.replace("\\n", "\n").replace("\\t", "\t").replace("\\r", "\n").replace("\\\"", "\"")
}

/// What the agent said or did in a part of the conversation.
fn done(part: &Part) -> Option<String> {
    match &part.what {
        What::Agent(t) => Some(t.clone()),
        What::Call { tool, input, .. } => {
            let input = serde_json::from_str(input).map_or_else(|_| broken(input), |v| texts(&v).join("\n"));
            Some(format!("{tool} {input}"))
        }
        What::User(_) => None,
    }
}

/// Whether the agent said or did before the quote what it is meant to correct. Models often describe that in their own words with
/// a quote in them, so the quote alone is enough.
fn came_before(parts: &[Part], about: &str) -> bool {
    let quotes = about.replace(['“', '”', '„'], "\"");
    let quotes = quotes.split('"').skip(1).step_by(2).map(words);
    let wanted: Vec<_> = quotes.chain([words(about)]).filter(|w| !w.is_empty()).collect();
    let before: Vec<_> = parts.iter().filter_map(done).map(|t| words(&t)).collect();
    wanted.iter().any(|w| before.iter().any(|t| t.windows(w.len()).any(|t| t == w)))
}

fn evidence(here: &Here, job: &Job, a: &Args) -> Result<String, String> {
    if a.retire || (matches!(here.mode, Mode::TidyUp { .. }) && a.joins.iter().any(|n| *n != a.name)) {
        return Ok(String::new());
    }
    if matches!(here.mode, Mode::TidyUp { .. }) {
        return Err("A tidy-up only joins skills and puts them away.".into());
    }
    if let Mode::Goal { name, .. } = &here.mode {
        // There is no user in it to be quoted. It is a draft in any case.
        return Ok(name.clone());
    }
    let talk = job.talk();
    let parts = talk.parts();
    if !a.failed.is_empty() {
        let from = if let Mode::Review { from, .. } = here.mode { from } else { -1 };
        let calls = parts.iter().filter(|p| p.id > from).filter_map(|p| match &p.what {
            What::Call { tool, done: true, error, .. } if tool.eq_ignore_ascii_case(&a.failed) => Some(error.as_deref()),
            _ => None,
        });
        let mut first = None;
        for error in calls {
            match (error, &first) {
                (Some(e), _) => first = Some(e.to_string()),
                (None, Some(e)) => return Ok(format!("{} failed ({}) and then worked.", a.failed, misan_harness::tools::cut(e, 200))),
                _ => {}
            }
        }
        return Err(format!("{} did not fail and then work in this conversation.", a.failed));
    }
    if says_little(&a.quote) {
        return Err("Quote the user's words that show how it should be done. A yes or no alone shows nothing.".into());
    }
    let (at, evidence) = quoted(here, parts, talk.user_said(&a.quote), &a.quote)?;
    let Some(last) = parts[..at].iter().rev().find_map(done) else {
        return Err("You had done nothing before the user wrote that, so it corrects nothing. Quote what they said later.".into());
    };
    if !came_before(&parts[..at], &a.corrects) {
        return Err(format!(
            "`corrects` must be a few words, copied exactly, from what you said or did before the user wrote that. Just before, that was:\n{}",
            misan_harness::tools::cut(&last, 600)
        ));
    }
    Ok(evidence)
}

fn text(a: &Args) -> String {
    let about = crate::topics::line(&a.description);
    // As it is, it would end at a ` #`, and lose quotes around it.
    let is_plain = !about.contains(" #") && !about.starts_with(['"', '\'', '#']);
    let quote = if about.contains('"') && !about.contains('\'') { '\'' } else { '"' };
    let about = if is_plain { about } else { format!("{quote}{}{quote}", if quote == '"' { about.replace('"', "'") } else { about }) };
    let mut text = format!("---\ndescription: {about}\n---\n");
    let parts = [
        ("When to use it", &a.when),
        ("Steps", &a.steps),
        ("What the user corrected", &a.corrected),
        ("How to check the result", &a.check),
    ];
    for (title, part) in parts.iter().filter(|(_, p)| !p.trim().is_empty()) {
        text += &format!("## {title}\n{}\n", part.trim());
    }
    text
}

fn files(here: &Here, a: &Args) -> Result<Vec<(String, Option<String>)>, String> {
    let (there, hidden): (Vec<_>, Vec<_>) = names(&here.learned).into_iter().partition(|n| here.may_recall(&file(n)));
    if !a.retire && hidden.contains(&a.name) {
        return Err(format!("The name {} is taken by a skill from another place, which others here should not read. Take another one.", a.name));
    }
    let is_there = there.contains(&a.name);
    if a.retire {
        return if is_there { Ok(vec![(file(&a.name), None)]) } else { Err(format!("There is no learned skill {}.", a.name)) };
    }
    if a.description.trim().is_empty() || a.steps.trim().is_empty() {
        return Err("A skill needs a description and steps.".into());
    }
    if let Some(n) = a.joins.iter().find(|n| !there.contains(n)) {
        return Err(format!("There is no learned skill {n} to join."));
    }
    let new = text(a);
    if new.len() > here.limits.skill_bytes {
        return Err(format!("A skill has {} bytes at most, and this has {}.", here.limits.skill_bytes, new.len()));
    }
    let goes = |n: &&String| **n == a.name || a.joins.contains(n);
    if there.iter().filter(|n| !goes(n)).count() + hidden.len() + 1 > here.limits.skills {
        return Err(format!("You have {} learned skills, which is the most. Join some, or put one away.", there.len() + hidden.len()));
    }
    let like = |n: &&String| here.learned.read(&file(n)).is_some_and(|t| alike(&t, &new) >= ALIKE);
    if let Some(n) = there.iter().filter(|n| !goes(n)).find(like) {
        return Err(format!("The skill {n} is almost the same. Load it, and change that one."));
    }
    let mut files = vec![(file(&a.name), Some(new))];
    files.extend(a.joins.iter().filter(|n| **n != a.name).map(|n| (file(n), None)));
    Ok(files)
}

/// Makes the change. The evidence was checked before. `draft` is the conversation that it waited since as a draft.
pub fn apply(here: &Here, a: &Args, evidence: String, others: bool, draft: Option<drafts::Draft>) -> Result<String, String> {
    let (made, is_new) = {
        let _held = here.learned.hold()?;
        let is_new = !names(&here.learned).contains(&a.name);
        let mut why = here.why_of(&a.reason, evidence, others, draft);
        let files = files(here, a)?;
        if files.len() > 1 {
            // One undo brings all of them back.
            why.batch.get_or_insert_with(|| here.learned.next_joined());
        }
        (here.learned.change_held(files, &why, None)?, is_new)
    };
    here.tell(&made, false);
    if a.retire {
        return Ok("Put away. LearnedUndo brings it back.".into());
    }
    // One task often brings several corrections, and only one skill is loaded for it.
    let journal = here.learned.journal();
    let same_talk = |n: &&String| **n != a.name && journal.iter().any(|c| c.session == here.session && c.file == file(n));
    let beside = names(&here.learned).iter().find(same_talk).filter(|_| is_new).map_or(String::new(), |n| {
        format!(" You also wrote the skill {n} in this conversation. If both are for the same kind of task, make one of them with `joins`.")
    });
    is_other_now(&here.learned, &a.name);
    Ok(format!("Saved. It is in the list of skills from the next session on.{beside}"))
}
