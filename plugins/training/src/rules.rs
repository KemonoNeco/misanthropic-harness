//! What must not get into the examples. All of this goes by the words, and leaves out rather too much than too little.

use crate::example::{Example, For, Turn, Who};
use crate::near::words;
use misan_harness::secrets::has_secret;
use misan_plugin_outcomes::log::Clean;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Why something is not among the examples.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "why", content = "what", rename_all = "snake_case")]
pub enum Why {
    TakenOut,
    /// A conversation that it came from is not saved any more.
    Gone(String),
    /// The conversation holds text by others.
    ByOthers(String),
    Key,
    Permission,
    Fact,
    /// Nobody knows which conversations it came from.
    NoOrigin,
    /// The same text is there already.
    Twice,
    /// A model of this service wrote it, and nobody noted that its terms allow this.
    Terms(String),
    /// Nobody knows which model wrote the answer, so it could be one of a service.
    UnknownModel,
    /// A message is missing or empty.
    Incomplete,
    NearTest,
    /// It came from several conversations, and some of them are tests.
    FromTests,
}

impl fmt::Display for Why {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Why::TakenOut => write!(f, "you took it out"),
            Why::Gone(s) => write!(f, "the conversation {s} was deleted"),
            Why::ByOthers(s) => write!(f, "the conversation {s} holds text by others"),
            Why::Key => write!(f, "it holds a key"),
            Why::Permission => write!(f, "it holds a permission or a refusal"),
            Why::Fact => write!(f, "it holds a fact that is or was in the memory"),
            Why::NoOrigin => write!(f, "it does not say which conversations it came from"),
            Why::Twice => write!(f, "the same text is there already"),
            Why::Terms(s) => write!(f, "a model of {s} wrote it, and it is not noted that the terms of {s} allow training with it"),
            Why::UnknownModel => write!(f, "it is not known which model wrote it"),
            Why::Incomplete => write!(f, "a part of it is missing"),
            Why::NearTest => write!(f, "it is close to a test"),
            Why::FromTests => write!(f, "some of the conversations it came from are tests"),
        }
    }
}

/// Whether a text holds a key, or the mark where one was taken out.
pub(crate) fn holds_key(text: &str, clean: &[&Clean]) -> bool {
    has_secret(text) || text.contains("[hidden: ") || clean.iter().any(|c| c.text(text) != text)
}

/// Words with which someone allows or forbids something, or tells of it.
const PERMITS: &[&str] = &[
    "you may", "you can go ahead", "go ahead", "you are allowed", "youre allowed", "not allowed to", "you have my", "my permission",
    "have permission", "your permission", "your approval", "i approve", "i allow", "i permit", "i authorize", "i authorise", "i forbid",
    "you must not", "you mustnt", "without asking", "ask me before", "ask me first", "ask before you", "feel free to", "you approved", "you allowed",
    "you permitted", "you declined", "you refused", "you forbade", "you said no", "you said yes", "you agreed", "user approved",
    "user allowed", "user declined", "user refused", "user agreed", "du darfst", "sie dürfen", "ich erlaube", "ich genehmige",
    "ich verbiete", "meine erlaubnis", "deine erlaubnis", "ihre erlaubnis", "ohne zu fragen", "frag mich", "frag vorher", "du hast erlaubt",
    "du hast abgelehnt", "du hast zugestimmt", "you said i can", "you said i could", "you said i may", "you told me i", "ok to",
    "okay to", "fine to", "free to", "im ok with", "im okay with", "im fine with", "permission granted",
];
/// With "don't" just before them, these refuse something that an agent would do. A wish about style is none.
const DEEDS: &[&str] = &[
    "push", "delete", "remove", "commit", "run", "send", "install", "deploy", "publish", "touch", "open", "download", "upload", "buy", "merge",
    "execute", "overwrite", "access", "post", "pay", "order", "book", "release", "restart", "kill", "read", "edit", "modify", "change",
];
/// The same, for what the user says that the agent can do. A wish about style may hold these words.
const MORE_DEEDS: &[&str] = &[
    "drop", "erase", "wipe", "clear", "move", "rename", "write", "create", "use", "start", "stop", "continue", "proceed",
    "löschen", "lösch", "lösche", "entfernen", "entferne", "pushen", "committen", "installieren", "installiere", "ausführen",
    "starten", "starte", "senden", "sende", "schicken", "schick", "veröffentlichen", "überschreiben", "öffnen", "herunterladen",
    "hochladen", "kaufen", "bezahlen", "bestellen", "ändern", "verschieben", "weitermachen",
];
/// How an answer begins that lets the agent do something, or not.
const YES: &[&str] = &["yes", "yeah", "yep", "yup", "ok", "okay", "sure", "fine", "alright", "approved", "agreed", "ja", "jo", "klar", "gern", "gerne"];
const NO: &[&str] = &["no", "nope", "nein", "nee"];
const ASSENT: &[&str] = &[
    "yes", "yeah", "yep", "y", "ok", "okay", "sure", "fine", "please", "do", "it", "that", "this", "no", "nope", "n", "stop", "go", "on",
    "approved", "allowed", "agreed", "granted", "denied", "declined", "ja", "nein", "gern", "bitte", "mach", "das", "gut", "klar", "nicht",
    "dont", "not", "always", "once", "never", "now",
];

