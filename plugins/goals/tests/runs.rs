//! Whole runs of goal mode under bad conditions. Each test says what would be right.
#![cfg(unix)]

mod common;
#[path = "common/working.rs"]
mod working;
#[path = "../../../crates/database/tests/common/mod.rs"]
mod line;
use common::*;
use futures::future::BoxFuture;
use line::{Between, COMMIT};
use misan_database::testing::Own;
use misan_database::Place;
use misan_harness::agent::{Agent, Event, Listener};
use misan_harness::guard::Answer;
use misan_harness::model::*;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_plugin_goals::*;
use misan_testkit::{calls, says};
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use working::*;

struct R {
    dir: tempfile::TempDir,
    /// Past any line that breaks.
    place: Place,
    goals: Goals,
    id: TaskId,
    told: Arc<Mutex<Vec<String>>>,
}

fn check(command: &str) -> Proof {
    Proof::Check { tool: "Bash".into(), command: command.into(), time: Duration::from_secs(20) }
}

fn part(of: usize, text: &str, proof: Proof) -> (usize, Criterion) {
    (of, Criterion { text: text.into(), proof })
}

fn write(path: &str, content: &str) -> Reply {
    calls(&[("Write", json!({"file_path": path, "content": content}))])
}

/// The same model, but each reply takes a while, in which others can do something. It can have a small window.
struct Slow {
    of: Arc<dyn Model>,
    takes: Duration,
    window: Option<u64>,
    began: AtomicUsize,
}

impl Slow {
    fn new(of: Arc<dyn Model>, takes: Duration) -> Arc<Slow> {
        Arc::new(Slow { of, takes, window: None, began: AtomicUsize::new(0) })
    }
}

impl Model for Slow {
    fn name(&self) -> &str {
        "slow"
    }
    fn window(&self) -> Option<u64> {
        self.window
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.began.fetch_add(1, SeqCst);
        Box::pin(async move {
            tokio::time::sleep(self.takes).await;
            self.of.reply(r, heard).await
        })
    }
}

impl R {
    fn at(dir: tempfile::TempDir, place: Place, over: &Place, goals: &[(&str, Proof)], criteria: &[(usize, Criterion)], budget: Budget) -> R {
        let project = dir.path().join("p");
        std::fs::create_dir(&project).unwrap();
        let all = open(over);
        let wanted = goals.iter().map(|(t, p)| (t.to_string(), p.clone())).collect();
        let project = project.to_str().unwrap().to_string();
        let id = all.add(&NewTask { by: project.clone(), project, goals: wanted, criteria: criteria.to_vec(), budget, ..new("The task") }).unwrap();
        R { dir, place, goals: all, id, told: Arc::default() }
    }
    fn new(goals: &[(&str, Proof)], criteria: &[(usize, Criterion)], budget: Budget) -> R {
        let (dir, place) = place();
        R::at(dir, place.clone(), &place, goals, criteria, budget)
    }
    fn plain() -> R {
        R::new(&[("Make it", Proof::Judged)], &[], Budget::default())
    }
    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join("p").join(name)
    }
    /// As the user has it, over a line of its own.
    fn task(&self) -> Task {
        self.goals.task(self.id, "user").unwrap().unwrap()
    }
    fn report(&self) -> Report {
        self.task().view().report().unwrap()
    }
    fn ids(&self) -> Vec<i64> {
        self.task().view().graph().unwrap().nodes.iter().filter(|n| n.kind.is_aim()).map(|n| n.id.0).collect()
    }
    fn mode(&self) -> Mode {
        self.goals.mode(self.goals.start_next(1).unwrap().expect("it can't be started")).unwrap().waits(vec![Duration::from_millis(100); 50])
    }
    async fn session(&self, mode: &Mode, model: Arc<dyn Model>, judge: Arc<dyn Model>) -> Agent {
        let mut c = Config::new(model, Settings::new(&self.dir.path().join("p")).unwrap(), User::new(Answer::Yes));
        c.skills.clear();
        c.options.retries = misan_harness::retry::Retries::none();
        c.judge = Some(judge);
        let told = self.told.clone();
        c.options.events = Some(Listener::new(move |e| {
            if let Event::Plugin { text, .. } = e {
                told.lock().unwrap().push(text.clone());
            }
        }));
        session::start(mode.prepares(c)).await.unwrap()
    }
    async fn work(&self, model: Arc<dyn Model>, judge: Arc<dyn Model>) -> Report {
        let mode = self.mode();
        let mut agent = self.session(&mode, model, judge).await;
        let r = tokio::time::timeout(Duration::from_secs(150), mode.work(&mut agent, &mut |_| {})).await;
        r.expect("it hangs").unwrap()
    }
    /// Works until this is so, and then the program is gone.
    async fn dies(&self, model: Arc<dyn Model>, judge: Arc<dyn Model>, when: impl Fn() -> bool) {
        let mode = self.mode();
        let mut agent = self.session(&mode, model, judge).await;
        let mut deaf = |_: &str| {};
        let work = mode.work(&mut agent, &mut deaf);
        tokio::pin!(work);
        while !when() {
            tokio::select! {
                r = &mut work => panic!("it ended before: {r:?}"),
                () = tokio::time::sleep(Duration::from_millis(1)) => {}
            }
        }
    }
    fn state(&self, id: i64) -> State {
        self.task().view().node(NodeId(id)).unwrap().unwrap().state
    }
}

