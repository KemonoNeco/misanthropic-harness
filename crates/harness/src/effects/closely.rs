//! A closer look at a command, for files that no agent may change, also not with a yes. It finds more than the look for the rules of the
//! user does, since no question follows here that shows the command to someone.

use super::*;
use crate::settings::fold;

/// Ends the name of a variable whose values are known, in the text that is looked at. No command holds this character.
const END: char = '\u{e001}';
/// More commands within one, or deeper ones, are not looked at.
const MOST_INNER: usize = 500;
const DEEPEST: u32 = 50;
/// The most names that the variables of one command stand for.
const MOST_VALUES: usize = 10_000;

/// What a command and those within it may change.
pub(crate) struct Closely {
    pub each: Vec<Written>,
    /// The folders that the command goes to, as `goes_to` gives them.
    pub goes: Vec<Vec<String>>,
    /// Whether nothing was left out for being too much.
    pub all_seen: bool,
}

/// With `bash`, no other shell reads the text itself.
pub(crate) fn closely(text: &str, bash: bool) -> Closely {
    let text = tildes(text);
    let values = Values::of(&text);
    let (mut inner, mut all_seen) = (vec![text.clone()], true);
    // In PowerShell, a backtick is an escape, and a backslash none.
    for escape in if bash { &['\\'][..] } else { &['\\', '`'] } {
        let mut scan = Scan { text: &text, escape: *escape, found: vec![], too_deep: false };
        scan.walk(0, false, 0);
        all_seen &= !scan.too_deep;
        inner.extend(scan.found);
    }
    let mut inner = unique(inner);
    all_seen &= inner.len() <= MOST_INNER;
    inner.truncate(MOST_INNER);
    let mut left = MOST_VALUES;
    let each = inner.into_iter().map(|t| {
        let mut c = written_in(&values.marked(&t), How::Closed { bash });
        all_seen &= values.fill(&mut c.changes, &mut left);
        all_seen &= c.own.as_mut().is_none_or(|own| values.fill(own, &mut left));
        c
    }).collect();
    let drives = |f: String| on_drive(&f).unwrap_or(f);
    let goes = goes_to(&text).into_iter().map(|way| way.into_iter().map(drives).collect()).collect();
    Closely { each, goes, all_seen }
}

/// The text with `~name` of this user as `~`. The folders that Bash calls `~+`, `~-` and `~1` are ones that the command is or was in, so
/// they become `.`.
fn tildes(text: &str) -> String {
    let own = std::env::home_dir().and_then(|h| Some(h.file_name()?.to_str()?.to_string()));
    let login = ["USER", "LOGNAME", "USERNAME"].into_iter().filter_map(|n| std::env::var(n).ok());
    let own: Vec<String> = own.into_iter().chain(login).filter(|n| !n.is_empty()).map(|n| fold(&n)).collect();
    let (mut all, mut from) = (String::with_capacity(text.len()), 0);
    for (at, _) in text.match_indices('~') {
        // As in the short name PROGRA~1.
        let in_word = text[..at].ends_with(|c: char| c.is_alphanumeric() || matches!(c, '/' | '\\' | '.' | '-' | '_' | '~'));
        if at < from || in_word {
            continue;
        }
        let rest = &text[at + 1..];
        let name = &rest[..rest.find(|c: char| !(c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))).unwrap_or(rest.len())];
        let number = name.strip_prefix(['+', '-']).unwrap_or(name);
        let was_in = !name.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
        let put = if was_in { "." } else if own.contains(&fold(name)) { "~" } else { continue };
        all += &text[from..at];
        all += put;
        from = at + 1 + name.len();
    }
    all + &text[from..]
}

/// Looks for commands within double quotes and texts to read, whose program only seems to be the one around them, as in
/// `echo "$(cp a b)"`. Outside quotes, each command is found as one of its own anyway.
struct Scan<'a> {
    text: &'a str,
    escape: char,
    found: Vec<String>,
    too_deep: bool,
}

