//! Commands that are known to read all that is in a folder, such as `grep -r`, and which folders these are. A program can do so without
//! any sign of it, so this only keeps the usual ones from coming by a file with keys.

use std::collections::BTreeSet;

/// What stands between two signs that end a command, such as `;` or `|`.
#[derive(Default)]
struct Part {
    words: Vec<String>,
    /// It gets what the part before it says.
    is_fed: bool,
}

/// What a word is in at some point.
#[derive(Clone, Copy, PartialEq)]
enum In {
    Single,
    Double,
    /// `(` or `$(`.
    Round,
    Tick,
}

/// For each command that reads whole folders, the words that may say which. Without any, it is the one that it runs in. The same goes
/// for a word that only the shell can tell the meaning of.
pub(crate) fn whole_folders(command: &str) -> Vec<Vec<String>> {
    // The backslash takes the meaning of the next character in Bash, and is part of a path in PowerShell. Nobody says which one it is.
    let mut all = vec![];
    for escapes in [true, false] {
        match parts(command, escapes) {
            Some(parts) => all.extend(found(&parts, command)),
            None => all.extend(roughly(command)),
        }
    }
    all
}

/// Whether only the shell can tell what a word stands for.
pub(crate) fn is_open(word: &str) -> bool {
    word.contains(['$', '*', '?', '[', '%'])
}

/// Nothing if a quote does not end.
fn parts(command: &str, escapes: bool) -> Option<Vec<Part>> {
    let (mut all, mut part, mut word): (Vec<Part>, _, Option<String>) = (vec![], Part::default(), None);
    let mut within: Vec<In> = vec![];
    // The next word is where something is written to or read from.
    let mut skips = false;
    let mut c = command.chars().peekable();
    macro_rules! ends_word {
        () => {
            if let Some(w) = word.take() {
                if !std::mem::take(&mut skips) {
                    part.words.push(w);
                }
            }
        };
    }
    macro_rules! ends_part {
        ($fed:expr) => {{
            ends_word!();
            skips = false;
            all.push(std::mem::replace(&mut part, Part { words: vec![], is_fed: $fed }));
        }};
    }
    while let Some(now) = c.next() {
        let next = c.peek().copied();
        let (is_new, last) = (word.is_none(), word.as_ref().and_then(|w| w.chars().last()));
        let in_variable = word.as_ref().is_some_and(|w| w.contains("${"));
        let mut put = |t: char| word.get_or_insert_with(String::new).push(t);
        let quote = within.last().copied().filter(|w| matches!(w, In::Single | In::Double));
        match (quote, now) {
            (Some(In::Single), '\'') | (Some(In::Double), '"') => {
                within.pop();
            }
            (Some(In::Single), t) => put(t),
            (_, '\\') if escapes && next.is_some_and(|n| n == '\n' || "\\;|&()<>\"'`$ ".contains(n)) => match c.next() {
                Some('\n') | None => {}
                Some(n) => put(n),
            },
            (_, '$') if next == Some('(') => {
                put('$');
                c.next();
                ends_part!(false);
                within.push(In::Round);
            }
            (_, '`') => {
                ends_part!(false);
                if within.last() == Some(&In::Tick) {
                    within.pop();
                } else {
                    within.push(In::Tick);
                }
            }
            (Some(_), t) => put(t),
            (None, '\'' | '"') => {
                word.get_or_insert_with(String::new);
                within.push(if now == '"' { In::Double } else { In::Single });
            }
            (None, '(') => {
                ends_part!(false);
                within.push(In::Round);
            }
            (None, ')') => {
                ends_part!(false);
                if within.last() == Some(&In::Round) {
                    within.pop();
                }
            }
            (None, '{') if next == Some('}') => {
                c.next();
                put('{');
                put('}');
            }
            (None, '{') if last == Some('$') => put('{'),
            (None, '}') if in_variable => put('}'),
            (None, '{' | '}' | ';' | '\n') => ends_part!(false),
            (None, '|') => {
                let is_or = next == Some('|');
                if is_or || next == Some('&') {
                    c.next();
                }
                ends_part!(!is_or);
            }
            (None, '&') if next != Some('>') => {
                if next == Some('&') {
                    c.next();
                }
                ends_part!(false);
            }
            (None, '&') => {}
            (None, '<' | '>') => {
                // The number of what is led elsewhere, as in 2>.
                if word.as_ref().is_some_and(|w| w.bytes().all(|b| b.is_ascii_digit())) {
                    word = None;
                }
                ends_word!();
                while c.next_if(|n| "<>|-".contains(*n)).is_some() {}
                if c.next_if_eq(&'&').is_some() {
                    while c.next_if(|n| n.is_ascii_digit() || *n == '-').is_some() {}
                } else {
                    skips = true;
                }
            }
            (None, '#') if is_new => while c.next_if(|n| *n != '\n').is_some() {},
            (None, t) if t.is_whitespace() => ends_word!(),
            (None, t) => put(t),
        }
    }
    part.words.extend(word.filter(|_| !skips));
    all.push(part);
    within.is_empty().then_some(all)
}

