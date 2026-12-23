//! The text of PDF files. Pictures in them, such as scanned pages, are not shown.

use flate2::bufread::{DeflateDecoder, ZlibDecoder};
use pdf_extract::content::Content;
use pdf_extract::{output_doc_page, Dictionary, Document, Object, ObjectId, PlainTextOutput, Stream};
use std::io::{self, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use weezl::{decode::Decoder, BitOrder};

/// Pages that one call shows, and those that a file may have to be shown without saying which.
const MOST: u32 = 20;
const WHOLE: u32 = 10;

pub fn is_one(bytes: &[u8]) -> bool {
    bytes.starts_with(b"%PDF-")
}

/// The first and last page in a text such as `3` or `1-5`.
fn range(text: &str) -> Option<(u32, u32)> {
    let (first, last) = text.split_once('-').unwrap_or((text, text));
    let (first, last) = (first.trim().parse().ok()?, last.trim().parse().ok()?);
    (1 <= first && first <= last && last - first < MOST).then_some((first, last))
}

/// Whether `pages` is an argument that can be right for some file.
pub fn check(pages: &str) -> Result<(), String> {
    range(pages).map(|_| ()).ok_or(format!("pages must be a page or a range such as 1-5, of at most {MOST} pages."))
}

/// The library panics on some files.
fn careful<T>(f: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(f)).ok()
}

/// Bytes that one stream of a file may unpack to, and all of them together. The library unpacks without a limit, and a
/// program that runs out of memory ends.
const STREAM: usize = 100_000_000;
const ALL: usize = 4_000_000_000;
/// Filters that one stream may have on top of each other. Real files have one or two.
const FILTERS: usize = 4;

/// Memory with an end.
#[derive(Default)]
struct Bounded {
    bytes: Vec<u8>,
    full: bool,
}

