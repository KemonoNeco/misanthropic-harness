//! What the guard gets to see of a line for an open shell. One line alone says too little: a shell remembers folders, variables and
//! functions, and a command can go over several lines.

use misan_harness::tools::ShellKind;
use std::collections::HashMap;

/// The most that is checked at once. The guard needs long for more.
const MOST: usize = 32_000;
/// How many ways to read the text are checked. Each is as much work as a command.
const WAYS: usize = 8;

/// A new line with what it belongs to.
#[derive(Debug, PartialEq)]
pub struct Checked {
    pub whole: String,
    pub line: String,
    pub also: Vec<String>,
}

/// Puts together what a shell makes of `new`: `before` is what it remembers, and what was typed since its last command began.
pub fn checked(shell: ShellKind, before: &[String], new: &[String]) -> Result<Checked, String> {
    let all: Vec<&str> = before.iter().chain(new).map(String::as_str).collect();
    let (whole, line) = (all.join("\n"), new.join("\n"));
    if whole.len() > MOST {
        return Err(format!(
            "This shell remembers too much, or the text is too long: together they may have {MOST} bytes. Open a new terminal, or put a long text \
             into a file."
        ));
    }
    // An answer such as `it's me` does not open a quote for the shell that comes after the program. Without this, all that follows
    // would seem to stand in the quote.
    let mut also: Vec<String> = (1..all.len()).filter(|i| opens(all[i - 1])).map(|i| all[i..].join("\n")).collect();
    if also.len() > WAYS {
        return Err("Too many lines here end inside a quote or bracket, so it can't be told what the shell makes of them. Open a new terminal.".into());
    }
    // Pagers and editors take the rest of such a line for a command.
    also.extend(new.iter().filter_map(|l| Some(l.split_once('!')?.1.trim().to_string())));
    let mut filled: Vec<String> = std::iter::once(&whole).chain(&also).map(|t| filled_in(shell, t)).collect();
    also.append(&mut filled);
    also.retain(|t| !t.is_empty() && *t != whole);
    also.dedup();
    Ok(Checked { whole, line, also })
}

/// Whether what follows this text can be read as a part of it.
fn opens(text: &str) -> bool {
    let odd = |c: char| text.matches(c).count() % 2 == 1;
    let uneven = |a: char, b: char| text.matches(a).count() != text.matches(b).count();
    let mut quote = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None | Some('"'), '\\') => {
                chars.next();
            }
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), c) if q == c => quote = None,
            _ => {}
        }
    }
    quote.is_some()
        || ['\'', '"', '`'].into_iter().any(odd)
        || uneven('(', ')')
        || uneven('{', '}')
        || text.ends_with(['\\', '`'])
        || text.contains("<<")
        || text.contains("@\"")
        || text.contains("@'")
}

/// Why this can't be typed. `program` says that a program gets it and not the shell itself.
pub fn refused(text: &str, program: bool) -> Option<String> {
    // The tty of Linux takes 4095 bytes for a line, that of macOS 1023, and drops the rest.
    let most = if cfg!(any(target_os = "linux", target_os = "android", windows)) { 4000 } else { 1000 };
    if let Some(c) = text.chars().find(|c| c.is_control() && (program || !matches!(c, '\n' | '\t'))) {
        let what = match c {
            '\n' | '\r' if program => return Some("A program gets one line at a time. Put further lines into answers.".into()),
            c => c.escape_unicode(),
        };
        return Some(format!("The text holds the control character {what}, which can do more than it shows. Leave it out. For Ctrl-C and Ctrl-D there is key."));
    }
    if text.contains("histchars") {
        return Some("With histchars, a shell takes other signs than ! for its history, so that it can't be told any more what a line does. Leave it out.".into());
    }
    if !program {
        return None;
    }
    if text.len() > most {
        return Some(format!("A line for a program can have {most} bytes. Put a long text into a file."));
    }
    let harmless = |c: char| c.is_whitespace() || "=(".contains(c);
    let history = text.starts_with('^') || text.match_indices('!').any(|(i, _)| !text[i + 1..].is_empty() && !text[i + 1..].starts_with(harmless));
    history.then(|| {
        "A shell reads a ! before a word or sign, or a ^ at the start, as an earlier command to run again, and pagers as a command. It can't be told which \
         one, so nothing was typed. Write the command out, or put a space behind the !."
            .into()
    })
}

