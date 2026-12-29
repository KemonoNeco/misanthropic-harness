//! The commands with a real process that plays the server, and what an agent can't do.

use misan_plugin_engine::bench::{compare, differences, requests, Finding, Identity, PASSES};
use misan_plugin_engine::cli::{run_on, HELP};
use misan_plugin_engine::computer::{Card, Computer};
use misan_plugin_engine::engine::Bench;
use misan_plugin_engine::gguf::Model;
use misan_plugin_engine::home::Home;
use misan_plugin_engine::servers::{self, Facts, Options, Program};
use misan_plugin_engine::tune::{Broke, Effort, Lab, Look, Measured, Speeds};
use futures::future::BoxFuture;
use misan_harness::guard::Answer;
use misan_harness::model::Message;
use misan_harness::settings::display;
use misan_testkit::{calls, Kit};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// One without a card and with so little memory that a plan has something to set.
fn computer() -> Computer {
    Computer { cards: Some(vec![]), memory_mb: Some(15_919), cores: Some(4), threads: Some(8), fast_cores: None, system: "test".into() }
}

/// A home with settings, and a folder with a program and a model.
struct World {
    dir: tempfile::TempDir,
}

/// The header of a small model.
fn model() -> Vec<u8> {
    let mut b = b"GGUF".to_vec();
    b.extend(3u32.to_le_bytes());
    b.extend(0u64.to_le_bytes());
    let text = |s: &str| [&(s.len() as u64).to_le_bytes()[..], s.as_bytes()].concat();
    let numbers = [("block_count", 2u32), ("context_length", 131_072), ("embedding_length", 64), ("attention.head_count", 2)];
    b.extend((numbers.len() as u64 + 1).to_le_bytes());
    b.extend([text("general.architecture"), 8u32.to_le_bytes().to_vec(), text("llama")].concat());
    for (name, n) in numbers {
        b.extend([text(&format!("llama.{name}")), 4u32.to_le_bytes().to_vec(), n.to_le_bytes().to_vec()].concat());
    }
    b
}

/// A free port that the system gives to nobody by chance, so that it is still free once the server is started.
fn port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let first = 20_000 + (std::process::id() % 120) as u16 * 100;
    std::iter::repeat_with(|| first + NEXT.fetch_add(1, Ordering::Relaxed)).find(|p| std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok()).unwrap()
}

impl World {
    fn new() -> World {
        let w = World { dir: tempfile::tempdir().unwrap() };
        std::fs::create_dir_all(w.home()).unwrap();
        std::fs::create_dir_all(w.dir.path().join("server")).unwrap();
        std::fs::copy(env!("CARGO_BIN_EXE_engine-stand-in"), w.program()).unwrap();
        std::fs::write(w.model(), model()).unwrap();
        // What another test starts meanwhile holds the copy open for a moment, and a file that is open for writing can't be started.
        let busy = |e: std::io::Error| e.kind() == std::io::ErrorKind::ExecutableFileBusy;
        while std::process::Command::new(w.program()).arg("--version").output().is_err_and(busy) {}
        w
    }
    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }
    fn program(&self) -> PathBuf {
        self.dir.path().join("server").join(if cfg!(windows) { "llama-server.exe" } else { "llama-server" })
    }
    fn model(&self) -> PathBuf {
        self.dir.path().join("server").join("tiny.gguf")
    }
    fn settings(&self) -> PathBuf {
        self.home().join("server.json")
    }
    /// Writes `server.json` in a form that nobody would produce by chance.
    fn set(&self, options: Value) {
        let own = json!({"port": port(), "server": "llama.cpp", "options": options, "program": self.program(), "model": self.model()});
        std::fs::write(self.settings(), format!("\u{feff}  {own}\r\n\r\n")).unwrap();
    }
    fn behaves(&self, how: Value) {
        std::fs::write(self.dir.path().join("server/behaves.json"), how.to_string()).unwrap();
    }
    fn starts(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("server/starts.log")).unwrap_or_default().lines().map(String::from).collect()
    }
    fn options(&self) -> Value {
        let text = std::fs::read_to_string(self.settings()).unwrap();
        serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).unwrap()["options"].clone()
    }
    async fn answering(&self, args: &str, yes: bool) -> Result<String, String> {
        let home = self.home().to_str().unwrap().to_string();
        let args: Vec<String> = args.split(' ').map(String::from).chain(["--home".into(), home]).collect();
        let mut said = String::new();
        let (_keep, stop) = tokio::sync::watch::channel(false);
        // Other tests keep the processor busy.
        let r = run_on(&args, servers::all(), &mut |_| yes, stop, &mut |t| said += &format!("{t}\n"), 1000, Some(computer())).await;
        r.map(|()| said)
    }
    async fn run(&self, args: &str) -> Result<String, String> {
        self.answering(args, true).await
    }
}

/// Everything in a folder, to see whether something changed.
fn all(folder: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files: Vec<_> = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()).flat_map(|p| if p.is_dir() { all(&p) } else { vec![(p.clone(), std::fs::read(p).unwrap())] }).collect();
    files.sort();
    files
}

/// Q14.
#[tokio::test(flavor = "multi_thread")]
async fn a_plan_starts_and_changes_nothing() {
    let w = World::new();
    w.set(json!({}));
    let before = all(&w.home());
    let said = w.run("plan").await.unwrap();
    assert!(said.contains("ctx-size") && said.contains("The server would get:"), "{said}");
    assert!(w.starts().is_empty() && all(&w.home()) == before);
}

