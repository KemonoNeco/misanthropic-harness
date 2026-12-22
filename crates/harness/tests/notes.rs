//! Notebooks, pictures, the task list and findings.
mod common;
use base64::prelude::{Engine, BASE64_STANDARD};
use common::*;
use image::{DynamicImage, ImageFormat, RgbImage};
use misan_harness::guard::Refused;
use misan_harness::model::*;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::tools::findings::{Finding, Severity, Verdict};
use misan_harness::tools::Output;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const BOOK: &str = r##"{
 "cells": [
  {
   "cell_type": "markdown",
   "id": "intro",
   "metadata": {},
   "source": [
    "# Title\n",
    "words"
   ]
  },
  {
   "cell_type": "code",
   "execution_count": 3,
   "id": "calc",
   "metadata": {"zebra": 1, "apple": 1.50},
   "outputs": [
    {
     "name": "stdout",
     "output_type": "stream",
     "text": [
      "42\n"
     ]
    }
   ],
   "source": [
    "x = 42\n",
    "print(x)"
   ]
  }
 ],
 "metadata": {
  "kernelspec": {"name": "python3", "language": "python"},
  "a_first": 1e3
 },
 "nbformat": 4,
 "nbformat_minor": 5
}
"##;

/// Reads the notebook a.ipynb with this text and edits it.
async fn edited(book: &str, input: Value) -> (Rig, Output) {
    let mut r = Rig::new();
    r.put("a.ipynb", book);
    let seen = r.read("a.ipynb").await;
    assert!(!seen.error, "{}", seen.text);
    let out = edit(&mut r, input).await.unwrap();
    (r, out)
}

async fn edit(r: &mut Rig, mut input: Value) -> Result<Output, Refused> {
    input["notebook_path"] = json!(r.path("a.ipynb"));
    r.call("NotebookEdit", input).await
}

async fn becomes(book: &str, input: Value, new: &str) {
    let (r, out) = edited(book, input).await;
    assert!(!out.error, "{}", out.text);
    assert_eq!(r.text("a.ipynb"), new);
}

#[tokio::test]
async fn read_shows_a_notebook_as_cells_with_their_ids() {
    let mut r = Rig::new();
    r.put("a.ipynb", BOOK);
    let t = r.read("a.ipynb").await.text;
    for part in ["id=\"intro\"", "markdown", "\t# Title\n", "id=\"calc\"", "\tprint(x)\n", "\t42\n", "NotebookEdit"] {
        assert!(t.contains(part), "{part} is missing:\n{t}");
    }
    assert!(!t.contains("cell_type") && !t.contains("zebra"), "{t}");
    let p = r.path("a.ipynb");
    let part = r.call("Read", json!({"file_path": p, "offset": 3, "limit": 1})).await.unwrap().text;
    assert!(part.starts_with("3\t") && part.contains("offset 4"), "{part}");
}

#[tokio::test]
async fn read_shortens_the_outputs_of_a_notebook() {
    let long = "9".repeat(50_000);
    let figure = json!({"image/png": "QUJD".repeat(5000), "text/plain": ["<Figure>"]});
    let outputs = json!([
        {"output_type": "display_data", "metadata": {}, "data": figure},
        {"output_type": "error", "ename": "ValueError", "evalue": "bad", "traceback": ["\u{1b}[0;31mline 1\u{1b}[0m"]},
        {"output_type": "stream", "name": "stdout", "text": long},
    ]);
    let cell = json!({"cell_type": "code", "metadata": {}, "execution_count": 1, "source": "go()", "outputs": outputs});
    let book = json!({"cells": [cell], "metadata": {}, "nbformat": 4, "nbformat_minor": 4});
    let mut r = Rig::new();
    r.put("a.ipynb", &book.to_string());
    let t = r.read("a.ipynb").await.text;
    assert!(t.len() < 6000, "{} bytes", t.len());
    for part in ["id=\"cell-0\"", "<Figure>", "image/png", "ValueError: bad", "\tline 1\n", "left out"] {
        assert!(t.contains(part), "{part} is missing:\n{t}");
    }
    assert!(!t.contains("QUJD") && !t.contains('\u{1b}'), "{t}");
}

