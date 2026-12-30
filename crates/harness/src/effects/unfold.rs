//! What a command says once its shell has put the words together: lists in braces, the quotes `$'...'`, and texts that are joined with a
//! `+` in PowerShell. Each way to read it is a text of its own, since a script in quotes is read by another shell than the text around it.

/// The most bytes that lists in braces are looked at with, over and over. Those of a person take far less.
const MOST: usize = 2_000_000;
/// The most names that a range such as `{1..9}` stands for one by one. Longer ones become a `*`.
const MOST_IN_RANGE: u32 = 100;

/// All of these texts, and whether nothing was too much. The first is the usual way to read it.
pub(super) fn unfolded(text: &str, bash: bool) -> (Vec<String>, bool) {
    let mut all = vec![dollar_quotes(text, true)];
    let add = |all: &mut Vec<String>, t: String| if !all.contains(&t) { all.push(t) };
    if !bash {
        add(&mut all, text.into());
    }
    let within = dollar_quotes(&all[0], false);
    add(&mut all, within);
    let mut left = MOST;
    for t in all.clone() {
        for aware in [true, false] {
            let Some(t) = lists(&t, aware, &mut left) else { return (all, false) };
            add(&mut all, t);
        }
    }
    for t in all.clone() {
        add(&mut all, joined(&t));
    }
    (all, true)
}

/// Whether a `#` here begins a comment.
fn is_comment(before: &str) -> bool {
    before.chars().next_back().is_none_or(|b| b.is_whitespace() || matches!(b, ';' | '&' | '|' | '('))
}

/// Follows the quotes of Bash through a text.
#[derive(Default)]
struct Quotes(Option<char>);

impl Quotes {
    /// How much of the text belongs together from here on: a character, one with its backslash, or a whole comment.
    fn step(&mut self, text: &str, at: usize) -> usize {
        let mut chars = text[at..].chars();
        let c = chars.next().map_or(0, char::len_utf8);
        match (self.0, &text[at..at + c]) {
            (Some('\''), "'") | (Some('"'), "\"") => self.0 = None,
            (Some('\''), _) => {}
            (_, "\\") => return c + chars.next().map_or(0, char::len_utf8),
            (None, "'") => self.0 = Some('\''),
            (None, "\"") => self.0 = Some('"'),
            (None, "#") if is_comment(&text[..at]) => return text[at..].find('\n').unwrap_or(text.len() - at),
            _ => {}
        }
        c
    }
}

/// The text with `$'...'` and `$"..."` as plain quotes. With `aware`, only where the shell reads them as such, or else also within a
/// script in quotes.
fn dollar_quotes(text: &str, aware: bool) -> String {
    let (mut all, mut at, mut quotes, mut ends) = (String::with_capacity(text.len()), 0, Quotes::default(), true);
    while at < text.len() {
        let rest = &text[at..];
        let free = !aware || quotes.0.is_none();
        if free && ends && rest.starts_with("$'") {
            if let Some((inside, long)) = escaped(&rest[2..]) {
                all += &format!("'{}'", inside.replace('\'', "'\\''"));
                at += 2 + long;
                continue;
            }
            ends = false;
        }
        if free && rest.starts_with("$\"") {
            at += 1;
            continue;
        }
        let long = if aware { quotes.step(text, at) } else { rest.chars().next().map_or(1, char::len_utf8) };
        all += &rest[..long];
        at += long;
    }
    all
}

/// What a text in `$'...'` stands for, and how long it is with its end.
fn escaped(text: &str) -> Option<(String, usize)> {
    let mut found = Vec::new();
    let mut at = 0;
    loop {
        let c = text[at..].chars().next()?;
        at += c.len_utf8();
        if c == '\'' {
            return Some((String::from_utf8_lossy(&found).into_owned(), at));
        }
        if c != '\\' {
            found.extend(c.encode_utf8(&mut [0; 4]).bytes());
            continue;
        }
        let c = text[at..].chars().next()?;
        at += c.len_utf8();
        let here = at;
        let mut number = |from: usize, most: usize, base: u32| {
            let long = text[from..].bytes().take(most).take_while(|b| (*b as char).is_digit(base)).count();
            at = from + long;
            u32::from_str_radix(&text[from..from + long], base).ok()
        };
        match c {
            'x' => found.extend(number(here, 2, 16).map(|n| n as u8)),
            '0'..='7' => found.extend(number(here - 1, 3, 8).map(|n| n as u8)),
            'u' | 'U' => {
                let c = number(here, if c == 'u' { 4 } else { 8 }, 16).and_then(char::from_u32);
                found.extend(c.into_iter().flat_map(|c| c.to_string().into_bytes()));
            }
            'n' => found.push(b'\n'),
            't' => found.push(b'\t'),
            'r' => found.push(b'\r'),
            // No path has one of these.
            'a' | 'b' | 'e' | 'E' | 'f' | 'v' => found.push(b' '),
            '\\' | '\'' | '"' | '?' => found.push(c as u8),
            _ => found.extend(format!("\\{c}").bytes()),
        }
    }
}