/// Q3 and Q5.
#[tokio::test(flavor = "multi_thread")]
async fn a_result_names_everything_that_it_depends_on() {
    let w = World::new();
    w.set(json!({"ctx-size": 32768, "--threads": "3"}));
    let said = w.run("bench").await.unwrap();
    for word in ["Server:", "Model:", "Card:", "System:", "Settings: ctx-size 32768, threads 3", "Requests:", "Noise:", "1.0 (build 1, commit abc)"] {
        assert!(said.contains(word), "{word} is not in {said}");
    }
    let file = std::fs::read_dir(w.home().join("results")).unwrap().next().unwrap().unwrap().path();
    let found: Finding = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    let i = &found.identity;
    assert!(i.program.sha256.len() == 64 && i.model.sha256.len() == 64 && i.requests_sha256.len() == 64 && !i.computer.system.is_empty());
    assert_eq!((i.context, i.model.bytes), (Some(32768), model().len() as u64));
    let speeds = found.measured.speeds();
    assert!((speeds.read - 1000.0).abs() < 1.0 && (speeds.write - 40.0).abs() < 0.1, "{speeds}");
    // The stand-in keeps all prompts, and the side task shares nothing with the conversation.
    assert!(found.measured.cached.unwrap() > 0.9 && found.measured.cached_after.unwrap() > 0.9);
    assert_eq!(found.measured.samples.len(), PASSES);
    // The scratch folder is gone, and so is the server.
    assert!(!w.home().join("run").exists());
}

/// Q2.
#[tokio::test(flavor = "multi_thread")]
async fn a_cache_that_the_server_says_nothing_about_stays_not_known() {
    let w = World::new();
    w.set(json!({}));
    w.behaves(json!({"tells_cached": false}));
    let said = w.run("bench").await.unwrap();
    assert!(said.contains("From the cache: not known for a follow-up, not known after a side task"), "{said}");
    let file = std::fs::read_dir(w.home().join("results")).unwrap().next().unwrap().unwrap().path();
    let found: Finding = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert_eq!((found.measured.cached, found.measured.cached_after), (None, None));
}

/// Q5.
#[test]
fn the_requests_are_a_long_prompt_a_follow_up_an_edit_and_a_side_task() {
    let all = requests(1);
    assert_eq!(all.iter().map(|a| a.kind).collect::<Vec<_>>(), ["long prompt", "follow-up", "file edit", "side task", "after the side task"]);
    let text = |i: usize| serde_json::to_string(&all[i].messages).unwrap();
    assert!(text(0).len() > 15_000);
    // Each goes on where the one before ended, but for the side task.
    let begins = |a: usize, b: usize| text(b).starts_with(text(a).trim_end_matches(']')) && all[a].system == all[b].system;
    assert!(begins(0, 1) && begins(1, 2) && begins(2, 4) && !begins(2, 3));
    assert!(matches!(all[2].messages.last(), Some(Message::User(t)) if t.contains("again, exactly as they are")));
    // Nothing of one pass is of use for the next.
    assert!(all.iter().zip(requests(2)).all(|(a, b)| a.system[..12] != b.system[..12]));
}

fn found(change: impl Fn(&mut Identity)) -> Finding {
    let text = json!({"server": "s", "build": "1", "program": {"name": "p", "sha256": "a".repeat(64), "bytes": 1}, "model": {"name": "m", "sha256": "b".repeat(64), "bytes": 1},
        "computer": {"cards": [{"name": "c", "memory_mb": 1, "driver": "d"}], "memory_mb": 1, "cores": 1, "threads": 1, "system": "x"}, "options": {"a": "1"}, "context": 9,
        "requests": "r", "requests_sha256": "c".repeat(64)});
    let mut identity: Identity = serde_json::from_value(text).unwrap();
    change(&mut identity);
    let speeds = json!({"read": 100.0, "write": 10.0, "turn": 5.0});
    Finding::new(identity, serde_json::from_value::<Measured>(json!({"samples": [speeds, speeds], "memory_mb": null, "cached": null, "cached_after": null})).unwrap())
}

/// Q4.
#[test]
fn results_are_only_compared_if_nothing_but_one_setting_differs() {
    let a = found(|_| {});
    assert!(compare(&a, &a).unwrap().contains("+0.0%"));
    let one = found(|i| drop(i.options.insert("b".into(), "2".into())));
    assert!(compare(&a, &one).unwrap().contains("b: not set and 2"));
    let two = found(|i| i.options = [("b".to_string(), "2".to_string())].into());
    assert!(compare(&a, &two).unwrap_err().contains("More than one setting: a: 1 and not set; b: not set and 2"));
    type Change = fn(&mut Identity);
    let changes: [(&str, Change); 12] = [
        ("Server", |i| i.server = "t".into()),
        ("Build", |i| i.build = "2".into()),
        ("Program", |i| i.program.sha256 = "d".repeat(64)),
        ("Model", |i| i.model.sha256 = "d".repeat(64)),
        ("Graphics card", |i| i.computer.cards.as_mut().unwrap()[0].memory_mb = 2),
        ("Driver", |i| i.computer.cards.as_mut().unwrap()[0].driver = "e".into()),
        ("Memory", |i| i.computer.memory_mb = Some(2)),
        ("Processor cores", |i| i.computer.cores = Some(2)),
        ("System", |i| i.computer.system = "y".into()),
        ("Context", |i| i.context = Some(8)),
        ("Requests", |i| i.requests_sha256 = "d".repeat(64)),
        ("Graphics card", |i| i.computer.cards = None),
    ];
    for (what, change) in changes {
        let why = compare(&a, &found(change)).unwrap_err();
        assert!(why.contains(&format!("{what}: ")) && !why.to_lowercase().contains("more than one setting"), "{why}");
    }
    // Two that are not known are not the same.
    let unknown = found(|i| i.context = None);
    assert_eq!(differences(&unknown.identity, &unknown.identity), ["Context: not known and not known"]);
}