#[tokio::test]
async fn a_replaced_cell_loses_its_outputs_and_nothing_else_changes() {
    let new = BOOK
        .replace("\"execution_count\": 3", "\"execution_count\": null")
        .replace("[\n    {\n     \"name\": \"stdout\",\n     \"output_type\": \"stream\",\n     \"text\": [\n      \"42\\n\"\n     ]\n    }\n   ]", "[]")
        .replace("\"x = 42\\n\",\n    \"print(x)\"", "\"y = \\\"é\\\"\\n\",\n    \"\\n\",\n    \"y\\n\"");
    assert_ne!(new, BOOK);
    becomes(BOOK, json!({"cell_id": "calc", "new_source": "y = \"é\"\n\ny\n"}), &new).await;
}

#[tokio::test]
async fn the_style_of_the_file_is_kept() {
    let old: Value = serde_json::from_str(BOOK).unwrap();
    // On one line, with and without spaces.
    let line = r#"{"nbformat":4,"cells":[{"source":"a","metadata":{},"cell_type":"markdown"}],"metadata":{},"nbformat_minor":4}"#;
    becomes(line, json!({"cell_id": "cell-0", "new_source": "b\nc"}), &line.replace("\"a\"", "\"b\\nc\"")).await;
    let add = json!({"cell_id": "cell-0", "new_source": "b", "cell_type": "markdown", "edit_mode": "insert"});
    becomes(line, add.clone(), &line.replace("}],", r#"},{"cell_type":"markdown","metadata":{},"source":["b"]}],"#)).await;
    let line = line.replace("\":", "\": ").replace(",\"", ", \"");
    let new = line.replace("}],", r#"}, {"cell_type": "markdown", "metadata": {}, "source": ["b"]}],"#);
    becomes(&line, add, &new).await;
    // Tabs and Windows line ends.
    let mut wide = String::new();
    for l in BOOK.lines() {
        let words = l.trim_start_matches(' ');
        wide += &format!("{}{words}\r\n", "\t".repeat(l.len() - words.len()));
    }
    let (r, out) = edited(&wide, json!({"cell_id": "intro", "new_source": "one\ntwo"})).await;
    assert!(!out.error, "{}", out.text);
    assert_eq!(r.text("a.ipynb"), wide.replace("# Title", "one").replace("words", "two"));
    let (r, _) = edited(&wide, json!({"new_source": "n", "cell_type": "code", "edit_mode": "insert"})).await;
    let new = r.text("a.ipynb");
    assert!(new.starts_with("{\r\n\t\"cells\": [\r\n\t\t{\r\n\t\t\t\"cell_type\": \"code\",\r\n"), "{new}");
    assert!(new.contains("\t\t\t\"source\": [\r\n\t\t\t\t\"n\"\r\n\t\t\t]\r\n\t\t},\r\n\t\t{\r\n"), "{new}");
    let new: Value = serde_json::from_str(&new).unwrap();
    assert_eq!(new["cells"].as_array().unwrap()[1..], old["cells"].as_array().unwrap()[..]);
}

#[tokio::test]
async fn a_new_cell_goes_after_the_named_one_or_first() {
    for (after, place) in [(None, 0), (Some("intro"), 1), (Some("calc"), 2)] {
        let input = json!({"cell_id": after, "new_source": "z = 1", "cell_type": "code", "edit_mode": "insert"});
        let (mut r, out) = edited(BOOK, input).await;
        let text = r.text("a.ipynb");
        let book: Value = serde_json::from_str(&text).unwrap();
        let cell = &book["cells"][place];
        let id = cell["id"].as_str().unwrap();
        assert!(!id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric()), "{id}");
        assert!(out.text.contains(id), "{}", out.text);
        let want = json!({"cell_type": "code", "execution_count": null, "id": id, "metadata": {}, "outputs": [],
                          "source": ["z = 1"]});
        assert_eq!(cell, &want);
        // What was added can be taken away again, without another Read.
        let out = edit(&mut r, json!({"cell_id": id, "edit_mode": "delete"})).await.unwrap();
        assert!(!out.error, "{}", out.text);
        assert_eq!(r.text("a.ipynb"), BOOK);
    }
}

#[tokio::test]
async fn cells_can_go_until_none_is_left_and_come_back() {
    let (mut r, out) = edited(BOOK, json!({"cell_id": "intro", "new_source": "", "edit_mode": "delete"})).await;
    assert!(!out.error, "{}", out.text);
    assert!(!r.text("a.ipynb").contains("Title"));
    edit(&mut r, json!({"cell_id": "calc", "edit_mode": "delete"})).await.unwrap();
    let text = r.text("a.ipynb");
    assert!(text.starts_with("{\n \"cells\": [],\n \"metadata\""), "{text}");
    assert!(r.read("a.ipynb").await.text.contains("0 cells"));
    let add = json!({"new_source": "", "cell_type": "markdown", "edit_mode": "insert"});
    let out = edit(&mut r, add).await.unwrap();
    assert!(!out.error, "{}", out.text);
    let text = r.text("a.ipynb");
    assert!(text.starts_with("{\n \"cells\": [\n  {\n   \"cell_type\": \"markdown\",\n   \"id\": \""), "{text}");
    assert!(text.contains("   \"source\": []\n  }\n ],\n \"metadata\": {\n"), "{text}");
}

#[tokio::test]
async fn a_cell_can_change_its_type() {
    let (mut r, _) = edited(BOOK, json!({"cell_id": "calc", "new_source": "t", "cell_type": "markdown"})).await;
    let book: Value = serde_json::from_str(&r.text("a.ipynb")).unwrap();
    let meta = json!({"zebra": 1, "apple": 1.5});
    assert_eq!(book["cells"][1], json!({"cell_type": "markdown", "id": "calc", "metadata": meta, "source": ["t"]}));
    edit(&mut r, json!({"cell_id": "calc", "new_source": "t", "cell_type": "code"})).await.unwrap();
    let text = r.text("a.ipynb");
    let book: Value = serde_json::from_str(&text).unwrap();
    let want = json!({"cell_type": "code", "execution_count": null, "id": "calc", "metadata": meta, "outputs": [],
                      "source": ["t"]});
    assert_eq!(book["cells"][1], want);
    assert!(text.contains("\"code\",\n   \"execution_count\": null,\n   \"id\""), "keys stay sorted: {text}");
}

#[tokio::test]
async fn a_notebook_must_have_been_read_as_it_is_now() {
    let mut r = Rig::new();
    r.put("a.ipynb", BOOK);
    let input = || json!({"cell_id": "calc", "new_source": "1"});
    assert_eq!(edit(&mut r, input()).await.unwrap_err().kind, "not read");
    r.read("a.ipynb").await;
    r.put("a.ipynb", &BOOK.replace("42", "43"));
    assert_eq!(edit(&mut r, input()).await.unwrap_err().kind, "not read");
    assert!(r.text("a.ipynb").contains("43"));
    r.read("a.ipynb").await;
    assert!(!edit(&mut r, input()).await.unwrap().error);
    assert!(!edit(&mut r, input()).await.unwrap().error, "its own change is no surprise");
    // Outside the project the user decides, as for any other change.
    let p = outside(&r.root, "b.ipynb");
    std::fs::write(&p, BOOK).unwrap();
    r.call("Read", json!({ "file_path": p })).await.unwrap();
    let input = json!({"notebook_path": p, "cell_id": "calc", "new_source": "1"});
    let e = r.call("NotebookEdit", input).await.unwrap_err();
    assert_eq!((e.kind, r.user.count()), ("declined", 1));
}

#[tokio::test]
async fn notebook_errors_say_what_to_do() {
    let mut r = Rig::new();
    r.put("a.ipynb", BOOK);
    r.read("a.ipynb").await;
    let out = edit(&mut r, json!({"cell_id": "nope", "new_source": "1"})).await.unwrap();
    assert!(out.error && out.text.contains("nope") && out.text.contains("intro, calc"), "{}", out.text);
    // Cells that have an id are not found by number.
    assert!(edit(&mut r, json!({"cell_id": "cell-1", "new_source": "1"})).await.unwrap().error);
    for (input, says) in [
        (json!({"cell_id": "calc"}), "new_source"),
        (json!({"new_source": "1"}), "cell_id"),
        (json!({"edit_mode": "delete"}), "cell_id"),
        (json!({"new_source": "1", "edit_mode": "insert"}), "cell_type"),
        (json!({"new_source": "1", "edit_mode": "move"}), "move"),
        (json!({"cell_id": "calc", "new_source": "1", "x": 1}), "x"),
    ] {
        let e = edit(&mut r, input).await.unwrap_err();
        assert!(e.kind == "arguments" && e.message.contains(says), "{e:?}");
    }
    let p = r.put("a.txt", "x");
    let e = r.call("NotebookEdit", json!({"notebook_path": p, "cell_id": "a", "new_source": ""})).await.unwrap_err();
    assert!(e.message.contains("Edit"), "{e:?}");
    assert_eq!(r.text("a.ipynb"), BOOK);
}

#[tokio::test]
async fn a_broken_notebook_is_shown_as_text_and_can_be_repaired() {
    let old = json!({"worksheets": [], "metadata": {}, "nbformat": 3, "nbformat_minor": 0}).to_string();
    let twins = BOOK.replace("\"intro\"", "\"calc\"");
    let cut = &BOOK[..BOOK.len() / 2];
    for book in [cut, "", "[]", "{\"cells\": 1, \"nbformat\": 4}", "{\"cells\": [1], \"nbformat\": 4}", &old] {
        let mut r = Rig::new();
        r.put("a.ipynb", book);
        let seen = r.read("a.ipynb").await;
        assert!(!seen.error && seen.text.contains("not a notebook"), "{}", seen.text);
        assert!(book.lines().next().is_none_or(|l| seen.text.contains(l)), "{}", seen.text);
        let out = edit(&mut r, json!({"cell_id": "calc", "new_source": "1"})).await.unwrap();
        assert!(out.error, "{}", out.text);
        assert_eq!(r.text("a.ipynb"), book);
    }
    let mut r = Rig::new();
    let p = r.put("a.ipynb", &BOOK.replace("\"intro\",", "\"intro\""));
    r.read("a.ipynb").await;
    let fix = json!({"file_path": p, "old_string": "\"intro\"", "new_string": "\"intro\","});
    assert!(!r.call("Edit", fix).await.unwrap().error);
    assert_eq!(r.text("a.ipynb"), BOOK);
    // In a good notebook a plain edit could break the JSON around the source.
    let out = r.call("Edit", json!({"file_path": p, "old_string": "x = 42", "new_string": "x = \"\""})).await.unwrap();
    assert!(out.error && out.text.contains("NotebookEdit"), "{}", out.text);
    // Two cells with the same id go by their number instead.
    let (r, out) = edited(&twins, json!({"cell_id": "cell-0", "new_source": "new"})).await;
    assert!(!out.error, "{}", out.text);
    assert!(r.text("a.ipynb").contains("\"new\"") && r.text("a.ipynb").contains("x = 42"));
}

#[tokio::test]
async fn numbers_of_cells_without_ids_are_said_to_shift() {
    let book = BOOK.replace("   \"id\": \"intro\",\n", "").replace("   \"id\": \"calc\",\n", "");
    let book = book.replace("minor\": 5", "minor\": 4");
    let add = json!({"cell_id": "cell-0", "new_source": "mid", "cell_type": "markdown", "edit_mode": "insert"});
    let (r, out) = edited(&book, add).await;
    assert!(out.text.contains("cell-1") && out.text.contains("Read"), "{}", out.text);
    let new: Value = serde_json::from_str(&r.text("a.ipynb")).unwrap();
    // No id, since those came with 4.5.
    assert_eq!(new["cells"][1], json!({"cell_type": "markdown", "metadata": {}, "source": ["mid"]}));
}

fn picture(w: u32, h: u32, f: ImageFormat) -> Vec<u8> {
    // Noise, which does not get smaller.
    let mut n = 1u32;
    let mut next = || {
        n ^= n << 13;
        n ^= n >> 17;
        n ^= n << 5;
        n as u8
    };
    let img = RgbImage::from_fn(w, h, |_, _| image::Rgb([next(), next(), next()]));
    let mut to = std::io::Cursor::new(Vec::new());
    DynamicImage::from(img).write_to(&mut to, f).unwrap();
    to.into_inner()
}

/// What the model gets to see of a file.
async fn look(r: &mut Rig, name: &str, bytes: &[u8]) -> Output {
    std::fs::write(r.root.join(name), bytes).unwrap();
    r.read(name).await
}

#[tokio::test]
async fn read_shows_pictures_by_their_content() {
    let mut r = Rig::new();
    let kinds = [
        (ImageFormat::Png, "image/png"),
        (ImageFormat::Jpeg, "image/jpeg"),
        (ImageFormat::Gif, "image/gif"),
        (ImageFormat::WebP, "image/webp"),
    ];
    for (format, media) in kinds {
        let bytes = picture(20, 10, format);
        let out = look(&mut r, "no-name.txt", &bytes).await;
        assert!(!out.error && out.text.contains(media) && out.text.contains("20x10"), "{}", out.text);
        assert_eq!((out.images.len(), out.images[0].media.as_str()), (1, media));
        assert_eq!(BASE64_STANDARD.decode(&*out.images[0].data).unwrap(), bytes, "unchanged");
    }
    // The picture counts as read, so it may be replaced, but only while it is the same.
    let p = r.path("no-name.txt");
    assert!(!r.call("Write", json!({"file_path": p, "content": "x"})).await.unwrap().error);
    look(&mut r, "no-name.txt", &picture(5, 5, ImageFormat::Png)).await;
    std::fs::write(&p, picture(6, 6, ImageFormat::Png)).unwrap();
    assert_eq!(r.call("Write", json!({"file_path": p, "content": "x"})).await.unwrap_err().kind, "not read");
    // A name alone makes no picture.
    let out = look(&mut r, "a.png", b"just words\n").await;
    assert_eq!((out.text.as_str(), out.images.len()), ("1\tjust words\n", 0));
}

#[tokio::test]
async fn large_pictures_are_scaled_down() {
    let mut r = Rig::new();
    let shown = |o: &Output| {
        let bytes = BASE64_STANDARD.decode(&*o.images[0].data).unwrap();
        assert!(bytes.len() <= 3_750_000, "{} bytes", bytes.len());
        let i = image::load_from_memory(&bytes).unwrap();
        (i.width(), i.height())
    };
    let out = look(&mut r, "wide.png", &picture(3000, 12, ImageFormat::Png)).await;
    assert_eq!(shown(&out), (2000, 8));
    assert!(out.text.contains("3000x12") && out.text.contains("2000x8"), "{}", out.text);
    // Few pixels, but a large file.
    let mut heavy = picture(30, 20, ImageFormat::Png);
    heavy.resize(6_000_000, 0);
    let out = look(&mut r, "heavy.png", &heavy).await;
    assert_eq!(shown(&out), (30, 20));
    assert!(out.images[0].data.len() < 10_000, "only the picture, not what followed it");
    // Too large as PNG in any case.
    let out = look(&mut r, "noise.png", &picture(1300, 1300, ImageFormat::Png)).await;
    assert_eq!((shown(&out), out.images[0].media.as_str()), ((1300, 1300), "image/jpeg"));
}

#[tokio::test]
async fn pictures_stay_small_enough_to_be_sent_as_text() {
    let mut r = Rig::new();
    let sent = |o: &Output| (o.images[0].data.len(), BASE64_STANDARD.decode(&*o.images[0].data).unwrap());
    // Encoded again, since every request carries it: the same pixels in fewer bytes.
    let out = look(&mut r, "a.png", &picture(800, 800, ImageFormat::Png)).await;
    let (text, bytes) = sent(&out);
    assert!(text < 1_400_000 && image::load_from_memory(&bytes).unwrap().width() == 800, "{text}");
    // Noise of the largest size does not get that small, but stays under 5 MB as base64.
    let out = look(&mut r, "b.png", &picture(2000, 2000, ImageFormat::Png)).await;
    assert!(sent(&out).0 <= 5_000_000, "{}", sent(&out).0);
}

#[tokio::test]
async fn a_photo_taken_sideways_stays_upright_when_scaled() {
    let plain = picture(2500, 50, ImageFormat::Jpeg);
    // A note after the first two bytes that says: turn this by 90 degrees.
    let tiff = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
    let note = [b"Exif\0\0", &tiff[..]].concat();
    let bytes = [&plain[..2], &[0xff, 0xe1, 0, note.len() as u8 + 2], &note, &plain[2..]].concat();
    let out = look(&mut Rig::new(), "a.jpg", &bytes).await;
    assert!(out.text.contains("50x2500") && out.text.contains("40x2000"), "{}", out.text);
}

#[tokio::test]
async fn damaged_pictures_and_other_binary_files_are_refused() {
    let mut r = Rig::new();
    // A service would refuse every later request that has a damaged picture in it.
    let whole = picture(40, 40, ImageFormat::Png);
    for bytes in [&whole[..whole.len() / 2], b"\x89PNG\r\n\x1a\n", b"\xff\xd8\xff\xe0", b"RIFF\x04\0\0\0WEBPxxxx"] {
        let out = look(&mut r, "a.png", bytes).await;
        assert!(out.error && out.text.contains("damaged") && out.images.is_empty(), "{}", out.text);
    }
    // One that claims to be 60000 pixels wide and high.
    let mut bomb = whole.clone();
    bomb[16..24].copy_from_slice(&[0, 0, 0xea, 0x60, 0, 0, 0xea, 0x60]);
    assert!(look(&mut r, "bomb.png", &bomb).await.error);
    let out = look(&mut r, "a.zip", b"PK\x03\x04\xff\xfe").await;
    assert!(out.error && out.text.contains("not text"), "{}", out.text);
}

/// Runs these calls in a session, one after the other.
async fn session(list: &[(&str, Value)], f: impl FnOnce(Config) -> Config) -> (Vec<ToolResult>, Arc<Fake>) {
    let dir = tempfile::tempdir().unwrap();
    let mut replies: Vec<_> = list.iter().map(|c| calls(std::slice::from_ref(c))).collect();
    replies.push(says("done"));
    let model = Arc::new(Fake { replies: Mutex::new(replies), ..Fake::default() });
    let user = Arc::new(Script::default());
    let config = f(Config::new(model.clone(), Settings::new(dir.path()).unwrap(), user.clone()));
    let mut agent = session::start(config).await.unwrap();
    agent.say("go", &mut |_| {}).await.unwrap();
    assert_eq!(user.count(), 0, "none of these asks");
    let sent = model.sent.lock().unwrap().last().unwrap().clone();
    let results = sent.into_iter().flat_map(|m| if let Message::Results(r) = m { r } else { vec![] }).collect();
    (results, model)
}

fn create(subject: &str) -> (&'static str, Value) {
    ("TaskCreate", json!({"subject": subject, "description": format!("All about {subject}")}))
}

fn update(id: &str, mut with: Value) -> (&'static str, Value) {
    with["taskId"] = json!(id);
    ("TaskUpdate", with)
}

const LIST: &str = "TaskList";

#[tokio::test]
async fn the_task_list_keeps_track_of_the_work() {
    let steps = [
        (LIST, json!({})),
        create("Build"),
        ("TaskCreate", json!({"subject": "Test", "description": "Run it", "activeForm": "Testing"})),
        update("2", json!({"addBlockedBy": ["1"], "owner": "scout"})),
        (LIST, json!({})),
        update("1", json!({"status": "in_progress", "subject": "Build it"})),
        ("TaskGet", json!({"taskId": "2"})),
        update("1", json!({"status": "completed"})),
        (LIST, json!({})),
        update("2", json!({"status": "deleted"})),
        ("TaskGet", json!({"taskId": "2"})),
        create("Third"),
        (LIST, json!({})),
    ];
    let (r, _) = session(&steps, |c| c).await;
    let errors: Vec<_> = r.iter().enumerate().filter(|(_, r)| r.error).map(|(i, _)| i).collect();
    assert_eq!(errors, [10], "{r:#?}");
    assert_eq!(r[0].text, "No tasks.");
    assert!(r[1].text.contains("#1") && r[2].text.contains("#2"), "{r:#?}");
    assert_eq!(r[4].text, "#1 [pending] Build\n#2 [pending] Test (scout) [blocked by #1]\n");
    for part in ["Test", "Run it", "Testing", "scout", "pending", "#1"] {
        assert!(r[6].text.contains(part), "{part}: {}", r[6].text);
    }
    assert_eq!(r[8].text, "#1 [completed] Build it\n#2 [pending] Test (scout)\n");
    assert!(r[10].text.contains("There is no task 2"), "{}", r[10].text);
    assert_eq!(r[12].text, "#1 [completed] Build it\n#3 [pending] Third\n", "numbers are not used twice");
}

#[tokio::test]
async fn the_task_list_refuses_circles_and_unknown_tasks() {
    let steps = [
        create("a"),
        create("b"),
        create("c"),
        update("1", json!({"addBlocks": ["2"]})),
        update("2", json!({"addBlocks": ["3"]})),
        // From here on all wrong.
        update("3", json!({"addBlocks": ["1"], "subject": "changed"})),
        update("1", json!({"addBlockedBy": ["3"]})),
        update("2", json!({"addBlockedBy": ["2"]})),
        update("1", json!({"addBlocks": ["3", "9"]})),
        update("9", json!({"status": "completed"})),
        update("x", json!({"status": "completed"})),
        update("1", json!({"status": "done"})),
        update("1", json!({})),
        update("1", json!({"subject": " "})),
        create(" "),
        create(&"long ".repeat(100)),
        create("two\nlines"),
        ("TaskCreate", json!({"subject": "a", "description": "x".repeat(20_000)})),
        (LIST, json!({"all": true})),
        (LIST, json!({})),
    ];
    let (r, _) = session(&steps, |c| c).await;
    let errors: Vec<_> = r.iter().map(|r| r.error).collect();
    assert_eq!(errors, [vec![false; 5], vec![true; 14], vec![false]].concat(), "{r:#?}");
    for (i, says) in [(5, "circle"), (6, "circle"), (7, "itself"), (8, "9"), (9, "TaskList"), (12, "Nothing")] {
        assert!(r[i].text.contains(says), "{says}: {}", r[i].text);
    }
    assert_eq!(r[19].text, "#1 [pending] a\n#2 [pending] b [blocked by #1]\n#3 [pending] c [blocked by #2]\n");
}

#[tokio::test]
async fn the_task_list_does_not_grow_for_ever() {
    let mut steps: Vec<_> = (0..201).map(|i| create(&format!("t{i}"))).collect();
    steps[200].1["subject"] = json!("one too many");
    steps.push(update("1", json!({"status": "deleted"})));
    steps.push(create("fits again"));
    let (r, _) = session(&steps, |mut c| {
        c.options.max_steps = 300;
        c
    })
    .await;
    assert!(r[..200].iter().all(|r| !r.error));
    assert!(r[200].error && r[200].text.contains("deleted"), "{}", r[200].text);
    assert!(!r[202].error, "{}", r[202].text);
}

#[tokio::test]
async fn sub_agents_share_the_task_list() {
    let dir = tempfile::tempdir().unwrap();
    let replies = vec![
        calls(&[create("For all")]),
        calls(&[("Agent", json!({"description": "d", "prompt": "p"}))]),
        calls(&[update("1", json!({"status": "completed"}))]),
        says("did it"),
        calls(&[(LIST, json!({}))]),
        says("done"),
    ];
    let model = Arc::new(Fake { replies: Mutex::new(replies), ..Fake::default() });
    let config = Config::new(model.clone(), Settings::new(dir.path()).unwrap(), Arc::new(Script::default()));
    session::start(config).await.unwrap().say("go", &mut |_| {}).await.unwrap();
    let last = format!("{:?}", model.sent.lock().unwrap().last().unwrap());
    assert!(last.contains("#1 [completed] For all"), "{last}");
}

#[tokio::test]
async fn findings_reach_the_program_that_asked_for_them() {
    let got: Arc<Mutex<Vec<Vec<Finding>>>> = Arc::default();
    let to = got.clone();
    let one = json!({"file": "src/a.rs", "summary": "Off by one", "failure_scenario": "An empty list panics"});
    let mut full = one.clone();
    for (k, v) in [
        ("line", json!(7)),
        ("category", json!("correctness")),
        ("severity", json!("pre_existing")),
        ("verdict", json!("CONFIRMED")),
    ] {
        full[k] = v;
    }
    let mut no_line = one.clone();
    no_line["line"] = json!(0);
    let mut empty = one.clone();
    empty["summary"] = json!("");
    let steps = [
        ("ReportFindings", json!({"findings": [full, one], "level": "high"})),
        ("ReportFindings", json!({"findings": []})),
        ("ReportFindings", json!({"findings": vec![one.clone(); 33]})),
        ("ReportFindings", json!({"findings": [no_line]})),
        ("ReportFindings", json!({"findings": [empty]})),
        ("ReportFindings", json!({"findings": [{"file": "a"}]})),
        ("ReportFindings", json!({"findings": [], "level": "huge"})),
    ];
    let (r, model) = session(&steps, |c| Config {
        findings: Some(Arc::new(move |f| to.lock().unwrap().push(f))),
        ..c
    })
    .await;
    let errors: Vec<_> = r.iter().map(|r| r.error).collect();
    assert_eq!(errors, [false, false, true, true, true, true, true], "{r:#?}");
    assert!(r[0].text.contains('2') && r[2].text.contains("32"), "{r:#?}");
    assert!(model.offered.lock().unwrap()[0].contains(&"ReportFindings".into()));
    let got = got.lock().unwrap();
    assert_eq!(got.len(), 2);
    let first = Finding {
        file: "src/a.rs".into(),
        line: Some(7),
        summary: "Off by one".into(),
        failure_scenario: "An empty list panics".into(),
        category: Some("correctness".into()),
        severity: Some(Severity::PreExisting),
        verdict: Some(Verdict::Confirmed),
        short_summary: None,
        outcome: None,
        branch: None,
    };
    assert_eq!(got[0][0], first);
    assert_eq!(got[0][1].severity, None);
    assert!(got[1].is_empty());
}

#[tokio::test]
async fn only_what_is_needed_is_offered() {
    let steps = [
        ("ReportFindings", json!({"findings": []})),
        ("NotebookEdit", json!({"notebook_path": "a.ipynb", "cell_id": "a", "new_source": ""})),
    ];
    let (r, model) = session(&steps, |c| c).await;
    assert!(r[0].error && r[0].text.contains("no tool"), "{}", r[0].text);
    assert!(r[1].error && r[1].text.contains("ToolSearch"), "{}", r[1].text);
    let offered = model.offered.lock().unwrap()[0].clone();
    assert!(offered.contains(&"TaskCreate".into()) && !offered.contains(&"NotebookEdit".into()), "{offered:?}");
}

#[tokio::test]
async fn text_that_cannot_be_shown_is_not_passed_off_as_empty() {
    let mut r = Rig::new();
    r.put("a.ipynb", &BOOK.replace("words", "\\ud800"));
    let t = r.read("a.ipynb").await.text;
    assert_eq!(t.matches("can't be shown").count(), 1, "{t}");
}

/// Whatever a file holds, Read and NotebookEdit answer and the file stays whole.
#[tokio::test]
async fn odd_notebooks_do_no_harm() {
    let mut r = Rig::new();
    let odd = [
        r#"{"cells":[{}],"nbformat":4}"#,
        r#"{"cells":[{"source":7,"outputs":7,"id":7,"cell_type":7}],"nbformat":4}"#,
        r#"{"cells":[{"id":"a","source":["\ud800"],"cell_type":"code","outputs":[7,{"output_type":"x"},{"data":[]}]}],"nbformat":4,"nbformat_minor":5}"#,
        r#"{"cells":[{"id":"a","id":"b","source":"x","source":"y","cell_type":"raw"}],"nbformat":4,"nbformat_minor":99999999999}"#,
        r#" { "nbformat" : 4 , "cells" : [ { "id" : "a" } , { "id" : "b" } ] } "#,
        "{\n\"cells\": [\n{\"id\": \"a\"}\n]\n, \"nbformat\": 4, \"nbformat_minor\": 5}",
        "\n{\"nbformat\":4,\"cells\":[{\"id\":\"a\",\"source\":\"x\",\"cell_type\":\"code\"}]}",
        "\r\n\r\n  {\"nbformat\":4,\"cells\":[{\"id\":\"a\"}]}",
        "\u{feff}{\"nbformat\":4,\"cells\":[{\"id\":\"a\"}]}",
    ];
    for book in odd {
        for input in [
            json!({"cell_id": "a", "new_source": "\u{0}\u{2028}\"\\"}),
            json!({"cell_id": "cell-0", "new_source": "q", "cell_type": "code"}),
            json!({"new_source": "q", "cell_type": "code", "edit_mode": "insert"}),
            json!({"cell_id": "a", "new_source": "q", "cell_type": "code", "edit_mode": "insert"}),
            json!({"cell_id": "a", "edit_mode": "delete"}),
        ] {
            r.put("a.ipynb", book);
            assert!(!r.read("a.ipynb").await.error, "{book}");
            let out = edit(&mut r, input.clone()).await.unwrap();
            let now = r.text("a.ipynb");
            if out.error {
                assert_eq!(now, book, "{input}: {}", out.text);
            } else {
                let cells = |t: &str| t.matches("\"id\"").count();
                assert!(cells(&now) + 1 >= cells(book), "{now}");
                assert!(r.read("a.ipynb").await.text.contains("[Notebook"), "{input} broke it: {now}");
            }
        }
    }
}
