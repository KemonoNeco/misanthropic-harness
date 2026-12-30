//! Commands that are known to read all that is in a folder, such as `grep -r`, and which folders these are. A program can do so without
//! any sign of it, so this only keeps the usual ones from coming by a file with keys.

use std::collections::BTreeSet;

/// What stands before a command.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Sep {
    /// `;`, a new line, a bracket, or nothing.
    #[default]
    Then,
    And,
    Or,
    /// It gets what the part before it says.
    Pipe,
    Beside,
}

/// What stands between two signs that end a command, such as `;` or `|`.
#[derive(Default)]
struct Part {
    words: Vec<String>,
    before: Sep,
    /// Within how many `(` or the like it is.
    depth: usize,
}

impl Part {
    /// Going to a folder there counts for nothing after it.
    fn is_inner(&self) -> bool {
        self.depth > 0
    }
}

/// Where a command of a line runs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Runs {
    /// Perhaps where the line starts, or in any folder that it goes to.
    Anywhere,
    /// The line begins by going to a folder. If that fails, it goes on where it is.
    ThereOrHere,
    /// The same, but it does not run if that fails.
    There,
}

/// A command that reads whole folders.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Reads {
    /// The words that say which.
    pub places: Vec<String>,
    /// The names of the files that it opens there, as patterns. All, if there is none.
    pub only: Vec<String>,
    pub runs: Runs,
}

/// What a word is in at some point.
#[derive(Clone, Copy, PartialEq)]
enum In {
    Single,
    Double,
    /// `(`.
    Round,
    /// `$(`, in the middle of another command.
    Inner,
    Tick,
}

/// The commands in this line that read whole folders.
pub(crate) fn whole_folders(command: &str) -> Vec<Reads> {
    // In Bash, a backslash takes the meaning of the next character. In PowerShell it is part of a path, and the backtick does that.
    // Nobody says which one it is.
    let command = &without_text(command).unwrap_or(command.into());
    let ways = [true, false].map(|bash| parts(command, bash));
    // A shell does not run what has a quote without an end. But these can hold quotes that are none.
    let is_odd = ["<<", "$'", "@\"", "@'"].iter().any(|s| command.contains(s)) || ways.iter().all(Option::is_none);
    let mut all = vec![];
    for way in ways {
        match way {
            Some(parts) => all.extend(found(&parts, command)),
            None if is_odd => all.extend(roughly(command)),
            None => {}
        }
    }
    for r in &mut all {
        r.places = r.places.iter().flat_map(|w| spelled_out(w)).collect();
        r.only.iter_mut().for_each(|o| *o = o.replace("\\*", "*"));
        // These are for the shell, or mean something else in some programs.
        if r.only.iter().any(|o| o.contains(['{', '[', '$', '/', '\\', '`'])) {
            r.only.clear();
        }
    }
    all
}

/// The command without the text of its here-document. Only for the plain ways to write a file as the last step, and to give the message of
/// a commit. In all others something may run the text.
fn without_text(command: &str) -> Option<String> {
    let (before, after) = command.split_once("<<").filter(|(_, after)| !after.contains("<<"))?;
    let (line, body) = after.split_once('\n')?;
    let line = line.trim_end_matches('\r');
    let word = line.strip_prefix('-').unwrap_or(line).trim_start();
    let quote = word.chars().next().filter(|c| "'\"".contains(*c));
    let word = quote.map_or(word, |_| &word[1..]);
    let (end, mut tail) = word.split_at(word.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(word.len()));
    if let Some(q) = quote {
        tail = tail.strip_prefix(q)?;
    }
    // In the text, a shell still runs what stands in `$(`.
    if end.is_empty() || !(tail.is_empty() || tail.starts_with(' ')) || (quote.is_none() && (body.contains("$(") || body.contains('`'))) {
        return None;
    }
    let mut rest = body;
    loop {
        let (line, next) = rest.split_once('\n').unwrap_or((rest, ""));
        if line.trim_start_matches('\t').trim_end_matches('\r') == end {
            rest = next;
            break;
        }
        if next.is_empty() {
            return None;
        }
        rest = next;
    }
    let is_plain = |text: &str| !text.replace("&&", ";").contains(|c: char| "'\"`()|{}\\$#&<".contains(c));
    let last = |text: &str| text.replace("&&", ";").rsplit([';', '\n']).next().unwrap_or("").split_whitespace().map(String::from).collect::<Vec<_>>();
    if let Some(start) = before.trim_end().strip_suffix("\"$(cat") {
        let words = last(start);
        let is_commit = words.len() > 2 && words[..2] == ["git", "commit"] && words.last().is_some_and(|w| w.starts_with('-') && !w.starts_with("--") && w.ends_with('m') || w == "--message");
        let rest = rest.trim_start().strip_prefix(")\"")?;
        return (is_commit && is_plain(start) && tail.trim().is_empty()).then(|| format!("{start} text {rest}"));
    }
    let words = last(before);
    let takes = match words.first()?.as_str() {
        "cat" => words.len() == 1 || words[1].starts_with('>'),
        "tee" => true,
        "git" => words.get(1).is_some_and(|w| w == "commit"),
        _ => false,
    };
    let leads = tail.trim().is_empty() || (tail.trim().starts_with('>') && !tail.contains(';') && !tail.contains('&'));
    (takes && leads && is_plain(before) && is_plain(tail) && rest.trim().is_empty()).then(|| format!("{before} {tail}"))
}

/// Whether the line goes to another folder exactly once, also within other commands.
fn goes_once(command: &str) -> bool {
    let words = command.split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_')).map(str::to_lowercase);
    words.filter(|w| GO.contains(&w.as_str()) || ["popd", "pop-location"].contains(&w.as_str())).count() == 1
}

