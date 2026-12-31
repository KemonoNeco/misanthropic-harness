//! What work finds goes into the map of its task, with how it was found, and the planner follows it from there until nothing is left.
#![cfg(unix)]

mod common;
#[path = "common/crew.rs"]
mod crew;
#[path = "common/working.rs"]
mod working;
use common::*;
use crew::*;
use misan_plugin_goals::*;
use misan_testkit::says;
use serde_json::json;
use working::*;

fn find(name: &str, from: Option<&str>, outside: bool) -> Lead {
    let ties = from.map(|f| (Tie::FoundBy, "page".to_string(), f.to_string())).into_iter().collect();
    Lead { thing: Pointer { what: "page".into(), name: name.into(), sum: None }, ties, outside }
}

fn names(g: &Graph) -> Vec<String> {
    g.leads().iter().map(|t| t.name.clone()).collect()
}

#[test]
fn a_lead_stays_one_until_somebody_follows_it() {
    let t = T::new(&[("x", Proof::Judged)], Budget::default());
    let task = t.task();
    let found = task.add(&node("found", Kind::Fact, "found")).unwrap();
    assert_eq!(task.finds(found, &[find("a", None, false), find("b", Some("a"), false), find("c", Some("b"), true)]).unwrap(), [0, 1, 2]);
    // Said again, nothing is new, and nobody is woken for it.
    let changes = task.view().events(0).unwrap().len();
    assert!(task.finds(found, &[find("b", Some("a"), false)]).unwrap().is_empty());
    assert_eq!(task.view().events(0).unwrap().len(), changes);
    let graph = || task.view().graph().unwrap();
    assert_eq!(names(&graph()), ["a", "b"]);
    assert_eq!(graph().things[1].ties, [(Tie::FoundBy, "page".into(), "a".into())]);
    assert!(graph().things[2].outside);

    // One is looked at. For the other there is an item, which only counts as long as it isn't dropped.
    let looked = Pointer { sum: Some("ab".repeat(32)), ..find("a", None, false).thing };
    task.about(found, &[looked]).unwrap();
    let item = task.add(&NewNode { things: vec![find("b", None, false).thing], ..node("i", Kind::Item, "look at b") }).unwrap();
    assert!(names(&graph()).is_empty());
    let covered = |looked, planned, all| vec![Covered { what: "page".into(), looked, before: 0, planned, all }];
    assert_eq!(graph().coverage(), covered(1, 1, 2));
    task.set(item, State::Dropped, "no").unwrap();
    assert_eq!(names(&graph()), ["b"]);
    // The user lets it go there.
    task.finds(found, &[find("c", None, false)]).unwrap();
    assert_eq!(names(&graph()), ["b", "c"]);
    assert_eq!((graph().coverage(), t.report().outside), (covered(1, 0, 3), 0));

    // A tie to something that isn't there, or to itself, saves nothing of it, and one task never leads to another.
    assert!(task.finds(found, &[find("d", None, false), find("e", Some("nowhere"), false)]).is_err());
    assert!(task.finds(found, &[find("a", Some("a"), false)]).is_err());
    assert_eq!(graph().things.len(), 3);
    let other = t.goals.add(&NewTask { by: "other".into(), ..new("other") }).unwrap();
    assert!(try_sql(&t.place, &format!("INSERT INTO goal_ties SELECT {other}, id, 'part_of', id + 1 FROM goal_things WHERE name = 'a'")).is_err());
    // One that has ended stays as it is.
    task.stop().unwrap();
    assert!(task.finds(found, &[find("z", None, false)]).is_err() && try_sql(&t.place, "DELETE FROM goal_ties").is_err());
    t.goals.delete(t.id).unwrap();
    assert_eq!(count(&t.place, "SELECT count(*) FROM goal_ties"), 0);
}