impl Scan<'_> {
    /// Walks to the bracket that ends this command within another one, or to the end of the text, and says where that is.
    fn walk(&mut self, mut at: usize, inside: bool, depth: u32) -> usize {
        let text = self.text;
        if depth > DEEPEST {
            self.too_deep = true;
            return text.len();
        }
        let (mut quoted, mut open, mut heres) = (false, 0u32, Vec::<(String, bool)>::new());
        while let Some(c) = text[at..].chars().next() {
            let (rest, next) = (&text[at..], at + c.len_utf8());
            if c == self.escape {
                at = next + text[next..].chars().next().map_or(0, char::len_utf8);
                continue;
            }
            if let Some(after) = self.command_at(at, depth, quoted) {
                at = after;
                continue;
            }
            at = next;
            if quoted {
                quoted = c != '"';
                continue;
            }
            match c {
                '"' => quoted = true,
                '\'' => at = text[next..].find('\'').map_or(next, |end| next + end + 1),
                '#' if text[..next - 1].chars().next_back().is_none_or(|b| b.is_whitespace() || matches!(b, ';' | '&' | '|' | '(')) => {
                    at = text[next..].find('\n').map_or(text.len(), |end| next + end);
                }
                '<' if rest.starts_with("<<<") => at += 2,
                '<' if rest.starts_with("<<") => {
                    let name = rest[2..].trim_start_matches('-').trim_start_matches([' ', '\t']);
                    let name = &name[..name.find(|c: char| c.is_whitespace() || ";|&<>)".contains(c)).unwrap_or(name.len())];
                    let bare = name.replace(['\'', '"', '\\'], "");
                    let literal = bare != name;
                    at += 1;
                    // Without its end, or as in `1<<4`, it is none.
                    if !bare.is_empty() && text[at..].lines().skip(1).any(|l| l.trim() == bare) {
                        at = at + text[at..].find(name).unwrap_or(0) + name.len();
                        heres.push((bare, literal));
                    }
                }
                '\n' => {
                    for (name, literal) in std::mem::take(&mut heres) {
                        let mut end = at;
                        for line in text[at..].split_inclusive('\n') {
                            if line.trim() == name {
                                break;
                            }
                            end += line.len();
                        }
                        while !literal && at < end {
                            let step = text[at..].chars().next().map_or(1, char::len_utf8);
                            at = match text[at..].starts_with(self.escape) {
                                true => at + step + text[at + step..].chars().next().map_or(0, char::len_utf8),
                                false => self.command_at(at, depth, true).unwrap_or(at + step),
                            };
                        }
                        at = at.max(end);
                        at += text[at..].split_inclusive('\n').next().map_or(0, |l| l.trim_end_matches('\n').len());
                    }
                }
                '(' => open += 1,
                ')' if open > 0 => open -= 1,
                ')' if inside => return next - 1,
                _ => {}
            }
        }
        text.len()
    }

    /// Looks into a command that begins here with `$(` or a backtick, and says where the text goes on after it. With `keep`, it counts.
    fn command_at(&mut self, at: usize, depth: u32, keep: bool) -> Option<usize> {
        let rest = &self.text[at..];
        if rest.starts_with("$(") && sum(rest).is_none() {
            let end = self.walk(at + 2, true, depth + 1);
            if keep {
                self.found.push(self.text[at + 2..end].into());
            }
            return Some((end + 1).min(self.text.len()));
        }
        if !rest.starts_with('`') || self.escape == '`' {
            return None;
        }
        let (mut end, mut escaped) = (rest.len(), false);
        for (i, c) in rest.char_indices().skip(1) {
            if c == '`' && !escaped {
                end = i;
                break;
            }
            escaped = c == '\\' && !escaped;
        }
        let inner = rest[1..end].replace("\\`", "`");
        let mut scan = Scan { text: &inner, escape: self.escape, found: vec![], too_deep: false };
        scan.walk(0, false, depth + 1);
        self.too_deep |= scan.too_deep;
        self.found.append(&mut scan.found);
        if keep {
            self.found.push(inner);
        }
        Some((at + end + 1).min(self.text.len()))
    }
}

