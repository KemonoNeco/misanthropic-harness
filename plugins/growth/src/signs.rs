//! What can be told from a conversation without a model: figures, and whether a message corrects the agent. These are guesses
//! from words. They count uses and mark a day's figures, but on their own they change nothing about the agent.

use misan_harness::layers::clock;
use misan_harness::talk::{Part, What};
use std::collections::HashSet;

/// The words of a text in small letters.
pub fn words(text: &str) -> Vec<String> {
    let split = text.split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '’');
    split.map(|w| w.replace('’', "'").trim_matches('\'').to_lowercase()).filter(|w| !w.is_empty()).collect()
}

/// How alike two texts are, from 0 to 1, by the words that they share.
pub fn alike(a: &str, b: &str) -> f64 {
    let (a, b): (HashSet<_>, HashSet<_>) = (words(a).into_iter().collect(), words(b).into_iter().collect());
    let all = a.union(&b).count();
    if all == 0 { 0.0 } else { a.intersection(&b).count() as f64 / all as f64 }
}

/// Whether a message says again what the one before it said, also with a few words more.
fn repeats(before: &str, now: &str) -> bool {
    let (a, b): (HashSet<_>, HashSet<_>) = (words(before).into_iter().collect(), words(now).into_iter().collect());
    let least = a.len().min(b.len());
    least > 2 && a.intersection(&b).count() * 10 >= least * 8 && a.len().max(b.len()) <= least * 2
}

fn has(text: &[String], phrases: &[&str]) -> bool {
    let text = format!(" {} ", text.join(" "));
    phrases.iter().any(|p| text.contains(&format!(" {p} ")))
}

/// Whether the user seems to say that what the agent just did was wrong, in English or German.
pub fn corrects(text: &str) -> bool {
    const FIRST: [&str; 11] = ["no", "nope", "wrong", "stop", "don't", "dont", "not", "nein", "falsch", "nicht", "nö"];
    const FINE: [&str; 10] =
        ["no problem", "no worries", "no rush", "no need", "not bad", "nein danke", "no thanks", "no thank you", "kein problem", "nicht schlecht"];
    const ANYWHERE: [&str; 26] = [
        "i said", "i told you", "that's wrong", "that is wrong", "this is wrong", "not what i", "not like that", "you forgot", "you missed",
        "should have", "shouldn't have", "too long", "too short", "too formal", "undo that", "still wrong", "still broken", "doesn't work",
        "didn't work", "ich sagte", "ich habe gesagt", "das ist falsch", "du hast vergessen", "zu lang", "geht nicht", "stimmt nicht",
    ];
    let text = words(text);
    let begin = text[..text.len().min(3)].join(" ");
    if FINE.iter().any(|f| begin.starts_with(f)) {
        return false;
    }
    text.first().is_some_and(|w| FIRST.contains(&w.as_str())) || has(&text, &ANYWHERE)
}

/// Whether a text only says yes or no, so that it shows nothing about how something should be done.
pub fn says_little(text: &str) -> bool {
    const EMPTY: [&str; 40] = [
        "yes", "yeah", "yep", "ok", "okay", "sure", "fine", "good", "great", "thanks", "thank", "you", "do", "that", "it", "this", "go", "ahead",
        "please", "right", "exactly", "correct", "perfect", "nice", "ja", "gut", "genau", "mach", "das", "bitte", "danke", "passt", "super", "just", "no", "nope",
        "nein", "wrong", "stop", "falsch",
    ];
    words(text).iter().all(|w| EMPTY.contains(&w.as_str()))
}

fn asks_for_less(text: &str) -> bool {
    const LESS: [&str; 12] = [
        "shorter", "too long", "keep it short", "keep it brief", "briefly", "in short", "tl dr", "less text", "short version", "kürzer", "zu lang",
        "fass dich kurz",
    ];
    has(&words(text), &LESS)
}

/// What the harness counted in a conversation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Figures {
    pub messages: usize,
    /// Words of the user's and of the agent's texts, on average.
    pub user_words: usize,
    pub agent_words: usize,
    /// How often the user asked for something shorter, or repeated what they had just said.
    pub asked_for_less: usize,
    pub repeated: usize,
    /// When the user wrote first, such as 22:10.
    pub began: String,
}

impl Figures {
    pub fn of(parts: &[Part], utc_offset: i32) -> Figures {
        let user: Vec<_> = parts.iter().filter_map(|p| if let What::User(t) = &p.what { Some((p, t)) } else { None }).collect();
        let agent: Vec<_> = parts.iter().filter_map(|p| if let What::Agent(t) = &p.what { Some(t) } else { None }).collect();
        let mean = |all: Vec<usize>| all.iter().sum::<usize>().checked_div(all.len()).unwrap_or(0);
        let again = |w: &[(&Part, &String)]| repeats(w[0].1, w[1].1);
        Figures {
            messages: user.len(),
            user_words: mean(user.iter().map(|(_, t)| words(t).len()).collect()),
            agent_words: mean(agent.iter().map(|t| words(t).len()).collect()),
            asked_for_less: user.iter().filter(|(_, t)| asks_for_less(t)).count(),
            repeated: user.windows(2).filter(|w| again(w)).count(),
            began: user.first().map(|(p, _)| clock(p.at, utc_offset)[11..].to_string()).unwrap_or_default(),
        }
    }