/// The text with each word that has a list in braces, such as `a/{b,c}`, as all the words that it stands for. Without `aware`, quotes
/// count as the end of a word, for a script in them. `None` if that is too much.
fn lists(text: &str, aware: bool, left: &mut usize) -> Option<String> {
    if !text.contains('{') {
        return Some(text.into());
    }
    let (mut all, mut at, mut from, mut quotes) = (String::with_capacity(text.len()), 0, 0, Quotes::default());
    while at < text.len() {
        let c = text[at..].chars().next().unwrap_or(' ');
        let ends = c.is_whitespace() || ";|&<>()".contains(c) || (!aware && "'\"`".contains(c));
        if ends && quotes.0.is_none() {
            all += &words(&text[from..at], aware, left)?;
            all.push(c);
            at += c.len_utf8();
            from = at;
            continue;
        }
        at += if aware { quotes.step(text, at) } else { c.len_utf8() };
    }
    Some(all + &words(&text[from..], aware, left)?)
}

/// The words that one stands for, with spaces between them.
fn words(word: &str, aware: bool, left: &mut usize) -> Option<String> {
    if !word.contains('{') || !word.contains('}') {
        return Some(word.into());
    }
    let (mut open, mut done) = (vec![(word.to_string(), 0)], vec![]);
    while let Some((word, from)) = open.pop() {
        *left = left.checked_sub(word.len() + 1)?;
        match list_at(&word, from, aware, left)? {
            Some((begin, end, items)) => {
                // Those in the first part are done, and an item can hold a list itself.
                open.extend(items.into_iter().rev().map(|item| (format!("{}{item}{}", &word[..begin], &word[end..]), begin)));
            }
            None => done.push(word),
        }
    }
    Some(done.join(" "))
}

/// The first list in braces from here on: where it begins and ends, and its items. The outer `None` says that it is too much.
#[allow(clippy::type_complexity)]
fn list_at(word: &str, from: usize, aware: bool, left: &mut usize) -> Option<Option<(usize, usize, Vec<String>)>> {
    let mut quotes = Quotes::default();
    let mut at = from;
    while at < word.len() {
        let long = |quotes: &mut Quotes, at: usize| if aware { quotes.step(word, at) } else { word[at..].chars().next().map_or(1, char::len_utf8) };
        if !(quotes.0.is_none() && word[at..].starts_with('{') && !word[..at].ends_with('$')) {
            at += long(&mut quotes, at);
            continue;
        }
        let (mut to, mut deep, mut cuts, mut inner) = (at + 1, 1, vec![at], Quotes::default());
        while to < word.len() && deep > 0 {
            if inner.0.is_none() {
                match word.as_bytes()[to] {
                    b'{' => deep += 1,
                    b'}' => deep -= 1,
                    b',' if deep == 1 => cuts.push(to),
                    _ => {}
                }
            }
            to += long(&mut inner, to);
        }
        *left = left.checked_sub(to - at)?;
        if deep == 0 {
            let inside = &word[at + 1..to - 1];
            let items = if cuts.len() > 1 {
                cuts.push(to - 1);
                cuts.windows(2).map(|w| word[w[0] + 1..w[1]].to_string()).collect()
            } else {
                range(inside)
            };
            if !items.is_empty() {
                return Some(Some((at, to, items)));
            }
        }
        at += 1;
    }
    Some(None)
}

