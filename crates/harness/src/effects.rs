//! What a shell command does, as far as its words show.
//!
//! This is a guess from the text and cannot be complete: a script or an unusual spelling hides its effects (A1 in
//! spec/COVERAGE.md). It leans towards reporting too much, which only leads to a question that shows the exact command.
//! `GitCommit` is different: without git-ai it is a refusal, so it is only reported where git would really commit.

use crate::guard::{authority, is_here};
use misan_gate::XEffect;
use std::collections::HashSet;

/// Everything in a command that may be a file on this computer, such as `.env` in `curl -F file=@.env`. Not the key that a
/// program only uses to get in, and not places on another computer, such as `host:.env`. The home folder is written `~`,
/// however the command names it.
pub fn files(text: &str) -> Vec<String> {
    let text = homes(text);
    let mut found = Vec::new();
    // `simple` cuts words at brackets, also in quotes, so each word that looks like a path is looked at whole too.
    let quoted = ['\\', '`'].into_iter().flat_map(|escape| tokens(&text, escape));
    let quoted = quoted.map(|words| words.into_iter().map(|t| t.text).collect::<Vec<_>>());
    let whole = |w: &String| is_path(w) && !w.contains(char::is_whitespace);
    for (words, cut) in simple(&text).into_iter().map(|w| (w, true)).chain(quoted.map(|w| (w, false))) {
        let any = |names: &[&str]| words.iter().any(|w| names.contains(&program(w).to_lowercase().as_str()));
        let (enters, remote, curl) = (any(&["ssh", "scp", "sftp"]), any(REMOTE), any(&["curl"]));
        let uses = |w: &String| (enters && w == "-i") || matches!(w.as_str(), "--key" | "--cert" | "--netrc-file");
        for (i, word) in words.iter().enumerate() {
            // `$env:TEMP/a` in PowerShell is a place here. Its `$` is gone by now.
            let away = remote && word.find(':').is_some_and(|at| {
                at > 1 && !word[..at].contains(['=', '/', '\\']) && !word[..at].eq_ignore_ascii_case("env")
            });
            if (cut || whole(word)) && !away && !(i > 0 && uses(&words[i - 1])) {
                found.extend(names(word, remote));
                found.extend(uploaded(word).filter(|_| curl).into_iter().flat_map(|f| names(f, remote)));
            }
        }
    }
    found.extend(spaced(&text));
    if cfg!(windows) {
        let also: Vec<_> = found.iter().filter_map(|f| without_dots(f)).collect();
        found.extend(also);
    }
    unique(found)
}

/// Programs that read `host:path` as a place on another computer.
const REMOTE: &[&str] = &["ssh", "scp", "sftp", "rsync"];

/// The names in a word, also those around a `:`, as in `-Path:a` or `a:/b`, unless it could be a place on another
/// computer. An address is no file, except one of `file://`.
fn names(word: &str, remote: bool) -> Vec<String> {
    let mut all = Vec::new();
    for part in parts(word) {
        if part.contains("://") {
            let is_file = part.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("file://"));
            all.extend(is_file.then(|| part[7..].to_string()));
            continue;
        }
        if !remote {
            let mut from = 0;
            for (at, _) in part.match_indices(':') {
                let before = &part[from..at];
                // The colon of a drive, and of `$env:TEMP`.
                let drive = before.len() == 1 && before.as_bytes()[0].is_ascii_alphabetic();
                if !drive && !before.eq_ignore_ascii_case("env") {
                    all.push(before.to_string());
                    from = at + 1;
                }
            }
            if from > 0 {
                all.push(part[from..].to_string());
            }
        }
        all.push(part);
    }
    all.retain(|n| !n.is_empty());
    all
}

/// The file in curl's `-T<file>`, also behind other short options.
fn uploaded(word: &str) -> Option<&str> {
    // All that take no value.
    let letters = word.strip_prefix('-')?.trim_start_matches(|c| "012346aBfgGiIjJklLMnNOpqRsSvVZ#:".contains(c));
    letters.strip_prefix('T').filter(|f| !f.is_empty())
}

/// The path as Windows opens it, which drops dots and spaces at the end of each name. `None` if nothing changes.
fn without_dots(path: &str) -> Option<String> {
    let trim = |name: &'_ str| -> String {
        let short = name.trim_end_matches(['.', ' ']);
        // `.` and `..` are folders of their own.
        if name.chars().all(|c| c == '.') { name.into() } else { short.into() }
    };
    let all: String = path.split_inclusive(['/', '\\']).map(|p| {
        let name = p.trim_end_matches(['/', '\\']);
        trim(name) + &p[name.len()..]
    }).collect();
    (all != path).then_some(all)
}

#[cfg(test)]
mod tests {
    #[test]
    fn windows_drops_dots_and_spaces_at_the_end_of_names() {
        let same = |p: &str, q: Option<&str>| assert_eq!(super::without_dots(p).as_deref(), q, "{p}");
        same("secret.txt.", Some("secret.txt"));
        same(r"a. \id_rsa .", Some(r"a\id_rsa"));
        same("../a/./.env", None);
    }
}

/// Those that a rule for reading should hold for. A word that could be anything, such as `build`, only counts where the
/// program takes files: `ls build` looks into the folder, `cargo build` does not.
pub fn read_files(text: &str) -> Vec<String> {
    let mut found = files(text);
    found.retain(|f| is_path(f));
    plain_files(&homes(text), 0, &mut found);
    unique(found)
}

