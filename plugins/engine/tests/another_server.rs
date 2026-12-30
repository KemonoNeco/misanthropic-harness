//! Q36: a server that nothing else knows, added with this one file. It is planned for, tuned, applied and undone without a
//! change anywhere else. Since it answers at once and on any computer, it also shows what [`Bench`] does with what it is told.

use futures::future::BoxFuture;
use misan_plugin_engine::engine::Bench;
use misan_plugin_engine::gguf::Model;
use misan_plugin_engine::home::{Home, Own};
use misan_plugin_engine::servers::*;
use misan_plugin_engine::tune::{Broke, Effort, Lab, Look, Measured, Outcome, Speeds};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

struct Quill;

impl Server for Quill {
    fn name(&self) -> &'static str {
        "quill"
    }
    fn ask<'a>(&'a self, program: &'a Path, _: &'a Path) -> BoxFuture<'a, Result<Program, String>> {
        let starts = Some(program.with_file_name("nib")).filter(|n| n.exists()).into_iter().collect();
        Box::pin(async { Ok(Program { starts, build: "quill 7".into(), options: ["room", "lanes", "spool", "aside"].map(|o| vec![o.into()]).to_vec(), ..Program::default() }) })
    }
    fn context(&self) -> &'static str {
        "room"
    }
    fn optimizations(&self) -> &'static [Optimization] {
        &[
            Optimization {
                option: "room",
                what: "How much a conversation can hold.",
                answers: Answers::Same,
                aim: Aim::Nothing,
                evidence: &["quill.md#Room"],
                review: "2027-06-30",
                blocked_by: &[],
                choose: |_, _| Choice::set(4096, "It is enough."),
                tries: |_, _| vec![],
            },
            Optimization {
                option: "lanes",
                what: "How much is written at once.",
                answers: Answers::Same,
                aim: Aim::Write,
                evidence: &["quill.md#Lanes"],
                review: "2027-06-30",
                blocked_by: &[],
                choose: |_, _| Choice::leave("Tuning can try it."),
                tries: |_, _| vec!["2".into(), "3".into()],
            },
        ]
    }
    fn harms(&self) -> &'static [Harm] {
        &[Harm { option: "spool", values: &[], why: "It writes to disk." }]
    }
    fn arguments(&self, start: &Start) -> Result<Vec<OsString>, String> {
        Ok(vec![start.model.into()])
    }
    fn is_setting(&self, variable: &str) -> bool {
        variable.starts_with("QUILL_")
    }
    fn ready(&self, _: u16) -> BoxFuture<'_, bool> {
        Box::pin(async { true })
    }
    fn no_memory(&self, printed: &str) -> bool {
        printed.contains("no room")
    }
    fn files(&self, model: &Path) -> Result<Vec<PathBuf>, String> {
        let words = model.with_file_name("words.quill");
        Ok(std::iter::once(model.to_path_buf()).chain(Some(words).filter(|w| w.exists())).collect())
    }
    fn whole(&self, model: &Path, read: Model) -> Model {
        let words = std::fs::metadata(model.with_file_name("words.quill")).map_or(0, |m| m.len());
        Model { bytes: read.bytes + words, ..read }
    }
    fn on_cards(&self, facts: &Facts, options: &Options) -> f64 {
        facts.program.value("aside", options).map_or(1.0, |_| 0.0)
    }
}

/// A computer on which three lanes are the best.
struct Pc {
    now: Duration,
    free_mb: Option<u64>,
    /// How much of that is on a card.
    card_free_mb: Option<u64>,
    /// How many tokens a conversation can have if nobody says it.
    room: Option<u64>,
    starts: usize,
}

fn pc() -> Pc {
    Pc { now: Duration::ZERO, free_mb: Some(10_000), card_free_mb: None, room: Some(1000), starts: 0 }
}

