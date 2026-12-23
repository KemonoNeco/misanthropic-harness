//! Turns HTML into text for a model, in the style of Markdown and with its links.
//!
//! This goes through the tags once, builds no tree and stops when there is enough text. So a page can't cost much time
//! or memory, however it nests its tags. Parsers that build a tree need far more, or run out of stack.

use html5gum::{DefaultEmitter, StartTag, State, Token, Tokenizer};
use url::Url;

const TITLE_BYTES: usize = 300;
/// A longer link was most likely never closed.
const LINK_BYTES: usize = 1000;
const HREF_BYTES: usize = 1000;

struct Link {
    href: String,
    /// The state before the link, for when it turns out to have no text.
    start: usize,
    /// Where its text starts.
    text: usize,
    lines: usize,
    space: bool,
    fresh: bool,
    due: Vec<&'static str>,
}

/// An open element of MathML whose parts would run together.
struct Parts {
    name: &'static str,
    /// What stands before the second part, the third and so on.
    marks: &'static [&'static str],
    /// The parts so far, and how deep inside the last one.
    count: usize,
    depth: usize,
    /// Whether the last part is in parentheses.
    grouped: bool,
}

/// How many of them inside each other are looked at.
const PARTS: usize = 32;

/// Adds a mark that is due. Few can stand before one text, so that a page of nothing but tags costs little.
fn owe(due: &mut Vec<&'static str>, mark: &'static str) {
    if due.len() < 8 {
        due.push(mark);
    }
}

fn parts(name: &str) -> Option<Parts> {
    let (name, marks): (_, &[_]) = match name {
        "mfrac" => ("mfrac", &["/"]),
        "msup" => ("msup", &["^"]),
        "msub" => ("msub", &["_"]),
        "msubsup" => ("msubsup", &["_", "^"]),
        _ => return None,
    };
    Some(Parts { name, marks, count: 0, depth: 0, grouped: false })
}

#[derive(Default)]
struct Writer {
    most: usize,
    xml: bool,
    out: String,
    title: String,
    in_title: bool,
    /// Inside a script or something else that is not for reading.
    skip: bool,
    pre: bool,
    /// Line ends and a space that are due before the next text.
    lines: usize,
    space: bool,
    /// Right after a marker such as `- `, where neither is wanted.
    fresh: bool,
    /// Marks that are written before the next text, so that an empty element leaves none.
    due: Vec<&'static str>,
    /// How deep inside struck-out text.
    struck: usize,
    parts: Vec<Parts>,
    link: Option<Link>,
    /// The open lists, with the next number if they have numbers.
    lists: Vec<Option<u32>>,
    cells: usize,
    /// Where the current table row starts.
    row: usize,
    /// How deep inside drawings, which have titles of their own.
    drawing: usize,
    /// What the page says its links start from.
    base: Option<Url>,
}

/// Gives at most `most` bytes, and whether that left something out. No text if there is only a title.
/// `xml` is for a page that is served as XML, where any element can be complete, such as `<script src="a.js"/>`.
pub fn text(html: &str, base: &Url, xml: bool, most: usize) -> (String, bool) {
    let mut emitter = DefaultEmitter::default();
    emitter.naively_switch_states(true);
    let mut w = Writer { most, xml, ..Writer::default() };
    let mut tokens = Tokenizer::new_with_emitter(html, emitter);
    while let Some(Ok(token)) = tokens.next() {
        match token {
            Token::StartTag(t) => {
                // The tokenizer reads what follows some start tags as plain text. That is wrong for noscript, since no
                // script runs here, and for an element of a drawing that is complete, such as `<title/>`.
                if &t.name[..] == b"noscript" || w.complete(&t) {
                    tokens.set_state(State::Data);
                }
                w.open(&t, base);
            }
            Token::EndTag(t) => w.close(&String::from_utf8_lossy(&t.name)),
            Token::String(s) => w.text(&String::from_utf8_lossy(&s)),
            _ => {}
        }
        if w.out.len() >= most {
            break;
        }
    }
    let cut = w.out.len() >= most;
    w.out.truncate(w.out.floor_char_boundary(most));
    if !w.title.is_empty() && !w.out.is_empty() {
        w.out.insert_str(0, &format!("Title: {}\n\n", w.title.trim()));
    }
    (w.out, cut)
}

/// The line ends before and after an element. Two of them leave an empty line.
fn block(name: &str) -> usize {
    match name {
        "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "blockquote" | "table" | "dl" | "hr" | "figure" => 2,
        "div" | "section" | "article" | "header" | "footer" | "nav" | "main" | "aside" | "li" | "tr" | "dt" | "dd"
        | "caption" | "figcaption" | "form" | "fieldset" | "option" | "details" | "summary" | "address" => 1,
        _ => 0,
    }
}