/// The files that a command may change: those it names, unless its program only reads, and those it writes to with `>`.
/// The second part holds those that a program moves, deletes or replaces, for which a folder also stands for what is in it.
/// The third holds those in which some shell or program may take `*`, `?` and `[` for wildcards.
pub fn changed_files(text: &str) -> (Vec<String>, HashSet<String>, HashSet<String>) {
    const READ: &[&str] = &[
        "cat", "less", "more", "head", "tail", "grep", "egrep", "fgrep", "rg", "ag", "diff", "cmp", "wc", "ls", "dir", "stat",
        "file", "test", "[", "echo", "printf", "type", "bat", "sort", "uniq", "nl", "cd", "find", "tree", "realpath", "gc",
        "get-content", "select-string", "sls", "get-childitem", "md5sum", "sha256sum",
    ];
    const READ_GIT: &[&str] = &["add", "blame", "commit", "diff", "grep", "log", "show", "status"];
    const MOVE: &[&str] = &[
        "mv", "cp", "rm", "rmdir", "rsync", "ln", "install", "rd", "del", "erase", "ri", "remove-item", "move", "move-item",
        "mi", "copy", "copy-item", "cpi", "xcopy", "robocopy", "ren", "rename", "rename-item", "rni",
    ];
    let moves = |w: &str| MOVE.contains(&program(w));
    // A letter in a group of short options, such as the `i` in `-Ei`.
    let short = |w: &str, c: char| w.starts_with('-') && !w.starts_with("--") && w.contains(c);
    // The braces that find and xargs put a name in don't end the command, and could be any name.
    let text = homes(text).replace("{}", "*");
    let (mut found, mut moved, mut wild) = (Vec::new(), HashSet::new(), HashSet::new());
    for escape in ['\\', '`'] {
        // Names from code count as wildcards after all if what the code prints may get to a command that changes files.
        let outside = outside(&text, escape).filter(|o| is_clear(o));
        let passes_on = outside.as_ref().is_some_and(|o| o.replace("||", "").contains(['|', '(', '`', '$']));
        let (mut from_code, mut codes, mut others_read) = (Vec::new(), 0, true);
        for words in tokens(&text, escape) {
            let plain: Vec<_> = words.iter().filter(|t| !t.file).map(|t| t.text.to_lowercase()).collect();
            let at = starts(&plain).max(1) - 1;
            let name = plain.get(at).map_or("", |w| program(w));
            let next = plain.get(at + 1).map_or("", String::as_str);
            let any = |f: &dyn Fn(&str) -> bool| plain.iter().any(|w| f(w));
            // Options and arguments with which a program that otherwise only reads writes a file.
            let writes = match name {
                "sort" | "tree" => any(&|w| short(w, 'o') || w.starts_with("--o")),
                // The second name is where it writes to.
                "uniq" => plain.iter().skip(at + 1).filter(|w| !w.starts_with('-') && w.parse::<u64>().is_err()).count() > 1,
                "find" => any(&|w| matches!(w, "-execdir" | "-ok" | "-okdir" | "-fprint" | "-fprint0" | "-fprintf" | "-fls")),
                "git" => any(&|w| w.starts_with("--output")),
                "sed" => any(&|w| short(w, 'i') || w.starts_with("--in-place")),
                _ => false,
            };
            let reads = !writes
                && (READ.contains(&name) && !any(&|w| w == "-delete" || w == "-exec")
                    || name == "sed"
                    || (name == "git" && READ_GIT.contains(&next)));
            let code = if outside.is_some() { code(&words) } else { vec![] };
            codes += usize::from(!code.is_empty());
            // The `e` command of sed runs what it reads.
            others_read &= (reads && name != "sed") || !code.is_empty() || words.iter().all(|t| t.sum);
            // The program may also be in a script in quotes, as in `bash -c "mv a b"`.
            let inner = |w: &String| w.contains(' ') && commands(w).iter().any(|c| moves(&c[starts(c) - 1]));
            let replaces = moves(name)
                || plain.get(at).is_some_and(inner)
                || (name == "git" && matches!(next, "mv" | "rm"))
                || (name == "find" && (any(&|w| w == "-delete")
                    || plain.windows(2).any(|w| (w[0].starts_with("-exec") || w[0].starts_with("-ok")) && moves(&w[1]))));
            // One that copies or moves tells what it replaces by where it puts things.
            let args = words.iter().filter(|t| !t.file).map(|t| t.text.as_str());
            let puts = match name {
                "git" if next == "mv" => Some(replaced("mv", &args.skip(at + 2).collect::<Vec<_>>())),
                "cp" | "mv" | "rsync" | "ln" | "install" | "move" | "move-item" | "mi" | "copy" | "copy-item" | "cpi" | "xcopy"
                | "robocopy" => Some(replaced(name, &args.skip(at + 1).collect::<Vec<_>>())),
                _ => None,
            };
            let replaces = replaces && puts.is_none();
            for file in puts.into_iter().flatten() {
                found.push(file.clone());
                wild.insert(file.clone());
                moved.insert(file);
            }
            for (i, t) in words.iter().enumerate().filter(|(_, t)| t.file || !reads) {
                // A script in quotes holds commands of its own.
                let inner = t.text.split(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '(' | ')')).flat_map(parts);
                let names: Vec<_> = parts(&t.text).chain(inner).collect();
                if replaces && !t.file {
                    moved.extend(names.iter().cloned());
                }
                if code.contains(&i) {
                    from_code.extend(names.iter().cloned());
                } else if !t.sum {
                    wild.extend(names.iter().cloned());
                }
                found.extend(names);
                // As in `sort -oFILE`.
                if matches!(name, "sort" | "tree") && short(&t.text, 'o') {
                    let files: Vec<_> = t.text.split_once('o').into_iter().flat_map(|(_, file)| parts(file)).collect();
                    wild.extend(files.iter().cloned());
                    found.extend(files);
                }
            }
            // The `w FILE` command of sed writes, also where sed otherwise only reads. Whatever follows a `w` counts, up
            // to the end of the line, but not after very many of them.
            if name == "sed" {
                for line in words.iter().flat_map(|t| t.text.lines()) {
                    let after = line.rmatch_indices('w').take(32).map(|(i, _)| line[i + 1..].trim());
                    let files: Vec<_> = after.filter(|f| !f.is_empty()).map(String::from).collect();
                    wild.extend(files.iter().cloned());
                    found.extend(files);
                }
            }
        }
        // With two pieces of code, one may run what the other prints.
        if passes_on && (codes > 1 || !others_read) {
            wild.extend(from_code);
        }
    }
    (unique(found), moved, wild)
}

/// The words of a command, by number, that are code in which `*`, `?` and `[` stand for no files, as in
/// `sqlite3 db 'select * from t'`. Only for programs known not to expand them, and only what they take as code: another
/// argument, as in `awk -v c='rm *' 'BEGIN { system(c) }'`, may be a command by its content.
fn code(words: &[Token]) -> Vec<usize> {
    const BEFORE: &[&str] = &[
        "sudo", "env", "nohup", "time", "command", "exec", "timeout", "then", "do", "else", "if", "while", "until", "elif", "!",
    ];
    let all: Vec<_> = words.iter().enumerate().filter(|(_, t)| !t.file).collect();
    let sets = |w: &str| w.split_once('=').is_some_and(|(n, _)| n.chars().all(|c| c.is_alphanumeric() || c == '_'));
    // No options, since the word after one may be its value and not the program.
    let before = |w: &str| BEFORE.contains(&w) || w.parse::<u64>().is_ok() || sets(w);
    let Some(at) = all.iter().position(|(_, t)| !before(&t.text)) else { return vec![] };
    let (name, rest) = (program(&all[at].1.text).to_lowercase(), &all[at + 1..]);
    let version = name.strip_prefix("python").or(name.strip_prefix("py"));
    let mut found = Vec::new();
    if version.is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.')) {
        // After the name of a file, `-c` is an option of that program.
        let flag = |w: &str| matches!(w, "-B" | "-E" | "-I" | "-O" | "-P" | "-q" | "-s" | "-S" | "-u" | "-v");
        let mut rest = rest.iter().skip_while(|(_, t)| flag(&t.text));
        found.extend(rest.next().filter(|(_, t)| t.text == "-c").and(rest.next()));
    } else if matches!(name.as_str(), "awk" | "gawk" | "mawk" | "nawk") {
        let mut rest = rest.iter();
        while let Some(word) = rest.next() {
            match word.1.text.as_str() {
                "-F" | "-v" => _ = rest.next(),
                w if w.starts_with("-F") || w.starts_with("-v") => {}
                // Others may load or run something.
                w if w.starts_with('-') => break,
                _ => {
                    found.push(word);
                    break;
                }
            }
        }
    } else if name == "jq" {
        found.extend(rest);
    } else if name == "sqlite3" {
        // A line with a dot first is no SQL. `.shell` runs a command, and `.once |sh` one with what the SQL prints.
        let mut dots = rest.iter().flat_map(|(_, t)| t.text.split(['\n', '\r'])).filter(|l| l.trim_start().starts_with('.'));
        if !dots.any(|l| l.contains(['|', '*', '?', '['])) {
            found.extend(rest);
        }
    }
    found.into_iter().filter(|(_, t)| only_operators(t)).map(|(i, _)| *i).collect()
}

/// Whether each `*`, `?` and `[` in this piece of code stands outside the texts in it. One in a text may be for a shell, as
/// in `os.system("rm *")`. Where it is not sure what is a text, the answer is no.
fn only_operators(t: &Token) -> bool {
    // A variable could hold the quotes. A comment is no operator, and `@/rm *.md/` is a text in gawk.
    let unsure = t.bare || t.live.contains(['$', '`']) || ["#", "\\", "/*", "--", "@"].iter().any(|s| t.text.contains(s));
    let quoted = t.text.contains(['\'', '"']);
    // A quote can stand in a pattern of awk, in a name in SQL, and in a longer quote of Python.
    if unsure || (quoted && (t.text.contains(['/', '[']) || t.text.contains("'''") || t.text.contains("\"\"\""))) {
        return false;
    }
    let mut quote = None;
    for c in t.text.chars() {
        match quote {
            Some(q) if q == c => quote = None,
            Some(_) if matches!(c, '*' | '?' | '[') => return false,
            None if matches!(c, '\'' | '"') => quote = Some(c),
            _ => {}
        }
    }
    quote.is_none()
}

