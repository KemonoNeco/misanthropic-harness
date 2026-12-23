//! What the library reads of a PDF's fonts with parsers of its own. Those follow lists within lists without an end and
//! give every code of a range a place in a map, either of which would end the program. So they never get what is in the
//! file: it is read here, without recursion, and written anew with only what the library looks for.

use super::{at, name_at, skip, unpacked};
use pdf_extract::{Dictionary, Document, Object, ObjectId};
use std::collections::HashMap;

/// Codes that one map may give text to, which is as many as Unicode has.
const CODES: usize = 0x11_0000;
/// Bytes that one map may take once written anew, and all of them together.
const ONE: usize = 16_000_000;
const TOGETHER: usize = 200_000_000;

const TOO_MANY: &str = "This PDF is not read, since a font in it maps too many codes.";

enum Token<'a> {
    Text(Vec<u8>),
    Int(i64),
    Name(Vec<u8>),
    Word(&'a [u8]),
    /// `[` or `{`, and what closes them.
    Open,
    Close,
    Other,
}

/// The words of a map or a font program, one after another. Nothing in here goes deeper for what is nested.
struct Tokens<'a> {
    bytes: &'a [u8],
    i: usize,
}

impl Tokens<'_> {
    /// The text in brackets that begins here. Brackets inside it belong to it.
    fn literal(&mut self) -> Vec<u8> {
        let (mut text, mut open) = (Vec::new(), 0usize);
        while let Some(&b) = self.bytes.get(self.i) {
            self.i += 1;
            match b {
                b'(' => open += 1,
                b')' => open = open.saturating_sub(1),
                b'\\' => {
                    let Some(&c) = self.bytes.get(self.i) else { break };
                    self.i += 1;
                    match c {
                        b'n' => text.push(b'\n'),
                        b'r' => text.push(b'\r'),
                        b't' => text.push(b'\t'),
                        b'b' => text.push(8),
                        b'f' => text.push(12),
                        b'0'..=b'7' => {
                            let mut n = u32::from(c - b'0');
                            for _ in 0..2 {
                                let Some(d @ b'0'..=b'7') = self.bytes.get(self.i) else { break };
                                n = n * 8 + u32::from(d - b'0');
                                self.i += 1;
                            }
                            text.push(n as u8);
                        }
                        b'\r' | b'\n' => {}
                        c => text.push(c),
                    }
                    continue;
                }
                _ => {}
            }
            if open == 0 {
                break;
            }
            // The first bracket only starts it.
            if !(b == b'(' && open == 1 && text.is_empty()) {
                text.push(b);
            }
        }
        text
    }

    /// The bytes that are written as hex digits from here to `>`.
    fn hex(&mut self) -> Vec<u8> {
        let (mut text, mut high) = (Vec::new(), None);
        while let Some(&b) = self.bytes.get(self.i) {
            self.i += 1;
            if b == b'>' {
                break;
            }
            let Some(d) = (b as char).to_digit(16) else { continue };
            match high.take() {
                Some(h) => text.push(h << 4 | d as u8),
                None => high = Some(d as u8),
            }
        }
        text.extend(high.map(|h| h << 4));
        text
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        self.i = skip(self.bytes, self.i);
        let b = *self.bytes.get(self.i)?;
        let next = self.bytes.get(self.i + 1);
        Some(match b {
            b'<' | b'>' if next == Some(&b) => {
                self.i += 2;
                Token::Other
            }
            b'<' => {
                self.i += 1;
                Token::Text(self.hex())
            }
            b'(' => Token::Text(self.literal()),
            b'/' => {
                let (name, end) = name_at(self.bytes, self.i);
                self.i = end;
                Token::Name(name)
            }
            b'[' | b'{' | b']' | b'}' | b')' | b'>' => {
                self.i += 1;
                match b {
                    b'[' | b'{' => Token::Open,
                    b']' | b'}' => Token::Close,
                    _ => Token::Other,
                }
            }
            _ => {
                let ends = |b: &u8| b.is_ascii_whitespace() || *b == 0 || b"()<>[]{}/%".contains(b);
                let rest = &self.bytes[self.i..];
                let word = &rest[..rest.iter().position(ends).unwrap_or(rest.len())];
                self.i += word.len();
                let number = std::str::from_utf8(word).ok().and_then(|w| w.parse().ok());
                number.map_or(Token::Word(word), Token::Int)
            }
        })
    }
}

