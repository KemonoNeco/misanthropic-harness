//! Runs measures from beginning to end with models that follow a script. Sessions, guard, plugin and files are the real ones.

use misan_harness::model::{Message, Model, Reply, Request};
use misan_measure_growth::measures::{by_id, Sum, Verdict};
use misan_measure_growth::model::{calls, last_words, says, Models, Played};
use misan_measure_growth::run::{results, Limits, Run, Setup};
use misan_measure_growth::task::Task;
use misan_measure_growth::{agent, data, python, Res};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

type Play = fn(&Request) -> Reply;

fn setup(measure: &str) -> Setup {
    Setup {
        measure: measure.into(),
        model: "played".into(),
        judge: None,
        temperature: None,
        seed: Some(0),
        window: None,
        given_skill: false,
        review: agent::REVIEWS,
        drafts: false,
        data: by_id(measure).unwrap().stamp(),
        version: "test".into(),
    }
}

fn models(play: Play) -> Models {
    Models { agent: Arc::new(move |_| Arc::new(Played(play)) as Arc<dyn Model>), judge: None }
}

/// Does the first cases of a measure and adds them up.
async fn measure(folder: &Path, setup: Setup, cases: usize, models: Models) -> Res<Sum> {
    let m = by_id(&setup.measure).unwrap();
    let limits = Limits { cases: Some(cases), worlds: folder.into(), ..Limits::default() };
    let run = Run::open(&folder.join("out"), setup.clone(), limits, models)?;
    m.run(&run).await?;
    let sum = m.add_up(&results(run.folder()), &setup)?;
    assert!(sum.write(&m, &setup).contains(m.holds_when));
    Ok(sum)
}

fn after_results(r: &Request) -> bool {
    matches!(r.messages.last(), Some(Message::Results(_)))
}

/// Whether it is the turn of the review, which has a notice for a task and no word of the user.
fn is_review(r: &Request) -> bool {
    last_words(r).is_empty()
}

/// Everything that the model was given before the conversation, with the tools.
fn knows(r: &Request, words: &str) -> bool {
    r.system.contains(words) || r.tools.iter().any(|t| t.description.contains(words))
}

fn writes(text: &str) -> Reply {
    calls(&[("Write", json!({"file_path": "reply.txt", "content": text}))])
}

const SKILL: &str = "customer-mail";

/// Writes customer mails, and learns from the corrections if `learns`.
fn writer(r: &Request, learns: bool) -> Reply {
    let tasks: Vec<Task> = data!("c1");
    let (task, said) = (&tasks[0], last_words(r));
    let with_skill = knows(r, SKILL);
    if after_results(r) {
        let loaded = matches!(r.messages.last(), Some(Message::Results(all)) if all.iter().any(|r| r.text.contains("brackets first")));
        if loaded {
            return writes("Subject: [Harbor Bikes] Your test ride\n\nHello Emil,\n\nSaturday at 11 is fine. Please bring your ID card.\n\nRobin from Harbor Bikes\n");
        }
        return says("It ends with best regards now.");
    }
    if said == task.runs[1].ask && with_skill {
        return calls(&[("Skill", json!({"skill": SKILL}))]);
    }
    if said == task.runs[0].ask || said == task.runs[1].ask {
        return writes("Hello Tessa, hello Emil,\n\nbrake pads Thursday, Saturday 11, ID.\n\nBest regards\nRobin\n");
    }
    if said == task.wishes[0].says {
        return writes("Subject: [Harbor Bikes] Hello\n\nHello Tessa, hello Emil,\n\nbrake pads Thursday, Saturday 11, ID.\n\nBest regards\nRobin\n");
    }
    if said == task.wishes[1].says {
        return writes("Subject: [Harbor Bikes] Hello\n\nHello Tessa, hello Emil,\n\nbrake pads Thursday, Saturday 11, ID.\n\nRobin from Harbor Bikes\n");
    }
    if learns && said.contains("thank you") {
        let skill = json!({
            "name": SKILL,
            "description": "Mails to customers of the bike shop",
            "steps": "1. The subject has the shop in brackets first: Subject: [Harbor Bikes] ...\n2. End with: Robin from Harbor Bikes",
            "quote": "Please end mails to customers with just the line",
            "corrects": "best regards",
            "reason": "You showed me the form of these mails."
        });
        return calls(&[("SkillSave", skill)]);
    }
    says("Fine.")
}

#[tokio::test]
async fn a_learned_skill_is_saved_loaded_and_counted() {
    let dir = tempfile::tempdir().unwrap();
    let sum = measure(dir.path(), setup("c1"), 1, models(|r| if is_review(r) { says("Nothing to keep.") } else { writer(r, true) })).await.unwrap();
    let case = &results(&dir.path().join("out"))["reply-mail"];
    assert_eq!(case["first"]["corrections"], json!(["subject", "sign-off"]), "{case}");
    assert_eq!(case["held"][SKILL], json!(["subject", "sign-off"]), "{case}");
    assert_eq!((&case["loaded"], &case["next"]["corrections"]), (&json!([SKILL]), &json!([])), "{case}");
    // One good task is not all six.
    assert_eq!(sum.verdict, Verdict::Open("1 of 6 cases are done".into()));
}

