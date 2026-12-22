//! The text of PDF files. Pictures in them, such as scanned pages, are not shown.

use pdf_extract::{output_doc_page, Document, PlainTextOutput};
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
    let count = doc.get_pages().len() as u32;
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
        let done = careful(|| output_doc_page(&doc, &mut PlainTextOutput::new(&mut page), n).is_ok());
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