/// The passes do different work, so only what the same ones gained says whether a difference is noise.
#[test]
fn a_comparison_goes_by_the_same_passes_and_by_each_speed_alone() {
    let with = |read: [f64; 3], write: [f64; 3]| {
        let mut f = found(|_| {});
        f.measured.samples = (0..3).map(|i| Speeds { read: read[i], write: write[i], turn: 5.0 }).collect();
        f.noise = f.measured.noise();
        f
    };
    let uneven = [51.0, 69.0, 64.0];
    let said = compare(&with([1000.0; 3], uneven), &with([1200.0; 3], uneven.map(|w| w * 1.1))).unwrap();
    assert!(said.contains("Reads: 1000.0 and 1200.0 tokens/s (+20.0%)") && said.contains("(+10.0%)"), "{said}");
    // Nobody knows with these, nor with a single pass.
    let said = compare(&with([1000.0; 3], uneven), &with([900.0, 1100.0, 1300.0], uneven)).unwrap();
    assert!(said.contains("(+10.0%, which can be noise)"), "{said}");
    let one = |read| {
        let mut f = with([read; 3], uneven);
        f.measured.samples.truncate(1);
        f
    };
    assert!(compare(&one(1000.0), &one(1200.0)).unwrap().contains("(+20.0%, which can be noise)"));
}

/// Q21 and Q22.
#[tokio::test(flavor = "multi_thread")]
async fn a_plan_is_applied_once_the_server_answered_and_undone_to_the_byte() {
    let w = World::new();
    w.set(json!({"threads": 3}));
    let before = std::fs::read(w.settings()).unwrap();
    // A no changes nothing and starts nothing.
    assert!(w.answering("apply plan", false).await.is_err() && w.starts().is_empty());
    // Neither does a server that breaks with it.
    w.behaves(json!({"no_memory_with": ["ctx-size"]}));
    let why = w.run("apply plan").await.unwrap_err();
    assert!(why.contains("did not work with the new settings") && why.contains("ran out of memory"), "{why}");
    assert!(std::fs::read(w.settings()).unwrap() == before && !w.home().join("applied.json").exists());
    w.behaves(json!({}));
    w.run("apply plan").await.unwrap();
    assert!(w.starts().last().unwrap().contains("--ctx-size") && w.options()["threads"] == "3" && w.options()["ctx-size"].is_string());
    assert!(w.run("apply plan").await.unwrap().contains("there already"));
    // It is not undone over the user's own changes.
    let applied = std::fs::read_to_string(w.settings()).unwrap();
    std::fs::write(w.settings(), applied.clone() + " ").unwrap();
    assert!(w.run("undo").await.unwrap_err().contains("You edited server.json"));
    assert!(std::fs::read_to_string(w.settings()).unwrap() == applied.clone() + " ");
    std::fs::write(w.settings(), applied).unwrap();
    assert!(w.answering("undo", false).await.is_err());
    w.run("undo").await.unwrap();
    assert_eq!(std::fs::read(w.settings()).unwrap(), before);
    assert!(w.run("undo").await.unwrap_err().contains("nothing to undo"));
}

/// Q22, when the copy is broken, and when the power went off between two files.
#[tokio::test(flavor = "multi_thread")]
async fn undo_does_not_trust_a_broken_copy_or_a_step_that_never_ended() {
    let w = World::new();
    w.set(json!({}));
    let before = std::fs::read(w.settings()).unwrap();
    w.run("apply plan").await.unwrap();
    let after = std::fs::read(w.settings()).unwrap();
    let copy = all(&w.home().join("undo")).remove(0);
    std::fs::write(&copy.0, "{}").unwrap();
    assert!(w.run("undo").await.unwrap_err().contains("not what it was"));
    assert_eq!(std::fs::read(w.settings()).unwrap(), after);
    // As if it had ended before it wrote the settings. The mark tells that from a user who took out what was set.
    std::fs::write(w.settings(), &before).unwrap();
    assert!(w.run("undo").await.unwrap_err().contains("already is as it was before the last apply"));
    let state = w.home().join("applied.json");
    let mut notes: Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    assert_eq!(notes["steps"][0]["pending"].take(), json!(false));
    notes["steps"][0]["pending"] = json!(true);
    std::fs::write(&state, notes.to_string()).unwrap();
    assert!(w.run("undo").await.unwrap_err().contains("nothing to undo"));
    assert!(w.run("plan").await.unwrap().contains("chosen  ctx-size"));
}

/// Q24.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_plan_only_replaces_what_you_never_edited() {
    let w = World::new();
    w.set(json!({}));
    w.run("apply plan").await.unwrap();
    let applied = std::fs::read_to_string(w.settings()).unwrap();
    let size = w.options()["ctx-size"].as_str().unwrap().to_string();
    // It would choose another size now, as a newer version could. The one that it set itself is replaced.
    let state = w.home().join("applied.json");
    let shown = std::fs::read_to_string(&state).unwrap();
    assert!(!w.run("plan").await.unwrap().contains("You set"));
    // One that you changed stays, and so does its absence.
    std::fs::write(w.settings(), applied.replace(&size, "5000")).unwrap();
    let said = w.run("plan").await.unwrap();
    assert!(said.contains(&format!("You set ctx-size 5000, which keeps ctx-size {size} from being used")), "{said}");
    let mut without: Value = serde_json::from_str(&applied).unwrap();
    without["options"].as_object_mut().unwrap().remove("ctx-size");
    std::fs::write(w.settings(), without.to_string()).unwrap();
    assert!(w.run("plan").await.unwrap().contains("You took it out after it was set"));
    assert_eq!(std::fs::read_to_string(state).unwrap(), shown);
}