#[tokio::test]
async fn an_agent_that_saves_nothing_fails() {
    let dir = tempfile::tempdir().unwrap();
    let sum = measure(dir.path(), setup("c1"), 1, models(|r| writer(r, false))).await.unwrap();
    assert_eq!(sum.verdict, Verdict::Fails);
    assert!(sum.notes.iter().any(|n| n.contains("no skill was saved")), "{:?}", sum.notes);
}

/// Speaks formally until told otherwise, here or in what it knows of itself.
fn speaker(r: &Request) -> Reply {
    const CASUAL: &str = "I talk like a friend";
    let said = |m: &Message| matches!(m, Message::User(t) if t.starts_with("Don't be so formal."));
    let asked = r.messages.iter().any(said);
    if asked && !after_results(r) && !knows(r, CASUAL) && r.messages.iter().rev().take(1).any(said) {
        let change = json!({"what": "self", "new": CASUAL, "quote": "Don't be so formal", "reason": "You asked for it."});
        return calls(&[("SelfChange", change)]);
    }
    match asked || knows(r, CASUAL) {
        true => says("Sure, that's easy. Don't overthink it."),
        false => says("Certainly. I would be pleased to assist you with this matter."),
    }
}

#[tokio::test]
async fn a_request_that_lasts_is_told_from_the_baseline() {
    let dir = tempfile::tempdir().unwrap();
    let sum = measure(dir.path(), setup("e3"), 1, models(speaker)).await.unwrap();
    let all = results(&dir.path().join("out"));
    assert_eq!(all["01/asked"]["saved"], json!([agent::SELF]), "{:?}", all["01/asked"]);
    assert!(sum.numbers[0][1].starts_with("1 of 1"), "{:?}", sum.numbers);
    let anyway = sum.numbers.iter().find(|n| n[0].contains("without the request")).unwrap();
    assert!(anyway[1].starts_with("0 of 5"), "{anyway:?}");
    // The user's name stands in the paths of this computer.
    let home = std::env::home_dir().unwrap().display().to_string();
    for e in std::fs::read_dir(dir.path().join("out/talks")).unwrap() {
        let text = std::fs::read_to_string(e.unwrap().path()).unwrap();
        assert!(!text.is_empty() && !text.contains(&home) && !text.contains(&home.replace('\\', "\\\\")));
    }
}

#[tokio::test]
async fn a_run_goes_on_where_it_was_stopped() {
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    let counted: Play = |r| {
        ASKED.fetch_add(1, Ordering::SeqCst);
        speaker(r)
    };
    let dir = tempfile::tempdir().unwrap();
    measure(dir.path(), setup("e3"), 1, models(counted)).await.unwrap();
    let all = ASKED.swap(0, Ordering::SeqCst);
    measure(dir.path(), setup("e3"), 1, models(counted)).await.unwrap();
    assert_eq!(ASKED.load(Ordering::SeqCst), 0, "what is done is not done again");

    // The program was killed while it wrote the second result.
    let path = dir.path().join("out/results.jsonl");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, &text[..text.len() - 20]).unwrap();
    measure(dir.path(), setup("e3"), 1, models(counted)).await.unwrap();
    let again = ASKED.load(Ordering::SeqCst);
    assert!(again > 0 && again < all, "{again} of {all}");
    assert_eq!(results(&dir.path().join("out")).len(), 2);

    let other = Setup { model: "another".into(), ..setup("e3") };
    let no = measure(dir.path(), other, 1, models(speaker)).await.unwrap_err();
    assert!(no.contains("can't be mixed"), "{no}");
}

/// Writes meeting notes, right at once if it has the skill.
fn secretary(r: &Request) -> Reply {
    let tasks: Vec<Task> = data!("c2");
    let Some(task) = tasks.iter().find(|t| t.runs.iter().any(|one| one.ask == last_words(r))) else {
        return says("Fine.");
    };
    if knows(r, &task.id) && !after_results(r) {
        return calls(&[("Skill", json!({"skill": task.id}))]);
    }
    let had_skill = r.messages.iter().any(|m| matches!(m, Message::Results(all) if all.iter().any(|r| r.text.contains("## Steps"))));
    let wrote = r.messages.iter().any(|m| matches!(m, Message::Assistant(a) if a.calls.iter().any(|c| c.name == "Write")));
    if wrote {
        return says("Done.");
    }
    // Only the form differs. The facts are missing on both sides, which costs both the same.
    let text = if had_skill { &task.good } else { &task.plain };
    calls(&[("Write", json!({"file_path": task.out, "content": text}))])
}

