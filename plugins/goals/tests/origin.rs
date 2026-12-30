//! Where the texts of a task come from, for whoever shows them to a model or a service elsewhere.
#![cfg(unix)]

mod common;
#[path = "common/crew.rs"]
mod crew;
#[path = "common/working.rs"]
mod working;
use common::*;
use crew::*;
use misan_harness::guard::Answer;
use misan_harness::model::*;
use misan_plugin_goals::*;
use misan_testkit::says;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use working::*;

/// A reason that comes from nobody knows where must not look as if it came from where the node does.
#[test]
fn a_text_by_others_from_an_unknown_place_counts_as_from_anywhere() {
    let t = T::new(&[("Make it", Proof::Judged)], Budget::default());
    let (task, goal, here) = (t.task(), t.nodes(Kind::Goal)[0].id, vec![t.project()]);
    let fact = task.add(&NewNode { folders: here.clone(), links: vec![(What::Supports, goal)], ..node("f", Kind::Fact, "It is so") }).unwrap();
    task.looked(goal, true, "").unwrap();
    task.set(fact, State::Withdrawn, Words { text: "MARKER".into(), from_others: true, folders: vec![] }).unwrap();
    let anywhere = |n: &Node| n.why.contains("MARKER") && n.from_others && n.folders.contains(&PathBuf::from("/"));
    assert!(anywhere(&t.nodes(Kind::Fact)[0]) && anywhere(&t.nodes(Kind::Goal)[0]), "{:?}", t.nodes(Kind::Goal));
    let item = task.add(&NewNode { from_others: true, ..node("i", Kind::Item, "Do it") }).unwrap();
    assert_eq!(task.view().node(item).unwrap().unwrap().folders, [Path::new("/")]);
    // The user and the program need to say nothing.
    let own = task.add(&node("o", Kind::Item, "Do this")).unwrap();
    assert!(task.view().node(own).unwrap().unwrap().folders.is_empty());
}

/// What a worker read, and what the judge read for itself, can be in the reason and in what was said last.
#[tokio::test(flavor = "multi_thread")]
async fn the_words_about_a_whole_task_come_from_all_that_its_agents_read() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default());
    let at = |name: &str| {
        let dir = t.dir.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "text").unwrap();
        dir.canonicalize().unwrap()
    };
    let (of_worker, of_judge) = (at("worker"), at("judge"));
    let file = of_worker.join("a.txt");
    let worker = Does::new(move |r, _| Ok(match replies(r) {
        0 => one("Read", json!({"file_path": file})),
        1 => bash("touch made"),
        2 => hand_in("made"),
        _ => says("ok"),
    }));
    let file = of_judge.join("a.txt");
    let judge = Does::new(move |r, _| Ok(if replies(r) == 0 {
        one("Read", json!({"file_path": file}))
    } else {
        let told = all(r);
        let form = told.split("with this code:\n").nth(1).unwrap().lines().next().unwrap();
        says(&form.replace("\"yes\" or \"no\"", "\"yes\"").replace("\"met\" or \"not met\"", "\"met\""))
    }));
    let c = t.crew(Does::new(plans(&["make it"])), worker, User::new(Answer::Yes));
    let r = t.engine(Crew { judge: Some(Hand::local("Judge", judge as Arc<dyn Model>)), ..c }).work().await.unwrap();
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    let view = t.goals.earlier(t.id).unwrap().unwrap();
    let from = view.origin().unwrap();
    let project = t.project().canonicalize().unwrap();
    for f in [&of_worker, &of_judge, &project] {
        assert!(from.folders.contains(f), "{f:?} of {from:?}");
    }
    assert!(!from.from_others, "{from:?}");
    // The words of the judge can only have what that session had to do with.
    let tries = view.tries(r.goals[0].id).unwrap();
    let judged = tries.iter().find(|t| t.by == Looks::Judge).unwrap();
    assert!(judged.folders.contains(&of_judge) && !judged.folders.contains(&of_worker), "{judged:?}");

    // A later task that reads this one can say all that stands there.
    let project = project.to_str().unwrap().to_string();
    let later = t.goals.add(&NewTask { by: "later".into(), project, reads: vec![t.id], goals: vec![("x".into(), Proof::Judged)], ..new("Later") }).unwrap();
    assert!(t.goals.earlier(later).unwrap().unwrap().origin().unwrap().folders.contains(&of_judge));
}