/// Each page leads to the next. Nobody told the planner of any but the first.
#[tokio::test(flavor = "multi_thread")]
async fn work_grows_with_what_it_finds() {
    let t = T::new(&[("See all pages", check("test -f p4"))], Budget::default());
    let task = t.task();
    let found = task.add(&NewNode { from_others: true, folders: vec![t.project()], ..node("found", Kind::Fact, "The pages") }).unwrap();
    task.finds(found, &[find("p1", None, false), find("secret", Some("p1"), true)]).unwrap();
    let planner = Does::new(|r, _| {
        let told = all(r);
        let lead = told.rsplit_once("no item is about:\n- page ").map(|(_, t)| t.split([' ', '\n']).next().unwrap().to_string());
        Ok(match (replies(r), lead) {
            (0, Some(l)) if l == "p1" => one("GoalPlan", json!({"action": "item", "text": "Go there", "about": ["secret"]})),
            (1, Some(l)) if l == "p1" => one("GoalPlan", json!({"action": "item", "text": "Go there", "about": ["p1"]})),
            (0, Some(l)) if l == "advert" => one("GoalPlan", json!({"action": "leave", "about": [l], "why": "Not the user's"})),
            (1, Some(l)) if l == "advert" => says("Planned."),
            (0, Some(l)) => one("GoalPlan", json!({"action": "item", "text": "Go there", "about": [l]})),
            _ => says("Planned."),
        })
    });
    let (at, id) = (t.goals.clone(), t.id);
    let worker = Does::new(move |r, _| {
        let told = all(r);
        let page = told.split_once("It is about:\n- page p").unwrap().1[..1].parse::<u32>().unwrap();
        Ok(match replies(r) {
            0 => {
                let (to, next) = (at.clone(), find(&format!("p{}", page + 1), Some(&format!("p{page}")), false));
                let work = move || to.task(id, "finder").unwrap().unwrap().finds(found, &[next]).unwrap();
                if page < 4 {
                    std::thread::spawn(work).join().unwrap();
                } else {
                    let at = at.clone();
                    std::thread::spawn(move || at.task(id, "finder").unwrap().unwrap().finds(found, &[find("advert", Some("p4"), false)]).unwrap()).join().unwrap();
                }
                bash(&format!("touch p{page}"))
            }
            1 => hand_in("seen"),
            _ => says("ok"),
        })
    });
    let r = t.work(planner.clone(), worker.clone()).await;
    assert_eq!((r.task.state, r.items), (TaskState::Done, (4, 4)), "{r}");
    // One was set aside, which counts as long as that isn't taken back.
    let hint = t.nodes(Kind::Hint).pop().unwrap();
    assert!(hint.text.contains("Not the user's") && t.report().covered[0].planned == 5 && t.task().view().graph().unwrap().leads().is_empty(), "{hint:?}");
    let mut graph = t.task().view().graph().unwrap();
    graph.nodes.iter_mut().find(|n| n.id == hint.id).unwrap().state = State::Withdrawn;
    assert_eq!(names(&graph), ["advert"]);
    let sent = planner.sent.lock().unwrap();
    let all: String = sent.iter().map(|s| format!("{:?}", s.2)).collect();
    assert!(all.contains("lies outside of what the user allowed, so nobody can follow it") && all.contains("p2 (found by p1)"), "{all}");
    assert!(all.contains("It waits for them:\\n- page secret"), "{all}");
    assert!((1..=4).all(|p| t.file(&format!("p{p}")).exists()) && !t.file("secret").exists());
}

