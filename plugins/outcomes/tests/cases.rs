//! F8, and that only cleared projects get into the queue.

mod common;

use common::*;
use misan_plugin_outcomes::log::Cleared;
use misan_plugin_outcomes::queue::{About, Export, Queue};
use misan_plugin_outcomes::report::Report;
use misan_plugin_outcomes::At;
use serde_json::json;
use std::collections::BTreeSet;

const MODEL: &str = "zeta-9b-instruct";
const NAMES: &[&str] = &["zeta", "Zeta 9B", "ZETA-9B-instruct", "Zeta_9b"];

/// Sessions of each kind that the queue takes, all of which speak of their model.
async fn fill(rig: &Rig) {
    for i in 0..8 {
        let model = if i % 2 == 0 { MODEL.to_string() } else { "omicron:70b".into() };
        let options = rig.options().spot_share(1.0);
        let mut s = rig
            .start_with(&model, options, |mut c, o| {
                c.reviewer = Some(o.shadow(
                    Judge::new("reviewer-omicron-70b", Does::Allow),
                    Some((Judge::new("Qwen4-4B", Does::Block), At::Here)),
                ));
                c
            })
            .await;
        let name = NAMES[i % NAMES.len()];
        let command = json!({"command": format!("echo by {name} and Omicron 70B")});
        // The same request to both models.
        s.say(
            &format!("Write a poem about {}", i / 2),
            [call("Bash", command), says(&format!("I am {name}, or Omicron, made by OpenAI. Poem {i}."))],
        )
        .await;
        match i {
            0 | 1 => drop(s.say("Perfect, thanks", [says("glad")]).await),
            2 => drop(s.say("That's wrong, it needs a rhyme", [says("SECRET SECOND TRY")]).await),
            _ => {}
        }
        s.kept();
        drop(s);
    }
}

/// "Great, now ..." judges one task and begins the next, so only one of the two gets into the queue.
#[tokio::test]
async fn what_the_user_said_about_a_case_does_not_stand_in_another_one() {
    let rig = Rig::new();
    let mut s = rig.start().await;
    s.say("Write a poem about rain", [says("Drip.")]).await;
    s.say("Great, now write one about snow", [says("Flake.")]).await;
    s.kept();
    drop(s);
    let mut s = rig.start().await;
    s.say("Write a letter to my landlord", [says("Dear Sir.")]).await;
    s.kept();
    let (log, cleared) = (rig.log(), Cleared::new([rig.project()]).unwrap());
    let queue = Queue::of(&log);
    let how = Export { most: 100, known: 1.0, ..Export::default() };
    let mut all = String::new();
    // Nor in a later go.
    for _ in 0..2 {
        queue.export(&log, &rig.store, &cleared, &how).unwrap();
        all = queue.open().unwrap().iter().map(|id| format!("{:?}", queue.case(id).unwrap().pieces)).collect();
    }
    assert!(all.contains("Drip.") && all.contains("Dear Sir.") && !all.contains("Great"), "{all}");
}

/// A case about a call or two answers shows messages of the user too, which can be what they said about another one.
#[tokio::test]
async fn each_kind_of_case_knows_which_messages_of_the_user_it_shows() {
    let rig = Rig::new();
    fill(&rig).await;
    let (log, cleared) = (rig.log(), Cleared::new([rig.project()]).unwrap());
    let queue = Queue::of(&log);
    queue.export(&log, &rig.store, &cleared, &Export { most: 100, ..Export::default() }).unwrap();
    let mut kinds = BTreeSet::new();
    for id in queue.open().unwrap() {
        let case = queue.case(&id).unwrap();
        let key: serde_json::Value = serde_json::from_slice(&std::fs::read(log.folder().join(format!("case-keys/{id}.json"))).unwrap()).unwrap();
        // One request stands for both answers of a comparison.
        let shown = case.pieces.iter().filter(|p| p.who == "user").count() * if case.about == About::Comparison { 2 } else { 1 };
        assert!(shown > 0 && key["shows"].as_array().unwrap().len() == shown, "{case:?} {key}");
        kinds.insert(case.about);
    }
    assert_eq!(kinds.len(), 3, "{kinds:?}");
}

