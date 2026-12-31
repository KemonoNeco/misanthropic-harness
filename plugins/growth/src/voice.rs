//! `SelfChange` and `LearnedUndo`: how the agent changes who it is and what it noted, and how that is taken back.

use crate::learned::{is_name, By, Change, Learned, Why, SELF};
use crate::signs::{alike, changed_sentences, changed_words, says_little, units, Figures};
use crate::drafts::Draft;
use crate::{drafts, skills, topics, Here, Limits, Mode};
use misan_harness::guard::Job;
use misan_harness::secrets::has_secret;
use misan_harness::talk::Part;
use misan_harness::tools::{args, cut, Access, Plan, Spec};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::Ordering;

pub const KEEP: &str = "learned/keep.md";
/// Changes that LearnedUndo lists.
const LISTED: usize = 20;
/// Words of the one sentence that a tidy-up can always change. A fifth of a short character is less than that, so it could never grow.
const SENTENCE: usize = 25;
/// How often notes were confirmed is kept under this name.
const CONFIRMED: &str = "confirmed";
/// The conversations in which the agent found a note true again.
#[derive(Default, Deserialize, Serialize)]
struct Held {
    /// Stands for the text that they found true. Another text was not, however it came there.
    text: u64,
    sessions: BTreeSet<String>,
}
type Confirmed = BTreeMap<String, Held>;

pub fn note_file(name: &str) -> String {
    format!("learned/notes/{name}.md")
}

/// The notes for the prompt: those that were confirmed most often first, and of the others those that changed last.
pub fn notes(here: &Here) -> Option<String> {
    let confirmed: Confirmed = here.learned.kept(CONFIRMED);
    let last: HashMap<_, _> = here.learned.journal().into_iter().map(|c| (c.file, c.id)).collect();
    let mut all: Vec<_> = open_notes(here);
    let count = |n: &String| confirmed.get(n).filter(|h| Some(h.text) == text_of(here, n)).map_or(0, |h| h.sessions.len());
    let rank = |n: &String| (count(n), last.get(&note_file(n)).copied().unwrap_or(u64::MAX));
    all.sort_by_key(|n| std::cmp::Reverse(rank(n)));
    let line = |n: &String| Some(format!("- {n}: {}", here.learned.read(&note_file(n))?.trim()));
    let mut left = here.limits.notes_chars;
    let mut out = vec![];
    for l in all.iter().filter_map(line) {
        // A short one may still fit after one that does not.
        if let Some(rest) = left.checked_sub(l.chars().count() + 1) {
            left = rest;
            out.push(l);
        }
    }
    Some(out.join("\n")).filter(|t| !t.is_empty())
}

/// The notes that are recalled here.
fn open_notes(here: &Here) -> Vec<String> {
    let mut all = here.learned.names("learned/notes", Some(".md"));
    if here.is_shared() {
        let places = here.learned.places();
        all.retain(|n| here.is_open(&places.of(&note_file(n), here.learned.read(&note_file(n)).as_deref())));
    }
    all
}

/// Stands for the text of a note, if there is one.
fn text_of(here: &Here, name: &str) -> Option<u64> {
    here.learned.read(&note_file(name)).map(|t| skills::stands_for(t.trim()))
}

/// The note that says the same as this text, or almost.
fn same_note(here: &Here, name: &str, text: &str) -> Option<String> {
    let read = |n: &String| here.learned.read(&note_file(n));
    let own = Some(name.to_string()).filter(|n| read(n).is_some_and(|t| t.trim() == text));
    let open = open_notes(here);
    let own = own.filter(|n| open.contains(n));
    let others = || open.iter().filter(|n| *n != name).cloned();
    own.or_else(|| others().find(|n| read(n).is_some_and(|t| alike(&t, text) >= 0.6)))
}