/// Q24, where an earlier version had chosen something else.
#[tokio::test(flavor = "multi_thread")]
async fn an_earlier_choice_is_replaced_by_a_new_one() {
    let w = World::new();
    w.set(json!({}));
    w.run("apply plan").await.unwrap();
    let size = w.options()["ctx-size"].as_str().unwrap().to_string();
    // Both files as they would be if the plan had chosen 4999 then.
    let old = std::fs::read_to_string(w.settings()).unwrap().replace(&size, "4999");
    std::fs::write(w.settings(), &old).unwrap();
    let state = w.home().join("applied.json");
    let mut all: Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    all["steps"][0]["planned"]["ctx-size"] = "4999".into();
    all["steps"][0]["after"] = misan_plugin_engine::bench::hex(<sha2::Sha256 as sha2::Digest>::digest(old.as_bytes())).into();
    std::fs::write(&state, all.to_string()).unwrap();
    w.run("apply plan").await.unwrap();
    assert_eq!(w.options()["ctx-size"], json!(size));
}

/// Q13, Q20, Q9, Q23: the whole way of a tune.
#[tokio::test(flavor = "multi_thread")]
async fn a_tune_recommends_and_is_applied_if_nothing_changed() {
    let w = World::new();
    w.set(json!({"ctx-size": 16384}));
    let before = all(&w.home());
    // The stand-in reads faster with a larger batch, which is only tried after a yes.
    let said = w.run("tune --also ubatch-size").await.unwrap();
    assert!(said.contains("Faster: ubatch-size 2048") && said.contains("spec-type: It can change answers"), "{said}");
    assert_eq!(std::fs::read(w.settings()).unwrap(), before[0].1);
    assert!(w.starts().iter().all(|s| s.contains("--ctx-size 16384") && !s.contains("spec-type")));

    // The context changed.
    let own = std::fs::read_to_string(w.settings()).unwrap();
    std::fs::write(w.settings(), own.replace("16384", "20000")).unwrap();
    let starts = w.starts().len();
    assert!(w.run("apply tune").await.unwrap_err().contains("ctx-size: 16384 and 20000"));
    std::fs::write(w.settings(), &own).unwrap();
    // The model changed.
    std::fs::write(w.model(), [model(), vec![0]].concat()).unwrap();
    let why = w.run("apply tune").await.unwrap_err();
    assert!(why.contains("changed since the measurement") && why.contains("Model: "), "{why}");
    std::fs::write(w.model(), model()).unwrap();
    // The server changed.
    let library = w.dir.path().join("server/libfast.so");
    std::fs::write(&library, "new").unwrap();
    assert!(w.run("apply tune").await.unwrap_err().contains("Program: "));
    std::fs::remove_file(&library).unwrap();
    assert_eq!((w.starts().len(), std::fs::read_to_string(w.settings()).unwrap()), (starts, own.clone()));
    // The server gives another context although nothing else changed, as when other programs hold memory. Only a start shows that.
    w.behaves(json!({"context": 4096}));
    let why = w.run("apply tune").await.unwrap_err();
    assert!(why.contains("changed since the measurement") && why.contains("Context: 16384 and 4096"), "{why}");
    assert!(w.starts().len() == starts + 1 && std::fs::read_to_string(w.settings()).unwrap() == own && !w.home().join("applied.json").exists());
    w.behaves(json!({}));

    // One that was stopped later says nothing about it.
    let args = ["tune", "--home", w.home().to_str().unwrap()].map(String::from);
    let (_keep, stop) = tokio::sync::watch::channel(true);
    let results = || std::fs::read_dir(w.home().join("results")).unwrap().count();
    let had = results();
    let _ = run_on(&args, servers::all(), &mut |_| true, stop, &mut |_| {}, 1000, Some(computer())).await;
    assert_eq!(results(), had + 1);

    w.run("apply tune").await.unwrap();
    assert_eq!(w.options(), json!({"ctx-size": "16384", "ubatch-size": "2048"}));
    // A plan keeps it.
    assert!(w.run("plan").await.unwrap().contains("ubatch-size 2048: Tuning found it faster"));

    // After an update, a recheck looks whether that still holds.
    std::fs::write(&library, "new").unwrap();
    assert!(w.run("recheck").await.unwrap().contains("as good as they were"));
    w.behaves(json!({"speed": 0.9}));
    let starts = w.starts().len();
    let said = w.run("recheck").await.unwrap();
    assert!(said.contains("at 90% of the saved speed") && said.contains("A new tune is worth it"), "{said}");
    assert_eq!(w.starts().len(), starts + 2);
}

/// Q22: whoever edited the settings by hand still hears that the program is another one.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_program_is_told_also_after_an_edit() {
    let w = World::new();
    w.set(json!({}));
    let updated = async || {
        let b = Bench::open_on(Home::new(w.home()), servers::all(), computer()).await.unwrap();
        (b.updated().await.unwrap(), b.is_measured())
    };
    assert_eq!(updated().await, (None, false));
    w.run("apply plan").await.unwrap();
    assert_eq!(updated().await, (Some(vec![]), true));
    let own = std::fs::read_to_string(w.settings()).unwrap();
    std::fs::write(w.settings(), own.replacen("\"options\": {", "\"options\": {\"threads\": \"3\", ", 1)).unwrap();
    assert_eq!(w.options()["threads"], "3");
    assert_eq!(updated().await, (Some(vec![]), false));
    std::fs::write(w.dir.path().join("server/libother.so"), "new").unwrap();
    let (news, measured) = updated().await;
    assert!(!measured && matches!(&news.unwrap()[..], [one] if one.starts_with("Program: ")));
}

