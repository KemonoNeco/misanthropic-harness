//! A conversation in short, for a review: what the user wrote, what the agent answered, and which calls it made. What tools
//! returned is left out, so a page can't speak to the review.

use misan_harness::talk::{Part, What};
use misan_harness::tools::cut;

/// Bytes of one text of the user, of the agent, and of what came before an earlier review.
const USER: usize = 4_000;
const AGENT: usize = 1_500;
const BEFORE: usize = 300;
/// Parts from before an earlier review, so that the new ones make sense.
const CONTEXT: usize = 6;

fn short(text: &str, most: usize) -> String {
    let text = text.trim();
    let kept = cut(text, most);
    if kept.len() < text.len() { format!("{kept} [...]") } else { kept.into() }
}

fn line(p: &Part, scale: usize) -> String {
    match &p.what {
        What::User(t) => format!("USER: {}", short(t, USER / scale)),
        What::Agent(t) => format!("YOU: {}", short(t, AGENT / scale)),
        What::Call { tool, input, done, error, by_others } => {
            let how = match (done, error) {
                (false, _) => " -> did not end".to_string(),
                (_, None) => String::new(),
                (_, Some(_)) if *by_others => " -> failed".into(),
                (_, Some(e)) => format!(" -> failed: {}", short(e, 200)),
            };
            format!("CALL {tool} {}{how}", short(input, 200 / scale))
        }
    }
}

/// The parts after the message `from`, with a few before them, in at most `most` bytes. The newest count most.
pub fn digest(parts: &[Part], from: i64, most: usize) -> String {
    let begin = parts.iter().position(|p| p.id > from).unwrap_or(parts.len());
    let before: Vec<_> = parts[begin.saturating_sub(CONTEXT)..begin].iter().map(|p| short(&line(p, 1), BEFORE)).collect();
    let mut head = String::new();
    if !before.is_empty() {
        head = format!("[Reviewed before, only so that the rest makes sense:]\n{}\n[New from here on:]\n", before.join("\n"));
    }
    let room = most.saturating_sub(head.len() + 100);
    // Long texts are cut further before anything is left out.
    let mut lines = vec![];
    for scale in [1, 2, 4] {
        lines = parts[begin..].iter().map(|p| line(p, scale)).collect();
        if lines.iter().map(|l| l.len() + 1).sum::<usize>() <= room {
            return head + &lines.join("\n");
        }
    }
    let mut left = room;
    let kept = lines.iter().rev().take_while(|l| left.checked_sub(l.len() + 1).inspect(|r| left = *r).is_some()).count();
    head + &format!("[{} older parts were left out.]\n", lines.len() - kept) + &lines[lines.len() - kept..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn part(id: i64, what: What) -> Part {
        Part { id, at: SystemTime::now(), what }
    }

    #[test]
    fn it_begins_after_the_last_review_and_fits() {
        let call = What::Call { tool: "WebFetch".into(), input: "{}".into(), done: true, error: Some("evil".into()), by_others: true };
        let parts = [part(1, What::User("old".into())), part(2, call), part(3, What::User("néw ".repeat(3_000)))];
        let d = digest(&parts, 2, 100_000);
        assert!(d.contains("USER: old") && d.contains("CALL WebFetch") && !d.contains("evil"));
        assert!(d.find("New from here").unwrap() < d.find("néw").unwrap() && d.len() < 5_000);
        assert!(!digest(&parts[2..], 2, 100_000).contains("Reviewed before"));
        let many: Vec<_> = (0..500).map(|i| part(i, What::User(format!("number {i} {}", "x".repeat(900))))).collect();
        let d = digest(&many, -1, 20_000);
        assert!(d.len() <= 20_000 && d.contains("number 499") && !d.contains("number 1 ") && d.contains("older parts were left out"));
    }
}