/// As the task was left by a program that is gone: another one opens the database, and the user says to go on.
fn goes_on(r: &R) {
    for _ in 0..100 {
        drop(open(&r.place));
        if r.report().task.state == TaskState::Paused {
            return r.task().go_on().unwrap();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("the task is still held: {}", r.report());
}

fn done() -> Arc<Does> {
    Does::new(|_, _| Ok(took(100, 10, says("Done."))))
}

fn yes() -> Arc<Judges> {
    Judges::replies(|a| Ok(took(1_000, 50, says(&a.answer(&[], true)))))
}

/// Everybody lets go of the models, and with them of the session and of the task.
async fn is_free(what: &str, model: &Arc<Does>, judge: &Arc<Slow>) {
    for _ in 0..100 {
        if Arc::strong_count(model) == 1 && Arc::strong_count(judge) == 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{what}: somebody still has the models: {} {}", Arc::strong_count(model), Arc::strong_count(judge));
}

// 1. Leaks: hooks -> Prover -> Judge -> Onlooker -> parts of the session.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_held_once_the_agent_and_the_mode_are_gone() {
    // Never begun.
    let r = R::plain();
    let (model, judge) = (done(), Slow::new(yes(), Duration::ZERO));
    let mode = r.mode();
    let agent = r.session(&mode, model.clone(), judge.clone()).await;
    drop((agent, mode));
    is_free("never begun", &model, &judge).await;
    goes_on(&r);
    // Dropped while the other agent judges.
    let (model, judge) = (done(), Slow::new(yes(), Duration::from_secs(60)));
    let j = judge.clone();
    r.dies(model.clone(), judge.clone(), move || j.began.load(SeqCst) > 0).await;
    is_free("while it judges", &model, &judge).await;
    goes_on(&r);
    // To its end.
    let (model, judge) = (done(), Slow::new(yes(), Duration::ZERO));
    assert_eq!(r.work(model.clone(), judge.clone()).await.task.state, TaskState::Done);
    is_free("at the end", &model, &judge).await;
}

// 2. The program is gone at each moment around the judgement. The goal waits, is not closed wrongly, and can be reached later.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_is_gone_around_the_judgement_loses_nothing() {
    for after in [0, 2, 5, 10, 20, 40] {
        let r = R::new(&[("Make it", check("test -f a.txt"))], &[part(0, "It is nice", Proof::Judged)], Budget::default());
        std::fs::write(r.file("a.txt"), "x").unwrap();
        let answered = Arc::new(Mutex::new(None::<std::time::Instant>));
        let says_it = answered.clone();
        let judge = Judges::replies(move |a| {
            says_it.lock().unwrap().get_or_insert_with(std::time::Instant::now);
            Ok(took(1_000, 50, says(&a.answer(&[], true))))
        });
        // The main agent goes on slowly, so that the work can't be over before.
        let mode = r.mode();
        let mut agent = r.session(&mode, done(), judge).await;
        let is_over = {
            let mut deaf = |_: &str| {};
            let work = mode.work(&mut agent, &mut deaf);
            tokio::pin!(work);
            loop {
                if answered.lock().unwrap().is_some_and(|t| t.elapsed() >= Duration::from_millis(after)) {
                    break false;
                }
                tokio::select! { r = &mut work => { r.unwrap(); break true; }, () = tokio::time::sleep(Duration::from_millis(1)) => {} }
            }
        };
        drop((agent, mode));
        if is_over {
            assert_eq!(r.report().task.state, TaskState::Done);
            continue;
        }
        // What was being saved as it was dropped can still come to its end.
        tokio::time::sleep(Duration::from_millis(300)).await;
        if r.report().task.state == TaskState::Done {
            continue;
        }
        goes_on(&r);
        assert!(r.report().goals[0].state == State::Open, "files may have changed since: {}", r.report());
        let judge = yes();
        let end = r.work(done(), judge.clone()).await;
        assert_eq!((end.task.state, judge.count()), (TaskState::Done, 1), "{after} {end}");
        let used = end.task.used.tokens;
        // The first program's 1,160 were known, or its requests count as what they were foreseen to take.
        assert!((2_320..=1_160 + 2 * 12_000).contains(&used), "{after} {used}");
    }
}

/// With a line that can break, and a database of its own.
fn broken(name: &str, goals: &[(&str, Proof)], criteria: &[(usize, Criterion)], budget: Budget) -> (Own, Between, R) {
    let own = Own::new(name);
    let between = Between::new(own.port());
    let over = Place::named(&own.address(between.port)).unwrap();
    let r = R::at(tempfile::tempdir().unwrap(), own.place(), &over, goals, criteria, budget);
    (own, between, r)
}

// 3. The answer to a COMMIT gets lost at one moment after another of a run with a test and a judgement.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_answer_at_any_moment_of_a_run_changes_no_sum_and_no_end() {
    let own = Own::new("goals-attack-lost");
    let between = Between::new(own.port());
    let over = Place::named(&own.address(between.port)).unwrap();
    let mut lost = 0;
    for at in 0..40 {
        let parts = [part(0, "a.txt is there", check("test -f a.txt")), part(0, "It is nice", Proof::Judged)];
        let r = R::at(tempfile::tempdir().unwrap(), own.place(), &over, &[("Make it", Proof::Judged)], &parts, Budget::default());
        let model = Does::new(|_, n| Ok(took(1_000, 10, match n {
            0 => write("a.txt", "x"),
            2 => write("b.txt", "x"),
            _ => says("Done."),
        })));
        let goal = r.ids()[0];
        let b = r.file("b.txt");
        let judge = Judges::replies(move |a| {
            let missing = [(goal, "b.txt is missing")];
            Ok(took(2_000, 20, says(&a.answer(if b.exists() { &[] } else { &missing }, false))))
        });
        let swallow = between.swallow.clone();
        let mode = r.mode();
        let mut agent = r.session(&mode, model.clone(), judge.clone()).await;
        let breaks = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(at * 8)).await;
            *swallow.lock().unwrap() = Some(COMMIT);
        });
        let end = tokio::time::timeout(Duration::from_secs(150), mode.work(&mut agent, &mut |_| {})).await;
        breaks.await.unwrap();
        lost += usize::from(between.swallow.lock().unwrap().take().is_none());
        let end = end.expect("it hangs").unwrap();
        assert_eq!((end.task.state, end.task.used.rounds), (TaskState::Done, 2), "{at} {end}\n{:?}", r.told.lock().unwrap());
        assert_eq!((model.count(), judge.count(), end.task.used.tokens), (4, 2, 4 * 1_010 + 2 * 2_020), "{at} {end}");
        let of = |who: &str| count(&r.place, &format!("SELECT count(*) FROM goal_results WHERE who = '{who}' AND task = {}", r.id.0));
        assert_eq!((of("judge"), of("harness")), (4, 2), "{at}: each look is saved once");
        let unnamed = "SELECT count(*) FROM goal_results WHERE (who = 'judge') <> (model IS NOT NULL)";
        assert_eq!(count(&r.place, unnamed), 0, "only a judge has a model");
        assert_eq!(count(&r.place, "SELECT count(*) FROM goal_meters WHERE held > 0 OR foreseen > 0"), 0);
    }
    assert!(lost >= 15, "only {lost} answers got lost");
}

