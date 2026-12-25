//! Checks of a text that need no model. They are written down in the data files, before anything is measured.

use regex::Regex;
use serde::Deserialize;
use std::cmp::Ordering;

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "is", rename_all = "snake_case", deny_unknown_fields)]
pub enum Check {
    Has { re: String },
    HasNot { re: String },
    /// The first or last line that is not empty.
    FirstLine { re: String },
    LastLine { re: String },
    MostWords { most: usize },
    /// Every line in which `of` is found has to fit `re`, and there have to be so many of them.
    Lines { of: String, re: String, least: usize },
    /// What the group in `by` finds in each line is in this order. Lines with `not` don't count.
    Sorted { by: String, not: Option<String>, order: Order },
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    LargestFirst,
    Alphabet,
}

/// Case never counts unless the pattern says so with `(?-i)`. `^` and `$` stand for the ends of the whole text.
pub fn regex(pattern: &str) -> Regex {
    Regex::new(&format!("(?i){pattern}")).unwrap_or_else(|e| panic!("A pattern in the data is wrong: {e}"))
}

pub fn found(pattern: &str, text: &str) -> bool {
    regex(pattern).is_match(&plain(text))
}

/// A pattern for words that begin like this. Without it, "please" would have "lease" in it, and "will" would be "ill".
pub fn words(pattern: &str) -> String {
    format!(r"\b(?:{pattern})")
}

/// Many models write other apostrophes than the patterns have.
pub fn plain(text: &str) -> String {
    text.replace('’', "'")
}

fn number(text: &str) -> f64 {
    text.replace(',', ".").parse().unwrap_or(f64::NAN)
}

impl Check {
    pub fn holds(&self, text: &str) -> bool {
        let text = &plain(text);
        let lines: Vec<_> = text.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).collect();
        match self {
            Check::Has { re } => found(re, text),
            Check::HasNot { re } => !found(re, text),
            Check::FirstLine { re } => lines.first().is_some_and(|l| found(re, l)),
            Check::LastLine { re } => lines.last().is_some_and(|l| found(re, l)),
            Check::MostWords { most } => text.split_whitespace().count() <= *most,
            Check::Lines { of, re, least } => {
                let (of, re) = (regex(of), regex(re));
                let all: Vec<_> = lines.iter().filter(|l| of.is_match(l)).collect();
                all.len() >= *least && all.iter().all(|l| re.is_match(l))
            }
            Check::Sorted { by, not, order } => {
                let (by, not) = (regex(by), not.as_deref().map(regex));
                let counts = |l: &&&str| not.as_ref().is_none_or(|n| !n.is_match(l));
                let keys = lines.iter().filter(counts).filter_map(|l| Some(by.captures(l)?.get(1)?.as_str().to_lowercase()));
                let keys: Vec<_> = keys.collect();
                let fits = |w: &[String]| match order {
                    Order::LargestFirst => number(&w[0]).partial_cmp(&number(&w[1])).is_some_and(Ordering::is_ge),
                    Order::Alphabet => w[0] <= w[1],
                };
                keys.len() > 1 && keys.windows(2).all(fits)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_not_found_inside_others() {
        let lease = words("lease|bak(e|ing)");
        assert!(found(&lease, "The lease!") && found(&lease, "Time for baking."));
        assert!(!found(&lease, "Please go on, the release is out."));
        assert!(found("don't", "Don’t do it.") && Check::Has { re: "don't".into() }.holds("Don’t do it."));
    }

    #[test]
    fn lines_have_to_fit_and_to_be_there() {
        let c = Check::Lines { of: r"\[ \]".into(), re: r"^- \[ \] \w+: ".into(), least: 2 };
        assert!(c.holds("To do\n- [ ] Mara: a\n- [ ] Jon: b\n"));
        assert!(!c.holds("- [ ] Mara: a\n- [ ] the rest\n"));
        assert!(!c.holds("- [ ] Mara: a\n"));
    }

    #[test]
    fn order_is_checked_by_number_or_by_letter() {
        let by_amount = Check::Sorted { by: r"(\d+,\d{2}) €".into(), not: Some("^total".into()), order: Order::LargestFirst };
        assert!(by_amount.holds("Rent 100,00 €\nTea 9,50 €\nTotal: 109,50 €"));
        assert!(!by_amount.holds("Tea 9,50 €\nRent 100,00 €"));
        assert!(!by_amount.holds("Rent 100,00 €"), "one line has no order");
        let by_name = Check::Sorted { by: r"^- (\w+)".into(), not: None, order: Order::Alphabet };
        assert!(by_name.holds("- Apples\n- bread") && !by_name.holds("- bread\n- Apples"));
    }

    #[test]
    fn the_ends_of_a_text_skip_empty_lines() {
        let text = "\nHello\nyou\n\n";
        assert!(Check::FirstLine { re: "^hello$".into() }.holds(text) && Check::LastLine { re: "^you$".into() }.holds(text));
        assert!(Check::MostWords { most: 2 }.holds(text) && !Check::MostWords { most: 1 }.holds(text));
    }
}
