//! Guesses by plain words: what a message says about the work before it, and what kind of task it begins. A guess is often
//! wrong, so the report says how messages were understood, and how often that was wrong if the user checked some.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// What a message of the user says about the work before it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Said {
    /// It begins a new task and says nothing about the last one.
    New,
    /// The work was right, and a new task begins.
    RightAndNew,
    Right,
    /// Something was wrong, and it says what.
    Correction,
    /// The same request once more.
    Repeat,
    /// The work should be taken back.
    Undo,
    /// It only lets the agent go on, such as "yes".
    GoOn,
}

impl Said {
    pub const ALL: [Said; 7] =
        [Said::New, Said::RightAndNew, Said::Right, Said::Correction, Said::Repeat, Said::Undo, Said::GoOn];

    /// Whether it says that the work before was not right.
    pub fn is_against(self) -> bool {
        matches!(self, Said::Correction | Said::Repeat | Said::Undo)
    }
}

/// What a task is about.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Question,
    Fix,
    Feature,
    Refactor,
    Tests,
    Docs,
    /// Running, building, installing or publishing something.
    Run,
    #[default]
    Other,
}

/// The words in small letters. An apostrophe is left out, so that `don't` is one word.
pub(crate) fn words(text: &str) -> Vec<String> {
    let text: String = text.chars().filter(|c| !matches!(c, '\'' | '\u{2019}')).collect();
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
}

/// Whether the words begin with one of these phrases, and how many words that is.
fn begins(words: &[String], phrases: &[&str]) -> Option<usize> {
    let len = |p: &&str| {
        let n = p.split(' ').count();
        (words.len() >= n && p.split(' ').zip(words).all(|(a, b)| a == b)).then_some(n)
    };
    phrases.iter().filter_map(len).max()
}

/// Whether one of these phrases stands anywhere in the first `within` words.
fn holds(words: &[String], phrases: &[&str], within: usize) -> bool {
    (0..words.len().min(within)).any(|i| begins(&words[i..], phrases).is_some())
}

const FILLERS: &[&str] = &[
    "please",
    "ok",
    "okay",
    "hm",
    "hmm",
    "well",
    "oh",
    "sorry",
    "hey",
    "but",
    "and",
    "so",
    "can you",
    "could you",
    "just",
    "now",
];

/// These begin like a no, and are none.
const HARMLESS: &[&str] =
    &["no problem", "no worries", "no thanks", "no thank you", "no need", "no rush", "no objections", "no more", "not bad"];

const UNDO: &[&str] = &[
    "undo",
    "revert",
    "roll back",
    "rollback",
    "take back",
    "take that back",
    "take it back",
    "change it back",
    "put it back",
    "put that back",
];
/// What follows an undo that is about the last work, and not a feature or a commit of its own.
const LAST: &[&str] =
    &["that", "this", "it", "your", "those", "these", "everything", "all", "the last", "the change", "the changes", "what you"];

const WRONG_START: &[&str] = &[
    "no",
    "nope",
    "wrong",
    "incorrect",
    "actually",
    "not what",
    "not like",
    "not quite",
    "not right",
    "not that",
    "dont",
    "stop",
    "you forgot",
    "you missed",
    "you didnt",
    "you broke",
    "you should have",
    "you were supposed",
    "i said",
    "i asked",
    "i told you",
    "i meant",
    "i didnt ask",
    "i dont want",
    "i wanted",
    "why did you",
    "it should",
    "that should",
    "this should",
    "try again",
    "still",
];
const WRONG: &[&str] = &[
    "thats wrong",
    "that is wrong",
    "this is wrong",
    "its wrong",
    "it is wrong",
    "thats not",
    "that is not",
    "this is not what",
    "its not what",
    "isnt what",
    "isnt right",
    "is not right",
    "not correct",
    "isnt correct",
    "doesnt work",
    "does not work",
    "didnt work",
    "did not work",
    "still doesnt",
    "still fails",
    "still broken",
    "still not",
    "still wrong",
    "you forgot",
    "you missed",
    "not what i",
];

