//! F3, F3c and F6.

mod common;

use common::*;
use futures::future::BoxFuture;
use misan_harness::agent::Ended;
use misan_harness::guard::{Answer, Approver, Question, Secret, SecretAsk};
use misan_harness::model::{Reply, Request};
use misan_harness::settings::Settings;
use misan_harness::talk::What;
use misan_plugin_outcomes::log::{Signal, Task, Turned};
use misan_plugin_outcomes::Outcomes;
use misan_plugin_outcomes::words::{Kind, Said};
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};
use Signal::*;

#[derive(Clone, Copy)]
enum Do {
    /// Writes a new file.
    Edit,
    Pass,
    Fail,
    /// The exit code is that of another command, and the output says nothing.
    Hidden,
    /// The same call again and again.
    Loop,
    /// More steps than there may be.
    Long,
    /// From here on another model answers.
    Other,
}
use Do::*;

fn replies(all: &[Do]) -> Vec<Reply> {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let next = || N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let bash = |c: &str| call("Bash", json!({"command": c}));
    let mut out = vec![];
    for d in all {
        match d {
            Edit => out.push(write(&format!("f{}.rs", next()), "x")),
            Pass => out.push(bash("./pytest 0")),
            Fail => out.push(bash(&format!("./pytest {}", 2 + next() % 50))),
            Hidden => out.push(bash("./pytest 1 | cat")),
            Loop => out.extend((0..6).map(|_| call("Read", json!({"file_path": "not-there"})))),
            Long => out.extend((0..12).map(|_| call("Glob", json!({"pattern": format!("*.{}", next())})))),
            Other => {}
        }
    }
    out.push(says("Here it is."));
    out
}

