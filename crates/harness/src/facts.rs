//! Exact details of a conversation that must outlive its summaries: ids, errors, addresses, hashes and paths. The program
//! collects them, since a model that sums up gets such things wrong or leaves them out.

use crate::env::Hidden;
use crate::model::Message;
use crate::secrets::has_secret;
use crate::tools::{cut, words};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
enum Kind {
    Id,
    Error,
    Address,
    Hash,
    Path,
}

/// The kinds in the order in which they get room, each with its title and its share of the room in percent.
const KINDS: [(Kind, &str, usize); 5] = [
    (Kind::Id, "Ids", 30),
    (Kind::Error, "Errors", 20),
    (Kind::Address, "Addresses", 20),
    (Kind::Hash, "Hashes", 10),
    (Kind::Path, "Paths", 20),
];

/// Of each kind, and the bytes of one.
const MOST: usize = 2_000;
const LONGEST: usize = 300;
/// Errors taken from one result.
const ERRORS: usize = 20;

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Fact {
    kind: Kind,
    text: String,
    /// The user or the model named it, not only a tool.
    named: bool,
}

/// In the order in which they turned up.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct Facts {
    all: Vec<Fact>,
    /// How many of them were dropped, since there were too many.
    dropped: usize,
}

fn is_uuid(w: &str) -> bool {
    let parts: Vec<_> = w.split('-').map(str::len).collect();
    parts == [8, 4, 4, 4, 12] && w.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

fn is_path(w: &str) -> bool {
    let plain = w.replace('\\', "/");
    if !plain.contains('/') || plain.starts_with("//") || plain.contains("*/") || plain.contains("/*") {
        return false;
    }
    let rooted = plain.starts_with("./") || plain.starts_with("../") || plain.starts_with("~/") || plain.get(1..3) == Some(":/");
    let last = plain.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let end = last.rsplit_once('.').is_some_and(|(n, e)| !n.is_empty() && (1..=6).contains(&e.len()) && e.chars().any(char::is_alphabetic));
    let deep = plain.starts_with('/') && plain.matches('/').count() > 1;
    plain.len() > 3 && (rooted || end || deep)
}

fn kind_of(w: &str, named: bool) -> Option<Kind> {
    let (mut digits, mut letters, mut other) = (0, 0, 0);
    for c in w.chars() {
        match c {
            c if c.is_ascii_digit() => digits += 1,
            c if c.is_alphabetic() => letters += 1,
            '-' | '_' | '#' => other += 1,
            _ => return None,
        }
    }
    let all = digits + letters + other;
    if is_uuid(w) {
        return Some(Kind::Id);
    }
    if w.starts_with('#') {
        return (letters == 0 && digits > 1 && other == 1).then_some(Kind::Id);
    }
    if (7..=128).contains(&all) && w.chars().all(|c| c.is_ascii_hexdigit()) && digits > 0 && letters > 0 {
        return Some(Kind::Hash);
    }
    // Such as ABC-123.
    let ticket = w.split_once('-').is_some_and(|(a, n)| {
        (2..=10).contains(&a.len()) && a.chars().all(|c| c.is_ascii_uppercase()) && !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())
    });
    let number = letters == 0 && other == 0 && (5..=20).contains(&digits) && named;
    // Such as req_01HX3, but not utf-8 or x86_64.
    let made_up = all >= 9 && digits > 1 && letters > 1;
    (ticket || number || made_up).then_some(Kind::Id)
}

impl Facts {
    pub fn collect(&mut self, messages: &[Message], hidden: &Hidden) {
        let mut at: HashMap<(Kind, String), usize> =
            self.all.iter().enumerate().map(|(i, f)| ((f.kind, f.text.clone()), i)).collect();
        for m in messages {
            match m {
                Message::User(t) => self.scan(t, true, hidden, &mut at),
                Message::Note(t) => self.scan(t, false, hidden, &mut at),
                Message::Assistant(r) => {
                    self.scan(&r.text, true, hidden, &mut at);
                    for c in &r.calls {
                        for key in ["file_path", "path", "notebook_path"] {
                            if let Some(p) = c.input[key].as_str() {
                                self.add(Kind::Path, p, true, hidden, &mut at);
                            }
                        }
                        let mut all = String::new();
                        words(&c.input, &mut all);
                        self.scan(&all, true, hidden, &mut at);
                    }
                }
                Message::Results(all) => {
                    for r in all {
                        self.errors(&r.text, r.error, hidden, &mut at);
                        self.scan(&r.text, false, hidden, &mut at);
                    }
                }
            }
        }
        for (kind, ..) in KINDS {
            let too_many = self.all.iter().filter(|f| f.kind == kind).count().saturating_sub(MOST);
            let mut left = too_many;
            // What the user or the model named goes last.
            for named in [false, true] {
                self.all.retain(|f| {
                    let goes = left > 0 && f.kind == kind && f.named == named;
                    left -= goes as usize;
                    !goes
                });
            }
            self.dropped += too_many;
        }
    }

    fn add(&mut self, kind: Kind, text: &str, named: bool, hidden: &Hidden, at: &mut HashMap<(Kind, String), usize>) {
        let text = text.trim();
        if text.is_empty() || (kind != Kind::Error && text.len() > LONGEST) || has_secret(text) || hidden.hide(text.into()) != text {
            return;
        }
        let text = cut(text, LONGEST).to_string();
        match at.get(&(kind, text.clone())) {
            Some(i) => self.all[*i].named |= named,
            None => {
                at.insert((kind, text.clone()), self.all.len());
                self.all.push(Fact { kind, text, named });
            }
        }
    }

