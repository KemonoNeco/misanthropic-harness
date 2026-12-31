//! The log of who was chosen for each item of a goal, with whom else it could have been and how it ended.
#![cfg(unix)]

mod common;
#[path = "common/crew.rs"]
mod crew;
#[path = "common/working.rs"]
mod working;
use crew::*;
use misan_harness::choices::Why;
use misan_harness::guard::Answer;
use misan_harness::model::*;
use misan_plugin_goals::*;
use misan_testkit::says;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use working::*;

fn yes() -> Arc<User> {
    User::new(Answer::Yes)
}

fn elsewhere(name: &str, model: Arc<dyn Model>) -> Hand {
    Hand { local: false, service: Some(format!("{name}.example")), price: Some([1, 2, 3]), ..Hand::local(name, model) }
}

/// Hands in at once.
fn quick() -> Arc<Does> {
    Does::new(|r, _| Ok(match replies(r) { 0 => hand_in("made it"), _ => says("ok") }))
}

fn by_chance(c: Crew) -> Crew {
    Crew { picks: Crew::new(c.make.clone(), c.planner.clone(), vec![]).picks, ..c }
}

#[tokio::test(flavor = "multi_thread")]
async fn each_choice_says_who_could_have_had_it_with_what_chance_and_how_it_ended() {
    let t = T::new(&[("Make it", check("true"))], Budget::default()).with_log();
    let c = t.crew(Does::new(plans(&["SECRET-TEXT one", "two"])), quick(), yes());
    let workers = vec![Hand::local("Here", quick()), elsewhere("There", quick()), elsewhere("Other", quick())];
    let r = t.engine(by_chance(Crew { workers, ..c })).work().await.unwrap();
    assert_eq!(r.items, (2, 2), "{r}");
    let all = t.noted();
    assert_eq!(all.len(), 2, "{all:#?}");
    for n in &all {
        assert_eq!((n.nth, &*n.why, n.could.len(), n.others.len()), (1, Why::Chance.name(), 3, 0), "{n:?}");
        assert!((n.chance - 1.0 / 3.0).abs() < 1e-9 && (n.could.iter().map(|c| c.chance).sum::<f64>() - 1.0).abs() < 1e-9, "{n:?}");
        let there = n.could.iter().find(|c| c.name == "There").unwrap();
        assert_eq!((there.model.local, there.model.service.as_deref(), there.price), (false, Some("There.example"), Some([1, 2, 3])));
        assert_eq!((&n.known["goes_on"], &n.known["turned_down"], &n.known["at_work"]), (&json!(false), &json!(0), &json!(0)), "{}", n.known);
        let (_, after) = n.after.as_ref().expect("it ended");
        assert_eq!(after.ended, "done");
        // The session and the model that really answered lead to all else.
        assert!(after.session.is_some() && after.answered.is_some() && after.tokens.is_some(), "{after:?}");
        assert_eq!(n.verdict, None);
        // Only where the text is can it be read.
        assert!(!format!("{n:?}").contains("SECRET-TEXT"), "{n:?}");
    }
    assert_eq!(all.iter().map(|n| &*n.about).collect::<Vec<_>>(), ["item 2", "item 3"]);

    t.goals.delete(t.id).unwrap();
    assert!(t.noted().is_empty());
}

/// Who could not have it stands there with the reason, and one that can't be asked is not lost.
#[tokio::test(flavor = "multi_thread")]
async fn who_could_not_have_an_item_stands_there_with_the_reason() {
    let t = T::new(&[("Make it", check("test -f made"))], Budget::default()).with_log();
    let out = Does::new(|_, _| Err(ModelError::new(ErrorKind::Auth, "Wrong key.")));
    let makes = Does::new(|r, _| Ok(match replies(r) { 0 => bash("touch made"), 1 => hand_in("made it"), _ => says("ok") }));
    let c = t.crew(Does::new(plans(&["make it"])), quick(), yes());
    let workers = vec![Hand::local("Broken", out), Hand::local("Works", makes)];
    let r = t.engine(Crew { workers, ..c }).work().await.unwrap();
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    let all = t.noted();
    let ended: Vec<_> = all.iter().map(|n| (&*n.chosen, n.nth, &*n.after.as_ref().unwrap().1.ended)).collect();
    assert_eq!(ended, [("Broken", 1, "can't be asked"), ("Works", 2, "done")]);
    let others: Vec<_> = all[1].others.iter().map(|o| (&*o.name, &*o.why)).collect();
    assert_eq!((others, &*all[1].why, all[1].chance), (vec![("Broken", "can't be asked")], "only", 1.0));
}

/// If one that may not have the item was drawn first, the other would seem to have had half a chance only.
#[tokio::test(flavor = "multi_thread")]
async fn one_that_may_not_have_an_item_takes_no_chance_from_the_others() {
    // Whichever place chance picks.
    for place in 0..3 {
        let t = T::new(&[("Make it", check("true"))], Budget::default()).with_log();
        let c = t.crew(Does::new(plans(&["make it"])), quick(), yes());
        let may_not = |name: &str| Hand { prepare: Arc::new(|_, _| Err("not this one".into())), ..Hand::local(name, quick()) };
        let workers = vec![may_not("First"), Hand::local("May", quick()), elsewhere("Too", quick()), may_not("Last")];
        let r = t.engine(Crew { workers, picks: Arc::new(move |n| place.min(n - 1)), ..c }).work().await.unwrap();
        assert_eq!(r.items, (1, 1), "{r}");
        let all = t.noted();
        assert_eq!(all.len(), 1, "{all:#?}");
        let could: Vec<_> = all[0].could.iter().map(|c| (&*c.name, c.chance)).collect();
        let others: Vec<_> = all[0].others.iter().map(|o| (&*o.name, &*o.why)).collect();
        assert_eq!((could, others), (vec![("May", 0.5), ("Too", 0.5)], vec![("First", "may not"), ("Last", "may not")]));
        assert_eq!((&*all[0].chosen, all[0].chance), (["May", "Too", "Too"][place], 0.5));
    }
}

/// Without the turns of before, each still gets about its share.
#[tokio::test(flavor = "multi_thread")]
async fn chance_gives_each_worker_its_share() {
    let t = T::new(&[("Make it", check("true"))], Budget::default());
    let c = by_chance(t.crew(quick(), quick(), yes()));
    let mut got = BTreeMap::new();
    (0..3_000).for_each(|_| *got.entry((c.picks)(3)).or_insert(0) += 1);
    // Outside of this once in more than a billion runs.
    assert!(got.len() == 3 && got.values().all(|n| (800..1_200).contains(n)), "{got:?}");
    assert_eq!((c.picks)(1), 0);
    tokio::time::sleep(Duration::ZERO).await;
}