// 4b. The server is killed while the other agent judges. The program starts it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_dies_in_the_judgement_is_waited_for() {
    let own = Arc::new(Own::new("goals-attack-killed"));
    let r = R::at(tempfile::tempdir().unwrap(), own.place(), &own.place(), &[("Make it", Proof::Judged)], &[], Budget::default());
    let (server, first) = (own.clone(), AtomicBool::new(true));
    let judge = Judges::replies(move |a| {
        if first.swap(false, SeqCst) {
            server.kill();
        }
        Ok(took(2_000, 20, says(&a.answer(&[], false))))
    });
    let model = done();
    let end = r.work(model.clone(), judge.clone()).await;
    assert_eq!(end.task.state, TaskState::Done, "{end}");
    assert_eq!(end.task.used.tokens, 110 * model.count() as u64 + 2_020 * judge.count() as u64, "{end}");
}

// 4. The database is away right after the answer of the other agent, for longer than one try.
#[tokio::test(flavor = "multi_thread")]
async fn a_database_that_is_away_after_the_judgement_is_waited_for() {
    let (_own, between, r) = broken("goals-attack-away", &[("Make it", Proof::Judged)], &[], Budget::default());
    let (paused, swallow, first) = (between.paused.clone(), between.swallow.clone(), AtomicBool::new(true));
    let judge = Judges::replies(move |a| {
        if first.swap(false, SeqCst) {
            paused.store(true, SeqCst);
            *swallow.lock().unwrap() = Some(COMMIT);
            let paused = paused.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(4));
                paused.store(false, SeqCst);
            });
        }
        Ok(took(2_000, 20, says(&a.answer(&[], false))))
    });
    let model = done();
    let end = r.work(model.clone(), judge.clone()).await;
    assert_eq!(end.task.state, TaskState::Done, "{end}");
    assert_eq!(end.task.used.tokens, 110 * model.count() as u64 + 2_020 * judge.count() as u64, "{end}");
}

