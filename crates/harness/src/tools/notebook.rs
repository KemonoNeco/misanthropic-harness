//! Jupyter notebooks. An edit changes the text of one cell and leaves every other byte of the file alone, since going
//! through a JSON value would lose the order of keys and how numbers were written.

use super::files::{changed, changing, load, one, saved};
use super::*;
use crate::guard::stamp;
use crate::settings::display;
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::json;
use serde_json::value::RawValue;
use std::fmt::Write as _;
use std::ops::Range;

/// Bytes shown of what a cell printed.
const OUTPUT: usize = 4000;

pub fn is_one(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("ipynb"))
}

/// The parts of a JSON object as they are written, in their order.
struct Fields<'a>(Vec<(String, &'a RawValue)>);

impl<'de: 'a, 'a> Deserialize<'de> for Fields<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Fields<'a>, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Fields<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Fields<'de>, A::Error> {
                let mut all: Vec<(String, &RawValue)> = vec![];
                while let Some(one) = m.next_entry()? {
                    all.push(one);
                }
                // Of two with the same name the last one counts, as everywhere.
                let mut seen = std::collections::HashSet::new();
                let last: Vec<bool> = all.iter().rev().map(|(k, _)| seen.insert(k.as_str())).collect();
                let mut last = last.into_iter().rev();
                all.retain(|_| last.next().unwrap_or(true));
                Ok(Fields(all))
            }
        }
        d.deserialize_map(V)
    }
}

impl<'a> Fields<'a> {
    fn get(&self, name: &str) -> Option<&'a str> {
        self.0.iter().find(|(k, _)| k == name).map(|(_, v)| v.get())
    }
    fn value(&self, name: &str) -> Value {
        self.get(name).and_then(|v| serde_json::from_str(v).ok()).unwrap_or_default()
    }
}

/// How the file is laid out.
struct Style<'a> {
    /// Empty when everything is on one line.
    newline: &'a str,
    indent: &'a str,
    /// What follows a colon.
    gap: &'a str,
}

impl Style<'_> {
    fn line(&self, depth: usize) -> String {
        if self.newline.is_empty() { String::new() } else { self.newline.to_string() + &self.indent.repeat(depth) }
    }
    fn comma(&self, depth: usize) -> String {
        if self.newline.is_empty() { format!(",{}", self.gap) } else { format!(",{}", self.line(depth)) }
    }
    /// A list or object at this depth from parts that are JSON already.
    fn wrap(&self, open: char, close: char, parts: &[String], depth: usize) -> String {
        if parts.is_empty() {
            return format!("{open}{close}");
        }
        let inside = parts.join(&self.comma(depth + 1));
        format!("{open}{}{inside}{}{close}", self.line(depth + 1), self.line(depth))
    }
    fn cell(&self, fields: &[(String, String)]) -> String {
        let parts: Vec<_> = fields.iter().map(|(k, v)| format!("{}:{}{v}", json!(k), self.gap)).collect();
        self.wrap('{', '}', &parts, 2)
    }
    /// Text as the list of lines that Jupyter writes.
    fn source(&self, text: &str) -> String {
        let lines: Vec<_> = text.split_inclusive('\n').map(|l| json!(l).to_string()).collect();
        self.wrap('[', ']', &lines, 3)
    }
}

struct Cell<'a> {
    at: Range<usize>,
    fields: Fields<'a>,
}

pub struct Notebook<'a> {
    text: &'a str,
    /// Where the list of cells is.
    list: Range<usize>,
    cells: Vec<Cell<'a>>,
    /// Whether cells have ids in this version of the format.
    ids: bool,
    language: String,
    style: Style<'a>,
}

