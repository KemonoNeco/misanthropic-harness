//! Attacks on the rule that nothing is proven while an item came to no end.
#![cfg(unix)]

mod common;
#[path = "common/crew.rs"]
mod crew;
#[path = "common/working.rs"]
mod working;
use common::*;
use crew::*;
use misan_harness::guard::Answer;
use misan_plugin_goals::*;
use misan_testkit::says;
use working::*;

fn ended(t: &T, r: &Report) {
    let items = t.nodes(Kind::Item);
    assert!(items.iter().any(|n| n.state == State::Blocked), "the attack did not come about: {items:?}");
    assert_ne!(r.task.state, TaskState::Done, "it closed with an item that is blocked: {r}");
}

/// Two words of the planner are enough to get around it.
#[tokio::test(flavor = "multi_thread")]
async fn a_planner_that_says_it_needs_the_user_closes_no_goal_with_a_blocked_item() {
    let t = T::new(&[("Make it", check("true"))], Budget::default());
    let planner = Does::new(|_, n| Ok(if n == 0 { item("Write mul.sh") } else { says("NEEDS THE USER: nothing really") }));
    let r = t.work(planner, Does::new(|_, _| Ok(says("There is no time for that.")))).await;
    ended(&t, &r);
}

/// The last round is the one of the item.
#[tokio::test(flavor = "multi_thread")]
async fn the_last_round_closes_no_goal_with_a_blocked_item() {
    let t = T::new(&[("Make it", check("true"))], small(2, 2_000_000, 600));
    let r = t.work(Does::new(plans(&["Write mul.sh"])), Does::new(|_, _| Ok(says("There is no time for that.")))).await;
    ended(&t, &r);
}

/// It comes to an end, and soon, though planner says this and that in turn.
#[tokio::test(flavor = "multi_thread")]
async fn a_planner_that_changes_its_mind_does_not_burn_all_rounds() {
    let t = T::new(&[("Make it", check("false"))], small(60, 2_000_000, 600));
    let planner = Does::new(|_, n| Ok(match n { 0 => item("Write mul.sh"), n if n % 2 == 0 => says("NEEDS THE USER: help"), _ => says("All is planned.") }));
    let c = Crew { judge: Some(Hand::local("Judge", Judges::says(|a| a.answer(&[], false)))), ..t.crew(planner.clone(), Does::new(|_, _| Ok(says("No."))), User::new(Answer::Yes)) };
    let r = t.engine(c).work().await.unwrap();
    assert!(r.task.used.rounds < 20 && r.task.state != TaskState::OutOfBudget, "{r}");
}
