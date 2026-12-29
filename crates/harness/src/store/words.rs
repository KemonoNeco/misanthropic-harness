//! How the search in PostgreSQL splits texts into words: runs of letters and numbers, without regard to case and accents, as
//! SQLite does it. PostgreSQL's own way takes `src/store.rs` for one word, which nobody finds by `store`.

use std::collections::BTreeMap;
use std::ops::Range;
use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

/// PostgreSQL counts places in a text only so far, and notes only so many of one word. A longer text gets several parts. From the
/// first number on, a part ends at the next space, and in a piece without one at the second.
const PLACES: (usize, usize) = (16_000, 16_382);
const OF_ONE: (usize, usize) = (250, 255);
/// Bytes of one part, as PostgreSQL counts them. It takes 1 MB.
const BYTES: (usize, usize) = (700_000, 900_000);
/// Bytes of a word that count. Longer ones are data.
const WORD: usize = 400;
/// Words of one piece that are looked for. PostgreSQL takes a few thousand, and what begins with so many is the right one.
const PIECE: usize = 1_000;
/// A piece that is cut has words from before the cut in the next part too, so that what follows each other stays together in one. If
/// they hold one word more often than this, there are fewer of them, and so many are not found in their order.
const AGAIN: usize = 100;
/// How many parts more a text gets at most because pieces without a space are cut. Beyond that, it is data, such as a large table. The
/// words of it count, but no longer all of their order.
const MORE: usize = 100;

/// The words of a text, each with its place.
fn split(text: &str) -> Vec<(Range<usize>, String)> {
    let is_part = |c: char| c.is_alphanumeric() || is_combining_mark(c);
    let mut all = vec![];
    let mut from = None;
    for (at, c) in text.char_indices().chain([(text.len(), ' ')]) {
        match (from, is_part(c)) {
            (None, true) => from = Some(at),
            (Some(start), false) => {
                from = None;
                let word = text[start..at].nfd().filter(|c| !is_combining_mark(*c)).flat_map(char::to_lowercase);
                let mut word: String = word.filter(|c| c.is_alphanumeric()).collect();
                word.truncate(word.floor_char_boundary(WORD));
                if !word.is_empty() {
                    all.push((start..at, word));
                }
            }
            _ => {}
        }
    }
    all
}

#[derive(Default)]
struct Part<'a> {
    /// Each word with its places.
    words: BTreeMap<&'a str, Vec<usize>>,
    places: usize,
    bytes: usize,
}

impl<'a> Part<'a> {
    fn add(&mut self, word: &'a str) {
        self.places += 1;
        self.bytes += word.len() + 5;
        let at = self.words.entry(word).or_default();
        if self.places <= PLACES.1 && at.len() < OF_ONE.1 {
            at.push(self.places);
        } else if at.is_empty() {
            at.push(PLACES.1 + 1);
        }
    }

    fn has(&self, word: &str) -> usize {
        self.words.get(word).map_or(0, Vec::len)
    }

    fn holds(&self, other: &Part) -> bool {
        other.words.iter().all(|(w, at)| self.words.get(w).is_some_and(|own| at.iter().all(|n| own.binary_search(n).is_ok())))
    }

    fn written(&self) -> String {
        let one = |(word, at): (&&str, &Vec<usize>)| {
            format!("'{word}':{}", at.iter().map(usize::to_string).collect::<Vec<_>>().join(","))
        };
        self.words.iter().map(one).collect::<Vec<_>>().join(" ")
    }
}

/// One that goes on with a piece can hold nothing new, if a word comes again and again.
fn keep<'a>(parts: &mut Vec<Part<'a>>, part: Part<'a>, goes_on: bool) {
    if !goes_on || parts.last().is_none_or(|last| !last.holds(&part)) {
        parts.push(part);
    }
}

/// The words of a text for the column that is searched, in one or more parts.
pub(super) fn vectors(text: &str) -> Vec<String> {
    let words = split(text);
    let (mut parts, mut part) = (Vec::<Part>::new(), Part::default());
    // Where the piece without a space began, and whether this part goes on with one that was cut.
    let (mut piece, mut goes_on, mut end, mut more) = (0, false, 0, 0);
    for (i, (range, word)) in words.iter().enumerate() {
        // At a space if there is one, since what stands between spaces is looked for as a whole.
        let is_new = text[end..range.start].contains(char::is_whitespace);
        end = range.end;
        if is_new {
            piece = i;
        }
        let is_full = |of: fn((usize, usize)) -> usize| part.places >= of(PLACES) || part.has(word) >= of(OF_ONE);
        let is_large = |of: fn((usize, usize)) -> usize| part.bytes >= of(BYTES);
        if is_new && (is_full(|n| n.0) || is_large(|n| n.0)) || is_large(|n| n.1) || more < MORE && is_full(|n| n.1) {
            let (mut again, mut from) = (Part::default(), i);
            while from > piece && i - from < PIECE && again.has(&words[from - 1].1) < AGAIN && again.bytes < BYTES.0 / 2 {
                from -= 1;
                again.add(&words[from].1);
            }
            let mut next = Part::default();
            words[from..i].iter().for_each(|(_, w)| next.add(w));
            let before = parts.len();
            keep(&mut parts, std::mem::replace(&mut part, next), goes_on);
            more += if is_new { 0 } else { parts.len() - before };
            goes_on = from < i;
        }
        part.add(word);
    }
    if part.places > 0 {
        keep(&mut parts, part, goes_on);
    }
    parts.iter().map(Part::written).collect()
}

