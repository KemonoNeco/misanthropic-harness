//! What a session sends to the model and leaves on the disk is the same with a plugin that adds nothing as without any, in all
//! kinds of set-ups.

mod common;
use common::*;
use misan_harness::features::Feature;
use misan_harness::plugin::{Plugin, Registry};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::Store;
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
    let mut model = Does::new(move |r, _| {
        let tools: Vec<_> = r.tools.iter().map(|t| format!("{} | {} | {}", t.name, t.description, t.schema)).collect();
        let m: Vec<_> = r.messages.iter().map(|m| format!("{m:?}")).collect();
        *s.lock().unwrap() += &format!("{}\n--\n{}\n--\n{}\n", r.system, tools.join("\n"), m.join("\n"));
        says("done")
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