const ALWAYS: &[&str] = &["tar", "zip", "7z", "compress-archive", "robocopy", "rsync"];
const COPIES: &[&str] = &["cp", "scp", "copy-item", "cpi"];
const LISTS: &[&str] = &["gci", "ls", "dir", "get-childitem"];
const SEARCHES: &[&str] = &["grep", "egrep", "fgrep", "zgrep"];
/// These need no option for it.
const DEEP_SEARCHES: &[&str] = &["rg", "ag", "ack"];
/// To list is not to read. That takes one of these behind it.
const READS: &[&str] = &["cat", "gc", "type", "get-content", "select-string", "sls", "cp", "copy-item", "cpi"];
/// What only says or makes what it is given.
const HARMLESS: &[&str] = &["echo", "printf", "write-output", "write-host", "basename", "dirname", "mkdir", "touch"];

fn name(word: &str) -> String {
    word.rsplit(['/', '\\']).next().unwrap_or("").to_lowercase().trim_end_matches(".exe").into()
}

/// The word is one dash with short options of these, and one of those that are wanted.
fn has(word: &str, known: &str, wanted: &str) -> bool {
    let Some(short) = word.strip_prefix('-').filter(|s| !s.is_empty()) else { return false };
    short.chars().all(|c| known.contains(c)) && short.contains(|c| wanted.contains(c))
}

fn places(words: &[String]) -> Vec<String> {
    words.iter().filter(|w| !w.starts_with('-')).cloned().collect()
}

