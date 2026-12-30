//! What the agent wrote down in other places, for a conversation that others can read too. There, only what was learned in it is in the
//! prompt, and the rest comes when the user asks.

use crate::{learned::Learned, skills, topics, voice, Here};
use misan_harness::guard::Job;
use misan_harness::place::{Place, BEFORE};
use misan_harness::tools::{args, cut, Access, Plan, Spec};
use serde::Deserialize;
use serde_json::{json, Value};

const NAME: &str = "LearnedSearch";
/// Texts for one call, and bytes of all.
const FOUND: usize = 8;
const BYTES: usize = 16_000;

/// The files in the agent's folder with what is only for some places, so that no other tool reads them. The skills that are for here stay open.
pub fn closed(learned: &Learned, is_open: impl Fn(&str) -> bool) -> Vec<String> {
    let files = ["learned/notes", "learned/observations", "learned/journal.jsonl", "learned/drafts.json", "learned/asked.json", topics::TOGETHER, "USER.md"];
    let hidden = skills::names(learned).into_iter().filter(|n| !is_open(&skills::file(n))).map(|n| format!("learned/skills/{n}"));
    files.into_iter().map(String::from).chain(hidden).collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    query: String,
}

pub fn spec() -> Spec {
    let schema = json!({
        "type": "object",
        "properties": {"query": {"type": "string", "description": "Words of what is looked for. Empty for a list of the names"}},
        "required": ["query"],
        "additionalProperties": false
    });
    let text = "Finds notes, skills and what you did together that you wrote down elsewhere, such as in private messages. Others read this conversation, \
        so your list of skills and your notes only have what is from here. Use this only when your user asks for the rest.";
    Spec::new(NAME, text, schema)
}

pub fn plan(here: &Here, input: &Value) -> Result<(Plan, Vec<String>), String> {
    args::<Args>(NAME, input)?;
    here.place.as_ref().map_or(Ok(()), Place::may_look_elsewhere)?;
    Ok((Plan::from(Access::Own), vec![]))
}

pub fn run(here: &Here, job: &Job) -> Result<String, String> {
    let a: Args = args(NAME, job.input())?;
    let Some(place) = &here.place else { return Err("There is nothing from elsewhere.".into()) };
    place.may_look_elsewhere()?;
    let places = here.learned.places();
    let mut all = vec![];
    for n in here.learned.names("learned/notes", Some(".md")) {
        all.push((format!("the note {n}"), voice::note_file(&n)));
    }
    for n in skills::names(&here.learned) {
        all.push((format!("the skill {n}"), skills::file(&n)));
    }
    let mut all: Vec<_> = all.into_iter().filter_map(|(what, file)| {
        let text = here.learned.read(&file)?;
        let labels = places.of(&file, Some(&text));
        Some((what, labels, text))
    }).collect();
    all.extend(topics::each_together(here).into_iter().map(|(line, labels)| ("what you did together".to_string(), labels, line)));
    all.retain(|(_, labels, _)| !place.is_open(labels));
    let words: Vec<_> = a.query.split_whitespace().map(str::to_lowercase).collect();
    let mut found: Vec<_> = all.into_iter().map(|t| {
        let whole = format!("{} {}", t.0, t.2).to_lowercase();
        (words.iter().filter(|w| whole.contains(w.as_str())).count(), t)
    }).collect();
    let (mut labels, mut text) = (vec![], String::new());
    if words.is_empty() {
        let names: Vec<_> = found.iter().filter(|(_, t)| t.0.starts_with("the ")).map(|(_, t)| format!("- {}", t.0)).collect();
        found.iter().for_each(|(_, t)| labels.extend(t.1.clone()));
        text = names.join("\n");
    } else {
        found.retain(|(n, _)| *n > 0);
        found.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
        for (_, (what, of_it, t)) in found.into_iter().take(FOUND) {
            let from = if of_it.is_empty() { BEFORE.to_string() } else { of_it.join(" and ") };
            text += &format!("## {what}, learned in {from}\n{}\n\n", t.trim());
            labels.extend(of_it);
        }
    }
    if text.trim().is_empty() {
        return Err("Nothing that you wrote down elsewhere has these words.".into());
    }
    Ok(place.tells(&labels, cut(text.trim(), BYTES).to_string()))
}
