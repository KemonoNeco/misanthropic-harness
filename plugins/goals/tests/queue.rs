//! Tasks wait for their turn, and one can read the graph of an earlier one, but never change it.

mod common;
use common::*;
use misan_database::Database;
use misan_plugin_goals::*;
use std::sync::Mutex;

#[test]
fn three_tasks_with_room_for_one_start_in_their_order() {
    let (_dir, place) = place();
    let goals = open(&place);
    let ids: Vec<TaskId> = ["a", "b", "c"].iter().map(|t| goals.add(&new(t)).unwrap()).collect();
    let mut started = vec![];
    while let Some(run) = goals.start_next(1).unwrap() {
        started.push(run.task().id());
        // Neither this program nor another starts one more meanwhile.
        assert!(goals.start_next(1).unwrap().is_none());
        assert!(open(&place).start_next(1).unwrap().is_none());
        let running = goals.tasks().unwrap().iter().filter(|t| t.state == TaskState::Running).count();
        assert_eq!(running, 1);
        run.end(&End::Blocked("no more to do".into())).unwrap();
    }
    assert_eq!(started, ids);
    let first = &goals.tasks().unwrap()[0];
    assert_eq!((first.state, first.why.as_str()), (TaskState::Blocked, "no more to do"));
    assert!(first.began.is_some() && first.ended.is_some());
}

#[test]
fn many_programs_start_no_task_twice_and_no_more_than_there_is_room_for() {
    let (_dir, place) = place();
    let goals = open(&place);
    let ids: Vec<TaskId> = (0..5).map(|n| goals.add(&new(&n.to_string())).unwrap()).collect();
    let runs = Mutex::new(vec![]);
    std::thread::scope(|s| {
        for _ in 0..6 {
            s.spawn(|| runs.lock().unwrap().extend(open(&place).start_next(3).unwrap()));
        }
    });
    let runs = runs.into_inner().unwrap();
    let mut started: Vec<TaskId> = runs.iter().map(|r| r.task().id()).collect();
    started.sort_unstable();
    assert_eq!(started, ids[..3]);
}