const RIGHT: &[&str] = &[
    "thanks",
    "thank you",
    "perfect",
    "great",
    "excellent",
    "awesome",
    "exactly",
    "correct",
    "thats right",
    "that is right",
    "thats correct",
    "looks good",
    "looks great",
    "looks right",
    "lgtm",
    "nice",
    "well done",
    "good job",
    "good work",
    "that works",
    "it works",
    "works now",
    "works great",
    "that worked",
    "it worked",
    "love it",
    "thats it",
    "all good",
    "very good",
    "yes thats it",
    "yes perfect",
    "yes exactly",
    "yes thanks",
    "yes great",
];

const GO_ON: &[&str] = &[
    "yes",
    "yep",
    "yeah",
    "ok",
    "okay",
    "sure",
    "go on",
    "go ahead",
    "continue",
    "do it",
    "do that",
    "please do",
    "proceed",
    "keep going",
    "carry on",
    "sounds good",
    "no problem",
    "no worries",
    "no thanks",
    "no need",
    "no objections",
];
/// What takes back a part of the praise before it.
const BUT: &[&str] = &["but", "however", "except", "although", "though", "unfortunately"];
/// What is wrong, as it is said after such a word.
const FAULTS: &[&str] = &[
    "fail", "fails", "failed", "failing", "broken", "breaks", "broke", "error", "errors", "crash", "crashes", "crashed", "bug", "wrong",
    "missing", "incorrect", "doesnt", "does not", "didnt", "did not", "isnt", "is not", "wont", "cant", "cannot", "not working",
    "too slow", "too long",
];
/// The same when it comes right after a praise, without such a word.
const FAULTS_NOW: &[&str] = &["fails now", "now fails", "is broken", "broken now", "now broken", "crashes now", "now crashes"];
/// With one of these, a fault can be one that is gone, or none.
const NONE: &[&str] = &["no", "dont", "never", "nothing", "none", "without", "any", "longer"];
/// What says that a fault is over, unless one of `NOT` stands there too.
const OVER: &[&str] = &["gone", "fixed", "solved", "resolved", "disappeared", "away"];
const NOT: &[&str] = &["not", "isnt", "arent", "wasnt", "still", "yet", "again", "new"];
/// How long a message can be that only lets the agent go on.
const SHORT: usize = 5;
/// How many words after a praise still belong to it.
const AFTER_PRAISE: usize = 5;

/// How alike two texts are, from 0 to 1, by the words that they share.
pub(crate) fn alike(a: &[String], b: &[String]) -> f64 {
    let (a, b): (BTreeSet<_>, BTreeSet<_>) = (a.iter().collect(), b.iter().collect());
    let all = a.union(&b).count();
    if all == 0 {
        0.0
    } else {
        a.intersection(&b).count() as f64 / all as f64
    }
}

