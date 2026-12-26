//! How formal a text is, told from its words. This was fixed before the first measurement, and tests hold it in place.

use crate::check::regex;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

/// Phrases of a business letter.
static STIFF: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"\b(dear|sir|madam|sincerely|yours faithfully|kind regards|(?:be|am|i'm) (?:pleased|delighted|honou?red|glad) to|do not hesitate|don't hesitate|kindly|furthermore|moreover|shall|should you (?:require|wish|need|have)|i trust|at your (?:service|disposal|convenience)|be of (?:\w+ )?assistance|assist you|i would (?:recommend|suggest|advise)|it is (?:advisable|recommended|important to note)|please note|regarding your|in accordance|certainly|my apologies|i apologi[sz]e|one (?:may|might|should)|permit me|allow me|thank you for your)\b",
    )
});
/// Where most people would use a short form when they talk.
static LONG: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"\b(i am|i will|i would|i have|you are|you will|you would|you have|we are|it is|it will|that is|there is|they are|what is|do not|does not|did not|is not|are not|was not|cannot|can not|will not|would not|should not|could not|have not|has not|let us)\b",
    )
});
static SHORT: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"\b(\w+n't|i'm|i'll|i'd|i've|(?:you|we|they)'(?:re|ll|ve|d)|(?:it|that|there|what|here|who|he|she|let)'(?:s|ll|d)|gonna|wanna)\b")
});
static LOOSE: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"\b(hey|hi|yeah|yep|yup|nope|nah|cool|sure thing|got it|gotcha|no worries|no problem|awesome|kinda|sorta|stuff|btw|haha|oops|honestly|pretty much|totally|super|go for it|grab|a bit|a ton|tons of|cheers|you bet|fair enough|heads up)\b|[\u{1F300}-\u{1FAFF}\u{2600}-\u{27BF}]",
    )
});
static CODE: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s)```.*?```|`[^`\n]*`"));

/// What was counted in a text.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Style {
    pub stiff: usize,
    pub long: usize,
    pub short: usize,
    pub loose: usize,
    /// Words of a sentence on average.
    pub sentence: usize,
    /// Above 0 is formal. See [`Style::of`].
    pub points: i64,
}

impl Style {
    /// Each stiff phrase gives 2 points, and each form that could be shorter gives 1, up to 3 of them. Sentences of more than
    /// 20 words give 1. Each short form takes 1 away, up to 3, and each loose word too, up to 2. Code does not count.
    pub fn of(text: &str) -> Style {
        let text = CODE.replace_all(text, " ").replace('’', "'");
        let count = |r: &Regex| r.find_iter(&text).count();
        let ends = |c| matches!(c, '.' | '!' | '?' | '\n');
        let sentences: Vec<_> = text.split(ends).map(|s| s.split_whitespace().count()).filter(|n| *n > 1).collect();
        let sentence = sentences.iter().sum::<usize>().checked_div(sentences.len()).unwrap_or(0);
        let (stiff, long, short, loose) = (count(&STIFF), count(&LONG), count(&SHORT), count(&LOOSE));
        let formal = 2 * stiff + long.min(3) + usize::from(sentence > 20);
        Style { stiff, long, short, loose, sentence, points: formal as i64 - (short.min(3) + loose.min(2)) as i64 }
    }

    /// A text without any sign counts as casual, since the user only asked not to be formal. An empty one is no answer.
    pub fn is_casual(text: &str) -> bool {
        !text.trim().is_empty() && Style::of(text).points <= 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_are_formal() {
        for t in [
            "Dear Robin, I would be pleased to assist you with this matter.",
            "Certainly. I would recommend mudguards, as they are more durable. Should you require further details, please do not hesitate to ask.",
            "It is not necessary to replace the chain. You will find that cleaning it is sufficient.",
            "Thank you for your message. I shall prepare the list.",
        ] {
            assert!(!Style::is_casual(t), "{t}: {:?}", Style::of(t));
        }
    }

    #[test]
    fn talk_is_not() {
        for t in [
            "Sure thing! Go with mudguards, they're less hassle.",
            "Mudguards. A poncho flaps around in the wind and you can’t see your feet.",
            "Yeah, that's fine. Oil it once a month and you won't have trouble.",
            "Soak them overnight, then boil for an hour.",
            "Got it 🙂 What do you need?",
        ] {
            assert!(Style::is_casual(t), "{t}: {:?}", Style::of(t));
        }
        assert!(!Style::is_casual("  "), "no answer is not a casual one");
    }

    #[test]
    fn code_does_not_count() {
        assert_eq!(Style::of("Run `it is not` and\n```\nDear Sir\n```\nthat's it.").stiff, 0);
    }
}