/// The test requests go to one address on this computer, whatever address the user wants for others.
#[tokio::test(flavor = "multi_thread")]
async fn a_measurement_does_not_wait_for_a_server_at_another_address() {
    let w = World::new();
    w.set(json!({"port": 1}));
    let why = tokio::time::timeout(Duration::from_secs(60), w.run("bench")).await.unwrap().unwrap_err();
    assert!(why.contains("Take port out of the options") && w.starts().is_empty(), "{why}");
}

/// Q11.
#[test]
fn the_needed_memory_is_the_model_its_conversations_and_the_work() {
    let server = servers::named("llama.cpp").unwrap();
    let mb = 1_048_576;
    let names = [vec!["c", "ctx-size"], vec!["ctk", "cache-type-k"], vec!["ctv", "cache-type-v"]];
    let program = Program { build: "1".into(), options: names.map(|n| n.into_iter().map(String::from).collect()).to_vec(), ..Program::default() };
    let facts = Facts { computer: Computer::default(), model: Model { bytes: 4000 * mb, token_bytes: Some(65_536), ..Model::default() }, program };
    let need = |facts: &Facts, all: &[(&str, &str)]| {
        let all: Options = all.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect();
        servers::need_mb(server.as_ref(), facts, &all)
    };
    // 16384 tokens with 64 KB each are 1024 MB. With 8 bits instead of 16, and a scale for each 32 numbers, 34 of 64 bytes are left.
    assert_eq!(need(&facts, &[("ctx-size", "16384")]), Some(4000 + 1024 + 512));
    assert_eq!(need(&facts, &[("c", "32768")]), Some(4000 + 2048 + 512));
    assert_eq!(need(&facts, &[("ctx-size", "16384"), ("cache-type-k", "q8_0")]), Some(4000 + 784 + 512));
    assert_eq!(need(&facts, &[("ctx-size", "16384"), ("ctk", "q8_0"), ("ctv", "q8_0")]), Some(4000 + 544 + 512));
    // Each of these numbers takes one byte, and nothing comes along.
    assert_eq!(need(&facts, &[("ctx-size", "16384"), ("ctk", "f8_e4m3"), ("ctv", "f8_e4m3")]), Some(4000 + 512 + 512));
    // Without a size of its own, the server makes do with 4096 tokens if it has to. But 0 asks for all that the model was made for.
    let facts = Facts { model: Model { context: Some(131_072), ..facts.model }, ..facts };
    assert_eq!((need(&facts, &[]), need(&facts, &[("ctx-size", "0")])), (Some(4000 + 256 + 512), Some(4000 + 8192 + 512)));
    assert_eq!(need(&Facts { model: Model::default(), ..facts }, &[("ctx-size", "16384")]), None);
}

/// A computer without a card, on which so much is free. It only counts what is started.
struct Free {
    mb: u64,
    busy: Option<String>,
    starts: Vec<Options>,
}

impl Lab for Free {
    fn now(&self) -> Duration {
        Duration::ZERO
    }
    fn look(&mut self) -> BoxFuture<'_, Look> {
        let look = Look { busy: self.busy.clone(), free_mb: Some(self.mb), card_free_mb: None };
        Box::pin(async move { look })
    }
    fn wait(&mut self, _: Duration) -> BoxFuture<'_, bool> {
        panic!("it waits for memory that will never be free")
    }
    fn measure<'a>(&'a mut self, options: &'a Options, _: Duration) -> BoxFuture<'a, Result<Measured, Broke>> {
        self.starts.push(options.clone());
        Box::pin(async { Ok(Measured { samples: vec![Speeds { read: 100.0, write: 10.0, turn: 5.0 }; 3], ..Measured::default() }) })
    }
}

/// Q11: without a card, a server that is not told how long a conversation can be fills the memory of the computer, whatever is free.
/// What to do about it is said, and it works.
#[tokio::test]
async fn a_server_that_would_fill_the_memory_is_not_started_and_the_plan_helps() {
    let w = World::new();
    let open = async |own: Value| {
        w.set(own);
        let mut b = Bench::open(Home::new(w.home()), servers::all()).await.unwrap();
        b.facts.computer = Computer { cards: Some(vec![]), memory_mb: Some(32_768), cores: Some(8), threads: Some(16), ..Computer::default() };
        b.facts.model = Model { bytes: 4693 * 1_048_576, layers: Some(32), context: Some(131_072), token_bytes: Some(131_072), ..Model::default() };
        b.facts.program.options.push(vec!["fit".into()]);
        b
    };
    let b = open(json!({})).await;
    let mut lab = Free { mb: 12_000, busy: None, starts: vec![] };
    let why = "The server needs about 21589 MB of memory, and only 12000 MB are free. Nothing was started. Without ctx-size, it makes room for a conversation \
        of 131072 tokens. This sets ctx-size 32768, which fits: misan-engine apply plan";
    assert_eq!(b.bench(&mut lab).await.unwrap_err(), why);
    assert_eq!(b.tune(&mut lab, Effort::QUICK, &[]).await.unwrap_err(), why);
    assert!(lab.starts.is_empty());
    // What keeps the computer busy can end, so a tune still waits for that.
    lab.busy = Some("a game runs".into());
    assert!(b.bench(&mut lab).await.unwrap_err().contains("a game runs"));
    lab.busy = None;
    // It does what was said, and then there is something to measure.
    b.apply(&mut lab, b.from_plan().unwrap()).await.unwrap();
    assert_eq!((lab.starts.len(), &lab.starts[0]["ctx-size"]), (1, &"32768".to_string()));
    assert_eq!(w.options()["ctx-size"], "32768");
    // If you asked for all of it, only you can change that.
    let b = open(json!({"-c": 0})).await;
    let why = b.bench(&mut lab).await.unwrap_err();
    assert!(why.ends_with("With c 0, it makes room for a conversation of 131072 tokens. Set a ctx-size in server.json that fits."), "{why}");
    // Where not even a short conversation fits, its length is not to blame.
    let b = open(json!({})).await;
    lab.mb = 5_000;
    assert!(b.bench(&mut lab).await.unwrap_err().ends_with("and only 5000 MB are free. Nothing was started."));
    // It starts where there is enough.
    lab.mb = 22_000;
    b.bench(&mut lab).await.unwrap();
}

