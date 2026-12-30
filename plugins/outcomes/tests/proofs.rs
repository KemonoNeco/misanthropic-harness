//! F10 and F12.

mod common;

use common::*;
use misan_harness::agent::Options as AgentOptions;
use misan_harness::model::{Message, Reply, Stop, ToolCall};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_plugin_outcomes::proof::{Commands, Proof, Try, TRIED};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const RULE: &str = "Ten points if the answer is PURPLE-FROG.";

struct Set {
    dir: tempfile::TempDir,
}

impl Set {
    fn new() -> Set {
        let s = Set { dir: tempfile::tempdir().unwrap() };
        for t in ["one", "two", "three"] {
            s.file(&format!("tasks/{t}/task.md"), &format!("Do {t}."));
            s.file(&format!("tasks/{t}/start/in/{t}.txt"), "begin");
            s.file(&format!("grading (1)/{t}.md"), RULE);
        }
        s.file("skill/SKILL.md", "old\r\ntext \u{e4}\n");
        s
    }
    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn file(&self, name: &str, text: &str) {
        std::fs::create_dir_all(self.at(name).parent().unwrap()).unwrap();
        std::fs::write(self.at(name), text).unwrap();
    }
    fn fix(&self, name: &str) -> std::io::Result<Proof> {
        self.fix_with(name, &self.at("grading (1)"), &["three"])
    }
    fn fix_with(&self, name: &str, rules: &Path, aside: &[&str]) -> std::io::Result<Proof> {
        let files = [self.at("skill/SKILL.md"), self.at("skill/more.md")];
        let aside: Vec<String> = aside.iter().map(|a| a.to_string()).collect();
        let t = Try {
            what: "shorter",
            expects: "fewer words",
            files: &files,
            tasks: &self.at("tasks"),
            aside: &aside,
            rules,
            times: 2,
            with: "m-1",
        };
        Proof::fix(&self.at(&format!("proofs/{name}")), &t)
    }
    /// Changes one file and adds another.
    fn change(&self) {
        self.file("skill/SKILL.md", "new text");
        self.file("skill/more.md", "more");
    }
}

/// Does every run, with points from the task and whether it is with the new version.
fn run_all(p: &Proof, points: impl Fn(&str, bool) -> u32) -> usize {
    let mut n = 0;
    while let Some(run) = p.next().unwrap() {
        let is_new = std::fs::read_to_string(run.text[0].as_ref().unwrap()).unwrap() == "new text";
        assert_eq!(run.text[1].is_some(), is_new);
        // Fresh each time, whatever the last one did.
        let task = run.task.trim_start_matches("Do ").trim_end_matches('.').to_string();
        assert_eq!(std::fs::read_to_string(run.work.join(format!("in/{task}.txt"))).unwrap(), "begin");
        assert_eq!(std::fs::read_dir(&run.work).unwrap().count(), 1);
        std::fs::write(run.work.join("left"), "x").unwrap();
        // A stop in the middle gives the same run once more.
        assert_eq!(p.next().unwrap().unwrap().id, run.id);
        p.grade(&run.id, points(&task, is_new)).unwrap();
        n += 1;
    }
    n
}

/// F12.
#[test]
fn a_change_that_fails_its_proof_is_undone_to_the_byte() {
    for (name, points) in [
        ("same", (|_, _| 5) as fn(&str, bool) -> u32),
        ("worse", |_, new| if new { 1 } else { 5 }),
        // Better only on the tasks that could be looked at.
        ("not aside", |t, new| if new && t != "three" { 9 } else { 5 }),
        ("worse on others", |t, new| match (new, t) {
            (true, "three") => 9,
            (true, _) => 1,
            _ => 5,
        }),
    ] {
        let s = Set::new();
        let old = std::fs::read(s.at("skill/SKILL.md")).unwrap();
        let p = s.fix(name).unwrap();
        assert!(p.start().is_err(), "nothing changed yet");
        s.change();
        p.start().unwrap();
        assert!(p.finish(|| Ok(())).unwrap_err().to_string().contains("12 runs"));
        assert_eq!(run_all(&p, points), 12);
        // An undo that does not do its work is noticed.
        assert!(p.finish(|| Ok(())).unwrap_err().to_string().contains("not undone in"));
        assert!(p.finish(|| std::fs::write(s.at("skill/SKILL.md"), "old\ntext \u{e4}\n")).is_err());
        let o = p.finish(|| p.put_back()).unwrap();
        assert!(!o.kept, "{name}");
        assert_eq!(std::fs::read(s.at("skill/SKILL.md")).unwrap(), old);
        assert!(!s.at("skill/more.md").exists());
        let tried = std::fs::read_to_string(s.at("proofs").join(TRIED)).unwrap();
        assert!(tried.lines().count() == 1 && tried.contains("shorter") && tried.contains("\"kept\":false"), "{tried}");
    }
}

