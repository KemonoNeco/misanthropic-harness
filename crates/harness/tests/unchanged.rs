//! What a session sends to the model and leaves on the disk is the same with a plugin that adds nothing as without any, in all
//! kinds of set-ups. Without plugins it is also the same as before the base had anything for agents that learn: `before` holds that
//! state, written by this file from commit 6fdd090.

mod common;
use common::*;
use misan_harness::features::Feature;
use misan_harness::plugin::{Plugin, Registry};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::Store;
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};

struct Nothing;

impl Plugin for Nothing {
    fn name(&self) -> &str {
        "nothing"
    }
    fn register(&self, _: &mut Registry) -> std::io::Result<()> {
        Ok(())
    }
}

fn files(dir: &Path, root: &Path, all: &mut Vec<String>) {
    for path in std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
        if path.is_dir() {
            files(&path, root, all);
        } else {
            // The number of a session is another one each time.
            let name = path.strip_prefix(root).unwrap().display().to_string();
            all.push(name.split(['/', '\\', '.']).map(|p| if p.contains('-') && p.len() > 20 { "ID" } else { p }).collect::<Vec<_>>().join("/"));
        }
    }
    all.sort();
}

/// The prompt, the tools and the messages of one set-up, and the files that there are after it.
async fn sent(root: &Path, i: usize, plugins: Vec<Arc<dyn Plugin>>) -> (String, Vec<String>) {
    let _ = std::fs::remove_dir_all(root);
    let (p, ada) = (root.join("p"), root.join("agents/ada"));
    std::fs::create_dir_all(&p).unwrap();
    std::fs::create_dir_all(ada.join("skills/cook")).unwrap();
    std::fs::create_dir_all(root.join("skills/bake")).unwrap();
    std::fs::write(p.join("AGENTS.md"), "Use tabs.").unwrap();
    for f in ["IDENTITY.md", "SOUL.md", "AGENTS.md", "USER.md"] { std::fs::write(ada.join(f), format!("Text of {f}. ").repeat(900)).unwrap(); }
    for f in ["skills/bake", "agents/ada/skills/cook"] { std::fs::write(root.join(f).join("SKILL.md"), "---\ndescription: How to.\n---\nx").unwrap(); }
    let sent: Arc<Mutex<String>> = Arc::default();
    let s = sent.clone();
    let mut model = Does::new(move |r, n| {
        let tools: Vec<_> = r.tools.iter().map(|t| format!("{} | {} | {}", t.name, t.description, t.schema)).collect();
        let m: Vec<_> = r.messages.iter().map(|m| format!("{m:?}")).collect();
        *s.lock().unwrap() += &format!("{}\n--\n{}\n--\n{}\n", r.system, tools.join("\n"), m.join("\n"));
        // The last one also starts a sub-agent.
        if i == 11 && n == 0 { calls(&[("Agent", json!({"description": "d", "prompt": "look it up"}))]) } else { says("done") }
    });
    if i == 9 { Arc::get_mut(&mut model).unwrap().window = Some(20_000); }
    let mut c = Config::new(model, Settings::new(&p).unwrap(), Arc::new(Script::default()));
    c.skills.clear();
    c.options = no_retries();
    if i != 0 { c.options.system = "You help.".into(); }
    if [2, 5, 6, 7, 9, 10].contains(&i) { (c.agents, c.agent) = (Some(root.join("agents")), Some("ada".into())); }
    if [3, 5, 7, 11].contains(&i) { c.skills = vec![root.join("skills")]; }
    if [4, 5, 7].contains(&i) { c.memory = Some(root.join("memory")); }
    if [6, 7].contains(&i) { c.store = Some(Store::open(&root.join("store")).unwrap()); }
    if i == 8 { c.layered = false; }
    if i == 10 { c.off = vec![Feature::Tasks, Feature::Memory]; }
    c.plugins = plugins;
    let mut a = session::start(c).await.unwrap();
    a.say("go", &mut |_| {}).await.unwrap();
    drop(a);
    let mut all = vec![];
    files(root, root, &mut all);
    let text = sent.lock().unwrap().clone();
    (text, all)
}