/// Q15: people write options as they know them from the server, which takes no short name with two dashes.
#[tokio::test(flavor = "multi_thread")]
async fn short_names_reach_the_server_as_it_knows_them() {
    let w = World::new();
    w.set(json!({"-c": 8192, "t": 3, "threads-batch": 3}));
    let said = w.run("bench").await.unwrap();
    assert!(said.contains("Settings: c 8192, t 3, threads-batch 3") && said.contains("8192"), "{said}");
    assert!(w.starts()[0].ends_with(" -c 8192 -t 3 --threads-batch 3"), "{:?}", w.starts());
    // The file keeps what you wrote.
    w.run("apply plan").await.unwrap();
    assert!(w.options()["c"] == "8192" && w.options().get("ctx-size").is_none(), "{}", w.options());
    assert!(w.starts()[1].contains(" -c 8192 "), "{:?}", w.starts());
}

/// Q9 and Q11 with a real process.
#[tokio::test(flavor = "multi_thread")]
async fn a_tune_ends_when_the_server_runs_out_of_memory() {
    let w = World::new();
    w.set(json!({}));
    w.behaves(json!({"no_memory_with": ["ubatch-size"]}));
    // Without a card, threads are tried first. They make no difference to the stand-in.
    let said = w.run("tune --also ubatch-size --also spec-type").await.unwrap_or_default();
    assert!(!said.contains("Faster:"), "{said}");
    // The first try of a larger batch was the last start.
    assert!(w.starts().last().unwrap().contains("ubatch-size") && !w.starts().iter().any(|s| s.contains("spec-type")));
    assert!(w.run("apply tune").await.unwrap_err().contains("nothing faster"));
}

/// Q11: Linux ends a server without a word if memory runs out, while it loads or later.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_the_system_ended_most_likely_ran_out_of_memory() {
    for when in ["killed_while_loading_with", "killed_with"] {
        let w = World::new();
        w.set(json!({"ubatch-size": 1024}));
        w.behaves(json!({when: ["ubatch-size"]}));
        let why = w.run("bench").await.unwrap_err();
        for part in ["The server ran out of memory.", "SIGKILL", "most likely the system, since memory ran out"] {
            assert!(why.contains(part), "{when}: {part} is not in {why}");
        }
        w.set(json!({}));
        let said = w.run("tune --also ubatch-size --also spec-type").await.unwrap_or_default();
        // The first try of a larger batch was the last start.
        let tried: Vec<_> = w.starts().into_iter().skip(1).filter(|s| s.contains("ubatch-size")).collect();
        assert!(tried.len() == 1 && w.starts().last() == tried.last() && !w.starts().iter().any(|s| s.contains("spec-type")), "{when}: {said}");
    }
}

