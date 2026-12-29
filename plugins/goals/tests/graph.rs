//! What is in the graph of a task, and what tells others that it changed.

mod common;
use common::*;
use misan_database::{Database, Woken};
use misan_plugin_goals::*;
use std::path::PathBuf;
use std::time::Duration;

fn pointer(what: &str, name: &str, sum: Option<&str>) -> Pointer {
    Pointer { what: what.into(), name: name.into(), sum: sum.map(Into::into) }
}

#[test]
fn a_task_keeps_its_goals_with_how_each_is_proven() {
    let (_dir, place) = place();
    let goals = open(&place);
    let proofs = [
        Proof::Check { tool: "Bash".into(), command: "cargo test".into(), time: Duration::from_millis(1500) },
        Proof::Measure { pattern: "src/**/*.rs".into(), percent: 100 },
        Proof::Look,
    ];
    let mut wanted = new("a");
    wanted.goals = proofs.iter().enumerate().map(|(i, p)| (format!("Goal {i}"), p.clone())).collect();
    let id = goals.add(&wanted).unwrap();
    // Said twice, it is there once. The same mark for something else is an error, not a loss.
    assert_eq!(goals.add(&wanted).unwrap(), id);
    assert!(goals.add(&NewTask { by: "a".into(), ..new("b") }).is_err());
    assert_eq!(goals.tasks().unwrap().len(), 1);
    let task = open(&place).task(id, "user").unwrap().unwrap();
    let nodes = task.view().graph().unwrap().nodes;
    // Kept in whole seconds, and never less than was asked for.
    let kept = [Proof::Check { tool: "Bash".into(), command: "cargo test".into(), time: Duration::from_secs(2) }, proofs[1].clone(), proofs[2].clone()];
    assert_eq!(nodes.iter().map(|n| n.proof.clone().unwrap()).collect::<Vec<_>>(), kept);
    assert!(nodes.iter().all(|n| n.kind == Kind::Goal && n.state == State::Open));
    let info = task.view().info().unwrap();
    assert_eq!((info.state, info.budget, info.project.as_str()), (TaskState::Waiting, wanted.budget, "/p"));
}

#[test]
fn a_task_that_makes_no_sense_is_refused() {
    let (_dir, place) = place();
    let goals = open(&place);
    let budget = new("x").budget;
    let check = |tool: &str, command: &str, time| Proof::Check { tool: tool.into(), command: command.into(), time };
    let with = |text: &str, proof| NewTask { goals: vec![(text.into(), proof)], ..new("a") };
    for wrong in [
        NewTask { goals: vec![], ..new("a") },
        NewTask { by: "".into(), ..new("a") },
        NewTask { title: " \n".into(), ..new("a") },
        NewTask { budget: Budget { rounds: 0, ..budget }, ..new("a") },
        NewTask { budget: Budget { tokens: 0, ..budget }, ..new("a") },
        NewTask { budget: Budget { time: Duration::ZERO, ..budget }, ..new("a") },
        NewTask { reads: vec![TaskId(77)], ..new("a") },
        with(" ", Proof::Look),
        with("g", check("", "x", LONG)),
        with("g", check("Bash", " ", LONG)),
        with("g", check("Bash", "x", Duration::ZERO)),
        with("g", Proof::Measure { pattern: "".into(), percent: 5 }),
        with("g", Proof::Measure { pattern: "*".into(), percent: 0 }),
        with("g", Proof::Measure { pattern: "*".into(), percent: 101 }),
    ] {
        assert!(goals.add(&wrong).is_err(), "{wrong:?}");
    }
    assert!(goals.tasks().unwrap().is_empty());
    // The largest numbers are no error.
    let most = Budget { rounds: u32::MAX, tokens: u64::MAX, time: Duration::MAX };
    let id = goals.add(&NewTask { budget: most, ..new("a") }).unwrap();
    let kept = goals.task(id, "x").unwrap().unwrap().view().info().unwrap().budget;
    assert!(kept.rounds == u32::MAX && kept.tokens >= i64::MAX as u64 && kept.time > Duration::from_secs(1 << 40));
}

