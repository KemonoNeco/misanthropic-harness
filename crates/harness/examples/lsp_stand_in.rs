//! A small language server for tests/lsp.rs. Its language has lines such as `def name(x)`, `class Name` and
//! `impl name`, and calls such as `name(1)`. Arguments: a file to log to, and how to behave.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use url::Url;

struct Server {
    mode: String,
    log: PathBuf,
    root: PathBuf,
    /// The text of files that the client opened.
    open: BTreeMap<String, String>,
    /// Requests for a definition so far.
    asked: u32,
    /// Answers the client still owes.
    owed: u32,
    held: Vec<Value>,
}

fn is_name(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn sleep(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// The names in a line, each with its place in UTF-16 units.
fn names(line: &str) -> Vec<(usize, String)> {
    let (mut all, mut at, mut inside) = (Vec::<(usize, String)>::new(), 0, false);
    for c in line.chars() {
        match (is_name(c), inside) {
            (true, true) => all.last_mut().unwrap().1.push(c),
            (true, false) => all.push((at, c.to_string())),
            _ => {}
        }
        inside = is_name(c);
        at += c.len_utf16();
    }
    all
}

fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

fn range(line: usize, at: usize, name: &str) -> Value {
    json!({"start": {"line": line, "character": at}, "end": {"line": line, "character": at + units(name)}})
}

fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
    let mut all: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    all.sort();
    for p in all {
        if p.is_dir() {
            walk(&p, found);
        } else if p.extension().is_some_and(|e| e == "toy") {
            found.push(p);
        }
    }
}

struct Name {
    uri: String,
    line: usize,
    at: usize,
    name: String,
    /// The word before it, such as `def`.
    before: String,
}

impl Server {
    fn log(&self, what: &Value) {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&self.log).unwrap();
        f.write_all(format!("{what}\n").as_bytes()).unwrap();
    }

    fn send(&self, mut m: Value) {
        m["jsonrpc"] = "2.0".into();
        let body = m.to_string();
        let mut out = std::io::stdout().lock();
        if self.mode != "cut" {
            out.write_all(format!("Content-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).unwrap();
            return out.flush().unwrap();
        }
        // Another message in the same piece, and cuts inside a word, a line end and a letter.
        let extra = json!({"method": "window/logMessage", "params": {"type": 4, "message": "größe 😀"}}).to_string();
        let kind = "application/vscode-jsonrpc; charset=utf-8";
        let head = format!("content-type: {kind}\r\ncontent-length: {}\r\n\r\n", body.len());
        let mut all = format!("Content-Length: {}\r\n\r\n{extra}{head}", extra.len()).into_bytes();
        let start = all.len();
        all.extend(body.as_bytes());
        let letter = body.char_indices().find(|(_, c)| c.len_utf8() > 1).map_or(1, |(i, _)| i + 1);
        let mut from = 0;
        for to in [3, start - head.len() - 2, start - 3, start - 1, start + letter, all.len()] {
            out.write_all(&all[from..to]).unwrap();
            out.flush().unwrap();
            sleep(2);
            from = to;
        }
    }

    fn names(&self) -> Vec<Name> {
        let mut files = vec![];
        walk(&self.root, &mut files);
        let mut all = vec![];
        for f in files {
            let uri = Url::from_file_path(&f).unwrap().to_string();
            let text = self.open.get(&uri).cloned().unwrap_or_else(|| std::fs::read_to_string(&f).unwrap());
            for (line, l) in text.lines().enumerate() {
                let mut before = String::new();
                for (at, name) in names(l) {
                    all.push(Name { uri: uri.clone(), line, at, name: name.clone(), before });
                    before = name;
                }
            }
        }
        all
    }

    fn word(&self, params: &Value) -> String {
        let (line, at) = (&params["position"]["line"], params["position"]["character"].as_u64().unwrap() as usize);
        let text = &self.open[params["textDocument"]["uri"].as_str().unwrap()];
        let line = text.lines().nth(line.as_u64().unwrap() as usize).unwrap_or("");
        let hit = names(line).into_iter().find(|(start, n)| (*start..=start + units(n)).contains(&at));
        hit.map(|(_, n)| n).unwrap_or_default()
    }

    fn answer(&mut self, method: &str, p: &Value) -> Result<Value, (i64, &'static str)> {
        let place = |n: &Name| json!({"uri": n.uri, "range": range(n.line, n.at, &n.name)});
        let item = |n: &Name| json!({"name": n.name, "kind": 12, "uri": n.uri, "range": range(n.line, n.at, &n.name),
                                     "selectionRange": range(n.line, n.at, &n.name)});
        let defines = |n: &Name| n.before == "def" || n.before == "class";
        let list = |all: Vec<Value>| if all.is_empty() { Value::Null } else { all.into() };
        Ok(match method {
            "initialize" => {
                if self.mode == "late" {
                    sleep(2500);
                }
                self.root = Url::parse(p["rootUri"].as_str().unwrap()).unwrap().to_file_path().unwrap();
                let mut can = json!({"textDocumentSync": 1, "definitionProvider": true, "referencesProvider": true,
                    "hoverProvider": {}, "documentSymbolProvider": true, "workspaceSymbolProvider": true,
                    "implementationProvider": true, "callHierarchyProvider": true});
                if self.mode == "small" {
                    can = json!({"definitionProvider": true, "hoverProvider": false});
                }
                json!({ "capabilities": can })
            }
            "textDocument/definition" => {
                self.asked += 1;
                match (self.mode.as_str(), self.asked) {
                    ("slow", 1 | 2) => return Ok(json!([])),
                    ("slow", 3) => return Err((-32801, "content modified")),
                    ("fails", _) => return Err((-32602, "no such thing")),
                    _ => {}
                }
                let word = self.word(p);
                let mut all: Vec<_> = self.names().iter().filter(|n| defines(n) && n.name == word).map(place).collect();
                if self.mode == "far" {
                    all.push(json!({"uri": "file://far-away.invalid/share/a.toy", "range": range(0, 0, "a")}));
                    all.push(json!({"uri": "jar:///lib.jar!/a.toy", "range": range(0, 0, "a")}));
                    all.push(json!({"uri": 7}));
                }
                list(all)
            }
            "textDocument/implementation" => {
                let word = self.word(p);
                let link = |n: &Name| json!({"targetUri": n.uri, "targetRange": range(0, 0, "x"),
                                             "targetSelectionRange": range(n.line, n.at, &n.name)});
                list(self.names().iter().filter(|n| n.before == "impl" && n.name == word).map(link).collect())
            }
            "textDocument/references" => {
                let word = self.word(p);
                list(self.names().iter().filter(|n| n.name == word).map(place).collect())
            }
            "textDocument/hover" => {
                let word = self.word(p);
                match self.names().iter().find(|n| defines(n) && n.name == word) {
                    Some(n) => {
                        let text = format!("{} {word}: about {word}", n.before);
                        json!({"contents": {"kind": "markdown", "value": text}})
                    }
                    None => Value::Null,
                }
            }
            "textDocument/documentSymbol" => {
                let uri = p["textDocument"]["uri"].as_str().unwrap();
                let mut all: Vec<Value> = vec![];
                for n in self.names().iter().filter(|n| defines(n) && n.uri == uri) {
                    let mut s = item(n);
                    if n.before == "class" {
                        s["kind"] = 5.into();
                    } else if let Some(c) = all.last_mut().filter(|c| n.at > 4 && c["kind"] == 5) {
                        s["kind"] = 6.into();
                        let mut inner = c["children"].as_array().cloned().unwrap_or_default();
                        inner.push(s);
                        c["children"] = inner.into();
                        continue;
                    }
                    all.push(s);
                }
                all.into()
            }
            "workspace/symbol" => {
                let query = p["query"].as_str().unwrap();
                let hits = self.names();
                let hits = hits.iter().filter(|n| defines(n) && n.name.contains(query));
                let one = |n: &Name| json!({"name": n.name, "kind": 12, "location": place(n), "containerName": "toys"});
                hits.map(one).collect()
            }
            "textDocument/prepareCallHierarchy" => {
                let word = self.word(p);
                list(self.names().iter().filter(|n| defines(n) && n.name == word).map(item).collect())
            }
            "callHierarchy/incomingCalls" | "callHierarchy/outgoingCalls" => {
                let (name, all) = (p["item"]["name"].as_str().unwrap(), self.names());
                let mut found: Vec<(Value, Vec<Value>)> = vec![];
                let mut inside: Option<&Name> = None;
                for n in all.iter().filter(|n| n.before != "impl") {
                    if defines(n) {
                        inside = Some(n);
                        continue;
                    }
                    let Some(def) = inside.filter(|d| d.uri == n.uri) else { continue };
                    let Some(to) = all.iter().find(|d| defines(d) && d.name == n.name) else { continue };
                    let other = match method {
                        "callHierarchy/incomingCalls" if n.name == name => item(def),
                        "callHierarchy/outgoingCalls" if def.name == name => item(to),
                        _ => continue,
                    };
                    let spot = range(n.line, n.at, &n.name);
                    match found.iter_mut().find(|(o, _)| *o == other) {
                        Some((_, spots)) => spots.push(spot),
                        None => found.push((other, vec![spot])),
                    }
                }
                let key = if method == "callHierarchy/incomingCalls" { "from" } else { "to" };
                found.into_iter().map(|(o, spots)| json!({key: o, "fromRanges": spots})).collect()
            }
            _ => return Err((-32601, "unknown method")),
        })
    }

    fn respond(&mut self, m: &Value) {
        let done = self.answer(m["method"].as_str().unwrap(), &m["params"]);
        self.send(match done {
            Ok(v) => json!({"id": m["id"], "result": v}),
            Err((code, text)) => json!({"id": m["id"], "error": {"code": code, "message": text}}),
        });
    }

    fn progress(&self, kind: &str) {
        let value = json!({"kind": kind, "title": "Indexing"});
        self.send(json!({"method": "$/progress", "params": {"token": "index", "value": value}}));
    }

    fn take(&mut self, m: Value) {
        self.log(&m);
        let p = &m["params"];
        match (m["method"].as_str(), self.mode.as_str()) {
            (None, _) => {
                self.owed -= 1;
                if self.owed == 0 {
                    for m in std::mem::take(&mut self.held) {
                        self.respond(&m);
                    }
                }
            }
            (Some("initialized"), "asks") => {
                self.owed = 5;
                let items = json!([{"section": "a"}, {"section": "b"}]);
                self.send(json!({"id": 1, "method": "workspace/configuration", "params": {"items": items}}));
                self.send(json!({"id": "two", "method": "client/registerCapability", "params": {"registrations": []}}));
                self.send(json!({"id": 3, "method": "window/workDoneProgress/create", "params": {"token": "t"}}));
                self.send(json!({"id": 4, "method": "workspace/applyEdit", "params": {"edit": {}}}));
                self.send(json!({"id": 5, "method": "toy/unknown"}));
            }
            (Some("initialized"), "busy") => self.progress("begin"),
            (Some("textDocument/didOpen"), _) => {
                let d = &p["textDocument"];
                self.open.insert(d["uri"].as_str().unwrap().into(), d["text"].as_str().unwrap().into());
            }
            (Some("textDocument/didChange"), _) => {
                let text = p["contentChanges"][0]["text"].as_str().unwrap();
                self.open.insert(p["textDocument"]["uri"].as_str().unwrap().into(), text.into());
            }
            (Some("textDocument/didClose"), _) => {
                self.open.remove(p["textDocument"]["uri"].as_str().unwrap());
            }
            (Some("textDocument/definition"), "crash") => {
                eprintln!("toy server: out of toys");
                std::process::exit(3);
            }
            (Some("textDocument/definition"), "silent") if self.asked == 0 => self.asked = 1,
            (Some("textDocument/definition"), "huge") => {
                print!("Content-Length: 99999999999\r\n\r\n");
                std::io::stdout().flush().unwrap();
            }
            (Some("textDocument/definition"), "noise") => {
                println!("Welcome to the toy server!");
            }
            (Some(_), _) if m.get("id").is_some() => {
                if self.owed > 0 {
                    self.held.push(m);
                } else {
                    self.respond(&m);
                }
            }
            _ => {}
        }
    }
}

/// Writes to a file for as long as it lives, but not for ever.
fn beat(file: &str) {
    for i in 0..600 {
        std::fs::write(file, i.to_string()).unwrap();
        sleep(20);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args[0] == "beat" {
        return beat(&args[1]);
    }
    let mut mode = args[1].clone();
    let log = PathBuf::from(&args[0]);
    // Some faults show only in the first server that runs.
    if let Some(m) = mode.strip_suffix("-once") {
        mode = if log.exists() { "plain".into() } else { m.into() };
    }
    let _child = (mode == "child").then(|| {
        let me = std::env::current_exe().unwrap();
        std::process::Command::new(me).args(["beat", &args[2]]).stdin(std::process::Stdio::null()).spawn().unwrap()
    });
    let mut s = Server {
        mode,
        log,
        root: PathBuf::new(),
        open: BTreeMap::new(),
        asked: 0,
        owed: 0,
        held: vec![],
    };
    s.log(&json!({"started": std::env::current_dir().unwrap()}));
    let mut from = std::io::stdin().lock();
    loop {
        let mut length = 0;
        loop {
            let mut line = String::new();
            if from.read_line(&mut line).unwrap() == 0 {
                return;
            }
            match line.trim_end().strip_prefix("Content-Length: ") {
                Some(n) => length = n.parse().unwrap(),
                None if line == "\r\n" => break,
                None => panic!("not a header: {line:?}"),
            }
        }
        let mut body = vec![0; length];
        from.read_exact(&mut body).unwrap();
        s.take(serde_json::from_slice(&body).unwrap());
    }
}