impl Writer {
    fn text(&mut self, s: &str) {
        if self.skip {
            return;
        }
        for c in s.chars() {
            if self.out.len() >= self.most {
                return;
            }
            if self.in_title {
                if self.title.len() < TITLE_BYTES {
                    self.title.push(if c.is_whitespace() { ' ' } else { c });
                }
            } else if self.pre {
                // HTML ignores a line end at the very start.
                if c != '\n' || !self.fresh {
                    self.out.push(c);
                }
                self.fresh = false;
            } else if c.is_whitespace() {
                self.space = true;
            } else {
                self.lead();
                self.out.push(c);
            }
        }
    }

    /// Writes what is due before the next text.
    fn lead(&mut self) {
        if !self.fresh && !self.out.is_empty() {
            if self.lines > 0 && self.link.is_none() {
                self.out.extend(std::iter::repeat_n('\n', self.lines));
            } else if self.space || self.lines > 0 {
                self.out.push(' ');
            }
        }
        (self.lines, self.space, self.fresh) = (0, false, false);
        for mark in self.due.drain(..) {
            // Raised or lowered text only needs a mark where it would read as part of what comes before.
            let apart = self.out.is_empty() || self.out.ends_with(char::is_whitespace);
            if !(apart && matches!(mark, "^" | "_")) {
                self.out.push_str(mark);
            }
        }
    }

    /// Takes back a mark that is still due, and says whether there was one.
    fn unmark(&mut self, mark: &str) -> bool {
        let found = self.due.iter().rposition(|m| *m == mark);
        found.map(|at| self.due.remove(at)).is_some()
    }

    /// Before an element of MathML, which may be the next part of the one around it.
    fn part(&mut self, name: &str, complete: bool) {
        // These never have an end.
        let complete = complete || matches!(name, "br" | "img" | "wbr" | "input" | "hr");
        if let Some(p) = self.parts.last_mut() {
            if p.depth == 0 {
                p.count += 1;
                if let Some(mark) = p.count.checked_sub(2).and_then(|i| p.marks.get(i)) {
                    // Spaces between the parts mean nothing.
                    self.space = false;
                    owe(&mut self.due, mark);
                }
                if name == "mrow" && !complete {
                    p.grouped = true;
                    owe(&mut self.due, "(");
                }
            }
            p.depth += usize::from(!complete);
        }
        if let Some(p) = parts(name).filter(|_| !complete && self.parts.len() < PARTS) {
            self.parts.push(p);
        }
    }

    fn end_part(&mut self, name: &str) {
        if name == "math" {
            self.parts.clear();
        }
        // Also ends what was never closed inside it.
        if let Some(at) = self.parts.iter().rposition(|p| p.name == name) {
            self.parts.truncate(at);
        }
        let Some(p) = self.parts.last_mut().filter(|p| p.depth > 0) else { return };
        p.depth -= 1;
        if p.depth == 0 && std::mem::take(&mut p.grouped) && !self.unmark("(") {
            self.out.push(')');
            self.fresh = false;
        }
    }

    fn mark(&mut self, marker: &str) {
        self.lead();
        self.out.push_str(marker);
        self.fresh = true;
    }

    fn gap(&mut self, lines: usize) {
        if lines == 0 {
            return;
        }
        if self.pre {
            if !self.out.ends_with('\n') {
                self.out.push('\n');
            }
            return;
        }
        if self.link.as_ref().is_some_and(|l| self.out.len() - l.start > LINK_BYTES) {
            self.end_link();
        }
        self.lines = self.lines.max(lines);
    }

    fn end_link(&mut self) {
        let Some(l) = self.link.take() else { return };
        // The lines between empty table cells are no text.
        if self.out[l.text..].chars().all(|c| c.is_whitespace() || c == '|') {
            self.out.truncate(l.start);
            (self.lines, self.space, self.fresh) = (l.lines.max(self.lines), l.space || self.space, l.fresh);
            self.due = l.due;
        } else {
            self.out.push_str(&format!("]({})", l.href));
            self.fresh = false;
        }
    }

    /// Whether the element ends with this tag. In plain HTML the slash means nothing.
    fn complete(&self, tag: &StartTag<()>) -> bool {
        tag.self_closing && (self.xml || self.drawing > 0)
    }

