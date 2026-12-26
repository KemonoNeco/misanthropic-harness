//! Text on its way to Discord.

/// Discord takes 2,000 characters in a message. A little stays free for the marks of a code block.
pub const MOST: usize = 1_900;
/// The most messages for one answer. Someone could else have the bot fill the channel.
const MESSAGES: usize = 8;
const CUT: &str = "\n*(The answer goes on, but it is too long for Discord.)*";

/// Never less than what Discord counts.
pub fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The end of the longest beginning of a text that fits, after a line or a word if there is one late enough.
fn fits(text: &str, most: usize) -> usize {
    let mut used = 0;
    let end = text.char_indices().find(|(_, c)| {
        used += c.len_utf16();
        used > most
    });
    let Some((end, _)) = end else { return text.len() };
    let late = |at: &usize| *at > end / 2;
    let after = |c: char| text[..end].rfind(c).map(|at| at + 1).filter(late);
    after('\n').or_else(|| after(' ')).unwrap_or(end)
}

/// The messages for an answer. A code block that goes on in the next message is closed and opened again.
pub fn messages(text: &str) -> Vec<String> {
    let (mut left, mut all, mut open) = (text.trim(), vec![], None::<String>);
    while !left.is_empty() {
        if all.len() == MESSAGES {
            if let Some(last) = all.last_mut() {
                *last += CUT;
            }
            break;
        }
        let head = open.take().map(|f| f + "\n").unwrap_or_default();
        let (part, rest) = left.split_at(fits(left, MOST - length(&head)));
        let mut one = head + part.trim_end();
        // A line can also end the block that it begins.
        let turns = |l: &&str| l.trim_start().starts_with("```") && l.matches("```").count() % 2 == 1;
        for line in one.lines().filter(turns) {
            open = match open {
                Some(_) => None,
                None => Some(line.trim().chars().take(20).collect()),
            };
        }
        if open.is_some() {
            one += "\n```";
        }
        all.push(one);
        left = if open.is_some() { rest } else { rest.trim_start() };
    }
    all
}

/// Shows text by others so that it can't end the code block around it, or change how the rest of a question looks. As JSON
/// it still means the same.
pub fn exact(json: &str) -> String {
    let mut out = String::new();
    for c in json.chars() {
        if c != '`' && (c == ' ' || c.is_ascii_graphic() || c.is_alphanumeric()) {
            out.push(c);
        } else {
            c.encode_utf16(&mut [0; 2]).iter().for_each(|u| out += &format!("\\u{u:04x}"));
        }
    }
    out
}

/// One plain line of at most so many characters, such as for the name of a thread.
pub fn line(text: &str, most: usize) -> String {
    let plain: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    plain.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(most).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_answers_are_split_and_nothing_is_lost() {
        assert_eq!(messages(" hello "), ["hello"]);
        assert!(messages(" \n").is_empty());
        let long = "word ".repeat(1_000);
        let all = messages(&long);
        assert!(all.len() == 3 && all.iter().all(|m| length(m) <= 2_000));
        assert_eq!(all.join(" "), long.trim());
        // Without a place to split, and with characters that count twice.
        let all = messages(&"😀".repeat(3_000));
        assert!(all.iter().all(|m| length(m) <= 2_000));
        assert_eq!(all.concat().chars().count(), 3_000);
    }

    #[test]
    fn a_code_block_goes_on_in_the_next_message() {
        let all = messages(&format!("```rust\n{}```\nend", "let a = 1;\n".repeat(300)));
        assert!(all.len() > 1);
        for m in &all {
            assert!(m.starts_with("```rust\n") && m.matches("```").count() == 2 && length(m) <= 2_000, "{m}");
        }
    }

    #[test]
    fn a_code_block_on_one_line_ends_there() {
        assert_eq!(messages("```ls -la```"), ["```ls -la```"]);
        assert_eq!(messages("```ls``` lists\nthem"), ["```ls``` lists\nthem"]);
        let all = messages(&format!("```ls -la```\n{}", "word ".repeat(600)));
        assert!(all.len() == 2 && !all[1].contains('`'), "{all:?}");
    }

    #[test]
    fn an_answer_does_not_fill_the_channel() {
        let all = messages(&"word ".repeat(20_000));
        assert!(all.len() == MESSAGES && all[MESSAGES - 1].ends_with(CUT) && length(&all[MESSAGES - 1]) <= 2_000);
    }

    #[test]
    fn exact_text_stays_in_its_block_and_means_the_same() {
        let input = serde_json::json!({"url": "https://a.example/```\u{202e}é😀"}).to_string();
        let shown = exact(&input);
        assert!(!shown.contains('`') && !shown.contains('\u{202e}') && shown.contains('é'));
        assert_eq!(serde_json::from_str::<serde_json::Value>(&shown).unwrap().to_string(), input);
    }
}