fn hex(to: &mut Vec<u8>, text: &[u8]) {
    let digit = |d: u8| b"0123456789abcdef"[usize::from(d)];
    to.push(b'<');
    to.extend(text.iter().flat_map(|b| [digit(b >> 4), digit(b & 15)]));
    to.push(b'>');
}

/// A map written anew, with the number of codes that it gives something to. Each entry is a section of its own.
fn map(data: &[u8]) -> Option<(Vec<u8>, usize)> {
    let mut out = b"begincmap\n".to_vec();
    let mut codes = 0usize;
    let mut tokens = Tokens { bytes: data, i: 0 };
    while let Some(token) = tokens.next() {
        let Token::Word(word) = token else { continue };
        let kind: &[u8] = match word {
            b"beginbfchar" => b"bfchar",
            b"beginbfrange" => b"bfrange",
            b"begincodespacerange" => b"codespacerange",
            b"begincidrange" => b"cidrange",
            _ => continue,
        };
        while let Some(Token::Text(first)) = tokens.next() {
            let Some(Token::Text(second)) = tokens.next() else { break };
            out.extend([b"1 begin", kind, b" "].concat());
            hex(&mut out, &first);
            hex(&mut out, &second);
            // As the library reads them.
            let code = |t: &[u8]| t.iter().fold(0u32, |c, b| c << 8 | u32::from(*b));
            match kind {
                b"bfchar" => codes += 1,
                b"codespacerange" => codes += 1,
                b"cidrange" => {
                    let Some(Token::Int(to)) = tokens.next() else { return Some((b"begincmap\n".to_vec(), 0)) };
                    out.extend(format!(" {to}").bytes());
                    codes += 1;
                }
                _ => match tokens.next() {
                    Some(Token::Text(to)) => {
                        hex(&mut out, &to);
                        let (from, to) = (code(&first), code(&second));
                        codes = codes.saturating_add(to.checked_sub(from).map_or(0, |n| (n as usize).saturating_add(1)));
                    }
                    Some(Token::Open) => {
                        out.push(b'[');
                        while let Some(Token::Text(to)) = tokens.next() {
                            hex(&mut out, &to);
                            codes += 1;
                            if codes > CODES || out.len() > ONE {
                                return None;
                            }
                        }
                        out.push(b']');
                    }
                    _ => break,
                },
            }
            out.extend([b" end", kind, b"\n"].concat());
            if codes > CODES || out.len() > ONE {
                return None;
            }
        }
    }
    out.extend(b"endcmap\n");
    Some((out, codes))
}

/// The encoding of a Type 1 font program, which is all that the library takes from it. It stands before `eexec`, and
/// what comes after that is binary.
fn program(data: &[u8]) -> Option<(Vec<u8>, usize)> {
    // Never empty, which the library does not take.
    let mut out = b"begin\n".to_vec();
    let (mut depth, mut inside) = (0usize, false);
    let mut last = [None, None];
    for token in (Tokens { bytes: data, i: 0 }) {
        match &token {
            Token::Word(b"eexec") => break,
            Token::Open => depth += 1,
            Token::Close => depth = depth.saturating_sub(1),
            // What a procedure holds is not done here.
            _ if depth > 0 => continue,
            Token::Word(b"array") if matches!(&last, [Some(Token::Name(n)), Some(Token::Int(_))] if n == b"Encoding") => {
                out.extend(b"/Encoding 256 array\n");
                inside = true;
            }
            Token::Word(b"put") if inside => {
                if let [Some(Token::Int(code @ 0..=255)), Some(Token::Name(name))] = &last {
                    out.extend(format!("dup {code} /").bytes());
                    for b in name {
                        match b.is_ascii_alphanumeric() || b"._".contains(b) {
                            true => out.push(*b),
                            false => out.extend(format!("#{b:02x}").bytes()),
                        }
                    }
                    out.extend(b" put\n");
                }
            }
            Token::Word(b"def") if inside => {
                out.extend(b"def\n");
                inside = false;
            }
            _ => {}
        }
        if out.len() > ONE {
            return None;
        }
        let [_, second] = last;
        last = [second, Some(token)];
    }
    Some((out, 0))
}

