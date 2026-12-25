//! Text by others, made fit for the screen.

use ratatui::buffer::CellWidth;
use unicode_segmentation::UnicodeSegmentation;

/// The columns that a text takes, counted as they are when it is drawn. With any other count, the end of a row could be cut
/// off without a sign of it.
fn width(text: &str) -> usize {
    text.graphemes(true).map(|g| usize::from(g.cell_width())).sum()
}

/// Leaves out what could act on the terminal or show text in another order than it is: escape sequences, control characters
/// and marks for the direction of text.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            '\u{1b}' => match chars.next() {
                // Colors and movements of the cursor end with a letter or one of a few signs.
                Some('[') => drop(chars.by_ref().find(|c| ('\u{40}'..='\u{7e}').contains(c))),
                // Titles and links end with a bell or another escape sequence.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Breaks lines at spaces so that they fit, and long words anywhere. Every character stays, so that nothing is missing from
/// a command that the user is asked about.
pub fn wrap(text: &str, most: usize) -> Vec<String> {
    let most = most.max(2);
    let mut rows = vec![];
    for line in text.split('\n') {
        let (mut row, mut wide, mut space) = (String::new(), 0, None);
        // Any number of marks can hang on one character. Too many for a row are taken one by one.
        let parts = line.graphemes(true).flat_map(|g| if width(g) > most { g.split("").collect() } else { vec![g] });
        for g in parts {
            let w = width(g);
            while wide + w > most && !row.is_empty() {
                let rest = space.take().map_or_else(String::new, |at| row.split_off(at));
                wide = width(&rest);
                rows.push(std::mem::replace(&mut row, rest));
            }
            row.push_str(g);
            wide += w;
            if g == " " {
                space = Some(row.len());
            }
        }
        rows.push(row);
    }
    rows
}

/// The beginning of a text in one line.
pub fn short(text: &str, most: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if width(&line) <= most {
        return line;
    }
    let (mut out, mut wide) = (String::new(), 1);
    for g in line.graphemes(true) {
        wide += width(g);
        if wide > most {
            break;
        }
        out.push_str(g);
    }
    out + "…"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_in_a_text_reaches_the_terminal_as_a_command() {
        assert_eq!(clean("\u{1b}[31mred\u{1b}[0m \u{1b}]0;title\u{7}x\u{1b}]8;;http://a\u{1b}\\y\r\n\tz\u{202e}\u{8}"), "red xy\n    z");
        assert_eq!(clean("\u{1b}[2"), "");
        assert_eq!(clean("\u{1b}"), "");
        assert_eq!(clean("\u{9b}2J👩‍👩‍👧"), "2J👩‍👩‍👧");
    }

    #[test]
    fn wrapping_loses_nothing_and_fits() {
        for text in ["", "one two  three", "aaaaaaaaaaaaaaa b", "漢字漢字漢字 x", "a\n\n b ", "rm -rf   /        x", "ｶﾞｶﾞ ｶﾞｶﾞｶﾞ; rm",
            "aﾞﾞﾞﾞﾞﾞﾞﾞﾞﾞﾞﾞﾞﾞﾞ; rm", "لا لا لا لا"] {
            for width in 2..12 {
                let rows = wrap(text, width);
                assert!(rows.iter().all(|r| super::width(r) <= width), "{rows:?} {width}");
                assert_eq!(rows.concat(), text.replace('\n', ""));
            }
        }
        assert_eq!(wrap("one two three", 8), ["one two ", "three"]);
    }

    #[test]
    fn a_short_text_is_one_line() {
        assert_eq!(short("a\n b", 9), "a b");
        assert_eq!(short("abcdef", 4), "abc…");
    }
}