#[test]
fn strange_and_long_texts_are_kept_as_they_are() {
    let (_dir, place) = place();
    let goals = open(&place);
    let id = goals.add(&new("a")).unwrap();
    let task = goals.task(id, "planner").unwrap().unwrap();
    let long = "öß🌰'; DROP TABLE goal_nodes; --\\ $1 %s\r\n".repeat(50_000);
    for (n, text) in [long.as_str(), "'", "\u{202e}x\u{feff}", "NULL", "\\x00"].iter().enumerate() {
        let id = task.add(&node(&n.to_string(), Kind::Fact, text)).unwrap();
        assert_eq!(task.view().node(id).unwrap().unwrap().text, *text);
    }
    // PostgreSQL can't keep a zero. As in saved sessions, a sign stands for it.
    let zero = task.add(&node("zero", Kind::Fact, "a\0b")).unwrap();
    assert_eq!(task.view().node(zero).unwrap().unwrap().text, "a\u{fffd}b");
    assert_eq!(task.add(&node("zero", Kind::Fact, "a\0b")).unwrap(), zero);
    task.set(zero, State::Withdrawn, "a\0b").unwrap();
    task.pause("a\0b").unwrap();
    // A mark is short.
    assert!(task.add(&node(&"x".repeat(5000), Kind::Fact, "x")).is_err());
    assert!(task.add(&node("empty", Kind::Fact, " \n")).is_err());
}

#[test]
fn a_node_says_where_it_comes_from() {
    let (_dir, place) = place();
    let goals = open(&place);
    let task = goals.task(goals.add(&new("a")).unwrap(), "w1").unwrap().unwrap();
    let folders = vec![PathBuf::from("/secret/ö"), PathBuf::from("/p")];
    let wanted = NewNode { from_others: true, folders: folders.clone(), session: Some("s1".into()), ..node("f", Kind::Fact, "x") };
    let kept = task.view().node(task.add(&wanted).unwrap()).unwrap().unwrap();
    assert!(kept.from_others && kept.folders == folders && kept.session.as_deref() == Some("s1"));
    #[cfg(unix)]
    {
        // Under a changed name, nobody would notice that the folder isn't cleared.
        use std::os::unix::ffi::OsStringExt;
        let odd = PathBuf::from(std::ffi::OsString::from_vec(vec![b'/', 0xff]));
        assert!(task.add(&NewNode { folders: vec![odd], ..node("g", Kind::Fact, "x") }).is_err());
    }
}

#[test]
fn nobody_adds_or_closes_a_goal_by_way_of_the_graph() {
    let (_dir, place) = place();
    let goals = open(&place);
    let id = goals.add(&new("a")).unwrap();
    let run = goals.start_next(1).unwrap().unwrap();
    let task = goals.task(id, "planner").unwrap().unwrap();
    let goal = task.view().graph().unwrap().nodes[0].id;
    assert!(task.add(&node("g", Kind::Goal, "Easier")).is_err());
    assert!(task.set(goal, State::Proven, "I say so").is_err());
    assert_eq!(task.view().node(goal).unwrap().unwrap().state, State::Open);
    // So the task isn't done either.
    let why = run.end(&End::Done).unwrap_err().to_string();
    assert!(why.contains("open"), "{why}");
    assert_eq!(task.view().info().unwrap().state, TaskState::Running);
    // Nor does anyone claim an item without being a worker.
    let item = task.add(&node("i", Kind::Item, "x")).unwrap();
    assert!(task.set(item, State::Claimed, "").is_err());
    // Nor get a state of another kind.
    assert!(task.set(item, State::Withdrawn, "x").is_err());
    assert_eq!(task.view().node(item).unwrap().unwrap().state, State::Open);
}