impl<'a> Notebook<'a> {
    pub fn parse(text: &'a str) -> Result<Notebook<'a>, String> {
        let place = |part: &str| {
            let start = part.as_ptr() as usize - text.as_ptr() as usize;
            start..start + part.len()
        };
        let top: Fields = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let version = |name| top.value(name).as_u64().unwrap_or(0);
        let major = version("nbformat");
        if major < 4 {
            return Err(format!("nbformat is {major}, and only 4 and later work"));
        }
        let list = top.get("cells").ok_or("it has no cells")?;
        let cells: Vec<&RawValue> = serde_json::from_str(list).map_err(|_| "cells is not a list")?;
        let cell = |(i, c): (usize, &&'a RawValue)| match serde_json::from_str(c.get()) {
            Ok(fields) => Ok(Cell { at: place(c.get()), fields }),
            Err(_) => Err(format!("cell {i} is not an object")),
        };
        let cells = cells.iter().enumerate().map(cell).collect::<Result<_, _>>()?;

        // What stands between the opening brace and the first key shows how lines are set.
        let head = text.trim_start().strip_prefix('{').unwrap_or("");
        let head = &head[..head.find('"').unwrap_or(0)];
        let newline = if head.contains("\r\n") { "\r\n" } else if head.contains('\n') { "\n" } else { "" };
        let indent = head.rsplit_once('\n').map_or("", |(_, i)| i);
        let gap = if text[..place(top.0[0].1.get()).start].ends_with(' ') { " " } else { "" };
        Ok(Notebook {
            text,
            list: place(list),
            cells,
            ids: major > 4 || version("nbformat_minor") >= 5,
            language: top.value("metadata")["kernelspec"]["language"].as_str().unwrap_or("").into(),
            style: Style { newline, indent, gap },
        })
    }

    /// What each cell is called: its id, or its number if it has none of its own.
    fn names(&self) -> Vec<String> {
        let ids: Vec<_> = self.cells.iter().map(|c| c.fields.value("id").as_str().unwrap_or("").to_string()).collect();
        let mut count: HashMap<&str, usize> = HashMap::new();
        ids.iter().for_each(|id| *count.entry(id).or_default() += 1);
        let own = |id: &str| !id.is_empty() && count[id] == 1;
        ids.iter().enumerate().map(|(i, id)| if own(id) { id.clone() } else { format!("cell-{i}") }).collect()
    }

    fn find(&self, names: &[String], name: &str) -> Result<usize, String> {
        let mut hits = names.iter().enumerate().filter(|(_, n)| *n == name).map(|(i, _)| i);
        match (hits.next(), hits.next()) {
            (Some(i), None) => Ok(i),
            (Some(_), Some(_)) => Err(format!("Two cells are called {name}, so it is not clear which one is meant.")),
            (None, _) => {
                let all = names.join(", ");
                let short = cut(&all, 2000);
                let more = if short.len() < all.len() { " and more" } else { "" };
                Err(format!("There is no cell {name}. The cells are: {short}{more}."))
            }
        }
    }

    /// The notebook as text for the model.
    pub fn view(&self) -> String {
        let (n, names) = (self.cells.len(), self.names());
        let language = if self.language.is_empty() { String::new() } else { format!(" in {}", self.language) };
        let mut out = format!("[Notebook with {n} cells{language}. Change them with NotebookEdit.]\n");
        for (c, name) in self.cells.iter().zip(names) {
            let kind = c.fields.value("cell_type");
            let _ = writeln!(out, "<cell id=\"{name}\" type=\"{}\">", kind.as_str().unwrap_or("unknown"));
            // Text with half a character in it is good JSON, but no text.
            let broken = c.fields.0.iter().any(|(_, v)| serde_json::from_str::<Value>(v.get()).is_err());
            if broken {
                out.push_str("[Part of this cell can't be shown.]\n");
            }
            let source = joined(&c.fields.value("source"));
            if !source.is_empty() {
                let _ = writeln!(out, "{}", source.strip_suffix('\n').unwrap_or(&source));
            }
            out.push_str("</cell>\n");
            let printed = plain(&outputs(&c.fields.value("outputs")));
            if !printed.is_empty() {
                let _ = writeln!(out, "<output of=\"{name}\">\n{}\n</output>", ends(printed.trim_end()));
            }
        }
        out
    }

    /// The text of the file after the edit, and what to tell the model.
    fn edited(&self, a: &EditArgs) -> Result<(String, String), String> {
        let (names, n) = (self.names(), self.cells.len());
        let named = a.cell_id.as_deref().map(|id| self.find(&names, id)).transpose()?;
        let source = a.new_source.as_deref().unwrap_or("");
        let splice = |at: Range<usize>, new: &str| format!("{}{new}{}", &self.text[..at.start], &self.text[at.end..]);
        let (new, mut said, moved) = match (a.edit_mode, named) {
            (Mode::Insert, _) => {
                let at = named.map_or(0, |i| i + 1);
                let (cell, name) = self.new_cell(a, source, at, &names);
                let new = if n == 0 {
                    splice(self.list.clone(), &self.style.wrap('[', ']', &[cell], 1))
                } else if at == 0 {
                    let start = self.cells[0].at.start;
                    splice(start..start, &(cell + &self.style.comma(2)))
                } else {
                    let end = self.cells[at - 1].at.end;
                    splice(end..end, &(self.style.comma(2) + &cell))
                };
                (new, format!("Added cell {name}."), at)
            }
            (_, None) => return Err(NO_CELL.into()),
            (Mode::Replace, Some(i)) => {
                let new = splice(self.cells[i].at.clone(), &self.replaced(i, a, source));
                (new, format!("Replaced cell {}.", names[i]), n)
            }
            (Mode::Delete, Some(i)) => {
                let gone = match i {
                    _ if n == 1 => self.list.start + 1..self.list.end - 1,
                    0 => self.cells[0].at.start..self.cells[1].at.start,
                    _ => self.cells[i - 1].at.end..self.cells[i].at.end,
                };
                (splice(gone, ""), format!("Deleted cell {}.", names[i]), i + 1)
            }
        };
        if (moved..n).any(|i| names[i] == format!("cell-{i}")) {
            said += " Cells after it that go by a number have another one now. Read the notebook again to see them.";
        }
        Ok((new, said))
    }

    fn new_cell(&self, a: &EditArgs, source: &str, at: usize, names: &[String]) -> (String, String) {
        let mut fields = vec![];
        let kind = a.cell_type.unwrap_or(Kind::Code);
        set(&mut fields, "metadata", "{}".into());
        set(&mut fields, "source", self.style.source(source));
        turn_into(&mut fields, kind);
        let mut name = format!("cell-{at}");
        if self.ids {
            let id = |i: usize| format!("{:08x}", stamp(format!("{i} {}", self.text).as_bytes()) as u32);
            name = (0..).map(id).find(|id| !names.contains(id)).unwrap_or(name);
            set(&mut fields, "id", json!(name).to_string());
        }
        (self.style.cell(&fields), name)
    }

    fn replaced(&self, i: usize, a: &EditArgs, source: &str) -> String {
        let old = &self.cells[i].fields;
        let mut fields: Vec<_> = old.0.iter().map(|(k, v)| (k.clone(), v.get().to_string())).collect();
        let text = old.get("source").is_some_and(|s| s.starts_with('"'));
        set(&mut fields, "source", if text { json!(source).to_string() } else { self.style.source(source) });
        let was_code = old.value("cell_type") == "code";
        if let Some(kind) = a.cell_type.or(was_code.then_some(Kind::Code)) {
            turn_into(&mut fields, kind);
        }
        self.style.cell(&fields)
    }
}

/// Sets a field in its place, or adds it where it belongs in a sorted list, which is how Jupyter writes them.
fn set(fields: &mut Vec<(String, String)>, name: &str, value: String) {
    match fields.iter_mut().find(|(k, _)| k == name) {
        Some((_, old)) => *old = value,
        None => {
            let at = fields.iter().position(|(k, _)| k.as_str() > name).unwrap_or(fields.len());
            fields.insert(at, (name.into(), value));
        }
    }
}

/// Makes this a cell of this type that was not run.
fn turn_into(fields: &mut Vec<(String, String)>, kind: Kind) {
    match kind {
        Kind::Code => {
            fields.retain(|(k, _)| k != "attachments");
            set(fields, "cell_type", "\"code\"".into());
            set(fields, "execution_count", "null".into());
            set(fields, "outputs", "[]".into());
        }
        Kind::Markdown => {
            fields.retain(|(k, _)| k != "execution_count" && k != "outputs");
            set(fields, "cell_type", "\"markdown\"".into());
        }
    }
}

/// Text that is written as one string or as a list of them.
fn joined(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    }
}

