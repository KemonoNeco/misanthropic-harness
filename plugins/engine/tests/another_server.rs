//! Q36: a server that nothing else knows, added with this one file. It is planned for, tuned, applied and undone without a
//! change anywhere else.

use futures::future::BoxFuture;
use misan_plugin_engine::engine::Bench;
use misan_plugin_engine::home::{Home, Own};
use misan_plugin_engine::servers::*;
use misan_plugin_engine::tune::{Broke, Effort, Lab, Look, Measured, Outcome, Speeds};
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

struct Quill;

impl Server for Quill {
    fn name(&self) -> &'static str {
        "quill"
    }
    fn ask<'a>(&'a self, _: &'a Path, _: &'a Path) -> BoxFuture<'a, Result<Program, String>> {
        Box::pin(async { Ok(Program { build: "quill 7".into(), options: ["room", "lanes", "spool"].map(|o| vec![o.into()]).to_vec() }) })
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
                choose: |_| Choice::set(4096, "It is enough."),
                tries: |_| vec![],
            },
            Optimization {
                option: "lanes",
                what: "How much is written at once.",
                answers: Answers::Same,
                aim: Aim::Write,
                evidence: &["quill.md#Lanes"],
                review: "2027-06-30",
                blocked_by: &[],
                choose: |_| Choice::leave("Tuning can try it."),
                tries: |_| vec!["2".into(), "3".into()],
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
}

/// A computer on which three lanes are the best.
struct Pc(Duration);

impl Lab for Pc {
    fn now(&self) -> Duration {
        self.0
    }
    fn look(&mut self) -> BoxFuture<'_, Look> {
        Box::pin(async { Look { busy: None, free_mb: Some(10_000), card_free_mb: None } })
    }
    fn wait(&mut self, _: Duration) -> BoxFuture<'_, bool> {
        Box::pin(async { true })
    }
    fn measure<'a>(&'a mut self, options: &'a Options, _: Duration) -> BoxFuture<'a, Result<Measured, Broke>> {
        self.0 += Duration::from_secs(20);
        let lanes: f64 = options.get("lanes").map_or(1.0, |l| l.parse().unwrap());
        let one = Speeds { read: 100.0, write: 10.0 * lanes, turn: 5.0 * lanes };
        let context = options.get("room").and_then(|r| r.parse().ok()).or(Some(1000));
        Box::pin(async move { Ok(Measured { samples: vec![one; 3], context, ..Measured::default() }) })
    }
}

#[tokio::test]
async fn a_new_server_needs_one_file() {
    let dir = tempfile::tempdir().unwrap();
    let (program, model) = (dir.path().join("quill"), dir.path().join("model.quill"));
    std::fs::write(&program, "program").unwrap();
    std::fs::write(&model, "weights").unwrap();
    let home = || Home::new(dir.path().join("home"));
    home().setup(&Own { server: "quill".into(), program, model, port: 1, options: Options::new() }).unwrap();
    let open = || async { Bench::open(home(), vec![Box::new(Quill)]).await.unwrap() };
    let options = |all: &[(&str, &str)]| -> Options { all.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect() };

    let b = open().await;
    assert_eq!(b.plan().options, options(&[("room", "4096")]));
    b.apply(&mut Pc(Duration::ZERO), b.from_plan().unwrap()).await.unwrap();
    let b = open().await;
    let t = b.tune(&mut Pc(Duration::ZERO), Effort::QUICK, &[]).await.unwrap();
    assert_eq!((t.report.outcome.clone(), t.report.changes.clone()), (Outcome::Faster, options(&[("lanes", "3")])), "{}", t.report);
    assert!(t.report.not_tried.iter().any(|n| n.contains("spool") && n.contains("It writes to disk.")));
    b.apply(&mut Pc(Duration::ZERO), b.from_tune().await.unwrap()).await.unwrap();
    assert_eq!(open().await.settings.own.options, options(&[("lanes", "3"), ("room", "4096")]));
    home().undo().unwrap();
    assert_eq!(open().await.settings.own.options, options(&[("room", "4096")]));
    home().undo().unwrap();
    assert!(open().await.settings.own.options.is_empty());
}