    /// The figure of this name with its value, as evidence.
    pub fn named(&self, name: &str) -> Option<String> {
        Some(match name {
            "user_words" => format!("The user's {} messages had {} words on average.", self.messages, self.user_words),
            "agent_words" => format!("The agent's answers had {} words on average.", self.agent_words),
            "asked_for_less" if self.asked_for_less > 0 => format!("The user asked {} times for something shorter.", self.asked_for_less),
            "repeated" if self.repeated > 0 => format!("The user repeated themselves {} times.", self.repeated),
            "began" => format!("The conversation began at {}.", self.began),
            _ => return None,
        })
    }

    pub const NAMES: [&str; 5] = ["user_words", "agent_words", "asked_for_less", "repeated", "began"];
}

/// The words of a text. In scripts that are written without spaces, each character counts as one.
pub fn units(text: &str) -> Vec<&str> {
    let alone = |c: char| matches!(c as u32, 0x0E00..=0x0EFF | 0x1000..=0x109F | 0x1780..=0x17FF | 0x3040..=0x30FF | 0x3400..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x3FFFF);
    let mut all = vec![];
    for word in text.split_whitespace() {
        let mut rest = word;
        while let Some(at) = rest.find(alone) {
            let end = at + rest[at..].chars().next().map_or(0, char::len_utf8);
            all.extend([&rest[..at], &rest[at..end]].into_iter().filter(|w| !w.is_empty()));
            rest = &rest[end..];
        }
        all.extend(Some(rest).filter(|w| !w.is_empty()));
    }
    all
}

/// How many parts are different between two lists: those that went, or those that came, whichever is more.
fn changed(a: &[&str], b: &[&str]) -> usize {
    let mut row = vec![0usize; b.len() + 1];
    for x in a {
        let mut before = 0;
        for (j, y) in b.iter().enumerate() {
            let up = row[j + 1];
            row[j + 1] = if x == y { before + 1 } else { up.max(row[j]) };
            before = up;
        }
    }
    a.len().max(b.len()) - row[b.len()]
}

pub fn changed_words(old: &str, new: &str) -> usize {
    changed(&units(old), &units(new))
}

/// The same with sentences. Each line ends one too.
pub fn changed_sentences(old: &str, new: &str) -> usize {
    let split = |t| str::split_inclusive(t, ['.', '!', '?', '\n', '。', '！', '？']).map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>();
    changed(&split(old), &split(new))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn corrections_are_told_from_other_words() {
        for t in ["No, use tabs.", "that’s wrong", "Hm, I told you to leave it", "Nein, anders", "you forgot the tests", "It is too long."] {
            assert!(corrects(t), "{t}");
        }
        for t in ["No problem, thanks!", "not bad", "Now the other file", "Thanks, that works", "Nothing else", "", "What is a no-op?"] {
            assert!(!corrects(t), "{t}");
        }
        assert!(says_little("Yes, do that please!") && says_little("") && !says_little("Yes, but with tabs"));
    }

    #[test]
    fn figures_are_counted() {
        let part = |s, what| Part { id: 0, at: UNIX_EPOCH + Duration::from_secs(s), what };
        let parts = [
            part(79_800, What::User("How do I sort a list?".into())),
            part(79_801, What::Agent("One two three four".into())),
            part(79_802, What::User("How do I sort the list? Shorter please".into())),
        ];
        let f = Figures::of(&parts, 60);
        assert_eq!((f.messages, f.agent_words, f.asked_for_less, f.repeated, f.began.as_str()), (2, 4, 1, 1, "23:10"));
        assert!(f.named("repeated").is_some() && f.named("made_up").is_none() && Figures::default().named("repeated").is_none());
    }

    #[test]
    fn a_script_without_spaces_is_counted_by_its_characters() {
        assert_eq!(units("I like 日本 a-lot"), ["I", "like", "日", "本", "a-lot"]);
        assert_eq!(changed_words("私は猫が好きです。", "私は犬が好きです。"), 1);
    }

    #[test]
    fn changed_words_are_counted_wherever_they_are() {
        assert_eq!(changed_words("a b c d", "a b c d"), 0);
        assert_eq!(changed_words("a b c d", "a x c d"), 1);
        assert_eq!(changed_words("a b c d", "new a b c d"), 1);
        assert_eq!(changed_words("a b c d", ""), 4);
        assert_eq!(changed_words("a b", "c d e"), 3);
        assert_eq!(changed_sentences("I am Ada. I joke.", "I am Ada.\n\nI joke."), 0);
        assert_eq!(changed_sentences("I am Ada. I joke.", "I am Ada. I joke a lot. I ask."), 2);
        assert_eq!(changed_sentences("I am Ada.\n", "I am Ada.\n\nI ask.\n"), 1);
    }
}