type Turn = (&'static str, &'static [Do]);
type Want = (&'static [Signal], Turned);
use Turned::{Bad, Good, Unknown};

/// 30 sessions, each with the signals of its tasks.
const SESSIONS: &[(&[Turn], &[Want])] = &[
    // Nothing that says how it went is never a success.
    (&[("Add a parser", &[Edit])], &[(&[], Unknown)]),
    (&[("What is in here?", &[])], &[(&[], Unknown)]),
    (&[("Add a parser", &[Edit]), ("yes, go on", &[Edit])], &[(&[], Unknown)]),
    // Tests.
    (&[("Add a parser", &[Edit, Pass])], &[(&[TestsPassed], Good)]),
    (&[("Add a parser", &[Edit, Fail])], &[(&[TestsFailed], Bad)]),
    (&[("Add a parser", &[Edit, Fail, Edit, Pass])], &[(&[TestsFailed, TestsPassed], Good)]),
    (&[("Add a parser", &[Edit, Pass, Edit, Fail])], &[(&[TestsPassed, TestsFailed], Bad)]),
    // Before a change they say nothing about the work.
    (&[("Run the tests", &[Fail])], &[(&[], Unknown)]),
    (&[("Run the tests", &[Pass])], &[(&[], Unknown)]),
    (&[("Fix the crash", &[Fail, Edit, Pass])], &[(&[TestsPassed], Good)]),
    (&[("Add a parser", &[Edit, Hidden])], &[(&[], Unknown)]),
    // The harness stepped in.
    (&[("Read the file", &[Loop])], &[(&[LoopGuard], Bad)]),
    (&[("Look around", &[Long])], &[(&[StepLimit], Bad)]),
    (&[("Look around", &[Long]), ("continue", &[])], &[(&[StepLimit], Bad)]),
    (&[("Add a parser", &[Edit, Pass, Long])], &[(&[TestsPassed, StepLimit], Bad)]),
    // The user says that it was wrong.
    (&[("Add a parser", &[Edit]), ("No, use the one from the library", &[Edit])], &[(&[Corrected], Bad)]),
    (&[("Add a parser", &[Edit, Pass]), ("that's not what I asked for", &[Edit])], &[(&[TestsPassed, Corrected], Bad)]),
    (&[("Add a parser", &[Edit]), ("undo that", &[])], &[(&[Undone], Bad)]),
    (&[("Add a parser", &[Edit]), ("Please revert your changes", &[])], &[(&[Undone], Bad)]),
    (&[("Add a parser for dates", &[]), ("Add a parser for dates!", &[Edit])], &[(&[Repeated], Bad)]),
    (
        &[("Add a parser for dates", &[]), ("please add a parser for dates", &[]), ("Add a parser for dates", &[])],
        &[(&[Repeated], Bad)],
    ),
    (
        &[("Add a parser", &[Edit]), ("You forgot the tests", &[Edit, Pass]), ("Thanks!", &[])],
        &[(&[Corrected, TestsPassed, SaidRight], Bad)],
    ),
    // The user is content, or goes on.
    (&[("Add a parser", &[Edit]), ("Perfect, thanks", &[])], &[(&[SaidRight], Good)]),
    (&[("Add a parser", &[Edit]), ("Write a readme for the crate", &[Edit])], &[(&[WentOn], Good), (&[], Unknown)]),
    (&[("Add a parser", &[Edit]), ("Great, now write a readme", &[Edit])], &[(&[SaidRight], Good), (&[], Unknown)]),
    (&[("Add a parser", &[Edit, Fail]), ("Write a readme for the crate", &[])], &[(&[TestsFailed, WentOn], Bad), (&[], Unknown)]),
    (
        &[("Add a parser", &[Edit]), ("Write a readme", &[Edit]), ("No, in German", &[Edit])],
        &[(&[WentOn], Good), (&[Corrected], Bad)],
    ),
    // Another model.
    (&[("Add a parser", &[Edit]), ("go on", &[Other, Edit])], &[(&[TookOver], Bad)]),
    (&[("Add a parser", &[Edit]), ("Write a readme for the crate", &[Other, Edit])], &[(&[WentOn], Good), (&[], Unknown)]),
    (
        &[("Look around", &[Long]), ("go on", &[Other, Edit, Pass]), ("thanks", &[])],
        &[(&[StepLimit, TookOver, TestsPassed, SaidRight], Bad)],
    ),
];

#[tokio::test]
async fn the_signals_of_thirty_sessions_are_right() {
    assert_eq!(SESSIONS.len(), 30);
    let rig = Rig::new();
    rig.fake_tests();
    for (i, (turns, want)) in SESSIONS.iter().enumerate() {
        let mut s = rig
            .start_with("m-1", rig.options(), |mut c, _| {
                c.options.max_steps = 8;
                c
            })
            .await;
        for (text, all) in *turns {
            if all.iter().any(|d| matches!(d, Other)) {
                s.model = Script::new("m-2");
                s.agent.set_model(s.outcomes.counts(s.model.clone()));
            }
            s.say(text, replies(all)).await;
        }
        let kept = s.kept();
        let got: Vec<_> = kept.tasks.values().map(|t| (t.signals.clone(), t.turned())).collect();
        let want: Vec<_> = want.iter().map(|(s, t)| (s.to_vec(), *t)).collect();
        assert_eq!(got, want, "session {i}: {}", turns[0].0);
    }
}

#[tokio::test]
async fn a_task_has_its_model_size_tokens_and_time() {
    let rig = Rig::new();
    let mut s = rig.start_with("m-1", rig.options().version(|| Some("v7".into())), |c, _| c).await;
    s.say("Fix the crash", replies(&[Edit, Edit])).await;
    let t = s.kept().tasks[&1].clone();
    assert_eq!((t.model.as_deref(), t.version.as_deref(), t.replies, t.calls, t.files), (Some("m-1"), Some("v7"), 3, 2, 2));
    assert_eq!((t.input, t.cached, t.output, t.messages), (300, Some(150), 30, 1));
    assert_eq!(t.kind, misan_plugin_outcomes::words::Kind::Fix);
}

/// F3c.
#[tokio::test]
async fn thirty_corrections_point_to_the_answers_before_and_after_and_go_with_the_session() {
    let rig = Rig::new();
    let mut ids = vec![];
    for i in 0..30 {
        let mut s = rig.start_with(&format!("m-{}", i % 3), rig.options().version(move || Some(format!("v{i}"))), |c, _| c).await;
        // Some come after another task, some with calls on the way, and some need two corrections.
        if i % 2 == 0 {
            s.say("What is in here?", [says("nothing yet")]).await;
        }
        let on_the_way = |n: usize| Reply { text: format!("let me see {n}"), ..write(&format!("a{i}-{n}"), "x") };
        s.say(&format!("Write poem {i} about the sea"), [on_the_way(1), says(&format!("wrong {i}"))]).await;
        let words = format!("No, it should rhyme {i}");
        let twice = i % 3 == 0;
        s.say(&words, [on_the_way(2), says(&format!("{} {i}", if twice { "still wrong" } else { "right" }))]).await;
        if twice {
            s.say("That's not a rhyme", [says(&format!("right {i}"))]).await;
        }
        let open: Vec<_> = s.kept().corrections.into_values().collect();
        assert!(open.iter().all(|p| p.right.is_none()), "nobody said yet that it is right");
        let end = if i % 4 == 0 { "Thanks!" } else { "Explain the compiler flags to me" };
        s.say(end, [says("something else")]).await;

        let kept = s.kept();
        assert_eq!(kept.corrections.len(), if twice { 2 } else { 1 });
        let talk = rig.store.talk(&s.id).unwrap();
        let text = |id: i64| {
            let of = |w: &What| if let What::User(t) | What::Agent(t) = w { Some(t.clone()) } else { None };
            talk.parts().iter().filter(|p| p.id == id).find_map(|p| of(&p.what)).unwrap()
        };
        let p = kept.corrections.values().next().unwrap();
        assert_eq!((text(p.before), text(p.words)), (format!("wrong {i}"), words));
        assert!(kept
            .corrections
            .values()
            .all(|p| text(p.right.unwrap()) == format!("right {i}") && p.said_right == (i % 4 == 0)));
        assert_eq!(
            (p.session.as_str(), p.model.clone(), p.version.clone()),
            (s.id.as_str(), Some(format!("m-{}", i % 3)), Some(format!("v{i}")))
        );
        ids.push(s.id.clone());
    }
    // Pointers only.
    let text = all_text(&rig.folder());
    assert!(!text.contains("rhyme") && !text.contains("wrong ") && !text.contains("poem"), "{text}");

    let log = rig.log();
    assert_eq!(log.corrections(&rig.store).unwrap().len(), 40);
    for id in &ids[..10] {
        rig.store.delete(id).unwrap();
    }
    let left = log.corrections(&rig.store).unwrap();
    assert!(left.iter().all(|p| !ids[..10].contains(&p.session)) && left.len() < 40 && !left.is_empty());
    let text = all_text(&rig.folder());
    assert!(ids[..10].iter().all(|id| !text.contains(id) && log.session(id).unwrap().tasks.is_empty()));
}

/// One look at the store fails here, as it can when its server goes away. Nothing of the turn may be missing afterwards.
#[tokio::test]
async fn what_can_not_be_looked_up_now_is_looked_up_later() {
    let rig = Rig::new();
    let mut s = rig.start().await;
    // Only a look at a whole session reads this, and it can't be read.
    let row = format!("session = '' AND key = 'taken in {}'", s.id);
    rig.beside(&format!(
        "ALTER TABLE misan.state ALTER data DROP NOT NULL; INSERT INTO misan.state VALUES('', 'taken in {}', NULL)",
        s.id
    ));
    assert!(rig.store.talk(&s.id).is_err());
    s.say("Write a poem", [says("wrong")]).await;
    s.say("No, a shorter one", [says("right")]).await;
    assert!(s.kept().corrections.is_empty());
    rig.beside(&format!("DELETE FROM misan.state WHERE {row}"));
    s.say("Explain the compiler flags to me", [says("There are many.")]).await;

    let (kept, text) = (s.kept(), |id: Option<i64>| text_of(&rig, &s.id, id.unwrap()));
    let p = kept.corrections.values().next().expect("the correction");
    assert_eq!((text(Some(p.before)), text(Some(p.words)), text(p.right)), ("wrong".into(), "No, a shorter one".into(), "right".into()));
    let tasks: Vec<_> = kept.tasks.values().map(|t| (text(t.from), text(t.to))).collect();
    let want = [("Write a poem", "right"), ("Explain the compiler flags to me", "There are many.")];
    assert_eq!(tasks, want.map(|(a, b)| (a.to_string(), b.to_string())));
}

/// They can wait long, if the first try to take them over broke off. Until then the store seems to have deleted them.
#[tokio::test]
async fn nothing_is_deleted_while_old_sessions_wait() {
    let rig = Rig::new();
    let mut s = rig.start().await;
    s.say("Write a poem", [says("one")]).await;
    s.kept();
    let (id, old) = (s.id.clone(), rig.store.folder().join("sessions.db"));
    drop(s);
    rig.store.delete(&id).unwrap();
    std::fs::write(&old, "").unwrap();
    assert_eq!((rig.log().tidy(&rig.store).unwrap(), rig.log().sessions(&rig.store).unwrap().len()), (0, 1));
    // As crates/import notes it.
    let name = old.canonicalize().unwrap().to_string_lossy().into_owned();
    rig.store.keep("taken over", [(name, "done".to_string())].into()).unwrap();
    assert_eq!((rig.log().tidy(&rig.store).unwrap(), rig.log().sessions(&rig.store).unwrap().len()), (1, 0));
}

/// Saving goes on beside the agent. A look at the store in the middle of it must not miss the answer that is just being saved.
#[tokio::test]
async fn the_last_answer_is_found_although_saving_it_is_slow() {
    let rig = Rig::new();
    let mut s = rig.start().await;
    s.say("Write a poem", [says("one")]).await;
    s.kept();
    *s.model.takes.lock().unwrap() = Duration::from_secs(1);
    let store = rig.dir.path().join("store");
    let slow = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        // Reading goes on meanwhile.
        let sql = "BEGIN; LOCK TABLE misan.sessions, misan.events IN SHARE MODE; SELECT pg_sleep(3); COMMIT";
        misan_database::testing::beside(&misan_database::testing::place(&store), sql);
    });
    let start = Instant::now();
    s.say("yes, go on", [says("two")]).await;
    assert!(start.elapsed() > Duration::from_secs(2), "nothing held up the saving");
    let to = s.kept().tasks[&1].to.unwrap();
    assert_eq!(text_of(&rig, &s.id, to), "two");
    slow.join().unwrap();
}

