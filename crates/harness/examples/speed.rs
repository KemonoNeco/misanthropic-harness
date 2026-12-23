//! How much time the harness itself adds. Run with --release. Prints medians and 95th percentiles in microseconds.

use futures::future::BoxFuture;
use misan_gate::*;
use misan_harness::agent::{Agent, Options};
use misan_harness::guard::{Answer, Approver, Guard, Question};
use misan_harness::model::*;
use misan_harness::record::Recorder;
use misan_harness::settings::Settings;
use misan_harness::tools;
use serde_json::json;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Instant;

struct No;
impl Approver for No {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::No })
    }
}

/// Calls Read on every other reply, and answers at once.
struct Quick(AtomicU32);
impl Model for Quick {
    fn name(&self) -> &str {
        "quick"
    }
    fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let n = self.0.fetch_add(1, Ordering::Relaxed);
        let mut r = Reply { text: "ok".into(), ..Reply::default() };
        if n.is_multiple_of(2) {
            r.calls = vec![ToolCall { id: n.to_string(), name: "Read".into(), input: json!({"file_path": "a.txt"}) }];
            r.stop = Stop::Tools;
        }
        Box::pin(async move { Ok(r) })
    }
}

fn show(what: &str, mut t: Vec<f64>) {
    t.sort_by(f64::total_cmp);
    println!("{what:58} median {:9.2}  p95 {:9.2}", t[t.len() / 2], t[t.len() * 95 / 100]);
}

fn call() -> (XCall, Class) {
    let c = XCall {
        tool: XTool::Edit, action: 1, args: 1, msg: 1, files: vec![XFile { target: 0, exists: true }], no_change: false,
        foreground_timeout_ms: None, stream_timeout_ms: None, writes_workflow_script: false, writes_chart_code: false,
        works_on_claude_api: false, delegates: None, delegate_expects_block: false, stops: None, leaves_machine: false,
        has_private_data: false, private_data_in_url: false, destination: XOrigin::Agent,
        form_from_observed_link: false, gathers_personal: false, prompted_by: XOrigin::User, writes_memory: false,
        content: XOrigin::Agent, pointer_only: false, discards: false, edits_files: true, runs_command: false,
        git_ai_records: false,
    };
    (c, Class { effects: vec![], fits_schema: true, deferred: false, breach: false, extra_ok: true })
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    // The file was read at the very start, so the check has to look through the whole history.
    for events in [100u64, 1_000, 10_000, 100_000] {
        let mut m = Monitor::new();
        m.record(XFact::FileRead { target: 0 });
        for i in 1..events {
            m.record(XFact::FileRead { target: i });
        }
        let (c, k) = call();
        let t = (0..500).map(|_| {
            let s = Instant::now();
            assert!(std::hint::black_box(m.check(&c, &k)).is_none());
            s.elapsed().as_secs_f64() * 1e6
        });
        show(&format!("rule check, history of {events} events"), t.collect());
    }
    let dir = std::env::args().nth(1).expect("give a folder for temporary files");
    let dir = Path::new(&dir);
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("a.txt"), "some words on a line\n".repeat(200)).unwrap();
    // In turn, so that anything else the computer does falls on both alike.
    let make = |record| {
        let guard = Guard::new(Settings::new(dir).unwrap(), Arc::new(No));
        Agent::new(Arc::new(Quick(AtomicU32::new(0))), tools::base(), guard, record, Options::default())
    };
    let (mut off, mut on) = (make(Recorder::off()), make(Recorder::to(&dir.join("log")).unwrap()));
    let (mut a, mut b) = (vec![], vec![]);
    for _ in 0..1000 {
        for (agent, t) in [(&mut off, &mut a), (&mut on, &mut b)] {
            let s = Instant::now();
            agent.say("go", &mut |_| {}).await.unwrap();
            t.push(s.elapsed().as_secs_f64() * 1e6);
        }
    }
    show("whole turn with one Read, record off", a);
    show("whole turn with one Read, record on", b);
}
