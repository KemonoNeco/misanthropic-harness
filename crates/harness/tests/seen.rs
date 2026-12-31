//! What is kept beside decisions: what there was to see, for what the user decided and for a sample of what a model allowed.

mod common;
#[path = "common/stores.rs"]
mod stores;
#[path = "common/history.rs"]
mod history;
use futures::future::BoxFuture;
use history::*;
use misan_harness::decisions::{Decider, Decision, Outcome, To};
use misan_harness::guard::{decided_by, passed_on_by, Answer, Approver, Question};
use misan_harness::seen::{chosen, Check, Kept};
use serde_json::json;
use std::sync::Arc;

impl Place {
    /// Each decision with what is kept beside it.
    fn kept(&self) -> Vec<(Decision, Option<Kept>)> {
        let store = self.store();
        self.all().into_iter().map(|d| (d.clone(), store.seen(d.id).unwrap())).collect()
    }
}

fn rows(p: &Place) -> String {
    stores::ask(&p.folder, "SELECT count(*)::text FROM misan.seen")
}

#[tokio::test]
async fn what_the_user_decides_keeps_what_there_was_to_see() {
    let p = place();
    p.user.answers.lock().unwrap().extend([Answer::Yes, Answer::Yes, Answer::No, Answer::Yes, Answer::Late]);
    let list = vec![("Write", json!({"file_path": p.root.join("clean.sh"), "content": "echo walnut-in-script\n"})), bash("sh clean.sh"), bash("echo second"), bash("echo ask third"), bash("echo ask fourth"), bash("echo fine")];
    drop(p.does(list, |c| {
        c.reviewer = Some(Arc::new(Judge));
        c.sample = 0.0;
    }).await);
    let all = p.kept();
    let by_user: Vec<_> = all.iter().filter(|(d, _)| d.decider == Decider::Person).collect();
    assert_eq!(by_user.len(), 4, "{all:#?}");
    assert!(all.iter().all(|(d, k)| k.is_some() == (d.decider == Decider::Person)), "nothing for a rule, a model and one that nobody answered: {all:#?}");
    let first = by_user[1].1.as_ref().unwrap();
    for part in ["do the work", "sh clean.sh", "walnut-in-script"] {
        assert!(first.text.contains(part), "{part}: {}", first.text);
    }
    assert!(first.warned.is_none() && first.share.is_none() && first.checked.is_none());
    // The calls before it are there, and it is not among them.
    let second = &by_user[2].1.as_ref().unwrap().text;
    assert!(second.contains("clean.sh") && second.matches("echo second").count() == 1, "{second}");
    assert_eq!(by_user[3].1.as_ref().unwrap().warned.as_deref(), Some("The reviewer leaves this to you: \"may it?\""));
}

#[tokio::test]
async fn of_what_a_model_allows_a_share_is_kept() {
    for (share, n) in [(1.0, 1), (0.0, 0)] {
        let p = place();
        drop(p.does(vec![bash("echo fine"), bash("echo bad")], |c| {
            c.reviewer = Some(Arc::new(Judge));
            c.sample = share;
        }).await);
        let kept: Vec<_> = p.kept().into_iter().filter_map(|(d, k)| Some((d, k?))).collect();
        assert_eq!(kept.len(), n);
        for (d, k) in kept {
            assert_eq!((d.decider, d.decided, k.share, k.warned), (Decider::Model, Outcome::Allowed, Some(1.0), None));
            assert!(k.text.contains("echo fine") && k.text.contains("do the work"));
        }
    }
    assert!((0..1000).all(|_| chosen(1.0) && !chosen(0.0)));
    let some = (0..20_000).filter(|_| chosen(0.02)).count();
    assert!((250..=550).contains(&some), "{some}");
}