#[tokio::test]
async fn a_plugin_that_adds_nothing_changes_no_prompt_no_tool_and_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    let mut seen = vec![];
    for i in 0..12 {
        let (without, with) = (sent(&root, i, vec![]).await, sent(&root, i, vec![Arc::new(Nothing)]).await);
        assert_eq!(without, with, "set-up {i}");
        seen.push(without.0);
    }
    // The set-ups differ, so this compares something.
    seen.sort();
    seen.dedup();
    assert!(seen.len() >= 10, "{}", seen.len());
}

/// Compares with the files in `before`. Their texts are those of Windows with Git Bash.
#[cfg(windows)]
mod before {
    use super::*;
    use futures::future::BoxFuture;
    use misan_harness::guard::{Case, Reviewer, Verdict};
    use misan_harness::record::Recorder;
    use serde_json::Value;
    use std::path::PathBuf;

    /// What differs from one computer, day or run to the next goes out: folders, dates, marks, and which variables hold keys.
    fn plain(text: &str, root: &Path) -> String {
        let root = root.to_str().unwrap().trim_start_matches(r"\\?\");
        let mut text = text.replace("\r\n", "\n");
        for way in [root.replace('\\', "\\\\"), root.replace('\\', "/"), root.into()] {
            text = text.replace(&way, "ROOT");
        }
        for (before, len, name) in [("Date at the start: ", 10, "DAY"), ("end-", 8, "MARK")] {
            let mut parts = text.split(before);
            let mut out = parts.next().unwrap().to_string();
            for p in parts {
                let is_one = p.get(..len).is_some_and(|w| w.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));
                out += &if is_one { format!("{before}{name}{}", &p[len..]) } else { format!("{before}{p}") };
            }
            text = out;
        }
        // The files of the agent repeat one sentence.
        for f in ["IDENTITY.md", "SOUL.md", "AGENTS.md", "USER.md"] {
            let one = format!("Text of {f}. ");
            for n in (2..=900).rev() {
                text = text.replace(&one.repeat(n), &format!("[{n} times: {one}]"));
            }
        }
        let is_ours = |l: &&str| !l.starts_with("Commands don't get these variables");
        text.split('\n').filter(is_ours).collect::<Vec<_>>().join("\n")
    }

    /// What is in the store, if there is one.
    fn saved(root: &Path) -> String {
        let file = root.join("store/sessions.db");
        if !file.exists() { return String::new(); }
        let db = rusqlite::Connection::open(file).unwrap();
        let mut out = String::new();
        for sql in ["SELECT kind, data FROM events ORDER BY id", "SELECT key, data FROM state ORDER BY key"] {
            let mut q = db.prepare(sql).unwrap();
            let lines = q.query_map([], |r| Ok(format!("{} | {}\n", r.get::<_, String>(0)?, r.get::<_, String>(1)?))).unwrap();
            lines.for_each(|l| out += &l.unwrap());
        }
        out
    }

    /// What each set-up sends and leaves behind, and the record of one, each with the name of its file.
    async fn all() -> Vec<(String, String)> {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("root");
        let mut all = vec![];
        for i in 0..12 {
            let (text, files) = sent(&root, i, vec![]).await;
            all.push((format!("{i}.txt"), plain(&format!("{text}--\n{}\n{}", files.join("\n"), saved(&root)), &root)));
        }
        all.push(("record.txt".into(), record(&root).await));
        all
    }

    /// Writes the files anew. They were made by putting this file into an archive of commit 6fdd090 and starting this there. If the
    /// base changes on purpose what it sends, start it here, and look at each difference in the files before you keep it.
    #[tokio::test]
    #[ignore = "writes the files that the others compare with"]
    async fn write_what_there_is_now() {
        std::fs::create_dir_all(folder()).unwrap();
        for (name, text) in all().await { std::fs::write(folder().join(name), text).unwrap(); }
    }