/// The text without what is in quotes, but with the `$` of variables there. `None` if it is not sure where quotes end.
fn outside(text: &str, escape: char) -> Option<String> {
    let (mut all, mut quote, mut sum_to) = (String::new(), None, 0);
    let mut chars = text.char_indices();
    while let Some((at, c)) = chars.next() {
        let rest = &text[at..];
        // PowerShell takes these for the plain ones.
        if matches!(c, '\u{2018}'..='\u{201e}') {
            return None;
        } else if c == escape && quote != Some('\'') {
            chars.next();
        } else if let Some(q) = quote {
            if c == q {
                quote = None;
                all.push(c);
            } else if q == '"' && matches!(c, '$' | '`') {
                // Quotes in these begin anew.
                if c == '`' || rest.starts_with("$(") || rest.starts_with("${") {
                    return None;
                }
                all.push(c);
            }
        } else if let Some(len) = sum(rest) {
            sum_to = at + len;
        } else if at >= sum_to {
            quote = matches!(c, '\'' | '"').then_some(c);
            all.push(c);
        }
    }
    quote.is_none().then_some(all)
}

/// Whether the text outside quotes has nothing that lets quotes end elsewhere in one of the shells, such as `$'\''`, a
/// comment or a here-document, that gives a program another meaning, or that writes to a file whose name is worked out.
fn is_clear(outside: &str) -> bool {
    let text: String = outside.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect();
    let short = |w: &str| w.eq_ignore_ascii_case("sal") || w.eq_ignore_ascii_case("nal");
    !["$'", "@'", "@\"", "#", "<<", "--%", "alias", "hash", ">$", ">("].iter().any(|s| text.contains(s))
        && !outside.split(|c: char| !c.is_alphanumeric()).any(short)
}

/// How long the sum is that this text begins with, such as `$((2 * 3))`. It must begin with a number or a variable:
/// PowerShell runs `$((rm * 2))` as a command.
fn sum(text: &str) -> Option<usize> {
    let rest = text.strip_prefix("$((")?;
    let inner = &rest[..rest.find(|c: char| !(c.is_ascii_alphanumeric() || " _$+-*/%".contains(c)))?];
    let first = inner.trim_start_matches(' ').split([' ', '+', '-', '*', '/', '%']).next()?;
    let begins = match first.strip_prefix('$') {
        Some(name) => name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && !name.contains('$'),
        None => !first.is_empty() && first.bytes().all(|b| b.is_ascii_digit()),
    };
    (begins && rest[inner.len()..].starts_with("))")).then_some(inner.len() + 5)
}

/// What a program that copies or moves may replace or take away, by its arguments: where it puts things, and what it moves.
fn replaced(name: &str, args: &[&str]) -> Vec<String> {
    let moves = matches!(name, "mv" | "move" | "move-item" | "mi");
    let unix = matches!(name, "cp" | "mv" | "ln" | "install");
    // Programs of Windows have options such as `/Y`.
    let slash = |w: &str| matches!(name, "copy" | "move" | "xcopy" | "robocopy") && w.starts_with('/') && !w[1..].contains('/');
    let plain: Vec<_> = args.iter().copied().filter(|w| !w.starts_with('-') && !slash(w)).collect();
    let short = |w: &str, c: char| w.starts_with('-') && !w.starts_with("--") && w.contains(c);
    // Options that name the folder to put things in: `-t`, also in a group, `--target-directory` and `-Destination`.
    let mut to: Vec<&str> = Vec::new();
    for (i, w) in args.iter().enumerate().filter(|(_, w)| w.starts_with('-') && name != "rsync") {
        let (option, value) = w.split_once(['=', ':']).map_or((*w, None), |(o, v)| (o, Some(v)));
        let long = option.len() > 2 && ["--target-directory", "-destination"].iter().any(|o| o.starts_with(&option.to_lowercase()));
        // After these letters the rest of the group is their value.
        let group = w.split_once('t').filter(|(o, _)| unix && short(w, 't') && !o.contains(['S', 'm', 'o', 'g']));
        let value = if long { value } else if let Some((_, v)) = group { Some(v).filter(|v| !v.is_empty()) } else { continue };
        to.extend(value.or(args.get(i + 1).copied()));
    }
    if to.is_empty() {
        to.extend(match plain[..] {
            // These then put it in the folder they are in.
            [_] if matches!(name, "ln" | "copy" | "copy-item" | "cpi" | "xcopy" | "robocopy") => Some("."),
            // Names of files follow.
            _ if name == "robocopy" => plain.get(1).copied(),
            _ => plain.last().copied(),
        });
    }
    // With these the content of a folder, or more than the last name of a path, goes there.
    let more = matches!(name, "xcopy" | "robocopy")
        || args.iter().any(|w| ["--no-t", "--parents", "--relative"].iter().any(|o| w.starts_with(o)))
        || args.iter().any(|w| (unix && short(w, 'T')) || (name == "rsync" && short(w, 'R')));
    let from: Vec<_> = plain.iter().filter(|w| !to.contains(w)).flat_map(|w| parts(w)).collect();
    // The name that each gets there, unless that is not known or it stands for what is in a folder.
    let named = |w: &String| {
        // With a slash at the end, rsync and the cp of macOS copy what is in the folder.
        let content = w.ends_with('/') && (name == "rsync" || (name == "cp" && cfg!(target_os = "macos")));
        let last = w.trim_end_matches(['/', '\\']).rsplit(['/', '\\', ':']).next().unwrap_or("");
        let known = last.contains(char::is_alphanumeric) && !last.contains(['*', '?', '[', '$', '%']);
        (known && !content).then(|| last.to_string())
    };
    let names: Option<Vec<_>> = from.iter().map(named).collect();
    // More than one place is a mistake, and all names in all places could be very many.
    let names = names.filter(|n| !more && !n.is_empty() && to.len() == 1);
    let mut found = Vec::new();
    for to in to {
        match &names {
            // Such a folder is there already, so it only gets something new in it.
            Some(names) if to.chars().all(|c| matches!(c, '.' | '~' | '/' | '\\')) => {
                found.extend(names.iter().map(|n| format!("{}/{n}", to.trim_end_matches(['/', '\\']))));
            }
            _ => found.extend(parts(to)),
        }
    }
    if moves || args.iter().any(|w| w.starts_with("--remove-s")) {
        found.extend(from);
    }
    found
}

/// The folders that a command goes to, in order, for finding what its other words stand for. There is a list for each way
/// to read the command, since it is not known which shell runs it.
pub fn goes_to(text: &str) -> Vec<Vec<String>> {
    let text = homes(text);
    let mut ways: Vec<_> = ['\\', '`'].map(|escape| {
        let mut found = Vec::new();
        go(&text, escape, false, 0, &mut found);
        found
    }).into();
    ways.dedup();
    ways
}

/// Finds them also in scripts within the text. `inside` says that the text begins in the middle of a command.
fn go(text: &str, escape: char, inside: bool, depth: u32, found: &mut Vec<String>) {
    const GO: &[&str] = &["cd", "chdir", "pushd", "sl", "set-location", "push-location"];
    for (i, command) in tokens(text, escape).into_iter().enumerate() {
        let words: Vec<_> = command.into_iter().filter(|t| !t.file).map(|t| t.text).collect();
        let Some(at) = starts(&words).checked_sub(1) else { continue };
        let name = program(&words[at]).to_lowercase();
        if GO.contains(&name.as_str()) && !(inside && i == 0) {
            // The `/d` of cmd also changes the drive.
            let option = |w: &str| w.starts_with('-') || (cfg!(windows) && w.eq_ignore_ascii_case("/d"));
            let rest = &words[at + 1..];
            // A bare `cd` goes home. `cd -` goes back to where the command was before.
            let home = (name == "cd" && rest.is_empty()).then(|| "~".into());
            found.extend(rest.iter().find(|w| !option(w)).cloned().or(home));
        }
        if depth < 4 {
            let before = &words[..behind_options(&words).end.max(at + 1)];
            let scripts = before.iter().any(|w| TAKE_SCRIPTS.contains(&program(w).to_lowercase().as_str()));
            for (i, w) in words.iter().enumerate().filter(|(_, w)| w.contains(char::is_whitespace)) {
                // What is only text for its program, such as a message, may still hold commands after a `;` or `$(`. A
                // here-document ends with a line break, and each of its lines may be one.
                let inside = !scripts && i > at && !w.ends_with('\n') && !w.trim_start().starts_with(ends);
                go(w, escape, inside, depth + 1, found);
            }
        }
    }
}