/// Commands of bash that can change what a later line means, and its keywords.
const BASH_KEEPS: &[&str] = &[
    ".", ":", "alias", "bg", "bind", "builtin", "command", "compgen", "complete", "compopt", "coproc", "declare", "enable", "eval", "exec", "export",
    "fc", "fg", "getopts", "hash", "history", "jobs", "let", "local", "mapfile", "printf", "read", "readarray", "readonly", "return", "set", "shift", "shopt",
    "source", "suspend", "trap", "typeset", "ulimit", "umask", "unalias", "unset", "wait", "if", "then", "else", "elif", "fi", "case", "esac",
    "for", "select", "while", "until", "do", "done", "in", "function", "time",
];
/// PowerShell has too many commands that change something, so these are the ones known not to.
const POWERSHELL_LEAVES: &[&str] = &[
    "git", "cargo", "npm", "npx", "node", "dotnet", "python", "py", "pip", "gh", "winget", "ls", "dir", "cat", "type", "echo", "cd", "pwd", "get-childitem",
    "get-content", "get-location", "set-location", "test-path", "write-output", "write-host", "select-string", "get-process", "get-service",
];

/// Whether a command that ended left nothing in the shell, so that the lines after it can be checked without it. In doubt it did, which
/// at most costs a question. The folder is known in another way.
pub fn leaves_nothing(shell: ShellKind, command: &str, kept: &[String]) -> bool {
    // An `@` is a list in PowerShell.
    let at = matches!(shell, ShellKind::PowerShell) && command.contains('@');
    // What runs in the background can be a shell, which goes on where it was once it is called back. And in /proc are the pipes by which this
    // shell gets its commands.
    let behind = command.replace("&&", "").replace(">&", "").replace("&>", "").contains('&') || command.contains("/proc/");
    if at || behind || opens(command) || command.contains(['`', '(', ')', '{', '}', '\n', '\r']) {
        return false;
    }
    // Such as `$'..'` and `$[X=1]`.
    let plain = |rest: &str| rest.starts_with(|c: char| c.is_ascii_alphanumeric() || "_?!#$-".contains(c));
    if command.match_indices('$').any(|(i, _)| !plain(&command[i + 1..])) {
        return false;
    }
    let whole = |c: char| c.is_ascii_alphanumeric() || "_./-".contains(c);
    let known = |word: &str| kept.iter().any(|k| k.split(|c| !whole(c)).any(|w| w == word));
    command.replace(">&", ">").replace("&>", ">").split([';', '|', '&']).all(|part| {
        let word = part.split_whitespace().next().unwrap_or("");
        // Also when a separator stands in quotes: then this looks at more words than there are commands, never at fewer.
        let harmless = match shell {
            ShellKind::Bash => word.chars().all(whole) && !BASH_KEEPS.contains(&word),
            ShellKind::PowerShell => POWERSHELL_LEAVES.contains(&word.to_lowercase().as_str()),
        };
        part.trim().is_empty() || harmless && !known(word)
    })
}

/// A folder as the shell reads it, however it is called.
pub fn go_to(folder: &str) -> String {
    format!("cd '{}'", folder.replace('\'', if cfg!(windows) { "''" } else { "'\\''" }))
}

fn is_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The text with the variables and aliases filled in that it sets itself. The rules of the user are about the commands, and a shell keeps
/// these for as long as it is open. This knows the plain ways to set one.
fn filled_in(shell: ShellKind, text: &str) -> String {
    let (mut vars, mut names) = (HashMap::<String, String>::new(), HashMap::<String, String>::new());
    let mut out = String::new();
    for part in statements(text) {
        let part = fill(part, &vars, &names);
        out.push_str(&part);
        learn(shell, &part, &mut vars, &mut names);
    }
    out
}