    fn folder() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/before")
    }

    fn from_before(name: &str) -> String {
        std::fs::read_to_string(folder().join(name)).unwrap().replace("\r\n", "\n")
    }

    #[tokio::test]
    async fn without_plugins_all_is_sent_and_kept_as_before_there_was_any_learning() {
        let all = all().await;
        assert_eq!(all.len(), 13);
        for (name, now) in all.iter().filter(|(name, _)| name != "record.txt") {
            let old = from_before(name);
            let differs = now.lines().zip(old.lines()).find(|(a, b)| a != b);
            assert!(*now == old, "{name}, first now and then before: {differs:?}");
            // The prompt and the tools are really in it.
            assert!(now.contains("\n--\nRead | Reads a text file") && now.contains("You help.") == (name != "0.txt"), "{name}");
        }
    }

    #[tokio::test]
    async fn the_record_only_gained_what_the_reviewer_and_the_user_decided() {
        let dir = tempfile::tempdir().unwrap();
        let now = record(&dir.path().canonicalize().unwrap().join("root")).await;
        let (decisions, others): (Vec<_>, Vec<_>) = now.lines().partition(|l| l.contains("\"kind\":\"decision\""));
        assert_eq!(others, from_before("record.txt").lines().collect::<Vec<_>>());
        let decided = |l: &&str| {
            let l: Value = serde_json::from_str(l).unwrap();
            ["by", "decided"].map(|k| l[k].as_str().unwrap().to_string()).join(" ")
        };
        // What the user did after no verdict belongs to it.
        assert_eq!(decisions.iter().map(decided).collect::<Vec<_>>(), ["reviewer allowed", "reviewer blocked", "reviewer unclear", "user blocked"]);
    }

    /// Allows, blocks, and then can't decide.
    struct Judge(Mutex<Vec<Option<Verdict>>>);

    impl Reviewer for Judge {
        fn review<'a>(&'a self, _: &'a Case) -> BoxFuture<'a, Option<Verdict>> {
            let verdict = self.0.lock().unwrap().remove(0);
            Box::pin(async { verdict })
        }
    }

    /// The record of a session with a reviewer, without the times.
    async fn record(root: &Path) -> String {
        let _ = std::fs::remove_dir_all(root);
        std::fs::create_dir_all(root.join("p")).unwrap();
        let run = |c: &str| ("Bash", json!({"command": c}));
        let steps = vec![
            calls(&[("Write", json!({"file_path": "a.txt", "content": "a"})), ("Read", json!({"file_path": "not-there"}))]),
            calls(&[run("echo one > one.txt"), run("echo two > two.txt"), run("echo three > three.txt")]),
            says("done"),
        ];
        let mut c = Config::new(Arc::new(Fake { replies: Mutex::new(steps), ..Fake::default() }), Settings::new(&root.join("p")).unwrap(), Arc::new(Script::default()));
        c.skills.clear();
        c.options = no_retries();
        c.reviewer = Some(Arc::new(Judge(Mutex::new(vec![Some(Verdict::Allow), Some(Verdict::Block("it looks odd".into())), None]))));
        c.record = Recorder::to(&root.join("record")).unwrap();
        let mut a = session::start(c).await.unwrap();
        a.say("go", &mut |_| {}).await.unwrap();
        drop(a);
        let file = std::fs::read_dir(root.join("record")).unwrap().next().unwrap().unwrap().path();
        let mut out = String::new();
        for line in std::fs::read_to_string(file).unwrap().lines() {
            let mut line: Value = serde_json::from_str(line).unwrap();
            for time in ["at", "took_ms", "first_ms"] {
                if line[time].is_number() { line[time] = 0.into(); }
            }
            out += &format!("{line}\n");
        }
        plain(&out, root)
    }
}