/// What a code cell printed. Pictures and web pages are only named.
fn outputs(all: &Value) -> String {
    let mut out = String::new();
    for o in all.as_array().into_iter().flatten() {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out += &joined(&o["text"]);
        if let Some(name) = o["ename"].as_str() {
            let _ = writeln!(out, "{name}: {}", o["evalue"].as_str().unwrap_or(""));
            for line in o["traceback"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                let _ = writeln!(out, "{line}");
            }
        }
        for (kind, data) in o["data"].as_object().into_iter().flatten() {
            if kind == "text/plain" {
                let _ = writeln!(out, "{}", joined(data));
            } else {
                let _ = writeln!(out, "[{kind}, not shown]");
            }
        }
    }
    out
}

/// Takes out the codes that color text in a terminal.
fn plain(s: &str) -> String {
    let mut parts = s.split('\u{1b}');
    let mut out = parts.next().unwrap_or("").to_string();
    for p in parts {
        let code = p.strip_prefix('[').and_then(|p| p.find(|c| ('@'..='~').contains(&c)).map(|end| &p[end + 1..]));
        out += code.unwrap_or(p);
    }
    out
}

/// The start and the end of a long output. Errors often stand last.
fn ends(s: &str) -> String {
    if s.len() <= OUTPUT {
        return s.into();
    }
    let (a, b) = (s.floor_char_boundary(OUTPUT / 2), s.ceil_char_boundary(s.len() - OUTPUT / 2));
    format!("{}\n[{} bytes left out]\n{}", &s[..a], b - a, &s[b..])
}

