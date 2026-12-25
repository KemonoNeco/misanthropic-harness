//! Commands that are known to read all that is in a folder, such as `grep -r`, and which folders these are. A program can do so without
//! any sign of it, so this only keeps the usual ones from coming by a file with keys.

use std::collections::BTreeSet;

/// What stands between two signs that end a command, such as `;` or `|`.
#[derive(Default)]
struct Part {
    words: Vec<String>,
    /// It gets what the part before it says.
    is_fed: bool,
    /// Within `(` or the like, so going to a folder there counts for nothing after it.
    is_inner: bool,
}

/// A command that reads whole folders.
#[derive(Debug, PartialEq)]
pub(crate) struct Reads {
    /// The words that may say which. Without any, it is the one that it runs in.
    pub places: Vec<String>,
    /// The whole line begins by going to a folder, so this does not run in the one where the line starts.
    pub has_moved: bool,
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

/// The commands in this line that read whole folders.
pub(crate) fn whole_folders(command: &str) -> Vec<Reads> {
    // The backslash takes the meaning of the next character in Bash, and is part of a path in PowerShell. Nobody says which one it is.
    let mut all = vec![];
    for escapes in [true, false] {
        match parts(command, escapes) {
            Some(parts) => all.extend(found(&parts, command)),
            None => all.extend(roughly(command).map(|places| Reads { places, has_moved: false })),
        }
    }
    all
}

/// The folder that a word with signs of the shell surely stays in, such as `src` for `src/*.rs`. Nothing if only the shell can tell.
/// A word without such signs is given as it is.
pub(crate) fn sure_part(word: &str) -> Option<&str> {
    if word.contains(['$', '%', '`']) {
        return None;
    }
    let Some(at) = word.find(['*', '?', '[', '{']) else { return Some(word) };
    word[..at].rfind(['/', '\\']).map(|end| if end == 0 { "/" } else { &word[..end] })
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
            all.push(std::mem::replace(&mut part, Part { words: vec![], is_fed: $fed, is_inner: false }));
        }};
    }
    while let Some(now) = c.next() {
        let next = c.peek().copied();
        let is_new = word.is_none();
        part.is_inner |= within.iter().any(|w| matches!(w, In::Round | In::Tick));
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
            // Part of a word, as in `{}`, `${a}` and `a.{b,c}`. Else it holds commands.
            (None, '{') if c.clone().find(|n| *n == '}' || n.is_whitespace()) == Some('}') => {
                put('{');
                while c.next_if(|n| *n != '}').is_some_and(|n| {
                    put(n);
                    true
                }) {}
                c.next();
                put('}');
            }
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
const GO: &[&str] = &["cd", "chdir", "pushd", "sl", "set-location", "push-location"];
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

/// For the programs of Windows, whose options look like folders at the root.
fn without_switches(words: &[String]) -> Vec<String> {
    words.iter().filter(|w| !w.strip_prefix('/').is_some_and(|w| !w.contains('/'))).cloned().collect()
}

/// Where `find` begins: what stands before its first test, but for how it treats links.
fn begins(words: &[String]) -> Vec<String> {
    let rest = words.iter().skip_while(|w| ["-H", "-L", "-P"].contains(&w.as_str()) || w.starts_with("-O"));
    rest.take_while(|w| !w.starts_with(['-', '!'])).cloned().collect()
}

/// The word that is the command, behind those that only start another one.
fn command_at(words: &[String]) -> Option<usize> {
    const STARTERS: &[&str] = &["sudo", "doas", "env", "time", "nice", "nohup", "command", "exec", "builtin", "then", "do", "else", "if", "while", "!"];
    let is_set = |w: &str| w.split_once('=').is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
    words.iter().position(|w| !STARTERS.contains(&name(w).as_str()) && !w.starts_with('-') && !is_set(w))
}

fn found(parts: &[Part], whole: &str) -> Vec<Reads> {
    let is = |w: &String, all: &[&str]| all.contains(&name(w).as_str());
    let reads = parts.iter().any(|p| p.words.iter().any(|w| is(w, READS) || (!p.is_fed && is(w, SEARCHES))));
    let first = parts.iter().find(|p| !p.words.is_empty());
    let has_moved = first.is_some_and(|p| !p.is_inner && is(&p.words[0], GO));
    let (mut all, mut inner) = (vec![], vec![]);
    for (i, part) in parts.iter().enumerate() {
        let words = &part.words;
        let Some(at) = command_at(words) else { continue };
        let searches = [SEARCHES, DEEP_SEARCHES].concat();
        let is_git = is(&words[at], &["git"]);
        let git_grep = words.iter().position(|w| w == "grep").filter(|_| is_git);
        if is(&words[at], HARMLESS) || is(&words[at], &["gh"]) || (is_git && git_grep.is_none()) {
            continue;
        }
        // One command within another, such as for bash -c.
        if !is(&words[at], &searches) {
            let scripts = words.iter().filter(|w| w.contains(char::is_whitespace) && w.len() < whole.len());
            inner.extend(scripts.flat_map(|w| whole_folders(w)).map(|r| Reads { has_moved: r.has_moved || has_moved, ..r }));
        }
        if let Some(at) = words.iter().position(|w| is(w, &["xargs"])) {
            if !words[at + 1..].iter().any(|w| is(w, HARMLESS)) {
                // It gets the names from what the row of commands begins with. Only of some is it known where they look.
                let start = (0..=i).rev().find(|i| !parts[*i].is_fed).map_or(&[][..], |i| &parts[i].words[..]);
                let from = command_at(start).filter(|at| is(&start[*at], &["find", "ls", "dir", "fd"]));
                all.push(from.map(|at| begins(&start[at + 1..])).unwrap_or_default());
            }
            continue;
        }
        if let Some(at) = words.iter().position(|w| ["-exec", "-execdir", "-ok", "-okdir"].contains(&w.as_str())) {
            if !words.get(at + 1).is_some_and(|w| is(w, HARMLESS)) {
                let find = words.iter().position(|w| is(w, &["find"])).map_or(0, |i| i + 1);
                all.push(begins(&words[find.min(at)..at]));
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
                "robocopy" => (true, places(&without_switches(after))),
                n if ALWAYS.contains(&n) => (true, places(after)),
                n if COPIES.contains(&n) => (any(&|w| recurses(w) || w == "--archive" || has(w, "abdfHilLnpPrRsTuvx", "rRa")), places(after)),
                n if LISTS.contains(&n) => {
                    let deep = any(&|w| recurses(w) || has(w, "aAbcCdfFgGhHiIklLmnNopqQrRsStuUvwxXZ1", "R") || slash(w, 's'));
                    (reads && deep, places(&if slash_any(after) { without_switches(after) } else { after.to_vec() }))
                }
                "diff" => (any(&|w| recurses(w) || has(w, "abBdeEiNpqrstTuwy", "r")), places(after)),
                "xcopy" => (any(&|w| slash(w, 's') || slash(w, 'e')), places(&without_switches(after))),
                // The first is what it looks for.
                _ => (any(&|w| slash(w, 's')), without_switches(after).into_iter().skip(1).collect()),
            };
            if deep {
                all.push(given);
            }
        }
    }
    all.into_iter().map(|places| Reads { places, has_moved }).chain(inner).collect()
}

/// Whether `dir` is told to go through folders in the way of cmd.
fn slash_any(words: &[String]) -> bool {
    words.iter().any(|w| w.eq_ignore_ascii_case("/s"))
}

/// Whether `grep` or the like is told to go through folders, and what it is told to look through. What it looks for is none of that.
fn search(words: &[String], other: bool) -> (bool, Vec<String>) {
    const LONG: &[&str] = &[
        "regexp", "file", "include", "exclude", "exclude-dir", "exclude-from", "max-count", "context", "after-context", "before-context", "label",
        "directories", "devices", "binary-files",
    ];
    const LONG_OF_OTHERS: &[&str] = &["glob", "iglob", "type", "type-not", "max-depth", "replace", "threads", "color", "colors"];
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
            let value = value.or_else(|| (LONG.contains(&option) || (other && LONG_OF_OTHERS.contains(&option))).then(|| all.next().cloned()).flatten());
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
        let mut all: Vec<_> = whole_folders(command).into_iter().map(|r| if r.places.is_empty() { "own".into() } else { r.places.join(" ") }).collect();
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
            ("grep --color -rn key .", "."),
            ("grep -r --color key ../other", "../other"),
            ("grep -rn --include=*.{ts,tsx} useState ../web", "../web"),
            ("cp -r src/{a,b} x", "src/{a,b} x"),
            ("ForEach-Object { grep -r key src }", "src"),
            ("rg -i git src", "src"),
            ("tar czf x.tgz git", "czf x.tgz git"),
            ("sudo git grep key", "own"),
            ("robocopy src dst /E /R:1", "src dst"),
            ("xcopy src dst /s /e /i", "src dst"),
            ("find -L ../other -exec cat {} +", "../other"),
            ("find ../other -type f | head -20 | xargs cat", "../other"),
            ("find -L ../other -type f | xargs cat", "../other"),
            ("cat list.txt | xargs cat", "own"),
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
    fn it_only_counts_as_elsewhere_after_going_there_first() {
        let moved = |c: &str| whole_folders(c).iter().all(|r| r.has_moved);
        assert!(moved("cd src && grep -r key") && moved("bash -c 'cd src; grep -r key'"));
        assert!(!moved("grep -r key && cd src") && !moved("(cd docs && make); grep -r key") && !moved("make && cd src; grep -r key"));
    }

    #[test]
    fn of_a_word_with_signs_the_folder_before_them_is_sure() {
        for (word, sure) in [("src", Some("src")), ("src/*.ts", Some("src")), ("*.ts", None), ("a/b?/c", Some("a")), ("/*", Some("/")), ("$X/a", None), ("src/{a,b}", Some("src"))] {
            assert_eq!(sure_part(word), sure, "{word}");
        }
    }

    #[test]
    fn a_quote_that_does_not_end_hides_nothing() {
        assert!(!of("echo don't; grep -r key").is_empty());
        assert!(of("echo don't; grep key a.txt").is_empty());
    }
}
