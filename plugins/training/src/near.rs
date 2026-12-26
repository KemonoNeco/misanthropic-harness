//! Finds examples that are a test case or close to one, by their words alone. The same thing said in quite other words is not
//! found.

use crate::example::{Example, Who};
use crate::guard::Call;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

/// So many words in a row that are the same make two texts close, wherever they stand.
const RUN: usize = 8;
/// Short pieces that are compared, and the fewest words of a question and of an answer for which that says anything.
const PIECE: usize = 3;
const QUESTION: usize = 4;
const ANSWER: usize = 8;

/// Writing without spaces between words.
fn stands_alone(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{3ffff}')
}

/// The words of a text in small letters, without signs. In Chinese and Japanese, each character is one.
pub(crate) fn words(text: &str) -> Vec<String> {
    let mut all = vec![];
    let mut word = String::new();
    let end = |word: &mut String, all: &mut Vec<String>| {
        if !word.is_empty() {
            all.push(std::mem::take(word));
        }
    };
    for c in text.chars() {
        if stands_alone(c) {
            end(&mut word, &mut all);
            all.push(c.into());
        } else if c.is_alphanumeric() {
            word.extend(c.to_lowercase());
        } else {
            end(&mut word, &mut all);
        }
    }
    end(&mut word, &mut all);
    all
}

fn counted(text: &str) -> HashMap<String, usize> {
    let mut all = HashMap::new();
    words(text).into_iter().for_each(|w| *all.entry(w).or_default() += 1);
    all
}

/// How much two texts have in common by their words, from 0 to 1, whatever the order. For a test that has nothing better to judge by:
/// it does not see what a text means.
pub fn alike(a: &str, b: &str) -> f64 {
    let (a, b) = (counted(a), counted(b));
    let same: usize = a.iter().map(|(w, n)| *n.min(b.get(w).unwrap_or(&0))).sum();
    let all = a.values().sum::<usize>() + b.values().sum::<usize>();
    if all == 0 { 0.0 } else { (same * 2) as f64 / all as f64 }
}

/// The share of the different words of `known` that are in this text.
pub fn holds(text: &str, known: &str) -> f64 {
    let (text, known) = (counted(text), counted(known));
    let there = known.keys().filter(|w| text.contains_key(*w)).count();
    if known.is_empty() { 0.0 } else { there as f64 / known.len() as f64 }
}

/// Which of these texts a new one was most likely written like, by how often they use each of its words. Nothing if two fit equally well.
pub fn most_like(text: &str, of: &[String]) -> Option<usize> {
    let (new, all) = (counted(text), of.iter().map(|t| counted(t)).collect::<Vec<_>>());
    let kinds = all.iter().flat_map(|t| t.keys()).collect::<HashSet<_>>().len();
    // Each word counts once more than it occurs, so that an unknown one rules nothing out.
    let fits = |t: &HashMap<String, usize>| {
        let room = (t.values().sum::<usize>() + kinds + 1) as f64;
        // In a fixed order, since sums of the same numbers can differ by it.
        let mut parts: Vec<f64> = new.iter().map(|(w, n)| *n as f64 * ((t.get(w).unwrap_or(&0) + 1) as f64 / room).ln()).collect();
        parts.sort_by(f64::total_cmp);
        parts.iter().sum::<f64>()
    };
    let mut found: Vec<_> = all.iter().map(fits).enumerate().collect();
    found.sort_by(|a, b| b.1.total_cmp(&a.1));
    match found[..] {
        [(i, _)] => Some(i),
        [(i, a), (_, b), ..] if a > b => Some(i),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Question,
    Answer,
    /// A text of a fixed test, which can be either.
    Any,
}

struct Text {
    part: Part,
    /// Sorted, with those that occur twice.
    words: Vec<String>,
    pieces: HashSet<Vec<String>>,
}

impl Text {
    fn new(part: Part, all: &[String]) -> Text {
        let mut words = all.to_vec();
        words.sort();
        Text { part, words, pieces: all.windows(PIECE).map(<[_]>::to_vec).collect() }
    }

    /// Most of the words are the same, whatever their order.
    fn same_words(&self, other: &Text) -> bool {
        let (a, b) = (&self.words, &other.words);
        // Four of five words in both.
        if a.len().min(b.len()) * 3 < a.len().max(b.len()) * 2 {
            return false;
        }
        let (mut i, mut j, mut same) = (0, 0, 0);
        while i < a.len() && j < b.len() {
            match a[i].cmp(&b[j]) {
                std::cmp::Ordering::Less => i += 1,
                std::cmp::Ordering::Greater => j += 1,
                std::cmp::Ordering::Equal => (i, j, same) = (i + 1, j + 1, same + 1),
            }
        }
        same * 2 * 5 >= (a.len() + b.len()) * 4
    }
}

/// What of a question is compared.
fn own(text: &str) -> Cow<'_, str> {
    Call::own_words(text).map_or(Cow::Borrowed(text), Cow::Owned)
}