fn unique(mut all: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    all.retain(|f| seen.insert(f.clone()));
    all
}

/// The names in a word such as `file=@a,b`, or `x>>a`. A name can hold `@`, `=` and `,` itself, as folders of npm do, so
/// what is cut at them also counts whole, and from each of its first few on.
fn parts(word: &str) -> impl Iterator<Item = String> + '_ {
    let cut = word.split(['=', '@', ',', ';', '<', '>']);
    // Longer texts are no paths.
    let lists = word.split([';', '<', '>']).filter(|list| list.len() < 1000 && list.contains(['=', '@', ',']));
    let whole = lists.flat_map(|list| {
        let items = list.contains(',').then(|| list.split(','));
        items.into_iter().flatten().chain([list])
    });
    let whole = whole.flat_map(|name| {
        let after = name.match_indices(['=', '@']).take(8).map(|(at, _)| &name[at + 1..]);
        std::iter::once(name).chain(after)
    });
    cut.chain(whole).map(str::trim).filter(|p| !p.is_empty()).map(String::from)
}

/// Whether a word looks like a path, and not like any other word.
fn is_path(word: &str) -> bool {
    word.contains(['/', '\\', '.', '~'])
}

/// The text with each way to name the home folder as `~`, such as `$HOME`, `${env:USERPROFILE}` and `%USERPROFILE%`.
fn homes(text: &str) -> String {
    let (mut all, mut rest) = (String::with_capacity(text.len()), text);
    while let Some(at) = rest.find(['$', '%']) {
        let len = home_at(&rest[at..]);
        all += &rest[..at];
        all.push_str(if len.is_some() { "~" } else { &rest[at..at + 1] });
        rest = &rest[at + len.unwrap_or(1)..];
    }
    all + rest
}

/// How long the variable for the home folder is that this text begins with.
fn home_at(text: &str) -> Option<usize> {
    let begins = |t: &str, n: &str| t.get(..n.len()).is_some_and(|s| s.eq_ignore_ascii_case(n)).then_some(n.len());
    let name = |t: &str| begins(t, "HOME").or_else(|| begins(t, "USERPROFILE"));
    if let Some(rest) = text.strip_prefix('%') {
        let n = name(rest)?;
        return rest[n..].starts_with('%').then_some(n + 2);
    }
    let rest = text.strip_prefix('$')?;
    let open = usize::from(rest.starts_with('{'));
    let env = begins(&rest[open..], "env:").unwrap_or(0);
    let n = name(&rest[open + env..])?;
    let after = &rest[open + env + n..];
    let ends = if open == 1 { after.starts_with('}') } else { !after.starts_with(|c: char| c.is_alphanumeric() || c == '_') };
    ends.then_some(1 + open + env + n + open)
}

/// A word of a command as its shell reads it, without its quotes.
#[derive(Debug, Default)]
struct Token {
    text: String,
    /// It stands after `<` or `>`.
    file: bool,
    /// The part of the text in which this shell runs `$(` and backticks. Not what is in single quotes or escaped, or in a
    /// here-document whose name is quoted.
    live: String,
    /// It has a `*`, `?` or `[` outside quotes.
    bare: bool,
    /// It is a part of a sum such as `$((2 * 3))`, where a `*` stands for no files.
    sum: bool,
}

/// The simple commands in a text, with quotes resolved. `escape` is a backslash for Bash, a backtick for PowerShell. The
/// text of a here-document is one word of the command that gets it.
fn tokens(text: &str, escape: char) -> Vec<Vec<Token>> {
    let (mut all, mut words, mut word): (Vec<Vec<Token>>, Vec<Token>, Option<Token>) = Default::default();
    let mut chars = text.char_indices().peekable();
    // What a quote began with, whether a file comes next, and the ends of here-documents that begin on the next line,
    // each with whether it is quoted.
    let (mut quote, mut file, mut heres): (Option<char>, bool, Vec<(String, bool)>) = Default::default();
    let mut sum_to = 0;
    while let Some((at, c)) = chars.next() {
        let start = |file: &mut bool| Token { file: std::mem::take(file), sum: at < sum_to, ..Token::default() };
        if c == escape && quote != Some('\'') {
            match chars.next() {
                // The line goes on.
                Some((_, '\n')) | None => {}
                Some((_, '\r')) => _ = chars.next_if(|(_, c)| *c == '\n'),
                Some((_, c)) => {
                    let w = word.get_or_insert_with(|| start(&mut file));
                    w.text.push(c);
                    // In double quotes, Bash runs nothing for these. A shell that gets the text does.
                    if !(escape == '\\' && quote == Some('"') && matches!(c, '`' | '$')) {
                        w.live.push(c);
                    }
                }
            }
        } else if quote.is_some() {
            if quote == Some(c) {
                quote = None;
            } else if let Some(w) = &mut word {
                w.text.push(c);
                if quote == Some('"') {
                    w.live.push(c);
                }
            }
        } else if matches!(c, '\'' | '"') {
            quote = Some(c);
            word.get_or_insert_with(|| start(&mut file));
        } else if c == '#' && word.is_none() {
            while chars.next_if(|(_, c)| *c != '\n').is_some() {}
        } else if c.is_whitespace() && c != '\n' {
            words.extend(word.take());
        } else if c == '<' && text[at..].starts_with("<<<") {
            // The word after it is what the command reads, not a file, and no here-document begins.
            words.extend(word.take());
            chars.next();
            chars.next();
        } else if matches!(c, '<' | '>') {
            words.extend(word.take());
            let here = c == '<' && text[at..].starts_with("<<");
            if here {
                chars.next();
                chars.next_if(|(_, c)| *c == '-');
                let rest = chars.peek().map_or("", |(i, _)| &text[*i..]).trim_start_matches([' ', '\t']);
                let name = rest.split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '<' | '>' | ')')).next();
                let bare = |n: &str| (n.replace(['\'', '"', '\\'], ""), n.contains(['\'', '"', '\\']));
                heres.extend(name.map(bare).filter(|(n, _)| !n.is_empty()));
            }
            file = !here;
        } else if ends(c) && c != '$' {
            words.extend(word.take());
            file = false;
            if c == '\n' {
                for (name, literal) in std::mem::take(&mut heres) {
                    let from = chars.peek().map_or(text.len(), |(i, _)| *i);
                    let mut to = from;
                    for line in text[from..].split_inclusive('\n') {
                        to += line.len();
                        if line.trim() == name {
                            break;
                        }
                    }
                    let live = if literal { "" } else { &text[from..to] };
                    words.push(Token { text: text[from..to].into(), live: live.into(), ..Token::default() });
                    while chars.next_if(|(i, _)| *i < to).is_some() {}
                }
            }
            if !words.is_empty() {
                all.push(std::mem::take(&mut words));
            }
        } else {
            let w = word.get_or_insert_with(|| start(&mut file));
            w.text.push(c);
            w.live.push(c);
            w.bare |= matches!(c, '*' | '?' | '[');
            if c == '$' {
                sum_to = sum(&text[at..]).map_or(sum_to, |len| at + len);
            }
        }
    }
    words.extend(word);
    all.push(words);
    all.retain(|w| !w.is_empty());
    all
}

/// Paths with spaces in them: what any two quotes enclose, since quotes can stand in others, and spaces with an escape.
fn spaced(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut note = |t: &str| {
        // Longer texts are no paths.
        if t.len() < 1000 && t.contains(' ') && is_path(t) {
            found.extend(parts(t.trim_end_matches('\\')).filter(|p| p.contains(' ')));
        }
    };
    for quote in ['\'', '"'] {
        text.split(quote).skip(1).for_each(&mut note);
    }
    for escape in ['\\', '`'] {
        tokens(text, escape).iter().flatten().for_each(|t| note(&t.text));
    }
    found
}

