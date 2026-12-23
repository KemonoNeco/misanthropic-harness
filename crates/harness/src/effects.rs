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
    for words in simple(&text) {
        let any = |names: &[&str]| words.iter().any(|w| names.contains(&program(w).to_lowercase().as_str()));
        let (enters, remote, curl) = (any(&["ssh", "scp", "sftp"]), any(REMOTE), any(&["curl"]));
        let uses = |w: &String| (enters && w == "-i") || matches!(w.as_str(), "--key" | "--cert" | "--netrc-file");
        for (i, word) in words.iter().enumerate() {
            // `$env:TEMP/a` in PowerShell is a place here. Its `$` is gone by now.
            let away = remote && word.find(':').is_some_and(|at| {
                at > 1 && !word[..at].contains(['=', '/', '\\']) && !word[..at].eq_ignore_ascii_case("env")
            });
            if !away && !(i > 0 && uses(&words[i - 1])) {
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
            all.extend(part.strip_prefix("file://").map(String::from));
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
    let letters = word.strip_prefix('-')?.trim_start_matches(|c| "sSfikvGI".contains(c));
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

/// The names in a word such as `file=@a,b`, or `x>>a`.
fn parts(word: &str) -> impl Iterator<Item = String> + '_ {
    word.split(['=', '@', ',', ';', '<', '>']).map(str::trim).filter(|p| !p.is_empty()).map(String::from)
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
    /// The shell runs nothing in it: it is in single quotes, or a here-document whose name is quoted.
    literal: bool,
}

/// The simple commands in a text, with quotes resolved. `escape` is a backslash for Bash, a backtick for PowerShell. The
/// text of a here-document is one word of the command that gets it.
fn tokens(text: &str, escape: char) -> Vec<Vec<Token>> {
    let (mut all, mut words, mut word): (Vec<Vec<Token>>, Vec<Token>, Option<Token>) = Default::default();
    let mut chars = text.char_indices().peekable();
    // What a quote began with, whether a file comes next, and the ends of here-documents that begin on the next line,
    // each with whether it is quoted.
    let (mut quote, mut file, mut heres): (Option<char>, bool, Vec<(String, bool)>) = Default::default();
    while let Some((at, c)) = chars.next() {
        let start = |file: &mut bool| Token { file: std::mem::take(file), ..Token::default() };
        if c == escape && quote != Some('\'') {
            match chars.next() {
                // The line goes on.
                Some((_, '\n')) | None => {}
                Some((_, '\r')) => _ = chars.next_if(|(_, c)| *c == '\n'),
                // In double quotes, Bash runs nothing for these.
                Some((_, '`' | '$')) if escape == '\\' && quote == Some('"') => {}
                Some((_, c)) => word.get_or_insert_with(|| start(&mut file)).text.push(c),
            }
        } else if quote.is_some() {
            if quote == Some(c) {
                quote = None;
            } else if let Some(w) = &mut word {
                w.text.push(c);
            }
        } else if matches!(c, '\'' | '"') {
            quote = Some(c);
            word.get_or_insert_with(|| start(&mut file)).literal |= c == '\'';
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
                    words.push(Token { text: text[from..to].into(), file: false, literal });
                    while chars.next_if(|(i, _)| *i < to).is_some() {}
                }
            }
            if !words.is_empty() {
                all.push(std::mem::take(&mut words));
            }
        } else {
            word.get_or_insert_with(|| start(&mut file)).text.push(c);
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

/// How many of the words may be the program: the first, and those after `X=1`, `sudo` and the like.
fn starts(words: &[String]) -> usize {
    const BEFORE: &[&str] = &[
        "sudo", "doas", "env", "nohup", "time", "command", "exec", "builtin", "xargs", "nice", "timeout", "stdbuf", "bash",
        "sh", "zsh", "dash", "cmd", "powershell", "pwsh", "start", "eval", "then", "do", "else", "!", "if", "while",
        "setsid", "until", "elif",
    ];
    let before = |(i, w): (usize, &String)| {
        let option = i > 0 && (w.starts_with(['-', '/']) || w.starts_with(|c: char| c.is_ascii_digit()));
        let sets = w.split_once('=').is_some_and(|(n, _)| n.chars().all(|c| c.is_alphanumeric() || c == '_'));
        option || sets || BEFORE.contains(&program(w).to_lowercase().as_str())
    };
    words.len().min(words.iter().enumerate().take_while(|w| before(*w)).count() + 1)
}

/// Where else the program may be, after a program such as `sudo -u root`: whether an option takes the next word as its
/// value is not known here. This is only for rules that stop or ask, where too much does no harm.
fn behind_options(words: &[String]) -> std::ops::Range<usize> {
    const WITH_VALUES: &[&str] = &["sudo", "doas", "env", "nice", "timeout", "stdbuf", "xargs", "time", "exec"];
    // Options are few, and a long command has thousands of words.
    const MOST: usize = 16;
    let from = starts(words);
    let wrapper = words[..from].iter().position(|w| WITH_VALUES.contains(&program(w).to_lowercase().as_str()));
    let options = wrapper.is_some_and(|at| words[at..from].iter().any(|w| w.starts_with('-')));
    from..if options { words.len().min(from + MOST) } else { from }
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
        let (words, literal): (Vec<_>, Vec<_>) =
            command.into_iter().filter(|t| !t.file).map(|t| (t.text.to_lowercase(), t.literal)).unzip();
        let Some(at) = starts(&words).checked_sub(1) else { return false };
        let behind = behind_options(&words);
        let shell = |w: &String| takes_text(program(w));
        // Also `wsl bash -c` and `docker exec x sh -c`.
        let told = words.windows(2).any(|w| shell(&w[0]) && w[1].starts_with('-') && w[1].ends_with('c'));
        let scripts = told || words[..behind.end.max(at + 1)].iter().any(shell);
        if (0..=at).chain(behind).any(|i| program(&words[i]) == "git" && commits(&words[i + 1..])) {
            return true;
        }
        // A script that is given to a shell, and what a text has run for it.
        depth < 4
            && words.iter().zip(literal).filter(|(w, _)| w.contains(char::is_whitespace)).any(|(w, literal)| match scripts {
                true => makes_commit(w, escape, depth + 1),
                false => !literal && w.split_once("$(").or_else(|| w.split_once('`')).is_some_and(|(_, inner)| {
                    makes_commit(inner, escape, depth + 1)
                }),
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
        | "-delete" | "format-volume" | "clear-disk" | "diskpart" => found.push(PermanentDelete),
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