/// The same with nothing but the tools of the agents: a worker names what it came upon, the planner sends the next one there, and the map says how far
/// they are. Nobody has to know the whole from the start.
#[tokio::test(flavor = "multi_thread")]
async fn workers_explore_by_the_leads_of_others_until_all_is_covered() {
    let t = T::new(&[("Know all rooms", check("test -f room4"))], Budget::default());
    let planner = Does::new(|r, _| {
        let told = all(r);
        let lead = told.rsplit_once("no item is about:\n- room ").map(|(_, t)| t.split([' ', '\n']).next().unwrap().to_string());
        Ok(match (replies(r), lead) {
            (0, Some(l)) => one("GoalPlan", json!({"action": "item", "text": "Go there", "about": [l]})),
            (0, None) if told.contains("Begin at the door") => says("All is seen."),
            (0, None) => item("Begin at the door"),
            _ => says("Planned."),
        })
    });
    let place = t.place.clone();
    let worker = Does::new(move |r, _| {
        let at = all(r).split_once("It is about:\n- room room").map_or(0, |(_, t)| t[..1].parse::<u32>().unwrap());
        let call = || {
            let place = place.clone();
            std::thread::spawn(move || count(&place, "SELECT max(id) FROM goal_calls WHERE tool = 'Bash' AND ran")).join().unwrap()
        };
        Ok(match replies(r) {
            0 => bash(&format!("touch room{at}")),
            1 => {
                let mut note = json!({"text": format!("Room {at} has a door"), "calls": [call()]});
                if at > 0 {
                    note["looked"] = json!([format!("room{at}")]);
                }
                if at < 4 {
                    note["leads"] = json!([{"what": "room", "name": format!("room{}", at + 1)}]);
                }
                one("GoalNote", note)
            }
            2 => hand_in("seen"),
            _ => says("ok"),
        })
    });
    let r = t.work(planner, worker).await;
    assert_eq!((r.task.state, r.items), (TaskState::Done, (5, 5)), "{r}");
    assert_eq!(r.covered.iter().map(Covered::to_string).collect::<Vec<_>>(), ["room: 4 of 4 looked at"]);
    assert!(t.task().view().graph().unwrap().leads().is_empty());
}

/// The planner of a goal begins with what other goals of the project left open, and its worker hears what they noted.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_goes_on_where_another_one_stopped() {
    let t = T::new(&[("Open the attic", check("test -f attic"))], Budget::default());
    let other = t.goals.add(&NewTask { project: t.project().to_str().unwrap().into(), ..new("Look around") }).unwrap();
    let other = t.goals.task(other, "user").unwrap().unwrap();
    let vault = Pointer { what: "room".into(), name: "vault".into(), sum: Some("ab".repeat(32)) };
    let fact = other.add(&NewNode { things: vec![vault], ..node("v", Kind::Fact, "The vault holds the key to the attic") }).unwrap();
    let attic = Pointer { what: "room".into(), name: "attic".into(), sum: None };
    other.finds(fact, &[Lead { thing: attic, ties: vec![], outside: false }]).unwrap();

    let planner = Does::new(|r, _| {
        let told = all(r);
        let is_first = !told.contains("Fetch what opens it");
        Ok(match replies(r) {
            0 if is_first => {
                assert!(told.contains("room: 1 of 2 looked at") && told.contains("- room attic (goal "), "{told}");
                one("GoalPlan", json!({"action": "item", "text": "Fetch what opens it", "about": ["attic", "vault"]}))
            }
            _ => says("Planned."),
        })
    });
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 => bash("touch attic"),
        1 => hand_in("open"),
        _ => says("ok"),
    }));
    let r = t.work(planner, worker.clone()).await;
    assert_eq!(r.task.state, TaskState::Done, "{r}");
    let told = format!("{:?}", worker.sent.lock().unwrap()[0].2);
    assert!(told.contains("noted:\\n- vault, goal ") && told.contains("The vault holds the key to the attic"), "{told}");
    // Its item was done without a look at the attic, so that is only planned in its map, and the other goal has it from there.
    assert_eq!(r.covered.iter().map(Covered::to_string).collect::<Vec<_>>(), ["room: 1 of 2 looked at (1 by other goals), 1 planned or set aside"]);
}

