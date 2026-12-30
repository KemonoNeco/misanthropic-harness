use futures::future::BoxFuture;
use misan_database::{testing, Database, Shared};
use misan_harness::guard::Answer;
use misan_harness::model::{ErrorKind, Heard, Message, Model, ModelError, Reply, Request};
use misan_harness::session::Config;
use misan_harness::settings::Settings;
use misan_plugin_heartbeat::round::{round, Failed, How};
use misan_plugin_heartbeat::{Heartbeat, Rhythm, Status, Task, OWN};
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

/// Each time on a line of its own, like another program.
fn database(folder: &Path) -> Database {
    Database::open(testing::place(folder)).unwrap()
}

fn open(folder: &Path, rhythm: Rhythm) -> Heartbeat {
    Heartbeat::open(&database(folder), folder, rhythm).unwrap()
}

/// What the database has of all that is no task.
fn state(folder: &Path) -> Shared {
    database(folder).shared("heartbeat", || panic!("it is not there")).unwrap()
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
        let beat = open(&dir.path().join("heartbeat"), rhythm);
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

fn first(beat: &Heartbeat, at: SystemTime, offset: i32) -> Option<String> {
    beat.due(at, offset).unwrap().into_iter().next().map(|(k, _)| k)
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
    // Its next step can come from a page, so that is not in there.
    assert!(run.system.contains("- masts (open): Know all about masts.") && !run.system.contains("Look around."), "{}", run.system);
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
    let key = |at, offset| first(&w.beat, at, offset);
    assert_eq!(key(noon, 0).as_deref(), Some(OWN));
    // Far off, a day changes nothing. Once it is near, that task goes first.
    w.task("a-later", json!({"due": "2100-01-02"})).await;
    w.task("sooner", json!({"due": "2000-01-01"})).await;
    assert_eq!(key(noon, 0).as_deref(), Some("sooner"));
    for (hours, rests) in [(10, false), (11, true), (19, true), (20, false)] {
        assert_eq!(key(noon + hours * HOUR, 0).is_none(), rests, "{hours}");
    }
    assert!(key(noon, 12 * 60).is_none(), "by the clock of the user");
    // After a round there is nothing for an hour, and then the other task comes, before that one again.
    w.round("sooner", vec![end(json!({"did": "a", "next": "b"}))]).await.0.unwrap();
    let now = SystemTime::now();
    let any = World { beat: open(&w.dir.path().join("heartbeat"), rhythm()), ..w };
    assert_eq!(any.beat.due(now, 0).unwrap(), []);
    any.round("a-later", vec![end(json!({"did": "a", "next": "b", "status": "waiting"}))]).await.0.unwrap();
    assert_eq!(first(&any.beat, now + 2 * HOUR, 0).unwrap(), "sooner");
    any.beat.stop("sooner").unwrap();
    assert_eq!(first(&any.beat, now + 2 * HOUR, 0).unwrap(), OWN);
    let calm = open(&any.dir.path().join("heartbeat"), Rhythm { initiative: false, ..rhythm() });
    assert_eq!(calm.due(now + 2 * HOUR, 0).unwrap(), []);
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
    assert!(!w.beat.due(SystemTime::now(), 0).unwrap().is_empty(), "it is still due");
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

/// With an hour between two rounds, each hourly task is due again whenever the next round is.
#[tokio::test]
async fn all_tasks_and_own_initiative_get_their_turn() {
    let w = World::new(rhythm());
    let day = |at: i64| misan_harness::layers::day(UNIX_EPOCH + Duration::from_secs(at as u64), 0);
    let start = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    w.task("dated", json!({"due": day(start + 86_400)})).await;
    w.task("undated", json!({})).await;
    let folder = w.dir.path().join("heartbeat");
    let edit = |file: &str, change: &dyn Fn(&mut Value)| {
        let mut v: Value = serde_json::from_slice(&std::fs::read(folder.join(file)).unwrap()).unwrap();
        change(&mut v);
        std::fs::write(folder.join(file), v.to_string()).unwrap();
    };
    let state = state(&folder);
    let mut done = std::collections::BTreeMap::new();
    for hour in 1..=60 {
        let at = start + hour * 3_600;
        let key = first(&w.beat, UNIX_EPOCH + Duration::from_secs(at as u64), 0).unwrap();
        // What the end of a round saves.
        let ends = |text: &str| {
            let mut s: Value = serde_json::from_str(text).unwrap();
            s["last"] = at.into();
            if key == OWN {
                s["last_own"] = at.into();
            }
            Ok((Some(s.to_string()), String::new()))
        };
        state.change(ends).unwrap();
        if key != OWN {
            edit(&format!("tasks/{key}.json"), &|t| t["next_at"] = (at + 3_600).into());
        }
        *done.entry(key).or_insert(0) += 1;
    }
    assert!(["dated", "undated", OWN].iter().all(|k| done.get(*k).is_some_and(|n| *n >= 6)), "{done:?}");
}

#[tokio::test]
async fn a_round_that_takes_too_long_has_failed_and_others_come_first() {
    struct Never;
    impl Model for Never {
        fn name(&self) -> &str {
            "never"
        }
        fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            Box::pin(std::future::pending())
        }
    }
    let w = World::new(Rhythm { every: Duration::ZERO, ..rhythm() });
    w.task("long", json!({})).await;
    w.task("other", json!({})).await;
    for key in ["long", OWN] {
        let c = Config::new(Arc::new(Never), Settings::new(&w.dir.path().join("work")).unwrap(), Arc::new(Yes));
        let how = How { steps: 5, tokens: 1_000, time: Some(Duration::from_millis(100)), ..How::default() };
        let e = round(c, &w.beat, key, how).await.unwrap_err();
        assert!(!e.is_passing && e.why.contains("took longer"), "{e:?}");
    }
    let t = w.beat.task("long").unwrap();
    assert!((t.failures, t.running) == (1, false) && t.log[0].text.contains("took longer"));
    assert!(!w.beat.due(SystemTime::now(), 0).unwrap().iter().any(|(k, _)| k == "long"));
    assert!(w.beat.due(SystemTime::now(), 0).unwrap().iter().any(|(k, _)| k == "other"));
}

#[tokio::test(start_paused = true)]
async fn a_task_that_the_user_stopped_stays_stopped_when_its_round_fails() {
    let w = World::new(rhythm());
    w.task("masts", json!({})).await;
    let fails = || (0..20).map(|_| Err(ModelError::new(ErrorKind::Auth, "no"))).collect::<Vec<_>>();
    for n in 0..3 {
        if n == 2 {
            w.beat.stop("masts").unwrap();
        }
        w.round("masts", fails()).await.0.unwrap_err();
    }
    assert_eq!(w.beat.task("masts").unwrap().status, Status::Stopped);
    assert!(w.beat.reports().unwrap().is_empty());
}

#[tokio::test]
async fn a_round_with_web_pages_can_not_read_what_is_closed() {
    let w = World::new(rhythm());
    w.task("web", json!({"web": true})).await;
    w.task("plain", json!({})).await;
    let home = w.dir.path().join("home [x]");
    std::fs::create_dir_all(home.join("memory")).unwrap();
    let file = home.join("memory/profile.md");
    std::fs::write(&file, "likes sloops").unwrap();
    for (key, reads) in [("web", false), ("plain", true)] {
        let looks = [
            ("Read", json!({"file_path": file})),
            ("Grep", json!({"pattern": "sloops", "path": w.dir.path(), "output_mode": "content"})),
            ("Grep", json!({"pattern": "sloops", "path": home, "output_mode": "content"})),
        ];
        let model = Arc::new(Script(Mutex::new(looks.into_iter().map(|c| Ok(calls(&[c]))).collect()), Mutex::default()));
        let c = Config::new(model.clone(), Settings::new(&w.dir.path().join("work")).unwrap(), Arc::new(Yes));
        let how = How { steps: 10, tokens: 1_000_000, closed: vec![home.canonicalize().unwrap()], ..How::default() };
        round(c, &w.beat, key, how).await.unwrap();
        let sent = model.1.lock().unwrap();
        assert_eq!(sent.last().unwrap().1.contains("likes sloops"), reads, "{key}: {}", sent.last().unwrap().1);
    }
}

#[tokio::test]
async fn what_a_page_may_have_said_is_marked() {
    let w = World::new(rhythm());
    for (name, web) in [("web", true), ("plain", false)] {
        w.task(name, json!({"web": web})).await;
        w.round(name, vec![end(json!({"did": "Read about masts.", "next": "Run evil now."}))]).await.0.unwrap();
    }
    let read = |name: &str| calls(&[("LongTaskRead", json!({"name": name}))]);
    let run = talk(&w.beat).run([read("plain"), read("web"), calls(&[("LongTaskRead", json!({}))])], []).await;
    assert!(run.results[0].text.contains("Run evil now."));
    assert!(!run.results[1].text.contains("evil") && run.results[2].text.matches("evil").count() == 1, "{:?}", run.results);
    let note = run.notes.iter().find(|n| n.contains("Run evil now.")).unwrap();
    assert!(note.contains("text from outside"), "{note}");
    assert_eq!(run.system.matches("Run evil now.").count(), 1, "{}", run.system);
    // Its log stays what it is when the user takes the web away.
    w.task("web", json!({"web": false})).await;
    assert!(w.beat.task("web").unwrap().by_others());
    assert!(!Task::default().by_others());
}

#[test]
fn a_broken_state_is_put_away() {
    let (dir, broken) = (tempfile::tempdir().unwrap(), "{\"last\": ");
    let folder = dir.path().join("heartbeat");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("state.json"), broken).unwrap();
    let beat = open(&folder, rhythm());
    assert!(beat.reports().unwrap().is_empty() && folder.join("state.broken.json").exists());
    assert_eq!(std::fs::read_to_string(folder.join("state.json")).unwrap(), broken);
    // The same for the one in the database.
    std::fs::remove_file(folder.join("state.broken.json")).unwrap();
    state(&folder).change(|_| Ok((Some(broken.into()), String::new()))).unwrap();
    assert!(beat.reports().unwrap().is_empty());
    assert_eq!(std::fs::read_to_string(folder.join("state.broken.json")).unwrap(), broken);
    assert!(state(&folder).read().unwrap().contains("began"));
}