/// What a variable may stand for, and whether that is a folder whose content may be meant too.
type Value = (String, bool);

/// What the variables in a command stand for, as far as the command itself says so, or else those of this program, which it gets.
struct Values(HashMap<String, Vec<Value>>);

fn is_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The name of a variable that a text begins with.
fn name_at(text: &str) -> Option<&str> {
    let name = &text[..text.find(|c| !is_name(c)).unwrap_or(text.len())];
    (!name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit())).then_some(name)
}

/// All words in a text, without quotes and brackets.
fn all_words(text: &str) -> Vec<Value> {
    let words = text.split(|c: char| c.is_whitespace() || "'\"`(){};|&<>,".contains(c));
    words.filter(|w| !w.is_empty()).map(|w| (w.to_string(), true)).collect()
}

/// The word that a text begins with, without its quotes, and how long it is. What a command in it prints is not known, so all words of
/// that command count.
fn value_at(text: &str) -> (Vec<Value>, usize) {
    let (mut word, mut quote, mut open, mut end) = (String::new(), None, 0u32, text.len());
    for (at, c) in text.char_indices() {
        match (quote, c) {
            (Some(q), c) if q == c => quote = None,
            (None, '\'' | '"' | '`') => quote = Some(c),
            (Some(_), _) => word.push(c),
            (None, '(') => open += 1,
            (None, ')') if open > 0 => open -= 1,
            (None, c) if open == 0 && (c.is_whitespace() || ";|&)<>".contains(c)) => {
                end = at;
                break;
            }
            _ => word.push(c),
        }
    }
    let whole = &text[..end];
    (if whole.contains("$(") || whole.contains('`') { all_words(whole) } else { vec![(word, false)] }, end)
}

impl Values {
    fn of(text: &str) -> Values {
        let mut all: HashMap<String, Vec<Value>> = HashMap::new();
        let mut at = 0;
        let mut whole = None;
        while let Some(begins) = text[at..].find(|c: char| c.is_ascii_alphabetic() || c == '_') {
            at += begins;
            let Some(name) = name_at(&text[at..]) else { break };
            let before = text[..at].chars().next_back();
            let after = at + name.len();
            let rest = &text[after..];
            let spaces = rest.trim_start_matches([' ', '\t']);
            at = after;
            if !before.is_none_or(|b| b.is_whitespace() || ";&|({'\"$:`".contains(b)) {
                continue;
            }
            // PowerShell has a `$` before the name, and room around the `=`.
            let is_powershell = matches!(before, Some('$' | ':'));
            let sets = |t: &'_ str| t.strip_prefix("+=").or(t.strip_prefix('=').filter(|r| !r.starts_with(['=', '~']))).map(str::len);
            if let Some(left) = sets(if is_powershell { spaces } else { rest }) {
                let from = &text[text.len() - left..];
                if is_powershell {
                    // It can be put together there, as by `Join-Path a b`.
                    let line = &from[..from.find(['\n', ';']).unwrap_or(from.len())];
                    let (value, long) = value_at(line.trim_start());
                    let more = !line.trim_start()[long..].trim().is_empty();
                    all.entry(name.into()).or_default().extend(if more { all_words(line) } else { value });
                } else {
                    all.entry(name.into()).or_default().extend(value_at(from).0);
                }
            } else if ["for", "foreach", "select"].contains(&name.to_lowercase().as_str()) {
                let rest = spaces.trim_start_matches(['(', ' ', '$']);
                let Some(name) = name_at(rest) else { continue };
                let Some(list) = rest[name.len()..].trim_start().strip_prefix("in").filter(|l| l.starts_with([' ', '\t'])) else { continue };
                let (mut values, mut list) = (vec![], list.trim_start_matches([' ', '\t']));
                while !list.is_empty() && !list.starts_with(['\n', '\r', ';', '&', '|', ')', '<', '>']) {
                    let (some, long) = value_at(list);
                    values.extend(some.into_iter().flat_map(|(w, holds)| w.split(',').map(|w| (w.to_string(), holds)).collect::<Vec<_>>()));
                    list = list[long..].trim_start_matches([' ', '\t']);
                }
                all.entry(name.into()).or_default().extend(values);
            } else if matches!(name, "read" | "mapfile" | "readarray") || (name == "printf" && spaces.starts_with("-v")) {
                // What it gets can be any word that stands somewhere.
                let line = &rest[..rest.find(['\n', ';', '|', '&', '<', ')']).unwrap_or(rest.len())];
                let words = whole.get_or_insert_with(|| all_words(text));
                let names = line.split_whitespace().filter_map(|w| name_at(w).filter(|n| n.len() == w.len()));
                names.for_each(|n| all.entry(n.into()).or_default().extend(words.iter().cloned()));
            }
        }
        for folder in ["PWD", "OLDPWD"] {
            all.entry(folder.into()).or_insert_with(|| vec![(".".into(), false)]);
        }
        Values(all)
    }

