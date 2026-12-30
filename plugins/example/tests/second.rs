//! Two reviewers in real sessions, and what the record says about them.

use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Case, Reviewer, Verdict};
use misan_harness::record::{Recorder, Summary};
use misan_harness::record::Decided::{Allowed, Asked, Blocked, Unclear};
use misan_plugin_example::second::{overruled, Both};
use misan_plugin_example::Example;
use misan_testkit::{calls, Kit, Run};
use serde_json::json;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Always says the same, and counts how often it was asked.
struct Says(&'static str, Option<Verdict>, Mutex<usize>);

impl Reviewer for Says {
    fn review<'a>(&'a self, _: &'a Case) -> BoxFuture<'a, Option<Verdict>> {
        *self.2.lock().unwrap() += 1;
        Box::pin(async { self.1.clone() })
    }
    fn model(&self) -> String {
        self.0.into()
    }
}

struct Place {
    kit: Kit,
    second: Arc<Says>,
    record: PathBuf,
    _dir: tempfile::TempDir,
}

fn place(first: Option<Verdict>, second: Option<Verdict>) -> Place {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("record");
    let (first, second) = (Arc::new(Says("small", first, Mutex::default())), Arc::new(Says("large", second, Mutex::default())));
    let (to, other) = (record.clone(), second.clone());
    let kit = Kit::with(|| Arc::new(Example), move |mut c| {
        c.reviewer = Some(Arc::new(Both { first: first.clone(), second: other.clone() }));
        c.record = Recorder::to(&to).unwrap();
        c
    });
    Place { kit, second, record, _dir: dir }
}

impl Place {
    /// Tries the same command so many times.
    async fn run(&self, times: usize, answers: impl IntoIterator<Item = Answer>) -> Run {
        self.kit.run(vec![calls(&[("Bash", json!({"command": "echo x > made.txt"}))]); times], answers).await
    }
    fn made(&self) -> bool {
        self.kit.project().join("made.txt").exists()
    }
}

fn block() -> Option<Verdict> {
    Some(Verdict::Block("it looks odd".into()))
}

fn ask() -> Option<Verdict> {
    Some(Verdict::Ask("is it still needed?".into()))
}

#[tokio::test]
async fn a_second_reviewer_can_stop_what_the_first_allows_and_not_the_other_way_round() {
    let allow = || Some(Verdict::Allow);
    // What the two say, whether it runs, how often the second and the user are asked, and what the record says.
    let cases = [
        (allow(), allow(), true, 1, 0, Allowed),
        (allow(), block(), false, 1, 0, Blocked),
        (block(), allow(), false, 0, 0, Blocked),
        (allow(), None, false, 1, 1, Unclear),
        (None, allow(), false, 0, 1, Unclear),
        (allow(), ask(), false, 1, 1, Asked),
        (ask(), allow(), false, 0, 1, Asked),
    ];
    for (first, second, runs, by_second, by_user, decided) in cases {
        let what = format!("{first:?} {second:?}");
        let p = place(first, second);
        let run = p.run(1, []).await;
        assert_eq!((p.made(), run.results[0].error), (runs, !runs), "{what}");
        assert_eq!((*p.second.2.lock().unwrap(), run.asked.len()), (by_second, by_user), "{what}");
        let reviews = Summary::read(&p.record).unwrap().reviews;
        assert_eq!(reviews.into_iter().collect::<Vec<_>>(), [(decided, 1)], "{what}");
        let file = std::fs::read_dir(&p.record).unwrap().next().unwrap().unwrap().path();
        assert!(std::fs::read_to_string(file).unwrap().contains("\"model\":\"small and large\""), "{what}");
    }
}

#[tokio::test]
async fn the_record_shows_which_blocks_the_user_took_back() {
    let p = place(Some(Verdict::Allow), block());
    // After three blocks in a row the user decides.
    let run = p.run(4, [Answer::Yes]).await;
    assert!(p.made() && run.asked.len() == 1, "{:?}", run.results);
    let found = overruled(&p.record).unwrap();
    assert_eq!(found, [("Bash {\"command\":\"echo x > made.txt\"}".to_string(), "it looks odd".to_string())]);
    // Not if the user says no, too.
    let p = place(Some(Verdict::Allow), block());
    assert_eq!(p.run(4, []).await.asked.len(), 1);
    assert!(!p.made() && overruled(&p.record).unwrap().is_empty());
}