#[test]
fn the_graph_of_an_earlier_task_can_be_read_and_never_changed() {
    let (_dir, place) = place();
    let goals = open(&place);
    let old = goals.add(&new("old")).unwrap();
    let run = goals.start_next(1).unwrap().unwrap();
    let task = run.task();
    let item = task.add(&node("i", Kind::Item, "Look at a.rs")).unwrap();
    let links = vec![(What::Supports, item)];
    let fact = task.add(&NewNode { links, ..node("f", Kind::Fact, "It has a bug") }).unwrap();
    let sum = "ab".repeat(32);
    task.about(fact, &[Pointer { what: "file".into(), name: "/p/a.rs".into(), sum: Some(sum.clone()) }]).unwrap();
    // One row in each of the tables that nothing fills so far.
    let goal = task.view().graph().unwrap().nodes[0].id;
    for sql in [
        format!("INSERT INTO goal_calls(task, by, node, session, tool, input, output) VALUES({old}, 'c', {item}, 's', 'Bash', '', '')"),
        format!("INSERT INTO goal_evidence SELECT {old}, {fact}, id FROM goal_calls"),
        format!("INSERT INTO goal_results(task, by, proof, passed) SELECT {old}, 'r', id, TRUE FROM goal_proofs WHERE node = {goal}"),
        format!("INSERT INTO goal_frozen VALUES({old}, '/p', '/p/t.rs', '{sum}')"),
        format!("INSERT INTO goal_limits(task, by, words, rule, state) VALUES({old}, 'l', 'w', 'r', 'on')"),
    ] {
        try_sql(&place, &sql).unwrap();
    }
    run.end(&End::Stopped).unwrap();
    drop(run);

    let other = goals.add(&new("other")).unwrap();
    let id = goals.add(&NewTask { reads: vec![old], ..new("later") }).unwrap();
    let later = goals.task(id, "planner").unwrap().unwrap();
    // It reads the one that the user named, and no other.
    let view = later.earlier(old).unwrap().unwrap();
    assert!(later.earlier(other).unwrap().is_none() && later.earlier(id).unwrap().is_none());
    let before = view.graph().unwrap();
    assert_eq!(before.nodes.iter().map(|n| n.text.as_str()).collect::<Vec<_>>(), ["All tests pass", "Look at a.rs", "It has a bug"]);
    assert_eq!((before.links.len(), before.things.len()), (1, 1));
    assert_eq!(view.node(fact).unwrap().unwrap().text, "It has a bug");
    assert_eq!(view.info().unwrap().title, "old");

    // Through its own handle, the later one reaches no node of the earlier one.
    later.add(&node("own", Kind::Item, "own")).unwrap();
    assert!(later.set(item, State::Dropped, "").is_err());
    assert!(later.add(&NewNode { links: vec![(What::PartOf, item)], ..node("x", Kind::Item, "x") }).is_err());
    assert!(later.link(fact, What::Supports, item).is_err());
    assert!(later.about(fact, &[]).is_err());
    assert!(later.view().node(fact).unwrap().is_none());
    // Nor does a handle for the earlier one change it.
    let theirs = goals.task(old, "planner").unwrap().unwrap();
    for refused in [
        theirs.add(&node("y", Kind::Fact, "y")).map(|_| ()),
        theirs.set(fact, State::Withdrawn, "wrong"),
        theirs.link(fact, What::About, item),
        theirs.about(fact, &[Pointer { what: "file".into(), name: "b".into(), sum: None }]),
        theirs.end(&End::Done),
        theirs.pause(""),
    ] {
        let why = refused.unwrap_err().to_string();
        assert!(why.contains("stopped"), "{why}");
    }
    // Nor SQL that heeds nothing: every table of the graph, every way.
    let tables = ["nodes", "links", "proofs", "results", "things", "about", "calls", "evidence", "frozen", "limits", "claims", "events"];
    for table in tables {
        let all = [
            format!("INSERT INTO goal_{table} SELECT * FROM goal_{table} WHERE task = {old} LIMIT 1"),
            format!("INSERT INTO goal_{table} OVERRIDING SYSTEM VALUE SELECT * FROM goal_{table} WHERE task = {old} LIMIT 1"),
            format!("UPDATE goal_{table} SET task = task WHERE task = {old}"),
            format!("UPDATE goal_{table} SET task = {id} WHERE task = {old}"),
            format!("DELETE FROM goal_{table} WHERE task = {old}"),
            format!("TRUNCATE goal_{table} CASCADE"),
        ];
        let has_one = count(&place, &format!("SELECT count(*) FROM goal_{table} WHERE task = {old}")) > 0;
        assert!(has_one || table == "claims", "{table}");
        for sql in all {
            let done = try_sql(&place, &sql);
            // A statement that finds no row does nothing.
            if !has_one && !sql.starts_with("TRUNCATE") { continue }
            let why = done.expect_err(&sql).to_string();
            assert!(why.contains("MG001") || why.contains("428C9"), "{sql}: {why}");
        }
    }
    let row = format!("INSERT INTO goal_nodes(task, by, kind, state, text) VALUES({old}, 'z', 'fact', 'counts', 'z')");
    assert!(try_sql(&place, &row).unwrap_err().to_string().contains("MG001"));
    for sql in ["title = 'x'", "why = 'x'", "state = 'done'", "state = 'running'", "tokens = 5", "reads = '{}'"] {
        let sql = format!("UPDATE goal_tasks SET {sql} WHERE id = {old}");
        assert!(try_sql(&place, &sql).unwrap_err().to_string().contains("MG001"), "{sql}");
    }
    assert!(try_sql(&place, "TRUNCATE goal_tasks CASCADE").is_err());
    assert_eq!(view.graph().unwrap(), before);
    assert_eq!(view.info().unwrap().state, TaskState::Stopped);

    // Only the user can go on with it.
    theirs.go_on().unwrap();
    theirs.set(fact, State::Withdrawn, "wrong").unwrap();
}