/// What the shell makes of `a{b,c}`. PowerShell takes `a,b` for a list.
fn spelled_out(word: &str) -> Vec<String> {
    let (mut left, mut all) = (vec![word.to_string()], vec![]);
    while let Some(w) = left.pop() {
        if left.len() + all.len() > 100 {
            all.push("$".into());
            break;
        }
        let inner = w.match_indices('}').find_map(|(end, _)| {
            let start = w[..end].rfind('{')?;
            w[start..end].contains(',').then_some((start, end))
        });
        match inner {
            Some((start, end)) => left.extend(w[start + 1..end].split(',').map(|x| format!("{}{x}{}", &w[..start], &w[end + 1..]))),
            None => {
                if w.contains(',') {
                    all.extend(w.split(',').filter(|x| !x.is_empty()).map(String::from));
                }
                // Of `src/$X`, at least `src` is known.
                if let Some(end) = w.find(['$', '%', '`']).and_then(|at| w[..at].rfind(['/', '\\'])) {
                    all.push(w[..end.max(1)].into());
                }
                all.push(w);
            }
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
fn parts(command: &str, bash: bool) -> Option<Vec<Part>> {
    let (mut all, mut part, mut word): (Vec<Part>, _, Option<String>) = (vec![], Part::default(), None);
    let mut within: Vec<In> = vec![];
    // The next word is where something is written to or read from.
    let mut skips = false;
    // The commands around a `$(`, which go on after it.
    let mut outer = vec![];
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
        ($before:expr) => {{
            ends_word!();
            skips = false;
            all.push(std::mem::replace(&mut part, Part { words: vec![], before: $before, depth: 0 }));
        }};
    }
    while let Some(now) = c.next() {
        let next = c.peek().copied();
        let is_new = word.is_none();
        part.depth = part.depth.max(within.iter().filter(|w| matches!(w, In::Round | In::Inner | In::Tick)).count());
        let mut put = |t: char| word.get_or_insert_with(String::new).push(t);
        let quote = within.last().copied().filter(|w| matches!(w, In::Single | In::Double));
        match (quote, now) {
            (Some(In::Single), '\'') | (Some(In::Double), '"') => {
                within.pop();
            }
            (Some(In::Single), t) => put(t),
            (_, '\\') if bash && next.is_some_and(|n| n == '\n' || "\\;|&()<>\"'`$ ".contains(n)) => match c.next() {
                Some('\n') | None => {}
                Some(n) => put(n),
            },
            (_, '$') if next == Some('(') => {
                put('$');
                c.next();
                outer.push((std::mem::take(&mut part), word.take(), std::mem::take(&mut skips)));
                within.push(In::Inner);
            }
            (_, '`') if !bash => match c.next() {
                Some('\r') => {
                    c.next_if_eq(&'\n');
                }
                Some('\n') | None => {}
                Some(n) => put(n),
            },
            (_, '`') => {
                ends_part!(Sep::Then);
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
                ends_part!(Sep::Then);
                within.push(In::Round);
            }
            (None, ')') => {
                ends_part!(Sep::Then);
                match within.last() {
                    Some(In::Round) => _ = within.pop(),
                    Some(In::Inner) => {
                        within.pop();
                        (part, word, skips) = outer.pop().unwrap_or_default();
                    }
                    _ => {}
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
            (None, '{' | '}' | ';' | '\n') => ends_part!(Sep::Then),
            (None, '|') => {
                let is_or = next == Some('|');
                if is_or || next == Some('&') {
                    c.next();
                }
                ends_part!(if is_or { Sep::Or } else { Sep::Pipe });
            }
            (None, '&') if next != Some('>') => {
                let is_and = c.next_if_eq(&'&').is_some();
                ends_part!(if is_and { Sep::And } else { Sep::Beside });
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
    if !bash {
        // `a, b` is one list, and `$x=` can stand right before a command.
        for part in &mut all {
            let mut words: Vec<String> = vec![];
            for mut word in part.words.drain(..) {
                // `[string]$x=a` and `$x =a`.
                if let Some(at) = word.find("]$").filter(|_| word.starts_with('[')) {
                    word = word[at + 1..].into();
                }
                if word.len() > 1 && word.starts_with('=') && words.last().is_some_and(|w| w.starts_with('$')) {
                    word.remove(0);
                }
                match words.last_mut() {
                    Some(last) if last.ends_with(',') || word.starts_with(',') => *last += &word,
                    _ => match word.split_once('=').filter(|(name, rest)| name.starts_with('$') && !rest.is_empty()) {
                        Some((name, rest)) => words.extend([format!("{name}="), rest.into()]),
                        None => words.push(word),
                    },
                }
            }
            part.words = words;
        }
    }
    within.is_empty().then_some(all)
}

const COPIES: &[&str] = &["cp", "scp", "copy", "copy-item", "cpi", "rsync"];
const LISTS: &[&str] = &["gci", "ls", "dir", "get-childitem"];
const SEARCHES: &[&str] = &["grep", "egrep", "fgrep", "zgrep"];
/// These need no option for it.
const DEEP_SEARCHES: &[&str] = &["rg", "ag", "ack", "rgrep"];
const OTHERS: &[&str] = &["tar", "zip", "7z", "7za", "7zr", "compress-archive", "robocopy", "xcopy", "findstr", "diff"];
/// Those that only PowerShell knows.
const CMDLETS: &[&str] = &["gci", "get-childitem", "copy-item", "cpi", "compress-archive"];
/// To list is not to read. That takes one of these, too.
const READS: &[&str] = &["cat", "gc", "type", "get-content", "select-string", "sls", "cp", "copy", "copy-item", "cpi", "format-hex", "fhx", "findstr", "more.com"];
/// The same, but what comes through a pipe is only text for them.
const READS_NAMED: &[&str] = &["head", "tail", "less", "more", "sed", "awk"];
/// These also belong to PowerShell alone.
const PIPES: &[&str] = &["gc", "get-content", "select-string", "sls", "foreach-object", "format-hex", "fhx"];
const GO: &[&str] = &["cd", "chdir", "pushd", "sl", "set-location", "push-location"];
/// What only says or makes what it is given, or asks about programs.
const HARMLESS: &[&str] = &["echo", "printf", "write-output", "write-host", "basename", "dirname", "mkdir", "touch", "gh", "which", "where", "whereis", "man", "get-command", "gcm", "type"];
/// What does not tell what is in the files that it is given.
const QUIET: &[&str] = &["rm", "rmdir", "unlink", "chmod", "chown", "wc", "stat", "ls", "file", "du", "md5sum", "sha1sum", "sha256sum", "test", "kill", "date"];
/// Of all that comes through a pipe, these only say how much it is.
const COUNTS: &[&str] = &["wc", "measure-object", "measure"];
/// What these say are no files.
const NO_NAMES: &[&str] = &["seq", "ps", "date"];

type Found = (Vec<String>, Vec<String>);

fn name(word: &str) -> String {
    word.rsplit(['/', '\\']).next().unwrap_or("").to_lowercase().trim_end_matches(".exe").into()
}

fn is(word: &str, all: &[&str]) -> bool {
    all.contains(&name(word).as_str())
}

fn is_known(word: &str) -> bool {
    [COPIES, LISTS, SEARCHES, DEEP_SEARCHES, OTHERS].iter().any(|all| is(word, all))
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

/// Where `find` begins, and which names it gives to a command. One that goes through folders also reads what is in one with such a name.
fn begins(words: &[String], to: &[String]) -> Found {
    let rest = words.iter().skip_while(|w| ["-H", "-L", "-P"].contains(&w.as_str()) || w.starts_with("-O"));
    let places = rest.take_while(|w| !w.starts_with(['-', '!', '('])).cloned().collect();
    let is = |w: &String, all: &[&str]| all.contains(&w.as_str());
    let at = |all: &[&str]| words.iter().enumerate().filter(|(_, w)| is(w, all)).map(|(i, _)| i).collect::<Vec<_>>();
    let ors = at(&["-o", "-or", ","]);
    let names = at(&["-name", "-iname"]);
    let only: Vec<_> = names.iter().filter_map(|i| words.get(i + 1).cloned()).collect();
    // Only the plain forms are sure: nothing is turned around, and an "or" stands between names alone.
    let is_plain = at(&["!", "-not"]).iter().all(|i| words.get(i + 1).is_some_and(|w| is(w, &["-path", "-wholename"])));
    let is_or_of_names = ors.is_empty() || (only.len() == ors.len() + 1 && ors.iter().all(|i| names.contains(&(i + 1)) && *i > 1 && names.contains(&(i - 2))));
    let (open, close) = (at(&["("]), at(&[")"]));
    let is_file = words.windows(2).enumerate().any(|(i, w)| {
        let is_out = match (&open[..], &close[..]) {
            ([], []) => ors.is_empty(),
            ([a], [b]) => (i < *a || i > *b) && ors.iter().all(|o| a < o && o < b),
            _ => false,
        };
        w[0] == "-type" && w[1] == "f" && is_out
    });
    let sure = is_plain && is_or_of_names && (is_file || opens_files_alone(to));
    (places, if sure { only } else { vec![] })
}

/// Whether the command surely does not go through folders that it is given.
fn opens_files_alone(words: &[String]) -> bool {
    let words = if words.first().is_some_and(|w| w.starts_with("-exec")) { &words[1..] } else { words };
    let Some((first, rest)) = words.split_first() else { return false };
    let goes = |w: &String| (w.starts_with('-') && !w.starts_with("--") && w.contains(['r', 'R', 'd', 'a'])) || ["--r", "--d", "--a"].iter().any(|o| w.starts_with(o));
    is(first, &["cat", "head", "tail", "wc", "cp", "grep", "egrep", "fgrep"]) && !rest.iter().any(goes)
}

/// The word that is the command, behind those that only start another one. None if it is only asked where a command is.
fn command_at(words: &[String]) -> Option<usize> {
    const STARTERS: &[&str] = &[
        "sudo", "doas", "env", "time", "timeout", "nice", "ionice", "nohup", "stdbuf", "command", "exec", "builtin", "then", "do", "else", "if", "while", "!",
    ];
    let is_set = |w: &str| w.split_once('=').is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
    let is_number = |w: &str| w.starts_with(|c: char| c.is_ascii_digit()) && w.trim_end_matches(['s', 'm', 'h', 'd']).chars().all(|c| c.is_ascii_digit() || c == '.');
    let mut starter = String::new();
    let mut at = 0;
    while let Some(w) = words.get(at) {
        if STARTERS.contains(&name(w).as_str()) {
            starter = name(w);
        } else if w.starts_with('-') {
            let with_value: &[&str] = match starter.as_str() {
                "command" if ["-v", "-V"].contains(&w.as_str()) => return None,
                "sudo" | "doas" => &["-u", "-g", "-h", "-p", "-C", "-D", "-U", "-T", "-R"],
                "env" => &["-u", "-C"],
                "nice" => &["-n"],
                "ionice" => &["-c", "-n"],
                "timeout" => &["-s", "-k"],
                "stdbuf" => &["-i", "-o", "-e"],
                _ => &[],
            };
            at += usize::from(with_value.contains(&w.as_str()));
        } else if !is_set(w) && !(starter == "timeout" && is_number(w)) {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// What surrounds a command.
#[derive(Clone, Copy)]
struct Around<'a> {
    is_fed: bool,
    /// Something reads the files that it lists.
    is_used: bool,
    /// The command that the row begins with, which gives the names.
    start: &'a [String],
}

/// Such as `[IO.File]::ReadAllText`.
fn reads_by_dotnet(word: &str) -> bool {
    let low = word.to_lowercase();
    low.contains("streamreader") || low.contains("opentext") || low.contains("]::") && ["io.", "file", "read", "stream"].iter().any(|s| low.contains(s))
}

fn found(parts: &[Part], whole: &str) -> Vec<Reads> {
    let command = |p: &Part| command_at(&p.words).map(|at| name(&p.words[at])).unwrap_or_default();
    let has = |all: &[&str]| parts.iter().any(|p| p.words.iter().any(|w| is(w, all)));
    let reads = has(READS) || parts.iter().any(|p| p.words.iter().any(|w| reads_by_dotnet(w) || (p.before != Sep::Pipe && is(w, SEARCHES))));
    let reads_named = reads || has(READS_NAMED);
    let looped = looped(parts);
    let is_loop = parts.iter().any(|p| command(p) == "read");
    let first = parts.iter().position(|p| !p.words.is_empty()).unwrap_or(0);
    // What only the shell knows can be any folder.
    let begins_there = parts.get(first).is_some_and(|p| !p.is_inner() && is(&p.words.first().cloned().unwrap_or_default(), GO) && !p.words.iter().any(|w| w.contains('$')));
    let once = goes_once(whole);
    let goes = once && begins_there && !whole.trim_start().starts_with('{') && parts[first + 1..].iter().find(|p| !p.is_inner()).is_some_and(|p| matches!(p.before, Sep::And | Sep::Then));
    let mut all = vec![];
    for (i, part) in parts.iter().enumerate() {
        let Some(at) = command_at(&part.words) else { continue };
        let words = &part.words[at..];
        let is_sure = i > first && parts[first + 1..=i].iter().all(|p| matches!(p.before, Sep::And | Sep::Pipe));
        // What stands before a `&` runs beside the rest, and goes to its folder alone.
        let goes = goes && i > first && parts[first + 1..=i].iter().all(|p| p.before != Sep::Beside);
        let is_cmdlet = is(&words[0], CMDLETS) || parts.get(i + 1).is_some_and(|p| p.before == Sep::Pipe && is(&command(p), PIPES));
        let runs = match goes {
            false => Runs::Anywhere,
            // Bash does not know those, so it is PowerShell, and only its reading of the folder counts.
            true if is_sure || is_cmdlet => Runs::There,
            true => Runs::ThereOrHere,
        };
        // What stands in a `$(` of the next command comes before it.
        let next = parts[i + 1..].iter().find(|p| p.depth <= part.depth).filter(|p| p.before == Sep::Pipe && p.depth == part.depth);
        let is_piped = next.is_some();
        let around = Around {
            is_fed: part.before == Sep::Pipe,
            is_used: !next.is_some_and(|p| is(&command(p), COUNTS))
                && ((reads_named && (part.is_inner() || words[0].starts_with(['$', '['])))
                    || (reads && is_piped && (is(&words[0], LISTS) || words.iter().any(|w| w == "--files")))
                    || (is_loop && (is_piped || part.is_inner()))),
            start: (0..=i).rev().find(|j| parts[*j].before != Sep::Pipe && parts[*j].depth <= part.depth).map_or(&[][..], |i| &parts[i].words[..]),
        };
        // No usual command names so many others, and it would take long.
        if words.iter().filter(|w| is_known(w) || is(w, &["git", "xargs", "find"])).count() > 30 {
            all.push(Reads { places: words.iter().cloned().chain(["$".into()]).collect(), only: vec![], runs: Runs::Anywhere });
            continue;
        }
        // One command within another, such as for bash -c.
        if !is(&words[0], HARMLESS) && !is(&words[0], SEARCHES) && !is(&words[0], DEEP_SEARCHES) && name(&words[0]) != "git" {
            let scripts = words.iter().filter(|w| w.contains(char::is_whitespace) && w.len() < whole.len());
            for r in scripts.flat_map(|w| whole_folders(w)) {
                // It may go somewhere itself.
                let runs = if goes { runs } else if once { r.runs } else { Runs::Anywhere };
                all.push(Reads { runs, ..r });
            }
        }
        all.extend(of_command(words, around).into_iter().map(|(places, only)| {
            let mut places: Vec<_> = places.iter().flat_map(|w| said_by_loop(w, &looped)).collect();
            if places.is_empty() {
                places.push(".".into());
            }
            Reads { places, only, runs }
        }));
    }
    // What is in a variable can be any word of the line, and one of them may be where the line goes.
    let is_open = |w: &String| w.contains(['$', '`']);
    let goes_open = parts.iter().any(|p| !command(p).is_empty() && p.words.iter().any(|w| is(w, GO)) && p.words.iter().any(is_open));
    if all.iter().any(|r: &Reads| r.places.iter().any(is_open)) || (goes_open && !all.is_empty()) {
        let words = parts.iter().flat_map(|p| &p.words).map(|w| w.split_once('=').map_or(w.as_str(), |(_, v)| v));
        let places = words.filter(|w| !w.is_empty() && !w.starts_with('-')).map(String::from).chain(["$".into()]).collect();
        all.push(Reads { places, only: vec![], runs: Runs::Anywhere });
    }
    all
}

/// The names of `for x in a b` and `foreach ($x in 'a', 'b')`, with what they stand for. None that are mentioned in any other way than to
/// be used, since that may set them.
fn looped(parts: &[Part]) -> Vec<(&str, Vec<String>)> {
    let one = |p: &Part| p.words.iter().position(|w| w == "in").filter(|at| *at > 0 && at + 1 < p.words.len());
    let is_set = |name: &str| {
        parts.iter().any(|p| {
            let header = one(p).map(|at| at - 1);
            p.words.iter().enumerate().filter(|(i, _)| Some(*i) != header).any(|(i, w)| {
                let is_part = |c: char| c.is_alphanumeric() || c == '_';
                let next_sets = p.words.get(i + 1).is_some_and(|n| n.contains('='));
                // In lower case, a name can be longer or shorter than it was.
                let (low, name) = (w.to_lowercase(), name.to_lowercase());
                low.match_indices(&name).any(|(at, _)| {
                    let (before, after) = (&low[..at], &low[at + name.len()..]);
                    if before.ends_with(is_part) || after.starts_with(is_part) {
                        return false;
                    }
                    let is_used = before.ends_with('$') || before.ends_with("${") || before == "-";
                    !is_used || before.contains("[ref]") || after.starts_with(['=', '+', '-', ':']) || (after.is_empty() && next_sets)
                })
            })
        })
    };
    // A line with more of them is no usual one, and would take long.
    if parts.iter().filter(|p| one(p).is_some()).count() > 10 || parts.iter().any(|p| one(p).is_some() && p.words.len() > 100) {
        return vec![];
    }
    let all = parts.iter().filter_map(|p| one(p).map(|at| (p.words[at - 1].trim_start_matches('$'), p.words[at + 1..].to_vec())));
    all.filter(|(name, _)| !name.is_empty() && !is_set(name)).collect()
}

/// What a word with the name of a loop stands for.
fn said_by_loop(word: &str, looped: &[(&str, Vec<String>)]) -> Vec<String> {
    let rest = |name: &str| {
        let rest = word.strip_prefix(&format!("${{{name}}}")).or_else(|| word.strip_prefix(&format!("${name}")))?;
        (rest.is_empty() || rest.starts_with(['/', '\\'])).then_some(rest)
    };
    let all: Vec<_> = looped.iter().filter_map(|(name, items)| Some((rest(name)?, items))).flat_map(|(rest, items)| items.iter().map(move |i| format!("{i}{rest}"))).collect();
    if all.is_empty() { vec![word.into()] } else { all }
}

/// What one command reads. No place means the folder that it runs in.
fn of_command(words: &[String], around: Around) -> Vec<Found> {
    let Some(at) = command_at(words) else { return vec![] };
    let after = &words[at + 1..];
    match name(&words[at]).as_str() {
        n if HARMLESS.contains(&n) => vec![],
        "git" if after.first().is_some_and(|w| w == "ls-files") => around.is_used.then(|| listed(&after[1..])).into_iter().collect(),
        "git" => git(after).into_iter().collect(),
        "xargs" => {
            let inner = behind_xargs(after);
            let mut all = named(inner, around);
            if !command_at(inner).is_some_and(|at| is(&inner[at], HARMLESS) || is(&inner[at], QUIET)) {
                // Only of some is it known where the names come from.
                all.push(match command_at(around.start) {
                    // Then the command does what it would do without them.
                    Some(at) if is(&around.start[at], NO_NAMES) => return of_command(inner, around),
                    Some(at) if is(&around.start[at], &["git"]) && around.start.get(at + 1).is_some_and(|w| w == "ls-files") => listed(&around.start[at + 2..]),
                    Some(at) if is(&around.start[at], DEEP_SEARCHES) => (search(&around.start[at + 1..], true).1, vec![]),
                    Some(at) if is(&around.start[at], &["find"]) => begins(&around.start[at + 1..], inner),
                    Some(at) if is(&around.start[at], LISTS) => (places(&around.start[at + 1..]), vec![]),
                    _ => (vec![], vec![]),
                });
            }
            all
        }
        "find" => {
            let Some(at) = after.iter().position(|w| ["-exec", "-execdir", "-ok", "-okdir"].contains(&w.as_str())) else {
                return around.is_used.then(|| begins(after, &[])).into_iter().collect();
            };
            let mut all = vec![];
            let mut opens = false;
            for inner in after[at..].split(|w| ["-exec", "-execdir", "-ok", "-okdir"].contains(&w.as_str())).filter(|i| !i.is_empty()) {
                let end = inner.iter().position(|w| w == ";" || w == "+").unwrap_or(inner.len());
                all.extend(named(&inner[..end], around));
                opens |= !command_at(inner).is_some_and(|at| is(&inner[at], HARMLESS) || is(&inner[at], QUIET));
            }
            if opens {
                all.push(begins(&after[..at], &after[at..]));
            }
            all
        }
        n if is_known(n) => known(n, after, around).into_iter().collect(),
        // This only names programs.
        "cargo" | "pip" | "pip3" | "npm" | "apt" | "apt-get" | "brew" | "winget" | "choco" | "scoop" if after.iter().take(2).any(|w| ["install", "add", "uninstall", "remove", "search"].contains(&w.as_str())) => vec![],
        // Perhaps it starts another one.
        _ => {
            let starts = after.iter().enumerate().filter(|(_, w)| is_known(w) || is(w, &["git", "xargs", "find"]));
            starts.flat_map(|(i, _)| of_command(&after[i..], around)).collect()
        }
    }
}

/// The same for a command that is given names by another one. Only what it names itself counts.
fn named(words: &[String], around: Around) -> Vec<Found> {
    let mut all = of_command(words, around);
    for (places, _) in &mut all {
        places.retain(|p| !p.starts_with("{}"));
    }
    all.retain(|(places, _)| !places.is_empty());
    all
}

/// The command that `xargs` starts.
fn behind_xargs(words: &[String]) -> &[String] {
    let mut at = 0;
    while let Some(w) = words.get(at).filter(|w| w.starts_with('-')) {
        let with_value = ["-I", "-n", "-P", "-L", "-d", "-s", "-a", "-E", "--max-args", "--max-procs", "--delimiter", "--arg-file", "--max-lines"];
        at += 1 + usize::from(with_value.contains(&w.as_str()));
    }
    &words[at.min(words.len())..]
}

/// `git grep`, wherever it is told to look.
fn git(words: &[String]) -> Option<Found> {
    let (mut at, mut there) = (0, None);
    while let Some(w) = words.get(at).filter(|w| w.starts_with('-')) {
        let has_value = ["-C", "-c", "--git-dir", "--work-tree"].contains(&w.as_str());
        if w == "-C" {
            there = words.get(at + 1);
        }
        at += 1 + usize::from(has_value);
    }
    if words.get(at)? == "diff" && words.iter().any(|w| w == "--no-index") {
        let given = places(&words[at + 1..]);
        return Some((given.iter().map(|w| there.map_or(w.clone(), |t| below(t, w))).collect(), vec![]));
    }
    if words.get(at)? != "grep" {
        return None;
    }
    let (_, given, _) = search(&words[at + 1..], false);
    Some(match there {
        Some(there) if given.is_empty() => (vec![there.clone()], vec![]),
        Some(there) => (given.iter().map(|w| below(there, w)).collect(), vec![]),
        None => by_ending(given),
    })
}

/// What `git ls-files` lists.
fn listed(words: &[String]) -> Found {
    // What these leave out is no place.
    let leaves_out = |w: &String| w.starts_with("--ex") || (w.starts_with('-') && !w.starts_with("--") && w.contains(['x', 'X']));
    if words.iter().any(leaves_out) { (vec![], vec![]) } else { by_ending(places(words)) }
}

/// For Git, `*.rs` stands for all such files in whatever folder.
fn by_ending(given: Vec<String>) -> Found {
    let is_ending = |w: &String| w.strip_prefix("*.").is_some_and(|e| !e.is_empty() && e.chars().all(char::is_alphanumeric));
    if !given.is_empty() && given.iter().all(is_ending) { (vec![], given) } else { (given, vec![]) }
}

fn below(folder: &str, word: &str) -> String {
    let is_whole = word.starts_with(['/', '\\', '~', '$']) || word.as_bytes().get(1) == Some(&b':');
    if is_whole { word.into() } else { format!("{folder}/{word}") }
}

/// What `tar` puts into an archive. Nothing if it only opens one.
fn tar(words: &[String]) -> Option<Vec<String>> {
    const LONG: &[&str] = &["file", "exclude", "exclude-from", "format", "owner", "group", "mode", "mtime", "transform", "use-compress-program"];
    let (mut makes, mut there, mut given) = (false, None::<String>, vec![]);
    let mut left = words.iter();
    let mut is_first = true;
    while let Some(w) = left.next() {
        let is_old = std::mem::take(&mut is_first) && !w.starts_with('-');
        if let Some(long) = w.strip_prefix("--") {
            let (option, value) = long.split_once('=').map_or((long, None), |(o, v)| (o, Some(v.to_string())));
            makes |= ["create", "append", "update"].contains(&option);
            match option {
                "directory" => there = value.or_else(|| left.next().cloned()),
                "files-from" => {
                    given.push(there.clone().unwrap_or(".".into()));
                    if value.is_none() {
                        left.next();
                    }
                }
                _ if value.is_none() && LONG.contains(&option) => _ = left.next(),
                _ => {}
            }
        } else if is_old || (w.len() > 1 && w.starts_with('-')) {
            let short = w.trim_start_matches('-');
            for (i, c) in short.char_indices() {
                makes |= "cru".contains(c);
                if "fCTXbHgKNVI".contains(c) {
                    let rest = &short[i + c.len_utf8()..];
                    let value = if is_old || rest.is_empty() { left.next().cloned() } else { Some(rest.into()) };
                    match c {
                        'C' => there = value,
                        'T' => given.push(there.clone().unwrap_or(".".into())),
                        _ => {}
                    }
                    if !is_old {
                        break;
                    }
                }
            }
        } else {
            given.push(there.as_ref().map_or(w.clone(), |t| below(t, w)));
        }
    }
    makes.then_some(given)
}

/// Takes the options of a cmdlet out that have a value which is no place. Gives the rest, the names that it is limited to, and whether
/// it is told where to put things.
fn cmdlet(words: &[String]) -> (Vec<String>, Vec<String>, bool) {
    let (mut rest, mut only, mut has_goal) = (vec![], vec![], false);
    // `-Path:src` is the same as `-Path src`.
    let apart = |w: &String| match w.split_once(':').filter(|(o, v)| !v.is_empty() && o.strip_prefix('-').is_some_and(|o| !o.is_empty() && o.chars().all(char::is_alphabetic))) {
        Some((option, value)) => vec![option.to_string(), value.to_string()],
        None => vec![w.clone()],
    };
    let words: Vec<_> = words.iter().flat_map(apart).collect();
    let mut left = words.iter();
    while let Some(w) = left.next() {
        let low = w.to_lowercase();
        if low.starts_with("-filt") || low.starts_with("-inc") {
            only.extend(left.next().into_iter().flat_map(|v| v.split(',')).map(|v| v.trim().to_string()));
        } else if low.starts_with("-dest") {
            has_goal = true;
            left.next();
        } else if ["-ex", "-erroraction", "-ea"].iter().any(|o| low.starts_with(o)) {
            left.next();
        } else if low.starts_with("-dep") {
            left.next();
            rest.push("-Recurse".into());
        } else {
            rest.push(w.clone());
        }
    }
    (rest, only, has_goal)
}

/// The short options of `cp`.
const CP: &str = "abdfHilLnpPrRsStTuvxZ";

fn known(n: &str, after: &[String], around: Around) -> Option<Found> {
    let any = |f: &dyn Fn(&str) -> bool| after.iter().any(|w| f(w));
    // PowerShell takes the beginning of -Recurse for it.
    let recurses = |w: &str| w.eq_ignore_ascii_case("-r") || w.to_lowercase().starts_with("-re") || w.starts_with("--rec");
    let slash = |w: &str, letter| w.strip_prefix('/').is_some_and(|w| w.len() < 6 && w.to_lowercase().contains(letter) && !w.contains('/'));
    let first = |n: usize| without_switches(after).into_iter().filter(|w| !w.starts_with('-')).take(n).collect::<Vec<_>>();
    match n {
        n if SEARCHES.contains(&n) => {
            let (deep, given, only) = search(after, false);
            deep.then_some((given, only))
        }
        n if DEEP_SEARCHES.contains(&n) => {
            let (_, given, only) = search(after, true);
            if any(&|w| w == "--files") {
                return around.is_used.then_some((given, only));
            }
            let asks = given.is_empty() && any(&|w| ["--version", "--help", "-V", "--type-list"].contains(&w));
            (!asks && (!given.is_empty() || !around.is_fed)).then_some((given, only))
        }
        n if COPIES.contains(&n) => {
            let (mut rest, only, mut has_goal) = cmdlet(after);
            // As in `-t DIR`, `-rt DIR` and `-rtDIR`.
            let is_goal = |w: &String| (w.starts_with("--t") && !w.contains('=')) || (has(w, CP, "t") && w.ends_with('t'));
            if let Some(at) = rest.iter().position(is_goal).filter(|_| n == "cp") {
                has_goal = true;
                rest.drain(at + 1..(at + 2).min(rest.len()));
            }
            has_goal |= rest.iter().any(|w| w.starts_with("--t") && w.contains('='));
            let deep = n == "rsync" || rest.iter().any(|w| recurses(w) || w == "--archive" || has(w, CP, "rRa"));
            let mut given = places(&rest);
            // The last one is where it goes.
            if !has_goal && given.len() > 1 {
                given.pop();
            }
            deep.then_some((given, only))
        }
        n if LISTS.contains(&n) => {
            let (rest, only, _) = cmdlet(after);
            let deep = rest.iter().any(|w| recurses(w) || has(w, "aAbcCdfFgGhHiIklLmnNopqQrRsStuUvwxXZ1", "R") || slash(w, 's') || w.eq_ignore_ascii_case("-s"));
            let rest = if any(&|w| w.eq_ignore_ascii_case("/s")) { without_switches(&rest) } else { rest };
            (around.is_used && deep).then(|| (places(&rest), only))
        }
        "tar" => Some((tar(after)?, vec![])),
        "zip" => any(&|w| w == "--recurse-paths" || (w.starts_with('-') && !w.starts_with("--") && w.contains(['r', 'R']))).then(|| {
            // What follows on -x is left out, up to the next option.
            let mut leaves = false;
            let left = after.iter().filter(|w| {
                leaves = if *w == "-x" || *w == "--exclude" { true } else { leaves && !w.starts_with('-') && *w != "@" };
                !leaves
            });
            (places(&left.cloned().collect::<Vec<_>>()).into_iter().skip(1).collect(), vec![])
        }),
        "7z" | "7za" | "7zr" => {
            let given = places(after);
            given.first().is_some_and(|f| f == "a" || f == "u").then(|| (given.into_iter().skip(2).collect(), vec![]))
        }
        "compress-archive" => Some((places(&cmdlet(after).0), vec![])),
        "robocopy" => Some((first(1), vec![])),
        "xcopy" => any(&|w| slash(w, 's') || slash(w, 'e')).then(|| (first(1), vec![])),
        "diff" => any(&|w| recurses(w) || has(w, "abBdeEiNpqrstTuwy", "r")).then(|| (places(after), vec![])),
        // The first is what it looks for.
        "findstr" => any(&|w| slash(w, 's')).then(|| (without_switches(after).into_iter().skip(1).collect(), vec![])),
        _ => None,
    }
}

/// Whether `grep` or the like is told to go through folders, what it is told to look through, and in files of which names. What it looks
/// for is none of that.
fn search(words: &[String], other: bool) -> (bool, Vec<String>, Vec<String>) {
    const LONG: &[&str] = &[
        "regexp", "file", "include", "exclude", "exclude-dir", "exclude-from", "max-count", "context", "after-context", "before-context", "label",
        "directories", "devices", "binary-files",
    ];
    const LONG_OF_OTHERS: &[&str] = &["glob", "iglob", "type", "type-not", "type-add", "type-clear", "max-columns", "context-separator", "field-match-separator", "field-context-separator", "hyperlink-format", "path-separator", "pre-glob", "regex-size-limit", "dfa-size-limit", "hostname-bin", "sort", "sortr", "max-depth", "max-filesize", "replace", "threads", "color", "colors", "pre", "encoding", "engine", "ignore-file"];
    // Those with a value.
    let with_value = if other { "efABCmgtTjMdrE" } else { "efABCmdD" };
    let (mut deep, mut has_pattern, mut only_places) = (false, false, false);
    let (mut given, mut only) = (vec![], vec![]);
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
            if option == "include" || (other && (option == "glob" || option == "iglob")) {
                only.extend(value.clone().filter(|v| !v.starts_with('!')));
            }
            if other && option == "type" {
                only.extend(of_type(value.as_deref().unwrap_or_default()));
            }
            deep |= option.starts_with("dir") && value.is_some_and(|v| v == "recurse");
            has_pattern |= option == "regexp" || option == "file" || (other && option == "files");
        } else {
            for (i, c) in word.char_indices().skip(1) {
                if with_value.contains(c) {
                    let rest = &word[i + c.len_utf8()..];
                    let value = if rest.is_empty() { all.next().cloned().unwrap_or_default() } else { rest.into() };
                    deep |= c == 'd' && value == "recurse";
                    has_pattern |= c == 'e' || c == 'f';
                    if other && c == 't' {
                        only.extend(of_type(&value));
                    }
                    if other && c == 'g' && !value.starts_with('!') {
                        only.push(value);
                    }
                    break;
                }
                deep |= c == 'r' || c == 'R';
            }
        }
    }
    // Then a type can be anything.
    if other && words.iter().any(|w| w.starts_with("--type-")) {
        only.clear();
    }
    if !has_pattern && !given.is_empty() {
        given.remove(0);
    }
    (deep, given, only)
}

/// The names of a file type of `rg`. For one that is not known here, all.
fn of_type(name: &str) -> Vec<String> {
    let endings: &[&str] = match name {
        "rust" => &["*.rs"],
        "py" | "python" => &["*.py", "*.pyi"],
        "js" => &["*.js", "*.jsx", "*.mjs", "*.cjs", "*.vue"],
        "ts" | "typescript" => &["*.ts", "*.tsx", "*.mts", "*.cts"],
        "go" => &["*.go"],
        "java" => &["*.java", "*.jsp", "*.jspx", "*.properties"],
        "css" => &["*.css", "*.scss"],
        "html" => &["*.html", "*.htm", "*.ejs"],
        "toml" => &["*.toml", "*.lock"],
        "json" => &["*.json", "*.lock", "*.sarif"],
        "yaml" => &["*.yaml", "*.yml"],
        "c" => &["*.c", "*.h", "*.cats", "*.in"],
        "cpp" => &["*.c*", "*.h*", "*.in*"],
        "md" | "markdown" => &["*.md", "*.mdx", "*.markdown", "*.mdown", "*.mdwn", "*.mkd", "*.mkdn"],
        _ => &["*"],
    };
    endings.iter().map(|e| e.to_string()).collect()
}

/// For a command that can't be taken apart: any sign of it counts, and each word can be a folder.
fn roughly(command: &str) -> Option<Reads> {
    let words: BTreeSet<_> = command.split(|c: char| c.is_whitespace() || "\"'`;|&(){}<>".contains(c)).filter(|w| !w.is_empty()).map(String::from).collect();
    let is = |all: &[&str]| words.iter().any(|w| is(w, all));
    let deep = words.iter().any(|w| (w.starts_with('-') && w.contains(['r', 'R', 'a'])) || ["/s", "/e", "/S", "/E"].contains(&w.as_str()));
    let always = is(&["tar", "zip", "7z", "compress-archive", "robocopy", "rsync", "xargs", "-exec", "-execdir"]) || is(DEEP_SEARCHES);
    let sometimes = is(COPIES) || is(SEARCHES) || is(&["diff", "xcopy", "findstr"]) || (is(LISTS) && is(READS));
    // What only the shell knows stands for the folder that it runs in.
    let places = || words.iter().cloned().chain(["$".into()]).collect();
    (always || (sometimes && deep)).then(|| Reads { places: places(), only: vec![], runs: Runs::Anywhere })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(command: &str) -> Vec<String> {
        let mut all: Vec<_> = whole_folders(command).into_iter().map(|r| r.places.join(" ") + &r.only.iter().map(|o| format!(" [{o}]")).collect::<String>()).collect();
        all.sort();
        all.dedup();
        all
    }

    #[test]
    fn what_is_looked_for_and_where_the_answer_goes_are_no_folders() {
        for (command, folders) in [
            ("grep -r key", "."),
            ("grep -r key 2>out.txt", "."),
            ("grep -r key > out.txt 2>&1", "."),
            ("grep -r -e key -e test", "."),
            ("grep -rniIw KEY", "."),
            ("grep -rn -A 3 --include '*.rs' 'two words' src docs", "src docs [*.rs]"),
            ("grep -rnA3 key src", "src"),
            ("grep --directories=recurse key", "."),
            ("grep -d recurse key", "."),
            ("grep -rE \"a|b\" src", "src"),
            ("grep -r \"it's\" src # don't", "src"),
            ("rg key", "."),
            ("rg -g '*.rs' key src", "src [*.rs]"),
            ("cat x | grep -r key", "."),
            ("git -C . grep key", "."),
            ("bash -c 'cd x; grep -r key src'", "src"),
            ("echo \"$(grep -r key src)\"", "src"),
            ("grep -r key $(pwd)", "$"),
            ("cp -a src ../x", "src"),
            ("Copy-Item -Recurse \"src\\\" x", "src\\"),
            ("find src -name x -exec cat {} \\;", "src [x]"),
            ("find src -type f | xargs cat", "src"),
            ("Get-ChildItem -Recurse | Get-Content", "."),
            ("Get-ChildItem src -Recurse | % { cat $_ }", "src"),
            ("findstr /si key *.txt", "*.txt"),
            ("diff -ru a b", "a b"),
            ("grep --color -rn key .", "."),
            ("grep -r --color key ../other", "../other"),
            ("grep -rn --include=*.{ts,tsx} useState ../web", "../web"),
            ("cp -r src/{a,b} x", "src/b src/a"),
            ("ForEach-Object { grep -r key src }", "src"),
            ("rg -i git src", "src"),
            ("tar czf x.tgz git", "git"),
            ("sudo git grep key", "."),
            ("robocopy src dst /E /R:1", "src"),
            ("xcopy src dst /s /e /i", "src"),
            ("find -L ../other -exec cat {} +", "../other"),
            ("find ../other -type f | head -20 | xargs cat", "../other"),
            ("find -L ../other -type f | xargs cat", "../other"),
            ("cat list.txt | xargs cat", "."),
            ("nice -n 10 git grep key", "."),
            ("sudo -u bob git -C ../other grep key src", "../other/src"),
            ("copy -Recurse . ..\\bk", "."),
            ("gci -s -File | gc", "."),
            ("Get-ChildItem -Depth 3 -File | Get-Content", "."),
            ("Get-ChildItem -File `\n  -Recurse `\n  | Get-Content", "."),
            ("Get-ChildItem src -Recurse -Filter *.rs | sls key", "src [*.rs]"),
            ("Get-ChildItem \"src\\\" -Recurse -File | Get-Content", "src\\"),
            ("echo key | xargs -I{} grep -r {} ../other", "../other"),
            ("find docs -name x.md -exec grep -r key ../other ';'", "../other"),
            ("grep -r key {src,../other}", "../other src"),
            ("grep -r key src/{a,../config}", "src/../config src/a"),
            ("git ls-files -co | tar czf old.tgz -T -", "."),
            ("tar -C src -czf ../x.tgz a", "src/a"),
            ("tar czf ../x.tgz -C src .", "src/."),
            ("find . -name '*.rs' -o -name '*.md' | xargs cat", ". [*.rs] [*.md]"),
            ("find . -name '*.rs' -o -type f | xargs cat", "."),
            ("find . -not \\( -name a -o -name b \\) -exec cat {} +", "."),
            ("cat $(find src -type f)", "src"),
            ("grep -r key \"../other/$SUB\"", "../other ../other/$SUB"),
            ("find . -type d -name config -exec grep -r key {} +", "."),
            ("find . -type d -name config | xargs grep -r key", "."),
            ("find . -name '*.rs' | xargs grep key", ". [*.rs]"),
            ("cp -r -T . ../bk", "."),
            ("cp -r -t ../bk src", "src"),
            ("rsync -r -t src ../bk", "src"),
            ("Get-ChildItem -Recurse -File -Exclude *.lock, docs | Get-Content", "."),
            ("Get-ChildItem -Recurse -File -Include *.toml, *env | Get-Content", ". [*.toml] [*env]"),
            ("$all=Get-ChildItem -Recurse -File; $all | Get-Content", "."),
            ("gci -r -File | % FullName | % { [IO.File]::ReadAllText($_) }", "."),
            ("gci -r -File | Format-Hex", "."),
            ("git grep -n key -- '*.rs'", ". [*.rs]"),
            ("git ls-files '*.md' | xargs cat", ". [*.md]"),
            ("zip -r dist.zip dist -x '*.map'", "dist"),
            ("tar czf backup-$(date +%F).tgz src", "src"),
            ("for d in src docs; do grep -rn key \"$d\"; done", "src docs"),
            ("foreach ($d in 'src', 'docs') { Get-ChildItem $d -Recurse | sls key }", "src docs src,docs"),
            ("rg -n TODO --type rust", ". [*.rs]"),
            ("bash <<'EOF'\ngrep -r key src\nEOF", "src"),
            ("cat <<EOF\n$(grep -r key src)\nEOF", "src"),
            ("rg --files | while read f; do cat $f; done", "."),
            ("cat $(rg --files --hidden)", "."),
            ("rg --files src | xargs grep key", "src"),
            ("git ls-files -o -x '*.md' | xargs cat", "."),
            ("cp -rt ../bk .", "."),
            ("cp -at ../bk src", "src"),
            ("find . -name config ! -type f | xargs grep key", "."),
            ("find . -name config -exec grep -d recurse key {} +", "."),
            ("find . -name config | xargs -I@ find @ -type f -exec cat {} +", "."),
            ("find . -type f -name '*.rs' -o -name config | xargs grep -r key", "."),
            ("find . -type f \\( -name '*.rs' -o -name '*.md' \\) | xargs grep -rn key", ". [*.rs] [*.md]"),
            ("for d in src; do echo $d; done; printf -v d .; grep -r key $d", "$d"),
            ("foreach ($d in 'src') { $d = '.'; gci $d -Recurse | gc }", "$d"),
            ("[object[]]$all=gci -Recurse; $all | gc", "."),
            ("$all =gci -Recurse; $all | gc", "."),
            ("seq 1 | xargs -I{} grep -r key", "."),
            ("zip -x '*.o' -r ../n.zip ../other", "../other"),
            ("rg --type-add 'rust:.env' -t rust key", "."),
            ("cat > run.sh <<'EOF'\ngrep -r key .\nEOF\nbash run.sh", "."),
            ("cat > go.sh <<'EOF' && ./go.sh\ngrep -r key .\nEOF", "."),
            ("(cat <<'EOF'\ngrep -r key .\nEOF\n) | bash", "."),
            ("cat <<'EOF' | powershell -Command -\ngrep -r key .\nEOF", "."),
            ("grep -c \"<<EOF\" a; true\ngrep -r key .\ncat <<EOF\nx\nEOF", "."),
            ("cat <<EOF-1\nx\nEOF-1\ngrep -r key .\ncat <<EOF\ny\nEOF", "."),
            ("find . -type f | xargs cp --parents \"../bk-$(date +%F)\"", "."),
            ("rg --files | xargs grep -h \"$(date +%Y)\"", "."),
            ("git diff --no-index src ../other", "src ../other"),
            ("rg --max-columns 200 web", "."),
            ("d=../other; cd \"$d\" && grep -r key .", "../other cd $d grep key . $"),
            ("git ls-files -o | while read -r f; do cat $f; done", "."),
            ("echo . | xargs -I{} grep -r key ../other/{}", "../other/{}"),
            ("gci -Path:../other -r -File | gc", "../other"),
            ("cp -r --target=../bk src .", "src ."),
            ("find src -type f | while read f; do cat $f; done", "src"),
        ] {
            assert!(of(command).contains(&folders.to_string()), "{command}: {:?}", of(command));
        }
    }

    #[test]
    fn a_long_line_takes_no_time() {
        let start = std::time::Instant::now();
        for one in ["for d in a; do grep -r key $d; done; ", "cd a && ", "ls | ", "cat <<EOF\nx\nEOF\n", "x=$(", "{a,b}", "find . -name a -o ", "[string]$x =a; ", "bash -c 'grep -r a b' ", "xargs ", "grep ", "a $(b) | "] {
            let line = one.repeat(20_000 / one.len());
            whole_folders(&line);
            whole_folders(&format!("grep -r key {line}"));
            assert!(start.elapsed().as_secs() < 20, "{one}: {:?}", start.elapsed());
        }
    }

    #[test]
    fn what_reads_no_folder_is_left_alone() {
        for command in [
            "echo hello | grep -A3 hello", "cargo test 2>&1 | grep -A3 error", "ls -a | grep main", "ls -ltra | grep main", "echo x | xargs echo",
            "echo hi | rg hi", "echo hi | rg -A 3 hi", "ls -la", "grep key notes.txt", "git commit -m 'use grep -r'", "echo 'grep -r x'", "cp -f a b",
            "Copy-Item -Force a b", "find . -name x -prune", "cat a.txt | sort -r", "diff a b", "grep -n xargs build.sh", "grep -n -- -exec build.sh", "which tar", "command -v rg", "tar --version", "rg --version", "tar xzf a.tgz",
            "find . -name '*.tmp' -exec rm {} +", "find . -type f | xargs wc -l", "ls -R; cat notes.txt", "git commit -m tar",
            "ls -R | head -50", "rg --files | grep -i readme", "cargo install rg", "type rg", "seq 3 | xargs -I{} date", "cat > notes.md <<'EOF'\ntar czf a.tgz .\nEOF",
            "git commit -m \"$(cat <<'EOF'\nrg is used, it's better than grep -r\nEOF\n)\"",
        ] {
            assert!(of(command).is_empty(), "{command}: {:?}", of(command));
        }
    }

    #[test]
    fn it_only_counts_as_elsewhere_after_going_there_first() {
        let runs = |c: &str| whole_folders(c).first().map(|r| r.runs);
        for c in ["cd src && grep -r key", "cd src && grep -r key | head", "bash -c 'cd src && grep -r key'", "cd src; gci -r | gc"] {
            assert_eq!(runs(c), Some(Runs::There), "{c}");
        }
        for c in ["cd src; grep -r key", "bash -c 'cd src; grep -r key'"] {
            assert_eq!(runs(c), Some(Runs::ThereOrHere), "{c}");
        }
        for c in [
            "grep -r key && cd src", "(cd docs && make); grep -r key", "make && cd src; grep -r key", "cd src && ls && cd - && grep -r key .",
            "pushd src >/dev/null; popd >/dev/null; grep -r key .", "cd src | grep -r key .", "cd src & grep -r key .", "cd src || grep -r key .",
            "Push-Location src; Pop-Location; gci -Recurse -File | gc", "cd src && sleep 0 & grep -r key .", "cd src | tee $(mktemp); grep -r key .", "{ cd src; ls; } | cat; grep -r key .", "cd src && bash -c 'cd ..; grep -r key'", "cd $X && grep -r key",
        ] {
            assert_eq!(runs(c), Some(Runs::Anywhere), "{c}");
        }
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