/// The commands of a text, each with the sign at its end.
fn statements(text: &str) -> Vec<&str> {
    let (mut all, mut from, mut quote, mut skip) = (vec![], 0, None, false);
    for (i, c) in text.char_indices() {
        match (quote, c) {
            _ if std::mem::take(&mut skip) => {}
            (None | Some('"'), '\\') => skip = true,
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), c) if q == c => quote = None,
            (None, ';' | '\n' | '&' | '|') => {
                all.push(&text[from..=i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    all.push(&text[from..]);
    all
}

fn fill(text: &str, vars: &HashMap<String, String>, names: &HashMap<String, String>) -> String {
    if vars.is_empty() && names.is_empty() {
        return text.into();
    }
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let (name, left) = match after.strip_prefix('{').and_then(|a| a.split_once('}')) {
            // Whatever is done to it: `${X}`, `${X[@]}`, `${X:-a}`.
            Some((inside, left)) => (&inside[..inside.find(|c| !is_name(c)).unwrap_or(inside.len())], left),
            None => {
                let end = if after.starts_with(['@', '*']) { 1 } else { after.find(|c| !is_name(c)).unwrap_or(after.len()) };
                after.split_at(end)
            }
        };
        match vars.get(name) {
            Some(value) => out.push_str(value),
            None => out.push_str(&rest[at..rest.len() - left.len()]),
        }
        rest = left;
        // Something that sets itself again and again must not fill the memory.
        if out.len() > MOST * 4 {
            break;
        }
    }
    out.push_str(rest);
    if names.is_empty() {
        return out;
    }
    // An alias counts wherever it stands. That can only be stricter.
    let word = |w: &str| names.get(w).cloned().unwrap_or_else(|| w.into());
    out.split_inclusive(char::is_whitespace)
        .map(|w| {
            let bare = w.trim_end_matches(|c: char| c.is_whitespace() || ";|&".contains(c));
            word(bare) + &w[bare.len()..]
        })
        .collect()
}

/// A word without its quotes, and how long it is with them.
fn unquoted(text: &str) -> (String, usize) {
    let (mut out, mut quote, mut skip) = (String::new(), None, false);
    for (i, c) in text.char_indices() {
        match (quote, c) {
            _ if std::mem::take(&mut skip) => out.push(c),
            (None | Some('"'), '\\') => skip = true,
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), c) if q == c => quote = None,
            (None, c) if c.is_whitespace() || ";|&".contains(c) => return (out, i),
            _ => out.push(c),
        }
    }
    (out, text.len())
}

fn words(text: &str) -> Vec<String> {
    let mut all = vec![];
    let mut rest = text.trim_start();
    while !rest.is_empty() {
        let (word, len) = unquoted(rest);
        if len == 0 {
            break;
        }
        all.push(word);
        rest = rest[len..].trim_start();
    }
    all
}