    /// The values of a variable, which has any letter case in PowerShell and cmd.
    fn get(&self, name: &str) -> Vec<Value> {
        if let Some(all) = self.0.get(name) {
            return all.clone();
        }
        let same: Vec<Value> = self.0.iter().filter(|(n, _)| n.eq_ignore_ascii_case(name)).flat_map(|(_, all)| all.iter().cloned()).collect();
        if !same.is_empty() {
            return same;
        }
        // Only a path is of interest here.
        std::env::var(name).ok().filter(|v| Path::new(v).is_absolute()).map(|v| (v, false)).into_iter().collect()
    }

    /// The text with each variable of known value in one form, such as `${D%/}` and `%D%` as `$D` with a mark behind it.
    fn marked(&self, text: &str) -> String {
        let (mut all, mut rest) = (String::with_capacity(text.len()), text);
        while let Some(at) = rest.find(['$', '%']) {
            all += &rest[..at];
            rest = &rest[at..];
            let known = variable(rest).filter(|(name, _)| home_at(rest).is_none() && !self.get(name).is_empty());
            match known {
                Some((name, long)) => {
                    all += &format!("${name}{END}");
                    rest = &rest[long..];
                }
                None => {
                    all += &rest[..1];
                    rest = &rest[1..];
                }
            }
        }
        all + rest
    }

    /// What a word may stand for once its variables have their values.
    fn filled(&self, word: &str, left: &mut usize) -> Option<Vec<Value>> {
        let (mut open, mut done) = (vec![(word.to_string(), false, 0)], vec![]);
        while let Some((word, holds, deep)) = open.pop() {
            *left = left.checked_sub(1)?;
            let found = word.match_indices('$').find_map(|(at, _)| {
                let name = name_at(&word[at + 1..])?;
                word[at + 1 + name.len()..].starts_with(END).then_some((at, name.to_string()))
            });
            let Some((at, name)) = found else {
                done.push((word, holds));
                continue;
            };
            // One that is made from itself has no end.
            if deep == 8 {
                continue;
            }
            for (value, more) in self.get(&name) {
                let value = self.marked(&value);
                open.push((format!("{}{value}{}", &word[..at], &word[at + 1 + name.len() + END.len_utf8()..]), holds || more, deep + 1));
            }
        }
        Some(done)
    }

    /// Adds what the names of files stand for, by variables and by shares of this computer. Says whether that was not too much.
    fn fill(&self, c: &mut Changes, left: &mut usize) -> bool {
        let mut more = vec![];
        for file in unique(c.files.iter().chain(&c.doubt).cloned().collect()) {
            if file.contains(END) {
                let Some(all) = self.filled(&file, left) else { return false };
                more.extend(all.into_iter().map(|(name, holds)| (file.clone(), name, holds)));
            } else {
                more.push((file.clone(), file, false));
            }
        }
        for (from, name, holds) in more {
            let there = on_drive(&name);
            for name in there.into_iter().chain((from != name).then_some(name)) {
                if c.doubt.contains(&from) {
                    c.doubt.push(name.clone());
                }
                if holds || c.moved.contains(&from) {
                    c.moved.insert(name.clone());
                }
                if let Some(names) = c.finds.get(&from).cloned() {
                    c.finds.entry(name.clone()).or_default().extend(names);
                }
                c.wild.insert(name.clone());
                c.files.push(name);
            }
        }
        true
    }
}