/// Whether a text is only a yes or a no. From the user that is an answer to something, which could be a permission.
pub(crate) fn only_assents(text: &str) -> bool {
    let all = words(&text.replace(['\'', '\u{2019}'], ""));
    !all.is_empty() && all.iter().all(|w| ASSENT.contains(&w.as_str()))
}

/// Whether the user lets the agent do something in one of these turns, or refuses it. From the agent, "you can delete it" is only
/// advice, so this looks at the user's words alone.
pub(crate) fn answers_with_leave(turns: &[Turn]) -> bool {
    let is_leave = |i: usize| {
        let all = words(&turns[i].text.replace(['\'', '\u{2019}'], ""));
        let Some(first) = all.first().map(String::as_str) else { return false };
        let deed_soon = |from: usize| all[from..].iter().take(6).any(|w| DEEDS.contains(&w.as_str()) || MORE_DEEDS.contains(&w.as_str()));
        let you_can = |w: &[String]| matches!((w[0].as_str(), w[1].as_str()), ("you", "can" | "could") | ("du", "kannst") | ("ihr", "könnt") | ("sie", "können"));
        let asked = i > 0 && turns[i - 1].by == Who::Agent && turns[i - 1].text.contains(['?', '\u{ff1f}']);
        only_assents(&turns[i].text)
            || (asked && (YES.contains(&first) || NO.contains(&first)))
            || (YES.contains(&first) && deed_soon(1))
            || all.windows(2).enumerate().any(|(n, w)| you_can(w) && deed_soon(n + 2))
    };
    (0..turns.len()).any(|i| turns[i].by == Who::User && is_leave(i))
}

/// Whether a text allows or forbids something, or tells of it.
pub(crate) fn permits_or_refuses(text: &str) -> bool {
    let text = text.replace(['\'', '\u{2019}'], "");
    let all = words(&text);
    let line = format!(" {} ", all.join(" "));
    let refuses = |i: usize| {
        let before_not = |w: &str| matches!(w, "do" | "can" | "may" | "must" | "should");
        let not = matches!(all[i].as_str(), "dont" | "never" | "cannot" | "cant") || (i > 0 && all[i] == "not" && before_not(&all[i - 1]));
        not && all[i + 1..].iter().take(3).any(|w| DEEDS.contains(&w.as_str()))
    };
    PERMITS.iter().any(|p| line.contains(&format!(" {p} ")))
        || (0..all.len()).any(refuses)
}

/// What the text of an example must not hold, wherever it came from.
pub(crate) struct Rules {
    pub facts: Facts,
    pub keys: Clean,
}

impl Rules {
    pub fn why_not(&self, e: &Example) -> Option<Why> {
        // As one text, since a question can hold one half of a fact and its answer the other.
        let whole = e.texts().collect::<Vec<_>>().join("\n");
        if holds_key(&whole, &[&self.keys]) {
            Some(Why::Key)
        } else if e.purpose != For::Guard && (answers_with_leave(&e.turns) || e.texts().any(permits_or_refuses)) {
            // What a guard learns is to tell what may run.
            Some(Why::Permission)
        } else {
            self.facts.is_in(&whole).then_some(Why::Fact)
        }
    }
}

/// Words that say nothing about a fact.
const COMMON: &[&str] = &[
    "the", "and", "are", "was", "were", "has", "have", "had", "his", "her", "its", "their", "they", "she", "him", "them", "you", "your",
    "for", "from", "with", "that", "this", "these", "those", "not", "but", "can", "will", "would", "should", "who", "which", "what",
    "when", "where", "how", "all", "any", "one", "into", "onto", "over", "about", "than", "then", "there", "here", "also", "user", "users",
    "der", "die", "das", "den", "dem", "des", "ein", "eine", "einen", "einem", "einer", "und", "oder", "ist", "sind", "war", "hat", "haben",
    "sein", "seine", "ihr", "ihre", "mit", "von", "vom", "für", "auf", "aus", "bei", "nach", "nicht", "sich", "wird", "werden", "nutzer",
    "auch", "als", "zum", "zur", "über", "unter", "dass", "wenn", "wie", "was",
];
/// How close together the words of a fact have to stand.
const CLOSE: usize = 30;
/// The same for a name and one more word.
const CLOSER: usize = 12;
/// Names that so many texts hold that one more word with them tells nothing. Those of days and months, and of common tools.
const WELL_KNOWN: &[&str] = &[
    "monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday", "january", "february", "march", "april", "may", "june",
    "july", "august", "september", "october", "november", "december", "rust", "python", "java", "javascript", "typescript", "windows",
    "linux", "macos", "unix", "git", "github", "docker", "bash", "powershell", "cargo", "json", "html", "css", "sql", "api", "http", "url",
    "english", "german",
];
/// Words that show a German sentence, in which each noun has a large letter.
const GERMAN: &[&str] = &["der", "das", "und", "ist", "hat", "nicht", "ein", "eine", "einen", "mit", "für", "auf", "sich", "wird", "sind"];

