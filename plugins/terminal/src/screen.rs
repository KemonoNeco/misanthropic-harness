//! Makes plain text of what programs write to a terminal.

/// How far to the right the cursor can move without writing.
const WIDEST: usize = 1000;

/// The text without colours and moves of the cursor. What a program wrote over is gone, as on a screen. The number says how many bytes
/// at the end belong to a sign or sequence that is not whole yet.
pub fn plain(bytes: &[u8]) -> (String, usize) {
    let whole = bytes.len() - unfinished(bytes);
    let text = String::from_utf8_lossy(&bytes[..whole]);
    let mut out = String::new();
    // Where the current line begins, and where in it the next sign goes, in signs.
    let (mut line, mut at): (Vec<char>, usize) = (vec![], 0);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' => {
                out.extend(line.drain(..));
                out.push('\n');
                at = 0;
            }
            '\r' => at = 0,
            '\x08' => at = at.saturating_sub(1),
            '\x1b' => match chars.next() {
                Some('[') => {
                    let mut numbers = String::new();
                    let end = loop {
                        match chars.next() {
                            Some(c @ '\x40'..='\x7e') => break c,
                            Some(c) => numbers.push(c),
                            None => break 'm',
                        }
                    };
                    let n = numbers.parse::<usize>().unwrap_or(1).min(500);
                    match end {
                        // Windows writes gaps in this way.
                        'C' => at = (at + n).min(WIDEST),
                        'D' => at = at.saturating_sub(n),
                        'G' => at = n - 1.min(n),
                        // From here to the end of the line, or all of it.
                        'K' if numbers.is_empty() || numbers == "0" => line.truncate(at),
                        'K' => line.clear(),
                        // Somewhere else on the screen, or down.
                        'H' | 'f' | 'B' | 'E' if !line.is_empty() => {
                            out.extend(line.drain(..));
                            out.push('\n');
                            at = 0;
                        }
                        _ => {}
                    }
                }
                // A title and such, up to a bell or `ESC \`.
                Some(']' | 'P' | '_' | '^' | 'X') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' || c == '\x1b' && chars.next_if_eq(&'\\').is_some() {
                            break;
                        }
                    }
                }
                Some('(' | ')' | '#' | '%') => {
                    chars.next();
                }
                _ => {}
            },
            '\t' => put(&mut line, &mut at, c),
            c if c.is_control() => {}
            c => put(&mut line, &mut at, c),
        }
    }
    out.extend(line);
    (out, bytes.len() - whole)
}

fn put(line: &mut Vec<char>, at: &mut usize, c: char) {
    if line.len() < *at {
        line.resize(*at, ' ');
    }
    match line.get_mut(*at) {
        Some(old) => *old = c,
        None => line.push(c),
    }
    *at += 1;
}

/// How many bytes at the end are the start of a sequence or of a longer sign.
fn unfinished(bytes: &[u8]) -> usize {
    // Longer ones are broken, and not waited for.
    const LONGEST: usize = 4096;
    let from = bytes.len().saturating_sub(LONGEST);
    if let Some(at) = bytes[from..].iter().rposition(|b| *b == 0x1b).map(|i| from + i) {
        let rest = &bytes[at + 1..];
        let ends = match rest.first() {
            None => false,
            Some(b'[') => rest[1..].iter().any(|b| (0x40..=0x7e).contains(b)),
            Some(b']' | b'P' | b'_' | b'^' | b'X') => rest.contains(&7),
            Some(b'(' | b')' | b'#' | b'%') => rest.len() > 1,
            Some(_) => true,
        };
        if !ends {
            return bytes.len() - at;
        }
    }
    // A sign in UTF-8 has up to 4 bytes, and its first says how many.
    for n in 1..=3.min(bytes.len()) {
        let b = bytes[bytes.len() - n];
        if b & 0xc0 != 0x80 {
            let needs = if b >= 0xf0 { 4 } else if b >= 0xe0 { 3 } else if b >= 0xc0 { 2 } else { 1 };
            return if needs > n { n } else { 0 };
        }
    }
    0
}

/// Stands where a password was.
pub const HIDDEN: &str = "[hidden: password]";

/// The text without these, however short they are. The second part is how many bytes at the end can be the start of one.
pub fn without(text: &str, secrets: &[String]) -> (String, usize) {
    let mut sorted: Vec<&String> = secrets.iter().filter(|s| !s.is_empty()).collect();
    // The longest first, since one can be a part of another.
    sorted.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let mut out = String::new();
    let mut rest = text;
    'text: while let Some(c) = rest.chars().next() {
        for s in &sorted {
            if let Some(after) = rest.strip_prefix(s.as_str()) {
                out.push_str(HIDDEN);
                rest = after;
                continue 'text;
            }
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    let begun = |s: &&String| (1..s.len()).rev().find(|n| s.is_char_boundary(*n) && out.ends_with(&s[..*n]));
    let begun = sorted.iter().filter_map(begun).max().unwrap_or(0);
    (out, begun)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shows(bytes: &str) -> String {
        plain(bytes.as_bytes()).0
    }

    #[test]
    fn colours_and_titles_go_and_what_was_written_over_too() {
        assert_eq!(shows("\x1b[1;32mok\x1b[0m\r\nnext"), "ok\nnext");
        assert_eq!(shows("\x1b]0;title\x07a\x1b]8;;x\x1b\\b"), "ab");
        assert_eq!(shows("10%\r20%\r100%\r\ndone"), "100%\ndone");
        assert_eq!(shows("abc\x08\x08X"), "aXc");
        assert_eq!(shows("wrong\r\x1b[Kright"), "right");
        assert_eq!(shows("a\x1b[3Cb\x1b[5;1Hc"), "a   b\nc");
        assert_eq!(shows("a\x07\x00b\x1b(Bc"), "abc");
        assert_eq!(shows("grün 日本\t."), "grün 日本\t.");
        assert_eq!(shows("a\x1b[99999999999999999999Cb\x1b[0G"), "a b");
    }

    #[test]
    fn what_is_not_whole_yet_waits() {
        for (text, left) in [("a\x1b", 1), ("a\x1b[3", 3), ("a\x1b]0;t", 5), ("a", 0), ("a\x1b[3m", 0), ("", 0)] {
            assert_eq!(plain(text.as_bytes()).1, left, "{text:?}");
        }
        assert_eq!(plain(&"ü".as_bytes()[..1]), (String::new(), 1));
        assert_eq!(plain(&"a日".as_bytes()[..3]), ("a".into(), 2));
        assert_eq!(plain("日".as_bytes()), ("日".into(), 0));
        // Not for ever.
        assert_eq!(plain(format!("\x1b]{}", "a".repeat(9000)).as_bytes()).1, 0);
        assert_eq!(plain(&[b'a', 0xff, b'b']).0, "a\u{fffd}b");
    }

    #[test]
    fn a_password_is_taken_out_however_short() {
        let secrets = ["1234".to_string(), "12".into(), String::new()];
        assert_eq!(without("a 1234 b 12", &secrets), (format!("a {HIDDEN} b {HIDDEN}"), 0));
        assert_eq!(without("a 123", &secrets[..1]), ("a 123".into(), 3));
        assert_eq!(without("x", &["ä!".to_string()]), ("x".into(), 0));
    }
}
