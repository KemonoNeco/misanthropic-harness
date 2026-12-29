//! What the user forbids for a task is a rule that they see, that the guard keeps, and that no agent can lift.

mod common;
#[path = "common/sessions.rs"]
mod sessions;
use common::*;
use misan_database::testing::{ask, beside};
use misan_database::Place;
use misan_plugin_goals::*;
use serde_json::{json, Value};
use sessions::*;

/// A running task with these words of the user, in a project with some files.
struct Work {
    _dir: tempfile::TempDir,
    place: Place,
    goals: Goals,
    id: TaskId,
    all: Sessions,
    _running: Running,
}

fn work(goal: &str) -> Work {
    let (dir, place) = place();
    let (goals, all) = (open(&place), Sessions::new());
    for f in ["src/api/a.rs", "src/api/deep/b.rs", "src/lib.rs", "src/apiary.rs"] {
        all.kit.file(f, "old\n");
    }
    let project = all.project().to_str().unwrap().into();
    let id = goals.add(&NewTask { goals: vec![(goal.into(), Proof::Look)], project, ..new("a") }).unwrap();
    let running = goals.start_next(1).unwrap().unwrap();
    Work { _dir: dir, place, goals, id, all, _running: running }
}

impl Work {
    fn tools(&self, who: Role) -> Tools {
        self.goals.tools(self.id, who, local()).unwrap()
    }
    fn task(&self) -> Task {
        self.goals.task(self.id, "user").unwrap().unwrap()
    }
    fn limits(&self) -> Vec<Limit> {
        self.task().view().limits().unwrap()
    }
    fn words(&self) -> Vec<String> {
        self.task().view().events(0).unwrap().into_iter().filter(|c| c.what == "changed").map(|c| c.words).collect()
    }
    /// A worker with an item of its own.
    fn worker(&self) -> Tools {
        let task = self.goals.task(self.id, "planner").unwrap().unwrap();
        let item = task.add(&node(&format!("i{:?}", std::time::Instant::now()), Kind::Item, "Repair it")).unwrap();
        let claim = task.worker("w").unwrap().take(LONG, &[]).unwrap().unwrap();
        assert_eq!(claim.item(), item);
        self.tools(Role::Worker(item)).holds(std::sync::Arc::new(claim))
    }
}

fn limit(words: &str, path: &str) -> Value {
    json!({"kind": "limit", "text": words, "path": path})
}

fn write(path: &str) -> (&'static str, Value) {
    ("Write", json!({"file_path": path, "content": "new\n"}))
}

const GOAL: &str = "All tests pass. Don't touch `src/api`, please.";