/// Writes anew every stream in the file that a font could give to one of those parsers. Says what each of them costs a
/// page that uses it: the codes that it maps, and a little for its length.
pub fn rewrite(doc: &mut Document) -> Result<HashMap<ObjectId, usize>, &'static str> {
    // Every dictionary, since a font can stand anywhere: in a page, a form, or what they inherit.
    let mut found = Vec::new();
    let mut todo: Vec<&Object> = doc.objects.values().collect();
    while let Some(object) = todo.pop() {
        let dict = match object {
            Object::Dictionary(d) => d,
            Object::Stream(s) => &s.dict,
            Object::Array(a) => {
                todo.extend(a);
                continue;
            }
            _ => continue,
        };
        for (key, value) in dict.iter() {
            todo.push(value);
            if matches!(key.as_slice(), b"ToUnicode" | b"Encoding" | b"FontFile") {
                if let Ok((Some(id), Object::Stream(_))) = doc.dereference(value) {
                    found.push((key.as_slice() != b"FontFile", id));
                }
            }
        }
    }
    found.sort_unstable();
    found.dedup();
    let (mut costs, mut all) = (HashMap::new(), 0);
    for (is_map, id) in found {
        let Ok(stream) = doc.get_object_mut(id).and_then(Object::as_stream_mut) else { continue };
        let data = unpacked(stream);
        let (new, codes) = if is_map { map(&data) } else { program(&data) }.ok_or(TOO_MANY)?;
        all += new.len();
        if all > TOGETHER {
            return Err(TOO_MANY);
        }
        costs.insert(id, codes + new.len() / 64);
        stream.dict.remove(b"Filter");
        stream.dict.remove(b"DecodeParms");
        stream.set_content(new);
    }
    Ok(costs)
}

/// What the library keeps for a font once it has loaded it, roughly counted in entries of its maps.
pub fn cost(doc: &Document, font: &Dictionary, costs: &HashMap<ObjectId, usize>) -> usize {
    let stream = |from: &Dictionary, key: &[u8]| {
        let id = from.get(key).ok().and_then(|o| doc.dereference(o).ok()).and_then(|(id, _)| id);
        id.and_then(|id| costs.get(&id)).copied().unwrap_or(0)
    };
    let dict = |from, key: &[u8]| at(doc, from, key).and_then(|o| o.as_dict().ok());
    let list = |from, key: &[u8]| at(doc, from, key).and_then(|o| o.as_array().ok());
    let length = |from, key: &[u8]| list(from, key).map_or(0, Vec::len);
    // The tables of 256 codes that every simple font has.
    let mut all = 300 + stream(font, b"ToUnicode") + stream(font, b"Encoding") + length(font, b"Widths");
    all += dict(font, b"Encoding").map_or(0, |e| length(e, b"Differences"));
    all += dict(font, b"FontDescriptor").map_or(0, |d| stream(d, b"FontFile"));
    let part = list(font, b"DescendantFonts").and_then(|d| doc.dereference(d.first()?).ok()?.1.as_dict().ok());
    // The widths of a CID font can name the same list again and again.
    for width in part.and_then(|p| list(p, b"W")).into_iter().flatten() {
        let inner = doc.dereference(width).ok().and_then(|(_, o)| o.as_array().ok());
        all = all.saturating_add(1 + inner.map_or(0, Vec::len));
    }
    all
}