impl Lab for Pc {
    fn now(&self) -> Duration {
        self.now
    }
    fn look(&mut self) -> BoxFuture<'_, Look> {
        let look = Look { busy: None, free_mb: self.free_mb, card_free_mb: self.card_free_mb };
        Box::pin(async move { look })
    }
    fn wait(&mut self, _: Duration) -> BoxFuture<'_, bool> {
        Box::pin(async { true })
    }
    fn measure<'a>(&'a mut self, options: &'a Options, _: Duration) -> BoxFuture<'a, Result<Measured, Broke>> {
        self.now += Duration::from_secs(20);
        self.starts += 1;
        let lanes: f64 = options.get("lanes").map_or(1.0, |l| l.parse().unwrap());
        let one = Speeds { read: 100.0, write: 10.0 * lanes, turn: 5.0 * lanes };
        let context = options.get("room").and_then(|r| r.parse().ok()).or(self.room);
        Box::pin(async move { Ok(Measured { samples: vec![one; 3], context, ..Measured::default() }) })
    }
}

/// A folder with a program and a model, and settings for them in `home`.
fn new() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let (program, model) = (dir.path().join("quill"), dir.path().join("model.quill"));
    std::fs::write(&program, "program").unwrap();
    std::fs::write(&model, "weights").unwrap();
    home(&dir).setup(&Own { server: "quill".into(), program, model, port: 1, options: Options::new() }).unwrap();
    dir
}

fn home(dir: &tempfile::TempDir) -> Home {
    Home::new(dir.path().join("home"))
}

async fn opened(dir: &tempfile::TempDir) -> Bench {
    Bench::open(home(dir), vec![Box::new(Quill)]).await.unwrap()
}

fn options(all: &[(&str, &str)]) -> Options {
    all.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect()
}

/// Q25: a server can start a program that no file names, and that is as much a part of it.
#[tokio::test]
async fn what_the_server_starts_is_closed_too() {
    use misan_harness::settings::Settings;
    let dir = new();
    let nib = dir.path().join("nib");
    let stays = || {
        let settings = Settings::new(&dir.path().join("home")).unwrap();
        misan_plugin_engine::Engine::new(dir.path().join("home")).keeps_from(settings).unwrap().stays_as_it_is(&nib)
    };
    opened(&dir).await;
    // Nothing is noted for a server that starts nothing else.
    assert!(!home(&dir).file("started.json").exists());
    std::fs::write(&nib, "engine").unwrap();
    assert!(!stays());
    opened(&dir).await;
    assert!(stays());
    std::fs::remove_file(&nib).unwrap();
    opened(&dir).await;
    std::fs::write(&nib, "another").unwrap();
    assert!(!stays());
}

/// Q13: a server that makes as much room as is free has a little more or less at each start.
#[tokio::test]
async fn a_little_more_or_less_room_does_not_refuse_a_tune() {
    for (room, fits) in [(960, true), (1040, true), (900, false), (1100, false)] {
        let dir = new();
        let b = opened(&dir).await;
        assert!(matches!(b.tune(&mut pc(), Effort::QUICK, &[]).await.unwrap().report.outcome, Outcome::Faster));
        let got = b.apply(&mut Pc { room: Some(room), ..pc() }, b.from_tune().await.unwrap()).await;
        assert_eq!(got.is_ok(), fits, "{room}: {got:?}");
    }
}

#[tokio::test]
async fn a_new_server_needs_one_file() {
    let dir = new();
    let home = || home(&dir);
    let open = || opened(&dir);

    let b = open().await;
    assert_eq!(b.plan().options, options(&[("room", "4096")]));
    b.apply(&mut pc(), b.from_plan().unwrap()).await.unwrap();
    let b = open().await;
    let t = b.tune(&mut pc(), Effort::QUICK, &[]).await.unwrap();
    assert_eq!((t.report.outcome.clone(), t.report.changes.clone()), (Outcome::Faster, options(&[("lanes", "3")])), "{}", t.report);
    assert!(t.report.not_tried.iter().any(|n| n.contains("spool") && n.contains("It writes to disk.")));
    b.apply(&mut pc(), b.from_tune().await.unwrap()).await.unwrap();
    assert_eq!(open().await.settings.own.options, options(&[("lanes", "3"), ("room", "4096")]));
    home().undo().unwrap();
    assert_eq!(open().await.settings.own.options, options(&[("room", "4096")]));
    home().undo().unwrap();
    assert!(open().await.settings.own.options.is_empty());
}