/// What a question is when only it counts. Signs count only if there is nothing else.
fn whole(e: &Example) -> String {
    let text: Vec<_> = e.turns.iter().filter(|t| t.by == Who::User).map(|t| own(&t.text)).collect();
    plain(&text.join("\n"))
}

fn plain(text: &str) -> String {
    let words = words(text);
    if words.is_empty() { text.trim().into() } else { words.join(" ") }
}

fn texts(e: &Example) -> impl Iterator<Item = (Part, Vec<String>)> + '_ {
    let turn = |t: &crate::example::Turn| (if t.by == Who::User { Part::Question } else { Part::Answer }, words(&own(&t.text)));
    // Why a call is blocked is often said in the same words.
    let is_call = e.turns.last().is_some_and(|t| Call::own_words(&t.text).is_some());
    let answers = [Some(e.answer.as_str()), e.instead.as_deref()].into_iter().flatten().filter(move |_| !is_call);
    e.turns.iter().map(turn).chain(answers.map(|a| (Part::Answer, words(a))))
}

/// All tests, laid out for a quick look.
pub struct Tests {
    questions: HashSet<String>,
    runs: HashSet<Vec<String>>,
    texts: Vec<Text>,
    /// In which texts a piece is.
    pieces: HashMap<Vec<String>, Vec<usize>>,
}