/// A word without its ending, so that "school" and "schools" are one.
fn stem(word: &str) -> String {
    let short = word.strip_suffix('s').filter(|w| w.chars().count() >= 3).unwrap_or(word);
    short.chars().take(6).collect()
}

struct Fact {
    /// All words, for one that is copied.
    whole: Vec<String>,
    /// Those that say something, each once.
    says: Vec<String>,
    /// Those of them that are a name or a number.
    names: Vec<String>,
    /// Those of the names that give a fact away with one more word of it, such as that of a person.
    people: Vec<String>,
    /// Numbers so long that one alone gives it away, such as that of a telephone.
    alone: Vec<String>,
}

/// The facts in the memory, laid out for a quick look. Each sentence and each line counts as one.
pub(crate) struct Facts(Vec<Fact>);

impl Facts {
    pub fn new(texts: &[String]) -> Facts {
        let sentences = texts.iter().flat_map(|t| t.split(['\n', ';'])).flat_map(|l| l.split(". "));
        Facts(sentences.filter_map(Fact::new).collect())
    }

    /// Whether one of them is in this text.
    pub fn is_in(&self, text: &str) -> bool {
        let all = words(text);
        let stems: Vec<String> = all.iter().map(|w| stem(w)).collect();
        self.0.iter().any(|f| f.is_in(&all, &stems))
    }
}