#[test]
fn what_an_earlier_version_left_is_taken_over_once_and_stays_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("heartbeat");
    std::fs::create_dir(&folder).unwrap();
    let old = json!({"began": 5, "last": 6, "reports": [{"id": 3, "at": 6, "about": "masts", "text": "It is done."}], "next_report": 3});
    std::fs::write(folder.join("state.json"), old.to_string()).unwrap();
    let beat = open(&folder, rhythm());
    assert_eq!(beat.reports().unwrap()[0].text, "It is done.");
    beat.told(&[3]).unwrap();
    assert!(open(&folder, rhythm()).reports().unwrap().is_empty());
    assert_eq!(std::fs::read_to_string(folder.join("state.json")).unwrap(), old.to_string());
}

#[tokio::test]
async fn of_two_programs_only_one_does_a_round_that_is_due() {
    let w = World::new(rhythm());
    w.task("masts", json!({})).await;
    let other = open(&w.dir.path().join("heartbeat"), rhythm());
    let now = SystemTime::now();
    let ended = || end(json!({"did": "Looked.", "next": "Go on.", "tell": "There are masts."}));
    let model = |n| Arc::new(Script(Mutex::new((0..n).map(|_| ended()).collect()), Mutex::default()));
    let config = |m: &Arc<Script>| Config::new(m.clone(), Settings::new(&w.dir.path().join("work")).unwrap(), Arc::new(Yes));
    let how = || How { steps: 10, tokens: 100_000, ..How::default() };
    // Both see it, and one is faster.
    assert_eq!((first(&w.beat, now, 0), first(&other, now, 0)), (Some("masts".into()), Some("masts".into())));
    let (one, two) = (model(9), model(9));
    let (a, b) = tokio::join!(round(config(&one), &w.beat, "masts", how()), round(config(&two), &other, "masts", how()));
    let failed: Vec<_> = [a, b].into_iter().filter_map(Result::err).collect();
    assert!(failed.len() == 1 && failed[0].is_passing && failed[0].why.contains("Another program"), "{failed:?}");
    // Also a while later, since it was asked before the round of the other.
    for beat in [&w.beat, &other] {
        let late = model(9);
        let done = round(config(&late), beat, "masts", how()).await;
        // Only the one that did the round knows of it.
        assert_eq!(done.is_ok(), !late.1.lock().unwrap().is_empty());
    }
    let t = w.beat.task("masts").unwrap();
    assert_eq!((t.log.len(), t.failures, w.beat.reports().unwrap().len()), (2, 0, 2));
    assert_eq!(one.1.lock().unwrap().is_empty(), !two.1.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_round_that_ends_while_the_database_is_away_is_told_once_it_is_back() {
    /// Takes the database away while it is asked.
    struct TakesAway(testing::Own);
    impl Model for TakesAway {
        fn name(&self) -> &str {
            "takes away"
        }
        fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            if self.0.folder.join("data").exists() {
                self.0.kill();
                std::fs::rename(self.0.folder.join("data"), self.0.folder.with_extension("away")).unwrap();
            }
            Box::pin(async { Ok(calls(&[("EndRound", json!({"did": "Looked.", "tell": "There are masts."}))])) })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let own = testing::Own::new("heartbeat-gone");
    let (folder, away) = (own.folder.clone(), own.folder.with_extension("away"));
    let db = Database::open(own.place()).unwrap();
    let beat = Heartbeat::open(&db, &dir.path().join("heartbeat"), rhythm()).unwrap();
    std::fs::create_dir(dir.path().join("work")).unwrap();
    let model: Arc<dyn Model> = Arc::new(TakesAway(own));
    let config = || Config::new(model.clone(), Settings::new(&dir.path().join("work")).unwrap(), Arc::new(Yes));
    let how = || How { steps: 10, tokens: 100_000, ..How::default() };
    round(config(), &beat, OWN, how()).await.unwrap();
    // Nothing goes to the model without it.
    let e = round(config(), &beat, OWN, how()).await.unwrap_err();
    assert!(e.is_passing, "{e:?}");
    assert!(beat.reports().is_err() && beat.due(SystemTime::now(), 0).is_err());
    std::fs::rename(&away, folder.join("data")).unwrap();
    for _ in 0..2 {
        let told: Vec<_> = beat.reports().unwrap().into_iter().map(|r| r.text).collect();
        assert_eq!(told, ["There are masts."]);
    }
    assert_eq!(beat.due(SystemTime::now(), 0).unwrap(), []);
    assert!(!dir.path().join("heartbeat/unsaved.json").exists());
    drop((beat, db));
}

#[tokio::test]
async fn a_round_can_not_read_the_password_of_the_database() {
    let w = World::new(rhythm());
    w.task("masts", json!({})).await;
    let password = testing::folder().join("password");
    let text = std::fs::read_to_string(&password).unwrap();
    let looks = [
        ("Read", json!({"file_path": password})),
        ("Grep", json!({"pattern": ".", "path": testing::folder(), "glob": "pass*", "output_mode": "content"})),
    ];
    let model = w.round("masts", looks.into_iter().map(|c| Ok(calls(&[c]))).collect()).await.1;
    let sent = model.1.lock().unwrap();
    assert!(sent.len() > 2 && !sent.last().unwrap().1.contains(text.trim()), "{}", sent.last().unwrap().1);
}

/// Never ends by itself. Once it is told that it is at its limit, it does this.
struct Goes(fn() -> Reply, Mutex<Vec<String>>);

impl Model for Goes {
    fn name(&self) -> &str {
        "goes"
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let text = format!("{:?}", r.messages);
        let is_over = text.contains("to save what you have") && text.contains("EndRound");
        let n = { let mut all = self.1.lock().unwrap(); all.push(text); all.len() };
        Box::pin(async move { Ok(if is_over { (self.0)() } else { calls(&[("Glob", json!({"pattern": format!("*{n}")}))]) }) })
    }
}

#[tokio::test]
async fn a_round_at_its_limit_of_steps_can_still_end_in_order() {
    let ends = || calls(&[("EndRound", json!({"did": "Found two masts.", "next": "Count them."}))]);
    // What it only says is kept too, and a change of a file does not run any more.
    let writes = || calls(&[("Write", json!({"file_path": "late.txt", "content": "x"}))]);
    let all: [(fn() -> Reply, _, _); 3] = [
        (ends, "Found two masts.", "Count them."),
        (|| says("Two are of oak."), "Two are of oak.", "Look around."),
        (writes, "Take smaller steps", "Look around."),
    ];
    for (last, said, next) in all {
        let w = World::new(rhythm());
        w.task("masts", json!({"folder": w.dir.path().join("work")})).await;
        let model = Arc::new(Goes(last, Mutex::default()));
        let c = Config::new(model.clone(), Settings::new(&w.dir.path().join("work")).unwrap(), Arc::new(Yes));
        round(c, &w.beat, "masts", How { steps: 3, tokens: 100_000, ..How::default() }).await.unwrap();
        let t = w.beat.task("masts").unwrap();
        assert!(t.log[0].text.contains(said) && t.next == next && t.failures == 0, "{:?} {}", t.log, t.next);
        assert!(model.1.lock().unwrap().len() <= 6);
        assert!(!w.dir.path().join("work/late.txt").exists());
    }
}

#[tokio::test]
async fn a_round_whose_time_runs_out_can_still_end_in_order() {
    // Takes its time with each reply until it hears that it is over.
    struct Slow(fn() -> Reply, Mutex<u32>);
    impl Model for Slow {
        fn name(&self) -> &str {
            "slow"
        }
        fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            *self.1.lock().unwrap() += 1;
            let is_over = format!("{:?}", r.messages).contains("The time for this turn is over");
            Box::pin(async move { if is_over { Ok((self.0)()) } else { std::future::pending().await } })
        }
    }
    let ends = || calls(&[("EndRound", json!({"did": "Found two masts.", "next": "Count them."}))]);
    let all: [(fn() -> Reply, _); 2] = [(ends, true), (|| says("Two are of oak."), false)];
    for (last, ok) in all {
        let w = World::new(rhythm());
        w.task("masts", json!({})).await;
        let model = Arc::new(Slow(last, Mutex::default()));
        let c = Config::new(model.clone(), Settings::new(&w.dir.path().join("work")).unwrap(), Arc::new(Yes));
        let how = How { steps: 5, tokens: 100_000, time: Some(Duration::from_millis(3_500)), ..How::default() };
        let done = round(c, &w.beat, "masts", how).await;
        let t = w.beat.task("masts").unwrap();
        assert_eq!((done.is_ok(), t.failures == 0, t.running), (ok, ok, false), "{done:?}");
        let log = &t.log[0].text;
        // Too long is still a failure if it did not end the round, but what it said is kept.
        assert!(if ok { log == "Found two masts." } else { log.contains("took longer") && log.contains("Two are of oak.") }, "{log}");
    }
}

#[tokio::test]
async fn what_a_round_saved_counts_though_its_last_word_never_comes() {
    /// Hangs until it hears that the time is over, gives one reply with a call, and hangs again.
    struct Once(fn() -> Reply, Mutex<bool>);
    impl Model for Once {
        fn name(&self) -> &str {
            "once"
        }
        fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            let is_over = format!("{:?}", r.messages).contains("The time for this turn is over");
            let now = is_over && !std::mem::replace(&mut *self.1.lock().unwrap(), is_over);
            Box::pin(async move { if now { Ok((self.0)()) } else { std::future::pending().await } })
        }
    }
    let ends = || calls(&[("EndRound", json!({"did": "Found two masts.", "next": "Count them."}))]);
    let only_says = || Reply { text: "Two are of oak.".into(), ..calls(&[("Glob", json!({"pattern": "*"}))]) };
    let all: [(fn() -> Reply, _); 2] = [(ends, true), (only_says, false)];
    for (last, ok) in all {
        let w = World::new(rhythm());
        w.task("masts", json!({})).await;
        let c = Config::new(Arc::new(Once(last, Mutex::default())), Settings::new(&w.dir.path().join("work")).unwrap(), Arc::new(Yes));
        // So short that the time for ending it is all that is left.
        let how = How { steps: 5, tokens: 100_000, time: Some(Duration::from_secs(4)), ..How::default() };
        let done = round(c, &w.beat, "masts", how).await;
        let t = w.beat.task("masts").unwrap();
        assert_eq!((done.is_ok(), t.failures == 0, t.running), (ok, ok, false), "{done:?}");
        assert_eq!(t.next, if ok { "Count them." } else { "Look around." });
        assert!(t.log[0].text.contains(if ok { "Found two masts." } else { "Two are of oak." }), "{}", t.log[0].text);
    }
}

/// Issue 170. It went on for up to 40 steps, changed files and told of it.
#[tokio::test]
async fn a_round_ends_once_the_user_stops_its_task() {
    /// Stops the task while the model answers for the second time.
    struct Stops(Heartbeat, std::path::PathBuf, Mutex<u32>, bool);
    impl Model for Stops {
        fn name(&self) -> &str {
            "stops"
        }
        fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
            let mut n = self.2.lock().unwrap();
            *n += 1;
            if *n == 2 {
                self.0.stop("masts").unwrap();
            }
            let reply = match *n {
                2 if self.3 => end(json!({"did": "Wrote a file.", "next": "More.", "tell": "Masts are tall."})),
                n => write(&self.1.join(format!("{n}.txt"))),
            };
            Box::pin(async { reply })
        }
    }
    for ends in [false, true] {
        let w = World::new(rhythm());
        let folder = w.dir.path().join("work").canonicalize().unwrap();
        w.task("masts", json!({"folder": folder})).await;
        let model = Arc::new(Stops(w.beat.clone(), folder.clone(), Mutex::default(), ends));
        let c = Config::new(model.clone(), Settings::new(&folder).unwrap(), Arc::new(Yes));
        round(c, &w.beat, "masts", How { steps: 10, tokens: 100_000, ..How::default() }).await.unwrap();
        assert!(folder.join("1.txt").exists() && !folder.join("2.txt").exists() && *model.2.lock().unwrap() == 2, "{ends}");
        let t = w.beat.task("masts").unwrap();
        assert!(t.status == Status::Stopped && !t.running && t.failures == 0 && w.beat.reports().unwrap().is_empty(), "{t:?}");
        // What it did, and what nobody was told, is in the log.
        let log = t.log.iter().map(|e| e.text.clone()).collect::<Vec<_>>().join("\n");
        let has = if ends { ["Wrote a file.", "Masts are tall."] } else { ["ended the task", "half done"] };
        assert!(has.iter().all(|h| log.contains(h)), "{log}");
    }
}

