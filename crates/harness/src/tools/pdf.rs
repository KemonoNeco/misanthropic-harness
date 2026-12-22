//! The text of PDF files. Pictures in them, such as scanned pages, are not shown.

use pdf_extract::content::Content;
use pdf_extract::{output_doc_page, Dictionary, Document, Object, ObjectId, PlainTextOutput};
use std::panic::{catch_unwind, AssertUnwindSafe};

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

/// What drawing a page may take. The library follows parts within parts without an end, which would end the program.
struct Room {
    parts: usize,
    bytes: usize,
}

const DEEPEST: usize = 20;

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
    let mut room = Room { parts: 2000, bytes: 100_000_000 };
    doc.get_page_content(page).is_ok_and(|c| part_ends(doc, &c, resources, DEEPEST, &mut room))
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
        let content = part.decompressed_content().unwrap_or_else(|_| part.content.clone());
        part_ends(doc, &content, own, deeper - 1, room)
    })
}

/// The text of these pages, each under a line with its number.
pub fn text(bytes: &[u8], pages: Option<&str>) -> Result<String, String> {
    let open = || {
        let mut doc = Document::load_mem(bytes).map_err(|e| format!("This PDF can't be read: {e}."))?;
        if doc.is_encrypted() {
            doc.decrypt("").map_err(|_| "This PDF needs a password.".to_string())?;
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