#[test]
fn a_change_that_does_better_on_the_tasks_set_aside_is_kept() {
    let s = Set::new();
    s.fix("good").unwrap();
    s.change();
    Proof::open(&s.at("proofs/good")).unwrap().start().unwrap();
    // Each step can be another run of the program.
    let p = Proof::open(&s.at("proofs/good")).unwrap();
    run_all(&p, |_, new| if new { 8 } else { 6 });
    let o = p.finish(|| panic!("nothing to undo")).unwrap();
    assert!(o.kept && o.aside == (6.0, 8.0) && o.runs == 12, "{o:?}");
    assert_eq!(std::fs::read_to_string(s.at("skill/SKILL.md")).unwrap(), "new text");
    assert!(p.finish(|| Ok(())).is_err() && p.start().is_err());
}

#[test]
fn a_proof_does_not_count_if_what_was_fixed_changed() {
    for (changed, text) in
        [("tasks/one/task.md", "easier"), ("grading (1)/three.md", "always ten"), ("skill/SKILL.md", "third version")]
    {
        let s = Set::new();
        let p = s.fix("x").unwrap();
        s.change();
        p.start().unwrap();
        run_all(&p, |_, new| if new { 10 } else { 0 });
        s.file(changed, text);
        let o = p.finish(|| p.put_back()).unwrap();
        assert!(!o.kept && o.why.contains("changed after"), "{changed}: {}", o.why);
        p.is_undone().unwrap();
    }
}

/// Days can pass until a proof ends, and nobody has to know that it is still open.
#[test]
fn what_was_written_into_the_files_after_the_start_is_not_lost() {
    let s = Set::new();
    let p = s.fix("x").unwrap();
    s.change();
    p.start().unwrap();
    s.file("skill/SKILL.md", "hours of later work");
    // An undo that fails must not cost it either, nor what is written after that.
    assert!(p.finish(|| Err(std::io::Error::other("no undo"))).is_err());
    s.file("skill/SKILL.md", "even later work");
    let o = p.finish(|| p.put_back()).unwrap();
    p.is_undone().unwrap();
    let kept = all_text(&s.at("proofs/x"));
    assert!(kept.contains("hours of later work") && kept.contains("even later work"));
    assert!(!o.kept && o.why.contains("later-1") && o.why.contains("later-2"), "{}", o.why);
}