/// Q11: neither a measurement nor an apply starts anything without enough memory.
#[tokio::test]
async fn nothing_is_started_or_changed_without_enough_memory() {
    let dir = new();
    let b = opened(&dir).await;
    let before = std::fs::read(home(&dir).file("server.json")).unwrap();
    // The model is tiny, so only the 512 MB for the work itself count.
    let cases = [
        (Some(511), "needs about 512 MB of memory, and only 511 MB are free. Nothing was started."),
        (None, "could not be found out, so nothing was started"),
    ];
    for (free_mb, why) in cases {
        let mut pc = Pc { free_mb, ..pc() };
        let said = [b.bench(&mut pc).await.map(drop).unwrap_err(), b.apply(&mut pc, b.from_plan().unwrap()).await.map(drop).unwrap_err()];
        assert!(said.iter().all(|s| s.contains(why)), "{said:?}");
        assert_eq!(pc.starts, 0);
    }
    assert_eq!(std::fs::read(home(&dir).file("server.json")).unwrap(), before);
    assert!(!home(&dir).file("applied.json").exists() && !home(&dir).file("results").exists());
    let mut pc = Pc { free_mb: Some(512), ..pc() };
    b.bench(&mut pc).await.unwrap();
    b.apply(&mut pc, b.from_plan().unwrap()).await.unwrap();
    assert_eq!(pc.starts, 2);
}

/// Q11: a tune starts nothing either.
#[tokio::test]
async fn a_tune_starts_nothing_if_nobody_knows_how_much_memory_is_free() {
    let dir = new();
    let mut pc = Pc { free_mb: None, ..pc() };
    let t = opened(&dir).await.tune(&mut pc, Effort::QUICK, &[]).await.unwrap();
    assert!(matches!(&t.report.outcome, Outcome::Failed(why) if why.contains("could not be found out, so nothing was started")), "{}", t.report);
    assert_eq!((pc.starts, t.report.waited), (0, 0));
}

/// Q11: the memory of a card is of no use for a model that your settings keep off it.
#[tokio::test]
async fn the_memory_of_a_card_only_counts_for_what_can_be_there() {
    let dir = new();
    let mut pc = Pc { card_free_mb: Some(9_600), ..pc() };
    let mut b = opened(&dir).await;
    b.bench(&mut pc).await.unwrap();
    b.settings.own.options = options(&[("aside", "")]);
    let why = b.bench(&mut pc).await.map(drop).unwrap_err();
    assert_eq!(why, "The server needs about 512 MB of memory, and only 400 MB are free that it can use with these settings. Nothing was started.");
    assert_eq!(pc.starts, 1);
    pc.card_free_mb = Some(9_000);
    b.bench(&mut pc).await.unwrap();
}

/// Q3 and Q20: a result names the context that a file of the server itself sets, whoever chose it there.
#[tokio::test]
async fn a_context_that_the_setup_of_a_server_chose_is_a_part_of_a_result() {
    let dir = new();
    let mut b = opened(&dir).await;
    b.facts.program.written = options(&[("room", "5000")]);
    let context = async |b: &Bench, own: &[(&str, &str)]| b.identity(&options(own), None).await.unwrap().context;
    assert_eq!((context(&b, &[]).await, context(&b, &[("room", "6000")]).await), (Some(5000), Some(6000)));
    b.facts.program.given.options = [("room".to_string(), None)].into();
    assert_eq!(context(&b, &[]).await, None);
}

/// Q3 and Q20: a result depends on all files that the server reads for a model, also on one that is no part of the first.
#[tokio::test]
async fn a_result_hashes_each_file_that_belongs_to_the_model() {
    let dir = new();
    let b = opened(&dir).await;
    let hash = async || b.identity(&Options::new(), None).await.unwrap().model;
    let alone = hash().await;
    std::fs::write(dir.path().join("words.quill"), "one").unwrap();
    let one = hash().await;
    std::fs::write(dir.path().join("words.quill"), "another").unwrap();
    assert!(alone != one && one != hash().await);
    // Its bytes belong to the size of the model.
    let bytes = async || opened(&dir).await.facts.model.bytes;
    let with = bytes().await;
    std::fs::remove_file(dir.path().join("words.quill")).unwrap();
    assert_eq!(with, bytes().await + 7);
}