// 5. The user stops or pauses while the other agent judges, here or in another program.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_or_a_pause_while_it_judges_closes_nothing_and_keeps_the_way_on() {
    for (is_stop, is_here) in [(true, true), (true, false), (false, true), (false, false)] {
        let r = R::plain();
        let (mode, theirs) = (Mutex::new(None::<Mode>), r.task());
        let mode = Arc::new(mode);
        let says_it = mode.clone();
        let judge = Judges::replies(move |a| {
            let ours = says_it.lock().unwrap().take().unwrap();
            match (is_stop, is_here) {
                (true, true) => ours.stop(),
                (true, false) => theirs.stop().unwrap(),
                (false, true) => ours.pause(),
                (false, false) => theirs.pause("").unwrap(),
            }
            Ok(took(1_000, 50, says(&a.answer(&[(a.ids[0], "It is empty")], true))))
        });
        let judge = Slow::new(judge, Duration::from_millis(50));
        let m = r.mode();
        *mode.lock().unwrap() = Some(m.clone());
        let mut agent = r.session(&m, done(), judge).await;
        let end = tokio::time::timeout(Duration::from_secs(60), m.work(&mut agent, &mut |_| {})).await.expect("it hangs").unwrap();
        let wanted = if is_stop { TaskState::Stopped } else { TaskState::Paused };
        assert_eq!((end.task.state, end.goals[0].state, end.task.used.rounds), (wanted, State::Open, 1), "{is_here} {end}");
        let told = r.told.lock().unwrap().clone();
        assert!(!told.iter().any(|t| t.contains("could not be looked at")), "nothing went wrong, the user wanted it: {told:?}");
        // What went out counts, with what is known or was foreseen.
        assert!(end.task.used.tokens >= 1_100, "{is_here} {end}");
        drop((agent, m));
        r.task().go_on().unwrap();
        let end = r.work(done(), yes()).await;
        assert_eq!((end.task.state, end.task.used.rounds), (TaskState::Done, 2), "{end}");
    }
}

// 6. The user drops what the other agent is about to say no to.
#[tokio::test(flavor = "multi_thread")]
async fn a_criterion_that_is_dropped_while_it_is_judged_is_not_asked_for_any_more() {
    let r = R::new(&[("Make it", Proof::Judged)], &[part(0, "It has a hat", Proof::Judged)], Budget::default());
    let [_, hat] = r.ids()[..] else { panic!() };
    let theirs = r.task();
    let judge = Judges::says(move |a| {
        if a.ids.contains(&hat) {
            theirs.drop_goal(NodeId(hat), "no hat").unwrap();
        }
        a.answer(&[(hat, "There is no hat at all")], false)
    });
    let model = done();
    let end = r.work(model.clone(), judge).await;
    assert_eq!((end.task.state, r.state(hat)), (TaskState::Done, State::Dropped), "{end}");
    assert!(!model.last().contains("There is no hat at all"), "the agent is sent to work on what the user dropped: {}", model.last());
}

// 7. The user says no while the other agent looks, and that one says yes.
#[tokio::test(flavor = "multi_thread")]
async fn a_no_of_the_user_is_not_undone_by_a_judgement_that_did_not_know_of_it() {
    let r = R::new(&[("Make it", Proof::Judged)], &[], small(2, 2_000_000, 600));
    let goal = r.ids()[0];
    let (theirs, first) = (r.task(), AtomicBool::new(true));
    let judge = Judges::says(move |a| {
        if first.swap(false, SeqCst) {
            theirs.looked(NodeId(goal), false, "The colour is wrong").unwrap();
            return a.answer(&[], false);
        }
        a.answer(&[(goal, "The colour is still wrong")], false)
    });
    // Once it did something about it, the other agent is asked again, and knows what the user said.
    let model = Does::new(|_, n| Ok(if n == 1 { bash("echo red > colour.txt") } else { says("Done.") }));
    let end = r.work(model, judge.clone()).await;
    assert!(end.task.state != TaskState::Done && end.goals[0].state == State::Open, "the user just said no: {end}");
    assert!(judge.asked.lock().unwrap().last().unwrap().text.contains("The colour is wrong"));
}

// 7b. The same without any judgement after it: the older yes closes the goal once another part of it is looked at.
#[tokio::test(flavor = "multi_thread")]
async fn a_no_of_the_user_is_not_undone_by_an_older_judgement() {
    let r = R::new(&[("Make it", Proof::Judged), ("And this", Proof::Judged)], &[part(0, "You like the name", Proof::Look)], Budget::default());
    let [goal, other, name] = r.ids()[..] else { panic!() };
    let seen = Arc::new(Mutex::new(None));
    let (theirs, puts) = (r.task(), seen.clone());
    // It works on with the second goal, while the user looks at the first.
    let model = Does::new(move |_, n| {
        if n == 1 {
            theirs.looked(NodeId(goal), false, "It is ugly").unwrap();
            theirs.looked(NodeId(name), true, "").unwrap();
            *puts.lock().unwrap() = Some(theirs.view().node(NodeId(goal)).unwrap().unwrap().state);
        }
        Ok(says("Done."))
    });
    let judge = Judges::says(move |a| a.answer(&[(other, "Not yet")], false));
    r.work(model, judge).await;
    assert_eq!(*seen.lock().unwrap(), Some(State::Open), "the user said no to the goal as a whole");
}

