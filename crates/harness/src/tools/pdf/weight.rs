//! The most memory that the library takes for an object, or for the drawing of a page. A few bytes can take a thousand times as much: each
//! list has room for four objects at once and doubles that when it is full, and `+1+1` are two numbers.

use super::{name_at, skip};
use pdf_extract::{Dictionary, Object};

/// Bytes that the objects of a file may take in memory.
pub const ROOM: usize = 2_000_000_000;
/// What an object takes by itself.
pub const NODE: usize = size_of::<Object>();
/// What the smallest piece of memory takes, and what a list or map needs besides its entries.
const PIECE: usize = 32;
const MAP: usize = 4 * PIECE + 100;
/// A step of a drawing in its list, with its name.
const STEP: usize = 2 * 48 + PIECE;

/// The room of a list that grew to so many.
fn list(entries: usize) -> usize {
    PIECE + entries.next_power_of_two().max(4) * NODE
}

fn map(entries: usize) -> usize {
    MAP + (2 * entries).max(4) * (PIECE + NODE + 24)
}

/// The memory for an object that is there, with its place among all of them.
pub fn heft(object: &Object) -> usize {
    4 * NODE + within(object)
}

fn within(object: &Object) -> usize {
    let of = |d: &Dictionary| map(d.len()) + d.iter().map(|(k, v)| PIECE + k.capacity() + within(v)).sum::<usize>();
    match object {
        Object::Array(a) => PIECE + a.capacity() * NODE + a.iter().map(within).sum::<usize>(),
        Object::Dictionary(d) => of(d),
        Object::Stream(s) => of(&s.dict) + PIECE + s.content.capacity(),
        Object::String(s, _) | Object::Name(s) => PIECE + s.capacity(),
        _ => 0,
    }
}

/// How many numbers and words stand here without a space between them, and how many words of them.
fn count(run: &[u8]) -> (usize, usize) {
    let (mut all, mut words, mut length) = (0, 0, 0);
    let (mut in_number, mut has_point) = (false, false);
    for b in run {
        let is_new = match b {
            b'0'..=b'9' => !in_number,
            b'.' => !in_number || has_point,
            b'+' | b'-' => true,
            _ => {
                // Such as `nulltrue`.
                length = if in_number || all == 0 { 0 } else { length + 1 };
                words += usize::from(length == 0);
                all += usize::from(length % 4 == 0);
                (in_number, has_point) = (false, false);
                continue;
            }
        };
        all += usize::from(is_new);
        has_point = *b == b'.' || (has_point && !is_new);
        in_number = true;
    }
    (all, words)
}

/// The same for an object that is still to be read from here, with all that is in it.
pub fn extent(bytes: &[u8], at: usize) -> usize {
    4 * NODE + read(bytes, at, false)
}

/// The same for the drawing of a page.
pub fn drawing(bytes: &[u8]) -> usize {
    read(bytes, 0, true)
}

/// The parser gives up below this.
const DEEPEST: usize = 100;

fn read(bytes: &[u8], at: usize, is_drawing: bool) -> usize {
    // Each list or map that is open, and how many objects are in it so far. In a map, every other one is a key.
    let mut open: Vec<(bool, usize)> = vec![];
    let close = |(is_map, n): (bool, usize)| if is_map { map(n.div_ceil(2)) } else { list(n) };
    // Whole numbers right before this, and objects of a drawing that no step has yet.
    let (mut i, mut room, mut whole, mut given) = (at, 0usize, 0, 0);
    loop {
        i = skip(bytes, i);
        let Some(first) = bytes.get(i).filter(|_| open.len() <= DEEPEST) else {
            return room + open.into_iter().map(close).sum::<usize>() + list(given);
        };
        let two = bytes.get(i..i + 2).unwrap_or_default();
        let from = i;
        let is_text = matches!(first, b'/' | b'(') || (*first == b'<' && two != b"<<");
        let (mut objects, mut steps, mut opens) = (1, 0, None);
        i = match first {
            b'[' => {
                opens = Some((false, 0));
                i + 1
            }
            b'<' if two == b"<<" => {
                opens = Some((true, 0));
                i + 2
            }
            // Text in hex can have spaces in it.
            b'<' => i + 1 + bytes[i + 1..].iter().take_while(|b| **b != b'>').count() + 1,
            b']' | b'>' => {
                objects = 0;
                room += open.pop().map_or(0, close);
                i + if two == b">>" { 2 } else { 1 }
            }
            b'(' => {
                let (mut deep, mut j) = (1, i + 1);
                while let Some(b) = bytes.get(j).filter(|_| deep > 0) {
                    match b {
                        b'\\' => j += 1,
                        b'(' => deep += 1,
                        b')' => deep -= 1,
                        _ => {}
                    }
                    j += 1;
                }
                j
            }
            b'/' => name_at(bytes, i).1,
            _ => {
                let end = i + 1 + bytes[i + 1..].iter().take_while(|b| !b.is_ascii_whitespace() && !b"\0()<>[]{}/%".contains(b)).count();
                (objects, steps) = count(&bytes[i..end]);
                end
            }
        };
        i = i.min(bytes.len());
        let run = &bytes[from..i];
        if is_text {
            room += PIECE + 2 * run.len();
        }
        let has = open.last_mut().map_or(&mut given, |(_, n)| n);
        if run == b"R" && whole >= 2 {
            // `7 0 R` is one object, and two of its parts were counted.
            *has -= 1;
        } else {
            *has += objects;
        }
        whole = if run.iter().all(u8::is_ascii_digit) { whole + 1 } else { 0 };
        if let Some(new) = opens {
            open.push(new);
        } else if open.is_empty() && !is_drawing {
            return room;
        }
        if open.is_empty() && steps > 0 {
            room += steps * (STEP + PIECE + list(0)) + if given > 5 { list(given) } else { 0 };
            given = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sizes are what the library was measured to take at its peak for such a list of 60 000, for each entry.
    #[test]
    fn short_text_that_takes_much_memory_is_counted_as_such() {
        let each = |entry: &str| extent(format!("[{}]", entry.repeat(60_000)).as_bytes(), 0) / 60_000;
        for (entry, least) in [("[]", 623), ("+1", 127), (".1", 127), ("/", 161), ("()", 127), ("null", 123), ("1null", 252), ("1.2.3", 252), ("[[]]", 1115), ("<</A 1>>", 675)] {
            let n = each(entry);
            assert!((least..3 * least).contains(&n), "{entry}: {n}");
        }
        // As a list that is there, but for spaces and places that lead to objects.
        assert!(each("7 0 R ") < 200 && each("1000 ") < 200);
        let steps = |step: &str| drawing(step.repeat(60_000).as_bytes()) / 60_000;
        for (step, least) in [("q ", 580), ("1 1 1 1 1 l ", 1060), ("+1+1+1+1+1l ", 1060), ("1q", 580), ("[]q ", 1076)] {
            let n = steps(step);
            assert!((least..3 * least).contains(&n), "{step}: {n}");
        }
        // What does not end counts too, and so does what a wrong end would take away.
        assert!(extent(format!("[{}", "1 ".repeat(60_000)).as_bytes(), 0) > 60_000 * 127);
        assert!(extent(format!("[{}{}", "1 ".repeat(60_000), "R ".repeat(60_000)).as_bytes(), 0) > 60_000 * 127);
        assert!(extent("[".repeat(1000).as_bytes(), 0) > 100 * 500);
    }
}
