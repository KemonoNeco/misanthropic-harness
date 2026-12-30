//! Which states there are is up to the database, whatever a program asks for.

mod common;
use common::*;
use misan_plugin_goals::*;

/// Written out here once more, so that a change of the tables is noticed.
const MAY: [(&str, &[&str]); 6] = [
    ("goal", &["open", "proven", "dropped"]),
    ("criterion", &["open", "proven", "dropped"]),
    ("item", &["open", "claimed", "reported", "done", "blocked", "out_of_steps", "stopped", "dropped"]),
    ("fact", &["reported", "counts", "turned_down", "withdrawn"]),
    ("hint", &["open", "used", "withdrawn"]),
    ("digest", &["kept"]),
];

#[test]
fn the_database_refuses_each_state_that_a_kind_can_not_have() {
    let (_dir, place) = place();
    let goals = open(&place);
    let task = goals.add(&new("a")).unwrap();
    let kinds: Vec<&str> = Kind::ALL.iter().map(|k| k.name()).collect();
    assert_eq!(kinds, MAY.map(|(k, _)| k));
    let mut states: Vec<&str> = State::ALL.iter().map(|s| s.name()).collect();
    // Every state of the table is known here, and the other way round.
    let mut all: Vec<&str> = MAY.iter().flat_map(|(_, s)| s.iter().copied()).collect();
    states.sort_unstable();
    all.sort_unstable();
    all.dedup();
    assert_eq!(states, all);
    // And what no kind has.
    states.extend(["", "OPEN", "open ", "unknown"]);
    kinds.iter().chain(&["", "Goal", "unknown"]).for_each(|kind| {
        for state in &states {
            let is_right = MAY.iter().any(|(k, s)| k == kind && s.contains(state));
            let by = format!("{kind} {state}");
            let sql = format!("INSERT INTO goal_nodes(task, by, kind, state, text) VALUES({task}, 'i {by}', '{kind}', '{state}', 'x')");
            let done = try_sql(&place, &sql);
            assert_eq!(done.is_ok(), is_right, "a new {by}: {done:?}");
            // 23514 is a check of the table that failed. Another error would say nothing.
            assert!(is_right || done.unwrap_err().to_string().contains("23514"), "{by}");
            // The same for one that is there.
            let Some((_, may)) = MAY.iter().find(|(k, _)| k == kind) else { continue };
            let sql = format!("INSERT INTO goal_nodes(task, by, kind, state, text) VALUES({task}, 'u {by}', '{kind}', '{}', 'x')", may[0]);
            try_sql(&place, &sql).unwrap();
            let done = try_sql(&place, &format!("UPDATE goal_nodes SET state = '{state}' WHERE by = 'u {by}'"));
            assert_eq!(done.is_ok(), is_right, "changed to {by}: {done:?}");
        }
    });
    for sql in ["INSERT INTO goal_nodes(task, by, kind, state, text) VALUES(1, 'n', 'goal', NULL, 'x')", "UPDATE goal_nodes SET kind = NULL"] {
        assert!(try_sql(&place, sql).unwrap_err().to_string().contains("23502"));
    }
    // All of them can be read.
    let graph = goals.task(task, "user").unwrap().unwrap().view().graph().unwrap();
    assert_eq!(graph.nodes.len(), 1 + MAY.iter().map(|(_, s)| s.len()).sum::<usize>() + MAY.iter().map(|_| states.len()).sum::<usize>());
}

#[test]
fn a_task_has_only_the_states_that_it_can_have() {
    let (_dir, place) = place();
    let task = open(&place).add(&new("a")).unwrap();
    for state in ["waiting", "running", "paused", "done", "blocked", "needs_user", "out_of_budget", "stopped", "open", "", "Done"] {
        let (is_known, again) = (TaskState::ALL.iter().any(|s| s.name() == state), format!("UPDATE goal_tasks SET state = 'waiting' WHERE id = {task}"));
        let done = try_sql(&place, &format!("UPDATE goal_tasks SET state = '{state}' WHERE id = {task}"));
        assert_eq!(done.is_ok(), is_known, "{state}");
        try_sql(&place, &again).unwrap();
    }
}