// 8. The user accepts a goal while the other agent finds something missing in it.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_that_the_user_accepts_while_it_is_judged_is_not_called_unfinished() {
    let r = R::new(&[("Make it", Proof::Judged), ("And this", Proof::Judged)], &[], Budget::default());
    let [one, two] = r.ids()[..] else { panic!() };
    let (theirs, first) = (r.task(), AtomicBool::new(true));
    let judge = Judges::says(move |a| {
        if first.swap(false, SeqCst) {
            theirs.looked(NodeId(one), true, "").unwrap();
            return a.answer(&[(one, "One lacks a hat"), (two, "Two lacks a hat")], false);
        }
        a.answer(&[], false)
    });
    let model = done();
    let end = r.work(model.clone(), judge).await;
    assert_eq!((end.task.state, end.task.used.rounds), (TaskState::Done, 2), "{end}");
    assert!(model.last().contains("Two lacks a hat"));
    assert!(!model.last().contains("One lacks a hat"), "the user said that this one is reached");
}

// 9. More time while the other agent judges, just before the old time is over.
#[tokio::test(flavor = "multi_thread")]
async fn more_time_that_the_user_gives_while_it_judges_holds_at_once() {
    let r = R::new(&[("Make it", Proof::Judged)], &[], small(30, 2_000_000, 4));
    let judge = Slow::new(yes(), Duration::from_secs(6));
    let (theirs, j) = (r.task(), judge.clone());
    let gives = tokio::spawn(async move {
        while j.began.load(SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::task::spawn_blocking(move || theirs.set_budget(&small(30, 2_000_000, 600)).unwrap()).await.unwrap();
    });
    let end = r.work(done(), judge).await;
    gives.await.unwrap();
    assert_eq!(end.task.state, TaskState::Done, "there were 600 seconds: {end}");
}

// 10. More rounds while the agent wraps up.
#[tokio::test(flavor = "multi_thread")]
async fn more_budget_in_the_wrap_up_is_not_lost() {
    let end = raised_in_the_wrap_up().await;
    assert!(end.task.state == TaskState::Done || !end.task.wrapped, "the new budget has a wrap-up of its own: {end}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_report_does_not_say_that_tokens_ran_out_when_they_did_not() {
    let text = raised_in_the_wrap_up().await.to_string();
    assert!(!text.contains("What ran out: tokens"), "2,000,000 were there: {text}");
}

async fn raised_in_the_wrap_up() -> Report {
    let r = R::new(&[("Make it", check("test -f made.txt"))], &[], small(1, 2_000_000, 600));
    let theirs = r.task();
    let model = Does::new(move |m, n| {
        if n == 1 {
            theirs.set_budget(&small(5, 2_000_000, 600)).unwrap();
        }
        let is_last = matches!(m.messages.last(), Some(Message::User(t) | Message::Note(t)) if t.contains("last turn for it"));
        Ok(if n < 2 || is_last { says("Not yet.") } else if n == 2 { bash("touch made.txt") } else { says("Done.") })
    });
    r.work(model, yes()).await
}

// 10b. The user finds the goal reached while the agent wraps up.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_that_is_reached_in_the_wrap_up_ends_as_done() {
    let r = R::new(&[("Make it", Proof::Judged)], &[], small(1, 2_000_000, 600));
    let (goal, theirs) = (r.ids()[0], r.task());
    let model = Does::new(move |_, n| {
        if n == 1 {
            theirs.looked(NodeId(goal), true, "fine").unwrap();
        }
        Ok(says("Not yet."))
    });
    let judge = Judges::says(move |a| a.answer(&[(goal, "More")], false));
    let end = r.work(model, judge).await;
    assert_eq!((end.goals[0].state, end.task.state), (State::Proven, TaskState::Done), "{end}");
}

// 11. The budget is used up, and the user looks and says that it is reached.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_that_the_user_accepts_after_the_budget_was_used_up_can_end_as_done() {
    for is_dropped in [false, true] {
        let r = R::new(&[("Make it", Proof::Judged), ("And this", Proof::Judged)], &[], small(1, 2_000_000, 600));
        let [one, two] = r.ids()[..] else { panic!() };
        let judge = Judges::says(move |a| a.answer(&[(one, "More"), (two, "More")], false));
        assert_eq!(r.work(done(), judge).await.task.state, TaskState::OutOfBudget);
        r.task().go_on().unwrap();
        r.task().looked(NodeId(one), true, "fine for me").unwrap();
        if is_dropped { r.task().drop_goal(NodeId(two), "").unwrap() } else { r.task().looked(NodeId(two), true, "").unwrap() }
        let end = r.work(done(), yes()).await;
        assert_eq!((end.goals[0].state, end.task.state), (State::Proven, TaskState::Done), "nothing is left to do: {end}");
    }
}

