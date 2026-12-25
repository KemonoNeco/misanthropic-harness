//! The kinds of memory that a personal assistant needs besides plain notes.

use misan_harness::plugin::{MemoryKind, Shown};

/// Whether this is a day such as 2026-12-24.
pub fn is_day(text: &str) -> bool {
    let parts: Vec<_> = text.split('-').collect();
    let [y, m, d] = parts[..] else { return false };
    let number = |t: &str, len| t.len() == len && t.chars().all(|c| c.is_ascii_digit());
    if !(number(y, 4) && number(m, 2) && number(d, 2)) {
        return false;
    }
    let (y, m, d): (u32, u32, u32) = (y.parse().unwrap_or(0), m.parse().unwrap_or(0), d.parse().unwrap_or(0));
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let most = match m {
        2 => 28 + u32::from(leap),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return false,
    };
    (1..=most).contains(&d)
}

pub fn all() -> Vec<MemoryKind> {
    let person = "someone other than the user: their role, what they are like, what is going on with them, how the user gets along \
        with them, other names of theirs. Also what the user only mentions in passing. What the user said, and no guesses of your \
        own. Name others as [[name]]";
    let project = "the project of this session: its goal, where it stands, what was decided, who is involved. One for each project. \
        Every session here starts with it";
    let task = "something to do that outlives this session, with the next step. Not for the steps of the work at hand";
    let task = MemoryKind::new("task", task, false)
        .field("status", "open, waiting or done. Default: open")
        .field("due", "the day, such as 2026-12-24. Work out words like tomorrow from today's date")
        .shown(|fields| {
            let due = fields.get("due").cloned();
            if let Some(d) = due.as_ref().filter(|d| !d.is_empty() && !is_day(d)) {
                return Err(format!("due must be a day such as 2026-12-24, not {d:?}."));
            }
            let due = due.filter(|d| !d.is_empty());
            match fields.get("status").map_or("open", |s| s.as_str()) {
                "done" => Ok(Shown::Not),
                status @ ("open" | "waiting" | "") => {
                    let mut note = if status.is_empty() { "open".to_string() } else { status.to_string() };
                    if let Some(d) = &due {
                        note += &format!(", due {d}");
                    }
                    // Those without a day come after those with one, and before what is no task.
                    Ok(Shown::Line { note, first: Some(due.unwrap_or_else(|| "9999".into())) })
                }
                other => Err(format!("status must be open, waiting or done, not {other:?}.")),
            }
        });
    vec![MemoryKind::new("person", person, true), MemoryKind::new("project", project, false).whole(1_500), task]
}

#[cfg(test)]
mod tests {
    use super::is_day;

    #[test]
    fn days_are_checked() {
        assert!(is_day("2026-12-24") && is_day("2028-02-29") && is_day("2000-02-29"));
        for bad in ["tomorrow", "2026-13-01", "2026-02-29", "2100-02-29", "2026-1-1", "24.12.2026", "", "2026-12-24-", "2026-00-10"] {
            assert!(!is_day(bad), "{bad}");
        }
    }
}