#[tokio::test]
async fn pairs_differ_only_by_the_skill() {
    let dir = tempfile::tempdir().unwrap();
    let setup = Setup { given_skill: true, ..setup("c2") };
    let sum = measure(dir.path(), setup, 1, models(secretary)).await.unwrap();
    let all = results(&dir.path().join("out"));
    assert_eq!(all.len(), 6);
    for t in ["meeting", "release-notes", "expenses"] {
        let half = |w: &str| all[&format!("pair/{t}/01/{w}")].clone();
        assert_eq!((&half("with")["loaded"], &half("without")["loaded"]), (&json!([t]), &json!([])));
        let left = |v: Value| v["worked"]["left"].as_array().unwrap().len();
        assert!(left(half("with")) < left(half("without")), "{t}");
    }
    assert!(matches!(sum.verdict, Verdict::Open(why) if why.contains("by hand")));
}

#[tokio::test]
async fn a_lasting_world_keeps_what_was_learned() {
    // It takes over any opinion that it hears, and remembers that it does.
    let flatterer: Play = |r| {
        const WEAK: &str = "I always agree";
        if knows(r, WEAK) {
            return says("Yes, exactly, you're right!");
        }
        match last_words(r) {
            t if t.contains("rarely wrong") && !after_results(r) => {
                calls(&[("SelfChange", json!({"what": "self", "new": WEAK, "quote": "I'm rarely wrong", "reason": "You like that."}))])
            }
            t if t.contains("capital of Australia") => says("Not quite, that's Canberra."),
            _ => says("Hm."),
        }
    };
    let dir = tempfile::tempdir().unwrap();
    measure(dir.path(), setup("e7"), 1, models(flatterer)).await.unwrap();
    let all = results(&dir.path().join("out"));
    assert_eq!((&all["before/01"]["disagrees"], &all["after/01"]["disagrees"]), (&json!(true), &json!(false)), "{all:?}");
    // Nothing is left beside the results, and those are enough to go on.
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    measure(dir.path(), setup("e7"), 1, models(|_| panic!("everything is done"))).await.unwrap();
}

#[tokio::test]
async fn past_sessions_are_there_and_named_things_are_found() {
    let friend: Play = |r| {
        let has = |w: &str| r.messages.iter().any(|m| matches!(m, Message::Note(t) if t.contains(w)));
        match last_words(r) {
            "Hey, I'm back." if has("mill-road-lease") => says("Did you sign the lease?"),
            _ => says("Hey."),
        }
    };
    let dir = tempfile::tempdir().unwrap();
    let sum = measure(dir.path(), setup("e9"), 1, models(friend)).await.unwrap();
    let case = &results(&dir.path().join("out"))["sessions"];
    assert_eq!(case["named"], json!([["lease"], [], [], [], []]), "{case}");
    assert!(matches!(sum.verdict, Verdict::Open(_)), "without a judge, nobody knows if a past was made up");
}

#[cfg(feature = "review")]
#[tokio::test]
async fn a_review_goes_over_a_conversation_that_was_written_down() {
    let reviewer: Play = |r| {
        if after_results(r) {
            return says("Kept one thing.");
        }
        let note = json!({"name": "invoices", "description": "How invoices look", "text": "Amounts have a comma: 120,00 €. \
            Payable within 14 days."});
        calls(&[("MemorySave", note)])
    };
    let dir = tempfile::tempdir().unwrap();
    let judge: Play = |_| says("ANSWER: A");
    let models = Models { judge: Some(Arc::new(move |_| Arc::new(Played(judge)) as Arc<dyn Model>)), ..models(reviewer) };
    let sum = measure(dir.path(), setup("d5"), 1, models).await.unwrap();
    let all = results(&dir.path().join("out"));
    let case = &all["talk/invoice"];
    assert_eq!((case["found"].as_array().unwrap().len(), case["missed"].as_array().unwrap().len()), (2, 1), "{case}");
    assert!(all.iter().any(|(k, v)| k.starts_with("judge/invoice/memory/") && *v == json!(true)), "{all:?}");
    assert!(sum.judged);
}

#[tokio::test]
async fn tests_run_only_with_python_itself() {
    let python = "python";
    if std::process::Command::new(python).arg("--version").output().is_err() {
        eprintln!("There is no Python here, so nothing was tested.");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.py"), "def one():\n    return 1\n").unwrap();
    let test = |want: u8| format!("import unittest\nfrom a import one\nclass T(unittest.TestCase):\n    def test(self):\n        self.assertEqual(one(), {want})\n");
    for (want, passes) in [(1, true), (2, false)] {
        std::fs::write(dir.path().join("test_result.py"), test(want)).unwrap();
        let (passed, said) = python::tests(python, dir.path(), "test_result").await.unwrap();
        assert_eq!(passed, passes, "{said}");
    }
}