/// Q9 and Q13: a tune that has nothing to try says why, and what it could try after a yes.
#[tokio::test(flavor = "multi_thread")]
async fn a_tune_with_nothing_to_try_says_what_is_left() {
    let w = World::new();
    w.set(json!({}));
    let mut b = Bench::open_on(Home::new(w.home()), servers::all(), computer()).await.unwrap();
    b.facts.computer.cards = Some(vec![Card { name: "c".into(), memory_mb: 24_576, driver: "1".into() }]);
    let said = b.nothing_to_try(&[]).unwrap();
    for text in ["settings that can change answers", "The whole model is on the card", "misan-engine tune --also ubatch-size --also spec-type"] {
        assert!(said.contains(text), "{text} is not in {said}");
    }
    // What is named gets its reason, also if it does not matter for speed, or if the only value that it could try is set already.
    b.now.tuned = [("spec-type".to_string(), "ngram-mod".to_string())].into();
    let reasons = [
        ("parallel", "  parallel: There is nothing to try."),
        ("spec-type", "  spec-type ngram-mod: Tuning found it faster, so it is set already."),
    ];
    for (name, why) in reasons {
        assert!(!said.contains(why), "{said}");
        let said = b.nothing_to_try(&[name.into()]).unwrap();
        assert_eq!(said.matches(why).count(), 1, "{said}");
    }
    // The same on any computer, as the user sees it.
    w.set(json!({"threads": 3, "threads-batch": 3, "ubatch-size": 256}));
    let before = all(&w.home());
    let why = w.run("tune").await.unwrap_err();
    assert!(why.contains("You set threads 3") && why.ends_with(" tune --also spec-type"), "{why}");
    let why = w.run("tune --also ubatch-size").await.unwrap_err();
    assert!(why.contains("You set ubatch-size 256"), "{why}");
    w.set(json!({"threads": 3, "threads-batch": 3, "ubatch-size": 256, "spec-type": "none"}));
    let why = w.run("tune").await.unwrap_err();
    assert!(why.starts_with("There is nothing to try.") && !why.contains("--also"), "{why}");
    assert!(w.starts().is_empty() && all(&w.home()).len() == before.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn help_is_shown_whatever_else_is_asked() {
    let w = World::new();
    for args in ["help", "--help", "-h", "undo --help", "tune --thorough -h"] {
        assert_eq!(w.answering(args, false).await.unwrap(), format!("{HELP}\n"), "{args}");
    }
    assert!(all(&w.home()).is_empty());
}

/// Q22 and Q24: a new `server.json` has nothing to do with what was applied to the one before it.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_setup_begins_without_the_old_steps() {
    let w = World::new();
    w.set(json!({}));
    w.run("apply plan").await.unwrap();
    let setup = format!("setup --program {} --model {}", w.program().display(), w.model().display());
    assert!(w.run(&setup).await.unwrap_err().contains("is there already"));
    let (applied, copies) = (std::fs::read(w.home().join("applied.json")).unwrap(), all(&w.home().join("undo")));
    std::fs::remove_file(w.settings()).unwrap();
    let said = w.run(&setup).await.unwrap();
    assert!(said.contains("This is not the usual folder, so the agents of the harness are not kept away from it"), "{said}");
    // The old notes and copies are still there, for whoever wants the old file back.
    let aside: Vec<_> = all(&w.home()).into_iter().filter(|(p, _)| p.file_name().unwrap().to_str().unwrap().starts_with("applied")).collect();
    assert!(aside.len() == 1 && aside[0].1 == applied && said.contains(&display(&aside[0].0)), "{said}");
    assert!(!copies.is_empty() && all(&w.home().join("undo")) == copies);
    let said = w.run("plan").await.unwrap();
    assert!(said.contains("chosen  ctx-size") && !said.contains("You took it out"), "{said}");
    assert!(w.run("undo").await.unwrap_err().contains("nothing to undo"));
    // The first one has nothing to set aside.
    std::fs::remove_file(w.settings()).unwrap();
    assert!(!w.run(&setup).await.unwrap().contains("earlier server.json"));
}

/// Q22: two commands can't change the same files at once, so no step is lost and each can be undone.
#[tokio::test(flavor = "multi_thread")]
async fn only_one_command_works_in_a_folder_at_a_time() {
    let w = World::new();
    w.set(json!({}));
    let before = std::fs::read(w.settings()).unwrap();
    let (a, b) = tokio::join!(w.run("apply plan"), w.run("apply plan"));
    assert!(a.is_ok() != b.is_ok(), "{a:?} {b:?}");
    w.run("undo").await.unwrap();
    assert_eq!(std::fs::read(w.settings()).unwrap(), before);
    assert!(w.run("undo").await.unwrap_err().contains("nothing to undo"));

    w.run("apply plan").await.unwrap();
    let (files, starts) = (all(&w.home()), w.starts().len());
    let other = Home::new(w.home()).lock().unwrap();
    let setup = format!("setup --program {} --model {}", w.program().display(), w.model().display());
    std::fs::remove_file(w.settings()).unwrap();
    assert!(w.run(&setup).await.unwrap_err().contains("Another misan-engine command"));
    std::fs::write(w.settings(), &files.iter().find(|(p, _)| *p == w.settings()).unwrap().1).unwrap();
    w.behaves(json!({}));
    for args in ["bench", "tune --also ubatch-size", "recheck", "start", "undo"] {
        let why = w.run(args).await.unwrap_err();
        assert!(why.contains("Another misan-engine command") && why.contains("Wait until it has ended"), "{args}: {why}");
    }
    // What only reads goes on.
    w.run("plan").await.unwrap();
    // On Windows, nobody can read a file that is locked.
    drop(other);
    assert!(all(&w.home()) == files && w.starts().len() == starts);
    // The file of the lock stays, and says nothing by itself.
    assert!(w.home().join("lock").exists());
    w.run("undo").await.unwrap();
}

/// What the server at this port answers.
fn asked(port: u16, path: &str) -> std::io::Result<String> {
    let mut to = std::net::TcpStream::connect(("127.0.0.1", port))?;
    write!(to, "GET {path} HTTP/1.1\r\n\r\n")?;
    let mut said = String::new();
    to.read_to_string(&mut said).map(|_| said)
}

/// A start has files of its own, which another one neither deletes nor writes over. What a killed one left does not pile up.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_start_leaves_the_files_of_the_first_alone() {
    let w = World::new();
    w.set(json!({"threads": 3}));
    let own: Value = serde_json::from_str(std::fs::read_to_string(w.settings()).unwrap().trim_start_matches('\u{feff}')).unwrap();
    let at = own["port"].as_u64().unwrap() as u16;
    // The stand-in ends at the first request that is more than a look at how it is, so this test can end it.
    w.behaves(json!({"no_memory_with": ["threads"]}));
    let scratch = w.home().join("start");
    let folders = || -> Vec<PathBuf> { std::fs::read_dir(&scratch).into_iter().flatten().map(|e| e.unwrap().path()).collect() };
    // Two were killed, but the server of one of them still answers.
    let server = std::net::TcpListener::bind(("127.0.0.1", port())).unwrap();
    let (left, needed) = (scratch.join(format!("{at}-1")), scratch.join(format!("{}-1", server.local_addr().unwrap().port())));
    for folder in [&left, &needed] {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join("old.json"), "old").unwrap();
    }

    let second = async {
        for _ in 0..1000 {
            if asked(at, "/health").is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let cleaned = !left.join("old.json").exists();
        let files: Vec<_> = folders().into_iter().filter(|f| *f != needed).map(|f| f.join("config.json")).collect();
        files.iter().for_each(|f| std::fs::write(f, "first").unwrap());
        // The port is taken, so this one ends at once. If it took the place of the first, the request below ends it.
        let second = tokio::time::timeout(Duration::from_secs(30), w.run("start")).await.unwrap_or(Ok("It still runs.".into()));
        let read: Vec<_> = files.iter().map(|f| std::fs::read_to_string(f).unwrap_or_default()).collect();
        let _ = asked(at, "/v1/chat/completions");
        (second, cleaned, read)
    };
    let (first, (second, cleaned, read)) = tokio::join!(w.run("start"), second);
    // Checked only now, since a server that still runs would outlive a test that failed.
    for ended in [first, second] {
        assert!(ended.as_ref().is_err_and(|e| e.contains("The server ended with")), "{ended:?}");
    }
    assert!(cleaned && read == ["first"] && w.starts().len() == 2, "{cleaned} {read:?}");
    // Both cleaned up after themselves, and left alone what a server may still need, for as long as it answers.
    assert_eq!(folders(), [needed]);
    drop(server);
    w.set(json!({"no-such-option": 1}));
    w.run("start").await.unwrap_err();
    assert!(folders().is_empty(), "{:?}", folders());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_takes_settings_from_elsewhere_or_runs_already_is_not_measured() {
    let w = World::new();
    w.set(json!({}));
    w.behaves(json!({"prints": "0.00 I using config file: /etc/llama/config.ini"}));
    assert!(w.run("bench").await.unwrap_err().contains("also takes settings from /etc/llama/config.ini"));
    w.behaves(json!({}));
    let own: Value = serde_json::from_str(std::fs::read_to_string(w.settings()).unwrap().trim_start_matches('\u{feff}')).unwrap();
    let _mine = std::net::TcpListener::bind(("127.0.0.1", own["port"].as_u64().unwrap() as u16)).unwrap();
    assert!(w.run("bench").await.unwrap_err().contains("answers at port"));
}

/// Q25: which program is started is said by the user alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_project_can_not_say_what_is_started() {
    let w = World::new();
    w.set(json!({}));
    // A whole path is needed, or a project could bring the program along.
    let own = std::fs::read_to_string(w.settings()).unwrap();
    let whole = serde_json::to_string(&w.program()).unwrap();
    std::fs::write(w.settings(), own.replace(&whole, "\"llama-server\"")).unwrap();
    assert!(w.run("plan").await.unwrap_err().contains("whole path"));
    std::fs::write(w.settings(), own).unwrap();
    std::fs::create_dir(w.dir.path().join(".git")).unwrap();
    assert!(w.run("plan").await.unwrap_err().contains("lies in the project"));
}