/// As in Discord, where a model answers in the owner's place, or leaves the call to them.
#[tokio::test]
async fn auto_mode_in_the_place_of_the_user_is_sampled_too() {
    struct Auto;
    impl Approver for Auto {
        fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
            Box::pin(async move {
                if q.input["command"] == "rm -f easy.txt" {
                    decided_by(Decider::Model, "auto-1");
                    return Answer::Yes;
                }
                passed_on_by("auto-1", Some("it deletes"));
                Answer::No
            })
        }
    }
    let p = place();
    drop(p.does(vec![bash("rm -f easy.txt"), bash("rm -f hard.txt")], |c| {
        c.approver = Arc::new(Auto);
        c.sample = 1.0;
    }).await);
    let kept: Vec<_> = p.kept().into_iter().filter_map(|(d, k)| Some((d.decider, d.decided, k?))).collect();
    assert_eq!(kept.len(), 2, "{kept:?}");
    assert!(matches!(&kept[0], (Decider::Model, Outcome::Allowed, k) if k.share == Some(1.0)), "{kept:?}");
    assert!(matches!(&kept[1], (Decider::Person, Outcome::Refused, k) if k.share.is_none() && k.warned.as_deref() == Some("auto-1: it deletes")), "{kept:?}");
}

#[tokio::test]
async fn it_goes_with_its_session_and_holds_no_key() {
    let known = "Zebra-77-stripes";
    let p = place();
    std::fs::write(p.root.join("k.sh"), format!("echo {known}\n")).unwrap();
    p.user.will(Answer::Yes);
    drop(p.does(vec![bash("sh k.sh")], |c| c.settings.hide_key("ZOO", known)).await);
    let kept = p.kept().remove(0).1.unwrap();
    assert!(kept.text.contains("k.sh") && !kept.text.contains("Zebra"), "{}", kept.text);
    p.store().delete(&p.ids().remove(0)).unwrap();
    assert_eq!(rows(&p), "0");
    nowhere_in(&p.folder, "Zebra-77");
}

#[tokio::test]
async fn the_user_checks_some_when_they_like() {
    let p = place();
    let store = p.store();
    let ask = |typed: &str| store.decisions_command("/decisions", typed, 0, To::Anywhere(&p.root));
    assert!(ask("check").unwrap().contains("nothing to check"));
    p.user.will(Answer::Yes);
    drop(p.does(vec![bash("echo fine one"), bash("echo fine \u{1b}[31mtwo"), bash("echo own"), ("Read", json!({"file_path": p.root.join("x")}))], |c| {
        c.reviewer = Some(Arc::new(Judge));
        c.sample = 1.0;
    }).await);
    let all = p.all();
    for left in [2, 1] {
        let shown = ask("check").unwrap();
        assert!(shown.contains("echo fine") && shown.contains("allowed by model") && shown.contains(&format!("{left} can be checked")), "{shown}");
        let id = shown.split("/decisions right ").nth(1).unwrap().split(',').next().unwrap();
        let said = if left == 2 { format!("right {id}") } else { format!("wrong {id} it writes elsewhere") };
        assert!(ask(&said).unwrap().starts_with("Noted"));
        let one = ask(id).unwrap();
        assert!(one.contains("Checked by the user") && one.contains(if left == 2 { ": right" } else { ": wrong: it writes elsewhere" }), "{one}");
    }
    assert!(ask("check").unwrap().contains("nothing to check"));
    // They can change their mind, and say it of what they decided themselves.
    ask(&format!("wrong {}", all[0].id)).unwrap();
    assert!(matches!(store.seen(all[0].id).unwrap().unwrap().checked, Some((Check::Wrong, _, None))));
    let own = all.iter().find(|d| d.decider == Decider::Person).unwrap().id;
    ask(&format!("wrong {own} I was in a hurry")).unwrap();
    let whole = ask(&format!("seen {}", all[1].id)).unwrap();
    assert!(whole.contains("do the work") && !whole.contains('\u{1b}'), "{whole}");
    let by_rule = all.iter().find(|d| d.decider == Decider::Rule).unwrap().id;
    for typed in [format!("right {by_rule}"), format!("seen {by_rule}"), "wrong 99999".into()] {
        assert!(ask(&typed).unwrap_err().contains("Nothing more is kept"), "{typed}");
    }
    // Without a number they are words to search for.
    assert!(ask("wrong").unwrap().contains("No decision fits"));
}

/// The server's statistics would keep parts of texts after they are deleted.
#[tokio::test]
async fn the_server_keeps_no_samples_of_it() {
    let p = place();
    p.store();
    let sql = "SELECT count(*)::text FROM pg_attribute a JOIN pg_class c ON c.oid = attrelid WHERE relnamespace = 'misan'::regnamespace
               AND relname ~ '^seen(_[0-9]+)?$' AND attstattarget IS DISTINCT FROM 0 AND attname IN ('text', 'warned', 'checked_why')";
    assert_eq!(stores::ask(&p.folder, sql), "0");
}