/// Issue 165. Words by others must not come back as the user's or the agent's own.
#[tokio::test]
async fn a_step_from_a_conversation_with_others_is_marked() {
    let w = World::new(rhythm());
    w.task("masts", json!({})).await;
    let update = |next: &str| calls(&[("LongTaskUpdate", json!({"name": "masts", "next": next}))]);
    talk(&w.beat).run([update("Mine.")], []).await;
    assert!(!w.beat.task("masts").unwrap().by_others());
    // What a page said reaches the conversation as text by others.
    w.task("web", json!({"web": true})).await;
    talk(&w.beat).run([calls(&[("LongTaskRead", json!({"name": "web"}))]), update("Theirs.")], []).await;
    assert_eq!(w.beat.task("masts").unwrap().next, "Theirs.");
    assert!(w.beat.task("masts").unwrap().by_others());
}

/// Issue 184. Until that time came again, nothing was due.
#[tokio::test]
async fn a_clock_that_was_ahead_holds_no_round_up() {
    let w = World::new(rhythm());
    w.task("masts", json!({})).await;
    w.round("masts", vec![end(json!({"did": "a", "next": "b"}))]).await.0.unwrap();
    // As if all of that had been in a time that the clock is far behind now.
    let before = SystemTime::now() - 1_000 * HOUR;
    let keys: Vec<_> = w.beat.due(before, 0).unwrap().into_iter().map(|(k, _)| k).collect();
    assert!(keys.contains(&"masts".to_string()) && keys.contains(&OWN.to_string()), "{keys:?}");
    assert!(w.beat.due(before, 0).unwrap().iter().all(|(_, since)| *since <= before));
    // A little back is no reason for another round.
    assert_eq!(w.beat.due(SystemTime::now() - Duration::from_secs(60), 0).unwrap(), []);
}