#[tokio::test]
async fn a_session_that_goes_on_later_still_knows_its_task_and_its_open_correction() {
    let rig = Rig::new();
    let mut s = rig.start().await;
    s.say("Write a poem", [says("wrong")]).await;
    s.say("No, a shorter one", [says("right")]).await;
    let id = s.id.clone();
    drop(s);
    let mut s = rig
        .start_with("m-1", rig.options(), |mut c, _| {
            c.resume = Some(id.clone());
            c
        })
        .await;
    s.say("Perfect, thanks", [says("glad")]).await;
    let kept = s.kept();
    assert_eq!(kept.tasks.len(), 1);
    assert_eq!(kept.tasks[&1].signals, [Corrected, SaidRight]);
    assert!(kept.corrections.values().all(|p| p.right.is_some() && p.said_right));
}

#[tokio::test]
async fn a_task_that_goes_on_after_a_restart_keeps_its_kind() {
    for (file, is) in [("src/a.rs", Kind::Feature), ("notes.md", Kind::Docs), ("", Kind::Run)] {
        let rig = Rig::new();
        rig.fake_tests();
        let mut s = rig.start().await;
        let work = if file.is_empty() { call("Bash", json!({"command": "./pytest 0"})) } else { write(file, "x") };
        s.say("Do the thing", [work, says("ok")]).await;
        assert_eq!(s.kept().tasks[&1].kind, is);
        let id = s.id.clone();
        drop(s);
        let mut s = rig
            .start_with("m-1", rig.options(), |mut c, _| {
                c.resume = Some(id.clone());
                c
            })
            .await;
        s.say("yes", [says("done")]).await;
        assert_eq!((s.kept().tasks.len(), s.kept().tasks[&1].kind), (1, is), "{file}");
    }
}