#[test]
fn a_withdrawn_fact_opens_its_goal_again_and_can_still_be_read() {
    let (_dir, place) = place();
    let goals = open(&place);
    let task = goals.task(goals.add(&new("a")).unwrap(), "planner").unwrap().unwrap();
    let goal = task.view().graph().unwrap().nodes[0].id;
    let item = task.add(&NewNode { links: vec![(What::PartOf, goal)], ..node("i", Kind::Item, "i") }).unwrap();
    let fact = task.add(&NewNode { links: vec![(What::Supports, item)], ..node("f", Kind::Fact, "f") }).unwrap();
    task.set(fact, State::Counts, "").unwrap();
    // What a proof does, which is not built yet.
    try_sql(&place, "UPDATE goal_nodes SET state = 'proven' WHERE kind = 'goal'").unwrap();
    // Not without a reason.
    assert!(task.set(fact, State::Withdrawn, " ").is_err());
    let seen = task.view().events(0).unwrap().last().unwrap().id;
    task.set(fact, State::Withdrawn, "The file was another").unwrap();
    task.set(fact, State::Withdrawn, "The file was another").unwrap();
    assert_eq!(task.view().node(goal).unwrap().unwrap().state, State::Open);
    let kept = task.view().node(fact).unwrap().unwrap();
    assert_eq!((kept.state, kept.text.as_str(), kept.why.as_str()), (State::Withdrawn, "f", "The file was another"));
    let news = task.view().events(seen).unwrap();
    let news: Vec<_> = news.iter().map(|e| (e.what.as_str(), e.node, e.who.as_str())).collect();
    assert_eq!(news, [("withdrawn", Some(fact), "planner"), ("open", Some(goal), "planner")]);
}

#[test]
fn links_run_in_no_circle_and_are_there_once() {
    let (_dir, place) = place();
    let goals = open(&place);
    let task = goals.task(goals.add(&new("a")).unwrap(), "p").unwrap().unwrap();
    let ids: Vec<NodeId> = (0..3).map(|n| task.add(&node(&n.to_string(), Kind::Item, "x")).unwrap()).collect();
    task.link(ids[0], What::PartOf, ids[1]).unwrap();
    task.link(ids[0], What::PartOf, ids[1]).unwrap();
    task.link(ids[1], What::PartOf, ids[2]).unwrap();
    for (a, b) in [(2, 0), (1, 0), (1, 1)] {
        assert!(task.link(ids[a], What::PartOf, ids[b]).is_err());
    }
    assert!(task.link(ids[0], What::PartOf, NodeId(999)).is_err());
    assert_eq!(task.view().graph().unwrap().links.len(), 2);
}

#[test]
fn the_map_shows_what_was_looked_at_in_which_version_and_holds_no_content() {
    let (_dir, place) = place();
    let goals = open(&place);
    let task = goals.task(goals.add(&new("a")).unwrap(), "p").unwrap().unwrap();
    let item = task.add(&node("i", Kind::Item, "Check all")).unwrap();
    let fact = task.add(&node("f", Kind::Fact, "a is fine")).unwrap();
    let (old, now) = ("a".repeat(64), "b".repeat(64));
    let all = [pointer("file", "/p/a.rs", None), pointer("page", "https://example.com/?q=ö", None), pointer("service", "db:5432", None)];
    task.about(item, &all).unwrap();
    task.about(item, &all).unwrap();
    task.about(fact, &[pointer("file", "/p/a.rs", Some(&old))]).unwrap();
    // Named again without a version, it was still looked at.
    task.about(fact, &[pointer("file", "/p/a.rs", None)]).unwrap();
    let graph = task.view().graph().unwrap();
    assert_eq!(graph.things.len(), 3);
    let checked = |sum: &str| {
        let graph = task.view().graph().unwrap();
        graph.things.iter().filter(|t| graph.is_checked(t, sum)).map(|t| t.name.clone()).collect::<Vec<_>>()
    };
    assert_eq!(checked(&old), ["/p/a.rs"]);
    // The file changed since, so it counts as not looked at.
    assert!(checked(&now).is_empty());
    task.about(fact, &[pointer("file", "/p/a.rs", Some(&now))]).unwrap();
    assert_eq!(checked(&now), ["/p/a.rs"]);
    // What was withdrawn covers nothing.
    task.set(fact, State::Withdrawn, "wrong").unwrap();
    assert!(checked(&now).is_empty());
    // Text in place of a checksum, or of a name, is refused.
    let secret = "password = walnut\n".repeat(10);
    for wrong in [
        pointer("file", "/p/a.rs", Some("password = walnut")), pointer("file", "/p/a.rs", Some("")),
        pointer("file", "/p/a.rs", Some(&"A".repeat(64))), pointer("file", &secret, None), pointer("file", "", None),
        pointer("file", &"x".repeat(5000), None), pointer("", "x", None), pointer(&"x".repeat(99), "x", None),
    ] {
        assert!(task.about(item, std::slice::from_ref(&wrong)).is_err(), "{wrong:?}");
    }
    assert_eq!(task.view().graph().unwrap().things.len(), 3);
}