fn found(parts: &[Part], whole: &str) -> Vec<Vec<String>> {
    let is = |w: &String, all: &[&str]| all.contains(&name(w).as_str());
    let reads = parts.iter().any(|p| p.words.iter().any(|w| is(w, READS) || (!p.is_fed && is(w, SEARCHES))));
    let mut all = vec![];
    for (i, part) in parts.iter().enumerate() {
        let words = &part.words;
        let Some(first) = words.first() else { continue };
        let searches = [SEARCHES, DEEP_SEARCHES].concat();
        let is_git = words.iter().any(|w| is(w, &["git"]));
        let git_grep = words.iter().position(|w| w == "grep").filter(|_| is_git);
        if is(first, HARMLESS) || is(first, &["gh"]) || (is_git && git_grep.is_none()) {
            continue;
        }
        // One command within another, such as for bash -c.
        if !is(first, &searches) {
            let inner = words.iter().filter(|w| w.contains(char::is_whitespace) && w.len() < whole.len());
            all.extend(inner.flat_map(|w| whole_folders(w)));
        }
        if let Some(at) = words.iter().position(|w| is(w, &["xargs"])) {
            if !words[at + 1..].iter().any(|w| is(w, HARMLESS)) {
                // It gets the names from what comes before it.
                let from = i.checked_sub(1).filter(|_| part.is_fed).map(|i| parts[i].words.iter().skip(1).take_while(|w| !w.starts_with('-')));
                all.push(from.into_iter().flatten().cloned().collect());
            }
            continue;
        }
        if let Some(at) = words.iter().position(|w| ["-exec", "-execdir", "-ok", "-okdir"].contains(&w.as_str())) {
            if !words.get(at + 1).is_some_and(|w| is(w, HARMLESS)) {
                let find = words.iter().position(|w| is(w, &["find"])).map_or(0, |i| i + 1);
                all.push(words[find.min(at)..at].iter().take_while(|w| !w.starts_with('-')).cloned().collect());
            }
            continue;
        }
        if let Some(at) = git_grep {
            all.push(search(&words[at + 1..], false).1);
            continue;
        }
        let known = |w: &String| is(w, &searches) || [ALWAYS, COPIES, LISTS, &["diff", "xcopy", "findstr"]].iter().any(|all| is(w, all));
        for (at, word) in words.iter().enumerate().filter(|(_, w)| known(w)) {
            let after = &words[at + 1..];
            let any = |f: &dyn Fn(&str) -> bool| after.iter().any(|w| f(w));
            // PowerShell takes the beginning of -Recurse for it.
            let recurses = |w: &str| w.eq_ignore_ascii_case("-r") || w.to_lowercase().starts_with("-re") || w.starts_with("--rec");
            let slash = |w: &str, letter| w.strip_prefix('/').is_some_and(|w| w.len() < 6 && w.to_lowercase().contains(letter) && !w.contains('/'));
            let (deep, given) = match name(word).as_str() {
                n if SEARCHES.contains(&n) => search(after, false),
                n if DEEP_SEARCHES.contains(&n) => {
                    let given = search(after, true).1;
                    (!given.is_empty() || !part.is_fed, given)
                }
                n if ALWAYS.contains(&n) => (true, places(after)),
                n if COPIES.contains(&n) => (any(&|w| recurses(w) || w == "--archive" || has(w, "abdfHilLnpPrRsTuvx", "rRa")), places(after)),
                n if LISTS.contains(&n) => (reads && any(&|w| recurses(w) || has(w, "aAbcCdfFgGhHiIklLmnNopqQrRsStuUvwxXZ1", "R") || slash(w, 's')), places(after)),
                "diff" => (any(&|w| recurses(w) || has(w, "abBdeEiNpqrstTuwy", "r")), places(after)),
                "xcopy" => (any(&|w| slash(w, 's') || slash(w, 'e')), places(after)),
                // The first is what it looks for.
                _ => (any(&|w| slash(w, 's')), after.iter().filter(|w| !w.starts_with('/')).skip(1).cloned().collect()),
            };
            if deep {
                all.push(given);
            }
        }
    }
    all
}

/// Whether `grep` or the like is told to go through folders, and what it is told to look through. What it looks for is none of that.
fn search(words: &[String], other: bool) -> (bool, Vec<String>) {
    const LONG: &[&str] = &[
        "regexp", "file", "include", "exclude", "exclude-dir", "exclude-from", "max-count", "context", "after-context", "before-context", "label",
        "directories", "devices", "binary-files", "glob", "iglob", "type", "type-not", "max-depth", "replace", "threads", "color", "colors",
    ];
    // Those with a value.
    let with_value = if other { "efABCmgtTjMdrE" } else { "efABCmdD" };
    let (mut deep, mut has_pattern, mut only_places) = (false, false, false);
    let mut given = vec![];
    let mut all = words.iter();
    while let Some(word) = all.next() {
        if only_places || !word.starts_with('-') || word == "-" {
            given.push(word.clone());
        } else if word == "--" {
            only_places = true;
        } else if let Some(long) = word.strip_prefix("--") {
            let (option, value) = long.split_once('=').map_or((long, None), |(o, v)| (o, Some(v.to_string())));
            deep |= option.starts_with("rec") || option.starts_with("deref");
            let value = value.or_else(|| LONG.contains(&option).then(|| all.next().cloned()).flatten());
            deep |= option.starts_with("dir") && value.is_some_and(|v| v == "recurse");
            has_pattern |= option == "regexp" || option == "file" || (other && option == "files");
        } else {
            for (i, c) in word.char_indices().skip(1) {
                if with_value.contains(c) {
                    let rest = &word[i + c.len_utf8()..];
                    let value = if rest.is_empty() { all.next().cloned().unwrap_or_default() } else { rest.into() };
                    deep |= c == 'd' && value == "recurse";
                    has_pattern |= c == 'e' || c == 'f';
                    break;
                }
                deep |= c == 'r' || c == 'R';
            }
        }
    }
    if !has_pattern && !given.is_empty() {
        given.remove(0);
    }
    (deep, given)
}