impl Write for Bounded {
    fn write(&mut self, more: &[u8]) -> io::Result<usize> {
        self.full |= self.bytes.len() + more.len() > STREAM;
        if self.full {
            return Err(io::Error::other("too much"));
        }
        self.bytes.extend_from_slice(more);
        Ok(more.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

type Unpack<'a> = &'a dyn Fn(&mut Bounded);

/// What the words in a file say about how it is packed. They stand in the open, also in an encrypted file.
#[derive(Default)]
struct Packing {
    flate: bool,
    lzw: bool,
    ascii: bool,
    /// The most filters on top of each other.
    layers: usize,
    encrypted: bool,
    /// Some objects are packed together in streams.
    in_streams: bool,
    /// The table of places has columns with which the library would fill the memory.
    wrong_table: bool,
}

/// The name after a slash at `at`, and where it ends. `#61` in it stands for the letter a.
fn name_at(bytes: &[u8], at: usize) -> (Vec<u8>, usize) {
    let (mut name, mut i) = (Vec::new(), at + 1);
    while let Some(&b) = bytes.get(i).filter(|b| !b.is_ascii_whitespace() && **b != 0 && !b"()<>[]{}/%".contains(b)) {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        let escaped = hex.filter(|_| b == b'#');
        name.push(escaped.unwrap_or(b));
        i += if escaped.is_some() { 3 } else { 1 };
    }
    (name, i)
}

/// Skips space and comments.
fn skip(bytes: &[u8], mut i: usize) -> usize {
    while let Some(b) = bytes.get(i) {
        if *b == b'%' {
            i += bytes[i..].iter().position(|b| matches!(b, b'\n' | b'\r')).unwrap_or(bytes.len() - i);
        } else if b.is_ascii_whitespace() || *b == 0 {
            i += 1;
        } else {
            break;
        }
    }
    i
}

impl Packing {
    fn of(bytes: &[u8]) -> Packing {
        let (mut p, mut i) = (Packing { layers: 1, ..Packing::default() }, 0);
        while let Some(at) = bytes[i..].iter().position(|b| *b == b'/') {
            let (name, end) = name_at(bytes, i + at);
            i = end;
            match name.as_slice() {
                b"FlateDecode" => p.flate = true,
                b"LZWDecode" => p.lzw = true,
                b"ASCII85Decode" => p.ascii = true,
                b"Encrypt" => p.encrypted = true,
                b"ObjStm" => p.in_streams = true,
                b"Filter" => p.layers = p.layers.max(count_names(bytes, end)),
                b"W" => p.wrong_table |= is_wrong_table(bytes, end),
                _ => {}
            }
        }
        p
    }

    /// Whether what is packed here stays within bounds, whichever filters it has. `all` is what is left for the file.
    fn fits(&self, data: &[u8], layers: usize, all: &mut usize) -> bool {
        let flate = |to: &mut Bounded| {
            let _ = io::copy(&mut ZlibDecoder::new(data), to);
            // As the library does it.
            if to.bytes.is_empty() && !to.full && data.len() > 2 {
                let _ = io::copy(&mut DeflateDecoder::new(&data[2..]), to);
            }
        };
        let lzw = |to: &mut Bounded, mut d: Decoder| _ = d.into_stream(to).decode_all(data);
        let ways: [(bool, Unpack); 4] = [
            (self.flate, &flate),
            (self.lzw, &|to| lzw(to, Decoder::with_tiff_size_switch(BitOrder::Msb, 8))),
            (self.lzw, &|to| lzw(to, Decoder::new(BitOrder::Msb, 8))),
            (self.ascii, &|to| from_ascii(data, to)),
        ];
        ways.iter().filter(|(used, _)| *used).all(|(_, unpack)| {
            let mut to = Bounded::default();
            unpack(&mut to);
            // Each try counts, since a file can have millions of streams.
            let Some(left) = all.checked_sub(to.bytes.len() + 5000).filter(|_| !to.full) else { return false };
            *all = left;
            layers <= 1 || to.bytes.is_empty() || self.fits(&to.bytes, layers - 1, all)
        })
    }

    /// Why the library must not get this file, if so.
    fn refuses(&self, bytes: &[u8]) -> Option<&'static str> {
        const TOO_MUCH: &str = "This PDF is not read, since it would unpack to too much.";
        if self.wrong_table || self.layers > FILTERS {
            return Some(TOO_MUCH);
        }
        if self.encrypted && self.in_streams {
            // How much they unpack to shows only after the library has unpacked them.
            return Some("This PDF is encrypted in a way that is not supported. Ask the user for a copy without encryption.");
        }
        let (mut i, mut all) = (0, ALL);
        while let Some(at) = bytes[i..].windows(6).position(|w| w == b"stream") {
            i += at + 6;
            let mut from = i + bytes[i..].iter().take_while(|b| matches!(b, b' ' | b'\t')).count();
            from += match &bytes[from..] {
                [b'\r', b'\n', ..] => 2,
                [b'\r' | b'\n', ..] => 1,
                _ => continue,
            };
            // Where it ends is not sure. What comes after it changes nothing, since each filter knows its own end or
            // stops at what makes no sense.
            if !self.fits(&bytes[from..], self.layers, &mut all) {
                return Some(TOO_MUCH);
            }
        }
        None
    }
}

/// How many names are in the list that begins here.
fn count_names(bytes: &[u8], at: usize) -> usize {
    let mut i = skip(bytes, at);
    if bytes.get(i) != Some(&b'[') {
        return 1;
    }
    let mut count = 0;
    loop {
        i = skip(bytes, i + 1);
        match bytes.get(i) {
            Some(b'/') => {
                count += 1;
                i = name_at(bytes, i).1 - 1;
            }
            None | Some(b']' | b'[') => return count,
            Some(_) => {}
        }
        if count > FILTERS {
            return count;
        }
    }
}

/// Whether the widths of a table's columns, which begin here, are all zero or huge. The widths of a font's letters, which
/// have the same name, hold lists.
fn is_wrong_table(bytes: &[u8], at: usize) -> bool {
    let mut i = skip(bytes, at);
    if bytes.get(i) != Some(&b'[') {
        return false;
    }
    let (mut digits, mut zero, mut huge, mut any) = (0, true, false, false);
    loop {
        let next = skip(bytes, i + 1);
        digits = if next > i + 1 { 0 } else { digits };
        i = next;
        match bytes.get(i) {
            Some(b) if b.is_ascii_digit() => {
                digits += 1;
                (any, zero, huge) = (true, zero && *b == b'0', huge || digits > 6);
            }
            Some(b'+' | b'-') => digits = 0,
            Some(b']') => return any && (zero || huge),
            _ => return false,
        }
    }
}

/// Undoes ASCII85.
fn from_ascii(data: &[u8], to: &mut Bounded) {
    let (mut group, mut count) = (0u32, 0);
    let mut out = io::BufWriter::new(to);
    for b in data.iter().filter(|b| !b.is_ascii_whitespace()) {
        let done = match b {
            b'z' if count == 0 => out.write_all(&[0; 4]),
            b'!'..=b'u' => {
                let Some(g) = group.checked_mul(85).and_then(|g| g.checked_add(u32::from(b - b'!'))) else { return };
                (group, count) = (g, count + 1);
                if count < 5 {
                    continue;
                }
                count = 0;
                out.write_all(&std::mem::take(&mut group).to_be_bytes())
            }
            _ => break,
        };
        if done.is_err() {
            return;
        }
    }
    if count > 0 {
        let last = (count..5).try_fold(group, |g, _| g.checked_mul(85)?.checked_add(84));
        let _ = last.map(|g| out.write_all(&g.to_be_bytes()[..count - 1]));
    }
}

/// What drawing a page may take. The library follows parts within parts without an end, which would end the program.
struct Room {
    parts: usize,
    bytes: usize,
}

const DEEPEST: usize = 20;
/// Bytes of drawing in one page. The library needs many times as much memory for them.
const PAGE: usize = 30_000_000;

/// What a stream holds. That each one fits is known by now.
fn unpacked(part: &Stream) -> Vec<u8> {
    part.decompressed_content().unwrap_or_else(|_| part.content.clone())
}

fn at<'a>(doc: &'a Document, from: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    from.get(key).ok().and_then(|o| doc.dereference(o).ok()).map(|(_, o)| o)
}

/// Whether the library can draw this page and be done with it.
fn ends(doc: &Document, page: ObjectId) -> bool {
    let Ok(mut from) = doc.get_dictionary(page) else { return false };
    let mut above = vec![from];
    while let Some(parent) = at(doc, from, b"Parent").and_then(|p| p.as_dict().ok()) {
        if above.len() > 256 {
            return false;
        }
        from = parent;
        above.push(from);
    }
    let none = Dictionary::new();
    let resources = above.iter().find_map(|d| at(doc, d, b"Resources")?.as_dict().ok()).unwrap_or(&none);
    let mut room = Room { parts: 2000, bytes: PAGE };
    // The page may name the same stream many times, so they are added up before the library does it.
    let mut content = Vec::new();
    for part in doc.get_page_contents(page) {
        let Ok(part) = doc.get_object(part).and_then(Object::as_stream) else { continue };
        content.extend(unpacked(part));
        content.push(b'\n');
        if content.len() > room.bytes {
            return false;
        }
    }
    part_ends(doc, &content, resources, DEEPEST, &mut room)
}

fn part_ends(doc: &Document, content: &[u8], resources: &Dictionary, deeper: usize, room: &mut Room) -> bool {
    if deeper == 0 || room.parts == 0 || content.len() > room.bytes {
        return false;
    }
    room.parts -= 1;
    room.bytes -= content.len();
    // The library fails on what is wrong here, but does not go on for ever.
    let Ok(content) = Content::decode(content) else { return true };
    let parts = at(doc, resources, b"XObject").and_then(|x| x.as_dict().ok());
    content.operations.iter().filter(|o| o.operator == "Do").all(|o| {
        let name = o.operands.first().and_then(|n| n.as_name().ok());
        let part = name.zip(parts).and_then(|(n, all)| at(doc, all, n)).and_then(|p| p.as_stream().ok());
        let Some(part) = part else { return true };
        let own = at(doc, &part.dict, b"Resources").and_then(|r| r.as_dict().ok()).unwrap_or(resources);
        part_ends(doc, &unpacked(part), own, deeper - 1, room)
    })
}

/// The text of these pages, each under a line with its number.
pub fn text(bytes: &[u8], pages: Option<&str>) -> Result<String, String> {
    let packing = Packing::of(bytes);
    if let Some(why) = packing.refuses(bytes) {
        return Err(why.into());
    }
    let open = || {
        let mut doc = Document::load_mem(bytes).map_err(|e| format!("This PDF can't be read: {e}."))?;
        if doc.is_encrypted() {
            doc.decrypt("").map_err(|_| "This PDF needs a password.".to_string())?;
        }
        // Before this, its streams could not be looked into.
        let mut all = ALL;
        let mut streams = doc.objects.values().filter_map(|o| o.as_stream().ok());
        if packing.encrypted && !streams.all(|s| packing.fits(&s.content, packing.layers, &mut all)) {
            return Err("This PDF is not read, since it would unpack to too much.".into());
        }
        // The library reads through a picture as if it were drawing, and a large one would use up the room of its page.
        for part in doc.objects.values_mut().filter_map(|o| o.as_stream_mut().ok()) {
            if part.dict.get(b"Subtype").and_then(Object::as_name).is_ok_and(|n| n == b"Image") {
                part.dict.remove(b"Filter");
                part.dict.remove(b"DecodeParms");
                part.set_content(Vec::new());
            }
        }
        Ok::<_, String>(doc)
    };
    let doc = careful(open).ok_or("This PDF can't be read.")??;
    let numbers = doc.get_pages();
    let count = numbers.len() as u32;
    let (first, last) = match pages {
        Some(p) => range(p).ok_or("Wrong pages.")?,
        None if count > WHOLE => {
            return Err(format!("This PDF has {count} pages. Say which ones with pages, such as 1-5, at most {MOST}."));
        }
        None => (1, count),
    };
    if first > count {
        return Err(format!("This PDF has only {count} pages."));
    }
    let (mut all, mut empty) = (String::new(), true);
    for n in first..=last.min(count) {
        let mut page = String::new();
        let done = careful(|| numbers.get(&n).is_some_and(|id| ends(&doc, *id)) && output_doc_page(&doc, &mut PlainTextOutput::new(&mut page), n).is_ok());
        all += &format!("[Page {n} of {count}]\n");
        // The library puts many empty lines between parts.
        let lines = page.lines().map(str::trim_end).filter(|l| !l.is_empty());
        lines.for_each(|l| {
            all += l;
            all.push('\n');
            empty = false;
        });
        if done != Some(true) {
            all += "[A part of this page could not be read.]\n";
        }
    }
    if empty {
        all += "[There is no text on these pages. They may be scanned pictures.]\n";
    }
    Ok(all)
}
