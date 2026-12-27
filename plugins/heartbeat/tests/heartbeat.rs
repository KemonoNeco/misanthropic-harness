use futures::future::BoxFuture;
use misan_harness::guard::Answer;
use misan_harness::model::{ErrorKind, Heard, Message, Model, ModelError, Reply, Request};
use misan_harness::session::Config;
use misan_harness::settings::Settings;
use misan_plugin_heartbeat::round::{round, Failed, How};
use misan_plugin_heartbeat::{Heartbeat, Rhythm, Status, OWN};
use misan_testkit::{calls, says, Kit};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const HOUR: Duration = Duration::from_secs(3600);

fn rhythm() -> Rhythm {
    Rhythm { quiet: (0, 0), initiative: true, ..Rhythm::default() }
}

/// Follows a script, and keeps what it was sent and which tools it had.
#[derive(Default)]
struct Script(Mutex<VecDeque<Result<Reply, ModelError>>>, Mutex<Vec<(String, String, Vec<String>)>>);

impl Model for Script {
    fn name(&self) -> &str {
        "script"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let texts: Vec<_> = r.messages.iter().map(|m| if let Message::Note(t) = m { t.clone() } else { format!("{m:?}") }).collect();
        self.1.lock().unwrap().push((r.system.into(), texts.join("\n"), r.tools.iter().map(|t| t.name.clone()).collect()));
        let next = self.0.lock().unwrap().pop_front().unwrap_or_else(|| Ok(says("ok")));
        Box::pin(async { next })
    }
}

struct World {
    dir: tempfile::TempDir,
    beat: Heartbeat,
}

impl World {
    fn new(rhythm: Rhythm) -> World {
        let dir = tempfile::tempdir().unwrap();
        for name in ["work", "memory"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        let beat = Heartbeat::open(&dir.path().join("heartbeat"), rhythm).unwrap();
        World { dir, beat }
    }

    /// Has the user agree to a task in a conversation.
    async fn task(&self, name: &str, more: Value) {
        let mut input = json!({"name": name, "goal": "Know all about masts.", "done_when": "There is an overview.", "next": "Look around."});
        input.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let run = talk(&self.beat).run([calls(&[("LongTask", input)])], [Answer::Yes]).await;
        assert!(!run.results[0].error, "{:?}", run.results);
    }

    async fn round(&self, key: &str, replies: Vec<Result<Reply, ModelError>>) -> (Result<(), Failed>, Arc<Script>) {
        let model = Arc::new(Script(Mutex::new(replies.into()), Mutex::default()));
        let place = self.beat.place(key, &self.dir.path().join("work")).unwrap();
        let mut c = Config::new(model.clone(), Settings::new(&place).unwrap(), Arc::new(Yes));
        c.memory = Some(self.dir.path().join("memory"));
        (round(c, &self.beat, key, How { steps: 10, tokens: 100_000, ..How::default() }).await, model)
    }
}

/// Would say yes, and must not be asked.
struct Yes;

impl misan_harness::guard::Approver for Yes {
    fn ask<'a>(&'a self, _: &'a misan_harness::guard::Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Yes })
    }
}

fn talk(beat: &Heartbeat) -> Kit {
    let copy = beat.clone();
    Kit::new(move || Arc::new(copy.clone()))
}

fn end(input: Value) -> Result<Reply, ModelError> {
    Ok(calls(&[("EndRound", input)]))
}

fn write(file: &Path) -> Result<Reply, ModelError> {
    Ok(calls(&[("Write", json!({"file_path": file, "content": "x"}))]))
}

#[tokio::test]
async fn the_user_agrees_to_the_goal_the_folder_and_the_web() {
    let w = World::new(rhythm());
    let folder = w.dir.path().join("work");
    let input = json!({"name": "masts", "goal": "Know all about masts.", "done_when": "There is an overview.", "next": "Look around.", "folder": folder, "web": true});
    talk(&w.beat).asks_and_respects_no("LongTask", input.clone()).await;
    assert!(w.beat.tasks().unwrap().is_empty());
    // Also where a rule allows it.
    let copy = w.beat.clone();
    let kit = Kit::with(move || Arc::new(copy.clone()), |mut c| {
        c.settings = c.settings.allow("LongTask").unwrap();
        c
    });
    let run = kit.run([calls(&[("LongTask", input)])], [Answer::Yes]).await;
    let asked = run.asked[0].says.clone().unwrap();
    assert!(["Know all about masts.", "There is an overview.", "work and all folders in it", "any web page"].iter().all(|t| asked.contains(t)), "{asked}");
    assert_eq!(w.beat.tasks().unwrap()[0].folder, Some(folder.canonicalize().unwrap()));
    // The next conversation knows of it.
    let run = kit.run([says("hi")], []).await;
    assert!(run.system.contains("- masts (open): Know all about masts. Next: Look around."), "{}", run.system);
}