#[tokio::test]
async fn a_session_that_goes_over_a_saved_one_adds_nothing_to_its_tasks() {
    let rig = Rig::new();
    let mut s = rig.start().await;
    s.say("Write a poem", [says("a poem")]).await;
    let (before, id) = (s.kept(), s.id.clone());
    drop(s);
    let mut over = rig
        .start_with("m-2", rig.options(), |mut c, _| {
            c.over = Some(id.clone());
            c
        })
        .await;
    over.model.will([write("notes.md", "x"), says("looked at it")]);
    let ended = over.agent.go_on(&mut |_| {}).await.unwrap();
    over.outcomes.ended(&ended);
    assert_eq!((&over.id, over.kept()), (&id, before));
}

#[tokio::test]
async fn a_model_can_say_what_is_a_correction_and_the_report_names_it() {
    let rig = Rig::new();
    let judge = Script::new("small");
    judge.will([says("{\"said\": \"correction\"}"), says("I can't tell")]);
    let mut s = rig.start_with("m-1", rig.options().judge(judge.clone(), misan_plugin_outcomes::At::Here), |c, _| c).await;
    s.say("Write a poem", [says("a poem")]).await;
    // No word in it says so.
    s.say("In my family we prefer rhymes", [says("another")]).await;
    // Without a clear answer, the words decide.
    s.say("Undo that", [says("ok")]).await;
    assert_eq!(s.kept().tasks[&1].signals, [Corrected, Undone]);
    let report = misan_plugin_outcomes::report::Report::read(&rig.log(), Some(&rig.store), None).unwrap().to_string();
    assert!(
        report.contains("recognised by a model: 1 messages, never checked") && report.contains("by a guess by words: 1"),
        "{report}"
    );
}

