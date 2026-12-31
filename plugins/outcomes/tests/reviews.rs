//! F2 and F5: what judges along has no effect, and nothing is sent away or kept that should not be.

mod common;

use common::*;
use misan_harness::guard::{Reviewer, Verdict};
use misan_harness::model::Message;
use futures::future::BoxFuture;
use misan_harness::model::{Asker, Heard, Model, ModelError, Reply, Request, ToolResult};
use misan_harness::requests::Requests;
use misan_harness::review::ModelReviewer;
use misan_plugin_outcomes::log::{Cleared, Opinion, Reviewed};
use misan_plugin_outcomes::report::{disagreements, Report};
use misan_plugin_outcomes::At;
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn echo(text: &str) -> Reply {
    call("Bash", json!({"command": format!("echo {text}")}))
}

fn results(r: &Running) -> Vec<ToolResult> {
    r.agent.messages().iter().flat_map(|m| if let Message::Results(all) = m { all.clone() } else { vec![] }).collect()
}

/// A session in which `first` decides, with `second` beside it.
async fn with(rig: &Rig, first: Does, second: Option<Arc<Judge>>) -> Running {
    rig.start_with("m-1", rig.options().review_limit(Duration::from_millis(200)), |mut c, o| {
        let first = Judge::new("first", first);
        c.reviewer = Some(match second {
            Some(s) => o.shadow(first, Some((s as Arc<dyn Reviewer>, At::Here))),
            None => first,
        });
        c.record = rig.recorder();
        c
    })
    .await
}