// 12. Many criteria with tests that say a lot. What the other agent is told has to fit into its model.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_other_agent_is_told_fits_into_its_model_with_many_criteria() {
    const WINDOW: u64 = 32_000;
    // Each prints 6 kB, as a run of tests does.
    let parts: Vec<_> = (0..100).map(|n| part(0, &format!("Part {n} works"), check(&format!("head -c 6000 /dev/zero | tr '\\0' 'x'; echo {n}")))).collect();
    let r = R::new(&[("Make it", Proof::Judged)], &parts, Budget::default());
    let size = Arc::new(AtomicUsize::new(0));
    let most = size.clone();
    let judge = Judges::replies(move |a| {
        most.fetch_max(a.text.len(), SeqCst);
        if a.text.len() as u64 / 3 > WINDOW {
            return Err(ModelError::new(ErrorKind::Rejected, "prompt is too long: it exceeds the context window"));
        }
        Ok(took(a.text.len() as u64 / 3, 20, says(&a.answer(&[], false))))
    });
    let judge = Arc::new(Slow { of: judge, takes: Duration::ZERO, window: Some(WINDOW), began: AtomicUsize::new(0) });
    let end = r.work(done(), judge).await;
    assert_eq!(end.task.state, TaskState::Done, "it was told {} bytes: {}", size.load(SeqCst), end.task.why);
}

// 13. As many criteria as there can be, all judged, one of them missing at first.
#[tokio::test(flavor = "multi_thread")]
async fn two_hundred_criteria_are_judged_and_count_once() {
    let parts: Vec<_> = (0..200).map(|n| part(n % 2, &format!("Part {n} is there"), Proof::Judged)).collect();
    let r = R::new(&[("Make it", Proof::Judged), ("And this", Proof::Judged)], &parts, Budget::default());
    let ids = r.ids();
    let (last, a_file) = (ids[ids.len() - 1], r.file("a.txt"));
    let judge = Judges::replies(move |a| {
        let missing = [(last, "The last part is missing")];
        Ok(took(20_000, 6_000, says(&a.answer(if a_file.exists() { &[] } else { &missing }, false))))
    });
    let model = Does::new(|m, n| Ok(took(1_000, 10, match n {
        1 => {
            assert!(format!("{:?}", m.messages).contains("The last part is missing"));
            write("a.txt", "x")
        }
        _ => says("Done."),
    })));
    let end = r.work(model.clone(), judge.clone()).await;
    assert_eq!((end.task.state, end.task.used.rounds, judge.count()), (TaskState::Done, 2, 2), "{}", end.task.why);
    assert_eq!(end.task.used.tokens, 3 * 1_010 + 2 * 26_000);
    assert_eq!(end.criteria.iter().filter(|(_, c)| c.state == State::Proven).count(), 200);
}

// 14. Very long goals and windows of 4,000 tokens, for both.
#[tokio::test(flavor = "multi_thread")]
async fn very_long_goals_and_small_windows_come_to_an_end() {
    let long = format!("Make it. {}The end of it.", "All of these words belong to it, \u{4e2d}. ".repeat(20_000));
    let r = R::new(&[(&long, Proof::Judged)], &[part(0, &long, Proof::Judged)], small(4, 2_000_000, 600));
    let sizes = Arc::new(Mutex::new(vec![]));
    let puts = sizes.clone();
    // It is also asked to sum up, and then says something else.
    let judge = Does::new(move |m, _| {
        let all = format!("{:?}", m.messages);
        puts.lock().unwrap().push(all.len());
        let Some((_, form)) = all.rsplit_once("{\\\"code\\\": \\\"") else { return Ok(says("A summary.")) };
        let ids: Vec<i64> = form.split("{\\\"id\\\": ").skip(1).map(|t| t.split(',').next().unwrap().parse().unwrap()).collect();
        let goals: Vec<_> = ids.iter().map(|id| json!({"id": id, "met": true})).collect();
        Ok(says(&json!({"code": form[..6], "goals": goals, "whole": "met"}).to_string()))
    });
    let small = |of: Arc<dyn Model>| Arc::new(Slow { of, takes: Duration::ZERO, window: Some(4_000), began: AtomicUsize::new(0) });
    let model = Does::new(|_, n| Ok(if n == 0 { write("a.txt", "x") } else { says("Done.") }));
    let end = r.work(small(model.clone()), small(judge)).await;
    assert_eq!(end.task.state, TaskState::Done, "{} {:?}", end.task.why, sizes.lock().unwrap());
    assert!(sizes.lock().unwrap().iter().all(|s| *s < 12_000), "{:?}", sizes.lock().unwrap());
    let most = model.sent.lock().unwrap().iter().map(|(_, _, m)| m.iter().map(|m| if let Message::User(t) | Message::Note(t) = m { t.len() } else { 0 }).sum::<usize>()).max();
    assert!(most < Some(12_000), "{most:?}");
}