/// For a command that can't be taken apart: any sign of it counts, and each word can be a folder.
fn roughly(command: &str) -> Option<Vec<String>> {
    let words: BTreeSet<_> = command.split(|c: char| c.is_whitespace() || "\"'`;|&(){}<>".contains(c)).filter(|w| !w.is_empty()).map(String::from).collect();
    let is = |all: &[&str]| words.iter().any(|w| all.contains(&name(w).as_str()));
    let deep = words.iter().any(|w| (w.starts_with('-') && w.contains(['r', 'R', 'a'])) || ["/s", "/e", "/S", "/E"].contains(&w.as_str()));
    let always = is(ALWAYS) || is(DEEP_SEARCHES) || is(&["xargs", "-exec", "-execdir"]);
    let sometimes = is(COPIES) || is(SEARCHES) || is(&["diff", "xcopy", "findstr"]) || (is(LISTS) && is(READS));
    // What only the shell knows stands for the folder that it runs in.
    (always || (sometimes && deep)).then(|| words.into_iter().chain(["$".into()]).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(command: &str) -> Vec<String> {
        let mut all: Vec<_> = whole_folders(command).into_iter().map(|w| if w.is_empty() { "own".into() } else { w.join(" ") }).collect();
        all.sort();
        all.dedup();
        all
    }

    #[test]
    fn what_is_looked_for_and_where_the_answer_goes_are_no_folders() {
        for (command, folders) in [
            ("grep -r key", "own"),
            ("grep -r key 2>out.txt", "own"),
            ("grep -r key > out.txt 2>&1", "own"),
            ("grep -r -e key -e test", "own"),
            ("grep -rniIw KEY", "own"),
            ("grep -rn -A 3 --include '*.rs' 'two words' src docs", "src docs"),
            ("grep -rnA3 key src", "src"),
            ("grep --directories=recurse key", "own"),
            ("grep -d recurse key", "own"),
            ("grep -rE \"a|b\" src", "src"),
            ("grep -r \"it's\" src # don't", "src"),
            ("rg key", "own"),
            ("rg -g '*.rs' key src", "src"),
            ("cat x | grep -r key", "own"),
            ("git -C . grep key", "own"),
            ("bash -c 'cd x; grep -r key src'", "src"),
            ("echo \"$(grep -r key src)\"", "src"),
            ("grep -r key $(pwd)", "$"),
            ("cp -a src ../x", "src ../x"),
            ("Copy-Item -Recurse \"src\\\" x", "src\\ x"),
            ("find src -name x -exec cat {} \\;", "src"),
            ("find src -type f | xargs cat", "src"),
            ("Get-ChildItem -Recurse | Get-Content", "own"),
            ("Get-ChildItem src -Recurse | % { cat $_ }", "src"),
            ("findstr /si key *.txt", "*.txt"),
            ("diff -ru a b", "a b"),
        ] {
            assert!(of(command).contains(&folders.to_string()), "{command}: {:?}", of(command));
        }
    }

    #[test]
    fn what_reads_no_folder_is_left_alone() {
        for command in [
            "echo hello | grep -A3 hello", "cargo test 2>&1 | grep -A3 error", "ls -a | grep main", "ls -ltra | grep main", "echo x | xargs echo",
            "echo hi | rg hi", "echo hi | rg -A 3 hi", "ls -la", "grep key notes.txt", "git commit -m 'use grep -r'", "echo 'grep -r x'", "cp -f a b",
            "Copy-Item -Force a b", "find . -name x -prune", "cat a.txt | sort -r", "diff a b",
        ] {
            assert!(of(command).is_empty(), "{command}: {:?}", of(command));
        }
    }

    #[test]
    fn a_quote_that_does_not_end_hides_nothing() {
        assert!(!of("echo don't; grep -r key").is_empty());
        assert!(of("echo don't; grep key a.txt").is_empty());
    }
}
