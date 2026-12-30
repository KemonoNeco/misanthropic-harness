//! Finds text that is clearly a key or password, by its known form. It can't find private facts in general (A7).

use aho_corasick::{AhoCorasick, MatchKind};

const PREFIXES: &[&str] = &[
    "sk-", "sk_live_", "rk_live_", "whsec_", "ghp_", "gho_", "ghs_", "ghu_", "ghr_", "github_pat_", "glpat-", "xoxb-",
    "xoxp-", "xoxa-", "xoxc-", "xoxd-", "xoxe-", "xoxr-", "xapp-", "hf_", "gsk_", "xai-", "pplx-", "nvapi-", "r8_", "AIza",
    "GOCSPX-", "npm_", "pypi-", "rubygems_", "dckr_pat_", "dop_v1_", "glsa_", "shpat_", "lin_api_", "ntn_", "ATATT3",
    "tskey-", "AGE-SECRET-KEY-1",
];

pub fn has_secret(text: &str) -> bool {
    holds_secret(text) || unescaped(text).is_some_and(|t| holds_secret(&t))
}

/// The text with escapes resolved, if there are any: `%3D`, `\x3d` and `\u003d` become `=`, `\/` becomes `/`, and `\n`
/// a space, as does PowerShell's `` `n ``. Without this an escape would seem to belong to the word after it.
pub fn unescaped(text: &str) -> Option<String> {
    if !text.contains(['%', '\\', '`']) {
        return None;
    }
    let number = |from: usize, len: usize| {
        let digits = text.get(from..from + len).filter(|d| d.bytes().all(|b| b.is_ascii_hexdigit()))?;
        u32::from_str_radix(digits, 16).ok()
    };
    let (bytes, mut all, mut at) = (text.as_bytes(), Vec::with_capacity(text.len()), 0);
    while at < bytes.len() {
        let (code, len) = match (bytes[at], bytes.get(at + 1)) {
            (b'%', _) => (number(at + 1, 2), 3),
            (b'\\', Some(b'x')) => (number(at + 2, 2), 4),
            (b'\\', Some(b'u')) => (number(at + 2, 4), 6),
            (b'\\' | b'`', Some(b'n' | b'r' | b't' | b'b' | b'f')) => (Some(' '.into()), 2),
            (b'\\', Some(b'/')) => (Some('/'.into()), 2),
            _ => (None, 1),
        };
        match code {
            // Letters outside ASCII come as several of these.
            Some(byte @ ..=0xff) if len < 6 => all.push(byte as u8),
            Some(c) => all.extend(char::from_u32(c).unwrap_or(' ').to_string().bytes()),
            None => all.push(bytes[at]),
        }
        at += if code.is_some() { len } else { 1 };
    }
    Some(String::from_utf8_lossy(&all).into_owned())
}

fn holds_secret(text: &str) -> bool {
    if ["PRIVATE KEY-----", "PRIVATE KEY BLOCK-----"].iter().any(|end| text.contains(end)) {
        return true;
    }
    keys(text).next().is_some()
}

/// The words of a text that have the known form of a key.
pub(crate) fn keys(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(in_word(c) || matches!(c, '.' | ':'))).flat_map(|run| {
        let whole = if run.contains(['.', ':']) { of_parts(run) } else { vec![] };
        // It can also stand right behind a short option, as in `-ughp_...`.
        let behind = |w: &'_ str| w.strip_prefix('-').and_then(|r| r.char_indices().nth(1)).map_or(w.len(), |(at, _)| at + 1);
        let word = move |w| if is_key(w) { Some(w) } else { Some(&w[behind(w)..]).filter(|w| is_key(w)) };
        run.split(['.', ':']).filter_map(word).chain(whole)
    })
}

fn in_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn has_digit(text: &str) -> bool {
    text.contains(|c: char| c.is_ascii_digit())
}