/// 4.8. A page or a service gets into the map by the call that opened it, so that one that was found counts as looked at then.
#[test]
fn what_a_fact_brings_from_a_page_or_a_service_is_in_the_map() {
    let t = T::new(&[("Read them", Proof::Judged)], Budget::default());
    let _running = t.goals.start_next(1).unwrap().unwrap();
    let task = t.task();
    let found = task.add(&node("f", Kind::Fact, "They are named there")).unwrap();
    task.finds(found, &[find("https://a.example/one", None, false), find("https://a.example/two", None, false)]).unwrap();
    let call = |by: &str, tool: &str, input: &str| {
        misan_database::testing::beside(&t.place, &format!(
            "INSERT INTO goal_calls(task, by, session, tool, input, output, ran) VALUES({}, '{by}', 's', '{tool}', '{input}', 'text', TRUE)", t.id));
        count(&t.place, &format!("SELECT id FROM goal_calls WHERE by = '{by}'"))
    };
    let calls = vec![
        call("a", "WebFetch", r#"{"url": "https://a.example/one#part", "prompt": "p"}"#),
        call("b", "mcp__tracker__issues", "{}"),
        call("c", "WebFetch", r#"{"url": "https://b.ex [cut] "#),
        call("d", "Bash", r#"{"command": "curl https://c.example"}"#),
    ];
    assert_eq!(task.view().graph().unwrap().leads().len(), 2);
    let new = NewNode { calls, ..node("g", Kind::Fact, "One says so") };
    let fact = task.add(&new).unwrap();
    assert_eq!(task.add(&new).unwrap(), fact);
    let graph = task.view().graph().unwrap();
    let all: Vec<_> = graph.things.iter().map(|t| (t.what.as_str(), t.name.as_str(), t.by.iter().any(|(_, sum)| sum.is_some()))).collect();
    assert_eq!(all, [("page", "https://a.example/one", true), ("page", "https://a.example/two", false), ("service", "tracker", true)]);
    assert_eq!(names(&graph), ["https://a.example/two"]);
    assert_eq!(t.report().covered.iter().map(Covered::to_string).collect::<Vec<_>>(), ["page: 1 of 2 looked at", "service: 1 of 1 looked at"]);
}

/// What the goals forbid is handed in by whoever plans, before the first item, and holds for each worker then.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_goal_forbids_holds_for_the_workers_once_the_planner_handed_it_in() {
    let t = T::new(&[("Make it. Don't touch keep.txt.", check("test -f made"))], Budget::default());
    std::fs::write(t.file("keep.txt"), "as it was").unwrap();
    let planner = Does::new(|r, _| Ok(match replies(r) {
        0 if !all(r).contains("make the file") => {
            assert!(all(r).contains("hand that in with GoalSuggest, in the user's own words, before you add the first item"));
            one("GoalSuggest", json!({"kind": "limit", "text": "Don't touch keep.txt", "path": "keep.txt"}))
        }
        1 if !all(r).contains("make the file") => item("make the file"),
        _ => says("All is planned."),
    }));
    let worker = Does::new(|r, _| Ok(match replies(r) {
        0 => one("Read", json!({"file_path": "keep.txt"})),
        1 => one("Write", json!({"file_path": "keep.txt", "content": "changed"})),
        2 => bash("touch made"),
        3 => hand_in("made"),
        _ => says("ok"),
    }));
    let r = t.work(planner, worker.clone()).await;
    assert_eq!((r.task.state, r.limits.len()), (TaskState::Done, 1), "{r}");
    assert_eq!(std::fs::read_to_string(t.file("keep.txt")).unwrap(), "as it was");
    assert!(worker.last().contains("keep.txt"), "{}", worker.last());
}

/// 3.14. A find that no item was ever made of stands in what the judge gets. What lies outside is not the agents' to follow, and files are no leads.
#[tokio::test(flavor = "multi_thread")]
async fn the_judge_hears_of_what_nobody_followed() {
    let t = T::new(&[("Look at all pages", Proof::Judged)], Budget::default());
    let found = t.task().add(&node("f", Kind::Fact, "The site has these")).unwrap();
    t.task().finds(found, &[find("ignored", None, false), find("beyond", None, true)]).unwrap();
    let hidden = t.task().add(&NewNode { from_others: true, folders: vec!["/private".into()], ..node("h", Kind::Fact, "Elsewhere") }).unwrap();
    t.task().finds(hidden, &[find("secret", None, false)]).unwrap();
    let judge = Judges::agrees();
    let c = t.crew(Does::new(|_, _| Ok(says("Nothing more to do."))), Does::new(|_, _| Ok(says("ok"))), User::new(misan_harness::guard::Answer::Yes));
    let r = t.engine(Crew { judge: Some(Hand { local: false, service: Some("Cloud".into()), ..Hand::local("Judge", judge.clone()) }), ..c }).work().await.unwrap();
    assert_eq!(r.task.state, TaskState::Done, "it is up to the judge: {r}");
    let text = &judge.asked.lock().unwrap()[0].text;
    assert!(text.contains("nobody looked at it or made an item of it") && text.contains("2 in all, such as:\npage ignored\n["), "{text}");
    assert!(!text.contains("secret") && !text.contains("beyond"), "{text}");
}