    fn scan(&mut self, text: &str, named: bool, hidden: &Hidden, at: &mut HashMap<(Kind, String), usize>) {
        let between = |c: char| c.is_whitespace() || "\"'`<>()[]{}|".contains(c);
        // An address can hold what separates words elsewhere.
        let parts = |w| if str::contains(w, "://") { vec![w] } else { w.split([',', ';', '=']).collect() };
        for w in text.split(between).flat_map(parts) {
            let w = w.trim_matches(['.', ',', ';', ':', '!', '?', '*']);
            if w.len() < 3 {
                continue;
            }
            if let Some((_, rest)) = w.split_once("://") {
                // One with a user name can hold a password.
                if !rest.is_empty() && !crate::guard::authority(rest).is_empty() && !rest.split('/').next().is_some_and(|h| h.contains('@')) {
                    self.add(Kind::Address, w, named, hidden, at);
                }
                continue;
            }
            // Without a line number behind it.
            let bare = w.split(':').enumerate().take_while(|(i, p)| *i == 0 || (*i == 1 && w.get(1..2) == Some(":")) || !p.chars().all(|c| c.is_ascii_digit()));
            let path = bare.map(|(_, p)| p).collect::<Vec<_>>().join(":");
            if is_path(&path) {
                self.add(Kind::Path, &path, named, hidden, at);
            } else if let Some(kind) = kind_of(w, named) {
                self.add(kind, w, named, hidden, at);
            }
        }
    }

    fn errors(&mut self, text: &str, failed: bool, hidden: &Hidden, at: &mut HashMap<(Kind, String), usize>) {
        const BEGIN: &[&str] = &["error", "fatal:", "traceback", "exception", "panic"];
        let is_error = |l: &&str| {
            let low = l.trim_start().to_lowercase();
            BEGIN.iter().any(|b| low.starts_with(b)) || low.contains(" panicked at ") || low.contains("error: ")
        };
        let first = text.lines().find(|l| !l.trim().is_empty()).filter(|_| failed);
        for l in first.into_iter().chain(text.lines().filter(is_error).take(ERRORS)) {
            self.add(Kind::Error, l, failed, hidden, at);
        }
    }

    /// The list in at most about this many bytes, and how many are missing from it. Empty if there is nothing to list.
    pub fn list(&self, room: usize) -> String {
        let (mut out, mut left_out, mut spare) = (String::new(), self.dropped, 0);
        for (kind, title, share) in KINDS {
            let of_kind: Vec<_> = self.all.iter().filter(|f| f.kind == kind).collect();
            let mut left = room * share / 100 + spare;
            // First what the user or the model named, the newest first. Then in turn the oldest, which summaries lose
            // first, and the newest.
            let (named, others): (Vec<_>, Vec<_>) = (0..of_kind.len()).partition(|i| of_kind[*i].named);
            let half = others.len().div_ceil(2);
            let ends = (0..half).flat_map(|i| [others[i], others[others.len() - 1 - i]]);
            let mut taken: Vec<usize> = vec![];
            for i in named.into_iter().rev().chain(ends) {
                let size = of_kind[i].text.len() + 3;
                if size <= left && !taken.contains(&i) {
                    left -= size;
                    taken.push(i);
                }
            }
            spare = left;
            taken.sort();
            left_out += of_kind.len() - taken.len();
            if !taken.is_empty() {
                let lines: String = taken.iter().map(|i| format!("- {}\n", of_kind[*i].text)).collect();
                out += &format!("{title}:\n{lines}");
            }
        }
        if left_out > 0 {
            out += &format!("[{left_out} more did not fit here]\n");
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(text: &str) -> String {
        let mut f = Facts::default();
        f.collect(&[Message::Note(text.into())], &Hidden::default());
        f.list(10_000)
    }

    #[test]
    fn exact_details_are_found_and_ordinary_words_are_not() {
        let text = "Order req_01HX3 of ABC-123 (see #4711) in src/main.rs:12:5 and C:\\work\\a.txt, commit 3f2a9bc. \
                    See https://example.com/a?b=1. id 123e4567-e89b-12d3-a456-426614174000";
        let list = of(text);
        for part in [
            "- req_01HX3\n", "- ABC-123\n", "- #4711\n", "- src/main.rs\n", "- C:\\work\\a.txt\n", "- 3f2a9bc\n",
            "- https://example.com/a?b=1\n", "- 123e4567-e89b-12d3-a456-426614174000\n",
        ] {
            assert!(list.contains(part), "{part}: {list}");
        }
        assert_eq!(of("and/or a yes/no question on 12/24, with utf-8 and x86_64. 3 of 17 // no"), "");
    }

    #[test]
    fn keys_are_never_listed() {
        let key = format!("ghp_{}", "a1B2".repeat(9));
        let list = of(&format!("{key} https://me:secret1@example.com/x https://example.com/?t={key}"));
        assert_eq!(list, "");
    }

    #[test]
    fn a_long_list_keeps_the_first_the_last_and_what_was_named_and_says_what_is_missing() {
        let mut f = Facts::default();
        let many: String = (0..3000).map(|i| format!("item-number-{i:05} ")).collect();
        f.collect(&[Message::User("about item-number-01500".into()), Message::Note(many)], &Hidden::default());
        let list = f.list(2000);
        for n in ["01500", "02999"] {
            assert!(list.contains(n), "{n}: {list}");
        }
        assert!(list.len() < 2200 && list.contains("more did not fit"), "{list}");
    }
}