#[test]
fn a_task_of_a_program_that_crashed_waits_for_the_user_and_gives_its_room_free() {
    let (_dir, place) = place();
    let one = open(&place);
    let (a, b) = (one.add(&new("a")).unwrap(), one.add(&new("b")).unwrap());
    let run = one.start_next(1).unwrap().unwrap();
    // While it runs, another program that is started leaves it alone.
    let two = open(&place);
    let state = |id| two.task(id, "x").unwrap().unwrap().view().info().unwrap().state;
    assert_eq!(state(a), TaskState::Running);
    // Also right after the line broke.
    cut(&place);
    one.tasks().unwrap();
    let two_more = open(&place);
    assert_eq!(state(a), TaskState::Running);
    assert!(two_more.start_next(1).unwrap().is_none());
    // Its lock goes with the program.
    drop(run);
    let three = open(&place);
    assert_eq!(state(a), TaskState::Paused);
    let run = three.start_next(1).unwrap().unwrap();
    assert_eq!(run.task().id(), b);
    // The user says to go on. It was there first, so it is the next.
    let c = three.add(&new("c")).unwrap();
    three.task(a, "user").unwrap().unwrap().go_on().unwrap();
    run.end(&End::Stopped).unwrap();
    drop(run);
    let run = three.start_next(1).unwrap().unwrap();
    assert_eq!(run.task().id(), a);
    run.end(&End::NeedsUser("Which one?".into())).unwrap();
    drop(run);
    assert_eq!(three.start_next(1).unwrap().unwrap().task().id(), c);
}

#[test]
fn a_program_that_lost_its_task_can_not_end_it() {
    let (_dir, place) = place();
    let one = open(&place);
    let id = one.add(&new("a")).unwrap();
    let run = one.start_next(1).unwrap().unwrap();
    // The line is gone, and another program takes the task for left behind.
    cut(&place);
    let two = open(&place);
    assert_eq!(two.task(id, "x").unwrap().unwrap().view().info().unwrap().state, TaskState::Paused);
    assert!(matches!(run.end(&End::Blocked("x".into())), Err(Error::Taken(_))));
    assert!(run.check().is_err());
    assert_eq!(two.task(id, "x").unwrap().unwrap().view().info().unwrap().state, TaskState::Paused);
}

#[test]
fn a_deleted_task_is_gone_with_all_that_belongs_to_it() {
    let (_dir, place) = place();
    let goals = open(&place);
    let id = goals.add(&new("a")).unwrap();
    let kept = goals.add(&NewTask { reads: vec![id], ..new("b") }).unwrap();
    let run = goals.start_next(1).unwrap().unwrap();
    let item = run.task().add(&node("i", Kind::Item, "marker-walnut-7731")).unwrap();
    run.task().about(item, &[Pointer { what: "file".into(), name: "/p/a".into(), sum: None }]).unwrap();
    let _claim = run.task().worker("w").unwrap().take(LONG, &[]).unwrap().unwrap();
    let why = goals.delete(id).unwrap_err().to_string();
    assert!(why.contains("runs"), "{why}");
    run.end(&End::Stopped).unwrap();
    goals.delete(id).unwrap();
    goals.delete(id).unwrap();
    assert!(goals.task(id, "x").unwrap().is_none());
    assert!(run.task().add(&node("j", Kind::Item, "j")).is_err());
    for table in ["nodes", "events", "claims", "about", "things", "proofs"] {
        assert_eq!(count(&place, &format!("SELECT count(*) FROM goal_{table} WHERE task = {id}")), 0, "{table}");
    }
    let later = goals.task(kept, "x").unwrap().unwrap();
    assert!(later.earlier(id).unwrap().is_none());
    assert_eq!(later.view().graph().unwrap().nodes.len(), 1);
    // Every table with text is written anew, so that none of it stays in the files.
    let left = Database::open(place.clone()).unwrap().look(|w| w.rows("SELECT of FROM deletions", &[])).unwrap();
    assert!(left.is_empty(), "{:?}", left.iter().map(|r| r.get::<_, String>(0)).collect::<Vec<_>>());
    let files = misan_database::testing::files(&place);
    let holds = |f: std::io::Result<std::fs::DirEntry>| std::fs::read(f.unwrap().path()).unwrap_or_default().windows(18).any(|w| w == b"marker-walnut-7731");
    assert!(!std::fs::read_dir(files).unwrap().any(holds));
}

