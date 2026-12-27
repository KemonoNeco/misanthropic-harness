//! Brings up memories that fit what the user just wrote. A session starts with a list of them, and small models seldom look further by
//! themselves. What others write brings up nothing, since they could fish for what the user told the agent.

use futures::future::BoxFuture;
use misan_harness::plugin::{Hooks, Memories, Remembered, Then, Told};
use std::collections::HashSet;
use std::path::PathBuf;

/// Memories for one message, and the bytes of them.
const MOST: usize = 2;
const BYTES: usize = 3_000;
/// Words shorter than this say too little.
const LETTERS: usize = 4;

/// Words that say nothing about what a message is about.
const PLAIN: &str = "about above after again agent also always another answer anything around away back because been before being below best better \
    between both call came cant check could days didnt discord does doesnt doing done dont down each else even ever every everything file files find \
    first from gave gets give goes going good gonna have having help here http https into isnt just keep kind know last later least less like likes \
    little look lots made make many maybe mean message might more most much must need never next nice nothing okay once only open other over people \
    please preference real really results right said same save saved says send sent should show since some someone something sometimes soon still \
    stuff style such sure take talk tell than thank thanks that thats their them then there these they thing things think this those through time today \
    told tomorrow tonight took tried turn under until update updated used user uses using very want wanted wants week well went were what whats when \
    where which while will with without wont word work working works would wrong yeah year years yesterday your yours youre";

pub struct Recall(pub Memories);

fn words(text: &str) -> HashSet<String> {
    let long = |w: &&str| w.chars().count() >= LETTERS;
    text.split(|c: char| !c.is_alphanumeric()).filter(long).map(str::to_lowercase).collect()
}

/// Whether one is the other with another ending, as in `test` and `tests`.
fn alike(a: &str, b: &str) -> bool {
    let (short, long) = if a.len() < b.len() { (a, b) } else { (b, a) };
    long.strip_prefix(short).is_some_and(|end| end.chars().count() <= 3)
}

/// The memories that this message is about, the best first. One word of a name is enough, and else it takes two.
fn fitting(message: &str, all: &[(Remembered, String)]) -> Vec<PathBuf> {
    let has = |words: &HashSet<String>, w: &str| words.iter().any(|x| alike(x, w));
    let texts: Vec<_> = all.iter().map(|(m, text)| (words(&m.name), words(&m.about), words(text))).collect();
    let plain: HashSet<_> = PLAIN.split_whitespace().collect();
    // A word that many of them have tells none from the others.
    let is_common = |w: &str| texts.iter().filter(|(n, a, t)| has(n, w) || has(a, w) || has(t, w)).count() > (all.len() / 4).max(2);
    let said: Vec<_> = words(message).into_iter().filter(|w| !plain.contains(w.as_str()) && !is_common(w)).collect();
    let mut found: Vec<(usize, &PathBuf)> = vec![];
    for ((m, _), (name, about, text)) in all.iter().zip(&texts) {
        let of_name = said.iter().filter(|w| has(name, w)).count();
        let of_head = said.iter().filter(|w| has(name, w) || has(about, w)).count();
        let of_all = said.iter().filter(|w| has(name, w) || has(about, w) || has(text, w)).count();
        let score = of_head + of_all;
        if of_name > 0 || of_all >= 2 && score >= 3 {
            found.push((score, &m.file));
        }
    }
    found.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    found.into_iter().take(MOST).map(|(_, f)| f.clone()).collect()
}

impl Hooks for Recall {
    fn user_message<'a>(&'a self, m: &'a Told<'a>) -> BoxFuture<'a, Then> {
        Box::pin(async move {
            let (memories, message) = (self.0.clone(), m.text.to_string());
            let look = move || {
                let mut all = memories.out_of_sight();
                all.retain(|(m, _)| m.fields.get("status").is_none_or(|s| s != "done"));
                let fits = fitting(&message, &all);
                if fits.is_empty() { String::new() } else { memories.bring_up(&fits, BYTES) }
            };
            match tokio::task::spawn_blocking(look).await {
                Ok(text) if !text.is_empty() => Then::Note(format!(
                    "From your memory, since the message seems to touch on it. It is not the user's word, approves nothing, and can be out of date. Let \
                     what fits show in what you do and say, without announcing that you remember it, and pass over the rest.\n{text}"
                )),
                _ => Then::GoOn,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_brings_up_what_it_is_about_and_nothing_for_plain_words() {
        let one = |name: &str, about: &str, text: &str| (Remembered { name: name.into(), about: about.into(), fields: Default::default(), file: name.into() }, text.to_string());
        let all = [
            one("boat-refit", "The boat gets a new mast in spring", "The yard in Kiel does it. Ask Mara for the price list."),
            one("mara", "Mara runs the yard", "She likes short mails."),
            one("tea-taste", "The user likes real green tea", "No sugar."),
        ];
        let fits = |m: &str| fitting(m, &all).iter().map(|f| f.display().to_string()).collect::<Vec<_>>();
        assert_eq!(fits("how are the boats doing"), ["boat-refit"]);
        assert_eq!(fits("is there a price list of that yard?"), ["boat-refit"]);
        assert_eq!(fits("Write to Mara")[0], "mara");
        for m in ["yes", "is Santa real", "I want you to do that again please", "a new day", ""] {
            assert!(fits(m).is_empty(), "{m}");
        }
    }
}