fn learn(shell: ShellKind, part: &str, vars: &mut HashMap<String, String>, names: &mut HashMap<String, String>) {
    let all = words(part);
    let first = all.first().map(|w| w.to_lowercase()).unwrap_or_default();
    if matches!(shell, ShellKind::PowerShell) {
        if let Some((name, value)) = part.trim().strip_prefix('$').and_then(|p| p.split_once('=')) {
            let name = name.trim().trim_end_matches('+');
            vars.insert(name.into(), words(value).join(" "));
        }
        if ["set-alias", "sal", "new-alias", "nal"].contains(&first.as_str()) {
            let plain: Vec<_> = all[1..].iter().filter(|w| !w.starts_with('-')).collect();
            if let [name, value, ..] = plain[..] {
                names.insert(name.clone(), value.clone());
            }
        }
        return;
    }
    let is_alias = first == "alias";
    let mut rest = part;
    while let Some(at) = rest.find('=') {
        let before = &rest[..at];
        let adds = before.ends_with('+');
        let before = before.trim_end_matches('+');
        // An alias can have nearly any name.
        let start = before.rfind(|c: char| if is_alias { c.is_whitespace() } else { !is_name(c) }).map_or(0, |i| i + before[i..].chars().next().map_or(1, char::len_utf8));
        let name = &before[start..];
        let after = &rest[at + 1..];
        let (value, len) = match after.strip_prefix('(').and_then(|a| a.split_once(')')) {
            Some((list, _)) => (words(list).join(" "), list.len() + 2),
            None => unquoted(after),
        };
        if !name.is_empty() {
            let to = if is_alias { &mut *names } else { &mut *vars };
            let old = if adds { to.get(name).cloned().unwrap_or_default() } else { String::new() };
            to.insert(name.into(), old + &value);
        }
        rest = &after[len..];
    }
    match (first.as_str(), &all[1.min(all.len())..]) {
        ("printf", [flag, name, value @ ..]) if flag == "-v" => {
            vars.insert(name.clone(), value.join(" "));
        }
        ("set", [flag, values @ ..]) if flag == "--" => {
            for (i, v) in values.iter().enumerate() {
                vars.insert((i + 1).to_string(), v.clone());
            }
            for all in ["@", "*"] {
                vars.insert(all.into(), values.join(" "));
            }
        }
        ("for", [name, word, values @ ..]) if word == "in" => {
            vars.insert(name.clone(), values.join(" "));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ShellKind::{Bash, PowerShell};

    fn all(before: &[&str], new: &str) -> Checked {
        let own = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        checked(Bash, &own(before), &own(&[new])).unwrap()
    }

    #[test]
    fn the_new_line_stands_behind_what_the_shell_remembers() {
        let c = all(&["cd '/x'", "bash"], "ls");
        assert_eq!((c.whole.as_str(), c.line.as_str(), c.also.len()), ("cd '/x'\nbash\nls", "ls", 0));
    }

    #[test]
    fn a_quote_in_an_answer_does_not_hide_what_follows() {
        for open in ["it's me", "x <<E", "a (", "a \\", "' \" ' \""] {
            let c = all(&["prog", open, "bash"], "rm -rf y");
            assert!(c.also.contains(&"bash\nrm -rf y".to_string()), "{open}: {c:?}");
        }
        let many = vec!["it's".to_string(); 20];
        assert!(checked(Bash, &many, &["ls".into()]).is_err());
    }

    #[test]
    fn variables_and_aliases_are_filled_in() {
        for before in [
            &["X=touch"][..], &["X=tou; Y=ch", "X=$X$Y"], &["export X='touch'"], &["X=to", "X+=uch"], &["printf -v X touch"], &["for X in touch; do true; done"],
        ] {
            let c = all(before, "$X m");
            assert!(c.also.iter().any(|t| t.contains("touch m")), "{c:?}");
        }
        for (before, new, is) in [
            ("alias z=touch", "z m", "touch m"), ("alias z='touch -a'", "true && z m", "touch -a m"), ("X=touch", "${X} m", "touch m"),
            ("X=touch", "\"${X:-ls}\" m", "\"touch\" m"), ("set -- touch m", "\"$@\"", "\"touch m\""), ("a=(touch m)", "${a[@]}", "touch m"),
            ("f='touch m'", "eval $f", "eval touch m"),
        ] {
            let c = all(&[before], new);
            assert!(c.also.iter().any(|t| t.ends_with(is)), "{c:?}");
        }
        let own = |s: &str| vec![s.to_string()];
        for (before, new) in [("$x = 'del'", "& $x m"), ("Set-Alias x del", "x m"), ("sal -Name x -Value del", "x m")] {
            let c = checked(PowerShell, &own(before), &own(new)).unwrap();
            assert!(c.also.iter().any(|t| t.ends_with("del m")), "{c:?}");
        }
        // It ends, whatever a text does.
        let doubles = vec!["X=$X$X".to_string(); 60];
        checked(Bash, &[&["X=aaaaaaaa".to_string()][..], &doubles].concat(), &own("$X")).unwrap();
    }

    #[test]
    fn only_what_surely_leaves_nothing_is_forgotten() {
        for c in ["ls -la", "cargo test | tail -5", "git status && git diff", "npm test 2>&1", "cd ../x && make", "echo $HOME; ls > out", "ls &> out", ""] {
            assert!(leaves_nothing(Bash, c, &[]), "{c}");
        }
        for c in [
            "X=1", "X=1 ls", "export X", "ls; X=1", "alias z=ls", "f() { ls; }", "source a.sh", ". a.sh", "read X", "printf -v X a", "set -- a", "true && read X",
            "echo ${X:=a}", "echo $((X=1))", "echo $[X=1]", "> f read X", "for x in a", "eval ls", "exec bash", "ls\nX=1", "echo 'a", "\\read X", "'read' X", "$X a",
            "command read X", "builtin cd", "time read X", "./run.sh &", "cd a && bash &", "jobs -x read X", "fg", "sh -c 'cat a > /proc/$PPID/fd/11'", "! read X", "trap ls DEBUG", "bash <<< a",
        ] {
            assert!(!leaves_nothing(Bash, c, &[]), "{c}");
        }
        // A function that was set before can do anything.
        assert!(!leaves_nothing(Bash, "go a", &["go() { X=$1; }".into()]));
        assert!(leaves_nothing(PowerShell, "git status", &[]) && leaves_nothing(PowerShell, "Get-ChildItem | Select-String a", &[]));
        assert!(!leaves_nothing(PowerShell, "$x = 1", &[]) && !leaves_nothing(PowerShell, "Set-Variable x 1", &[]) && !leaves_nothing(PowerShell, "iex a", &[]));
    }

    #[test]
    fn what_can_do_more_than_it_shows_is_refused() {
        for t in ["a\tb", "\x1b[A", "a\x03", "a\nb", "a\rb", "!rm", "!!", "echo !-2", "^echo^rm^", "!/:s/ls/rm/", "!'a", "!.", "histchars=@^#", &"a".repeat(5000)] {
            assert!(refused(t, true).is_some(), "{t:?}");
        }
        for t in ["yes", "Hello!", "a != b", "! ls", "", "[ ! -f x ]", "größer"] {
            assert_eq!(refused(t, true), None, "{t:?}");
        }
        assert!(refused("a\x1bb", false).is_some() && refused("a\rb", false).is_some());
        assert!(refused("export histchars=@^#", false).is_some());
        assert_eq!(refused("if true; then\n\tls\nfi\n!!", false), None);
    }
}