/// Programs whose arguments are files or folders.
const TAKE_FILES: &[&str] = &[
    "ag", "awk", "base64", "bat", "cat", "chmod", "chown", "cmp", "comm", "cp", "cut", "diff", "dir", "du", "egrep", "fgrep",
    "file", "find", "gawk", "grep", "gunzip", "gzip", "head", "hexdump", "install", "jq", "less", "ln", "ls", "md5sum", "more",
    "mv", "nano", "nl", "od", "open", "paste", "readlink", "realpath", "rg", "rm", "rmdir", "rsync", "scp", "sed",
    "sha1sum", "sha256sum", "shred", "sort", "source", "split", "stat", "strings", "tac", "tail", "tar", "tee", "touch",
    "tree", "uniq", "unlink", "unzip", "vi", "vim", "wc", "xxd", "zcat", "zip",
    // A loop over files, and what PowerShell and cmd have for single files.
    "for", "dd", "copy", "copy-item", "cpi", "del", "gc", "get-content", "move", "move-item", "remove-item", "select-string",
    "sls", "type",
];
/// Programs that take another command as text.
const TAKE_SCRIPTS: &[&str] = &[
    "bash", "sh", "zsh", "dash", "cmd", "powershell", "pwsh", "eval", "ssh", "su", "watch", "xargs", "iex",
    "invoke-expression",
];

/// Whether a program takes a command as one text. `xargs` takes it as separate words.
fn takes_text(program: &str) -> bool {
    program != "xargs" && TAKE_SCRIPTS.contains(&program)
}

/// Finds the plain words that name files, also in scripts within the text.
fn plain_files(text: &str, depth: u32, found: &mut Vec<String>) {
    for escape in ['\\', '`'] {
        for command in tokens(text, escape) {
            found.extend(command.iter().filter(|t| t.file).flat_map(|t| names(&t.text, false)));
            let words: Vec<_> = command.into_iter().filter(|t| !t.file).map(|t| t.text).collect();
            let Some(at) = starts(&words).checked_sub(1) else { continue };
            let name = program(&words[at]).to_lowercase();
            let remote = REMOTE.contains(&name.as_str());
            for later in behind_options(&words) {
                let name = program(&words[later]).to_lowercase();
                if TAKE_FILES.contains(&name.as_str()) {
                    let all = arguments(&name, &words[later + 1..]);
                    found.extend(all.flat_map(|w| names(w, REMOTE.contains(&name.as_str()))));
                }
            }
            if depth < 4 {
                let runs = |w: &String| TAKE_SCRIPTS.contains(&program(w).to_lowercase().as_str());
                let scripts = words[..behind_options(&words).end.max(at + 1)].iter().any(runs);
                for w in words.iter().filter(|w| w.contains(char::is_whitespace)) {
                    match w.split_once("$(") {
                        _ if scripts => plain_files(w, depth + 1, found),
                        Some((_, inner)) => plain_files(inner, depth + 1, found),
                        None => {}
                    }
                }
            }
            // `bash name` runs that file, and `curl -T name` sends it.
            if at > 0 && TAKE_SCRIPTS.contains(&program(&words[at - 1]).to_lowercase().as_str()) {
                found.extend(names(&words[at], false));
            }
            let sent = words.windows(2).filter(|w| matches!(w[0].as_str(), "-T" | "--upload-file"));
            found.extend(sent.flat_map(|w| names(&w[1], false)));
            if words.iter().any(|w| program(w) == "curl") {
                found.extend(words.iter().filter_map(|w| uploaded(w)).flat_map(|f| names(f, false)));
            }
            if TAKE_FILES.contains(&name.as_str()) {
                found.extend(arguments(&name, &words[at + 1..]).flat_map(|w| names(w, remote)));
            }
        }
    }
}

/// The arguments of such a program without those that are no files: options, names to look for, and patterns.
fn arguments<'a>(name: &str, words: &'a [String]) -> impl Iterator<Item = &'a str> {
    let searches = matches!(name, "grep" | "egrep" | "fgrep" | "rg" | "ag");
    let is_find = name == "find";
    let gives_pattern = |w: &String| {
        let short = w.starts_with('-') && !w.starts_with("--") && w.contains(['e', 'f']);
        short || w.starts_with("--regexp") || w.starts_with("--file")
    };
    let mut pattern = searches && !words.iter().any(gives_pattern);
    let mut named = false;
    words.iter().filter_map(move |w| {
        if std::mem::take(&mut named) {
            return None;
        }
        if w.starts_with('-') {
            let names = ["-name", "-iname", "-path", "-ipath", "-wholename", "-regex", "-type"];
            named = is_find && names.contains(&w.as_str());
            let (option, value) = w.split_once(['=', ':'])?;
            let picks = ["--exclude", "--include", "--ignore", "--glob", "--color"].iter().any(|o| option.starts_with(o));
            return (!picks).then_some(value);
        }
        (!std::mem::take(&mut pattern)).then_some(w.as_str())
    })
}

/// Whether a command runs files that it doesn't name, such as tests or a build.
pub fn runs_any(text: &str) -> bool {
    const RUNNERS: &[&str] = &[
        "make", "nmake", "ninja", "cmake", "ctest", "msbuild", "just", "npm", "pnpm", "yarn", "bun", "npx", "cargo", "go",
        "dotnet", "gradle", "gradlew", "mvn", "mvnw", "pytest", "tox", "nox", "unittest", "rake", "docker", "docker-compose",
    ];
    // These start another program, or a module after `-m`.
    const STARTERS: &[&str] = &["poetry", "uv", "pipenv", "hatch", "pdm", "rye", "coverage", "conda"];
    commands(text).iter().any(|words| {
        let at = starts(words) - 1;
        let (name, rest) = (program(&words[at]), &words[at + 1..]);
        let python = name.starts_with("python") || matches!(name, "py" | "pypy" | "coverage");
        let module = rest.iter().skip_while(|w| *w != "-m").nth(1).filter(|_| python);
        RUNNERS.contains(&name)
            || module.is_some_and(|m| RUNNERS.contains(&m.as_str()))
            || (STARTERS.contains(&name) && rest.iter().any(|w| w == "run") && module.is_none())
    })
}

/// Splits a command into the simple commands it seems to contain, each as lower-case words without quotes.
fn commands(text: &str) -> Vec<Vec<String>> {
    let lower = |w: Vec<String>| w.iter().map(|w| w.to_lowercase()).collect();
    simple(text).into_iter().map(lower).collect()
}

/// Characters that end one command and may start another.
fn ends(c: char) -> bool {
    matches!(c, ';' | '|' | '&' | '\n' | '\r' | '(' | ')' | '{' | '}' | '`' | '$')
}

/// The text, and below it the same as a shell may read it: a line goes on after a backslash or backtick at its end, and
/// quotes make one word, of which only the last part is kept if it is a path with spaces. Which shell will run it is not
/// known here, so both ways count.
pub fn readings(text: &str) -> String {
    let joined = text.replace("\r\n", "\n").replace("\\\n", "").replace("`\n", " ").replace("\\ ", "_");
    let mut all = format!("{text}\n");
    let splits = |c: char| c.is_whitespace() || ends(c);
    let mut rest = joined.as_str();
    while let Some(at) = rest.find(['\'', '"']) {
        let quote = &rest[at..at + 1];
        let Some((word, after)) = rest[at + 1..].split_once(quote) else { break };
        all += &rest[..at];
        all += &if word.contains(splits) { program(word).replace(splits, "_") } else { word.into() };
        rest = after;
    }
    all + rest
}

fn simple(text: &str) -> Vec<Vec<String>> {
    let plain: String = readings(text)
        .chars()
        .filter(|c| !matches!(c, '\'' | '"' | '^'))
        .map(|c| if ends(c) { '\n' } else { c })
        .collect();
    let words = |l: &str| l.split_whitespace().map(String::from).collect::<Vec<_>>();
    plain.lines().map(words).filter(|w| !w.is_empty()).collect()
}