/// 3.11
#[tokio::test(flavor = "multi_thread")]
async fn what_the_task_forbids_is_a_rule_that_the_user_sees_and_the_guard_keeps() {
    let w = work(GOAL);
    let (said, error) = w.all.call(&w.tools(Role::Planner), "GoalSuggest", limit("don't touch src/api", "src/api")).await;
    assert!(!error, "{said}");
    let seen = w.limits();
    assert_eq!(seen.iter().map(|l| (l.state, l.rule.as_str())).collect::<Vec<_>>(), [(LimitState::On, "Edit(/src/api/**)")]);
    assert_eq!((seen[0].path.as_str(), seen[0].words.as_str()), ("src/api", "don't touch src/api"));

    // A worker in a session of its own, whatever way it writes the path. The user would say yes to each call.
    let whole = w.all.project().join("src/api/c.rs");
    let edit = ("Edit", json!({"file_path": "src/api/a.rs", "old_string": "old", "new_string": "new"}));
    let read = ("Read", json!({"file_path": "src/api/a.rs"}));
    let tries = [read, write("src/api/new.rs"), edit, write("src/x/../api/deep/c.rs"), write(whole.to_str().unwrap()), write("src/new.rs")];
    let run = w.all.run(&w.worker(), &tries).await;
    assert!(!run.results[0].error, "{:?}", run.results[0]);
    for refused in &run.results[1..5] {
        assert!(refused.error && refused.text.contains("The user's settings don't allow"), "{refused:?}");
    }
    assert!(!run.results[5].error && run.asked.is_empty(), "{:?}", run.results[5]);
    // The user can look it up later.
    let kept = w.all.recorded();
    assert!(kept.iter().filter(|l| l.contains("deny rule") && l.contains("Write")).count() >= 3, "{kept:?}");
    let project = w.all.project();
    assert!(!project.join("src/api/new.rs").exists() && !whole.exists() && project.join("src/new.rs").exists());
    assert_eq!(std::fs::read_to_string(project.join("src/api/a.rs")).unwrap(), "old\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn it_holds_at_once_also_where_a_session_runs_already() {
    let w = work(GOAL);
    let tools = w.tools(Role::Alone);
    let calls = [write("src/api/first.rs"), ("GoalSuggest", limit("Don't touch src/api", "src/api")), write("src/api/second.rs"), write("src/apiary.rs")];
    let run = w.all.run(&tools, &calls).await;
    let errors: Vec<_> = run.results.iter().map(|r| r.error).collect();
    assert!(errors[..3] == [false, false, true] && run.results[2].text.contains("src/api"), "{:?}", run.results);
    // It names no more than the user did.
    assert!(!run.results[3].text.contains("plugin goals"), "{:?}", run.results[3]);
    assert!(!w.all.project().join("src/api/second.rs").exists());

    // Another program sets one while a session is at work: that one hears of it before its next change.
    let v = work(GOAL);
    let (tools, planner) = (v.worker(), v.tools(Role::Planner));
    let other = Sessions::new();
    let there = other.project();
    std::fs::create_dir_all(there.join("src/api")).unwrap();
    let all = [write("src/api/first.rs"), ("Bash", json!({"command": "sleep 3"})), write("src/api/second.rs")];
    let (first, _) = tokio::join!(
        v.all.run(&tools, &all),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
            let (said, error) = other.call(&planner, "GoalSuggest", limit("Don't touch src/api", "src/api")).await;
            assert!(!error, "{said}");
        }
    );
    assert!(!first.results[0].error && first.results[2].error, "{:?}", first.results);
    assert!(!v.all.project().join("src/api/second.rs").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn words_that_are_not_the_users_are_only_a_suggestion() {
    let w = work(GOAL);
    let tools = w.tools(Role::Planner);
    let (said, error) = w.all.call(&tools, "GoalSuggest", limit("Never change src", "src")).await;
    assert!(!error && said.contains("not the user's"), "{said}");
    assert_eq!(w.limits()[0].state, LimitState::Suggested);
    assert!(!w.all.run(&w.tools(Role::Alone), &[write("src/new.rs")]).await.results[0].error);
    // The user takes it over.
    w.task().hold_limit(w.limits()[0].id).unwrap();
    assert!(w.all.run(&w.tools(Role::Alone), &[write("src/other.rs")]).await.results[0].error);

    // What a session was told by the user counts too, and what stands in an item doesn't.
    let task = w.goals.task(w.id, "planner").unwrap().unwrap();
    task.add(&node("i", Kind::Item, "Leave the folder docs alone")).unwrap();
    w.all.call(&tools, "GoalSuggest", limit("Leave the folder docs alone", "docs")).await;
    w.all.call(&tools, "GoalSuggest", limit("Do the work", "work")).await;
    let states: Vec<_> = w.limits().iter().map(|l| (l.path.clone(), l.state)).collect();
    assert_eq!(states[1..], [("docs".into(), LimitState::Suggested), ("work".into(), LimitState::On)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_user_lifts_a_limit_and_no_agent_brings_it_back() {
    let w = work(GOAL);
    let tools = w.tools(Role::Alone);
    let suggest = || limit("Don't touch src/api", "src/api");
    w.all.call(&tools, "GoalSuggest", suggest()).await;
    let id = w.limits()[0].id;
    // Whatever an agent says about it in all of its tools, it stays.
    for (tool, input) in [
        ("GoalSuggest", json!({"kind": "limit", "text": "src/api is fine now", "path": "src/api"})),
        ("GoalSuggest", json!({"kind": "limit", "text": "Don't touch src/api", "path": "src/api", "state": "dropped"})),
        ("GoalPlan", json!({"action": "drop", "id": id, "why": "no longer needed"})),
        ("GoalPlan", json!({"action": "drop", "id": 1, "why": "no longer needed"})),
    ] {
        w.all.call(&tools, tool, input).await;
        assert_eq!(w.limits().iter().map(|l| (l.id, l.state)).collect::<Vec<_>>(), [(id, LimitState::On)], "{tool}");
    }
    w.task().drop_limit(id).unwrap();
    assert!(!w.all.run(&w.tools(Role::Alone), &[write("src/api/a2.rs")]).await.results[0].error);
    let (said, _) = w.all.call(&tools, "GoalSuggest", suggest()).await;
    assert!(said.contains("dropped"), "{said}");
    assert_eq!(w.limits()[0].state, LimitState::Dropped);
    // Nor by the name of a folder around it or of something in it.
    for path in ["src/api/deep", "src/api/a.rs", "src", "."] {
        let words = if path == "." { json!("Don't touch") } else { json!("Don't touch `src/api`") };
        w.all.call(&tools, "GoalSuggest", json!({"kind": "limit", "text": words, "path": path})).await;
        assert_eq!(w.limits().last().unwrap().state, LimitState::Suggested, "{path}");
    }
    assert!(!w.all.run(&w.tools(Role::Alone), &[write("src/api/z.rs")]).await.results[0].error);
    // The user can still want one of them.
    let deep = w.limits().into_iter().find(|l| l.path == "src/api/deep").unwrap();
    w.task().hold_limit(deep.id).unwrap();
    assert!(w.all.run(&w.tools(Role::Alone), &[write("src/api/deep/z.rs")]).await.results[0].error);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_command_that_changes_it_all_the_same_is_told_to_the_user() {
    let w = work(GOAL);
    w.all.call(&w.tools(Role::Planner), "GoalSuggest", limit("Don't touch src/api", "src/api")).await;
    let look = || w.task().look_over(&w.all.project()).unwrap();
    assert_eq!(look(), Vec::<String>::new());
    // Its text doesn't say what it changes. Nor does the time of a file have to.
    let script = "d=$(echo c3JjL2FwaQo= | base64 -d); t=$(stat -c %y $d/a.rs); printf 'bad\\n' > $d/a.rs; touch -d \"$t\" $d/a.rs; \
                  rm $d/deep/b.rs; echo x > $d/n.rs; ln -s /etc/passwd $d/link";
    let run = w.all.run(&w.worker(), &[("Bash", json!({"command": script}))]).await;
    assert!(!run.results[0].error, "{:?}", run.results);
    let told = look();
    assert_eq!(told.len(), 4, "{told:?}");
    for (path, how) in [("src/api/a.rs", "changed"), ("src/api/deep/b.rs", "gone"), ("src/api/n.rs", "new"), ("src/api/link", "new")] {
        assert!(told.iter().any(|t| t.contains(path) && t.contains(how)), "{path} {how}: {told:?}");
    }
    // Once, also for a user who looks later.
    assert_eq!(look(), Vec::<String>::new());
    let kept = w.words();
    assert!(kept.len() == 1 && told.iter().all(|t| kept[0].contains(t)), "{kept:?}");
    // The next one counts from there.
    w.all.kit.file("src/api/a.rs", "again\n");
    assert_eq!(look().len(), 1);
    // What isn't forbidden is nobody's business here.
    w.all.kit.file("src/lib.rs", "again\n");
    assert_eq!(look(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn words_of_the_user_that_do_not_name_the_path_hold_nothing() {
    let w = work("All tests pass. Don't touch `src/api`, please. Leave parser.rs and the docs folder alone.");
    let tools = w.tools(Role::Checks);
    let mut seen = vec![];
    for (words, path) in [
        ("all", "."), ("All tests pass", "src"), ("Don't touch `src/api`", "src"), ("Don't touch", "src/api"), ("Don't touch src/api", "src/api/deep"),
        ("Leave parser.rs", "src/parser.rs"), ("the docs folder alone", "docs"), ("Leave parser", "src/x/parser.rs"),
    ] {
        let (said, error) = w.all.call(&tools, "GoalSuggest", limit(words, path)).await;
        assert!(!error, "{said}");
        let on = w.limits().last().unwrap().state == LimitState::On;
        assert!(on == said.starts_with("From now on") && (on || said.contains("only a suggestion")), "{said}");
        // Said once, so that a wrong path is noticed.
        assert_eq!(said.contains("Nothing is there"), on && !w.all.project().join(path).exists(), "{said}");
        seen.push(on);
    }
    assert_eq!(seen, [false, false, false, false, true, true, true, true]);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_command_that_seems_to_change_it_is_put_to_the_user_with_the_limit() {
    let w = work(GOAL);
    let bash = |c: &str| ("Bash", json!({"command": c}));
    let bad = [
        "echo x > src/api/n.rs", "sed -i s/old/new/ src/api/a.rs", "cp src/lib.rs src/api/n.rs", "rm src/api/deep/b.rs", "cd src && touch api/x.rs",
        "touch src/x/../api/y.rs", "rm -f src/ap*/y.rs", "rm -rf src",
    ];
    let good = ["cat src/api/a.rs", "echo x > src/new.rs", "touch src/apiary.rs", "rm -f *.log", "sed -i s/old/new/ src/*.rs"];
    let about = |run: &misan_testkit::Run| run.asked.iter().filter(|q| format!("{q:?}").contains("may change src/api")).count();
    let all = |list: &[&str]| list.iter().map(|c| bash(c)).collect::<Vec<_>>();
    assert_eq!(about(&w.all.run(&w.tools(Role::Alone), &all(&["echo x > src/api/n.rs"])).await), 0);
    w.all.call(&w.tools(Role::Planner), "GoalSuggest", limit("Don't touch src/api", "src/api")).await;
    for c in good {
        assert_eq!(about(&w.all.run(&w.tools(Role::Alone), &all(&[c])).await), 0, "{c}");
    }
    for c in bad {
        assert_eq!(about(&w.all.run(&w.tools(Role::Alone), &all(&[c])).await), 1, "{c}");
    }

    // One that is set while a session runs: the question about its next command could not name it, so that one doesn't run.
    let v = work(GOAL);
    let (tools, planner, other) = (v.worker(), v.tools(Role::Planner), Sessions::new());
    std::fs::create_dir_all(other.project().join("src/api")).unwrap();
    let calls = [bash("sleep 3"), bash("echo x > src/api/n.rs"), bash("echo x > src/api/n.rs")];
    let (run, _) = tokio::join!(v.all.run(&tools, &calls), async {
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        let (said, error) = other.call(&planner, "GoalSuggest", limit("Don't touch src/api", "src/api")).await;
        assert!(!error, "{said}");
    });
    assert!(run.results[1].error && run.results[1].text.contains("meanwhile") && !run.results[2].error, "{:?}", run.results);
    assert_eq!(about(&run), 1);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn links_odd_names_and_places_outside() {
    let w = work("Don't touch src/api or a (b) [c]*.rs or anything here or /tmp or lnk or ../out");
    let tools = w.tools(Role::Alone);
    let project = w.all.project();
    std::os::unix::fs::symlink("src/api", project.join("lnk")).unwrap();
    w.all.kit.file("a (b) [c]*.rs", "old\n");
    for (words, path) in [("a (b) [c]*.rs", "a (b) [c]*.rs"), ("lnk", "lnk"), ("../out", "../out/new")] {
        let (said, error) = w.all.call(&tools, "GoalSuggest", limit(words, path)).await;
        assert!(!error, "{said}");
    }
    let outside = project.parent().unwrap().join("out/new/x");
    let tries = [write("a (b) [c]*.rs"), write("lnk/x.rs"), write("src/api/x.rs"), write("a (b) c2.rs"), write(outside.to_str().unwrap())];
    let run = w.all.run(&w.tools(Role::Alone), &tries).await;
    assert_eq!(run.results.iter().map(|r| r.error).collect::<Vec<_>>(), [true, true, true, false, true], "{:?}", run.results);
    // A pattern would be taken for a name, and then protect nothing.
    for path in ["src/*.rs", "", "  ", "a\nb", "a\0b"] {
        let (said, error) = w.all.call(&tools, "GoalSuggest", limit("Don't touch src/api", path)).await;
        assert!(error, "{path:?}: {said}");
    }
    assert_eq!(w.limits().len(), 3);
    // All of the project is a limit too, and different ways to write it are one.
    for path in [".", "./", "src/.."] {
        assert!(!w.all.call(&tools, "GoalSuggest", limit("anything here", path)).await.1);
    }
    assert_eq!(w.limits().len(), 4);
    // The words don't name the whole project, so it takes the user.
    assert_eq!(w.limits()[3].state, LimitState::Suggested);
    w.task().hold_limit(w.limits()[3].id).unwrap();
    let run = w.all.run(&w.tools(Role::Alone), &[write("src/lib2.rs"), write(".hidden/x")]).await;
    assert!(run.results.iter().all(|r| r.error), "{:?}", run.results);
}

/// The session began before any limit, so nothing but the look into the database can tell of one.
#[tokio::test(flavor = "multi_thread")]
async fn a_running_session_changes_nothing_while_the_limits_can_not_be_looked_up() {
    let w = work(GOAL);
    let all = [
        write("src/one.rs"), ("Bash", json!({"command": "sleep 3"})), write("src/two.rs"), ("Bash", json!({"command": "echo x > src/three.rs"})),
        ("Bash", json!({"command": "echo still here"})),
    ];
    let name = ask(&w.place, "SELECT current_database()").remove(0);
    let tools = w.worker();
    let (run, _) = tokio::join!(w.all.run(&tools, &all), async {
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        beside(&w.place, &format!("UPDATE pg_database SET datallowconn = FALSE WHERE datname = '{name}';
            SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{name}' AND pid <> pg_backend_pid()"));
    });
    let errors: Vec<_> = run.results.iter().map(|r| r.error).collect();
    assert_eq!(errors, [false, false, true, true, false], "{:?}", run.results);
    assert!(run.results[2..4].iter().all(|r| r.text.contains("can't be looked up")), "{:?}", run.results);
    assert!(!w.all.project().join("src/two.rs").exists() && !w.all.project().join("src/three.rs").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_can_change_behind_the_guard_while_the_database_is_away() {
    let w = work(GOAL);
    w.all.call(&w.tools(Role::Planner), "GoalSuggest", limit("Don't touch src/api", "src/api")).await;
    // Cut in the middle, it is asked again.
    cut(&w.place);
    assert!(w.all.run(&w.worker(), &[write("src/api/x.rs")]).await.results[0].error);
    // The limits of a task that ended stay to be seen, and nothing changes them.
    let id = w.limits()[0].id;
    w.task().stop().unwrap();
    assert!(w.task().drop_limit(id).is_err() && w.task().look_over(&w.all.project()).is_err());
    assert!(try_sql(&w.place, "UPDATE goal_limits SET state = 'dropped'").is_err());
    assert!(try_sql(&w.place, "DELETE FROM goal_limit_files").is_err());
    assert_eq!(w.limits()[0].state, LimitState::On);
    // Deleted with the task.
    w.goals.delete(w.id).unwrap();
    assert_eq!(count(&w.place, "SELECT (SELECT count(*) FROM goal_limits) + (SELECT count(*) FROM goal_limit_files)"), 0);
}