pub(crate) fn is_key(word: &str) -> bool {
    // Most words of a text end here, which keeps the look at a long one short.
    if word.len() < 20 {
        return false;
    }
    let long = |p: &&str| word.strip_prefix(*p).is_some_and(|r| r.len() >= 20 && has_digit(r));
    let aws = word.len() == 20 && (word.starts_with("AKIA") || word.starts_with("ASIA"));
    PREFIXES.iter().any(long) || (aws && word.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
}

/// Whether a word can be the start or the end of a key, as far as its form says. Names and words of a language seldom have digits
/// among their letters, and keys nearly always do.
pub(crate) fn can_be_part(word: &str) -> bool {
    let of_key = |w: &str| w.len() >= 8 && has_digit(w) && w.contains(|c: char| c.is_ascii_alphabetic());
    word.split(|c| !in_word(c)).any(|w| of_key(w) || PREFIXES.iter().any(|p| w.len() >= 8 && w.starts_with(p)))
}

/// The keys in a run of words with dots and colons between them that are made of several of these words.
fn of_parts(run: &str) -> Vec<&str> {
    let mut found = vec![];
    for (at, _) in run.match_indices(':') {
        // A Telegram bot: its number, and 35 characters. In an address, `bot` stands before the number.
        let secret = run[at + 1..].split(['.', ':']).next().unwrap_or("");
        let before = run[..at].rsplit(['.', ':']).next().unwrap_or("");
        let id = before.strip_prefix("bot").unwrap_or(before);
        if (8..=10).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit()) && secret.len() == 35 && has_digit(secret) {
            found.push(&run[at - id.len()..at + 1 + secret.len()]);
        }
    }
    let mut at = 0;
    for piece in run.split(':') {
        let words: Vec<&str> = piece.split('.').collect();
        let mut start = at;
        for (i, word) in words.iter().enumerate() {
            let next = |n: usize| words.get(i + n).copied().unwrap_or("");
            let (second, third) = (next(1), next(2));
            // What a server signed, such as a JSON web token. Without a signature it opens nothing.
            let token = word.starts_with("eyJ") && second.starts_with("eyJ") && third.len() >= 20;
            let sendgrid = *word == "SG" && second.len() >= 20 && third.len() >= 20;
            let discord = word.starts_with(['M', 'N', 'O']) && (23..=28).contains(&word.len()) && second.len() == 6
                && (27..=38).contains(&third.len()) && has_digit(third) && third.contains(|c: char| c.is_ascii_uppercase());
            // Google's keys for an hour, and those of Vault.
            let pair = matches!(*word, "ya29" | "hvs" | "hvb") && second.len() >= 20 && has_digit(second);
            let parts = if token || sendgrid || discord { 3 } else if pair { 2 } else { 0 };
            if parts > 0 {
                let len = words[i..i + parts].iter().map(|w| w.len()).sum::<usize>() + parts - 1;
                found.push(&run[start..start + len]);
            }
            start += word.len() + 1;
        }
        at += piece.len() + 1;
    }
    found
}

/// What stands in saved files where a key was whose name nobody knows.
pub(crate) const LEFT_OUT: &str = "[hidden: a key that is not saved]";

/// The text without anything that has the known form of a key. If one can only be read once escapes are resolved, they are
/// resolved in the whole text.
pub(crate) fn without_keys(mut text: String) -> String {
    // An escape can stand for the start of another one.
    for _ in 0..4 {
        if !has_secret(&text) {
            return text;
        }
        text = replaced(text);
        match unescaped(&text) {
            Some(plain) if has_secret(&text) => text = plain,
            _ => {}
        }
    }
    if has_secret(&text) { LEFT_OUT.into() } else { text }
}

/// How many blocks with private keys, and how many bytes of keys, are looked for in one text.
const MOST_BLOCKS: usize = 200;
const MOST_KEYS: usize = 2 << 20;

/// The text without the keys that stand in it as they are.
fn replaced(text: String) -> String {
    let (mut done, mut rest) = (String::new(), &text[..]);
    // Only what follows is looked at again, since a text can have many of them.
    let mut blocks = 0;
    while let Some((from, to)) = private_block(rest) {
        // Whoever writes a page full of them wants something else than to show it, and what stands between them could be a part of one.
        blocks += 1;
        if blocks > MOST_BLOCKS {
            return LEFT_OUT.into();
        }
        done = done + &rest[..from] + LEFT_OUT;
        rest = &rest[to..];
    }
    let text = done + rest;
    let plain = unescaped(&text);
    let mut all: Vec<String> = [Some(text.as_str()), plain.as_deref()].into_iter().flatten().flat_map(keys).map(String::from).collect();
    // In an address, a colon can stand as an escape.
    let escaped: Vec<_> = all.iter().filter(|k| k.contains(':')).flat_map(|k| [k.replace(':', "%3A"), k.replace(':', "%3a")]).collect();
    all.extend(escaped);
    // The longest first, since one can be a part of another.
    all.sort_by_key(|k| std::cmp::Reverse(k.len()));
    all.dedup();
    if all.is_empty() {
        return text;
    }
    // All in one go, since a page can have a hundred thousand of them. One with even more is left out as a whole.
    let search = Some(&all).filter(|all| all.iter().map(String::len).sum::<usize>() <= MOST_KEYS);
    let search = search.and_then(|all| AhoCorasick::builder().match_kind(MatchKind::LeftmostLongest).build(all).ok());
    search.map_or_else(|| LEFT_OUT.into(), |s| s.replace_all(&text, &vec![LEFT_OUT; all.len()]))
}