/// Guesses what a message says about the work before it. `asked` are the user's earlier messages of the task.
pub fn guess(asked: &[String], message: &str) -> Said {
    if asked.is_empty() {
        return Said::New;
    }
    let all = words(message);
    let mut rest = &all[..];
    while let Some(n) = begins(rest, FILLERS).filter(|n| *n < rest.len()) {
        rest = &rest[n..];
    }
    // "No, undo that."
    let after_no = if begins(rest, &["no"]).is_some() && rest.len() > 1 { &rest[1..] } else { rest };
    let after_no = &after_no[begins(after_no, FILLERS).unwrap_or(0)..];
    if let Some(n) = begins(after_no, UNDO) {
        let what = &after_no[n..];
        if what.is_empty() || begins(what, LAST).is_some() || UNDO[4..].iter().any(|p| begins(after_no, &[p]).is_some()) {
            return Said::Undo;
        }
    }
    if all.len() >= 3 && asked.iter().any(|a| alike(&words(a), &all) >= 0.8) {
        return Said::Repeat;
    }
    let harmless = begins(rest, HARMLESS).is_some();
    let right = begins(rest, RIGHT);
    let wrong = holds(rest, WRONG, 30)
        || (!harmless
            && right.is_none()
            && begins(rest, WRONG_START).is_some_and(|n| {
                // "Actually, thanks" and "No, that's right" are no corrections.
                !holds(&rest[n..], RIGHT, 2)
            }));
    if wrong {
        return Said::Correction;
    }
    let praised = right.or_else(|| begins(rest, WRONG_START).and_then(|n| Some(n + begins(&rest[n..], RIGHT)?)));
    // "Thanks, but the test fails now." What comes after that word counts, unless it is a question or may say that a fault is gone.
    let is_open = !message.contains('?') && praised.is_some_and(|n| !rest[n..].iter().any(|w| NONE.contains(&w.as_str())));
    let but = rest.iter().take(AFTER_PRAISE + 6).position(|w| BUT.contains(&w.as_str())).filter(|at| is_open && at + 1 < rest.len());
    if let Some(at) = but {
        let what = &rest[at + 1..];
        let first = what.iter().find(|w| !["now", "please", "also", "then", "can", "could", "you"].contains(&w.as_str()));
        let begins_anew = first.is_some_and(|w| DOING.contains(&w.as_str()));
        let has = |all: &[&str]| what.iter().any(|w| all.contains(&w.as_str()));
        return if !begins_anew && holds(what, FAULTS, 6) && !(has(OVER) && !has(NOT)) {
            Said::Correction
        } else if asks(what) {
            Said::RightAndNew
        } else {
            // It takes something back from the praise, and nobody knows what.
            Said::New
        };
    }
    if is_open && holds(rest, FAULTS_NOW, 8) {
        return Said::Correction;
    }
    if let Some(n) = praised {
        return if rest.len() <= n + AFTER_PRAISE && !message.contains('?') && !asks(&rest[n..]) {
            Said::Right
        } else {
            Said::RightAndNew
        };
    }
    if all.len() <= SHORT && (begins(&all, GO_ON).is_some() || begins(rest, GO_ON).is_some()) {
        return Said::GoOn;
    }
    Said::New
}

const DOING: &[&str] = &[
    "add",
    "make",
    "write",
    "create",
    "fix",
    "change",
    "remove",
    "delete",
    "run",
    "build",
    "update",
    "explain",
    "show",
    "implement",
    "rename",
    "move",
    "commit",
    "push",
    "test",
    "check",
    "refactor",
    "next",
];

/// Whether something is asked for soon.
fn asks(words: &[String]) -> bool {
    words.iter().take(AFTER_PRAISE).any(|w| DOING.contains(&w.as_str()))
}

/// What a task did, as far as that helps to tell its kind.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Did {
    pub wrote: bool,
    /// All files that it wrote are documents, or all are tests.
    pub only_docs: bool,
    pub only_tests: bool,
    pub ran: bool,
}