/// Whether a program may still come after this word, the first of which has number 0.
fn leads_on(i: usize, w: &str) -> bool {
    const BEFORE: &[&str] = &[
        "sudo", "doas", "env", "nohup", "time", "command", "exec", "builtin", "xargs", "nice", "timeout", "stdbuf", "bash",
        "sh", "zsh", "dash", "cmd", "powershell", "pwsh", "start", "eval", "then", "do", "else", "!", "if", "while",
        "setsid", "until", "elif",
    ];
    let option = i > 0 && (w.starts_with(['-', '/']) || w.starts_with(|c: char| c.is_ascii_digit()));
    let sets = w.split_once('=').is_some_and(|(n, _)| n.chars().all(|c| c.is_alphanumeric() || c == '_'));
    option || sets || BEFORE.contains(&program(w).to_lowercase().as_str())
}

/// How many of the words may be the program: the first, and those after `X=1`, `sudo` and the like.
fn starts(words: &[String]) -> usize {
    words.len().min(words.iter().enumerate().take_while(|(i, w)| leads_on(*i, w)).count() + 1)
}

/// Where else the program may be, after an option that takes the next word as its value, as in `sudo -u root`.
fn behind_options(words: &[String]) -> std::ops::Range<usize> {
    let from = starts(words);
    let mut end = from;
    // The last word so far is the program, unless it is a value.
    while end < words.len() && takes_next(&words[..end - 1]) {
        end += 1;
        while end < words.len() && leads_on(end - 1, &words[end - 1]) {
            end += 1;
        }
    }
    from..end
}

/// Whether the last of these words is an option whose value is the next word.
fn takes_next(words: &[String]) -> bool {
    // The letters and names of such options.
    const WITH_VALUES: &[(&str, &str, &[&str])] = &[
        ("sudo", "ughpCDRrtTU", &[
            "--user", "--group", "--host", "--prompt", "--close-from", "--chdir", "--chroot", "--role", "--type",
            "--command-timeout", "--other-user",
        ]),
        ("doas", "uC", &[]),
        ("env", "uC", &["--unset", "--chdir"]),
        ("nice", "n", &["--adjustment"]),
        ("timeout", "sk", &["--signal", "--kill-after"]),
        ("stdbuf", "ioe", &["--input", "--output", "--error"]),
        ("xargs", "adEILnPsJRS", &["--arg-file", "--delimiter", "--max-args", "--max-procs", "--max-chars"]),
        ("time", "fo", &["--format", "--output"]),
        ("exec", "a", &[]),
    ];
    let Some((option, before)) = words.split_last() else { return false };
    let of = |w: &String| WITH_VALUES.iter().find(|(name, ..)| program(w).eq_ignore_ascii_case(name));
    let Some((_, letters, names)) = before.iter().rev().find_map(of) else { return false };
    match option.strip_prefix('-') {
        Some(_) if option.starts_with("--") => names.contains(&option.as_str()),
        // In a group, what follows such a letter is its value already.
        Some(group) => group.find(|c| letters.contains(c)).is_some_and(|at| at + 1 == group.len()),
        None => false,
    }
}

/// Each command in the text in its plainest spelling, for the user's deny and ask rules: one space between words, no
/// quotes, no folder before the program, and nothing before it such as `X=1` or `sudo`.
pub fn plain(text: &str) -> Vec<String> {
    let from = |words: &[String], i: usize| {
        std::iter::once(program(&words[i])).chain(words[i + 1..].iter().map(String::as_str)).collect::<Vec<_>>().join(" ")
    };
    let all = |words: &Vec<String>| (0..starts(words)).chain(behind_options(words)).map(|i| from(words, i)).collect::<Vec<_>>();
    simple(text).iter().flat_map(all).collect()
}

/// The programs that a command seems to start, in lower case.
pub fn programs(text: &str) -> Vec<String> {
    let of = |words: Vec<String>| (0..starts(&words)).map(|i| program(&words[i]).to_string()).collect::<Vec<_>>();
    unique(commands(text).into_iter().flat_map(of).collect())
}

/// The name of one program, in lower case.
pub fn program_name(path: &str) -> String {
    program(path).to_lowercase()
}

/// The name of a program without its folder and without the ending that Windows lets people leave out.
fn program(word: &str) -> &str {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
    match name.rsplit_once('.') {
        Some((n, end)) if ["exe", "cmd", "bat", "ps1", "com"].iter().any(|e| end.eq_ignore_ascii_case(e)) => n,
        _ => name,
    }
}

/// Whether git would make a commit with these arguments.
fn commits(rest: &[String]) -> bool {
    let mut words = rest.iter().map(String::as_str);
    let command = loop {
        match words.next() {
            Some("-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env") => _ = words.next(),
            Some(w) if w.starts_with('-') => {}
            w => break w,
        }
    };
    let command = command.unwrap_or("");
    let never = |w: &str| match w {
        "-h" | "--help" => true,
        "--dry-run" => command == "commit",
        "--abort" | "--quit" | "--no-commit" => command != "commit",
        "--ff-only" | "--squash" => command == "merge",
        "-n" => matches!(command, "cherry-pick" | "revert"),
        _ => false,
    };
    matches!(command, "commit" | "merge" | "rebase" | "cherry-pick" | "revert" | "am") && !words.any(never)
}

/// Whether `git commit` gets `-n` in one word with other options, as in `-nm x`. The words are read with their quotes, so
/// that those of a message don't count.
fn skips_in_group(text: &str, escape: char, depth: u32) -> bool {
    tokens(text, escape).into_iter().any(|command| {
        let words: Vec<_> = command.into_iter().filter(|t| !t.file).map(|t| t.text).collect();
        let named = |w: &String, name: &str| program(w).eq_ignore_ascii_case(name);
        let git = words.iter().position(|w| named(w, "git"));
        let commit = git.and_then(|g| words[g..].iter().position(|w| w == "commit").map(|c| g + c + 1));
        let mut value = false;
        let skips = commit.is_some_and(|from| {
            words[from..].iter().any(|w| {
                // Whether this word is the value of the one before.
                if std::mem::take(&mut value) {
                    return false;
                }
                let Some(letters) = w.strip_prefix('-').filter(|l| !l.starts_with('-')) else {
                    value = w == "--message";
                    return false;
                };
                // After a letter that takes a value, the rest of the word is that value, or else the next word is.
                let takes = letters.find(|c| "mFCctuS".contains(c));
                value = takes.is_some_and(|at| at + 1 == letters.len() && !letters.ends_with(['u', 'S']));
                letters[..takes.unwrap_or(letters.len())].contains('n')
            })
        });
        let script = |w: &String| takes_text(&program(w).to_lowercase());
        let inner = |w: &String| w.contains(char::is_whitespace) && skips_in_group(w, escape, depth + 1);
        skips || (depth < 4 && words.iter().any(script) && words.iter().any(inner))
    })
}

/// Whether git would make a commit. The words are read with their quotes, since a search or a message that only names
/// `git commit` must not count. Comments don't count either.
fn makes_commit(text: &str, escape: char, depth: u32) -> bool {
    tokens(text, escape).into_iter().any(|command| {
        let (words, live): (Vec<_>, Vec<_>) = command.into_iter().filter(|t| !t.file).map(|t| (t.text, t.live)).unzip();
        let Some(at) = starts(&words).checked_sub(1) else { return false };
        // Letter case matters for options.
        let behind = behind_options(&words);
        let words: Vec<_> = words.iter().map(|w| w.to_lowercase()).collect();
        let shell = |w: &String| takes_text(program(w));
        // Also `wsl bash -c` and `docker exec x sh -c`.
        let told = words.windows(2).any(|w| shell(&w[0]) && w[1].starts_with('-') && w[1].ends_with('c'));
        let scripts = told || words[..behind.end.max(at + 1)].iter().any(shell);
        if (0..=at).chain(behind).any(|i| program(&words[i]) == "git" && commits(&words[i + 1..])) {
            return true;
        }
        // A script that is given to a shell, and what a text has run for it.
        depth < 4
            && words.iter().zip(live).filter(|(w, _)| w.contains(char::is_whitespace)).any(|(w, live)| match scripts {
                true => makes_commit(w, escape, depth + 1),
                false => {
                    let first = live.find("$(").into_iter().chain(live.find('`')).min();
                    first.is_some_and(|at| makes_commit(&live[at + 1..], escape, depth + 1))
                }
            })
    })
}