    fn open(&mut self, tag: &StartTag<()>, base: &Url) {
        let name = String::from_utf8_lossy(&tag.name);
        let get = |k: &str| tag.attributes.get(k.as_bytes()).map(|v| String::from_utf8_lossy(v).into_owned());
        self.gap(block(&name));
        if self.drawing > 0 && !self.pre {
            self.part(&name, self.complete(tag));
        }
        match &*name {
            "script" | "style" | "iframe" | "noembed" | "noframes" | "title" if self.complete(tag) => {}
            "script" | "style" | "iframe" | "noembed" | "noframes" => self.skip = true,
            "svg" | "math" if !tag.self_closing => self.drawing += 1,
            "base" if self.base.is_none() => {
                // Every link is put together with it, so a long one would cost much for each.
                let to = get("href").and_then(|h| base.join(&h).ok());
                self.base = to.filter(|u| u.as_str().len() <= HREF_BYTES);
            }
            // Pictures in a page can have titles too.
            "title" if self.title.is_empty() && self.drawing == 0 => self.in_title = true,
            "title" => self.skip = true,
            "br" if self.pre => self.out.push('\n'),
            "br" => self.lines = (self.lines + 1).min(2),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" if self.link.is_none() && !self.pre => {
                self.mark(&format!("{} ", "#".repeat((name.as_bytes()[1] - b'0') as usize)));
            }
            "ul" | "ol" => {
                self.gap(if self.lists.is_empty() { 2 } else { 1 });
                let first = get("start").and_then(|s| s.trim().parse().ok()).unwrap_or(1);
                self.lists.push((name == "ol").then_some(first));
            }
            "li" if !self.pre => {
                let indent = "  ".repeat(self.lists.len().saturating_sub(1).min(10));
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n = n.saturating_add(1);
                        format!("{}. ", *n - 1)
                    }
                    _ => "- ".into(),
                };
                self.mark(&(indent + &marker));
            }
            "tr" => {
                (self.cells, self.row) = (0, self.out.len());
                // The last row may have ended in an empty cell, after which nothing was written yet.
                self.fresh &= !self.out.ends_with(" | ");
            }
            "td" | "th" => {
                // What a cell leaves due stays out, so that the row stays on one line.
                if self.cells > 0 && !self.pre {
                    // After an empty first cell the row has not started a line yet.
                    if self.out.len() == self.row {
                        self.lead();
                    }
                    (self.lines, self.space, self.fresh) = (0, false, true);
                    self.out.push_str(" | ");
                }
                self.cells += 1;
            }
            "pre" if !self.pre => {
                self.end_link();
                self.gap(2);
                // A mark before the block must not stand on the line that opens it.
                if !self.due.is_empty() {
                    self.lead();
                    self.out.push('\n');
                }
                self.mark("```\n");
                self.pre = true;
            }
            "code" if !self.pre => self.mark("`"),
            "sup" if !self.pre && !self.complete(tag) => owe(&mut self.due, "^"),
            "sub" if !self.pre && !self.complete(tag) => owe(&mut self.due, "_"),
            "s" | "strike" | "del" if !self.pre && !self.complete(tag) => {
                if self.struck == 0 {
                    owe(&mut self.due, "~~");
                }
                self.struck += 1;
            }
            "img" if !self.pre => {
                if let Some(alt) = get("alt").filter(|a| !a.trim().is_empty()) {
                    self.text(&format!("[image: {}]", alt.trim()));
                }
            }
            "a" if !self.pre => {
                self.end_link();
                let from = self.base.as_ref().unwrap_or(base);
                let href = get("href").filter(|h| h.len() <= HREF_BYTES && !h.trim().starts_with('#'));
                let to = href.and_then(|h| from.join(&h).ok());
                let known = |u: &Url| matches!(u.scheme(), "http" | "https" | "mailto");
                if let Some(to) = to.filter(|u| known(u) && u.as_str().len() <= HREF_BYTES) {
                    let (start, lines, space, fresh) = (self.out.len(), self.lines, self.space, self.fresh);
                    let due = self.due.clone();
                    self.mark("[");
                    let text = self.out.len();
                    self.link = Some(Link { href: to.into(), start, text, lines, space, fresh, due });
                }
            }
            _ => {}
        }
    }

    fn close(&mut self, name: &str) {
        self.skip = false;
        self.in_title = false;
        if self.drawing > 0 && !self.pre {
            self.end_part(name);
        }
        match name {
            "sup" => {
                self.unmark("^");
            }
            "sub" => {
                self.unmark("_");
            }
            "s" | "strike" | "del" if self.struck > 0 => {
                self.struck -= 1;
                if self.struck == 0 && !self.unmark("~~") {
                    // After a block of code, on a line of its own.
                    if self.out.ends_with("```") {
                        self.lead();
                    }
                    self.out.push_str("~~");
                    self.fresh = false;
                }
            }
            "svg" | "math" => self.drawing = self.drawing.saturating_sub(1),
            "a" => self.end_link(),
            "ul" | "ol" => {
                self.lists.pop();
                self.fresh = false;
                self.gap(if self.lists.is_empty() { 2 } else { 1 });
            }
            "pre" if self.pre => {
                self.gap(1);
                self.out.push_str("```");
                (self.pre, self.fresh) = (false, false);
                self.gap(2);
            }
            "code" if !self.pre => {
                self.out.push('`');
                self.fresh = false;
            }
            "li" | "tr" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" if self.link.is_none() => self.fresh = false,
            _ => {}
        }
        self.gap(block(name));
    }
}

#[cfg(test)]
mod long_addresses {
    #[test]
    fn a_long_base_is_not_joined_to_every_link() {
        let url = url::Url::parse("https://a.test/").unwrap();
        let page = format!("<base href=\"/{}/\">{}", "a".repeat(100_000), "<a href=x>y</a>".repeat(3));
        let text = super::text(&page, &url, false, usize::MAX).0;
        assert!(text.contains("(https://a.test/x)"), "{text}");
    }
}