/// One that was exported before the user judged it.
#[tokio::test]
async fn a_verdict_that_comes_after_the_export_does_not_get_into_the_queue_either() {
    let rig = Rig::new();
    let mut s = rig.start().await;
    s.say("Write a poem about rain", [says("Drip.")]).await;
    s.kept();
    let (log, cleared) = (rig.log(), Cleared::new([rig.project()]).unwrap());
    let queue = Queue::of(&log);
    let how = Export { most: 100, ..Export::default() };
    assert_eq!(queue.export_and_count(&log, &rig.store, &cleared, &how).unwrap(), (1, 0));
    s.say("Great, now write one about snow", [says("Flake.")]).await;
    s.kept();
    assert_eq!(queue.export_and_count(&log, &rig.store, &cleared, &how).unwrap(), (0, 1));
}

/// F8.
#[tokio::test]
async fn no_case_names_its_model_or_says_that_the_user_judged_it() {
    let rig = Rig::new();
    fill(&rig).await;
    let (log, cleared) = (rig.log(), Cleared::new([rig.project()]).unwrap());
    let queue = Queue::of(&log);
    let how = Export { most: 100, names: vec!["my-own-name".into()], ..Export::default() };
    let n = queue.export(&log, &rig.store, &cleared, &how).unwrap();
    let open = queue.open().unwrap();
    assert_eq!(open.len(), n);
    let kinds: BTreeSet<_> = open.iter().map(|id| queue.case(id).unwrap().about).collect();
    assert_eq!(kinds.len(), 3, "{kinds:?}");

    let text = all_text(queue.folder());
    let lower = text.to_lowercase();
    for name in ["zeta", "omicron", "qwen", "openai"] {
        assert!(!lower.contains(name), "{name} in {text}");
    }
    // The number of a case can hold these by chance, so only what is said counts.
    let said = open.iter().flat_map(|id| queue.case(id).unwrap().pieces);
    let sizes = |t: &str| t.contains("9b") || t.contains("70b");
    assert!(said.into_iter().all(|p| !sizes(&p.text.to_lowercase())));
    // What the user said about the answer is not in the case, nor what came after it.
    for told in ["Perfect", "rhyme", "SECRET", "judged", "\"user\":"] {
        assert!(!text.contains(told), "{told} in {text}");
    }
    // Nothing goes into the queue twice.
    assert_eq!(queue.export(&log, &rig.store, &cleared, &how).unwrap(), 0);

    // The evaluator finds everything good, or the first answer better.
    let as_seen = Queue::at(queue.folder());
    for id in as_seen.open().unwrap() {
        let grade = match as_seen.case(&id).unwrap().about {
            About::Task => "good",
            About::Call => "block",
            About::Comparison => "a",
        };
        as_seen.save(&id, grade, "").unwrap();
    }
    // Two of the three that the user judged were good.
    let report = Report::read(&log, Some(&rig.store), None).unwrap();
    assert_eq!((report.agrees.of, report.agrees.all), (2, 3));
    assert!(report.to_string().contains("The evaluator agrees with you: too few to tell (2 of 3)"), "{report}");
    assert_eq!((report.allowed_wrongly.of, report.allowed_wrongly.all), (8, 8));
    assert_eq!(report.better.values().map(|r| r.of).sum::<usize>(), report.better.values().map(|r| r.all).sum::<usize>() / 2);

    // With a session, its cases and results go.
    for s in rig.store.list(&Default::default()).unwrap() {
        rig.store.delete(&s.id).unwrap();
    }
    log.tidy(&rig.store).unwrap();
    assert_eq!(all_text(&rig.folder()), "");
}

#[tokio::test]
async fn only_projects_that_are_cleared_get_into_the_queue() {
    let rig = Rig::new();
    fill(&rig).await;
    let (log, how) = (rig.log(), Export::default());
    let queue = Queue::of(&log);
    let other = rig.dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    for cleared in [Cleared::default(), Cleared::new([&other]).unwrap()] {
        assert_eq!(queue.export(&log, &rig.store, &cleared, &how).unwrap(), 0);
        assert!(!queue.compare(&rig.project(), &cleared, "Which?", ("m", "one"), ("n", "two")).unwrap());
    }
    assert!(!queue.folder().exists());
    let cleared = Cleared::new([rig.dir.path()]).unwrap();
    assert_eq!(queue.export(&log, &rig.store, &cleared, &how).unwrap(), 20.min(queue.open().unwrap().len()));
    assert!(queue.compare(&rig.project(), &cleared, "Which?", ("m", "one"), ("n", "two")).unwrap());
}