/// Q20 and Q23: what nobody could find out, then or now, is no change. It neither keeps a tune from being used nor asks for a
/// recheck at each start.
#[tokio::test]
async fn what_was_never_known_did_not_change() {
    let dir = new();
    let blind = || async {
        let mut b = opened(&dir).await;
        b.facts.computer.cards = None;
        b.facts.computer.cores = None;
        b
    };
    let mut pc = Pc { room: None, ..pc() };
    blind().await.tune(&mut pc, Effort::QUICK, &[]).await.unwrap();
    // Something that is known by now may well be new.
    let mut b = blind().await;
    b.facts.computer.cards = Some(vec![]);
    let why = b.from_tune().await.unwrap_err();
    assert!(why.contains("Graphics card: not known and none") && !why.contains("Processor cores"), "{why}");
    let b = blind().await;
    b.apply(&mut pc, b.from_tune().await.unwrap()).await.unwrap();
    assert_eq!(blind().await.settings.own.options, options(&[("lanes", "3")]));

    assert_eq!(blind().await.updated().await.unwrap(), Some(vec![]));
    let mut b = blind().await;
    b.facts.computer.cores = Some(4);
    b.facts.program.build = "quill 8".into();
    assert_eq!(b.updated().await.unwrap().unwrap(), ["Build: quill 7 and quill 8", "Processor cores: not known and 4"]);
}

/// Takes the line with this option out of `server.json`, as someone does in an editor.
fn take_out(dir: &tempfile::TempDir, option: &str) {
    let path = home(dir).file("server.json");
    let text = std::fs::read_to_string(&path).unwrap();
    let (gone, rest): (Vec<_>, Vec<_>) = text.split_inclusive('\n').partition(|l| l.contains(&format!("\"{option}\": ")));
    assert_eq!(gone.len(), 1, "{text}");
    std::fs::write(&path, rest.concat()).unwrap();
}

/// Q24: also if that leaves the file as it was before the step, and the option before it is still set.
#[tokio::test]
async fn a_line_that_you_took_out_right_after_an_apply_stays_out() {
    let dir = new();
    let b = opened(&dir).await;
    b.apply(&mut pc(), b.from_plan().unwrap()).await.unwrap();
    let planned = std::fs::read(home(&dir).file("server.json")).unwrap();
    let b = opened(&dir).await;
    b.tune(&mut pc(), Effort::QUICK, &[]).await.unwrap();
    b.apply(&mut pc(), b.from_tune().await.unwrap()).await.unwrap();
    take_out(&dir, "lanes");
    assert!(std::fs::read(home(&dir).file("server.json")).unwrap() == planned);
    let b = opened(&dir).await;
    assert_eq!(b.now.taken_out, ["lanes"]);
    assert!(b.tries(&[]).unwrap().all.is_empty());
    assert!(b.nothing_to_try(&[]).unwrap().contains("lanes: You took it out after it was set, so it is not tried again."));
    // An undo does not go on to the plan, which nobody asked for.
    let why = home(&dir).undo().unwrap_err();
    assert!(why.contains("already is as it was before the last apply"), "{why}");
    assert_eq!(opened(&dir).await.settings.own.options, options(&[("room", "4096")]));
}

/// Q24: also after a step that had nothing to do with it.
#[tokio::test]
async fn a_plan_does_not_bring_back_what_you_took_out_before_a_tune() {
    let dir = new();
    let b = opened(&dir).await;
    b.apply(&mut pc(), b.from_plan().unwrap()).await.unwrap();
    let path = home(&dir).file("server.json");
    let mut own: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(own["options"].as_object_mut().unwrap().remove("room"), Some("4096".into()));
    std::fs::write(&path, own.to_string()).unwrap();
    let b = opened(&dir).await;
    b.tune(&mut pc(), Effort::QUICK, &[]).await.unwrap();
    b.apply(&mut pc(), b.from_tune().await.unwrap()).await.unwrap();
    for undone in [false, true] {
        let b = opened(&dir).await;
        assert!(b.plan().to_string().contains("room: You took it out after it was set, so it stays out."), "{}", b.plan());
        assert_eq!(b.plan().options, options(if undone { &[] } else { &[("lanes", "3")] }));
        if !undone {
            home(&dir).undo().unwrap();
        }
    }
}