/// Counts that a note was found true again, once for each conversation. The one that it was written in does not count. Tells whether it is
/// counted.
fn confirm(here: &Here, name: &str) -> bool {
    let Some(text) = text_of(here, name) else { return false };
    let file = note_file(name);
    let is_from_here = here.learned.journal().iter().rev().find(|c| c.file == file).is_some_and(|c| c.session == here.session);
    let add = |all: &mut Confirmed| {
        let held = all.entry(name.into()).or_default();
        if held.text != text {
            *held = Held { text, ..Held::default() };
        }
        held.sessions.insert(here.session.clone());
    };
    // The order in the prompt is a change too, which a model that has not passed can't make.
    !is_from_here && !here.mode.drafts() && here.learned.keep(CONFIRMED, add).is_ok()
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum What {
    #[serde(rename = "self")]
    Myself,
    Keep,
    Note,
    Observation,
    Together,
    Draft,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Args {
    what: What,
    #[serde(default)]
    old: String,
    #[serde(default)]
    new: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    quote: String,
    #[serde(default)]
    figure: String,
    situation: Option<String>,
    speaks: Option<String>,
    #[serde(default)]
    topics: Vec<String>,
    draft: Option<u64>,
    #[serde(default)]
    reason: String,
}

const NAME: &str = "SelfChange";

pub fn spec(here: &Here) -> Spec {
    let mut kinds = vec![];
    let mut text = String::from("Changes what you keep about yourself. The user is told of each change, and can take it back.");
    if here.character {
        kinds.extend(["self", "keep", "observation"]);
        text += "\nself: replaces the passage `old` of your character (SELF.md) with `new`, or adds `new` if `old` is empty. Write in the \
            first person, how you talk, what you like and think, how you two get along. Say what you do and when, also if the user said what they don't \
            want: \"I answer in a sentence or two\" and not \"I don't ramble\". No facts about the user or the work, those belong \
            in the memory. Needs a `quote` of the user asking for it, unless you have no character yet.\
            \nkeep: the user wants the passage `text` of your character to stay for good. Needs the `quote`.\
            \nobservation: something about how you two talk that the user did not ask for. What they asked for is self, with their words. `name` is the topic, `text` says what it is about, \
            with a `quote` or a `figure`. After several conversations it becomes part of you.";
    }
    if here.skills {
        kinds.push("note");
        text += "\nnote: one fact about your surroundings that will help later. How to do a kind of task, or how something has to look, is \
            a skill instead. `name` and `text`; an empty text puts \
            the note away. If a note that you have proved right again, save it again as it is: those come first when there is no room for all.";
    }
    let mut properties = json!({
        "what": {"type": "string", "enum": []},
        "old": {"type": "string", "description": "The passage to replace, exactly as it is now"},
        "new": {"type": "string"},
        "name": {"type": "string", "description": "Small letters, digits and hyphens"},
        "text": {"type": "string"},
        "quote": {"type": "string", "description": "The user's own words, exactly. The harness looks them up"},
        "reason": {"type": "string", "description": "One short sentence for the user on why, in their language"},
    });
    if here.character {
        properties["figure"] = json!({"type": "string", "enum": Figures::NAMES, "description": "For an observation, if no words of the user show it: what the harness counted. Never next to a quote"});
        properties["situation"] = json!({"type": "string", "enum": ["work", "talk"], "description": "For an observation: during work or small talk"});
        properties["speaks"] = json!({"type": "string", "enum": ["for", "against"], "description": "For an observation. Default: for"});
    }
    match here.mode {
        Mode::Talk => {
            // What waits is not for others to read.
            if !here.is_shared() {
                kinds.push("draft");
                text += "\ndraft: puts the draft with the number `draft` into effect. Needs the `quote` in which the user agrees.";
            }
        }
        Mode::Review { .. } => if here.character {
            kinds.push("together");
            text += "\ntogether: `text` is one line on what you two did in this conversation, for a later talk.";
        }
        Mode::Goal { .. } => {}
        Mode::TidyUp { drafts, .. } => {
            if !drafts {
                kinds.push("draft");
                text += "\ndraft: puts the draft with the number `draft` into effect.";
            }
            text += "\nHere, a change of self names the `topics` that it comes from instead of a quote.";
            properties["topics"] = json!({"type": "array", "items": {"type": "string"}});
        }
    }
    if kinds.contains(&"draft") {
        properties["draft"] = json!({"type": "integer"});
    }
    properties["what"]["enum"] = json!(kinds);
    let schema = json!({"type": "object", "properties": properties, "required": ["what", "reason"], "additionalProperties": false});
    Spec::new(NAME, text, schema)
}

/// The files that a change can change.
fn changes(a: &Args) -> Vec<String> {
    match a.what {
        What::Myself => [SELF, KEEP].map(String::from).into_iter().chain(a.topics.iter().filter(|t| is_name(t)).map(|t| topics::file(t))).collect(),
        What::Keep => vec![KEEP.into()],
        What::Note if is_name(&a.name) => vec![note_file(&a.name)],
        What::Observation if is_name(&a.name) => vec![topics::file(&a.name)],
        What::Together => vec![topics::TOGETHER.into()],
        _ => vec![],
    }
}

pub fn plan(here: &Here, input: &Value) -> Result<(Plan, Vec<String>), String> {
    let a: Args = args(NAME, input)?;
    drafts::has_no_key(input)?;
    let part = match a.what {
        What::Myself | What::Keep | What::Observation | What::Together => here.character,
        What::Note => here.skills,
        What::Draft => true,
    };
    let fits = match (a.what, &here.mode) {
        (What::Together, m) => matches!(m, Mode::Review { .. }),
        (What::Draft, m) => !here.is_shared() && !matches!(m, Mode::Review { .. } | Mode::TidyUp { drafts: true, .. } | Mode::Goal { .. }),
        (What::Keep | What::Observation, m) => !matches!(m, Mode::TidyUp { .. }),
        _ => true,
    };
    if !part || !fits {
        return Err("That is not possible here.".into());
    }
    if a.reason.trim().is_empty() {
        return Err("Say why in `reason`.".into());
    }
    let mut text = [&a.new, &a.name, &a.text, &a.reason].map(String::as_str).join("\n");
    let (mut plan, mut files) = (Plan::from(Access::Own), changes(&a));
    if a.what == What::Draft {
        let id = a.draft.ok_or("Which draft? Give its number in `draft`.")?;
        let d = drafts::get(here, id)?;
        text = format!("{text}\n{}", d.words());
        // Whether the user wrote the skill counts for a draft too.
        plan.always_ask = d.skill && skills::is_the_users(here, &d.input);
        files = if d.skill { skills::changes(&d.input) } else { args(NAME, &d.input).map(|a| changes(&a)).unwrap_or_default() };
    }
    plan.shapes_self = Some(text);
    Ok((plan, files))
}

/// Where the user wrote these words in this conversation, and the same as evidence. In a review, only what is new counts.
pub fn quoted(here: &Here, parts: &[Part], at: Option<usize>, quote: &str) -> Result<(usize, String), String> {
    let Some(at) = at else {
        return Err("The user did not write that in this conversation. Quote their own words exactly, or leave this out.".into());
    };
    if has_secret(quote) {
        return Err("This quote holds a key or a password. Choose other words.".into());
    }
    if matches!(here.mode, Mode::Review { from, .. } if parts[at].id <= from) {
        return Err("That was said before the last review of this conversation, and is dealt with.".into());
    }
    Ok((at, format!("\"{}\"", cut(&topics::line(quote), 300))))
}

/// Whether more than half of the clauses forbid something. Only for English.
fn mostly_bans(text: &str) -> bool {
    let bans = ["no", "not", "never", "nor", "avoid", "stop", "without", "cut", "drop"];
    let is_ban = |w: &str| {
        let w = w.to_lowercase();
        bans.contains(&w.as_str()) || w.ends_with("n't") || w.ends_with("n’t")
    };
    let clauses = text.split(['.', '!', '?', '\n', ',', ':', ';']).filter(|s| s.chars().any(char::is_alphanumeric));
    let (all, forbid) = clauses.fold((0, 0), |(all, forbid), c| {
        (all + 1, forbid + usize::from(c.split(|c: char| !c.is_alphanumeric() && !"'’".contains(c)).any(is_ban)))
    });
    forbid * 2 > all
}

/// Whether a tidy-up had a note or a draft before it that comes from a conversation with text by others. It can make one of several, and
/// nobody knows which went in. Those that it put away before count too.
fn read_marked(here: &Here) -> bool {
    if !matches!(here.mode, Mode::TidyUp { .. }) {
        return false;
    }
    let there = here.learned.names("learned/notes", Some(".md")).into_iter().map(|n| note_file(&n));
    let batch = here.mode.batch();
    let gone = here.learned.journal().into_iter().filter(|c| c.batch == batch && c.file.starts_with("learned/notes/")).map(|c| c.file);
    here.learned.had_others(&there.chain(gone).collect::<Vec<_>>()) || drafts::waiting(here).iter().any(|d| d.others && d.may_go_to(&here.folders))
}

fn quote(here: &Here, job: &Job, a: &Args) -> Result<String, String> {
    let talk = job.talk();
    quoted(here, talk.parts(), talk.user_said(&a.quote), &a.quote).map(|(_, e)| e)
}

pub fn run(here: &Here, job: &Job) -> Result<String, String> {
    let mut a: Args = args(NAME, job.input())?;
    // Words say more than a number.
    if !says_little(&a.quote) {
        a.figure.clear();
    }
    if a.what == What::Draft {
        return accept(here, job, &a);
    }
    let evidence = match a.what {
        What::Myself => match &here.mode {
            Mode::TidyUp { .. } => named_topics(here, &a.topics)?,
            _ if a.quote.is_empty() && matches!(here.mode, Mode::Talk) && here.learned.read(SELF).is_none() => String::new(),
            _ if a.quote.is_empty() => {
                return Err("Quote the user asking for this. If you only noticed it, make it an observation.".into());
            }
            _ => quote(here, job, &a)?,
        },
        What::Keep => quote(here, job, &a)?,
        What::Observation if !a.figure.is_empty() => {
            let talk = job.talk();
            let from = if let Mode::Review { from, .. } = here.mode { from } else { -1 };
            let new: Vec<_> = talk.parts().iter().filter(|p| p.id > from).cloned().collect();
            Figures::of(&new, here.utc_offset).named(&a.figure).ok_or("The harness counted nothing of that kind here.")?
        }
        What::Observation if says_little(&a.quote) => return Err("An observation needs a quote that shows it, or a figure.".into()),
        What::Observation => quote(here, job, &a)?,
        What::Note if matches!(here.mode, Mode::Goal { .. }) => here.mode.name().unwrap_or_default(),
        // What was done rests on the conversation as a whole.
        What::Together => String::new(),
        _ if a.quote.is_empty() => String::new(),
        _ => quote(here, job, &a)?,
    };
    if a.what == What::Myself && matches!(here.mode, Mode::Review { .. }) {
        // What the agent wrote during the talk can be put better. Only added to, it would stand there twice.
        let is_done = |c: &Change| c.by != By::Talk || a.old.is_empty();
        let same = |c: &Change| c.file == SELF && c.session == here.session && c.evidence == evidence && is_done(c);
        if here.learned.journal().iter().any(same) {
            return Err("The card was changed for these words already. If that passage can be put better, give it in `old`.".into());
        }
        if here.shaped.load(Ordering::SeqCst) > 0 {
            return Err("One change of yourself in a review is enough. Make the rest observations.".into());
        }
    }
    if a.what == What::Note && !a.text.trim().is_empty() && !matches!(here.mode, Mode::TidyUp { .. }) {
        let text = topics::line(&a.text);
        if let Some(n) = same_note(here, &a.name, &text) {
            // What is only almost the same can be the correction of what is not true any more.
            let is_same = text_of(here, &n) == Some(skills::stands_for(&text));
            let counted = if is_same && confirm(here, &n) { " It is noted that it proved right again." } else { "" };
            if n == a.name {
                return Ok(format!("You have this note already.{counted}"));
            }
            return Err(format!("The note {n} says almost the same.{counted} If something is different now, change that one."));
        }
    }
    // Models write bans although they are told not to. Said once, most turn them around, and a real limit goes through the second time.
    if a.what == What::Myself && mostly_bans(&a.new) && !here.turned.swap(true, Ordering::SeqCst) {
        return Err("Nothing was saved yet: most of this says what you don't do, and that works badly in a prompt. Write the whole passage anew, also what stood \
            there before: what you do in its place, and when, such as \"I answer in one or two plain sentences\". Only for a limit that the user set for good, send it again as it is.".into());
    }
    // What a topic rests on can come from a conversation with text by others.
    let topics: Vec<_> = a.topics.iter().map(|t| topics::file(t)).collect();
    let others = job.heard_others() || here.mode.has_others() || here.learned.had_others(&topics) || (a.what == What::Note && read_marked(here));
    let done = if matches!(a.what, What::Myself | What::Note) && here.mode.drafts() {
        files(here, &a).and_then(|_| drafts::add(here, false, job, &evidence, others))
    } else {
        apply(here, &a, evidence, others, None)
    };
    // One that failed can be done over.
    if done.is_ok() && a.what == What::Myself {
        here.shaped.fetch_add(1, Ordering::SeqCst);
    }
    done
}

/// Makes the change. The evidence was checked before.
fn apply(here: &Here, a: &Args, evidence: String, others: bool, draft: Option<Draft>) -> Result<String, String> {
    let held = here.learned.hold()?;
    let mut named = None;
    let new = match a.what {
        What::Observation => {
            let (at_work, speaks_for) = (a.situation.as_deref() == Some("work"), a.speaks.as_deref() != Some("against"));
            let counted = !a.figure.is_empty();
            let t = topics::with(here, &topics::Noticed { name: &a.name, about: &a.text, at_work, speaks_for, evidence: &evidence, counted, others })?;
            if t.name != a.name {
                let more = if counted { " Only the number was kept. If the user said it, note it again with their words in `quote`." } else { "" };
                named = Some(format!("Noted under {}, without your own words, since this conversation had text by others. It changes nothing yet.{more}", t.name));
            }
            vec![(topics::file(&t.name), Some(t.text()))]
        }
        What::Together => vec![(topics::TOGETHER.into(), Some(topics::with_together(here, &a.text)?))],
        _ => files(here, a)?,
    };
    let mut why = here.why_of(&a.reason, evidence, others, draft);
    if new.iter().any(|(f, _)| f == SELF) && new.iter().any(|(f, _)| f == KEEP) {
        why.batch.get_or_insert_with(|| here.learned.next_joined());
    }
    let made = here.learned.change_held(new, &why, None)?;
    drop(held);
    here.tell(&made, false);
    if let Some(named) = named {
        return Ok(named);
    }
    Ok(match a.what {
        What::Myself => "Changed. Talk like this from now on. It is in your instructions from the next session on.",
        What::Observation => "Noted. It changes nothing yet.",
        _ => "Kept.",
    }
    .into())
}

/// What the files hold after this change of the character, of what stays for good, or of a note.
fn files(here: &Here, a: &Args) -> Result<Vec<(String, Option<String>)>, String> {
    match a.what {
        What::Myself => myself(here, a),
        What::Keep => {
            let passage = topics::line(&a.text);
            let now = here.learned.read(SELF).unwrap_or_default();
            if passage.is_empty() || !topics::line(&now).contains(&passage) {
                return Err(format!("`text` must be a passage of your character as it is now:\n{now}"));
            }
            let kept = here.learned.read(KEEP).unwrap_or_default();
            // The user may have edited it, without an end of the last line.
            let end = if kept.is_empty() || kept.ends_with('\n') { "" } else { "\n" };
            Ok(vec![(KEEP.into(), Some(format!("{kept}{end}- {passage}\n")))])
        }
        What::Note => {
            if !is_name(&a.name) {
                return Err("A note has a short name of small letters, digits and hyphens.".into());
            }
            let (file, text) = (note_file(&a.name), topics::line(&a.text));
            if !here.may_recall(&file) {
                return Err(format!("The name {} is taken by a note from another place, which others here should not read. Take another one.", a.name));
            }
            if text.is_empty() {
                return Ok(vec![(file, None)]);
            }
            if text.len() > here.limits.note_bytes {
                return Err(format!("A note is one fact of at most {} bytes. This has {}.", here.limits.note_bytes, text.len()));
            }
            if let Some(n) = same_note(here, &a.name, &text).filter(|n| *n != a.name) {
                return Err(format!("The note {n} says almost the same. Change that one."));
            }
            Ok(vec![(file, Some(text + "\n"))])
        }
        _ => Err("That is not possible here.".into()),
    }
}

fn myself(here: &Here, a: &Args) -> Result<Vec<(String, Option<String>)>, String> {
    let now = here.learned.read(SELF);
    let old = now.as_deref().unwrap_or_default();
    let new = if a.old.is_empty() {
        [old.trim_end(), a.new.trim()].iter().filter(|t| !t.is_empty()).copied().collect::<Vec<_>>().join("\n\n") + "\n"
    } else {
        // The user's editor may have saved other line ends than the model writes.
        let ends = |t: &str| if old.contains("\r\n") { t.replace("\r\n", "\n").replace('\n', "\r\n") } else { t.to_string() };
        let (from, to) = (ends(&a.old), ends(&a.new));
        match old.matches(&from).count() {
            1 => old.replacen(&from, &to, 1),
            n => return Err(format!("`old` is in your character {n} times, and must be there once. This is how it is now:\n{old}")),
        }
    };
    if new.trim().is_empty() {
        return Err("That would leave you without a character. LearnedUndo brings an earlier one back.".into());
    }
    let (chars, most) = (new.chars().count(), here.limits.self_chars);
    if chars > most {
        return Err(format!("Your character would have {chars} characters, and {most} is the most. Shorten or drop something first."));
    }
    let mut files = vec![(SELF.to_string(), Some(new.clone()))];
    let kept = here.learned.read(KEEP).unwrap_or_default();
    let flat = topics::line(&new);
    // What the user took out by hand stays on the list, but nobody else can put it back.
    let before = topics::line(old);
    let holds = |l: &&str| l.strip_prefix("- ").is_none_or(|p| flat.contains(p) || !before.contains(p));
    if let Some(gone) = kept.lines().find(|l| !holds(l)) {
        // Only the user can let go of what they wanted to keep.
        if !matches!(here.mode, Mode::Talk) {
            return Err(format!("The user wants this to stay as it is: {}", gone.trim_start_matches("- ")));
        }
        let rest: String = kept.lines().filter(holds).map(|l| format!("{l}\n")).collect();
        files.push((KEEP.into(), Some(rest).filter(|r| !r.is_empty())));
    }
    if let (Mode::TidyUp { .. }, Some(old)) = (&here.mode, &now) {
        let most = units(old).len() / here.limits.part_of_self.max(1);
        // What came before in this tidy-up counts too.
        let batch = here.mode.batch();
        let journal = here.learned.journal();
        let first = journal.iter().position(|c| c.file == SELF && c.batch.is_some() && c.batch == batch);
        let before = first.map(|i| journal[..i].iter().rev().find(|c| c.file == SELF).and_then(|c| c.after.as_ref()));
        let before = before.flatten().unwrap_or(old);
        let changed = changed_words(before, &new);
        if changed > most && (changed > SENTENCE || changed_sentences(before, &new) > 1) {
            return Err(format!(
                "That changes {changed} words, and a tidy-up can change {most}, or else one sentence by at most {SENTENCE}, so that you stay \
                 recognisable. Do less."
            ));
        }
    }
    if let Mode::TidyUp { .. } = here.mode {
        for mut t in topics::ready(&here.learned, &here.limits).into_iter().filter(|t| a.topics.contains(&t.name)) {
            t.done(&here.learned.today(), "tidy-up", "applied");
            files.push((topics::file(&t.name), Some(t.text())));
        }
    }
    Ok(files)
}

/// Checks that enough conversations speak for these topics, and names them all.
fn named_topics(here: &Here, names: &[String]) -> Result<String, String> {
    let ready = topics::ready(&here.learned, &here.limits);
    let one = |n: &String| {
        let t = ready.iter().find(|t| t.name == *n).ok_or(format!("There are not enough conversations for the topic {n:?}."))?;
        Ok(format!("{n}:\n{}", t.new_lines().join("\n")))
    };
    let all: Vec<String> = names.iter().map(one).collect::<Result<_, String>>()?;
    if all.is_empty() {
        return Err("Name the `topics` that this comes from.".into());
    }
    Ok(all.join("\n"))
}

/// Stands in the evidence between that of a draft and the words with which the user agreed.
pub const AGREED: &str = " The user agreed: ";

fn accept(here: &Here, job: &Job, a: &Args) -> Result<String, String> {
    let mut agreed = String::new();
    if matches!(here.mode, Mode::Talk) {
        agreed = format!("{AGREED}{}", quote(here, job, a)?);
    }
    let d = drafts::get(here, a.draft.unwrap_or(0))?;
    let evidence = d.evidence.clone() + &agreed;
    // A tidy-up is no conversation. What it goes by are the topics in the evidence, or nothing.
    let is_from_talk = !d.evidence.is_empty() && topics::sessions_in(&d.evidence).next().is_none();
    let from = Some(Draft { session: if is_from_talk { d.session.clone() } else { String::new() }, ..d.clone() });
    let others = d.others || job.heard_others();
    let done = if d.skill {
        skills::apply(here, &args(skills::NAME, &d.input)?, evidence, others, from)?
    } else {
        let mut old: Args = args(NAME, &d.input)?;
        old.topics.clear();
        apply(here, &old, evidence, others, from)?
    };
    drafts::remove(here, d.id);
    Ok(done)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UndoArgs {
    undo: Option<u64>,
    back_to: Option<u64>,
    drop_draft: Option<u64>,
    #[serde(default)]
    reason: String,
}

const UNDO: &str = "LearnedUndo";

pub fn undo_spec() -> Spec {
    let schema = json!({
        "type": "object",
        "properties": {
            "undo": {"type": "integer", "description": "Takes back this change, with those made together with it"},
            "back_to": {"type": "integer", "description": "Makes the files of this change as they were right after it"},
            "drop_draft": {"type": "integer", "description": "Drops this draft, which the user does not want"},
            "reason": {"type": "string", "description": "Why, for the user"},
        },
        "additionalProperties": false
    });
    let text = "Without arguments, lists what you changed about yourself, your notes and your learned skills, the newest first, and every \
        version of your character with its day. Drafts that wait for the user's yes are there too: SelfChange with what=draft puts one \
        into effect. With `undo` or `back_to`, brings an earlier version back. Use it when the user liked you \
        better before, or wants a change gone.";
    Spec::new(UNDO, text, schema)
}

pub fn plan_undo(here: &Here, input: &Value) -> Result<(Plan, Vec<String>), String> {
    let a: UndoArgs = args(UNDO, input)?;
    let mut plan = Plan::from(Access::Own);
    let (id, keep) = match (a.undo, a.back_to, a.drop_draft) {
        (None, None, None) => return Ok((plan, vec![])),
        (None, None, Some(id)) => return drafts::get(here, id).map(|_| (plan, vec![])),
        (Some(i), None, None) => (i, false),
        (None, Some(i), None) => (i, true),
        _ => return Err("Give either undo, back_to or drop_draft.".into()),
    };
    let back = here.learned.back(id, keep)?;
    plan.always_ask = back.keys().any(|f| f.starts_with("learned/skills/") && here.learned.is_the_users(f));
    let files = back.keys().cloned().collect();
    plan.shapes_self = Some(back.into_values().flatten().chain([a.reason]).collect::<Vec<_>>().join("\n"));
    Ok((plan, files))
}

/// Takes a change back, or with `keep` makes its files as they were right after it. Gives what changed, and the later changes that went
/// with it.
pub fn take_back(learned: &Learned, limits: &Limits, id: u64, keep: bool, why: &Why) -> Result<(Vec<Change>, Vec<Change>), String> {
    let (made, later) = learned.undo(id, keep, why)?;
    made.iter().filter_map(|c| skills::of_file(&c.file)).for_each(|n| skills::is_other_now(learned, n));
    // Else the next tidy-up would do again what the user did not want. Not if what comes back is itself the tidy-up.
    let was_undo = learned.journal().iter().any(|c| c.id == id && c.undoes.is_some());
    if made.iter().any(|c| c.file == SELF) && !was_undo {
        for mut t in topics::ready(learned, limits).into_iter().filter(|t| made.iter().any(|c| c.file == topics::file(&t.name))) {
            t.done(&learned.today(), "you", "undone");
            let why = Why { reason: "Taken back.".into(), evidence: String::new(), others: false, ..why.clone() };
            let _ = learned.change(vec![(topics::file(&t.name), Some(t.text()))], &why);
        }
    }
    Ok((made, later))
}

pub fn run_undo(here: &Here, job: &Job) -> Result<String, String> {
    let a: UndoArgs = args(UNDO, job.input())?;
    if let Some(id) = a.drop_draft {
        drafts::remove(here, id);
        return Ok(format!("Draft {id} is gone."));
    }
    let Some(id) = a.undo.or(a.back_to) else {
        let waiting = drafts::list(here, &drafts::waiting(here), usize::MAX, usize::MAX);
        let more = if waiting.is_empty() { String::new() } else { format!("\n\nDrafts that wait for the user's yes:{waiting}") };
        return Ok(list(here) + &more);
    };
    let reason = if a.reason.trim().is_empty() { "You wanted it back as it was." } else { a.reason.trim() };
    let why = here.why(reason, String::new(), job.heard_others());
    let last = here.learned.journal().last().map_or(0, |c| c.id);
    let (made, later) = take_back(&here.learned, &here.limits, id, a.undo.is_none(), &why)?;
    here.tell(&made, true);
    // The topics that a change of the character came from get a mark besides.
    let is_mark = |c: &Change| c.id > last && c.session == here.session && c.undoes.is_none() && topics::is_working_note(&c.file);
    let marks: Vec<_> = here.learned.journal().into_iter().filter(is_mark).collect();
    here.tell(&marks, false);
    let mut text = format!("Done: {}.", made.iter().map(|c| c.file.as_str()).collect::<Vec<_>>().join(", "));
    if !later.is_empty() {
        let ids: Vec<_> = later.iter().map(|c| c.id.to_string()).collect();
        text += &format!(" Later changes of the same files are gone too: {}. Undoing this one ({}) brings them back.", ids.join(", "), made[0].id);
    }
    if made.iter().any(|c| c.file == SELF) {
        text += &match here.learned.read(SELF).filter(|t| !t.trim().is_empty()) {
            Some(now) => format!(" Talk like this from now on:\n{now}"),
            None => " Nothing is left of your character, so talk as you would without it.".into(),
        };
    }
    Ok(text)
}

/// The newest changes, each with how many were made together with it. Those that are taken back together count as one. Working notes
/// are not among them.
pub fn recent(journal: &[Change]) -> Vec<(&Change, usize)> {
    let mut batches = BTreeSet::new();
    let is_new = |c: &&Change| c.batch.as_ref().is_none_or(|b| batches.insert(b.clone()));
    let news = journal.iter().rev().filter(|c| !topics::is_working_note(&c.file)).filter(is_new);
    let together = |c: &Change| if c.batch.is_none() { 1 } else { journal.iter().filter(|o| o.batch == c.batch).count() };
    news.take(LISTED).map(|c| (c, together(c))).collect()
}

fn list(here: &Here) -> String {
    let journal = here.learned.journal();
    let line = |(c, n): &(&Change, usize)| match (&c.batch, &c.after) {
        (Some(b), _) => {
            // Of joined skills, which one was made and which went.
            let files = journal.iter().filter(|o| b.starts_with(crate::learned::JOINED) && o.batch == c.batch);
            let files: Vec<_> = files.map(|o| format!("{}{}", o.file, if o.after.is_none() { " (put away)" } else { "" })).collect();
            let files = if files.is_empty() { String::new() } else { format!(": {}", files.join(", ")) };
            format!("{} | {} | {n} changes made together, taken back together{files} | {}", c.id, c.when, c.reason)
        }
        (None, None) => format!("{} | {} | {} (put away) | {}", c.id, c.when, c.file, c.reason),
        (None, Some(_)) => format!("{} | {} | {} | {}", c.id, c.when, c.file, c.reason),
    };
    let lines: Vec<_> = recent(&journal).iter().map(line).collect();
    if lines.is_empty() {
        return "You changed nothing so far.".into();
    }
    let versions = journal.iter().filter(|c| c.file == SELF);
    let versions: Vec<_> = versions.map(|c| format!("{} ({}): {}", c.id, cut(&c.when, 10), c.reason)).collect();
    let mut text = format!("Changes, the newest first:\n{}", lines.join("\n"));
    if !versions.is_empty() {
        text += &format!("\n\nVersions of your character, for back_to, oldest first:\n{}", versions.join("\n"));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::mostly_bans;

    #[test]
    fn a_text_of_bans_is_known() {
        for bans in ["I don't ramble.", "Cut the filler: no lists, no headings. Write short. One idea each.", "Never joke at work"] {
            assert!(mostly_bans(bans), "{bans}");
        }
        for fine in ["I answer in one line.", "I joke now and then, but never about what makes them sad.", "I joke now and then. At work I am plain, not chatty.", "", "Knots are nothing to me."] {
            assert!(!mostly_bans(fine), "{fine}");
        }
    }
}