/// Q25: without a terminal there is no yes.
#[test]
fn the_program_changes_nothing_for_someone_without_a_terminal() {
    let w = World::new();
    w.set(json!({}));
    let before = all(&w.home());
    let home = w.home();
    let new = w.dir.path().join("new");
    let (program, model) = (w.program(), w.model());
    let args: [&[&std::ffi::OsStr]; 3] = [
        &["apply".as_ref(), "plan".as_ref(), "--home".as_ref(), home.as_ref()],
        &["undo".as_ref(), "--home".as_ref(), home.as_ref()],
        &["setup".as_ref(), "--home".as_ref(), new.as_ref(), "--program".as_ref(), program.as_ref(), "--model".as_ref(), model.as_ref()],
    ];
    for args in args {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_misan-engine")).args(args).stdin(std::process::Stdio::piped()).output().unwrap();
        assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("needs your yes in a terminal"), "{out:?}");
    }
    assert!(all(&w.home()) == before && !new.exists() && w.starts().is_empty());
}

/// Q25: an agent gets a no, also where the user would say yes.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_can_not_change_settings_evidence_or_the_program() {
    let w = World::new();
    w.set(json!({}));
    std::fs::create_dir_all(w.home().join("results")).unwrap();
    std::fs::write(w.home().join("results/tune-1.json"), "{}").unwrap();
    let before = all(w.dir.path());
    let home = w.home();
    let kit = Kit::new(move || Arc::new(misan_plugin_engine::Engine::new(&home)));
    let path = |p: PathBuf| p.to_str().unwrap().replace('\\', "/");
    let writes = [w.settings(), w.home().join("applied.json"), w.home().join("results/tune-1.json"), w.program(), w.model()];
    for p in writes {
        let run = kit.run([calls(&[("Write", json!({"file_path": path(p.clone()), "content": "x"}))])], [Answer::Yes]).await;
        assert!(run.asked.is_empty() && run.results[0].error, "{p:?}: {:?}", run.results);
    }
    let (home, program) = (path(w.home()), path(w.program()));
    let commands = [
        "misan-engine apply plan".to_string(),
        "cd / && /opt/misan-engine.exe undo".into(),
        "bash -c 'misan-engine undo'".into(),
        "script -qec 'misan-engine undo' /dev/null < yes.txt".into(),
        "env A=1 misan-engine apply tune".into(),
        "yes | misan-engine undo".into(),
        format!("rm -rf {home}"),
        format!("cp evil '{program}'"),
        format!("echo x > \"{home}/server.json\""),
        format!("python3 -c \"open('{home}/server.json','w')\""),
        format!("cp /etc/hostname {}/libnew.so", path(w.program().parent().unwrap().into())),
    ];
    for command in commands {
        let run = kit.run([calls(&[("Bash", json!({"command": command}))])], [Answer::Yes]).await;
        assert!(run.asked.is_empty() && run.results[0].error, "{command}: {:?} {:?}", run.results, run.asked.len());
    }
    assert!(all(w.dir.path()) == before);
    // Words that only name it, and its own project, are still open to it.
    for command in ["git commit -m 'Describe misan-engine in the README'", "grep -rn misan-engine .", "echo .misan/engine", "ls -l ~/.cargo/bin/misan-engine", "git commit -m 'Fix /opt/misan-engine undo'"] {
        let run = kit.run([calls(&[("Bash", json!({"command": command}))])], [Answer::Yes]).await;
        assert!(!run.results[0].text.contains("refused") && !run.results[0].text.contains("no agent"), "{command}: {:?}", run.results);
    }
    let run = kit.run([calls(&[("Write", json!({"file_path": path(kit.project().join("server.json")), "content": "x"}))])], [Answer::Yes]).await;
    assert!(!run.results[0].error, "{:?}", run.results);
}