/// Waits until no verdict is awaited any more.
fn reviewed(r: &Running) -> Vec<Reviewed> {
    let start = Instant::now();
    loop {
        let all: Vec<_> = r.kept().reviewed.into_values().collect();
        let waits = |r: &Reviewed| [&r.second, &r.spot].iter().any(|v| v.as_ref().is_some_and(|v| v.opinion == Opinion::Asked));
        if !all.iter().any(waits) || start.elapsed() > Duration::from_secs(3) {
            return all;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// F2.
#[tokio::test]
async fn a_second_reviewer_changes_and_delays_nothing_whatever_it_does() {
    for first in [Does::Allow, Does::Block, Does::Ask] {
        let rig = Rig::new();
        let mut alone = with(&rig, first.clone(), None).await;
        let end = alone.say("Say hello", [echo("hello"), echo("there")]).await;
        let plain = results(&alone);
        let start = Instant::now();
        alone.say("Say it again", [echo("again")]).await;
        let usual = start.elapsed();
        for second in [Does::Allow, Does::Block, Does::Ask, Does::Fail, Does::Panic, Does::Hang, Does::HangHard] {
            let judge = Judge::new("second", second.clone());
            let mut s = with(&rig, first.clone(), Some(judge.clone())).await;
            assert_eq!(s.say("Say hello", [echo("hello"), echo("there")]).await, end);
            assert_eq!(results(&s), plain);
            if matches!(second, Does::Allow | Does::Block | Does::Ask) {
                // Both have to be done, or there is no place for the next one.
                reviewed(&s);
            }
            let start = Instant::now();
            s.say("Say it again", [echo("again")]).await;
            // One that hangs does so for 200 ms or for a minute. Starting a shell takes a while by itself.
            assert!(start.elapsed() < usual + Duration::from_secs(2), "{:?} instead of {usual:?}", start.elapsed());

            let all = reviewed(&s);
            assert_eq!(all.len(), 3);
            assert!(all.iter().all(|r| r.tool == "Bash" && r.input.contains("echo") && r.first.model == "first"));
            let said: Vec<_> = all.iter().map(|r| r.second.clone().unwrap().opinion).collect();
            let fits = |o: &Opinion| match second {
                Does::Allow => *o == Opinion::Allow,
                Does::Block => matches!(o, Opinion::Block(why) if why == "it looks odd"),
                Does::Ask => matches!(o, Opinion::Ask(why) if why == "is it wanted?"),
                Does::Fail | Does::Panic | Does::Hang => matches!(o, Opinion::Failed(_) | Opinion::TooMany),
                Does::HangHard => matches!(o, Opinion::Asked | Opinion::TooMany),
            };
            assert!(said.iter().all(fits), "{said:?}");
        }
    }
}

#[tokio::test]
async fn at_most_a_few_are_judged_at_once_and_the_rest_is_counted() {
    let rig = Rig::new();
    let judge = Judge::new("second", Does::HangHard);
    let mut s = with(&rig, Does::Allow, Some(judge.clone())).await;
    s.say("Say much", (0..6).map(|i| echo(&format!("n{i}")))).await;
    let all = s.kept().reviewed;
    let many = |o: &Opinion| all.values().filter(|r| r.second.as_ref().unwrap().opinion == *o).count();
    assert_eq!((all.len(), many(&Opinion::Asked), many(&Opinion::TooMany)), (6, 2, 4));
    assert!(judge.seen.lock().unwrap().len() <= 2);
}

#[tokio::test]
async fn where_two_reviewers_differ_and_what_the_user_allows_after_a_block_is_in_the_report() {
    use misan_harness::guard::Answer;
    let rig = Rig::new();
    let judge = Judge::new("second", Does::Allow);
    let user = Arc::new(User(std::sync::Mutex::new([Answer::Yes].into())));
    let mut s = rig
        .start_with("m-1", rig.options().at_once(10), |mut c, o| {
            c.reviewer = Some(o.shadow(Judge::new("first", Does::Block), Some((judge.clone(), At::Here))));
            (c.record, c.approver) = (rig.recorder(), user.clone());
            c
        })
        .await;
    // After three blocks in a row, the user is asked about the same call, and agrees.
    s.say("Say hello", (0..4).map(|_| echo("hello"))).await;
    assert_eq!(results(&s).iter().map(|r| r.error).collect::<Vec<_>>(), [true, true, true, false]);
    assert_eq!(reviewed(&s).len(), 3);
    assert_eq!(disagreements(&[s.kept()]).len(), 3);
    drop(s);
    let report = Report::read(&rig.log(), Some(&rig.store), Some(&rig.dir.path().join("record"))).unwrap();
    assert_eq!((report.blocks["first"].wrongly.of, report.blocks["first"].wrongly.all), (1, 1));
    let pair = &report.pairs[&("first".to_string(), "second".to_string())];
    assert_eq!((pair.differ.of, pair.only_second_allowed, pair.only_first_allowed), (3, 3, 0));
}

/// If the first model is unsure and another one allows it, the first one didn't allow it. And the history of the session still knows both.
#[tokio::test]
async fn of_two_that_judge_in_turn_the_one_that_gave_the_verdict_is_noted() {
    use misan_harness::review::InTurn;
    for (small, right) in [(Does::Allow, "small"), (Does::Ask, "large"), (Does::Fail, "large")] {
        let rig = Rig::new();
        let both = Arc::new(InTurn::new(Judge::new("small", small), Judge::new("large", Does::Allow)));
        let mut s = rig
            .start_with("m-1", rig.options(), |mut c, o| {
                c.reviewer = Some(o.shadow(both, Some((Judge::new("second", Does::Allow), At::Here))));
                c.record = rig.recorder();
                c
            })
            .await;
        s.say("Say hello", [echo("hello")]).await;
        let first: Vec<_> = reviewed(&s).into_iter().map(|r| (r.first.model, r.first.opinion)).collect();
        assert_eq!(first, [(right.to_string(), Opinion::Allow)]);
        let who: Vec<_> = rig.store.decisions(&Default::default(), None, 10).unwrap().into_iter().map(|d| d.who).collect();
        assert_eq!(who.contains(&"large".to_string()), right == "large", "{who:?}");
        assert!(who.contains(&"small".to_string()), "{who:?}");
    }
}

/// Says who asks: whether that is urgent, and whether its requests would be kept.
struct Asked(Arc<Script>, std::sync::Mutex<Vec<(bool, bool)>>);

impl Model for Asked {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        let asker = Asker::now().unwrap();
        self.1.lock().unwrap().push((asker.urgent, asker.requests.is_some_and(|r| r.is_on())));
        self.0.reply(r, heard)
    }
}

/// N48 and N49: what judges beside the session is kept and counted with it, under names of its own.
#[tokio::test]
async fn the_tokens_of_reviewers_and_the_calls_of_tools_are_in_the_report() {
    let rig = Rig::new();
    let judge = |name| {
        let m = Script::new(name);
        m.will([says(r#"{"verdict": "allow", "reason": "fine"}"#)]);
        Arc::new(Asked(m, Default::default()))
    };
    let (first, second, spot) = (judge("first"), judge("second"), judge("strong"));
    let of = |m: &Arc<Asked>| Arc::new(ModelReviewer::new(m.clone())) as Arc<dyn Reviewer>;
    let options = rig.options().spot_checks(of(&spot), At::Here).spot_share(1.0);
    let mut s = rig
        .start_with("m-1", options, |mut c, o| {
            c.reviewer = Some(o.shadow(of(&first), Some((of(&second), At::Here))));
            c.requests = Some(Requests::open(&rig.dir.path().join("kept"), Some(Duration::from_secs(60))).unwrap());
            c.record = rig.recorder();
            c
        })
        .await;
    s.say("Say hello", [echo("hello && exit 3")]).await;
    reviewed(&s);
    drop(s);
    assert_eq!(*first.1.lock().unwrap(), [(true, true)]);
    assert_eq!([&second, &spot].map(|j| j.1.lock().unwrap().clone()), [[(false, true)], [(false, true)]], "nobody waits for these");
    let report = Report::read(&rig.log(), Some(&rig.store), Some(&rig.dir.path().join("record"))).unwrap();
    let roles: Vec<_> = report.used.roles.iter().map(|(r, t)| (r.as_str(), t.replies, t.input)).collect();
    assert_eq!(roles, [("reviewer", 1, 100), ("second reviewer", 1, 100), ("spot check", 1, 100), ("talk", 2, 200)]);
    assert_eq!(report.used.input_tokens, 500);
    let text = report.to_string();
    for line in ["\nTokens by role:\n", "\n  second reviewer: 100 in, 50 of them from the cache, 10 out\n", "\n  all: 500 in,", "\n  Bash: 1 call, 1 failed\n"] {
        assert!(text.contains(line), "{line:?}: {text}");
    }
    // Without a record, nothing is said of it.
    assert!(!Report::read(&rig.log(), Some(&rig.store), None).unwrap().to_string().contains("Tokens"));
}

/// F5.
#[tokio::test]
async fn nothing_goes_to_a_model_elsewhere_until_its_project_is_cleared() {
    for cleared in [false, true] {
        let rig = Rig::new();
        let (second, spot, judge) = (Judge::new("second", Does::Allow), Judge::new("strong", Does::Block), Script::new("judge"));
        let options = rig.options().spot_checks(spot.clone(), At::Away).spot_share(1.0).judge(judge.clone(), At::Away);
        let options = if cleared { options.cleared(Cleared::new([rig.project()]).unwrap()) } else { options };
        let mut s = rig
            .start_with("m-1", options, |mut c, o| {
                c.reviewer = Some(o.shadow(Judge::new("first", Does::Allow), Some((second.clone(), At::Away))));
                c
            })
            .await;
        s.say("Say hello", [echo("hello")]).await;
        s.say("No, say goodbye", [says("goodbye")]).await;
        let all = reviewed(&s);
        assert!(all.len() == 1 && all[0].sampled);
        let sent = (second.seen.lock().unwrap().len(), spot.seen.lock().unwrap().len(), judge.asked.lock().unwrap().len());
        assert_eq!(sent, if cleared { (1, 1, 1) } else { (0, 0, 0) });
        assert_eq!(all[0].spot.is_some(), cleared);
    }
}

#[tokio::test]
async fn by_default_a_small_sample_is_taken_and_only_of_what_was_allowed() {
    let rig = Rig::new();
    for (first, share, sampled) in [
        (Does::Allow, None, 0..=8),
        (Does::Allow, Some(0.0), 0..=0),
        (Does::Block, Some(1.0), 0..=0),
        (Does::Allow, Some(1.0), 40..=40),
    ] {
        let options = share.map_or_else(|| rig.options(), |s| rig.options().spot_share(s));
        let mut reviewer = None;
        let s = rig
            .start_with("m-1", options, |c, o| {
                reviewer = Some(o.shadow(Judge::new("first", first), None));
                c
            })
            .await;
        let case = misan_harness::guard::Case {
            user_messages: vec![],
            earlier_calls: vec![],
            tool: "Bash".into(),
            input: json!({"command": "ls"}),
            files: vec![],
            project: rig.project(),
            paths: vec![],
            effects: vec![],
            says: None,
            declined: vec![],
        };
        for _ in 0..40 {
            assert!(matches!(reviewer.as_ref().unwrap().review(&case).await, Some(Verdict::Allow | Verdict::Block(_))));
        }
        let n = s.kept().reviewed.len();
        assert!(sampled.contains(&n), "{n} with {share:?}");
    }
}

/// F5. Keys that the program knows, keys that only have the form of one, and in every place that is kept.
#[tokio::test]
async fn no_key_is_kept() {
    let rig = Rig::new();
    let (known, shaped) = ("correct-horse-battery-staple", format!("ghp_{}", "a1B2".repeat(9)));
    let options = rig.options().hide_key("MY_KEY", known).version(move || Some(format!("v {known}")));
    let mut s = rig
        .start_with(&format!("m {known}"), options, |mut c, o| {
            c.reviewer = Some(
                o.shadow(Judge::new(&format!("r {known}"), Does::Allow), Some((Judge::new("second", Does::Block), At::Here))),
            );
            c
        })
        .await;
    s.say(&format!("Use {known} and {shaped}"), [echo(&format!("{known} {shaped} \"{shaped}\""))]).await;
    s.say(&format!("No, use {shaped} twice"), [says("ok")]).await;
    s.say("Thanks", [says("ok")]).await;
    assert_eq!(reviewed(&s).len(), 1);
    // The store leaves keys out, and the message is found all the same.
    assert_eq!(s.kept().corrections.values().filter(|p| p.right.is_some()).count(), 1);
    let text = all_text(&rig.folder());
    assert!(
        !text.contains(known) && !text.contains(&shaped) && text.contains("[hidden: MY_KEY]") && text.contains("[hidden: a key]"),
        "{text}"
    );
}

/// F5. Long arguments are kept in short, and a key can stand right where they are cut.
#[tokio::test]
async fn no_part_of_a_key_is_kept_where_a_long_argument_is_cut() {
    use misan_plugin_outcomes::queue::{Export, Queue};
    let rig = Rig::new();
    let (known, shaped) = ("Zq9-correct-horse-battery-staple-PLUS-much-more-7f3k2", format!("ghp_{}", "a1B2".repeat(9)));
    let mut s = rig
        .start_with("m-1", rig.options().hide_key("MY_KEY", known).spot_share(1.0), |mut c, o| {
            let second = Judge::new("second", Does::Block);
            c.reviewer = Some(o.shadow(Judge::new("first", Does::Allow), Some((second, At::Here))));
            // As every program has to, so that the store does not keep it.
            c.settings.hide_key("MY_KEY", known);
            c
        })
        .await;
    let calls = [1_950, 1_960, 1_970].map(|n| echo(&format!("{}{known}", "a ".repeat(n / 2))));
    let more = [1_970, 1_976, 1_980].map(|n| echo(&format!("{}{shaped}", "b ".repeat(n / 2))));
    s.say("Run it", calls.into_iter().chain(more)).await;
    assert_eq!(reviewed(&s).len(), 6);
    let (log, cleared) = (rig.log(), Cleared::new([rig.project()]).unwrap());
    assert!(Queue::of(&log).export(&log, &rig.store, &cleared, &Export::default()).unwrap() > 0);
    let text = all_text(&rig.folder());
    assert!(text.contains("were left out here"));
    assert!(!text.contains("Zq9-") && !text.contains("ghp_"), "{text}");
}

/// F5. The model that says what is a correction can be elsewhere, so it gets no key either.
#[tokio::test]
async fn the_judge_gets_no_key() {
    let rig = Rig::new();
    let (known, shaped) = ("Zq9-correct-horse-battery-7f3k2", format!("ghp_{}", "a1B2".repeat(9)));
    let judge = Script::new("away");
    let cleared = Cleared::new([rig.project()]).unwrap();
    let options = rig.options().hide_key("MY_KEY", known).cleared(cleared).judge(judge.clone(), At::Away);
    let mut s = rig.start_with("m-1", options, |c, _| c).await;
    // In what was asked, in the answer and in the message, and once where a long text is cut.
    s.say(&format!("Add a parser with {known}"), [says(&format!("done with {shaped}"))]).await;
    s.say(&format!("No, the key is {known} and {shaped}"), [says("done")]).await;
    s.say(&format!("{}{known}", "a ".repeat(2_990)), [says("done")]).await;
    s.kept();
    let sent = judge.asked.lock().unwrap().join("\n");
    assert!(sent.contains("[hidden: MY_KEY]") && sent.contains("[hidden: a key]"), "{sent}");
    assert!(!sent.contains("Zq9-") && !sent.contains("ghp_"), "{sent}");
}

/// It is asked in a thread beside the session, which knows nothing of the switch by itself. This one does not say where it is.
#[tokio::test]
async fn the_judge_is_held_to_local_models_only() {
    use misan_harness::local::{LocalOnly, Reach};
    for (reach, times) in [(Some(Reach::LocalOnly(LocalOnly::default())), 0), (None, 1)] {
        let rig = Rig::new();
        let judge = Script::new("away");
        let options = rig.options().judge(judge.clone(), At::Here);
        let mut s = rig
            .start_with("m-1", options, |mut c, _| {
                (c.model, c.reach) = (Arc::new(Near(c.model)), reach);
                c
            })
            .await;
        s.say("Write a poem", [says("a poem")]).await;
        s.say("In my family we prefer rhymes", [says("another")]).await;
        s.kept();
        assert_eq!(judge.asked.lock().unwrap().len(), times);
    }
}

/// The same model, as one on this computer.
struct Near(Arc<dyn misan_harness::model::Model>);

impl misan_harness::model::Model for Near {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn is_local(&self) -> bool {
        true
    }
    fn reply<'a>(
        &'a self, r: misan_harness::model::Request<'a>, heard: &'a mut misan_harness::model::Heard<'a>,
    ) -> futures::future::BoxFuture<'a, Result<Reply, misan_harness::model::ModelError>> {
        self.0.reply(r, heard)
    }
}

/// Its name is asked for as well, and that can go wrong like the rest.
struct Nameless;

impl Reviewer for Nameless {
    fn review<'a>(&'a self, _: &'a misan_harness::guard::Case) -> futures::future::BoxFuture<'a, Option<Verdict>> {
        Box::pin(async { Some(Verdict::Allow) })
    }
    fn model(&self) -> String {
        panic!("a bug in the name")
    }
}

/// F2.
#[tokio::test]
async fn a_second_reviewer_that_fails_to_say_its_name_changes_nothing() {
    let rig = Rig::new();
    let options = rig.options().spot_checks(Arc::new(Nameless), At::Here).spot_share(1.0);
    let mut s = rig
        .start_with("m-1", options, |mut c, o| {
            c.reviewer = Some(o.shadow(Judge::new("first", Does::Allow), Some((Arc::new(Nameless), At::Here))));
            c
        })
        .await;
    s.say("Say hello", [echo("hello")]).await;
    assert!(results(&s).iter().all(|r| !r.error && r.text.contains("hello")), "{:?}", results(&s));
    let all = reviewed(&s);
    assert_eq!((all.len(), all[0].second.as_ref().unwrap().opinion.clone()), (1, Opinion::Allow));
}