#[test]
fn a_task_that_was_paused_and_goes_on_neither_blocks_the_others_nor_runs_twice() {
    let (_dir, place) = place();
    let (one, two) = (open(&place), open(&place));
    let (a, b, c) = (one.add(&new("a")).unwrap(), one.add(&new("b")).unwrap(), one.add(&new("c")).unwrap());
    let run = one.start_next(2).unwrap().unwrap();
    assert_eq!(run.task().id(), a);
    run.check().unwrap();
    let theirs = two.task(a, "user").unwrap().unwrap();
    theirs.pause("").unwrap();
    // Whoever runs it hears that it doesn't run any more, also when they only look after the user said to go on.
    let why = run.check().unwrap_err().to_string();
    assert!(why.contains("paused"), "{why}");
    theirs.go_on().unwrap();
    let why = run.check().unwrap_err().to_string();
    assert!(why.contains("waiting"), "{why}");
    // As long as they have it, it keeps its place. The other place is for the next one.
    let next = two.start_next(2).unwrap().expect("there is room for b");
    assert_eq!(next.task().id(), b);
    assert!(two.start_next(2).unwrap().is_none() && one.start_next(2).unwrap().is_none());
    // Given back, it is the first in line again.
    drop(run);
    let again = one.start_next(2).unwrap().unwrap();
    assert_eq!(again.task().id(), a);
    again.check().unwrap();
    next.end(&End::Stopped).unwrap();
    // One that has ended still can be asked about.
    assert!(next.check().unwrap_err().to_string().contains("stopped"));
    assert_eq!(one.start_next(2).unwrap().unwrap().task().id(), c);
}

#[test]
fn a_paused_task_keeps_its_room_until_its_workers_are_done() {
    let (_dir, place) = place();
    let goals = open(&place);
    let (a, b) = (goals.add(&new("a")).unwrap(), goals.add(&new("b")).unwrap());
    let run = goals.start_next(1).unwrap().unwrap();
    let task = goals.task(a, "user").unwrap().unwrap();
    task.add(&node("i", Kind::Item, "i")).unwrap();
    task.add(&node("j", Kind::Item, "j")).unwrap();
    let claim = task.worker("w").unwrap().take(LONG, &[]).unwrap().unwrap();
    task.pause("").unwrap();
    drop(run);
    assert!(goals.start_next(1).unwrap().is_none());
    // It needs no second room for itself.
    task.go_on().unwrap();
    let run = goals.start_next(1).unwrap().unwrap();
    assert_eq!(run.task().id(), a);
    task.pause("").unwrap();
    claim.end(Left::Done, "").unwrap();
    let next = goals.start_next(1).unwrap().unwrap();
    assert_eq!(next.task().id(), b);
    next.end(&End::Stopped).unwrap();
    // A worker who crashed keeps it only until their time is over.
    task.go_on().unwrap();
    drop(run);
    let _run = goals.start_next(1).unwrap().unwrap();
    let c = goals.add(&new("c")).unwrap();
    let time = std::time::Duration::from_secs(2);
    task.worker("w").unwrap().take(time, &[]).unwrap().unwrap();
    task.pause("").unwrap();
    assert!(goals.start_next(1).unwrap().is_none());
    std::thread::sleep(time);
    assert_eq!(goals.start_next(1).unwrap().unwrap().task().id(), c);
}