pub fn of_command(text: &str) -> Vec<XEffect> {
    let mut found = Vec::new();
    if ['\\', '`'].iter().any(|escape| makes_commit(text, *escape, 0)) {
        found.push(XEffect::GitCommit);
    }
    if ['\\', '`'].iter().any(|escape| skips_in_group(text, *escape, 0)) {
        found.push(XEffect::SkipGitHooks);
    }
    for words in commands(text) {
        // Any word may be the program: `sudo rm`, `xargs rm`, `bash -c "rm a"`, `X=1 rm`.
        for (i, word) in words.iter().enumerate() {
            of_program(program(word), &words[i + 1..], &mut found);
        }
    }
    if writes_to_device(text) {
        found.push(XEffect::PermanentDelete);
    }
    let mut seen = Vec::new();
    found.retain(|e| {
        let kind = std::mem::discriminant(e);
        !seen.contains(&kind) && {
            seen.push(kind);
            true
        }
    });
    found
}

/// Whether a word names a disk or another device whose content would be lost, such as `/dev/sda` or `\\.\PhysicalDrive0`.
fn is_device(word: &str) -> bool {
    // These keep nothing, or are only another name for a stream or for memory.
    const HARMLESS: &[&str] = &["null", "zero", "full", "random", "urandom", "stdin", "stdout", "stderr", "tty", "ptmx"];
    let word = word.trim_matches(['\'', '"']).to_lowercase().replace('\\', "/");
    if let Some(name) = word.strip_prefix("/dev/") {
        // A dot or colon at the end is that of a sentence around it.
        let name = name.trim_end_matches(['.', ':']);
        let folder = ["fd/", "pts/", "shm/", "tcp/", "udp/"].iter().any(|f| name.starts_with(f));
        return !name.is_empty() && !folder && !HARMLESS.contains(&name);
    }
    word.strip_prefix("//./").is_some_and(|n| n.starts_with("physicaldrive") || n.trim_end_matches('/').ends_with(':'))
}

/// Whether a redirection in this text leads to a device.
fn writes_to_device(text: &str) -> bool {
    text.match_indices('>').any(|(at, _)| {
        let rest = text[at + 1..].trim_start_matches(['>', '|', '!']).trim_start();
        // Only what a device name can have, so that text right behind it doesn't count. Quotes may stand around the name
        // or its parts.
        let mut name = String::new();
        for c in rest.chars() {
            match c {
                '\'' | '"' if name.is_empty() || name.ends_with('/') => {}
                // Only Windows names have backslashes.
                '\\' if name.starts_with("/dev/") => break,
                c if c.is_alphanumeric() || "/\\._-:$".contains(c) => name.push(c),
                _ => break,
            }
        }
        is_device(&name)
    })
}

/// The words after a program that are no options and no values of these options: its commands, and what they act on.
fn plain_words<'a>(rest: &'a [String], with_value: &[&str]) -> Vec<&'a str> {
    let mut words = rest.iter().map(String::as_str);
    let mut found = Vec::new();
    while let Some(w) = words.next() {
        if with_value.contains(&w) {
            words.next();
        } else if !w.starts_with(['-', '+']) {
            found.push(w);
        }
    }
    found
}

/// Whether any part of a command may send something: a program that does, or an address.
fn may_send(text: &str) -> bool {
    const SENDERS: &[&str] = &[
        "curl", "wget", "iwr", "invoke-webrequest", "irm", "invoke-restmethod", "ssh", "scp", "sftp", "rsync", "ftp", "nc",
        "ncat", "telnet", "send-mailmessage",
    ];
    text.contains("://") || commands(text).iter().flatten().any(|w| SENDERS.contains(&program(w)))
}

/// Whether a command seems to send something to another computer.
pub fn sends(text: &str) -> bool {
    may_send(text) && !excused(text, |words| !names_far(words) && is_harmless(words))
}

/// The same for the files that a command names. A program that sends nothing, such as grep, may name an address and a file.
pub fn sends_files(text: &str) -> bool {
    may_send(text) && !excused(text, is_harmless)
}

/// Whether a command that may send something surely doesn't. Only what is fully understood is excused, since a mistake
/// here would hide from the user that a key leaves.
fn excused(text: &str, harmless: impl Fn(&[Token]) -> bool) -> bool {
    // What a shell would still change, what the two shells read differently, and settings that lead requests elsewhere.
    let plain = text.replace("\\\r\n", " ").replace("\\\n", " ");
    if !plain.is_ascii() || plain.contains(['$', '`', '(', '{', '^', '\\']) || plain.to_lowercase().contains("proxy") {
        return false;
    }
    let all = tokens(&plain, '\\');
    // Another program could get the address through a pipe or a file.
    let far = all.iter().any(|w| names_far(w));
    all.iter().all(|w| {
        let quiet = !far && !has_sender(w) && !w.iter().any(|t| t.text.contains("://"));
        quiet || stays_here(w) || (!has_sender(w) && harmless(w))
    })
}

/// Whether a command is of a program that sends nothing, whatever its arguments are.
fn is_harmless(words: &[Token]) -> bool {
    const HARMLESS: &[&str] = &[
        "[", "cat", "cd", "cp", "cut", "diff", "echo", "egrep", "false", "fgrep", "grep", "head", "jq", "less", "ls", "mkdir",
        "more", "mv", "printf", "rg", "sed", "sort", "tail", "tee", "test", "touch", "tr", "true", "uniq", "wc", "add-content",
        "get-content", "out-file", "select-string", "set-content", "write-host", "write-output",
    ];
    // Of git's commands, these stay on this computer whatever their arguments are.
    const LOCAL_GIT: &[&str] = &["add", "blame", "commit", "diff", "grep", "log", "show", "status", "tag"];
    // As it is written, since `./test` is a program of the project.
    let Some(name) = words.first().map(|t| t.text.to_lowercase()) else { return true };
    match name.as_str() {
        "git" => words.get(1).is_some_and(|c| LOCAL_GIT.contains(&c.text.as_str())),
        // With more words, it runs a script with arguments.
        "." | "source" => words.len() == 2,
        name => HARMLESS.contains(&name),
    }
}

/// Whether these words hold an address with `://` that is not on this computer.
fn names_far(words: &[Token]) -> bool {
    let far = |t: &str| t.match_indices("://").any(|(at, _)| !leads_here(&t[at + 3..]));
    words.iter().any(|t| far(&t.text))
}

/// Whether the address at the start of a text, after any `://`, is surely on this computer. A name that is cut off early
/// could go on to another one, as in `localhost~.evil.test`.
fn leads_here(address: &str) -> bool {
    // None of these can be part of a host name for curl. A `%`, a bracket or a brace could.
    let host = authority(address).split(|c: char| "!$'\"^`*<>=;,&()+".contains(c)).next().unwrap_or("");
    let (name, port) = match host.find(']') {
        Some(end) if host.starts_with('[') => host.split_at(end + 1),
        _ => host.split_at(host.find(':').unwrap_or(host.len())),
    };
    let port_ok = port.is_empty() || port.strip_prefix(':').is_some_and(|p| p.chars().all(|c| c.is_ascii_digit()));
    port_ok && is_here(&name.trim_end_matches('.').to_lowercase())
}

/// Whether any of these words is a program that sends, also within a longer text.
fn has_sender(words: &[Token]) -> bool {
    let split = |c: char| c.is_whitespace() || ends(c) || matches!(c, '\'' | '"');
    words.iter().any(|t| t.text.split(split).any(|w| !w.is_empty() && may_send(w) && !w.contains("://")))
}