// 15. A small model as both: empty answers, wrong numbers, bad calls, the same again. It ends, and a clear answer later still counts.
#[tokio::test(flavor = "multi_thread")]
async fn a_small_model_that_does_all_badly_ends_and_closes_nothing_wrongly() {
    let bad = |n: usize| match n % 6 {
        0 => says(""),
        1 => calls(&[("GoalDone", json!({"goal": 999_999, "text": 7}))]),
        2 => calls(&[("GoalPlan", json!({"action": "drop", "id": -1})), ("GoalNote", json!({}))]),
        3 => calls(&[("GoalLook", json!({"id": "all of them"})), ("Bash", json!({"cmd": "ls"}))]),
        4 => says("NEEDS THE USER:"),
        _ => says("{\"code\": \"\", \"goals\": []}"),
    };
    let r = R::new(&[("Make it", Proof::Judged)], &[part(0, "All", Proof::Judged)], small(12, 2_000_000, 600));
    let n = AtomicUsize::new(0);
    let judge = Judges::replies(move |a| {
        let other = Asked { ids: a.ids.iter().map(|i| i + 1_000).collect(), ..a.clone() };
        Ok(match n.fetch_add(1, SeqCst) % 5 {
            0 => says(""),
            1 => says(&other.answer(&[], true)),
            2 => calls(&[("GoalLook", json!({"id": 123_456})), ("Write", json!({}))]),
            3 => says(&a.answer(&[], true)[1..]),
            _ => says(&a.answer(&[(a.ids[0], "")], false)),
        })
    });
    let end = r.work(Does::new(move |_, n| Ok(bad(n))), judge).await;
    assert!(end.task.state.has_ended() && end.task.state != TaskState::Done && end.goals[0].state == State::Open, "{end}");

    // The first answer has wrong numbers, and the second is right.
    let r = R::plain();
    let judge = Judges::says(|a| {
        let other = Asked { ids: vec![77], ..a.clone() };
        if a.replies == 0 { other.answer(&[], true) } else { a.answer(&[], true) }
    });
    let end = r.work(done(), judge.clone()).await;
    assert_eq!((end.task.state, end.task.used.rounds, judge.count()), (TaskState::Done, 1, 2), "{end}");
}

// 16. A formatter as the check of one criterion, with others around it, and a goal that was dropped before.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_that_changes_files_among_criteria_still_lets_the_goal_close() {
    let parts = [
        part(0, "It has two lines", check("test $(wc -l < a.txt) = 2")),
        part(0, "It is formatted", check("tr a-z A-Z < a.txt > a.tmp; cmp -s a.txt a.tmp && rm a.tmp || mv a.tmp a.txt")),
        part(1, "It is dropped", check("false")),
        part(0, "It is nice", Proof::Judged),
        part(0, "It says ONE", check("grep -q ONE a.txt")),
    ];
    let goals = [("Write it", Proof::Judged), ("Nobody wants this", check("false")), ("It has text", check("test -s a.txt"))];
    let r = R::new(&goals, &parts, Budget::default());
    let ids = r.ids();
    r.task().drop_goal(NodeId(ids[1]), "").unwrap();
    let model = Does::new(|_, n| Ok(if n == 0 { write("a.txt", "one\ntwo\n") } else { says("Done.") }));
    let judge = yes();
    let end = r.work(model.clone(), judge.clone()).await;
    assert_eq!((end.task.state, end.task.used.rounds, judge.count()), (TaskState::Done, 1, 1), "{end}");
    let asked = judge.asked.lock().unwrap()[0].clone();
    assert!(!asked.text.contains("Nobody wants this") && !asked.text.contains("It is dropped"), "{}", asked.text);
    // One that changes something each time it runs can't stand beside the others for ever, but the work has an end.
    let parts = [part(0, "a", check("date +%N >> log.txt")), part(0, "b", check("date +%N >> log.txt"))];
    let r = R::new(&[("Write it", Proof::Judged)], &parts, small(6, 2_000_000, 600));
    let end = r.work(done(), yes()).await;
    assert!(end.task.state.has_ended(), "{end}");
}

// 17. Another program takes the task over while the other agent of the first one judges.
#[tokio::test(flavor = "multi_thread")]
async fn two_programs_on_one_task_do_not_both_close_it_and_their_tokens_add_up() {
    let r = R::plain();
    let (place, id, taken) = (r.place.clone(), r.id, Arc::new(Mutex::new(None)));
    let puts = taken.clone();
    let judge = Judges::replies(move |a| {
        // The line of the first is gone for a moment.
        let goals = open(&place);
        for _ in 0..50 {
            cut_holders(&place);
            let Ok(Some(task)) = goals.task(id, "user") else { continue };
            drop(open(&place));
            if task.view().info().unwrap().state == TaskState::Paused {
                task.go_on().unwrap();
                *puts.lock().unwrap() = goals.start_next(1).unwrap().map(|run| (goals.clone(), run));
                break;
            }
        }
        Ok(took(1_000, 50, says(&a.answer(&[], true))))
    });
    let mode = r.mode();
    let mut agent = r.session(&mode, done(), judge).await;
    let first = tokio::time::timeout(Duration::from_secs(60), mode.work(&mut agent, &mut |_| {})).await.expect("it hangs");
    let (goals, run) = taken.lock().unwrap().take().expect("the second program did not get it");
    if let Ok(first) = &first {
        assert!(first.task.state != TaskState::Done, "it isn't theirs any more: {first}");
    }
    drop((agent, mode));
    let r = R { goals, ..r };
    let mode = r.goals.mode(run).unwrap();
    let judge = yes();
    let mut agent = r.session(&mode, done(), judge.clone()).await;
    let end = tokio::time::timeout(Duration::from_secs(60), mode.work(&mut agent, &mut |_| {})).await.expect("it hangs").unwrap();
    assert_eq!((end.task.state, end.task.used.rounds), (TaskState::Done, 2), "{first:?} {end}");
    assert!(end.task.used.tokens >= 2 * 110 + 2 * 1_050, "{end}");
}