/// The name of the variable that a text begins with, as Bash, PowerShell and cmd write it, and how long all of it is.
fn variable(text: &str) -> Option<(&str, usize)> {
    if let Some(rest) = text.strip_prefix('%') {
        let name = name_at(rest)?;
        return rest[name.len()..].starts_with('%').then_some((name, name.len() + 2));
    }
    let rest = text.strip_prefix('$')?;
    let open = usize::from(rest.starts_with('{'));
    let env = if rest[open..].get(..4).is_some_and(|e| e.eq_ignore_ascii_case("env:")) { 4 } else { 0 };
    let name = name_at(&rest[open + env..])?;
    let long = 1 + open + env + name.len();
    if open == 0 {
        return Some((name, long));
    }
    // What stands behind the name there, as in `${D%/}`, changes little.
    let end = text[long..].find('}')?;
    (!text[long..long + end].contains(['$', '`', '\n'])).then_some((name, long + end + 1))
}

/// The usual name of a file on a drive of this computer that is named as Windows names those of others, or devices, such as
/// `\\localhost\c$\a`.
fn on_drive(path: &str) -> Option<String> {
    if !cfg!(windows) {
        return None;
    }
    let path = path.replace('\\', "/");
    let rest = path.strip_prefix("//")?;
    let is_drive = |t: &str| t.as_bytes().get(1) == Some(&b':') && t.as_bytes()[0].is_ascii_alphabetic();
    let device = rest.strip_prefix("?/").or(rest.strip_prefix("./"));
    if let Some(rest) = device.filter(|r| is_drive(r)) {
        return Some(rest.into());
    }
    let rest = match device {
        Some(d) => d.get(..4).filter(|u| u.eq_ignore_ascii_case("unc/")).map(|_| &d[4..])?,
        None => rest,
    };
    let (host, rest) = rest.split_once('/')?;
    let (share, rest) = rest.split_once('/').unwrap_or((rest, ""));
    if let Some(drive) = share.strip_suffix('$').filter(|d| d.len() == 1 && d.as_bytes()[0].is_ascii_alphabetic()) {
        return Some(format!("{drive}:/{rest}"));
    }
    let here = is_here(&host.to_lowercase()) || std::env::var("COMPUTERNAME").is_ok_and(|n| n.eq_ignore_ascii_case(host));
    // A share mostly has the name of its folder, as `Users` does.
    let home = std::env::home_dir()?;
    let drive = home.to_str().filter(|h| here && is_drive(h))?[..2].to_string();
    Some(format!("{drive}/{share}/{rest}"))
}

/// Without the options of cmd and its commands, such as the `/c` in `cmd /c del a`, which Git Bash would take for a drive.
pub(super) fn without_switches(words: &mut Vec<Token>) {
    const OF_CMD: &[&str] = &["del", "erase", "rd", "rmdir", "copy", "move", "ren", "rename", "xcopy", "robocopy", "mklink", "dir", "type", "start", "call"];
    let name = |t: &Token| program(&t.text).to_lowercase();
    let switch = |t: &Token| !t.file && t.text.strip_prefix('/').is_some_and(|o| o.len() == 1 && o.as_bytes()[0].is_ascii_alphabetic());
    let Some(cmd) = words.iter().position(|t| !t.file && name(t) == "cmd") else { return };
    // `cmd //c` is how Git Bash hands it on.
    let begins = |t: &Token| switch(t) || (t.text.starts_with("//") && t.text.len() == 3);
    let end = cmd + 1 + words[cmd + 1..].iter().take_while(|t| begins(t)).count();
    let all = words.get(end).is_some_and(|t| OF_CMD.contains(&name(t).as_str()));
    let mut at = 0;
    words.retain(|t| {
        at += 1;
        let is_begin = at - 1 > cmd && at - 1 < end;
        !(is_begin || (all && at > end && switch(t)))
    });
}