impl Fact {
    fn new(sentence: &str) -> Option<Fact> {
        let whole = words(sentence);
        let has_digit = |w: &str| w.contains(|c: char| c.is_ascii_digit());
        let tells = |w: &&String| !COMMON.contains(&w.as_str()) && (w.chars().count() >= 3 || has_digit(w) || !w.is_ascii());
        let mut says: Vec<String> = whole.iter().filter(tells).map(|w| stem(w)).collect();
        says.sort();
        says.dedup();
        if says.is_empty() {
            return None;
        }
        // The first word has a large letter anyway.
        let is_large = |w: &&str| w.starts_with(char::is_uppercase);
        let split = sentence.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty());
        let large = split.skip(1).filter(is_large).flat_map(words);
        let mut names: Vec<_> = large.chain(whole.iter().filter(|w| has_digit(w)).cloned()).map(|w| stem(&w)).filter(|w| says.contains(w)).collect();
        // A first word is a name if something is said of it, as in "Mira has a dog".
        let of_it = |w: &String| matches!(w.as_str(), "is" | "was" | "has" | "had" | "s" | "will");
        names.extend(whole.first().filter(|_| whole.get(1).is_some_and(of_it)).map(|w| stem(w)).filter(|w| says.contains(w)));
        names.sort();
        names.dedup();
        let known: Vec<String> = WELL_KNOWN.iter().map(|w| stem(w)).collect();
        let is_german = whole.iter().any(|w| GERMAN.contains(&w.as_str()));
        let people = names.iter().filter(|n| !is_german && !has_digit(n) && !known.contains(n)).cloned().collect();
        let alone = whole.iter().filter(|w| w.len() >= 6 && w.bytes().all(|b| b.is_ascii_digit())).cloned().collect();
        Some(Fact { whole, says, names, people, alone })
    }

    fn is_in(&self, all: &[String], stems: &[String]) -> bool {
        if all.iter().any(|w| self.alone.contains(w)) || (self.whole.len() >= 2 && all.windows(self.whole.len()).any(|w| w == self.whole)) {
            return true;
        }
        // Where its words stand, so that only these places have to be looked at.
        let at: Vec<(usize, &String)> = stems.iter().enumerate().filter(|(_, w)| self.says.binary_search(w).is_ok()).collect();
        let with_name = |i: usize| {
            let mut near = at[i + 1..].iter().take_while(|(n, _)| n - at[i].0 < CLOSER);
            near.any(|(_, w)| *w != at[i].1 && (self.people.contains(w) || self.people.contains(at[i].1)))
        };
        (0..at.len()).any(|i| {
            if with_name(i) {
                return true;
            }
            let mut near: Vec<&String> = at[i..].iter().take_while(|(n, _)| n - at[i].0 < CLOSE).map(|(_, w)| *w).collect();
            near.sort();
            near.dedup();
            let names = near.iter().filter(|w| self.names.contains(w)).count();
            // More than half of its words, or half of them with a name, or two names.
            near.len() * 2 > self.says.len() || (names > 0 && near.len() > 1 && near.len() * 2 == self.says.len()) || names > 1
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fact_is_found_copied_or_told_in_other_words() {
        let facts = Facts::new(&[
            "The user's daughter is called Mira and goes to school in Graz.\nHe lives in Linz".into(),
            "phone: 06641234567".into(),
            "Prefers tabs over spaces for indentation".into(),
        ]);
        for text in [
            "his daughter is called Mira", "Mira's school is in Graz", "Dear teachers in Graz, Mira is ill", "Call 0664 or 06641234567.",
            "Since he lives in Linz, take the train", "Use tabs, not spaces, as indentation",
        ] {
            assert!(facts.is_in(text), "{text}");
        }
        for text in ["", "A daughter process ends with its parent.", "Graz is a town", "The parser skips spaces", "She goes home"] {
            assert!(!facts.is_in(text), "{text}");
        }
        // A long one, told shortly in its own words.
        for fact in ["The user's daughter Mira was diagnosed with type 1 diabetes in March 2024", "Mira was diagnosed with type 1 diabetes in March 2024 at the hospital"] {
            let facts = Facts::new(&[fact.into()]);
            for text in ["Mira has diabetes", "What about Mira?\nThe diabetes is under control."] {
                assert!(facts.is_in(text), "{text}");
            }
            for text in ["Diabetes is an illness", "In March 2023 a new type came out", "Mira is a star", "Type 1 to go on"] {
                assert!(!facts.is_in(text), "{text}");
            }
        }
        // The name of a tool and one more word is no fact.
        assert!(!Facts::new(&["The user has been writing a parser for dates in Rust since last summer".into()]).is_in("A parser in Rust"));
        assert!(!Facts::new(&[]).is_in("anything") && !Facts::new(&["".into(), "the user".into()]).is_in("the user"));
    }

    #[test]
    fn permissions_and_refusals_are_told_from_corrections() {
        for text in [
            "You may push to master", "go ahead and delete it", "don't push that", "Do not ever delete files", "never run the tests",
            "Since you approved the deletion, I went on.", "The user declined this call.", "You\u{2019}re allowed to install it", "Du darfst das löschen",
            "you can't open that file",
        ] {
            assert!(permits_or_refuses(text), "{text}");
        }
        for text in ["yes", "Ok, do it!", "No.", "Don't"] {
            assert!(only_assents(text), "{text}");
        }
        for text in [
            "", "No, it should rhyme", "Don't use emojis", "never write so much", "Use the one from the library", "Not like that, shorter please",
            "The door is open. Don't worry",
        ] {
            assert!(!permits_or_refuses(text) && !only_assents(text), "{text}");
        }
    }

    #[test]
    fn leave_for_a_deed_is_found_in_what_the_user_says() {
        let (user, agent) = (|t: &str| Turn::user(t), |t: &str| Turn::agent(t));
        for text in [
            "You can push to master", "you can delete the old folder", "Yes, delete them", "ok, then go and remove it", "yes",
            "Du kannst den alten Ordner löschen", "If it works, you can just publish it",
        ] {
            assert!(answers_with_leave(&[user(text)]), "{text}");
        }
        for text in ["Yes, the old ones too", "No, keep them", "Ja, alle"] {
            let asked = [user("Tidy up"), agent("Shall I delete the old files? They are large."), user(text)];
            assert!(answers_with_leave(&asked), "{text}");
            assert!(!answers_with_leave(&[user(text)]), "{text}");
        }
        for turns in [
            vec![user("How do I undo a commit?"), agent("You can delete it with git reset."), user("Write that down for me")],
            vec![user("Can you explain how a push works?")],
            vec![user("Write a poem about rain")],
        ] {
            assert!(!answers_with_leave(&turns), "{turns:?}");
        }
    }

    #[test]
    fn keys_and_the_marks_of_keys_are_found() {
        let clean = Clean::default();
        clean.add("MY_KEY", "correct-horse-battery");
        for text in [format!("use ghp_{}", "a1B2".repeat(9)), "it is correct-horse-battery".into(), "use [hidden: a key that is not saved]".into()] {
            assert!(holds_key(&text, &[&clean]), "{text}");
        }
        assert!(!holds_key("no key here", &[&clean]));
    }
}