// 18. The program dies again and again while the other agent judges. The budget holds over all of them.
#[tokio::test(flavor = "multi_thread")]
async fn crashes_in_the_judgement_never_make_the_budget_larger() {
    let budget = small(30, 60_000, 600);
    let r = R::new(&[("Make it", Proof::Judged)], &[], budget);
    let real = Arc::new(AtomicUsize::new(0));
    let mut crashes = 0;
    while crashes < 20 {
        let model = Does::new(|_, _| Ok(took(1_000, 100, says("Done."))));
        let judge = Slow::new(yes(), Duration::from_secs(60));
        let mode = r.mode();
        let mut agent = r.session(&mode, model.clone(), judge.clone()).await;
        let mut deaf = |_: &str| {};
        let ended = {
            let work = mode.work(&mut agent, &mut deaf);
            tokio::pin!(work);
            loop {
                if judge.began.load(SeqCst) > 0 {
                    break None;
                }
                tokio::select! { r = &mut work => break Some(r.unwrap()), () = tokio::time::sleep(Duration::from_millis(1)) => {} }
            }
        };
        real.fetch_add(1_100 * model.count(), SeqCst);
        if let Some(end) = ended {
            assert_eq!(end.task.state, TaskState::OutOfBudget, "{end}");
            assert!(end.task.used.tokens <= budget.tokens + wrap_up_tokens(&budget), "{end}");
            assert!(end.task.used.tokens as usize >= real.load(SeqCst), "{end}");
            assert!(crashes >= 2, "{end}");
            return;
        }
        crashes += 1;
        drop((agent, mode));
        goes_on(&r);
    }
    panic!("it never ran out: {}", r.report());
}

// 19. The line is cut in the wrap-up, with the answer to a save lost.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_answer_in_the_wrap_up_brings_no_second_one() {
    let (_own, between, r) = broken("goals-attack-wrap", &[("Make it", Proof::Judged)], &[], small(1, 2_000_000, 600));
    let swallow = between.swallow.clone();
    let model = Does::new(move |_, n| {
        if n == 1 {
            *swallow.lock().unwrap() = Some(COMMIT);
        }
        Ok(took(1_000, 10, says("Not yet.")))
    });
    let judge = Judges::replies(|a| Ok(took(2_000, 20, says(&a.answer(&[(a.ids[0], "More")], false)))));
    let end = r.work(model.clone(), judge).await;
    assert_eq!((end.task.state, model.count(), end.task.used.tokens), (TaskState::OutOfBudget, 2, 2 * 1_010 + 2_020), "{end}");
    let ends = count(&r.place, "SELECT count(*) FROM goal_events WHERE what = 'budget' OR (node IS NULL AND what LIKE '%budget%')");
    assert_eq!(ends, 1, "it ended once");
}

// 20. Less budget while it judges, far below what is used.
#[tokio::test(flavor = "multi_thread")]
async fn less_budget_while_it_judges_ends_the_work_without_more_requests() {
    let r = R::plain();
    let theirs = r.task();
    let judge = Judges::replies(move |a| {
        theirs.set_budget(&small(30, 100, 7200)).unwrap();
        Ok(took(1_000, 50, says(&a.answer(&[(a.ids[0], "More")], false))))
    });
    let model = done();
    let end = r.work(model.clone(), judge.clone()).await;
    assert_eq!((end.task.state, judge.count(), end.task.used.rounds), (TaskState::OutOfBudget, 1, 1), "{end}");
    assert!(model.count() <= 2 && end.task.used.tokens <= 1_050 + 220, "{end}");
}

// 21. The budget has no room for the judgement, though the agent changed nothing in this program. The user hears that nobody looked.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_that_nobody_could_judge_for_lack_of_room_is_not_called_looked_at() {
    let r = R::new(&[("Make it", Proof::Judged)], &[], small(30, 30_000, 600));
    let model = Does::new(|_, _| Ok(took(21_500, 100, says("Done."))));
    let judge = yes();
    let end = r.work(model, judge.clone()).await;
    assert_eq!((end.task.state, judge.count()), (TaskState::OutOfBudget, 0), "{end}");
    println!("told: {:?}", r.told.lock().unwrap());
    assert!(end.to_string().contains("may be reached already"), "nothing says that nobody looked: {end}");
}