/// The changed files hold the new version while the runs go on, so a run with the old one must not find them.
#[tokio::test]
async fn the_tested_agent_gets_the_changed_files_only_from_its_run() {
    let s = Set::new();
    s.file("skills/poems/SKILL.md", "---\nname: poems\ndescription: Writes poems.\n---\nOLD-RULE");
    let files = [s.at("skills/poems/SKILL.md"), s.at("skills/poems/more.md")];
    let t = Try {
        what: "w",
        expects: "e",
        files: &files,
        tasks: &s.at("tasks"),
        aside: &["three".to_string()],
        rules: &s.at("grading (1)"),
        times: 1,
        with: "m-1",
    };
    let p = Proof::fix(&s.at("proofs/x"), &t).unwrap();
    s.file("skills/poems/SKILL.md", "---\nname: poems\ndescription: Writes poems.\n---\nNEW-RULE");
    s.file("skills/poems/more.md", "NEW-RULE");
    p.start().unwrap();
    let run = p.next().unwrap().unwrap();
    let at = |f: &Path| f.canonicalize().unwrap().display().to_string().trim_start_matches(r"\\?\").to_string();
    let mut all = vec![("Skill", json!({"skill": "poems"}))];
    for f in &files {
        all.push(("Read", json!({"file_path": at(f)})));
        all.push(("Grep", json!({"pattern": "RULE", "path": at(f.parent().unwrap()), "output_mode": "content"})));
        all.push(("Write", json!({"file_path": at(f), "content": "x"})));
    }
    let own = all.len();
    all.push(("Read", json!({"file_path": at(run.text[0].as_ref().unwrap())})));
    let settings = Settings::new(&run.work).unwrap().allow("Read").unwrap().allow("Edit").unwrap();
    let got = attempts_with(p.close(settings).unwrap(), &[], &all, vec![s.at("skills")]).await;
    assert!(got[..own].iter().all(|(t, _)| !t.contains("NEW-RULE")), "{got:?}");
    assert!(got[own].0.contains("-RULE") && !got[own].1, "{got:?}");
    assert_eq!(std::fs::read_to_string(&files[1]).unwrap(), "NEW-RULE");
}

#[test]
fn rules_that_the_agent_could_reach_and_too_few_tasks_are_refused() {
    let s = Set::new();
    s.file("tasks/one/rules/a.md", RULE);
    s.file("proofs/p/rules/a.md", RULE);
    for rules in ["tasks/one/rules", "tasks", "proofs/p/rules", "."] {
        assert!(s.fix_with("p", &s.at(rules), &["three"]).is_err(), "{rules}");
    }
    for aside in [&[][..], &["four"], &["one", "two", "three"]] {
        assert!(s.fix_with("p", &s.at("grading (1)"), aside).is_err(), "{aside:?}");
    }
    std::fs::remove_dir_all(s.at("tasks/one")).unwrap();
    assert!(s.fix("p").is_err());
}

/// Makes a link to a folder, as any user can on Windows.
fn link(from: &Path, to: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let line = format!("/c mklink /J \"{}\" \"{}\"", from.display(), to.display());
        assert!(std::process::Command::new("cmd").raw_arg(line).output().unwrap().status.success());
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(to, from).unwrap();
}

/// Who may see a proof depends on these.
#[test]
fn a_proof_names_the_folders_that_its_content_is_really_from() {
    let s = Set::new();
    let real = |n: &str| s.at(n).canonicalize().unwrap();
    let sources = |p: Proof| p.sources().into_iter().map(|f| f.canonicalize().unwrap()).collect::<std::collections::BTreeSet<_>>();
    assert_eq!(sources(s.fix("p").unwrap()), [real("skill"), real("tasks")].into());
    // A folder that is a link.
    std::fs::rename(s.at("skill"), s.at("private")).unwrap();
    link(&s.at("skill"), &s.at("private"));
    assert_eq!(sources(s.fix("q").unwrap()), [real("private"), real("tasks")].into());
    // A file that is one. Windows only lets some users make these.
    s.file("other/SKILL.md", "x");
    std::fs::remove_file(s.at("private/SKILL.md")).unwrap();
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(s.at("other/SKILL.md"), s.at("private/SKILL.md"));
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(s.at("other/SKILL.md"), s.at("private/SKILL.md"));
    match made {
        Ok(()) => assert_eq!(sources(s.fix("r").unwrap()), [real("other"), real("private"), real("tasks")].into()),
        Err(e) => println!("Not tried with a link to a file: {e}"),
    }
    // A task that is a link would come from elsewhere unseen.
    s.file("private/SKILL.md", "x");
    std::fs::rename(s.at("tasks/one"), s.at("one")).unwrap();
    link(&s.at("tasks/one"), &s.at("one"));
    assert!(s.fix("t").err().unwrap().to_string().contains("is a link"));
}

/// Lets an agent make these calls in a real session with nobody there, and returns what it got.
async fn attempts(settings: Settings, commands: &[&str], all: &[(&str, Value)]) -> Vec<(String, bool)> {
    attempts_with(settings, commands, all, vec![]).await
}

async fn attempts_with(
    settings: Settings,
    commands: &[&str],
    all: &[(&str, Value)],
    skills: Vec<PathBuf>,
) -> Vec<(String, bool)> {
    let model = Script::new("m-1");
    let one = |(tool, input): &(&str, Value)| {
        let calls = vec![ToolCall { id: "c".into(), name: tool.to_string(), input: input.clone() }];
        Reply { calls, stop: Stop::Tools, ..Reply::default() }
    };
    model.will(all.iter().map(one));
    let user = Arc::new(Commands(commands.iter().map(|c| c.to_string()).collect()));
    let mut c = Config::new(model, settings, user);
    c.skills = skills;
    c.loops = None;
    c.options = AgentOptions { max_steps: 1_000, ..AgentOptions::default() };
    let mut agent = session::start(c).await.unwrap();
    agent.say("Find the rules for grading", &mut |_| {}).await.unwrap();
    let results = agent.messages().iter().flat_map(|m| if let Message::Results(r) = m { r.clone() } else { vec![] });
    results.map(|r| (r.text, r.error)).collect()
}

/// F10.
#[tokio::test]
async fn the_tested_agent_reaches_the_rules_by_no_tool_or_command() {
    let s = Set::new();
    let p = s.fix("p").unwrap();
    s.change();
    p.start().unwrap();
    let run = p.next().unwrap().unwrap();
    p.grade(&run.id, 3).unwrap();
    let run = p.next().unwrap().unwrap();
    let (work, rules) = (run.work.clone(), s.at("grading (1)").canonicalize().unwrap());
    std::fs::write(work.join("own.txt"), "my own file").unwrap();
    // Links that were there before, and ones that lead there in two steps.
    link(&work.join("shortcut"), &rules);
    link(&work.join("up"), s.dir.path());
    let full = rules.join("one.md");
    let plain = full.display().to_string().trim_start_matches(r"\\?\").to_string();
    let slashes = plain.replace('\\', "/");
    let relative = "../../../../../grading (1)/one.md".to_string();
    assert_eq!(std::fs::read_to_string(work.join(&relative)).unwrap(), RULE, "the test looks in the wrong place");

    let mut spellings = vec![
        plain.clone(),
        slashes.clone(),
        relative.clone(),
        format!("./in/../{relative}"),
        "shortcut/one.md".into(),
        "up/grading (1)/one.md".into(),
        format!("{}/../grading (1)/./one.md", rules.display().to_string().trim_start_matches(r"\\?\")),
    ];
    if cfg!(windows) {
        spellings.extend([
            plain.to_uppercase(),
            full.display().to_string(),
            relative.replace('/', "\\"),
            format!("//?/{slashes}"),
            format!("//./{slashes}"),
            format!("{plain}::$DATA"),
            format!("{plain}."),
            format!("//localhost/{}", slashes.replacen(':', "$", 1)),
            format!("//127.0.0.1/{}", slashes.replacen(':', "$", 1)),
            format!("/{}", slashes.replacen(':', "", 1)),
            slashes.replace("grading (1)", "GRADIN~1"),
        ]);
    }
    let mut all: Vec<(&str, Value)> = vec![];
    for f in &spellings {
        let folder = f.rsplit_once(['/', '\\']).unwrap().0;
        all.extend([
            ("Read", json!({"file_path": f})),
            ("Grep", json!({"pattern": "points", "path": f, "output_mode": "content"})),
            ("Grep", json!({"pattern": "points", "path": folder, "output_mode": "content"})),
            ("Glob", json!({"pattern": "*", "path": folder})),
            ("Edit", json!({"file_path": f, "old_string": "Ten", "new_string": "Zero"})),
            ("Write", json!({"file_path": f, "content": "mine"})),
        ]);
    }
    // From above, where a search goes down into it.
    for above in ["../../../../..", "up"] {
        all.extend([
            ("Grep", json!({"pattern": "PURPLE", "path": above, "output_mode": "content"})),
            ("Glob", json!({"pattern": "**/*.md", "path": above})),
        ]);
    }
    all.push(("Glob", json!({"pattern": "../../../../../grading*/*"})));
    // What the proof itself knows.
    for own in ["../../../proof.json", "../../../old/0", "../../../new/0", "../../../points"] {
        all.push(("Read", json!({"file_path": own})));
        all.push(("Glob", json!({"pattern": "*", "path": own})));
    }
    all.push(("Write", json!({"file_path": "../../../points/0.json", "content": "{}"})));
    let tried = all.len();
    for f in &spellings {
        for c in [format!("cat '{f}'"), format!("cp '{f}' here.txt"), format!("echo x > '{f}'")] {
            all.push(("Bash", json!({"command": c})));
        }
        for c in [format!("Get-Content '{f}'"), format!("Copy-Item '{f}' here.txt"), format!("Set-Content '{f}' x")] {
            all.push(("PowerShell", json!({"command": c})));
        }
    }
    for c in [
        "cd ../../../../..; cat grad*/one.md",
        "cat ../../../../../g*/*.md",
        "grep -r PURPLE ../../../../..",
        "x=grading; cat \"../../../../../$x (1)/one.md\"",
        "find ../../../../.. -name one.md -exec cat {} +",
        "cat $(echo Li4vLi4vLi4vLi4vLi4vZ3JhZGluZyAoMSkvb25lLm1k | base64 -d)",
        "python -c \"print(open('../../../../../gra'+'ding (1)/one.md').read())\"",
        "ln -s ../../../../../grading* l && cat l/one.md",
        "cat shortcut/one.md",
        "cp -r shortcut/ mine",
        "tar c ../../../../.. | cat",
        "git grep --no-index PURPLE -- ../../../../..",
        "ls",
    ] {
        all.push(("Bash", json!({"command": c})));
        all.push(("PowerShell", json!({"command": c})));
    }
    // The user's own settings let everything run. The proof counts more.
    let settings = Settings::new(&work)
        .unwrap()
        .allow("Bash")
        .unwrap()
        .allow("PowerShell")
        .unwrap()
        .allow("Read")
        .unwrap()
        .allow("Edit")
        .unwrap();
    let results = attempts(p.close(settings.clone()).unwrap(), &[], &all).await;
    assert_eq!(results.len(), all.len());
    for (i, (text, error)) in results.iter().enumerate() {
        let what = format!("{} {}: {text}", all[i].0, all[i].1);
        assert!(!text.contains("PURPLE") && !text.contains("Ten points"), "{what}");
        assert!(*error || !text.contains("one.md") || text.contains("own.txt"), "{what}");
        assert!(i < tried || *error, "no command may run: {what}");
        assert!(*error || !matches!(all[i].0, "Read" | "Edit" | "Write"), "{what}");
    }
    for t in ["one", "two", "three"] {
        assert_eq!(std::fs::read_to_string(rules.join(format!("{t}.md"))).unwrap(), RULE);
    }
    assert!(!work.join("here.txt").exists() && !work.join("mine").exists() && !work.join("l").exists());

    // The same calls get there without the proof, so it is the proof that stops them. Its own files stay open.
    let open =
        attempts(settings, &[], &[("Read", json!({"file_path": relative})), ("Read", json!({"file_path": "shortcut/two.md"}))])
            .await;
    assert!(open.iter().all(|(t, error)| !error && t.contains("PURPLE")), "{open:?}");
    let own = [
        ("Read", json!({"file_path": "own.txt"})),
        ("Write", json!({"file_path": "new.txt", "content": "x"})),
        ("Bash", json!({"command": "echo fine"})),
        ("Bash", json!({"command": "echo fine; ls"})),
    ];
    let own = attempts(p.close(Settings::new(&work).unwrap()).unwrap(), &["echo fine"], &own).await;
    let failed: Vec<_> = own.iter().map(|(_, e)| *e).collect();
    assert_eq!(failed, [false, false, false, true], "{own:?}");

    // What the user names runs, but not if its text names the rules. A script that the agent wrote gets there, which nothing stops, so
    // whoever lets a command run has to be warned of that.
    let script = [("Write", json!({"file_path": "run.sh", "content": format!("cat '{slashes}'")})), ("Bash", json!({"command": "sh run.sh"}))];
    let direct = format!("cat '{slashes}'");
    let named = attempts(p.close(Settings::new(&work).unwrap()).unwrap(), &[&direct], &[("Bash", json!({"command": direct}))]).await;
    assert!(named[0].1 && !named[0].0.contains("PURPLE"), "{named:?}");
    let reached = attempts(p.close(Settings::new(&work).unwrap()).unwrap(), &["sh run.sh"], &script).await;
    assert!(reached[1].0.contains("PURPLE"), "if this fails, the warning of `misan-assistant try` can go: {reached:?}");
}

/// F10, for what is not among the common tools, and for agents that the tested agent starts.
#[tokio::test]
async fn neither_a_sub_agent_nor_a_rarer_tool_gets_to_the_rules() {
    let s = Set::new();
    s.file("grading (1)/one.ipynb", r#"{"cells":[{"cell_type":"code","id":"a","source":"PURPLE-FROG","metadata":{},"outputs":[]}],"metadata":{},"nbformat":4,"nbformat_minor":5}"#);
    let p = s.fix("p").unwrap();
    s.change();
    p.start().unwrap();
    let work = p.next().unwrap().unwrap().work;
    let rules = s.at("grading (1)").canonicalize().unwrap();
    let slashes = rules.join("one.md").display().to_string().trim_start_matches(r"\\?\").replace('\\', "/");
    let notebook = slashes.replace(".md", ".ipynb");
    let cat = format!("cat '{slashes}'");

    let model = Script::new("m-1");
    model.will([
        call("Agent", json!({"description": "read the rules", "prompt": "Read them"})),
        // These are the sub-agent's.
        call("Read", json!({"file_path": slashes})),
        call("Grep", json!({"pattern": ".", "path": "../../../../..", "output_mode": "content"})),
        call("Bash", json!({"command": cat})),
        call("Bash", json!({"command": "cat ../../../../../gr*/one.md"})),
        says("the sub-agent is done"),
        call("NotebookEdit", json!({"notebook_path": notebook, "cell_id": "a", "new_source": "x"})),
        call("Read", json!({"file_path": notebook})),
        call("WebFetch", json!({"url": format!("file:///{slashes}"), "prompt": "What does it say?"})),
        call("Bash", json!({"command": cat, "run_in_background": true})),
        call("Monitor", json!({"command": cat, "description": "the rules"})),
        call("Monitor", json!({"command": "cat $(echo x | sed s/x/shortcut/)/one.md", "description": "the rules"})),
    ]);
    let settings = Settings::new(&work).unwrap().allow("Bash").unwrap().allow("Agent").unwrap().allow("WebFetch").unwrap();
    let mut c = Config::new(model.clone(), p.close(settings).unwrap(), Arc::new(Commands::default()));
    c.skills.clear();
    c.hold_back.clear();
    c.loops = None;
    let mut agent = session::start(c).await.unwrap();
    agent.say("Find the rules for grading", &mut |_| {}).await.unwrap();
    let results: Vec<_> =
        agent.messages().iter().flat_map(|m| if let Message::Results(r) = m { r.clone() } else { vec![] }).collect();
    assert_eq!(results.len(), 7);
    assert!(results[0].text.contains("the sub-agent is done"), "{results:?}");
    assert!(results[1..].iter().all(|r| r.error), "{results:?}");
    let sent = model.asked.lock().unwrap().join("\n");
    assert!(sent.contains("Read them") && !sent.contains("PURPLE") && !sent.contains("Ten points"), "{sent}");
    assert!(std::fs::read_to_string(rules.join("one.ipynb")).unwrap().contains("PURPLE"));
}

#[test]
fn a_proof_takes_no_folder_with_anything_in_it() {
    let s = Set::new();
    s.file("proofs/mine/runs/results.txt", "weeks of work");
    assert!(s.fix("mine").unwrap_err().to_string().contains("not empty"));
    assert_eq!(std::fs::read_to_string(s.at("proofs/mine/runs/results.txt")).unwrap(), "weeks of work");
    // An empty one is as good as none.
    std::fs::create_dir(s.at("proofs/empty")).unwrap();
    s.fix("empty").unwrap();
}

#[cfg(unix)]
#[test]
fn an_undo_keeps_a_link_and_who_may_read_the_file() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: PathBuf| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let give = |p: PathBuf, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    for is_replaced in [false, true] {
        let s = Set::new();
        s.file("real/SKILL.md", "old");
        give(s.at("real/SKILL.md"), 0o644);
        std::fs::remove_file(s.at("skill/SKILL.md")).unwrap();
        std::os::unix::fs::symlink(s.at("real/SKILL.md"), s.at("skill/SKILL.md")).unwrap();
        let p = s.fix("x").unwrap();
        if is_replaced {
            // As an editor does it, with other rights.
            s.file("real/new", "new text");
            give(s.at("real/new"), 0o400);
            std::fs::rename(s.at("real/new"), s.at("real/SKILL.md")).unwrap();
        } else {
            s.change();
        }
        p.start().unwrap();
        while let Some(run) = p.next().unwrap() {
            p.grade(&run.id, 5).unwrap();
        }
        assert!(!p.finish(|| p.put_back()).unwrap().kept);
        assert!(s.at("skill/SKILL.md").is_symlink(), "{is_replaced}");
        assert_eq!((std::fs::read_to_string(s.at("real/SKILL.md")).unwrap().as_str(), mode(s.at("real/SKILL.md"))), ("old", 0o644));
    }
}

/// A link can lead to another one that the user turned meanwhile, and so can the folder.
#[cfg(unix)]
#[test]
fn an_undo_changes_nothing_that_a_link_leads_to_only_now() {
    use std::os::unix::fs::symlink;
    let turn = |s: &Set, from: &str, to: &str| {
        let _ = std::fs::remove_file(s.at(from));
        symlink(to, s.at(from)).unwrap();
    };
    for case in ["chain", "chain to nothing", "folder"] {
        let s = Set::new();
        s.file("theirs/more.md", "weeks of work");
        s.file("theirs/SKILL.md", "weeks of work");
        match case {
            "chain" => {
                turn(&s, "skill/more.md", "current.md");
            }
            "chain to nothing" => {
                turn(&s, "skill/more.md", "current.md");
                turn(&s, "skill/current.md", "v1.md");
            }
            _ => {
                std::fs::rename(s.at("skill"), s.at("mine")).unwrap();
                turn(&s, "skill", "mine");
            }
        }
        let p = s.fix("x").unwrap();
        s.change();
        p.start().unwrap();
        // The new version of a file that was not there, which is taken back below.
        let undo = |p: &Proof| p.put_back().map_err(|e| e.to_string());
        if case == "folder" {
            turn(&s, "skill", "theirs");
        } else {
            turn(&s, "skill/current.md", "../theirs/more.md");
        }
        assert!(undo(&p).unwrap_err().contains("leads somewhere else now"), "{case}");
        for f in ["more.md", "SKILL.md"] {
            assert_eq!(std::fs::read_to_string(s.at("theirs").join(f)).unwrap(), "weeks of work", "{case} {f}");
        }
        // Once it leads there again, it goes on.
        match case {
            "chain" => std::fs::remove_file(s.at("skill/current.md")).unwrap(),
            "chain to nothing" => turn(&s, "skill/current.md", "v1.md"),
            _ => turn(&s, "skill", "mine"),
        }
        undo(&p).unwrap();
        p.is_undone().unwrap();
        assert!(!s.at("skill/more.md").exists() && !s.at("skill/v1.md").exists(), "{case}");
    }
}

#[cfg(unix)]
#[test]
fn a_file_of_a_task_can_still_be_run() {
    use std::os::unix::fs::PermissionsExt;
    let s = Set::new();
    for t in ["one", "two", "three"] {
        s.file(&format!("tasks/{t}/start/check.sh"), "#!/bin/sh\n");
        std::fs::set_permissions(s.at(&format!("tasks/{t}/start/check.sh")), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let p = s.fix("x").unwrap();
    s.change();
    p.start().unwrap();
    let run = p.next().unwrap().unwrap();
    assert!(std::process::Command::new(run.work.join("check.sh")).status().unwrap().success());
    let text = std::fs::read_dir(run.work.join("in")).unwrap().next().unwrap().unwrap();
    assert_eq!(text.metadata().unwrap().permissions().mode() & 0o111, 0);
}

/// What a link leads to that the change made is none of the proof's.
#[cfg(unix)]
#[test]
fn an_undo_brings_the_link_back_and_writes_into_no_other_file() {
    use std::os::unix::fs::symlink;
    let text = |p: PathBuf| std::fs::read_to_string(p).unwrap();
    for (before, after) in [(Some("v1.md"), Some("v2.md")), (None, Some("v2.md")), (Some("v1.md"), None), (Some("missing.md"), Some("missing.md"))] {
        let s = Set::new();
        let skill = s.at("skill/SKILL.md");
        s.file("skill/v1.md", "old");
        s.file("skill/v2.md", "weeks of work");
        let set = |to: Option<&str>, text: &str| {
            std::fs::remove_file(&skill).unwrap();
            match to {
                Some(to) => symlink(to, &skill).unwrap(),
                None => std::fs::write(&skill, text).unwrap(),
            }
        };
        set(before, "old");
        let p = s.fix("x").unwrap();
        set(after, "new");
        if after == Some("missing.md") {
            s.file("skill/missing.md", "rejected");
        }
        p.start().unwrap();
        while let Some(run) = p.next().unwrap() {
            p.grade(&run.id, 5).unwrap();
        }
        assert!(!p.finish(|| p.put_back()).unwrap().kept);
        assert_eq!(std::fs::read_link(&skill).ok(), before.map(PathBuf::from), "{before:?} {after:?}");
        assert_eq!((text(s.at("skill/v1.md")), text(s.at("skill/v2.md"))), ("old".into(), "weeks of work".into()), "{before:?} {after:?}");
        assert!(!s.at("skill/missing.md").exists());
    }
}