#[tokio::test]
async fn folders_with_keys_and_bad_names_are_refused() {
    let w = World::new(rhythm());
    let keys = w.dir.path().join("keys");
    std::fs::create_dir(&keys).unwrap();
    std::fs::write(keys.join("passwords.kdbx"), "x").unwrap();
    for more in [json!({"folder": keys}), json!({"folder": "work"}), json!({"folder": w.dir.path().join("heartbeat")}), json!({"name": "../x"}), json!({"due": "tomorrow"}), json!({"goal": " "})] {
        let mut input = json!({"name": "a", "goal": "g", "done_when": "d", "next": "n"});
        input.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let run = talk(&w.beat).run([calls(&[("LongTask", input)])], [Answer::Yes]).await;
        assert!(run.results[0].error && run.asked.is_empty(), "{more}");
    }
}

#[tokio::test]
async fn one_thing_at_a_time_is_due_and_nothing_in_quiet_hours() {
    let w = World::new(Rhythm { quiet: (23, 8), ..rhythm() });
    let noon = UNIX_EPOCH + (SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() / 86_400 + 1) as u32 * Duration::from_secs(86_400) + 12 * HOUR;
    let key = |at, offset| w.beat.due(at, offset).unwrap().map(|(k, _)| k);
    assert_eq!(key(noon, 0).as_deref(), Some(OWN));
    w.task("later", json!({"due": "2030-01-02"})).await;
    w.task("sooner", json!({"due": "2030-01-01"})).await;
    assert_eq!(key(noon, 0).as_deref(), Some("sooner"));
    for (hours, rests) in [(10, false), (11, true), (19, true), (20, false)] {
        assert_eq!(key(noon + hours * HOUR, 0).is_none(), rests, "{hours}");
    }
    assert!(key(noon, 12 * 60).is_none(), "by the clock of the user");
    // After a round there is nothing for an hour, and then the other task comes, before that one again.
    w.round("sooner", vec![end(json!({"did": "a", "next": "b"}))]).await.0.unwrap();
    let now = SystemTime::now();
    let any = World { beat: Heartbeat::open(&w.dir.path().join("heartbeat"), rhythm()).unwrap(), ..w };
    assert_eq!(any.beat.due(now, 0).unwrap(), None);
    any.round("later", vec![end(json!({"did": "a", "next": "b", "status": "waiting"}))]).await.0.unwrap();
    assert_eq!(any.beat.due(now + 2 * HOUR, 0).unwrap().unwrap().0, "sooner");
    any.beat.stop("sooner").unwrap();
    assert_eq!(any.beat.due(now + 2 * HOUR, 0).unwrap().unwrap().0, OWN);
    let calm = Heartbeat::open(&any.dir.path().join("heartbeat"), Rhythm { initiative: false, ..rhythm() }).unwrap();
    assert_eq!(calm.due(now + 2 * HOUR, 0).unwrap(), None);
}

#[tokio::test]
async fn a_round_changes_files_only_in_its_folder_and_nobody_is_asked() {
    let w = World::new(rhythm());
    let work = w.dir.path().join("work").canonicalize().unwrap();
    w.task("masts", json!({"folder": work})).await;
    let (inside, outside, own) = (w.dir.path().join("work/a.txt"), w.dir.path().join("b.txt"), w.dir.path().join("heartbeat/tasks/masts.json"));
    let before = std::fs::read(&own).unwrap().len();
    let replies = vec![write(&inside), write(&outside), Ok(calls(&[("Read", json!({"file_path": own}))])), write(&own), end(json!({"did": "Wrote a.txt.", "next": "Read it."}))];
    let (done, model) = w.round("masts", replies).await;
    done.unwrap();
    let last = model.1.lock().unwrap().last().unwrap().1.clone();
    assert!(inside.exists() && !outside.exists() && std::fs::read(&own).unwrap().len() >= before, "{} {} {last}", inside.exists(), outside.exists());
    let sent = model.1.lock().unwrap();
    let (system, first, tools) = &sent[0];
    assert!(system.contains("one step") && first.contains("Goal: Know all about masts.") && first.contains("Next step: Look around."), "{first}");
    assert!(!tools.iter().any(|t| ["Bash", "PowerShell", "WebFetch", "MemorySave", "Agent", "LongTask"].contains(&t.as_str())), "{tools:?}");
    let t = w.beat.task("masts").unwrap();
    assert_eq!((t.next.as_str(), t.log[0].text.as_str(), t.running), ("Read it.", "Wrote a.txt.", false));
    assert!(w.beat.reports().unwrap().is_empty(), "routine is not told");
}