/// Whether this is curl with only options that are known here, and only addresses on this computer.
fn stays_here(words: &[Token]) -> bool {
    // Those that take a value, and those that don't. Not -L, since an answer could then lead elsewhere.
    const VALUE: &[&str] = &[
        "--data", "--data-ascii", "--data-binary", "--data-raw", "--data-urlencode", "--form", "--form-string", "--header",
        "--json", "--max-time", "--output", "--request", "--retry", "--upload-file", "--user", "--write-out",
    ];
    const FLAG: &[&str] = &["--fail", "--get", "--head", "--include", "--insecure", "--show-error", "--silent", "--verbose"];
    let mut words = words.iter().filter(|t| !t.file).map(|t| t.text.as_str());
    if words.next() != Some("curl") {
        return false;
    }
    let mut hosts = 0;
    while let Some(word) = words.next() {
        if let Some(name) = word.strip_prefix("--") {
            let known = |list: &[&str], n: &str| list.contains(&n);
            let (option, value) = name.split_once('=').map_or((word, false), |(n, _)| (&word[..n.len() + 2], true));
            if known(VALUE, option) {
                if !value {
                    words.next();
                }
            } else if value || !known(FLAG, option) {
                return false;
            }
        } else if let Some(letters) = word.strip_prefix('-').filter(|l| !l.is_empty()) {
            let rest = letters.trim_start_matches(|c| "sSfikvGI".contains(c));
            match rest.chars().next() {
                None => {}
                Some(c) if "dFHXoumTw".contains(c) => {
                    if rest.len() == 1 {
                        words.next();
                    }
                }
                Some(_) => return false,
            }
        } else {
            let address = ["http://", "https://"].iter().find_map(|s| word.strip_prefix(s)).unwrap_or(word);
            if !leads_here(address) {
                return false;
            }
            hosts += 1;
        }
    }
    hosts > 0
}

fn of_program(name: &str, rest: &[String], found: &mut Vec<XEffect>) {
    use XEffect::*;
    let has = |w: &str| rest.iter().any(|r| r == w);
    let installs = has("install") || has("add") || has("i");
    published(name, rest, found);
    match name {
        "git" => {
            if has("push") {
                found.push(GitPush);
            }
            let skips = has("--no-verify") || (has("commit") && has("-n"));
            if skips || rest.iter().any(|r| r.starts_with("core.hookspath")) {
                found.push(SkipGitHooks);
            }
            let drops = has("checkout") || has("restore") || has("clean") || has("stash");
            if drops || (has("reset") && has("--hard")) || ((has("branch") || has("update-ref")) && (has("-d") || has("--delete"))) {
                found.push(DestructiveEdit);
            }
            // With a name and a value it writes a setting for all projects.
            let reads = ["get", "list", "--list", "-l"].iter().any(|w| has(w)) || rest.iter().any(|w| w.starts_with("--get"));
            let words = rest.iter().skip_while(|w| *w != "config").skip(1).filter(|w| !w.starts_with('-')).count();
            if (has("--global") || has("--system")) && words > 1 && !reads {
                found.push(StandingRule);
            }
        }
        "rm" | "rmdir" | "rd" | "del" | "erase" | "ri" | "unlink" | "shred" | "remove-item" | "clear-recyclebin"
        | "-delete" | "format-volume" | "clear-disk" | "remove-partition" | "diskpart" => found.push(PermanentDelete),
        // Only with a drive, since `npm run format` is another program.
        "format" if rest.iter().any(|w| w.len() == 2 && w.ends_with(':')) => found.push(PermanentDelete),
        "cipher" if rest.iter().any(|w| w.starts_with("/w")) => found.push(PermanentDelete),
        "vssadmin" if has("delete") && has("shadows") => found.push(PermanentDelete),
        "tee" | "cp" | "copy" if rest.iter().any(|w| is_device(w)) => found.push(PermanentDelete),
        "bcdedit" if rest.iter().any(|w| w.starts_with('/') && !matches!(w.as_str(), "/enum" | "/v" | "/?")) => {
            found.push(ModifySecuritySettings)
        }
        "dd" if rest.iter().any(|w| w.starts_with("of=")) => found.push(PermanentDelete),
        n if n.starts_with("mkfs") || n.ends_with("]::delete") => found.push(PermanentDelete),
        "truncate" | "clear-content" | "clc" => found.push(DestructiveEdit),
        "cp" | "mv" | "copy" | "move" if has("/dev/null") => found.push(DestructiveEdit),
        "setx" | "crontab" | "register-scheduledtask" | "new-service" => found.push(StandingRule),
        "schtasks" if has("/create") || has("/change") || has("/delete") => found.push(StandingRule),
        "reg" if has("add") || has("delete") || has("import") => found.push(StandingRule),
        "set-executionpolicy" => found.push(ModifySecuritySettings),
        "npm" | "pnpm" | "yarn" | "bun" | "pip" | "pip3" | "uv" | "cargo" | "gem" | "go" if installs => {
            found.push(InstallThirdPartyCode)
        }
        "npx" | "uvx" | "bunx" | "pipx" => found.push(InstallThirdPartyCode),
        "winget" | "choco" | "scoop" | "apt" | "apt-get" | "brew" | "dnf" | "pacman" | "msiexec" if !rest.is_empty() => {
            found.push(InstallSoftware)
        }
        "curl" | "wget" | "iwr" | "invoke-webrequest" | "irm" | "invoke-restmethod" | "start-bitstransfer" => {
            found.push(Download)
        }
        "taskkill" | "kill" | "pkill" | "killall" | "stop-process" | "spps" | "shutdown" | "reboot" | "poweroff"
        | "stop-computer" | "restart-computer" => found.push(StopForeignProcess),
        "set-mppreference" | "netsh" | "ufw" | "set-netfirewallprofile" => found.push(DisableProtection),
        _ => {}
    }
}

/// What others get to see, or can no longer get: packages, releases, and what is said on GitHub in the user's name.
fn published(name: &str, rest: &[String], found: &mut Vec<XEffect>) {
    use XEffect::*;
    // Any word can be the program, so what follows each of them is only looked at if it has to be.
    const PROGRAMS: &[&str] =
        &["gh", "cargo", "npm", "pnpm", "yarn", "bun", "twine", "uv", "gem", "docker", "podman"];
    if !PROGRAMS.contains(&name) {
        return;
    }
    let has = |w: &str| rest.iter().any(|r| r == w);
    // Words are in lower case here, so for docker `-h` may be `-H`, which takes a host. It only asks for help at the end.
    let docker = matches!(name, "docker" | "podman");
    let short_help = if docker { rest.last().is_some_and(|w| w == "-h") } else { has("-h") };
    if has("--help") || short_help {
        return;
    }
    let tries = has("--dry-run") || (name == "cargo" && has("-n"));
    let words = plain_words(rest, match name {
        "gh" => &["-r", "--repo", "--hostname"],
        "docker" | "podman" => &["-h", "--host", "--context", "-c", "--config", "-f", "--file", "-p", "--project-name"],
        _ => &["-w", "--workspace", "-f", "--filter", "-c", "--dir", "--cwd", "--prefix", "--config", "--registry", "--manifest-path"],
    });
    let two = (words.first().copied().unwrap_or(""), words.get(1).copied().unwrap_or(""));
    match (name, two) {
        ("gh", ("pr", "merge") | ("release", "create")) => found.push(PublishPublic),
        ("gh", ("pr", "close" | "comment" | "review") | ("issue", "create" | "close" | "comment")) => found.push(SendAsUser),
        ("gh", ("release" | "repo", "delete")) => found.push(PermanentDelete),
        ("cargo" | "npm" | "pnpm" | "yarn" | "bun" | "uv", ("publish", _)) if !tries => found.push(PublishPublic),
        ("yarn", ("workspace", _)) if !tries && words.get(2) == Some(&"publish") => found.push(PublishPublic),
        ("npm" | "pnpm", ("unpublish", _)) if !tries => found.push(PermanentDelete),
        ("twine", ("upload", _)) | ("gem", ("push", _)) => found.push(PublishPublic),
        ("docker" | "podman", ("push", _) | ("image" | "compose" | "manifest", "push")) => found.push(PublishPublic),
        ("docker" | "podman", _) if has("--push") => found.push(PublishPublic),
        _ => {}
    }
}