/// Where a private key stands that is written as a block of lines, with these lines if they look like one. Code that only
/// names such a block keeps the text after it.
fn private_block(text: &str) -> Option<(usize, usize)> {
    let ends = ["PRIVATE KEY-----", "PRIVATE KEY BLOCK-----"];
    let end_at = |at: usize| ends.into_iter().find(|e| text[at..].starts_with(e));
    let (at, end) = text.match_indices("PRIVATE KEY").find_map(|(at, _)| Some((at, end_at(at)?)))?;
    let near = text.ceil_char_boundary(at.saturating_sub(40));
    let first = text[near..at].rfind("-----").map(|f| near + f).filter(|f| at - f < 40 && !text[*f..at].contains('\n'));
    let (from, after) = (first.unwrap_or(at), at + end.len());
    if text[from..at].starts_with("-----END") {
        return Some((from, after));
    }
    let rest = &text[after..];
    let in_block = |c: char| c.is_ascii_alphanumeric() || c.is_whitespace() || "+/=\\:,.-()@<>_".contains(c);
    if let Some(last) = rest.find(end).filter(|n| rest[..*n].chars().all(in_block)) {
        return Some((from, after + last + end.len()));
    }
    // Its end is missing, so only the lines of the key itself go. A tool may have put a number or the name of a file before
    // each, and an encrypted key has a few other lines first.
    let (mut to, mut at, mut others) = (0, 0, 0);
    while at < rest.len() && others < 6 {
        let line = &rest[at..];
        let (len, end) = ["\n", "\\n"].iter().filter_map(|e| Some((line.find(e)?, e.len()))).min().unwrap_or((line.len(), 0));
        match key_line(&line[..len]) {
            Some(n) => (to, others) = (at + n, 0),
            None if to > 0 => break,
            None => others += 1,
        }
        at += len + end;
    }
    Some((from, after + to))
}

