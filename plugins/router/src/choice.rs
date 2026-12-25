//! The user's rules, and what was chosen and why.

use crate::budget::Budget;
use crate::label::Label;
use crate::tiers::Place;
use misan_harness::settings::display;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};

/// Says which model a task goes to. Of several that hold, the first counts. Take rules only from the user, never from a project.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// The name of the model.
    pub tier: String,
    /// Holds if one of these is in the task, as whole words, in capitals or not. Without any, for every task.
    #[serde(default)]
    pub words: Vec<String>,
    /// Holds in this folder and those in it. Without one, everywhere.
    #[serde(default)]
    pub project: Option<PathBuf>,
    /// Lets another model go on if this one fails or doesn't get on. Otherwise the task stays with it.
    #[serde(default)]
    pub others_too: bool,
}

impl Rule {
    /// What of the rule holds here, to say why.
    pub(crate) fn holds(&self, task: &str, project: Option<&Path>) -> Option<String> {
        if let Some(own) = &self.project {
            // A name that leads elsewhere by now counts by where it leads.
            let real = |p: &Path| fold(p.canonicalize().as_deref().unwrap_or(p));
            if !project.is_some_and(|p| real(p).starts_with(real(own))) {
                return None;
            }
        }
        let place = self.project.as_ref().map(|p| format!(" for {}", display(p))).unwrap_or_default();
        if self.words.is_empty() {
            return Some(place);
        }
        let task = task.to_lowercase();
        let word = self.words.iter().find(|w| has(&task, w.trim()))?;
        Some(format!("{place} for tasks with \"{}\"", word.trim()))
    }
}

fn fold(path: &Path) -> PathBuf {
    let text = display(path);
    if cfg!(windows) { text.to_lowercase().into() } else { text.into() }
}

fn has(text: &str, word: &str) -> bool {
    let word = word.to_lowercase();
    let inside = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    !word.is_empty()
        && text.match_indices(&word).any(|(i, w)| !inside(text[..i].chars().next_back()) && !inside(text[i + w.len()..].chars().next()))
}

/// Whose request it was.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum For {
    /// The task that the user gave.
    User,
    /// The task of a sub-agent.
    SubAgent,
    /// Something beside a task, such as reading a page or judging a call.
    Side,
}

/// Which model a task went to, and why. It holds nothing of the task but a word of a rule that was in it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Choice {
    /// The day and time where the user is.
    pub at: String,
    pub session: Option<String>,
    pub task: For,
    pub tier: String,
    pub place: Place,
    /// The model's own name.
    pub model: String,
    pub label: Option<Label>,
    /// Which one had the task before.
    pub before: Option<String>,
    /// The rule or numbers that led to it.
    pub why: String,
}

impl fmt::Display for Choice {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let what = match self.task {
            For::User => "The task",
            For::SubAgent => "The task of a sub-agent",
            For::Side => "A request beside the task",
        };
        let from = self.before.as_ref().map(|b| format!(" from {b}")).unwrap_or_default();
        write!(f, "{what} went{from} to {} ({}): {}", self.tier, self.place, self.why)
    }
}

/// All choices that are still written down, of every session, oldest first.
pub fn all(budget: &Budget) -> Result<Vec<Choice>, String> {
    // A line that a crash cut short says nothing.
    Ok(budget.notes()?.lines().filter_map(|l| serde_json::from_str(l).ok()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_holds_for_whole_words_and_for_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (own, other) = (dir.path().join("own/deep"), dir.path().join("owner"));
        std::fs::create_dir_all(&own).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let rule = Rule { words: vec!["Tax".into()], project: Some(dir.path().join("own")), ..Rule::default() };
        assert!(rule.holds("do my tax, please", Some(&own)).is_some());
        assert!(rule.holds("take a taxi", Some(&own)).is_none());
        assert!(rule.holds("do my tax", Some(&other)).is_none());
        assert!(rule.holds("do my tax", None).is_none());
        assert!(Rule::default().holds("anything", None).is_some());
    }
}