/// One thing that is looked for: a word, or several that have to follow each other as in `store.rs`.
#[derive(Clone, Debug)]
pub(crate) struct Term {
    text: String,
    words: Vec<String>,
    /// Longer words count too.
    begins: bool,
}

impl Term {
    pub fn new(text: &str, begins: bool) -> Term {
        Term { text: text.into(), words: split(text).into_iter().map(|(_, w)| w).collect(), begins }
    }

    /// For SQLite. In quotes, so that nothing is taken for a command of the search.
    pub(super) fn quoted(&self) -> String {
        format!("\"{}\"{}", self.text.replace('"', "\"\""), if self.begins { "*" } else { "" })
    }

    /// For PostgreSQL. Nothing if there is no word in it.
    pub(super) fn query(&self) -> Option<String> {
        let all = self.words.iter().take(PIECE).map(|w| format!("'{w}'")).collect::<Vec<_>>().join(" <-> ");
        (!self.words.is_empty()).then(|| format!("({all}{})", if self.begins && self.words.len() <= PIECE { ":*" } else { "" }))
    }

    /// How many words of the text are this, from the first of these on.
    fn at(&self, words: &[(Range<usize>, String)]) -> Option<usize> {
        let (last, before) = self.words.split_last()?;
        let is = words.len() >= self.words.len()
            && before.iter().zip(words).all(|(w, (_, is))| w == is)
            && { let is = &words[before.len()].1; if self.begins { is.starts_with(last.as_str()) } else { is == last } };
        is.then_some(self.words.len())
    }
}