/// What a range such as `1..3` or `a..c` stands for. None if it is no range.
fn range(text: &str) -> Vec<String> {
    let mut ends = text.split("..");
    let (Some(a), Some(b)) = (ends.next(), ends.next()) else { return vec![] };
    let letter = |t: &str| t.chars().next().filter(|c| t.len() == 1 && c.is_ascii_alphabetic());
    if let (Some(a), Some(b)) = (letter(a), letter(b)) {
        return (a.min(b)..=a.max(b)).filter(char::is_ascii_alphabetic).map(String::from).collect();
    }
    let (Ok(from), Ok(to)) = (a.parse::<i64>(), b.parse::<i64>()) else { return vec![] };
    let (from, to) = (from.min(to), from.max(to));
    if to.abs_diff(from) >= u64::from(MOST_IN_RANGE) {
        return vec!["*".into()];
    }
    // With a zero in front, all are as long as the longest.
    let zeros = [a, b].iter().any(|n| n.len() > 1 && n.trim_start_matches('-').starts_with('0'));
    let long = if zeros { a.len().max(b.len()) } else { 0 };
    (from..=to).map(|n| format!("{n:0long$}")).collect()
}

/// The text without each `+` that joins a text in quotes to another one or to a variable, as in `'a' + 'b'` and `$a + 'b'`.
fn joined(text: &str) -> String {
    let (mut all, mut from) = (String::with_capacity(text.len()), 0);
    for (at, _) in text.match_indices('+') {
        if at < from {
            continue;
        }
        let (before, after) = (text[from..at].trim_end(), text[at + 1..].trim_start());
        let quote = ['\'', '"'];
        let last = before.rsplit(|c: char| c.is_whitespace() || "(=,;{".contains(c)).next().unwrap_or("");
        let joins = (before.ends_with(quote) && after.starts_with(['\'', '"', '$'])) || (last.starts_with('$') && after.starts_with(quote));
        // What was joined before stands at the end of `all`.
        let goes_on = before.is_empty() && from > 0 && after.starts_with(['\'', '"', '$']);
        if joins || goes_on {
            all += before;
            from = text.len() - after.len();
        }
    }
    all + &text[from..]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(text: &str, aware: bool) -> String {
        lists(text, aware, &mut 10_000).unwrap()
    }

    #[test]
    fn lists_in_braces_become_words() {
        for (text, all) in [
            ("tee a/{b,c}/d", "tee a/b/d a/c/d"), ("x {a,b{c,d}}e", "x ae bce bde"), ("{a,b}{1..3}", "a1 a2 a3 b1 b2 b3"), ("a{08..10}", "a08 a09 a10"), ("a{1..900}", "a*"),
            ("x \"a b\"/{c,'d e'}", "x \"a b\"/c \"a b\"/'d e'"), ("{x}{a,b}", "{x}a {x}b"), ("a{,.bak}", "a a.bak"),
        ] {
            assert_eq!(one(text, true), all, "{text}");
        }
        for same in ["echo '{a,b}'", "echo \"{a,b}\"", "{ a, b; }", "echo ${X:-a,b}", "echo {a}", "echo \\{a,b}", "find . -exec rm {} +", "# {a,b}"] {
            assert_eq!(one(same, true), same);
        }
        assert_eq!(one("sh -c 'tee a/{b,c}'", false), "sh -c 'tee a/b a/c'");
        assert_eq!(one("echo '{\"a\":1,\"b\":2}'", false), "echo '{\"a\":1,\"b\":2}'");
        assert!(lists(&"{a,b}".repeat(100), true, &mut 100_000).is_none() && lists(&"{".repeat(100_000), true, &mut 1000).is_some());
    }

    #[test]
    fn quotes_with_a_dollar_are_read_as_bash_does() {
        assert_eq!(dollar_quotes(r"echo $'a\x2fb\057c\u002fd' $'it\'s' $'\q'", true), r"echo 'a/b/c/d' 'it'\''s' '\q'");
        assert_eq!(dollar_quotes("grep 'a$' b 'c' $\"d\"", true), "grep 'a$' b 'c' \"d\"");
        assert_eq!(dollar_quotes("sh -c \"x $'a'\"", true), "sh -c \"x $'a'\"");
        assert_eq!(dollar_quotes("sh -c \"x $'a'\"", false), "sh -c \"x 'a'\"");
        assert_eq!(dollar_quotes("# don't\nx $'a'", true), "# don't\nx 'a'");
        assert_eq!(dollar_quotes("x $'a", true), "x $'a");
    }

    #[test]
    fn a_plus_joins_texts() {
        assert_eq!(joined("x ('a' + 'b' + $c) 'd'"), "x ('a''b'$c) 'd'");
        assert_eq!(joined("$a = $b + '/c'"), "$a = $b'/c'");
        for same in ["$a += 'b'", "date +'%s'", "echo 1 + 2", "g++ 'a'"] {
            assert_eq!(joined(same), same);
        }
    }
}
