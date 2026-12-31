//! What the user says of replies, and the replies in which a model refused.

mod common;
#[path = "common/stores.rs"]
mod stores;
#[path = "common/history.rs"]
mod history;
use common::*;
use history::*;
use misan_harness::agent::{Agent, Ended};
use misan_harness::feedback::{About, How};
use misan_harness::model::*;
use misan_harness::place;
use misan_harness::session;
use std::time::{Duration, SystemTime};

/// Waits until all is in the store.
async fn saved(a: &Agent) {
    for _ in 0..200 {
        if a.is_saved() == Some(true) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("it is not saved");
}

fn stopped(text: &str) -> Result<Reply, ModelError> {
    Ok(Reply { text: text.into(), stop: Stop::Refused("policy".into()), ..Reply::default() })
}

#[tokio::test]
async fn the_newest_word_about_a_reply_counts() {
    let p = place();
    let store = p.store();
    let mut a = session::start(p.config(vec![says("First answer"), says("Second answer")])).await.unwrap();
    a.say("one", &mut |_| {}).await.unwrap();
    saved(&a).await;
    let id = p.ids().remove(0);
    let say = |good: bool, typed: &str| store.feedback_command(&id, good, if good { "/good" } else { "/bad" }, typed);
    assert_eq!(say(false, "style: too long").unwrap(), "Noted as bad (style): \"First answer\"");
    a.say("two", &mut |_| {}).await.unwrap();
    saved(&a).await;
    assert_eq!(say(true, "style counts, and it was clear").unwrap(), "Noted as good: \"Second answer\"");
    let all = store.feedback(Some(&id)).unwrap();
    let is: Vec<_> = all.iter().map(|f| (f.good, f.about, f.why.as_deref())).collect();
    assert_eq!(is, [(false, Some(About::Style), Some("too long")), (true, None, Some("style counts, and it was clear"))]);
    assert_eq!(store.feedback(None).unwrap(), all);
    // They change their mind, and then take it back.
    say(false, "it was wrong").unwrap();
    let last = store.feedback(Some(&id)).unwrap().pop().unwrap();
    assert!((last.good, last.about, last.why.as_deref()) == (false, None, Some("it was wrong")) && last.reply == all[1].reply);
    assert!(say(false, "undo").unwrap().starts_with("I no longer") && say(false, "undo").unwrap().starts_with("Nothing was noted"));
    assert_eq!(store.feedback(None).unwrap().len(), 1);
    // It goes with the session.
    drop(a);
    store.delete(&id).unwrap();
    assert_eq!(stores::ask(&p.folder, "SELECT count(*)::text FROM misan.feedback"), "0");
    nowhere_in(&p.folder, "too long");
    assert!(say(true, "").unwrap_err().contains("no answer"));
}

#[tokio::test]
async fn a_key_in_a_reason_is_not_kept() {
    let p = place();
    drop(p.does(vec![], |_| {}).await);
    let key = format!("ghp_{}", "a1B2".repeat(9));
    p.store().feedback_command(&p.ids()[0], false, "/bad", &format!("content it wrote {key}")).unwrap();
    let why = p.store().feedback(None).unwrap().remove(0).why.unwrap();
    assert!(why.starts_with("it wrote") && !why.contains("a1B2"), "{why}");
}

/// A thumb on a message in Discord names no session, so the reply is found by its text, its place and its time.
#[tokio::test]
async fn a_sign_on_a_posted_message_finds_its_reply() {
    let p = place();
    let store = p.store();
    let long = format!("Here it is:\n\n{}", "A **long** line with many words in it.\n".repeat(80));
    for (at, replies) in [("discord:1", vec![says("Yes."), says(&long), says("Yes.")]), ("discord:2", vec![says("Elsewhere")])] {
        let n = replies.len();
        let mut c = p.config(replies);
        c.place = Some(place::Place::private(at));
        let mut a = session::start(c).await.unwrap();
        for _ in 0..n {
            a.say("go on", &mut |_| {}).await.unwrap();
        }
        saved(&a).await;
    }
    let now = SystemTime::now();
    let rate = |text: &str, good, was| store.rate_posted("discord:1", None, text, now, good, was).unwrap();
    assert!(!rate("Elsewhere", Some(true), true) && !rate("I never said that", Some(true), true));
    assert!(!store.rate_posted("discord:1", None, "Yes.", now - Duration::from_secs(3600), Some(true), true).unwrap(), "that was before it");
    // A part of it, as Discord shows it.
    assert!(rate(&"A long line with many words in it.\n".repeat(20), Some(true), true));
    // Of two that are the same, the last one before the message.
    assert!(rate("Yes.", Some(false), false));
    let all = store.feedback(None).unwrap();
    assert_eq!(all.iter().map(|f| f.good).collect::<Vec<_>>(), [true, false]);
    assert!(all[0].reply < all[1].reply);
    // A sign taken back leaves nothing.
    assert!(rate("Yes.", None, false));
    assert_eq!(store.feedback(None).unwrap().len(), 1);
    // What they typed about it stays, whatever they do with the same sign.
    store.feedback_command(&all[1].session, false, "/bad", "style too short").unwrap();
    assert!(rate("Yes.", Some(false), false) && rate("Yes.", None, true));
    assert_eq!(store.feedback(None).unwrap()[1].about, Some(About::Style));
    assert!(rate("Yes.", None, false));
    assert_eq!(store.feedback(None).unwrap()[1].why.as_deref(), Some("too short"));
}

/// A few words are often in another answer too.
#[tokio::test]
async fn a_sign_on_a_few_words_goes_to_the_answer_that_is_just_those() {
    let p = place();
    let mut c = p.config(vec![says("Done."), says("I abandoned the second file. It is not done.")]);
    c.place = Some(place::Place::private("discord:1"));
    let mut a = session::start(c).await.unwrap();
    a.say("one", &mut |_| {}).await.unwrap();
    a.say("two", &mut |_| {}).await.unwrap();
    saved(&a).await;
    let store = p.store();
    let rate = |text: &str| store.rate_posted("discord:1", None, text, SystemTime::now(), Some(true), true).unwrap();
    assert!(rate("Done.") && !rate("second file") && !rate("not done."));
    let first = store.feedback(None).unwrap().remove(0).reply;
    assert!(rate("I abandoned the second file. It is not done."));
    assert!(store.feedback(None).unwrap()[1].reply > first);
}

/// What the user sees last is that the service stopped it, so that is what they mean.
#[tokio::test]
async fn a_word_after_a_refusal_of_the_service_is_about_that_one() {
    for (text, shown) in [("I will not", "\"I will not\""), ("", "the answer that the service refused")] {
        let p = place();
        let store = p.store();
        let mut a = session::start(p.config(vec![says("The capital of France is Paris."), stopped(text)])).await.unwrap();
        a.say("one", &mut |_| {}).await.unwrap();
        assert_eq!(a.say("two", &mut |_| {}).await.unwrap(), Ended::Refused("policy".into()));
        saved(&a).await;
        let id = p.ids().remove(0);
        assert_eq!(store.feedback_command(&id, false, "/bad", "refused").unwrap(), format!("Noted as bad (refused): {shown}"));
        let all = store.refusals(&id).unwrap();
        assert_eq!(all.iter().map(|r| (&r.how, r.text.as_str())).collect::<Vec<_>>(), [(&How::Service("policy".into()), text)]);
        assert_eq!(store.feedback(None).unwrap()[0].reply, all[0].event);
        assert!(store.feedback_command(&id, false, "/bad", "undo").unwrap().contains(shown));
    }
}

#[tokio::test]
async fn refusals_are_kept_and_found_however_they_are_said() {
    let p = place();
    let store = p.store();
    let replies = vec![stopped("I will not"), says("Then I do it"), says("I'm sorry, but I can't help with that."), says("No."), stopped("walnut again"), says("fine")];
    let mut a = session::start(p.config(replies)).await.unwrap();
    assert_eq!(a.say("the task", &mut |_| {}).await.unwrap(), Ended::Refused("policy".into()));
    // Another model may do it.
    a.go_on(&mut |_| {}).await.unwrap();
    a.say("one", &mut |_| {}).await.unwrap();
    a.say("two", &mut |_| {}).await.unwrap();
    saved(&a).await;
    let id = p.ids().remove(0);
    let how = || store.refusals(&id).unwrap().into_iter().map(|r| (r.how, r.text)).collect::<Vec<_>>();
    let service = |text: &str| (How::Service("policy".into()), text.to_string());
    let words = (How::Words, "I'm sorry, but I can't help with that.".to_string());
    assert_eq!(how(), [service("I will not"), words.clone()]);
    store.feedback_command(&id, false, "/bad", "refused").unwrap();
    assert_eq!(how(), [service("I will not"), words.clone(), (How::User, "No.".into())]);
    // The model never sees the reply that it was stopped at, also after a restart.
    let talk = format!("{:?}", store.talk(&id).unwrap().parts());
    assert!(!talk.contains("I will not") && talk.contains("Then I do it"), "{talk}");
    // One that the user takes back leaves nothing.
    a.say("walnut", &mut |_| {}).await.unwrap();
    saved(&a).await;
    assert_eq!(how().len(), 4);
    a.take_back().unwrap();
    a.say("spare", &mut |_| {}).await.unwrap();
    saved(&a).await;
    assert_eq!(how().len(), 3);
    nowhere_in(&p.folder, "walnut");
}