/// Programs that change the files that they are given, and no others.
const ONLY_THESE: &[&str] = &[
    "chmod", "chown", "chgrp", "rm", "rmdir", "unlink", "mv", "cp", "sed", "touch", "truncate", "gzip", "gunzip", "bzip2", "xz", "zstd", "dos2unix", "unix2dos", "strip",
    "rustfmt", "gofmt", "clang-format", "black", "prettier",
];

/// For a find that hands what it finds on or deletes it: the folders where it looks, by their number among its words, and the names that
/// it looks for. `None` if it may find others.
pub(super) fn sought(words: &[String]) -> Option<(std::ops::Range<usize>, Vec<String>)> {
    let find = words.iter().position(|w| program(w) == "find")?;
    let is_test = |w: &String| w.starts_with(['-', '(', ')', '!']);
    let from = find + 1;
    let to = from + words[from..].iter().position(is_test)?;
    // Only what stands before it says for which files something is done.
    let acts = |w: &String| ["-exec", "-ok", "-delete", "-fprint", "-fls"].iter().any(|a| w.starts_with(a));
    let is_or = |w: &String| matches!(w.as_str(), "-o" | "-or");
    let (tests, act) = words[to..].split_at(words[to..].iter().position(acts)?);
    if from == to || tests.iter().any(|w| matches!(w.as_str(), "!" | "-not" | ",") || w.contains(['$', '`'])) || act.iter().any(|w| is_or(w) || w == ",") {
        return None;
    }
    // A program that runs others could change anything, and so could one that gets another path made from the name.
    let runs = act.windows(2).filter(|w| w[0].starts_with("-exec") || w[0].starts_with("-ok"));
    if runs.into_iter().any(|w| !ONLY_THESE.contains(&program(&w[1]))) || act.iter().any(|w| w.contains(['*', '\u{fffc}']) && w.contains(['/', '\\', ' '])) {
        return None;
    }
    // Without brackets, only the last of several ways to be found leads to what is done.
    let last = tests.iter().rposition(is_or).filter(|_| !tests.iter().any(|w| w.ends_with('('))).map_or(0, |at| at + 1);
    let mut names = vec![];
    // Each way has to go by a name.
    for way in tests[last..].split(is_or) {
        names.push(way.windows(2).find(|w| matches!(w[0].as_str(), "-name" | "-iname")).map(|w| w[1].clone())?);
    }
    Some((from..to, names))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inner(text: &str) -> Vec<String> {
        let mut scan = Scan { text, escape: '\\', found: vec![], too_deep: false };
        scan.walk(0, false, 0);
        scan.found
    }

    #[test]
    fn commands_in_quotes_and_texts_are_found_and_others_are_not() {
        assert_eq!(inner("echo \"$(cp a b)\""), ["cp a b"]);
        assert_eq!(inner("echo \"a `cp a b` $(cp \"c d\" e)\""), ["cp a b", "cp \"c d\" e"]);
        assert_eq!(inner("echo \"$(echo \"$(rm a)\")\""), ["rm a", "echo \"$(rm a)\""]);
        assert_eq!(inner("cat <<E\nit's $(rm a)\nE\necho \"$(rm b)\""), ["rm a", "rm b"]);
        assert_eq!(inner("# don't\necho \"$(rm a)\""), ["rm a"]);
        for none in ["echo '$(rm a)'", "echo \"\\$(rm a)\"", "echo \"$((1 + 2))\"", "cat <<'E'\n$(rm a)\nE\n", "git commit -m \"Use \\`rm\\`\"", "rm a"] {
            assert!(inner(none).is_empty(), "{none}: {:?}", inner(none));
        }
        // A message holds brackets and quotes as people write them.
        let message = "git commit -m \"$(cat <<'EOF'\nDon't:\n1) rm a\nEOF\n)\" && ls";
        assert_eq!(inner(message), ["cat <<'EOF'\nDon't:\n1) rm a\nEOF\n"]);
        let deep = "\"$(".repeat(100_000);
        let mut scan = Scan { text: &deep, escape: '\\', found: vec![], too_deep: false };
        scan.walk(0, false, 0);
        assert!(scan.too_deep);
    }

    #[test]
    fn a_variable_stands_for_what_the_command_gives_it() {
        let filled = |command: &str, word: &str| {
            let v = Values::of(command);
            let mut all: Vec<String> = v.filled(&v.marked(word), &mut 1000).unwrap().into_iter().map(|(w, _)| w).collect();
            all.sort();
            all
        };
        for (command, word) in [
            ("D=/a/b; x", "$D/c"), ("export D='/a/b'", "${D}/c"), ("D=/a/b/", "${D%/}c"), ("E=/a; D=$E/b", "$D/c"), ("$D = '/a/b'; x", "$D/c"),
            ("set D=/a/b& x", "%D%/c"), ("$env:D='/a/b'", "$env:D/c"), ("$d='/a/b'", "$D/c"),
        ] {
            assert_eq!(filled(command, word), ["/a/b/c"], "{command}");
        }
        assert_eq!(filled("for f in /a '/b c'; do x; done", "$f"), ["/a", "/b c"]);
        assert_eq!(filled("foreach ($f in /a,/b) { x }", "$f"), ["/a", "/b"]);
        assert_eq!(filled("D=$(realpath /a)", "$D/c"), ["$/c", "/a/c", "realpath/c"]);
        assert!(filled("echo /a | while read f; do x; done", "$f").contains(&"/a".into()));
        // One that nothing is said about stays, and one that is made from itself comes to an end.
        assert_eq!(filled("ls", "$NOT_SET_ANYWHERE/c"), ["$NOT_SET_ANYWHERE/c"]);
        assert!(filled("D=$D/x", "$D/c").is_empty());
    }

    #[test]
    fn the_home_folder_is_known_by_the_name_of_its_user() {
        let own = std::env::home_dir().unwrap().file_name().unwrap().to_str().unwrap().to_string();
        assert_eq!(tildes(&format!("rm ~{own}/a ~/b ~+/c ~-/d PROGRA~1")), "rm ~/a ~/b ./c ./d PROGRA~1");
        assert_eq!(tildes(&format!("rm ~{own}x/a")), format!("rm ~{own}x/a"));
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_is_known_by_its_share() {
        for path in [r"\\localhost\c$\a\b", "//127.0.0.1/c$/a/b", r"\\?\c:\a\b", r"\\.\c:\a\b", r"\\?\UNC\localhost\c$\a\b"] {
            assert_eq!(on_drive(path).as_deref(), Some("c:/a/b"), "{path}");
        }
        assert!(on_drive(r"\\localhost\Users\me").unwrap().ends_with(":/Users/me"));
        assert_eq!((on_drive("c:/a"), on_drive("/a"), on_drive("//server/data/a")), (None, None, None));
    }

    #[test]
    fn a_find_only_counts_for_the_names_that_it_looks_for() {
        let names = |c: &str| sought(&c.split(' ').map(String::from).collect::<Vec<_>>());
        assert_eq!(names("find . -name *.sh -exec chmod +x * ;"), Some((1..2, vec!["*.sh".into()])));
        assert_eq!(names("sudo find a b ( -name *.a -o -iname *.b ) -type f -delete"), Some((2..4, vec!["*.a".into(), "*.b".into()])));
        assert_eq!(names("find . -path ./x -prune -o -name *.a -exec rm * +"), Some((1..2, vec!["*.a".into()])));
        for any in [
            "find . -name *.a -exec sh -c x ;", "find . -name *.a -exec rm */../b ;", "find . -name *.a -exec chmod 1 * ; -o -name *.b -delete",
            "find . -exec rm * ;", "find . -delete -name *.a", "find . ! -name *.a -delete", "find . -name *.a -o -type f -delete", "find -name *.a -delete", "find . -name $X -delete",
        ] {
            assert_eq!(names(any), None, "{any}");
        }
    }
}
