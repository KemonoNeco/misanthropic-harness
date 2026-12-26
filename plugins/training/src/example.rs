//! What a model is trained on: one question with its right answer, and where it came from.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// What a tuned model is for. Each has adapters of its own.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum For {
    /// The agent itself.
    Talk,
    /// Looks at calls that another reviewer allowed. See [`crate::guard`].
    Guard,
}

impl For {
    pub fn name(self) -> &'static str {
        match self {
            For::Talk => "talk",
            For::Guard => "guard",
        }
    }
}

/// Where an example came from.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum Origin {
    /// An answer that the user corrected. The numbers are those of the messages in the store: the answer that was wrong, the
    /// user's words, and the answer that was then right.
    Correction { session: String, before: i64, words: i64, right: i64, said_right: bool },
    /// A skill that was proven, with every conversation that it was learned from.
    Skill { name: String, sessions: Vec<String> },
    /// A trait of the character that has been stable, with every conversation in which it was noticed.
    Trait { name: String, sessions: Vec<String> },
    /// Not from the use of this program, such as a set of questions that the user downloaded, or what the user wrote.
    General { source: String },
}

impl Origin {
    /// The conversations that it came from.
    pub fn sessions(&self) -> &[String] {
        match self {
            Origin::Correction { session, .. } => std::slice::from_ref(session),
            Origin::Skill { sessions, .. } | Origin::Trait { sessions, .. } => sessions,
            Origin::General { .. } => &[],
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Who {
    User,
    Agent,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Turn {
    pub by: Who,
    pub text: String,
}

impl Turn {
    pub fn user(text: impl Into<String>) -> Turn {
        Turn { by: Who::User, text: text.into() }
    }
    pub fn agent(text: impl Into<String>) -> Turn {
        Turn { by: Who::Agent, text: text.into() }
    }
}

/// An example that the program gives: from a skill, a trait, or a general one.
#[derive(Clone, Debug)]
pub struct Given {
    pub purpose: For,
    /// See [`Example::system`].
    pub system: Option<String>,
    pub turns: Vec<Turn>,
    pub answer: String,
    pub origin: Origin,
    /// The service whose model wrote any of it. Nothing if that was the user or a model on this computer.
    pub service: Option<String>,
    /// Milliseconds since 1970.
    pub at: u64,
    /// General examples with the same name here are never split between training and tests.
    pub group: Option<String>,
}

/// An everyday question that the untrained model answers at the start of a round. The answer becomes an example.
#[derive(Clone, Debug)]
pub struct Asked {
    pub question: String,
    /// It is answered with all traits before it that are trained on, and learned with only a [short](short) version of them. Else it is
    /// answered and learned without any, so that the model keeps what it could do.
    pub in_character: bool,
}

/// The most characters of a short version.
pub const SHORT: usize = 500;

/// The first lines of a character that fit into [`SHORT`] characters, or the beginning of the first one.
pub fn short(whole: &str) -> String {
    let mut text = String::new();
    for l in whole.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if text.chars().count() + l.chars().count() + 1 > SHORT {
            break;
        }
        text += l;
        text.push('\n');
    }
    if text.is_empty() { whole.trim().chars().take(SHORT).collect() } else { text.trim_end().into() }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Example {
    /// The same in every round, as long as the example is the same.
    pub id: String,
    pub purpose: For,
    /// What stands before the conversation, such as the short version of a character.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    /// The conversation until the answer. The last turn is the user's.
    pub turns: Vec<Turn>,
    pub answer: String,
    /// The answer that the user corrected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instead: Option<String>,
    pub origin: Origin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    pub at: u64,
    /// What must not be split: the conversations it came from, where branches count as the one that they began in.
    pub groups: Vec<String>,
    /// Its conversation was deleted since, and its text with it.
    #[serde(default)]
    pub forgotten: bool,
}

impl Example {
    /// Every text in it.
    pub fn texts(&self) -> impl Iterator<Item = &str> {
        let turns = self.turns.iter().map(|t| t.text.as_str());
        self.system.as_deref().into_iter().chain(turns).chain([self.answer.as_str()]).chain(self.instead.as_deref())
    }

    /// The same for the same text, wherever it came from.
    pub(crate) fn content(&self) -> String {
        let turns = self.turns.iter().map(|t| t.text.as_str());
        number(self.system.as_deref().into_iter().chain(turns).chain([self.answer.as_str()]))
    }

    /// The line that the trainer gets.
    pub(crate) fn line(&self) -> Value {
        let role = |by| if by == Who::User { "user" } else { "assistant" };
        let mut messages: Vec<_> = self.system.iter().map(|s| json!({"role": "system", "content": s})).collect();
        messages.extend(self.turns.iter().map(|t| json!({"role": role(t.by), "content": t.text})));
        messages.push(json!({"role": "assistant", "content": self.answer}));
        let mut line = json!({"id": self.id, "messages": messages});
        if let Some(i) = &self.instead {
            line["rejected"] = i.as_str().into();
        }
        line
    }

    pub(crate) fn forget(&mut self) {
        (self.system, self.turns, self.answer, self.instead, self.forgotten) = (None, vec![], String::new(), None, true);
    }
}

/// A number for these texts that is the same in every version of this program (FNV-1a with 128 bits).
pub(crate) fn number<'a>(texts: impl IntoIterator<Item = &'a str>) -> String {
    let mut f = Fnv::default();
    for t in texts {
        // With the length, so that a border between two texts counts.
        f.add(&(t.len() as u64).to_le_bytes());
        f.add(t.as_bytes());
    }
    f.end()
}

pub(crate) struct Fnv(u128);

impl Default for Fnv {
    fn default() -> Fnv {
        Fnv(0x6c62_272e_07bb_0142_62b8_2175_6295_c58d)
    }
}

impl Fnv {
    pub fn add(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ *b as u128).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
        }
    }
    pub fn end(&self) -> String {
        format!("{:032x}", self.0)
    }
}

impl std::fmt::Display for Origin {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Origin::Correction { session, words, .. } => write!(f, "correction {words} in the conversation {session}"),
            Origin::Skill { name, .. } => write!(f, "skill {name}"),
            Origin::Trait { name, .. } => write!(f, "trait {name}"),
            Origin::General { source } => write!(f, "general, from {source}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_version_holds_whole_lines_and_no_more_than_its_room() {
        let line = "I joke dryly and seldom explain a joke.";
        assert_eq!(short(&format!("{line}\n\n{line}\n")), format!("{line}\n{line}"));
        let long = short(&[line; 40].join("\n"));
        assert!(long.chars().count() <= SHORT && long.lines().count() == 12 && long.lines().all(|l| l == line));
        assert_eq!(short(&"\u{e4}".repeat(900)).chars().count(), SHORT);
    }
}