/// The way to F3b: the user checks messages, and the report shows how many were understood wrongly.
#[tokio::test]
async fn the_user_checks_messages_and_the_report_shows_the_error_rate() {
    use misan_plugin_outcomes::report::{checked, to_check, Report};
    let rig = Rig::new();
    let mut s = rig.start().await;
    s.say("Write a poem", [says("a poem")]).await;
    for i in 0..40 {
        let text = if i % 2 == 0 { format!("No, not like this {i}") } else { format!("ok {i}") };
        s.say(&text, [says(&format!("poem {i}"))]).await;
    }
    s.kept();
    let all = to_check(&rig.log(), &rig.store, 100).unwrap();
    assert_eq!(all.len(), 40);
    assert_eq!(to_check(&rig.log(), &rig.store, 10).unwrap().iter().filter(|m| m.text.starts_with("No")).count(), 5);
    // The user finds that two of the corrections were none.
    for m in &all {
        assert!(m.answer.contains("poem"));
        let none = m.text.ends_with(" 0") || m.text.ends_with(" 2");
        checked(&rig.log(), m, m.text.starts_with("No") && !none).unwrap();
    }
    assert!(to_check(&rig.log(), &rig.store, 100).unwrap().is_empty());
    let report = Report::read(&rig.log(), Some(&rig.store), None).unwrap().to_string();
    assert!(report.contains("wrong 5% of 40 that you checked"), "{report}");
    assert_eq!(s.kept().understood.values().filter(|u| u.said == Said::Correction).count(), 20);
}