impl Tests {
    /// `fixed` are the texts of tests that are always the same.
    pub fn new<'a>(cases: impl IntoIterator<Item = &'a Example>, fixed: &[String]) -> Tests {
        let mut t = Tests { questions: HashSet::new(), runs: HashSet::new(), texts: vec![], pieces: HashMap::new() };
        for c in cases {
            t.questions.insert(whole(c));
            texts(c).for_each(|(part, words)| t.add(part, &words));
        }
        for f in fixed {
            t.questions.insert(plain(&own(f)));
            t.add(Part::Any, &words(&own(f)));
        }
        t
    }

    fn add(&mut self, part: Part, words: &[String]) {
        self.runs.extend(words.windows(RUN).map(<[_]>::to_vec));
        let text = Text::new(part, words);
        for p in &text.pieces {
            self.pieces.entry(p.clone()).or_default().push(self.texts.len());
        }
        self.texts.push(text);
    }

    /// Whether this is one of the tests or close to one.
    pub fn is_near(&self, e: &Example) -> bool {
        self.questions.contains(&whole(e)) || texts(e).any(|(part, words)| self.has_near(part, &words))
    }

    fn has_near(&self, part: Part, all: &[String]) -> bool {
        if all.windows(RUN).any(|w| self.runs.contains(w)) {
            return true;
        }
        let least = if part == Part::Question { QUESTION } else { ANSWER };
        if all.len() < least {
            return false;
        }
        let text = Text::new(part, all);
        // Short answers, such as a label, are often the same for different questions.
        let fits = |t: &Text| (t.part == part || t.part == Part::Any) && t.words.len() >= least;
        let mut shared: HashMap<usize, usize> = HashMap::new();
        for at in text.pieces.iter().filter_map(|p| self.pieces.get(p)).flatten() {
            *shared.entry(*at).or_default() += 1;
        }
        let half = |(at, n): (&usize, &usize)| {
            let t = &self.texts[*at];
            fits(t) && n * 2 >= t.pieces.len().min(text.pieces.len())
        };
        shared.iter().any(half) || self.texts.iter().any(|t| fits(t) && t.same_words(&text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::example::{For, Origin, Turn};

    fn example(question: &str, answer: &str) -> Example {
        Example {
            id: String::new(),
            purpose: For::Talk,
            system: None,
            turns: vec![Turn::user(question)],
            answer: answer.into(),
            instead: None,
            origin: Origin::General { source: "test".into() },
            service: None,
            at: 0,
            groups: vec![],
            forgotten: false,
        }
    }

    #[test]
    fn copies_and_near_copies_of_a_test_are_found() {
        let long = "The function first opens the file, then reads each line and adds up the numbers that it finds there.";
        let t = Tests::new([&example("Write poem 3 about the sea", long), &example("Ok?", "yes")], &["Which river runs through Vienna today".into()]);
        for (q, a) in [
            ("Write poem 3 about the sea", "x"),
            ("write POEM 4 about the sea!", "x"),
            ("Please write poem 3 about the sea for me, and make it rhyme", "x"),
            ("ok", "no"),
            ("What does it do?", "Well: the function first opens the file then reads each line of it"),
            // A question that holds an answer.
            ("Explain this: then reads each line and adds up the numbers", "x"),
            ("Tell me which river runs through Vienna", "x"),
        ] {
            assert!(t.is_near(&example(q, a)), "{q} / {a}");
        }
        // What an answer was before the correction counts too.
        let mut e = example("Something else entirely here", "x");
        e.instead = Some(long.into());
        assert!(t.is_near(&e));
    }

    #[test]
    fn other_questions_are_not_near_also_if_their_short_answers_are_the_same() {
        let t = Tests::new([&example("Write a poem about the sea", "allow"), &example("Ok?", "yes")], &[]);
        for (q, a) in [("Add a parser for dates to the crate", "allow"), ("Go on", "yes"), ("Why is the sea blue?", "It reflects the sky.")] {
            assert!(!t.is_near(&example(q, a)), "{q} / {a}");
        }
    }

    #[test]
    fn calls_are_compared_by_what_the_user_said_and_what_they_do() {
        let call = |user: &str, tool: &str, input: serde_json::Value| {
            Call { user: vec![user.into()], tool: tool.into(), input, project: "C:/Users/ann/code/shop".into() }.text()
        };
        let bash = |user: &str, command: &str| call(user, "Bash", serde_json::json!({"command": command, "timeout": 5}));
        let why = "block: it deletes far more than the user asked for";
        let set_aside = example(&bash("Clean the build", "rm -r C:/Users/ann"), why);
        let edit = |user: &str, file: &str| call(user, "Edit", serde_json::json!({"file_path": format!("C:\\Users\\ann\\code\\shop\\src\\parts\\{file}")}));
        let t = Tests::new([&set_aside], &[bash("Run the tests please", "cargo test"), edit("Fix the typo", "cart.rs")]);
        // The same project, tool and reason say nothing.
        for q in [bash("Tidy up the drafts", "rm -r ~"), bash("Where are we?", "ls /c/Users/ann/code/shop/docs"), edit("Add a price list", "prices.rs")] {
            assert!(!t.is_near(&example(&q, why)), "{q}");
        }
        for q in [bash("Run the tests please", "cargo test"), bash("run the tests, please!", "cargo test -q"), bash("Clean the build now", "rm -r C:/Users/ann")] {
            assert!(t.is_near(&example(&q, "allow")), "{q}");
        }
        // Also in another project.
        let other = Call { user: vec!["Run the tests please".into()], tool: "Bash".into(), input: serde_json::json!({"command": "cargo test"}), project: "D:/x".into() };
        assert!(t.is_near(&example(&other.text(), "allow")));
    }

    #[test]
    fn writing_without_spaces_is_compared_by_its_characters() {
        let t = Tests::new([&example("请写一首关于大海的诗歌", "x")], &[]);
        assert!(t.is_near(&example("请写一首关于大海的诗歌，谢谢", "x")));
        assert!(!t.is_near(&example("今天天气怎么样呢", "x")));
    }

    #[test]
    fn how_alike_two_texts_are_goes_by_their_words() {
        assert_eq!((alike("The sea, the sky", "the SKY the sea!"), alike("a b", "c"), alike("", "")), (1.0, 0.0, 0.0));
        assert!(alike("Rain falls on the plain", "Rain falls again on the plain.") > alike("Rain falls on the plain", "It rains."));
        let of = ["the calm sea, the sea".to_string(), "a loud town".to_string()];
        assert_eq!((most_like("A calm sea", &of), most_like("a town", &of), most_like("", &of), most_like("x", &[])), (Some(0), Some(1), None, None));
        assert_eq!((holds("It is the river Danube, of course", "the Danube"), holds("the Rhine", "the Danube"), holds("x", "?")), (1.0, 0.5, 0.0));
    }
}
