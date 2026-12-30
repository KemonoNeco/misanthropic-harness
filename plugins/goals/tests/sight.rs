//! What a session hears of a task that it may not see all of: nothing from where it may not look, and that something is missing.
#![cfg(unix)]

mod common;
#[path = "common/crew.rs"]
mod crew;
#[path = "common/sessions.rs"]
mod sessions;
#[path = "common/working.rs"]
mod working;
use common::*;
use crew::*;
use misan_harness::guard::Answer;
use futures::future::BoxFuture;
use misan_harness::model::*;
use misan_plugin_goals::*;
use misan_testkit::says;
use serde_json::json;
use sessions::{cloud, Sessions};
use std::path::PathBuf;
use std::sync::Arc;
use working::*;

fn private(text: &str) -> Words {
    Words { text: text.into(), from_others: true, folders: vec!["/private".into()] }
}

/// A task with a goal that has two criteria, and sessions with a model elsewhere.
struct Work {
    _dir: tempfile::TempDir,
    goals: Goals,
    id: TaskId,
    all: Sessions,
    _running: Running,
}

impl Work {
    fn new() -> Work {
        let ((dir, place), all) = (place(), Sessions::new());
        let goals = open(&place);
        let part = |text: &str| (0, Criterion { text: text.into(), proof: Proof::Look });
        let task = NewTask { project: all.project().to_str().unwrap().into(), goals: vec![("All tests pass".into(), Proof::Look)], criteria: vec![part("PART-ONE"), part("PART-TWO")], ..new("The task") };
        let id = goals.add(&task).unwrap();
        let running = goals.start_next(1).unwrap().unwrap();
        Work { _dir: dir, goals, id, all, _running: running }
    }
    fn task(&self) -> Task {
        self.goals.task(self.id, "user").unwrap().unwrap()
    }
    fn aims(&self) -> Vec<Node> {
        self.task().view().graph().unwrap().nodes.into_iter().filter(|n| n.kind.is_aim()).collect()
    }
    async fn call(&self, tool: &str, input: serde_json::Value) -> (String, bool) {
        self.all.call(&self.goals.tools(self.id, Role::Planner, cloud()).unwrap(), tool, input).await
    }
    async fn overview(&self) -> String {
        self.call("GoalLook", json!({})).await.0
    }
    /// The reason of an open goal or criterion, as a fact gives it that is withdrawn.
    fn opens(&self, aim: NodeId, why: &str) {
        let fact = self.task().add(&NewNode { links: vec![(What::Supports, aim)], ..node(why, Kind::Fact, "It is so") }).unwrap();
        self.task().looked(aim, true, "").unwrap();
        self.task().set(fact, State::Withdrawn, private(why)).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_reason_of_a_goal_or_a_criterion_can_be_private_but_never_the_words_of_the_user() {
    let w = Work::new();
    let aims = w.aims();
    w.opens(aims[1].id, "SECRET-CRITERION");
    let text = w.overview().await;
    assert!(!text.contains("SECRET") && text.contains("All tests pass") && text.contains("PART-ONE") && text.contains("PART-TWO"), "{text}");
    assert!(text.contains("PART-ONE (proof: the user looks at it)\n    Why: [in a text from folders that you may not see]"), "{text}");
    // All three had been proven, and the goal is open again with them.
    w.task().looked(aims[2].id, true, "").unwrap();
    let one = w.call("GoalLook", json!({"id": aims[1].id.0})).await.0;
    assert!(!one.contains("SECRET") && one.contains("PART-ONE") && one.contains("may not see"), "{one}");
    let goal = w.aims()[0].clone();
    assert!(goal.state == State::Open, "{goal:?}");
    // A model on this computer sees it, and its text counts as by others then.
    let here = w.goals.tools(w.id, Role::Planner, sessions::local()).unwrap().overview().unwrap();
    assert!(here.text.contains("SECRET-CRITERION") && here.from_others && here.folders.contains(&PathBuf::from("/private")), "{here:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_map_holds_back_is_neither_named_nor_told_apart_from_what_is_not_there() {
    let w = Work::new();
    let task = w.task();
    let page = |name: &str, from: Option<&str>| {
        let ties = from.map(|f| (Tie::FoundBy, "page".into(), f.into())).into_iter().collect();
        Lead { thing: Pointer { what: "page".into(), name: name.into(), sum: None }, ties, outside: false }
    };
    let hidden = task.add(&NewNode { from_others: true, folders: vec!["/private".into()], ..node("h", Kind::Fact, "Hidden") }).unwrap();
    let shown = task.add(&node("s", Kind::Fact, "Shown")).unwrap();
    task.finds(hidden, &[page("SECRET-page", None)]).unwrap();
    task.finds(shown, &[page("open-page", Some("SECRET-page")), page("next-page", Some("open-page"))]).unwrap();
    let text = w.overview().await;
    assert!(text.contains("- page open-page\n") && text.contains("- page next-page (found by open-page)") && !text.contains("SECRET"), "{text}");
    let about = |name: &str| json!({"action": "item", "text": "Look at it", "about": [name], "goal": w.aims()[0].id.0});
    let (held, none) = (w.call("GoalPlan", about("SECRET-page")).await, w.call("GoalPlan", about("no-page")).await);
    assert!(held.1 && held.0.replace("SECRET-page", "x") == none.0.replace("no-page", "x"), "{held:?} {none:?}");
    assert!(!w.call("GoalPlan", about("open-page")).await.1);
}

/// One that says where it runs.
struct At(Arc<Judges>, bool);

impl Model for At {
    fn name(&self) -> &str {
        "at"
    }
    fn is_local(&self) -> bool {
        self.1
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        self.0.reply(r, heard)
    }
}

/// What a check printed, whether the judge is on this computer or not.
#[tokio::test(flavor = "multi_thread")]
async fn a_judge_elsewhere_gets_no_output_of_a_check_from_where_it_may_not_look() {
    for local in [true, false] {
        let t = T::new(&[("Make it", check("test -f made && cat ../secret/a.txt"))], Budget::default());
        std::fs::create_dir(t.dir.path().join("secret")).unwrap();
        std::fs::write(t.dir.path().join("secret/a.txt"), "SECRET-OUTPUT").unwrap();
        let worker = Does::new(|r, _| Ok(match replies(r) {
            0 => bash("touch made"),
            1 => hand_in("made"),
            _ => says("ok"),
        }));
        let judge = Judges::agrees();
        let model = Arc::new(At(judge.clone(), local));
        let hand = Hand { local, service: (!local).then(|| "Cloud".into()), ..Hand::local("Judge", model) };
        let c = t.crew(Does::new(plans(&["make it"])), worker, User::new(Answer::Yes));
        let r = t.engine(Crew { judge: Some(hand), ..c }).work().await.unwrap();
        assert_eq!(r.task.state, TaskState::Done, "{r}");
        let asked = judge.asked.lock().unwrap();
        assert_eq!(asked[0].text.contains("SECRET-OUTPUT"), local, "{}", asked[0].text);
        assert_eq!(asked[0].text.contains("What it printed rests on folders that you may not see"), !local, "{}", asked[0].text);
    }
}

/// The planner can say something for the goal, or for an item before it gives that another text.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_hears_the_hints_for_the_goal_and_for_the_item_as_it_was() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let (task, goal) = (t.task(), t.nodes(Kind::Goal)[0].id);
    let of = vec![(What::PartOf, goal)];
    let old = task.add(&NewNode { links: of.clone(), ..node("a", Kind::Item, "Old words") }).unwrap();
    let other = task.add(&NewNode { links: of, ..node("b", Kind::Item, "Another item") }).unwrap();
    for (text, to) in [("HINT-GOAL", goal), ("HINT-OLD", old), ("HINT-OTHER", other)] {
        task.add(&NewNode { links: vec![(What::About, to)], ..node(text, Kind::Hint, text) }).unwrap();
    }
    task.replace(old, &node("c", Kind::Item, "New words"), Words { text: "clearer".into(), from_others: false, folders: vec![] }).unwrap();
    let told = Arc::new(std::sync::Mutex::new(vec![]));
    let to = told.clone();
    let worker = Does::new(move |r, _| Ok(match replies(r) {
        0 => {
            to.lock().unwrap().push(all(r));
            bash("touch made")
        }
        1 => hand_in("made"),
        _ => says("ok"),
    }));
    let r = t.work(Does::new(|_, _| Ok(says("All is planned."))), worker).await;
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    let told = told.lock().unwrap();
    let of = |words: &str| told.iter().find(|t| t.contains(words)).unwrap_or_else(|| panic!("{words} {told:?}"));
    let new = of("New words");
    assert!(new.contains("HINT-GOAL") && new.contains("HINT-OLD") && !new.contains("HINT-OTHER"), "{new}");
    let another = of("Another item");
    assert!(another.contains("HINT-GOAL") && another.contains("HINT-OTHER") && !another.contains("HINT-OLD"), "{another}");
}

/// The look at the proofs repeats what the planner said without asking a model, so it costs nothing. What the judge says of it is from there too.
#[tokio::test(flavor = "multi_thread")]
async fn the_look_at_the_proofs_costs_nothing_and_the_judge_knows_where_the_words_of_the_planner_are_from() {
    let t = T::new(&[("Make it", Proof::Judged)], Budget::default());
    let file = t.dir.path().join("elsewhere/a.txt");
    std::fs::create_dir(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "text").unwrap();
    let from = file.parent().unwrap().canonicalize().unwrap();
    let planner = Does::new(move |r, _| Ok(took(100, 10, match replies(r) {
        0 => one("Read", json!({"file_path": file})),
        _ => says(&format!("I read it. {}", "word ".repeat(2_000))),
    })));
    let judge = Judges::replies(|a| Ok(took(1_000, 10, says(&a.answer(&[], false)))));
    let c = t.crew(planner.clone(), Does::new(|_, _| Ok(took(1, 1, says("ok")))), User::new(Answer::Yes));
    let r = t.engine(Crew { judge: Some(Hand::local("Judge", judge.clone())), ..c }).work().await.unwrap();
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    assert_eq!(r.task.used.tokens, planner.took.load(std::sync::atomic::Ordering::SeqCst) + 1_010 * judge.count() as u64, "{r}");
    let tries = t.task().view().tries(r.goals[0].id).unwrap();
    assert!(tries.iter().any(|t| t.by == Looks::Judge && t.folders.contains(&from)), "{tries:?}");
}

/// A page without room for it still says that there is more.
#[test]
fn a_full_page_still_counts_the_items_of_others_and_a_proven_criterion_stands_somewhere() {
    let w = Work::new();
    let (task, aims) = (w.task(), w.aims());
    let own = task.add(&NewNode { links: vec![(What::PartOf, aims[0].id)], ..node("own", Kind::Item, "Mine") }).unwrap();
    for i in 0..150 {
        task.add(&node(&format!("h{i}"), Kind::Hint, &format!("{i} {}", "long ".repeat(190)))).unwrap();
    }
    task.add(&NewNode { links: vec![(What::PartOf, aims[0].id)], ..node("x", Kind::Item, "Theirs") }).unwrap();
    let claim = Arc::new(task.worker("w").unwrap().take(LONG, &[]).unwrap().unwrap());
    assert_eq!(claim.item(), own);
    let small = Arc::new(sessions::About { window: Some(1_000), local: true });
    let text = w.goals.tools(w.id, Role::Worker(own), small).unwrap().holds(claim).overview().unwrap().text;
    assert!(text.contains("1 other items, which are for others"), "{text}");

    for a in aims.iter().rev() {
        task.looked(a.id, true, "").unwrap();
    }
    let big = Arc::new(sessions::About { window: Some(1_000_000), local: true });
    let text = w.goals.tools(w.id, Role::Planner, big).unwrap().overview().unwrap().text;
    assert_eq!(text.matches("PART-ONE").count(), 1, "{text}");
}