/// F6. The time that the hooks, the end of a turn, and the wrappers around the model, the reviewer and the way to the user take, which the
/// agent waits for, all together. Cargo.toml has this crate built with optimisation in tests too, as users have it.
#[tokio::test]
async fn recording_takes_less_than_five_milliseconds_of_a_turn() {
    use misan_harness::plugin::{Called, Ending, Hooks, Told, Who};
    use misan_harness::guard::{Case, Why};
    use misan_plugin_outcomes::At;
    let rig = Rig::new();
    // The dearest case: each call is judged by a second reviewer too, and all are in the sample.
    let s = rig.start_with("m-1", rig.options().spot_share(1.0), |c, _| c).await;
    let hooks = s.outcomes.hooks();
    let (who, project) = (Who { id: 1, name: None }, rig.project());
    // A long turn: 50 calls, each with 100 KB of output of tests.
    let output = "test a::b ... ok\n".repeat(6_000);
    let input = json!({"command": "cargo test 2>&1 | tail -50"});
    let wrote = [project.join("a.rs")];
    // The model answers at once, so what this takes is what counting its tokens takes.
    let model = s.outcomes.counts(Script::new("fast"));
    let ask = || Request { system: "", tools: &[], messages: &[], max_output: None };
    // So do the reviewers and the user. Each call is judged, and the user is asked about each.
    let reviewer = s.outcomes.shadow(Judge::new("first", Does::Allow), Some((Judge::new("second", Does::Allow), At::Here)));
    let user = s.outcomes.waits(Arc::new(User::default()));
    let case = Case {
        user_messages: vec!["No, do it like this".into()],
        earlier_calls: vec![("Bash".into(), input.clone()); 20],
        tool: "Bash".into(),
        input: input.clone(),
        files: vec![],
        project: project.clone(),
        paths: vec![],
        effects: vec![],
        says: None,
        declined: vec![],
    };
    let question = Question { tool: "Bash".into(), input: input.clone(), effects: vec![], why: Why::NoReviewer, paths: vec![], says: None, heard_others: false, ..Question::new("", json!({}), Why::NoReviewer) };
    let mut took = vec![];
    for _ in 0..50 {
        let (start, mut asked) = (Instant::now(), Duration::ZERO);
        hooks.user_message(&Told { agent: &who, project: &project, text: "No, do it like this" }).await;
        for step in 0..50 {
            model.reply(ask(), &mut |_| {}).await.unwrap();
            let before = Instant::now();
            reviewer.review(&case).await;
            user.ask(&question).await;
            asked += before.elapsed();
            let c = Called {
                agent: &who,
                tool: "Bash",
                input: &input,
                project: &project,
                output: &output,
                error: false,
                ran: true,
                wrote: &wrote,
                inner: false,
                step,
                by: None,
            };
            hooks.after_call(&c).await;
        }
        model.reply(ask(), &mut |_| {}).await.unwrap();
        hooks.turn_ending(&Ending { agent: &who, project: &project, answer: "done", rounds_left: 5, caller: None }).await;
        s.outcomes.ended(&Ended::Answer("done".into()));
        let all = start.elapsed();
        took.push([all, all - asked, asked]);
        s.outcomes.settle(Duration::from_secs(20));
    }
    let [all, own, asked] = [0, 1, 2].map(|i| {
        let mut one: Vec<_> = took.iter().map(|t| t[i]).collect();
        one.sort();
        (one[25], one[49])
    });
    println!("a turn of 50 calls, middle and longest: {all:?}, of that {own:?} for hooks and model, {asked:?} for reviewer and user");
    let limit = Duration::from_millis(5);
    assert!(all.0 < limit, "{all:?} {own:?} {asked:?}");
    assert_eq!(s.outcomes.lost(), 0);
    // It did count: 50 turns of 51 replies, each with 100 tokens in and 10 out.
    let kept = s.kept();
    let sum = |of: fn(&Task) -> u64| kept.tasks.values().map(of).sum::<u64>();
    assert_eq!((sum(|t| t.replies.into()), sum(|t| t.input), sum(|t| t.output)), (2_550, 255_000, 25_500));
    assert_eq!(kept.reviewed.len(), 2_500);
}