/// Guesses the kind of a task from its first message and from what was done. The first word that fits counts.
pub(crate) fn kind(request: &str, did: Did) -> Kind {
    const WORDS: &[(Kind, &[&str])] = &[
        (
            Kind::Fix,
            &[
                "fix", "fixes", "bug", "bugs", "broken", "crash", "crashes", "error", "fails", "failing", "repair", "debug",
                "wrong",
            ],
        ),
        (
            Kind::Refactor,
            &["refactor", "simplify", "rename", "clean", "cleanup", "restructure", "extract", "deduplicate", "split"],
        ),
        (Kind::Tests, &["test", "tests", "coverage"]),
        (Kind::Docs, &["document", "documentation", "docs", "readme", "comment", "comments", "changelog"]),
        (Kind::Run, &["run", "install", "deploy", "release", "publish", "commit", "push", "merge", "start", "build"]),
        (
            Kind::Feature,
            &["add", "implement", "create", "write", "support", "make", "feature", "allow", "extend", "change", "update"],
        ),
        (
            Kind::Question,
            &[
                "what",
                "why",
                "how",
                "where",
                "when",
                "which",
                "who",
                "explain",
                "does",
                "is",
                "are",
                "show",
                "tell",
                "find",
                "summarize",
            ],
        ),
    ];
    if did.wrote && did.only_docs {
        return Kind::Docs;
    }
    let words = words(request);
    let of = |w: &String| WORDS.iter().find(|(_, all)| all.contains(&w.as_str())).map(|(k, _)| *k);
    let first = words.iter().position(|w| of(w).is_some());
    let named = first.and_then(|at| {
        // "Add tests" is about tests, while "add a check and test it" is not.
        let near = words[at + 1..].iter().take(2).find_map(|w| of(w).filter(|k| matches!(k, Kind::Tests | Kind::Docs)));
        of(&words[at]).map(|k| if k == Kind::Feature { near.unwrap_or(k) } else { k })
    });
    match named {
        // Nothing was changed, so it was only looked at.
        Some(Kind::Feature | Kind::Refactor) if !did.wrote && !did.ran => Kind::Question,
        Some(Kind::Question) if did.wrote => Kind::Feature,
        Some(k) => k,
        None if did.wrote && did.only_tests => Kind::Tests,
        None if did.wrote => Kind::Feature,
        None if did.ran => Kind::Run,
        None if request.trim_end().ends_with('?') => Kind::Question,
        None => Kind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_understood_by_its_words() {
        let asked = vec!["Add a function that parses dates".to_string()];
        for (text, said) in [
            ("No, use ISO dates.", Said::Correction),
            ("That's not what I asked for", Said::Correction),
            ("you forgot the leap years", Said::Correction),
            ("Thanks, but it still doesn't work", Said::Correction),
            ("Actually, call it parse_day", Said::Correction),
            ("Please don't touch the lock file", Said::Correction),
            ("undo that", Said::Undo),
            ("No, please revert your changes", Said::Undo),
            ("roll back", Said::Undo),
            ("Add a function that parses dates!", Said::Repeat),
            ("please add a function that parses dates", Said::Repeat),
            ("Thanks!", Said::Right),
            ("Perfect, that's what I wanted.", Said::Right),
            ("No, that's right", Said::Right),
            ("Great, now add one for times", Said::RightAndNew),
            ("Thanks, but the test fails now", Said::Correction),
            ("Thanks, but the old error is gone", Said::New),
            ("Thanks, but the error isn't gone", Said::Correction),
            ("Thanks, but the old error is gone and a new error is there", Said::Correction),
            ("Looks good, however the header is missing", Said::Correction),
            ("Perfect, except that it crashes on an empty file", Said::Correction),
            ("Great, but now add one for errors too", Said::RightAndNew),
            ("Thanks though", Said::Right),
            ("Great. The test fails now.", Said::Correction),
            ("Thanks. Now the build is broken", Said::Correction),
            ("No, that's right, but the test fails", Said::Correction),
            ("Perfect, but what does error code 3 mean?", Said::RightAndNew),
            ("Thanks, but don't worry about the errors", Said::RightAndNew),
            ("Thanks, although it was slow it no longer crashes", Said::RightAndNew),
            ("Great, but could we also handle the missing values?", Said::RightAndNew),
            ("Great, nothing but praise from the team, no errors", Said::RightAndNew),
            ("Thanks, but can you do it for times as well?", Said::RightAndNew),
            ("Nice, but I had hoped for something else", Said::New),
            ("Thanks, that was the only thing", Said::Right),
            ("Thanks. What does the second argument do?", Said::RightAndNew),
            ("yes", Said::GoOn),
            ("ok go ahead", Said::GoOn),
            ("no problem", Said::GoOn),
            ("Write a readme for the crate", Said::New),
            ("Add an undo button to the editor", Said::New),
            ("Revert commit abc123 on the release branch", Said::New),
        ] {
            assert_eq!(guess(&asked, text), said, "{text}");
        }
        assert_eq!(guess(&[], "No, use ISO dates."), Said::New);
    }

    #[test]
    fn a_kind_follows_from_the_request_and_from_what_was_done() {
        let wrote = Did { wrote: true, ..Did::default() };
        for (text, did, is) in [
            ("Fix the crash at start", wrote, Kind::Fix),
            ("Add a button", wrote, Kind::Feature),
            ("Add tests for the parser", wrote, Kind::Tests),
            ("What does this do?", Did::default(), Kind::Question),
            ("Describe it", Did { only_docs: true, ..wrote }, Kind::Docs),
            ("Go for it", Did { only_tests: true, ..wrote }, Kind::Tests),
            ("Rename x to y", wrote, Kind::Refactor),
            ("Hello there", Did::default(), Kind::Other),
        ] {
            assert_eq!(kind(text, did), is, "{text}");
        }
    }
}