#[test]
fn a_change_wakes_others_and_none_is_missed() {
    let (_dir, place) = place();
    let goals = open(&place);
    let id = goals.add(&new("a")).unwrap();
    let mut ear = Database::open(place.clone()).unwrap().listen(CHANNEL).unwrap();
    let task = goals.task(id, "w").unwrap().unwrap();
    task.add(&node("0", Kind::Item, "x")).unwrap();
    assert_eq!(ear.wait(LONG).unwrap(), Woken::By(id.to_string()));
    let reader = goals.task(id, "planner").unwrap().unwrap();
    let seen = reader.news().unwrap().last().unwrap().id;
    reader.seen(seen).unwrap();
    assert!(reader.news().unwrap().is_empty());
    // Many write at once while one reads. Whoever goes on after the last number that they saw must have seen all before it.
    let mut heard = 0;
    std::thread::scope(|s| {
        let all: Vec<_> = (0..6).map(|n| {
            let place = &place;
            s.spawn(move || {
                let task = open(place).task(id, "w").unwrap().unwrap();
                (0..40).for_each(|i| _ = task.add(&node(&format!("{n} {i}"), Kind::Fact, "x")).unwrap());
            })
        }).collect();
        loop {
            let is_over = all.iter().all(|t| t.is_finished());
            let news = reader.news().unwrap();
            heard += news.len();
            if let Some(last) = news.last() { reader.seen(last.id).unwrap() } else if is_over { break }
        }
    });
    assert_eq!(heard, 240);
    // Where the reader is, is known after a restart. It never goes back, not even by mistake.
    reader.seen(1).unwrap();
    assert!(open(&place).task(id, "planner").unwrap().unwrap().news().unwrap().is_empty());
}

#[test]
fn a_step_that_is_done_again_after_the_line_broke_is_done_once() {
    let (_dir, place) = place();
    let goals = open(&place);
    let task = goals.task(goals.add(&new("a")).unwrap(), "w").unwrap().unwrap();
    std::thread::scope(|s| {
        let writes = s.spawn(|| {
            for n in 0..400 {
                let new = node(&n.to_string(), Kind::Fact, "x");
                // As a caller does that was told that the line is gone.
                let id = (0..100).find_map(|_| task.add(&new).ok()).unwrap();
                (0..100).find_map(|_| task.set(id, State::Counts, "").ok()).unwrap();
            }
        });
        while !writes.is_finished() {
            std::thread::sleep(Duration::from_millis(25));
            cut(&place);
        }
    });
    assert_eq!(count(&place, "SELECT count(*) FROM goal_nodes WHERE state = 'counts'"), 400);
    assert_eq!(count(&place, "SELECT count(*) FROM goal_events WHERE what = 'added'"), 400);
    assert_eq!(count(&place, "SELECT count(*) FROM goal_events WHERE what = 'counts'"), 400);
}