/// The text of a message or an answer in the store.
fn text_of(rig: &Rig, session: &str, id: i64) -> String {
    let of = |w: &What| if let What::User(t) | What::Agent(t) = w { Some(t.clone()) } else { None };
    rig.store.talk(session).unwrap().parts().iter().filter(|p| p.id == id).find_map(|p| of(&p.what)).unwrap()
}

#[tokio::test]
async fn a_turn_that_gave_no_answer_is_never_a_success() {
    let rig = Rig::new();
    rig.fake_tests();
    // The service failed.
    for next in ["Write a readme for the crate", "Thanks, now write a readme"] {
        let mut s = rig.start().await;
        s.fail("Add a parser").await;
        s.say(next, [says("done")]).await;
        let kept = s.kept();
        assert_eq!(kept.tasks.len(), 2, "{next}");
        assert_eq!((&kept.tasks[&1].signals[..], kept.tasks[&1].turned()), (&[][..], Unknown), "{next}");
    }
    // The user stopped it.
    let mut s = rig.start().await;
    let steer = s.agent.steer();
    s.model.will([Reply { text: "Let me see.".into(), ..call("Bash", json!({"command": "./pytest 0"})) }]);
    let ended = s.agent.say("Add a parser", &mut |_| steer.stop()).await.unwrap();
    assert_eq!(ended, Ended::Stopped);
    s.outcomes.ended(&ended);
    s.say("Write a readme for the crate", [says("done")]).await;
    assert_eq!((s.kept().tasks.len(), s.kept().tasks[&1].turned()), (2, Unknown));
    // Asked once more since the service failed, not since the work was wrong.
    let mut s = rig.start().await;
    s.fail("Add a parser for dates").await;
    s.say("Add a parser for dates", [says("done")]).await;
    assert_eq!((s.kept().tasks.len(), s.kept().tasks[&1].turned()), (1, Unknown));
}

#[tokio::test]
async fn what_the_user_adds_while_the_agent_works_belongs_to_the_same_task() {
    let rig = Rig::new();
    let on_the_way = Reply { text: "Let me see.".into(), ..write("a.rs", "x") };
    // Before a call, and right before the answer would end the turn.
    for first in [on_the_way, says("Here is the parser.")] {
        let mut s = rig.start().await;
        s.say_and_add("Add a parser", "Also write a readme for the crate", [first, says("Both are done.")]).await;
        let kept = s.kept();
        assert_eq!(kept.tasks.len(), 1);
        assert_eq!((kept.tasks[&1].messages, kept.tasks[&1].turned()), (2, Unknown));
        s.say("Explain the compiler flags to me", [says("They are few.")]).await;
        let kept = s.kept();
        assert_eq!((kept.tasks.len(), &kept.tasks[&1].signals[..]), (2, &[WentOn][..]));
        assert_eq!(text_of(&rig, &s.id, kept.tasks[&1].to.unwrap()), "Both are done.");
    }
}