const NO_CELL: &str = "cell_id is missing. Read shows the ids of the cells.";

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Code,
    Markdown,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Mode {
    #[default]
    Replace,
    Insert,
    Delete,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditArgs {
    notebook_path: String,
    cell_id: Option<String>,
    new_source: Option<String>,
    cell_type: Option<Kind>,
    #[serde(default)]
    edit_mode: Mode,
}

pub struct NotebookEdit(Spec);

impl Default for NotebookEdit {
    fn default() -> NotebookEdit {
        let schema = json!({
            "type": "object",
            "properties": {
                "notebook_path": {"type": "string", "description": "Absolute, or relative to the project"},
                "cell_id": {"type": "string", "description": "As Read shows it. With insert: the cell before the new \
                            one; without it the new cell comes first"},
                "new_source": {"type": "string", "description": "The whole new text of the cell. Not for delete"},
                "cell_type": {"type": "string", "enum": ["code", "markdown"], "description": "Needed for insert"},
                "edit_mode": {"type": "string", "enum": ["replace", "insert", "delete"], "description":
                              "Default: replace"}
            },
            "required": ["notebook_path"],
            "additionalProperties": false
        });
        let text = "Replaces, inserts or deletes one cell of a Jupyter notebook (.ipynb) that was read. Replacing a \
                    code cell clears its outputs.";
        NotebookEdit(Spec::new("NotebookEdit", text, schema))
    }
}

impl Tool for NotebookEdit {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, input: &Value, project: &Path) -> Result<Plan, String> {
        let a: EditArgs = args("NotebookEdit", input)?;
        let paths = one(project, &a.notebook_path)?;
        if !is_one(&paths.real()[0]) {
            return Err("NotebookEdit only changes .ipynb files. For other files use Edit.".into());
        }
        if a.edit_mode != Mode::Insert && a.cell_id.is_none() {
            return Err(NO_CELL.into());
        }
        if a.edit_mode == Mode::Insert && a.cell_type.is_none() {
            return Err("cell_type is missing. A new cell is code or markdown.".into());
        }
        if a.edit_mode != Mode::Delete && a.new_source.is_none() {
            return Err("new_source is missing. It is the whole new text of the cell.".into());
        }
        let writes = a.new_source.filter(|_| a.edit_mode != Mode::Delete);
        Ok(Plan { writes, ..Access::Change(paths).into() })
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        blocking(move || {
            let Ok(a) = args::<EditArgs>("NotebookEdit", job.input()) else { return Output::error("Wrong arguments.") };
            let path = &job.paths()[0];
            let _held = changing();
            // Before it is read as a notebook: `cell-N` may be another cell by now.
            if let Some(no) = changed(&job, path) {
                return no;
            }
            let text = match load(path) {
                Ok(t) => t,
                Err(e) => return Output::error(e),
            };
            let done = Notebook::parse(&text)
                .map_err(|e| format!("{} is not a notebook: {e}. Repair its text with Edit.", display(path)))
                .and_then(|n| n.edited(&a));
            match done {
                Ok((new, said)) => saved(path, &new, said),
                Err(e) => Output::error(e),
            }
        })
    }
}