/// Where the part of a line ends that is a line of a private key, if it holds one.
fn key_line(line: &str) -> Option<usize> {
    let mut at = 0;
    for word in line.split_inclusive(|c: char| !(c.is_ascii_alphanumeric() || "+/=".contains(c))) {
        let len = word.trim_end_matches(|c: char| !(c.is_ascii_alphanumeric() || "+/=".contains(c))).len();
        if len >= 40 {
            return Some(at + len);
        }
        at += word.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page can be written so that each key in it costs a look at all of it.
    #[test]
    fn a_text_full_of_keys_is_cleaned_in_time() {
        let start = std::time::Instant::now();
        let some: String = (0..20_000).map(|n| format!("a{n} sk-{n:020} ")).collect();
        let clean = without_keys(some);
        assert!(clean.starts_with(&format!("a0 {LEFT_OUT} a1 {LEFT_OUT}")) && clean.contains("a19999 ") && !clean.contains("sk-0"));
        let many: String = (0..200_000).map(|n| format!("sk-{n:020} ")).collect();
        assert_eq!(without_keys(many), LEFT_OUT);
        assert_eq!(without_keys("-----BEGIN PRIVATE KEY-----\nAAAA\nx y\n".repeat(50_000)), LEFT_OUT);
        assert!(start.elapsed() < std::time::Duration::from_secs(20), "{:?}", start.elapsed());
    }

    #[test]
    fn private_keys_of_every_kind_are_recognised() {
        for kind in ["", "RSA ", "EC ", "OPENSSH ", "ENCRYPTED "] {
            assert!(has_secret(&format!("-----BEGIN {kind}PRIVATE KEY-----")), "{kind}");
        }
        let pgp = "-----BEGIN PGP PRIVATE KEY BLOCK-----";
        assert!(has_secret(pgp) && has_secret(&format!("{{\"a\": \"{pgp}\\nlQOY\"}}")));
        for text in ["-----BEGIN PGP PUBLIC KEY BLOCK-----", "-----BEGIN PUBLIC KEY-----", "a private key block"] {
            assert!(!has_secret(text), "{text}");
        }
    }

    /// Made up, and put together here so that no search for keys finds one in this file.
    fn made_up() -> Vec<(&'static str, String)> {
        let (a, b) = ("a1B2".repeat(10), "c3D4".repeat(11));
        vec![
            ("Groq", format!("gsk_{a}")),
            ("Slack app", format!("xapp-1-{a}")),
            ("Telegram", format!("123456789:{}", &a[..35])),
            ("SendGrid", format!("SG.{}.{}", &a[..22], &b[..43])),
            ("Discord", format!("M{}.{}.{}", &a[..23], &a[..6], &b[..38])),
            ("token", format!("eyJ{a}.eyJ{b}.{a}")),
            ("Google", format!("ya29.{a}")),
            ("Vault", format!("hvs.{a}")),
            ("Atlassian", format!("ATATT3{a}")),
        ]
    }

    #[test]
    fn keys_made_of_several_words_are_recognised_whole_wherever_they_stand() {
        for (whose, key) in made_up() {
            for text in [key.clone(), format!("KEY={key}"), format!("the key is {key}. Use it"), format!("\"token\":\"{key}\""), format!("token:{key}")] {
                assert!(has_secret(&text), "{whose}: {text}");
                let clean = without_keys(text.clone());
                assert_eq!(clean, text.replace(&key, LEFT_OUT), "{whose}");
            }
        }
        let bot = &made_up()[2].1;
        for text in [format!("https://api.telegram.org/bot{bot}/getMe"), format!("/bot{}/getMe", bot.replace(':', "%3A"))] {
            assert!(has_secret(&text), "{text}");
            assert!(!has_secret(&without_keys(text)), "{bot}");
        }
    }

    #[test]
    fn ordinary_text_with_dots_and_colons_is_no_key() {
        let hash = "3f2a9c1e5b7d4f6a8c0e2b4d6f8a0c2e4b6d8f0a";
        for text in [
            "12:34:56.789 done", "com.example.MainApplicationOfThisProject.create.withEverythingThatItNeeds2",
            "sha256:3f2a9c1e5b7d4f6a8c0e2b4d6f8a0c2e4b6d8f0a3f2a9c1e5b7d4f6a8c0e2b4d", "eyJhbGciOiJub25lIn0.eyJhIjoxfQ.",
            "https://example.com:8443/a.b.c", "SG.short.one", &format!("1234567890:{hash}"), "password=hunter2",
        ] {
            assert!(!has_secret(text), "{text}");
            assert_eq!(without_keys(text.into()), text);
        }
    }

    #[test]
    fn a_private_key_is_left_out_with_all_its_lines() {
        let block = "-----BEGIN RSA PRIVATE KEY-----\nMIIE\nabcd\n-----END RSA PRIVATE KEY-----";
        assert_eq!(without_keys(format!("one\n{block}\ntwo {block} three")), format!("one\n{LEFT_OUT}\ntwo {LEFT_OUT} three"));
        let line = "aB3+".repeat(16);
        assert_eq!(without_keys(format!("one\n-----BEGIN PRIVATE KEY-----\n{line}\n{line}\ntwo")), format!("one\n{LEFT_OUT}\ntwo"));
        assert_eq!(without_keys(format!("-----BEGIN PRIVATE KEY-----\\n{line}\\n{line}\\n [cut]")), format!("{LEFT_OUT}\\n [cut]"));
        // As Read and Grep show a part of a file: with numbers, and names of files, before the lines.
        for (a, b) in [("2\t", "3\t"), ("k.txt-2-", "k.txt-3-")] {
            let text = format!("1\t-----BEGIN PRIVATE KEY-----\n{a}{line}\n{b}{line}\n[cut]");
            assert_eq!(without_keys(text), format!("1\t{LEFT_OUT}\n[cut]"));
        }
        let headed = format!("-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\n\n{line}\nend");
        assert_eq!(without_keys(headed), format!("{LEFT_OUT}\nend"));
        // As a form sends it.
        let sent = format!("k=-----BEGIN%20PRIVATE%20KEY-----%0A{}%0A-----END%20PRIVATE%20KEY-----&b=c", line.replace('+', "%2B"));
        let clean = without_keys(sent);
        assert!(!clean.contains("aB3") && clean.contains("b=c"), "{clean}");
        // Code that looks for such keys stays readable.
        let code = "let a = \"-----BEGIN PRIVATE KEY-----\"; if (b) { c } let d = \"-----END PRIVATE KEY-----\";";
        assert!(without_keys(code.into()).contains("if (b) { c } let d"));
        assert_eq!(without_keys("-----END PRIVATE KEY----- two".into()), format!("{LEFT_OUT} two"));
        let public = "-----BEGIN PUBLIC KEY-----\nMIIB\n-----END PUBLIC KEY-----";
        assert_eq!(without_keys(public.into()), public);
    }
}