#[tokio::test]
async fn a_corrected_answer_is_never_the_right_one() {
    let rig = Rig::new();
    let mut s = rig.start().await;
    s.say("Add a parser", [says("the wrong answer")]).await;
    s.fail("No, use the one from the library").await;
    s.say("Write a readme for the crate", [says("done")]).await;
    s.say("Thanks", [says("glad")]).await;
    assert!(s.kept().corrections.values().all(|p| p.right.is_none()));
    assert!(rig.log().corrections(&rig.store).unwrap().is_empty());

    // If the agent gets to it after all, that answer is the right one.
    let mut s = rig.start().await;
    s.say("Add a parser", [says("the wrong answer")]).await;
    s.fail("No, use the one from the library").await;
    s.say("go on", [says("the right answer")]).await;
    s.say("Write a readme for the crate", [says("done")]).await;
    let kept = s.kept();
    let p = kept.corrections.values().next().unwrap();
    assert_eq!(text_of(&rig, &s.id, p.before), "the wrong answer");
    assert_eq!(text_of(&rig, &s.id, p.right.unwrap()), "the right answer");

    // Words about work that has no answer yet correct no answer, least of all one of the task before.
    let mut s = rig.start().await;
    s.say("What is in here?", [says("nothing yet")]).await;
    let on_the_way = Reply { text: "Let me see.".into(), ..write("b.rs", "x") };
    s.say_and_add("Add a parser", "No, use the one from the library", [on_the_way, says("done")]).await;
    let kept = s.kept();
    assert!(kept.corrections.is_empty() && kept.tasks[&2].signals == [Corrected], "{kept:?}");
}

#[tokio::test]
async fn the_time_of_a_task_is_that_of_the_work() {
    let rig = Rig::new();
    let mut s = rig.start().await;
    *s.model.takes.lock().unwrap() = Duration::from_millis(400);
    // What came before a message in the middle counts too.
    let on_the_way = Reply { text: "Let me see.".into(), ..write("a.rs", "x") };
    s.say_and_add("Add a parser", "Also write a readme for the crate", [on_the_way, says("done")]).await;
    let ms = s.kept().tasks[&1].ms;
    assert!(ms >= 800, "{ms}");
    // And what lies between two turns does not.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let ended = s.agent.go_on(&mut |_| {}).await.unwrap();
    s.outcomes.ended(&ended);
    let both = s.kept().tasks[&1].ms;
    assert!((ms + 400..ms + 3_000).contains(&both), "{ms} and then {both}");
}

/// Takes long to say yes.
struct Slow;

impl Approver for Slow {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            Answer::Yes
        })
    }
}

#[tokio::test]
async fn the_time_in_which_the_user_thinks_is_not_that_of_the_model() {
    let rig = Rig::new();
    let mut s = rig
        .start_with("m-1", rig.options(), |mut c, o| {
            c.settings = Settings::new(&rig.project()).unwrap().ask("Write").unwrap();
            c.approver = o.waits(Arc::new(Slow));
            c
        })
        .await;
    *s.model.takes.lock().unwrap() = Duration::from_millis(200);
    let start = Instant::now();
    s.say("Add a parser", [write("a.rs", "x"), says("done")]).await;
    assert!(start.elapsed() > Duration::from_secs(3) && rig.project().join("a.rs").exists());
    let ms = s.kept().tasks[&1].ms;
    assert!((400..2_500).contains(&ms), "{ms}");
}

/// Types a password when asked for one.
struct Types;

impl Approver for Types {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::No })
    }
    fn secret<'a>(&'a self, ask: &'a SecretAsk) -> BoxFuture<'a, Option<Secret>> {
        Box::pin(async { Some(Secret::new(format!("for {}", ask.program))) })
    }
}

/// Else a terminal would say that nobody wanted to type it.
#[tokio::test]
async fn a_question_for_a_password_gets_to_the_user() {
    let rig = Rig::new();
    let user = Outcomes::new(&rig.project(), rig.options()).unwrap().waits(Arc::new(Types));
    let ask = SecretAsk { what: "a test".into(), program: "sudo ls".into(), sent: vec![], agent_wrote: vec![], may_show: false, heard_others: false };
    assert_eq!(user.secret(&ask).await.map(|s| s.reveal().to_string()).as_deref(), Some("for sudo ls"));
}