#[tokio::test]
async fn without_a_folder_it_only_reads_and_with_the_web_it_has_no_memory() {
    let w = World::new(rhythm());
    w.task("read", json!({})).await;
    w.task("web", json!({"web": true})).await;
    let tools = |m: Arc<Script>| m.1.lock().unwrap()[0].2.clone();
    let has = |all: &[String], name: &str| all.iter().any(|t| t == name);
    let of = tools(w.round("read", vec![]).await.1);
    assert!(has(&of, "MemoryRead") && !has(&of, "Write") && !has(&of, "Edit") && !has(&of, "WebFetch"), "{of:?}");
    let of = tools(w.round("web", vec![]).await.1);
    assert!(has(&of, "WebFetch") && !has(&of, "MemoryRead") && !has(&of, "Write"), "{of:?}");
}

#[tokio::test(start_paused = true)]
async fn a_task_that_is_done_is_told_and_one_that_keeps_failing_waits() {
    let w = World::new(rhythm());
    w.task("done", json!({})).await;
    w.task("bad", json!({})).await;
    w.round("done", vec![end(json!({"did": "It is all there.", "next": "", "status": "done"}))]).await.0.unwrap();
    let told = w.beat.reports().unwrap();
    assert!(told.len() == 1 && told[0].text.contains("It is all there."), "{told:?}");
    // The harness tries again a few times by itself.
    let fails = |kind| (0..20).map(|_| Err(ModelError::new(kind, "no"))).collect::<Vec<_>>();
    // A lost connection counts for nothing.
    assert!(w.round("bad", fails(ErrorKind::Connection)).await.0.unwrap_err().is_passing);
    assert_eq!(w.beat.task("bad").unwrap().failures, 0);
    for _ in 0..3 {
        assert!(!w.round("bad", fails(ErrorKind::Auth)).await.0.unwrap_err().is_passing);
    }
    assert_eq!(w.beat.task("bad").unwrap().status, Status::Waiting);
    assert_eq!(w.beat.reports().unwrap().len(), 2);
    // The next conversation tells both, once.
    let kit = talk(&w.beat);
    let run = kit.run([says("hi")], []).await;
    assert!(run.notes.iter().any(|n| n.contains("It is all there.") && n.contains("failed 3 times")), "{:?}", run.notes);
    assert!(w.beat.reports().unwrap().is_empty());
}

#[tokio::test]
async fn by_itself_it_tells_only_so_much_in_a_day_and_knows_what_it_did() {
    let w = World::new(Rhythm { tells: 1, ..rhythm() });
    for i in 0..2 {
        w.round(OWN, vec![end(json!({"did": format!("Draft {i}."), "tell": format!("There is draft {i}.")}))]).await.0.unwrap();
    }
    let told = w.beat.reports().unwrap();
    assert!(told.len() == 1 && told[0].text == "There is draft 0.", "{told:?}");
    let model = w.round(OWN, vec![]).await.1;
    let sent = model.1.lock().unwrap();
    assert!(sent[0].1.contains("change files in") && sent[0].1.contains("/work"), "{}", sent[0].1);
    assert!(sent[0].1.contains("Draft 0.") && sent[0].1.contains("Draft 1.") && sent[0].1.contains("are used up"), "{}", sent[0].1);
}

#[tokio::test]
async fn a_round_that_was_cut_off_is_known_to_the_next() {
    let w = World::new(rhythm());
    w.task("masts", json!({})).await;
    struct Never;
    impl Model for Never {
        fn name(&self) -> &str {
            "never"
        }
        fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            Box::pin(std::future::pending())
        }
    }
    let c = Config::new(Arc::new(Never), Settings::new(&w.dir.path().join("work")).unwrap(), Arc::new(Yes));
    let how = How { steps: 5, tokens: 1_000, ..How::default() };
    assert!(tokio::time::timeout(Duration::from_millis(500), round(c, &w.beat, "masts", how)).await.is_err());
    assert!(w.beat.due(SystemTime::now(), 0).unwrap().is_some(), "it is still due");
    let model = w.round("masts", vec![]).await.1;
    assert!(model.1.lock().unwrap()[0].1.contains("was cut off"));
}

#[tokio::test]
async fn a_stopped_task_begins_again_only_with_a_yes() {
    let w = World::new(rhythm());
    w.task("masts", json!({})).await;
    let update = |input: Value| calls(&[("LongTaskUpdate", input)]);
    let run = talk(&w.beat).run([update(json!({"name": "masts", "status": "stopped"})), update(json!({"name": "masts", "status": "open"}))], []).await;
    assert!(!run.results[0].error && run.results[1].error && run.asked.is_empty(), "{:?}", run.results);
    w.task("masts", json!({"goal": "Less."})).await;
    assert_eq!(w.beat.task("masts").unwrap().status, Status::Open);
}