/// The part of a text, of so many words, that holds the most of these.
pub(super) fn snippet(text: &str, terms: &[Term], most: usize) -> String {
    let words = split(text);
    let hits: Vec<(usize, usize, usize)> = (0..words.len())
        .flat_map(|at| terms.iter().enumerate().map(move |(n, t)| (at, n, t)))
        .filter_map(|(at, n, t)| t.at(&words[at..]).map(|len| (at, at + len, n)))
        .collect();
    let mut best = (0, 0..0);
    for (i, (from, ..)) in hits.iter().enumerate() {
        let inside = hits[i..].iter().take_while(|(at, ..)| *at < from + most).filter(|(_, end, _)| *end <= from + most);
        let (mut found, mut end) = (vec![false; terms.len()], *from);
        for (_, to, n) in inside {
            found[*n] = true;
            end = end.max(*to);
        }
        let count = found.iter().filter(|f| **f).count();
        if count > best.0 {
            best = (count, *from..end);
        }
    }
    // As much before it as after it, as far as there is some.
    let (from, end) = (best.1.start, best.1.end);
    let start = from.saturating_sub(most.saturating_sub(end - from) / 2).min(words.len().saturating_sub(most));
    let last = (start + most).min(words.len());
    let cut_from = if start == 0 { 0 } else { words[start].0.start };
    let cut_to = if last == words.len() { text.len() } else { words[last - 1].0.end };
    let mark = |cut: bool| if cut { " … " } else { "" };
    format!("{}{}{}", mark(start > 0), &text[cut_from..cut_to], mark(last < words.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        split(text).into_iter().map(|(_, w)| w).collect()
    }

    #[test]
    fn words_are_split_as_sqlite_splits_them() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE VIRTUAL TABLE t USING fts5(x); CREATE VIRTUAL TABLE v USING fts5vocab(t, instance)").unwrap();
        let texts = [
            "src/store.rs:42 C:\\Users\\me --no-verify snake_case CamelCase a.b.c",
            "Über Größe naïve Crème brûlée ÅNGSTRÖM Ærø Łódź İstanbul",
            "Привет мир Ёлка Ελληνικά 東京都 テスト 한국어 x² ½ 3.14 1,000",
            "don't it's 'quoted' \"double\" <tag> & * ( ) | ! :* e\u{301}cole \u{0}nul",
        ];
        for text in texts {
            db.execute_batch("DELETE FROM t").unwrap();
            db.execute("INSERT INTO t VALUES(?1)", [text]).unwrap();
            let mut q = db.prepare("SELECT term FROM v ORDER BY offset").unwrap();
            let theirs: Vec<String> = q.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
            let theirs: Vec<String> = theirs.iter().map(|w| words(w).concat()).collect();
            assert_eq!(words(text), theirs, "{text}");
        }
    }

    #[test]
    fn a_long_text_gets_parts_and_what_belongs_together_stays_so() {
        assert_eq!(vectors("b a.b"), ["'a':2 'b':1,3"]);
        assert!(vectors("-- !").is_empty());
        let text = "the store.rs ".repeat(20_000);
        let parts = vectors(&text);
        assert!(parts.len() >= 20_000 / 251 && parts.iter().all(|p| p.len() < 1_000_000), "{}", parts.len());
        let first = parts[1].split(' ').next().unwrap();
        assert!(first.starts_with("'rs':") && !first.contains(":1,"), "{first}");
        // Nothing but one long piece.
        let parts = vectors(&"a.".repeat(100_000));
        assert_eq!(parts.len(), 1);
        assert!(vectors(&"x".repeat(5_000_000))[0].len() < 500);
    }

    /// Whether some part has these words one after the other, as PostgreSQL looks for them.
    fn follow(parts: &[String], piece: &str) -> bool {
        let words = words(piece);
        parts.iter().any(|part| {
            let places: BTreeMap<&str, Vec<usize>> = part.split(' ').filter_map(|w| w.split_once(':')).map(|(w, at)| {
                (w.trim_matches('\''), at.split(',').map(|n| n.parse().unwrap()).collect())
            }).collect();
            let at = |w: &String| places.get(w.as_str()).cloned().unwrap_or_default();
            at(&words[0]).iter().any(|first| words.iter().enumerate().all(|(i, w)| at(w).contains(&(first + i))))
        })
    }

    #[test]
    fn what_follows_each_other_is_found_late_in_a_long_piece_without_spaces() {
        let numbers = |from: usize, n: usize| (from..from + n).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
        // More words than there are places, more bytes than fit into a part, and one word again and again.
        let many = numbers(10_000, 60_000);
        let large = (0..9_000).map(|i| format!("{}{i}", "x".repeat(300))).collect::<Vec<_>>().join(".");
        let zeros = (0..5_000).map(|i| format!("0,0,{i},0;")).collect::<String>();
        let [m, l, z] = [&many, &large, &zeros].map(|t| vectors(t));
        for from in (10_000..69_000).step_by(499) {
            assert!(follow(&m, &numbers(from, 3)), "{from}");
        }
        // As much as is looked for.
        assert!(follow(&m, &numbers(25_700, PIECE)) && follow(&m, &numbers(69_000, PIECE)));
        for i in (0..8_999).step_by(97) {
            let x = "x".repeat(300);
            assert!(follow(&l, &format!("{x}{i}.{x}{}", i + 1)), "{i}");
        }
        for i in (100..4_999).step_by(97) {
            assert!(follow(&z, &format!("0,{i},0;0,0,{},0", i + 1)), "{i}");
        }
        // A large table gets not many more parts than it has to.
        let table = (0..200_000).map(|i| format!("0,0,{},0;", i % 5_000)).collect::<String>();
        assert!(vectors(&table).len() < 120, "{}", vectors(&table).len());
        for parts in [m, l, z] {
            let places = |p: &String| p.split([':', ',']).filter_map(|n| n.split(' ').next()?.parse::<usize>().ok()).max();
            assert!(parts.len() < 200 && parts.iter().all(|p| p.len() < 1_000_000 && places(p) < Some(16_384)), "{}", parts.len());
        }
    }

    #[test]
    fn the_part_that_is_shown_holds_the_most_of_the_words() {
        let text = format!("walnut {} the walnut in store.rs is here {}", "one ".repeat(60), "two ".repeat(60));
        let show = |all: &[(&str, bool)], most| snippet(&text, &all.iter().map(|(t, b)| Term::new(t, *b)).collect::<Vec<_>>(), most);
        let both = show(&[("Walnut", false), ("store.rs", false)], 10);
        assert!(both.contains("the walnut in store.rs is") && both.starts_with(" … ") && both.ends_with(" … "), "{both}");
        assert_eq!(show(&[("wal", true)], 3), "walnut one one … ");
        assert_eq!(snippet("short, walnut!", &[Term::new("walnut", false)], 30), "short, walnut!");
        assert_eq!(snippet("", &[Term::new("x", false)], 30), "");
        assert!(show(&[("zebra", false)], 4).starts_with("walnut one"));
    }
}
