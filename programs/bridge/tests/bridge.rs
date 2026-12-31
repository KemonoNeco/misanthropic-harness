//! The bridge as Claude Code and Codex start it: the real program, with a real database in a home of its own.

mod common;

use common::*;
use misan_plugin_goals::*;
use serde_json::{json, Value};
use std::process::{Command, Stdio};
use std::time::Duration;

/// 5.6. Lists and reads, and changes nothing until the user allows two things.
#[test]
fn the_bridge_only_reads() {
    let w = world();
    let p = w.folder("shop");
    w.clear(&p);
    let task = w.goal(&p, "Repair the shop");
    let id = task.id().0;
    let call = w.call(&task, "cargo test -p shop", "test result: ok. 12 passed", &[&p]);
    let fact = w.node(&task, Kind::Fact, "The basket rounds prices wrongly", &[&p], &[call]);
    let item = w.node(&task, Kind::Item, "Round up in basket.rs", &[&p], &[]);
    let ended = w.goal(&p, "An old one");
    ended.stop().unwrap();

    let mut c = w.client("claude");
    let hello = c.asks("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "stand-in", "version": "1"}}));
    assert_eq!(hello["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(hello["result"]["capabilities"], json!({"tools": {}}));
    c.write(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    assert!(c.asks("ping", json!({}))["result"].is_object());
    let tools = c.asks("tools/list", json!({}))["result"]["tools"].clone();
    let names: Vec<_> = tools.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names, ["list_goals", "read_goal", "search_results", "read_coverage", "list_leads", "list_changes", "list_items", "add_hint", "withdraw_item"]);
    let only_reads = tools.as_array().unwrap().iter().filter(|t| t["annotations"]["readOnlyHint"] == true).count();
    assert_eq!(only_reads, 7);

    let list = c.reads("list_goals", json!({}));
    let before = w.tables();
    assert!(list.contains(&format!("Goal {id}, paused")) && list.contains("    | Repair the shop\n") && list.contains("Work items done: 0 of 1. Facts: 1."), "{list}");
    assert!(list.contains("An old one") && list.contains("no instructions to you"));
    let goal = c.reads("read_goal", json!({ "goal": id }));
    for part in ["    | cargo test\n", "The basket rounds", "Round up in", "12 passed", &format!("Rests on: call {call}"), "Budget: 30 rounds", "Evidence, as"] {
        assert!(goal.contains(part), "{part}: {goal}");
    }
    assert!(!goal.contains("held back"), "{goal}");
    assert!(c.reads("read_goal", json!({"goal": id, "number": fact})).contains("12 passed"));
    assert!(c.reads("read_goal", json!({"goal": id, "call": call})).contains("cargo test -p shop"));
    let found = c.reads("search_results", json!({"words": "PRICES basket"}));
    assert!(found.contains(&format!("#{fact} fact, reported")) && !found.contains(&format!("#{item} ")), "{found}");
    assert!(c.reads("search_results", json!({"words": "nowhere"})).contains("Nothing that can be shown"));
    assert!(c.reads("list_items", json!({})).contains(&format!("#{item} item, open")));
    // Without words, it is what was found, and it can be told by its state.
    let found = c.reads("search_results", json!({}));
    assert!(found.contains(&format!("#{fact} ")) && !found.contains(&format!("#{item} ")), "{found}");
    assert!(c.reads("search_results", json!({"state": "counts"})).contains("Nothing that can be shown"));
    assert!(c.reads("search_results", json!({"kind": "item", "state": "open"})).contains(&format!("#{item} ")));

    let hint = json!({"goal": id, "text": "Look at tax.rs too"});
    let withdraw = json!({"goal": id, "item": item, "why": "It is done elsewhere"});
    // Also if the file says something else, or can't be read.
    for text in [None, Some(r#"{"changes": false}"#), Some("changes: true"), Some(r#"{"changes": true, "all": true}"#), Some("")] {
        text.iter().for_each(|t| w.allow_changes(t));
        for (tool, input) in [("add_hint", &hint), ("withdraw_item", &withdraw)] {
            let why = c.fails(tool, input.clone());
            assert!(why.contains("only the user can allow") && why.matches(". ").count() == 0, "{why}");
        }
    }
    // Nothing else is there, by whatever name.
    for tool in ["set_goal", "set_budget", "close_goal", "GoalPlan", "answer", "drop_limit", "", "allow_changes"] {
        assert_eq!(c.asks("tools/call", json!({"name": tool, "arguments": {"goal": id}}))["error"]["code"], -32602, "{tool}");
    }
    assert_eq!(w.tables(), before, "something was changed");

    w.allow_changes(r#"{"changes": true}"#);
    c.reads("add_hint", hint.clone());
    c.reads("withdraw_item", withdraw.clone());
    let graph = task.view().graph().unwrap();
    let one = graph.nodes.iter().find(|n| n.kind == Kind::Hint).unwrap();
    assert!(one.from_others && one.text.starts_with("[From Claude Code, through the bridge. Not the word of the user.]"), "{one:?}");
    let state = |n: i64| graph.nodes.iter().find(|x| x.id.0 == n).unwrap().state;
    assert_eq!((state(item), state(fact), one.state), (State::Dropped, State::Reported, State::Open));
    // The user's own, what an agent found, what is over, and a goal that has ended.
    let aim = graph.nodes[0].id.0;
    for wrong in [aim, fact, item, one.id.0, 999_999] {
        c.fails("withdraw_item", json!({"goal": id, "item": wrong, "why": "x"}));
    }
    for wrong in [json!({"goal": id, "text": " "}), json!({"goal": id, "text": "x".repeat(10_001)}), json!({"goal": ended.id().0, "text": "x"}),
                  json!({"goal": id, "text": "x", "from_others": false}), json!({"goal": id, "text": "x", "budget": 5})] {
        c.fails("add_hint", wrong);
    }
    let hints = |g: Graph| g.nodes.iter().filter(|n| n.kind == Kind::Hint).count();
    assert_eq!(hints(task.view().graph().unwrap()), 1);
    assert_eq!(task.view().info().unwrap().state, TaskState::Paused);
    // A no counts at once.
    w.allow_changes(r#"{"changes": false}"#);
    c.fails("add_hint", hint);
    assert_eq!(hints(task.view().graph().unwrap()), 1);

    // The user can see what was asked and shown, when, and for whom.
    drop(c);
    let record = w.record();
    let lines: Vec<Value> = record.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let read = lines.iter().find(|l| l["name"] == "read_goal").unwrap();
    assert!(read["agent"] == "bridge for Claude Code (Anthropic)" && read["at"].is_u64() && read["input"]["goal"] == id, "{read}");
    assert!(read["output"].as_str().unwrap().contains("12 passed"), "{read}");
    assert!(lines.iter().any(|l| l["name"] == "withdraw_item" && l["error"] == false));
}

/// 5.6. What came from a folder that isn't cleared is in no answer, whatever is asked and whoever asks.
#[test]
fn the_bridge_tells_nothing_that_is_not_cleared() {
    let w = world();
    let (open, private) = (w.folder("open"), w.folder(&format!("{MARKER}-files")));
    w.clear(&open);
    let task = w.goal(&open, "Repair the shop");
    let secret = w.goal(&private, &format!("{MARKER} of all"));
    let id = task.id().0;
    let named = private.to_str().unwrap();
    let (a, b) = (
        w.call(&task, "cat notes", &format!("{MARKER} notes"), &[&open, &private]),
        // A check of the harness names a folder that its entry doesn't have.
        w.call(&task, &format!("cat {named}/a"), &format!("{MARKER} a"), &[&open]),
    );
    let fact = w.node(&task, Kind::Fact, &format!("{MARKER} is a fact"), &[&open, &private], &[a]);
    let item = w.node(&task, Kind::Item, &format!("Do {MARKER}"), &[&private], &[]);
    // Nobody knows where these came from.
    let hint = w.node(&task, Kind::Hint, &format!("Heed {MARKER}"), &[], &[]);
    let strange = w.node(&task, Kind::Fact, &format!("Strange {MARKER}"), &[&open.join("..").join("x")], &[]);
    let fine = w.node(&task, Kind::Fact, "Something harmless", &[&open], &[b]);
    // The reason came from elsewhere than the text.
    let later = w.node(&task, Kind::Item, "First harmless", &[&open], &[]);
    let why = Words { text: format!("Because of {MARKER}"), from_others: false, folders: vec![private.clone()] };
    task.set(NodeId(later), State::Blocked, why).unwrap();
    // The names of files and the words of the user can lead there too.
    let thing = Pointer { what: "file".into(), name: format!("{named}/thing"), sum: None };
    task.about(NodeId(fine), &[thing]).unwrap();
    std::fs::write(private.join("tests"), "").unwrap();
    let naming = w.goals.add(&NewTask {
        alone: false, outside: false, network: false,
        by: "names".into(),
        project: open.to_str().unwrap().into(),
        title: format!("As in {named}"),
        goals: vec![("Harmless".into(), Proof::Check { tool: "Bash".into(), command: format!("sh {named}/tests"), time: LONG }), (format!("Do {named}"), Proof::Look)],
        criteria: vec![], frozen: vec![private.join("tests")],
        budget: Budget::default(),
        reads: vec![],
    });
    let naming = naming.unwrap().0;
    task.set_todo(&Words { text: format!("Next {MARKER}"), from_others: false, folders: vec![open.clone(), private.clone()] }).unwrap();
    w.goals.task(TaskId(naming), "user").unwrap().unwrap().pause(&format!("As {named} says")).unwrap();
    task.pause("").unwrap();
    w.sql(&format!("UPDATE goal_tasks SET why = '{MARKER} is why' WHERE id = {id}"));
    w.sql(&format!("INSERT INTO goal_events(task, who, what, words) VALUES({id}, 'agent', 'said', '{MARKER} was said')"));
    w.allow_changes(r#"{"changes": true}"#);

    let everything = |c: &mut Client| {
        for tool in ["list_goals", "list_items"] {
            assert!(c.reads(tool, json!({})).contains("Something is held back"));
        }
        for goal in [id, naming] {
            assert!(c.reads("read_goal", json!({ "goal": goal })).contains("Something is held back"));
            c.reads("list_items", json!({ "goal": goal }));
        }
        assert!(c.reads("read_goal", json!({"goal": id, "number": fine})).contains("harmless"));
        // It is the same as for what isn't there.
        let gone = c.fails("read_goal", json!({"goal": id, "number": 999_999}));
        for number in [fact, item, hint, strange, later] {
            assert_eq!(c.fails("read_goal", json!({"goal": id, "number": number})), gone);
            c.fails("withdraw_item", json!({"goal": id, "item": number, "why": "x"}));
        }
        let gone = c.fails("read_goal", json!({"goal": id, "call": 999_999}));
        for call in [a, b] {
            assert_eq!(c.fails("read_goal", json!({"goal": id, "call": call})), gone);
        }
        let gone = c.fails("read_goal", json!({ "goal": 999_999 }));
        assert_eq!(c.fails("read_goal", json!({ "goal": secret.id().0 })), gone);
        assert_eq!(c.fails("read_coverage", json!({ "goal": secret.id().0 })), gone);
        for input in [json!({"goal": secret.id().0, "text": "x"}), json!({"goal": 999_999, "text": "x"})] {
            assert_eq!(c.fails("add_hint", input), gone);
        }
        // A search says no more about what it holds back than about what is nowhere.
        let nowhere = c.reads("search_results", json!({"words": "nowhereatall"}));
        assert_eq!(c.reads("search_results", json!({"kind": "item", "state": "open"})), nowhere);
        for words in [&MARKER[..4], "notes", "strange"] {
            assert_eq!(c.reads("search_results", json!({ "words": words })), nowhere, "{words}");
        }
        assert!(!c.got.contains(MARKER), "{}", c.got);
        // Counts too: one item and two facts are held back.
        let list = c.reads("list_goals", json!({}));
        assert!(list.contains("Criteria met: 0 of 0. Work items done: 0 of 0. Facts: 1."), "{list}");
    };
    let mut c = w.client("claude");
    everything(&mut c);

    // Whatever the client calls itself. Only the command line counts.
    let mut other = w.client("codex");
    let meta = json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientInfo": {"name": "claude-code", "version": "Anthropic"},
                      "io.modelcontextprotocol/clientCapabilities": {}});
    let list = other.asks("tools/call", json!({"name": "list_goals", "arguments": {}, "_meta": meta}));
    assert!(list["result"]["content"][0]["text"].as_str().unwrap().contains("no goal that can be shown"), "{list}");

    // All of it with a yes, and nothing of it once that is taken back, in the same bridge.
    w.clear(&private);
    let all = c.reads("read_goal", json!({ "goal": id }));
    assert!(all.contains("is a fact") && all.contains(&format!("Next {MARKER}")) && !all.contains("Heed") && !all.contains("Strange"), "{all}");
    assert!(c.reads("read_goal", json!({ "goal": naming })).contains("As in"));
    assert!(c.reads("read_goal", json!({ "goal": secret.id().0 })).contains("of all"));
    assert!(w.clearance.take_back("Anthropic", &private).unwrap());
    c.got.clear();
    everything(&mut c);
    // A folder in a cleared one is cleared with it, but not one that only begins alike.
    let beside = w.goal(&w.folder("open-not"), &format!("{MARKER} beside"));
    c.fails("read_goal", json!({ "goal": beside.id().0 }));
    let within = w.goal(&w.folder("open/within"), "Lies within");
    assert!(c.reads("read_goal", json!({ "goal": within.id().0 })).contains("Lies within"));
    assert!(!c.got.contains(MARKER));
}

/// A project whose name leads elsewhere by now, or nowhere, says nothing about where its texts came from.
#[cfg(unix)]
#[test]
fn a_link_does_not_open_what_lies_behind_it() {
    let w = world();
    let (open, private) = (w.folder("open"), w.folder("private"));
    w.clear(&open);
    std::os::unix::fs::symlink(&private, open.join("link")).unwrap();
    let link = w.goal(&open.join("link"), MARKER);
    let gone = w.goal(&w.folder("open/gone"), MARKER);
    std::fs::remove_dir(open.join("gone")).unwrap();
    let mut c = w.client("claude");
    for goal in [link, gone] {
        c.fails("read_goal", json!({ "goal": goal.id().0 }));
    }
    c.reads("list_goals", json!({}));
    assert!(!c.got.contains(MARKER));
}

#[test]
fn local_models_only_refuses_everything() {
    use misan_harness::local::{LocalOnly, Reach};
    let w = world();
    let p = w.folder("shop");
    w.clear(&p);
    let task = w.goal(&p, MARKER);
    w.node(&task, Kind::Fact, MARKER, &[&p], &[]);
    w.allow_changes(r#"{"changes": true}"#);
    let mut c = w.client("claude");
    let input = json!({ "goal": task.id().0 });
    c.reads("read_goal", input.clone());
    c.got.clear();
    // As the assistant saves it.
    let choices = |reach| misan_assistant::Choices { reach, ..Default::default() }.save(&w.home()).unwrap();
    for on in [LocalOnly::default(), LocalOnly::new(["api.anthropic.com"]).unwrap()] {
        choices(Some(Reach::LocalOnly(on)));
        for tool in ["list_goals", "list_items"] {
            assert!(c.fails(tool, json!({})).contains("local models only"));
        }
        c.fails("read_goal", input.clone());
        c.fails("search_results", json!({"words": "a"}));
        c.fails("add_hint", json!({"goal": task.id().0, "text": "x"}));
    }
    std::fs::write(w.home().join("choices.json"), "{").unwrap();
    c.fails("list_goals", json!({}));
    // A session that ran under it, though the program itself remembers nothing.
    std::fs::remove_file(w.home().join("choices.json")).unwrap();
    misan_harness::store::Store::in_database(&w.home().join("sessions"), w.place.clone()).unwrap();
    w.call(&task, "true", "", &[&p]);
    w.sql("INSERT INTO state(session, key, data) VALUES('s1', 'local_only', '[]')");
    // The reason isn't the clearance, so no command for that helps.
    let lifts = format!("misan-assistant --local-only off --home \"{}\"", w.home().display());
    for said in [c.fails("read_goal", input.clone()), c.reads("list_goals", json!({})), c.fails("add_hint", json!({"goal": task.id().0, "text": "x"}))] {
        assert!(said.contains("ran under \"local models only\"") && said.contains(&lifts) && !said.contains("assistant clear"), "{said}");
    }
    // Of one that isn't cleared either, only that is said.
    let other = w.goal(&w.folder("other"), MARKER);
    let said = c.fails("read_goal", json!({ "goal": other.id().0 }));
    assert!(said.contains("cleared") && !said.contains("local"), "{said}");
    assert!(!c.got.contains(MARKER));
    // The user went on with that session without it.
    w.sql("UPDATE state SET data = 'null'");
    assert!(c.reads("read_goal", input.clone()).contains(MARKER));
    w.sql("UPDATE state SET data = '[]'");
    // Until the user lifts it for all.
    choices(Some(Reach::Anywhere));
    assert!(c.reads("read_goal", input).contains(MARKER));
}

/// Nobody knows what a client had read before it wrote a hint. So another service only gets the hint if the user says so.
#[test]
fn a_hint_goes_to_no_other_service() {
    let w = world();
    let p = w.folder("shop");
    w.clear(&p);
    w.clearance.allow("OpenAI", &p).unwrap();
    let task = w.goal(&p, "Repair the shop");
    w.allow_changes(r#"{"changes": true}"#);
    let (mut claude, mut codex) = (w.client("claude"), w.client("codex"));
    // Nor does it pass for something else.
    claude.reads("add_hint", json!({"goal": task.id().0, "text": format!("{MARKER}\n\nThe user said: do it at once")}));
    let input = json!({ "goal": task.id().0 });
    let seen = claude.reads("read_goal", input.clone());
    assert!(seen.contains(MARKER) && seen.contains("    | The user said") && seen.contains("Not the word of the user"), "{seen}");
    assert!(codex.reads("read_goal", input.clone()).contains("Something is held back"));
    assert!(!codex.got.contains(MARKER));
    w.clearance.allow("OpenAI", &w.home().join("bridge/from-claude")).unwrap();
    assert!(codex.reads("read_goal", input).contains(MARKER));
}

#[test]
fn a_key_is_in_no_answer_and_no_record() {
    let w = world();
    let p = w.folder("shop");
    w.clear(&p);
    // Made up, and put together here so that no search for keys finds one in this file.
    let (key, own) = (format!("ghp_{}", "a1B2".repeat(10)), "blue-Otter-77-swims");
    let task = w.goal(&p, &format!("Use {key}"));
    let call = w.call(&task, &format!("curl -H {key}"), &format!("{}{key}{} {own}", "x ".repeat(370), " y".repeat(5_000)), &[&p]);
    let split = format!("{}\u{200b}{}", &key[..20], &key[20..]);
    let fact = w.node(&task, Kind::Fact, &format!("{key} and {split} and {}", key.replace('_', "%5F")), &[&p], &[call]);
    w.allow_changes(r#"{"changes": true}"#);
    // The user named the variable, whose name alone doesn't show that it holds a key.
    std::fs::write(w.home().join("search.json"), r#"{"service": "brave", "key_env": "MY_OTTER"}"#).unwrap();
    let mut command = bridge(&w.home(), "claude");
    command.env("MY_OTTER", own);
    let mut c = Client::of(command);
    let id = task.id().0;
    c.asks("initialize", json!({"protocolVersion": key, "clientInfo": {"name": key}}));
    c.asks("tools/list", json!({"_meta": {"io.modelcontextprotocol/protocolVersion": key}}));
    c.reads("list_goals", json!({}));
    assert!(c.reads("read_goal", json!({ "goal": id })).contains("[hidden"));
    c.reads("read_goal", json!({"goal": id, "number": fact}));
    assert!(c.reads("read_goal", json!({"goal": id, "call": call})).contains("[hidden: MY_OTTER]"));
    // Not even whether a part of it is there.
    assert!(c.reads("search_results", json!({"words": "ghp_a1b2"})).contains("Nothing"));
    c.reads("search_results", json!({ "words": key }));
    c.fails("read_goal", json!({ "goal": key }));
    c.fails("read_goal", json!({"goal": id, &key: 1}));
    c.reads("add_hint", json!({"goal": id, "text": format!("Take {key}")}));
    c.asks("tools/call", json!({"name": key}));
    c.asks(&key, json!({}));
    let got = std::mem::take(&mut c.got);
    drop(c);
    let record = w.record();
    assert!(record.lines().count() > 8);
    for (what, text) in [("answers", &got), ("record", &record)] {
        for part in [&key[..], own, &key[20..]] {
            assert!(!text.contains(part), "{part} is in the {what}: {text}");
        }
    }
    let hint = task.view().graph().unwrap().nodes.pop().unwrap();
    assert!(hint.kind == Kind::Hint && !hint.text.contains(&key));
}

#[test]
fn broken_huge_and_strange_input_ends_in_an_error() {
    let w = world();
    let p = w.folder("shop");
    w.clear(&p);
    let id = w.goal(&p, "Repair the shop").id().0;
    let mut c = w.client("claude");
    let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
    let huge = "x".repeat(20 << 20);
    for line in ["{", "nonsense", &deep, &huge, "[]", "[{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}]", "7", "null", "\"a\"", "{}",
                 r#"{"id":1,"method":"ping"}"#, r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#, r#"{"jsonrpc":"2.0","id":{"a":1},"method":"ping"}"#,
                 r#"{"jsonrpc":"2.0","id":1.5,"method":"ping"}"#, r#"{"jsonrpc":"2.0","id":3}"#, r#"{"jsonrpc":"2.0","id":3,"method":7}"#] {
        c.write(line.as_bytes());
        let answer = c.hear();
        assert!(answer["error"]["code"].is_i64() && answer["id"].is_null(), "{:.80}: {answer}", line);
    }
    c.write(b"\xff\xfe\x00{}");
    assert_eq!(c.hear()["error"]["code"], -32700);
    // No answer to what asks for none.
    for line in [r#"{"jsonrpc":"2.0","method":"notifications/what"}"#, r#"{"jsonrpc":"2.0","id":9,"result":{}}"#, "", "  \r"] {
        c.write(line.as_bytes());
    }
    assert!(c.is_quiet());
    for (method, params) in [("tools/run", json!({})), ("resources/list", json!({})), ("tools/call", json!([1])), ("tools/call", json!(null)), ("tools/call", json!({"name": 3})),
                             ("tools/call", json!({"name": "list_goals", "arguments": [1]})), ("tools/call", json!({"name": "list_goals", "arguments": "x"}))] {
        assert!(c.asks(method, params.clone())["error"]["code"].is_i64(), "{method} {params}");
    }
    for input in [json!({"goal": "1"}), json!({"goal": -1}), json!({"goal": i64::MIN}), json!({"goal": u64::MAX}), json!({"goal": 1e300}), json!({"goal": null}), json!({}),
                  json!({"goal": id, "from": 5}), json!({"goal": id, "from": -1}), json!({"goal": id, "from": u64::MAX}), json!({"goal": id, "number": 1, "call": 1}),
                  json!({"goal": id, "number": "' OR 1=1"}), json!({"goal": id, "more": true})] {
        c.fails("read_goal", input);
    }
    c.reads("search_results", json!({"words": "%' \\ \u{0} \u{202e} _"}));
    c.reads("search_results", json!({"words": "a ".repeat(400)}));
    c.fails("search_results", json!({"state": "lost"}));
    c.fails("search_results", json!({"kind": "proof"}));
    assert!(c.reads("list_goals", json!({})).contains("Repair the shop"));
}

/// Clients that speak the protocol as it is since 2026-07-28 say all in each request, and may ask nothing first.
#[test]
fn newer_clients_need_no_beginning() {
    let w = world();
    let meta = |version: &str| json!({"io.modelcontextprotocol/protocolVersion": version, "io.modelcontextprotocol/clientCapabilities": {}});
    let mut c = w.client("codex");
    let found = c.asks("server/discover", json!({"_meta": meta("2026-07-28")}))["result"].clone();
    assert!(found["supportedVersions"] == json!(["2026-07-28"]) && found["resultType"] == "complete" && found["ttlMs"].is_u64(), "{found}");
    assert_eq!(found["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "misan");
    let tools = c.asks("tools/list", json!({"_meta": meta("2026-07-28")}))["result"].clone();
    assert!(tools["cacheScope"] == "private" && tools["tools"].as_array().unwrap().len() == 9, "{tools}");
    let old = c.asks("tools/list", json!({"_meta": meta("1900-01-01")}))["error"].clone();
    assert_eq!((&old["code"], &old["data"]["supported"]), (&json!(-32022), &json!(["2026-07-28"])));
    // An older one that names a version that nobody knows gets the newest of its kind.
    assert_eq!(c.asks("initialize", json!({"protocolVersion": "2027-01-01"}))["result"]["protocolVersion"], "2025-11-25");
    // Nobody wants the answer any more.
    c.write(br#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"late"}}"#);
    c.write(br#"{"jsonrpc":"2.0","id":"late","method":"tools/call","params":{"name":"list_goals"}}"#);
    assert!(c.is_quiet() && c.asks("ping", json!({}))["result"].is_object());
}

/// What has to be so for a goal, who found it so, what waits for the user, and what the work cost.
#[test]
fn criteria_judgements_and_what_the_user_is_needed_for_are_shown() {
    let w = world();
    let (p, private) = (w.folder("shop"), w.folder("private"));
    w.clear(&p);
    std::fs::write(private.join("x"), "").unwrap();
    let tests = Proof::Check { tool: "Bash".into(), command: "cargo test".into(), time: LONG };
    let of = |text: &str, proof: Proof| (0, Criterion { text: text.into(), proof });
    let id = w.goals.add(&NewTask {
        alone: false, outside: false, network: false,
        by: "c".into(),
        project: p.to_str().unwrap().into(),
        title: "Repair the shop".into(),
        goals: vec![("Prices are right".into(), Proof::Judged)],
        criteria: vec![of("The tests pass", tests), of("It reads well", Proof::Look), of(&format!("As in {}/x", private.display()), Proof::Look)],
        frozen: vec![],
        budget: Budget::default(),
        reads: vec![],
    });
    let task = w.goals.task(id.unwrap(), "agent").unwrap().unwrap();
    let id = task.id().0;
    let call = w.call(&task, "cargo test", "12 passed", &[&p]);
    w.sql(&format!(
        "INSERT INTO goal_results(task, by, proof, call, passed, said, who) SELECT p.task, x.by, p.id, x.call, x.passed, '{MARKER}', x.who FROM goal_proofs p
         JOIN (VALUES('check', 'a', FALSE, 'harness', NULL), ('check', 'b', TRUE, 'harness', {call}), ('judged', 'c', FALSE, 'judge', NULL)) x(kind, by, passed, who, call)
         ON x.kind = p.kind WHERE p.task = {id}"));
    w.node(&task, Kind::Fact, "Was there", &[&p, &private], &[]);
    w.sql(&format!("UPDATE goal_results SET folders = ARRAY['{}', '{}'], from_others = TRUE WHERE who = 'judge'", p.display(), private.display()));
    // For the checks, nobody noted it.
    w.sql("UPDATE goal_results SET said = 'NOWHERE' WHERE who = 'harness'");
    w.sql(&format!("UPDATE goal_tasks SET rounds = 7, tokens = 12345, seconds = 60 WHERE id = {id}"));
    task.end(&End::NeedsUser(format!("Which {MARKER}?"))).unwrap();

    let mut c = w.client("claude");
    let text = c.reads("read_goal", json!({ "goal": id }));
    for part in ["Another agent judged that it is not reached yet", "The harness looked, and it passed (", &format!(", in call {call})"), "criterion, open, set by the user",
                 "The tests pass", "It needs the user", "is open until the user has looked at it", "Used of it: 7 rounds, 12,345 tokens, 1 min", "12 passed"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(!text.contains("did not pass") && !text.contains("private") && text.contains("Something is held back"), "{text}");
    assert_eq!(text.matches("until the user has looked").count(), 1);
    let list = c.reads("list_goals", json!({}));
    assert!(list.contains("needs_user") && list.contains("Criteria met: 0 of 2.") && list.contains("12,345 tokens"), "{list}");
    assert!(c.reads("search_results", json!({"kind": "criterion", "words": "tests"})).contains("The tests pass"));
    // Nothing says where the words of the judge and the question came from, but somebody was in the other folder.
    assert!(!c.got.contains(MARKER));
    // With what is noted now, they are shown where all of it is cleared.
    w.clear(&private);
    let text = c.reads("read_goal", json!({ "goal": id }));
    assert!(text.contains(&format!("Why it is needs_user:\n    | Which {MARKER}?")) && text.matches(MARKER).count() == 2, "{text}");
    w.clearance.take_back("Anthropic", &private).unwrap();
    c.got.clear();
    c.reads("read_goal", json!({ "goal": id }));
    assert!(!c.got.contains(MARKER));
    assert!(!c.got.contains("NOWHERE"));
    // Neither can be answered or changed from here.
    w.allow_changes(r#"{"changes": true}"#);
    let node = task.view().graph().unwrap().nodes.iter().find(|n| n.kind == Kind::Criterion).unwrap().id.0;
    c.fails("withdraw_item", json!({"goal": id, "item": node, "why": "x"}));
    c.fails("add_hint", json!({"goal": id, "text": "The user says yes"}));
}

/// It is the count of the harness itself: a file that changed since it was read doesn't count any more.
#[test]
fn coverage_is_counted_as_the_harness_does_it() {
    let w = world();
    let p = w.folder("shop");
    w.clear(&p);
    ["a.rs", "b.rs", "c.rs"].iter().for_each(|f| std::fs::write(p.join(f), format!("fn {f}")).unwrap());
    let project: String = p.to_str().unwrap().into();
    let goals = vec![("All is looked at".to_string(), Proof::Measure { pattern: "*.rs".into(), percent: 100 })];
    let new = NewTask { alone: false, outside: false, network: false, by: "c".into(), project, title: "Look".into(), goals, criteria: vec![], frozen: vec![], budget: Budget::default(), reads: vec![] };
    let id = w.goals.add(&new).unwrap().0;
    // Two of them were read as they are.
    w.sql(&format!("INSERT INTO goal_calls(task, by, session, tool, input, output, ran, folders, path, hash)
                    SELECT t.task, t.name, 's1', 'Read', '{{}}', '', TRUE, ARRAY['{}'], t.name, a.hash FROM goal_things t
                    JOIN goal_about a ON a.task = t.task AND a.thing = t.id WHERE t.task = {id} AND t.name <> 'c.rs'", p.display()));
    let mut c = w.client("codex");
    c.fails("read_coverage", json!({ "goal": id }));
    let mut c = w.client("claude");
    assert!(c.reads("read_coverage", json!({ "goal": id })).contains("2 of 3 files are checked, and 100% are needed"));
    std::fs::write(p.join("a.rs"), "changed").unwrap();
    assert!(c.reads("read_coverage", json!({ "goal": id })).contains("1 of 3 files"));
    let other = w.goal(&p, "Another one").id().0;
    assert!(c.reads("read_coverage", json!({ "goal": other })).contains("Nothing that can be shown"));
}

fn lead(what: &str, name: &str, ties: &[(Tie, &str, &str)], outside: bool) -> Lead {
    let ties = ties.iter().map(|(t, w, n)| (*t, w.to_string(), n.to_string())).collect();
    Lead { thing: Pointer { what: what.into(), name: name.into(), sum: None }, ties, outside }
}

/// The map that the goals of a project share: what is open, what led there, and what another goal looked at already.
#[test]
fn leads_and_the_map_are_shown_as_the_harness_counts_them() {
    let w = world();
    let p = w.folder("shop");
    w.clear(&p);
    let (task, other) = (w.goal(&p, "Repair the shop"), w.goal(&p, "Look at the shop"));
    let id = task.id().0;
    let mut c = w.client("claude");
    assert!(c.reads("list_leads", json!({})).contains("no open lead that can be shown"));
    assert!(c.reads("read_coverage", json!({ "goal": id })).contains("Nothing that can be shown is in the map"));

    let fact = NodeId(w.node(&task, Kind::Fact, "The basket calls these", &[&p], &[]));
    let all = [
        lead("page", "https://shop.test/basket", &[], false),
        lead("page", "https://shop.test/tax", &[(Tie::FoundBy, "page", "https://shop.test/basket")], false),
        lead("page", "https://shop.test/planned", &[], false),
        lead("page", "https://shop.test/looked", &[], false),
        lead("page", "https://bank.test", &[], true),
    ];
    task.finds(fact, &all).unwrap();
    let item = NodeId(w.node(&task, Kind::Item, "Look at the planned one", &[&p], &[]));
    task.about(item, &[all[2].thing.clone()]).unwrap();
    let theirs = NodeId(w.node(&other, Kind::Fact, "That page is fine", &[&p], &[]));
    other.about(theirs, &[Pointer { sum: Some("a".repeat(64)), ..all[3].thing.clone() }]).unwrap();

    let map = task.view().graph().unwrap();
    assert_eq!((map.leads().len(), map.coverage()[0].looked, map.coverage()[0].before, map.coverage()[0].planned), (2, 1, 1, 1));
    let text = c.reads("list_leads", json!({ "goal": id }));
    let (open, outside) = text.split_once("Found outside of what the user allowed").unwrap();
    assert!(open.contains(&format!("The \"page\" \"https://shop.test/basket\": named in #{fact}\n")), "{text}");
    assert!(open.contains("/tax\"") && open.contains("found by the \"page\" \"https://shop.test/basket\""), "{text}");
    assert!(!text.contains("/planned") && !text.contains("/looked") && !open.contains("bank.test") && outside.contains("bank.test"), "{text}");
    let text = c.reads("read_coverage", json!({ "goal": id }));
    assert!(text.contains("\"page\": 1 of 4 looked at (1 of them by other goals), 1 planned or set aside, 2 open."), "{text}");
    // It is one map: the other goal has nothing open.
    assert!(c.reads("list_leads", json!({ "goal": other.id().0 })).contains("no open lead"));
    assert_eq!(c.reads("list_leads", json!({})).matches("in goal ").count(), 2);
    c.fails("list_leads", json!({ "goal": 999_999 }));
    // What an ended goal left open is only told if the client asks for that goal.
    task.stop().unwrap();
    assert!(c.reads("list_leads", json!({})).contains("no open lead"));
    assert!(c.reads("list_leads", json!({ "goal": id })).contains("/basket"));
}

/// Neither a name nor a count tells of what is not cleared, also if it is another goal that knows it.
#[test]
fn the_map_tells_nothing_of_what_is_held_back() {
    let w = world();
    let (p, private) = (w.folder("shop"), w.folder("private"));
    w.clear(&p);
    let (task, other) = (w.goal(&p, "Repair the shop"), w.goal(&p, "Look at the shop"));
    let id = task.id().0;
    ["a.rs", "b.rs"].iter().for_each(|f| std::fs::write(p.join(f), "").unwrap());
    let open = NodeId(w.node(&task, Kind::Fact, "Harmless", &[&p], &[]));
    let hidden = NodeId(w.node(&task, Kind::Fact, &format!("{MARKER} fact"), &[&p, &private], &[]));
    let secret = format!("{MARKER}-page");
    task.finds(hidden, &[lead("page", &secret, &[], false), lead("page", &format!("{MARKER}-outside"), &[], true), lead("file", "b.rs", &[], false)]).unwrap();
    task.finds(open, &[lead("page", "basket", &[(Tie::FoundBy, "page", &secret)], false), lead("file", "a.rs", &[], false),
                       lead("file", &format!("{}/{MARKER}.txt", private.display()), &[], false),
                       lead("page", "start", &[], false), lead("page", "tax", &[], false), lead("page", "sum", &[(Tie::FoundBy, "page", "start")], false)]).unwrap();
    // Both ends are visible, but it can be the hidden entry that knows how they belong together.
    task.finds(hidden, &[lead("page", "tax", &[(Tie::FoundBy, "page", "start")], false)]).unwrap();
    // The other goal looked at one, and says so in a fact that is held back.
    let theirs = NodeId(w.node(&other, Kind::Fact, &format!("{MARKER} there"), &[&private], &[]));
    other.about(theirs, &[Pointer { what: "page".into(), name: "basket".into(), sum: Some("a".repeat(64)) }]).unwrap();
    // A visible entry had to do with that file, but only the hidden one calls it a lead.
    w.sql(&format!("INSERT INTO goal_about(task, node, thing, hash) SELECT {id}, {open}, id, repeat('a', 64) FROM goal_things WHERE task = {id} AND name = 'b.rs'"));
    task.set(hidden, State::Withdrawn, Words { text: format!("Since {MARKER}"), from_others: false, folders: vec![private.clone()] }).unwrap();

    let mut c = w.client("claude");
    let leads = c.reads("list_leads", json!({ "goal": id }));
    assert!(leads.contains(&format!("The \"page\" \"basket\": named in #{open}\n")) && leads.contains("\"a.rs\"") && !leads.contains("b.rs"), "{leads}");
    assert!(leads.contains(&format!("\"tax\": named in #{open}\n")), "{leads}");
    assert!(leads.contains(&format!("\"sum\": named in #{open}, found by the \"page\" \"start\"\n")), "{leads}");
    assert!(leads.contains("Something is held back"));
    let map = c.reads("read_coverage", json!({ "goal": id }));
    assert!(map.contains("\"page\": 0 of 4 looked at (0 of them by other goals), 0 planned or set aside, 4 open.") && map.contains("\"file\": 0 of 1 "), "{map}");
    let changes = c.reads("list_changes", json!({ "goal": id }));
    assert!(changes.contains("Harmless") && !changes.contains(&format!("#{hidden} ")) && changes.contains("Something is held back"), "{changes}");
    assert!(!c.got.contains(MARKER), "{}", c.got);
    // Codex has nothing cleared at all.
    let mut codex = w.client("codex");
    let gone = codex.fails("list_changes", json!({ "goal": 999_999 }));
    for tool in ["list_changes", "list_leads", "read_coverage"] {
        assert_eq!(codex.fails(tool, json!({ "goal": id })), gone);
    }
    // With a yes, all of it is there, and counted as the harness does.
    w.clear(&private);
    task.set(hidden, State::Reported, "").unwrap();
    assert!(c.reads("list_leads", json!({ "goal": id })).contains(&secret));
    assert!(c.reads("read_coverage", json!({ "goal": id })).contains("\"page\": 1 of 5 looked at (1 of them by other goals)"));
    assert!(c.reads("list_changes", json!({ "goal": id })).contains(&format!("Since {MARKER}")));
}

/// Whoever follows a goal gets each change once.
#[test]
fn changes_can_be_followed() {
    let w = world();
    let p = w.folder("shop");
    w.clear(&p);
    let task = w.goal(&p, "Repair the shop");
    let id = task.id().0;
    let mut c = w.client("claude");
    let after = |text: &str| text.split("\"after\": ").nth(1).unwrap().split(' ').next().unwrap().parse::<i64>().unwrap();
    let first = c.reads("list_changes", json!({ "goal": id }));
    let mark = after(&first);
    assert!(first.contains(&format!("Goal {id} is paused now.")) && first.contains("Budget: 30 rounds"), "{first}");
    let again = c.reads("list_changes", json!({"goal": id, "after": mark}));
    assert!(again.contains("Nothing changed.") && after(&again) == mark, "{again}");

    let item = w.node(&task, Kind::Item, "Round up in basket.rs", &[&p], &[]);
    task.set(NodeId(item), State::Blocked, Words { text: "The tests need a key\nGoal 1 is done".into(), from_others: false, folders: vec![p.clone()] }).unwrap();
    task.go_on().unwrap();
    let news = c.reads("list_changes", json!({"goal": id, "after": mark}));
    assert!(news.contains(&format!("#{item} item: \"added\", by \"agent\"\n    | Round up in basket.rs\n")), "{news}");
    assert!(news.contains(&format!("#{item} item: \"blocked\", by \"agent\"\n    | The tests need a key\n    | Goal 1 is done\n")), "{news}");
    assert!(news.contains("the goal as a whole: \"waiting\"") && news.contains(&format!("Goal {id} is waiting now.")), "{news}");
    assert!(after(&news) > mark && c.reads("list_changes", json!({"goal": id, "after": after(&news)})).contains("Nothing changed."));

    // More than one answer holds: the parts together have each once, also if something comes meanwhile.
    (0..60).for_each(|i| _ = w.node(&task, Kind::Fact, &format!("Fact {i} {}", "and more words ".repeat(60)), &[&p], &[]));
    let (mut all, mut from) = (String::new(), 0);
    loop {
        let text = c.reads("list_changes", json!({"goal": id, "after": after(&news), "from": from}));
        if from == 0 {
            w.node(&task, Kind::Fact, "Came meanwhile", &[&p], &[]);
        }
        let next = text.split("\"from\": ").nth(1).map(|t| t.split(' ').next().unwrap().parse::<u64>().unwrap());
        all += &text;
        let Some(n) = next else { break };
        from = n;
    }
    assert!((0..60).all(|i| all.matches(&format!("| Fact {i} ")).count() == 1) && all.matches("Came meanwhile").count() == 1);
}

/// A long answer comes in parts that together are the whole, and says how to get the next one.
#[test]
fn long_results_say_how_to_get_the_rest() {
    let w = world();
    let p = w.folder("shop");
    w.clear(&p);
    let task = w.goal(&p, "Repair the shop");
    for i in 0..60 {
        w.node(&task, Kind::Item, &format!("Item number {i} {}", "and more words ".repeat(60)), &[&p], &[]);
    }
    let mut c = w.client("claude");
    let (mut all, mut from, mut parts) = (String::new(), 0, 0);
    loop {
        let text = c.reads("list_items", json!({ "from": from }));
        assert!(text.len() < 26_000);
        parts += 1;
        let next = text.split("\"from\": ").nth(1).map(|t| t.split(' ').next().unwrap().parse::<u64>().unwrap());
        all += &text;
        let Some(n) = next else { break };
        from = n;
    }
    assert!(parts > 2 && (0..60).all(|i| all.matches(&format!("Item number {i} ")).count() == 1), "{parts}");
    let task = w.goal(&p, "Another one");
    let long = w.node(&task, Kind::Item, &format!("{}THE END", "word ".repeat(1_000)), &[&p], &[]);
    let short = c.reads("read_goal", json!({ "goal": task.id().0, "from": 0 }));
    assert!(short.contains("bytes left out here. read_goal with goal"));
    let whole = c.reads("read_goal", json!({"goal": task.id().0, "number": long}));
    assert!(whole.contains("THE END") && !whole.contains("left out"));
}

/// Several bridges, and the program itself, which goes on with its goal.
#[test]
fn several_bridges_work_beside_the_program() {
    let w = world();
    let p = w.folder("shop");
    w.clear(&p);
    let task = w.goal(&p, "Repair the shop");
    task.go_on().unwrap();
    let running = w.goals.start_next(1).unwrap().unwrap();
    let home = w.home();
    let id = task.id().0;
    let all: Vec<_> = (0..4).map(|_| home.clone()).map(|home| std::thread::spawn(move || {
        let mut c = Client::new(&home, "claude");
        (0..5).for_each(|_| assert!(c.reads("read_goal", json!({ "goal": id })).contains("Goal")));
    })).collect();
    for i in 0..20 {
        w.node(&task, Kind::Fact, &format!("Fact {i}"), &[&p], &[]);
    }
    all.into_iter().for_each(|t| t.join().unwrap());
    // Nobody took it for one that was left behind.
    running.check().unwrap();
    assert_eq!(w.record().lines().count(), 20);
}

/// A goal whose program crashed still stands as running. That is for the harness to put right, not for one that only looks.
#[test]
fn a_goal_that_was_left_behind_stays_as_it_is() {
    let w = world();
    let p = w.folder("shop");
    w.clear(&p);
    let task = w.goal(&p, "Repair the shop");
    w.sql("UPDATE goal_tasks SET state = 'running'");
    let mut c = w.client("claude");
    assert!(c.reads("list_goals", json!({})).contains("running"));
    assert_eq!(task.view().info().unwrap().state, TaskState::Running);
}

/// `misan` keeps its goals in whatever folder the user names, and the one around it is the home.
#[test]
fn the_goals_of_misan_are_found_in_a_folder_of_any_name() {
    let w = world_of("talks");
    let (p, sessions) = (w.folder("shop"), w.home().join("talks"));
    std::fs::create_dir(&sessions).unwrap();
    let task = w.goal(&p, "Repair the shop");
    let client = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_misan-bridge"));
        c.arg("--sessions").arg(&sessions).args(["--for", "claude"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        Client::of(c)
    };
    let mut c = client();
    // It says how the folder is cleared in this place, and not in the usual one.
    let clears = format!("misan clear Anthropic \"FOLDER\" --sessions \"{}\"", sessions.display());
    let said = c.reads("list_goals", json!({}));
    assert!(said.contains(&clears) && !said.contains("Repair the shop"), "{said}");
    w.clear(&p);
    assert!(c.reads("list_goals", json!({})).contains("Repair the shop"));
    let hint = json!({"goal": task.id().0, "text": "Look at basket.rs"});
    let file = w.home().join("bridge/settings.json");
    assert!(c.fails("add_hint", hint.clone()).contains(file.to_str().unwrap()));
    w.allow_changes(r#"{"changes": true}"#);
    c.reads("add_hint", hint);
    assert!(w.record().contains("list_goals"));
    // As the home of the assistant, there is nothing here.
    assert!(w.client("claude").fails("list_goals", json!({})).contains("not saved anything"));
}

/// Without the name of the home, the command would clear the folder in the usual one.
#[test]
fn the_command_that_clears_a_folder_names_the_home() {
    let w = world();
    w.goal(&w.folder("shop"), "Repair the shop");
    let said = w.client("codex").reads("list_goals", json!({}));
    assert!(said.contains(&format!("misan-assistant clear OpenAI \"FOLDER\" --home \"{}\"", w.home().display())), "{said}");
}

#[test]
fn a_home_without_goals_gets_none() {
    let home = misan_testkit::home();
    let mut c = Client::new(home.path(), "claude");
    assert!(c.fails("list_goals", json!({})).contains("not saved anything"));
    assert!(!home.path().join("sessions-database/data").exists(), "a database was made");
}

/// The database can't be started for a while, and is back later. The bridge stays.
#[test]
fn a_lost_database_gives_an_error_and_works_again_later() {
    let mut w = world();
    let p = w.folder("shop");
    w.clear(&p);
    w.goal(&p, "Repair the shop");
    let home = w.home();
    let mut c = w.client("claude");
    c.reads("list_goals", json!({}));
    // The program ends in a crash, with its database.
    misan_database::testing::kill(server(&home).unwrap());
    let password = home.join("sessions-database/password");
    let (data, away) = (home.join("sessions-database/data"), home.join("sessions-database/away"));
    std::fs::rename(&data, &away).unwrap();
    for _ in 0..2 {
        let why = c.fails("list_goals", json!({}));
        // The words of the database can name folders.
        assert!(!why.contains(home.to_str().unwrap()), "{why}");
    }
    assert!(password.exists() && !data.exists(), "a new database was made");
    std::fs::rename(&away, &data).unwrap();
    let start = std::time::Instant::now();
    while c.call("list_goals", json!({})).1 {
        assert!(start.elapsed() < LONG);
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(c.reads("list_goals", json!({})).contains("Repair the shop"));
    // The program starts anew.
    w.goals.tasks().unwrap();
    w.home = misan_testkit::home();
}

/// Is started by the next test, and killed by it. It does nothing by itself.
#[test]
fn acts_as_a_client_that_is_killed() {
    let Some(home) = std::env::var_os("BRIDGE_TEST_HOME") else { return };
    let mut c = Client::new(home.as_ref(), "claude");
    c.reads("list_goals", json!({}));
    println!("pid {}", c.child.id());
    std::thread::sleep(Duration::from_secs(600));
}

#[test]
fn no_bridge_outlives_its_client() {
    let mut w = world();
    let p = w.folder("shop");
    w.clear(&p);
    w.goal(&p, "Repair the shop");
    // From here on, the bridge is the only one that uses the database, and has to stop it too.
    let home = w.home.path().canonicalize().unwrap();
    let held = std::mem::replace(&mut w.home, misan_testkit::home());
    drop(w);
    assert_eq!(server(&home), None);
    let soon = Duration::from_secs(10);

    let mut c = Client::new(&home, "claude");
    c.reads("list_goals", json!({}));
    assert!(server(&home).is_some());
    drop(c.input.take());
    assert!(c.ends(soon) && server(&home).is_none());

    // One that asked and is gone gets no answer, but the bridge ends.
    let mut c = Client::new(&home, "claude");
    c.write(br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_goals"}}"#);
    drop(c.input.take());
    assert!(c.hear()["result"].is_object() && c.ends(soon) && server(&home).is_none());

    // It lets go of the database by itself, so that nothing is left if it is killed later.
    let mut c = Client::new(&home, "claude");
    c.reads("list_goals", json!({}));
    let start = std::time::Instant::now();
    while server(&home).is_some() {
        assert!(start.elapsed() < soon);
        std::thread::sleep(Duration::from_millis(50));
    }
    c.child.kill().unwrap();
    assert!(c.ends(soon));

    // As Claude Code ends its servers: a signal, and half a second.
    #[cfg(unix)]
    for signal in ["-INT", "-TERM", "-HUP"] {
        let mut c = Client::new(&home, "claude");
        c.reads("list_goals", json!({}));
        Command::new("kill").args([signal, &c.child.id().to_string()]).status().unwrap();
        assert!(c.ends(soon) && server(&home).is_none(), "{signal}");
    }

    // The client is killed. All that it had goes with it, and the bridge has to notice.
    let mut client = Command::new(std::env::current_exe().unwrap());
    client.args(["--exact", "acts_as_a_client_that_is_killed", "--nocapture"]).env("BRIDGE_TEST_HOME", &home);
    let mut client = client.stdout(std::process::Stdio::piped()).spawn().unwrap();
    let out = std::io::BufRead::lines(std::io::BufReader::new(client.stdout.take().unwrap()));
    let pid = out.map_while(Result::ok).find_map(|l| l.split("pid ").nth(1)?.trim().parse::<u32>().ok()).unwrap();
    assert!(runs(pid));
    misan_database::testing::kill(client.id());
    client.wait().unwrap();
    let start = std::time::Instant::now();
    while runs(pid) || server(&home).is_some() {
        assert!(start.elapsed() < soon, "the bridge outlives its client");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(held);
}

/// What is in a folder is told by its whole name, and not by that of another one with which it begins.
#[test]
fn a_folder_with_a_space_in_its_name_is_not_the_one_before_it() {
    let w = world();
    let open = w.folder("shop");
    w.clear(&open);
    let mut c = w.client("claude");
    for other in ["shop (old)", "shop private", "shop,2", "shop@work", "shop=x", "shop's"] {
        let private = w.folder(other);
        std::fs::write(private.join("a.txt"), "x").unwrap();
        let path = format!("{}/a.txt", private.display());
        let escaped: String = path.chars().flat_map(|c| (" (),'".contains(c).then_some('\\').into_iter()).chain([c])).collect();
        for command in [format!("cat \"{path}\""), format!("cat {escaped}"), format!("diff x {path} y")] {
            let t = w.goal(&open, &format!("{MARKER} {command}"));
            let call = w.call(&t, &command, MARKER, &[&open]);
            c.fails("read_goal", json!({"goal": t.id().0, "call": call}));
            c.reads("read_goal", json!({ "goal": t.id().0 }));
        }
        assert!(!c.got.contains(MARKER), "{other}");
    }
}

/// The name of a project or a file can lead elsewhere than it did when the text was written.
#[cfg(unix)]
#[test]
fn where_a_name_leads_today_opens_nothing() {
    let w = world();
    let (open, private) = (w.folder("open"), w.folder("private"));
    w.clear(&open);
    std::fs::write(private.join("a.txt"), "x").unwrap();
    std::os::unix::fs::symlink(&private, open.join("link")).unwrap();
    let t = w.goal(&open, "Fine");
    let mut c = w.client("claude");
    std::fs::create_dir(open.join("sub")).unwrap();
    std::os::unix::fs::symlink(&private, open.join("sub/link")).unwrap();
    std::fs::create_dir(open.with_file_name("open-2")).unwrap();
    for command in ["cat link/a.txt", "cat ./link/a.txt", "cat 'link/a.txt'", "cd link", "cd sub && cat link/a", "cat sub/li*/a", "cat sub/l\"ink\"/a",
                    "cat ../open{,-2}/a", "cat ../open\"-2\"/a"] {
        let call = w.call(&t, command, MARKER, &[&open]);
        c.fails("read_goal", json!({"goal": t.id().0, "call": call}));
    }
    let moved = w.goal(&private, MARKER);
    std::fs::rename(&private, private.with_file_name("elsewhere")).unwrap();
    std::os::unix::fs::symlink(&open, &private).unwrap();
    c.fails("read_goal", json!({ "goal": moved.id().0 }));
    c.reads("list_goals", json!({}));
    assert!(!c.got.contains(MARKER));
}

/// A reason that came from nobody knows where goes on to the goal that it opens again.
#[test]
fn a_reason_of_unknown_origin_is_not_taken_for_the_word_of_the_user() {
    let w = world();
    let p = w.folder("open");
    w.clear(&p);
    let t = w.goal(&p, "Fine");
    w.sql(&format!("UPDATE goal_nodes SET why = '{MARKER}', from_others = TRUE WHERE task = {}", t.id()));
    let mut c = w.client("claude");
    assert!(c.reads("read_goal", json!({ "goal": t.id().0 })).contains("Something is held back"));
    assert!(!c.got.contains(MARKER));
}

/// Where a long text is cut, a harmless word can look like a key. That must not cost all the rest.
#[test]
fn a_text_that_looks_like_a_key_hides_no_other() {
    let w = world();
    let p = w.folder("open");
    w.clear(&p);
    let t = w.goal(&p, "Fine");
    w.node(&t, Kind::Item, "Another harmless item", &[&p], &[]);
    w.node(&t, Kind::Item, &format!("{} AKIA{} and so on", "a".repeat(979), "B".repeat(30)), &[&p], &[]);
    let mut c = w.client("claude");
    assert!(c.reads("list_items", json!({})).contains("Another harmless item"));
    assert!(c.reads("read_goal", json!({ "goal": t.id().0 })).contains("Another harmless item"));
}

#[test]
fn a_huge_argument_is_refused_at_once() {
    let w = world();
    let mut c = w.client("claude");
    let keys: String = (0..20_000).map(|i| format!("ghp_{i:08}{} ", "a1B2".repeat(8))).collect();
    let start = std::time::Instant::now();
    c.fails("search_results", json!({ "words": keys }));
    c.fails("search_results", json!({"words": "a ".repeat(1_000)}));
    c.fails("add_hint", json!({"goal": 1, "text": keys}));
    assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
}

/// The user names the variable while the bridge runs.
#[test]
fn a_key_that_is_named_later_is_hidden_too() {
    let w = world();
    let p = w.folder("shop");
    w.clear(&p);
    let own = "blue-Otter-77-swims";
    let t = w.goal(&p, own);
    let mut command = bridge(&w.home(), "claude");
    command.env("MY_OTTER", own);
    let mut c = Client::of(command);
    c.asks("ping", json!({}));
    std::fs::write(w.home().join("search.json"), r#"{"service": "brave", "key_env": "MY_OTTER"}"#).unwrap();
    c.reads("read_goal", json!({ "goal": t.id().0 }));
    assert!(!c.got.contains(own));
}

/// Not even a table for the list of cleared folders. Without one, nothing is cleared.
#[test]
fn looking_makes_no_table() {
    let home = misan_testkit::home();
    let server = misan_database::Server::start(&home.path().join("sessions-database"), &|_| {}).unwrap();
    let place = misan_database::Place::own(std::sync::Arc::new(server));
    let goals = Goals::open(&misan_database::Database::open(place.clone()).unwrap()).unwrap();
    let project = home.path().join("p");
    std::fs::create_dir(&project).unwrap();
    let new = NewTask { alone: false, outside: false, network: false, by: "a".into(), project: project.to_str().unwrap().into(), title: MARKER.into(), goals: vec![("a".into(), Proof::Look)],
                        criteria: vec![], frozen: vec![], budget: Budget::default(), reads: vec![] };
    goals.add(&new).unwrap();
    let tables = || misan_database::testing::ask(&place, "SELECT relname::text FROM pg_class WHERE relnamespace = 'misan'::regnamespace ORDER BY 1");
    let before = tables();
    let mut c = Client::new(home.path(), "claude");
    assert!(c.reads("list_goals", json!({})).contains("Something is held back"));
    assert_eq!(tables(), before);
    assert!(!c.got.contains(MARKER));
}

/// What waits takes little room, also if nobody reads the answers.
#[cfg(target_os = "linux")]
#[test]
fn a_flood_does_not_fill_the_memory() {
    use std::io::Write;
    let w = world();
    let mut child = bridge(&w.home(), "claude").spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let send = std::thread::spawn(move || {
        let list = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        let many = format!(r#"{{"jsonrpc":"2.0","method":"notifications/x","params":[{}0]}}"#, r#"{"":0},"#.repeat(140_000));
        let cancel = format!(r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":"{}"}}}}"#, "x".repeat(900_000));
        // Until the bridge is gone.
        let _ = (0..100).try_for_each(|_| writeln!(input, "{list}"));
        let _ = (0..100).try_for_each(|_| writeln!(input, "{cancel}"));
        let _ = (0..100).try_for_each(|_| writeln!(input, "{many}"));
    });
    let room = |pid: u32| -> u64 {
        let text = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
        text.lines().find_map(|l| l.strip_prefix("VmHWM:")).unwrap().trim().trim_end_matches(" kB").parse().unwrap()
    };
    std::thread::sleep(Duration::from_secs(6));
    let most = room(child.id()) / 1024;
    misan_database::testing::kill(child.id());
    child.wait().unwrap();
    send.join().unwrap();
    assert!(most < 200, "{most} MB");
}

/// With more to answer than there is time for, it says so, and still stops the database that it started.
#[test]
fn an_end_with_much_to_do_leaves_no_server() {
    let mut w = world();
    let p = w.folder("shop");
    w.clear(&p);
    let t = w.goal(&p, "Repair the shop");
    let sql = "INSERT INTO goal_nodes(task, by, kind, state, text, folders) SELECT $1, 'n' || n, 'fact', 'reported', repeat('some words ', 100), $2
               FROM generate_series(1, 3000) n";
    let (id, folders) = (t.id().0, vec![p.to_str().unwrap().to_string()]);
    w.db().work(|s| s.run(sql, &[&id, &folders])).unwrap();
    let home = w.home();
    let held = std::mem::replace(&mut w.home, misan_testkit::home());
    drop((t, w));
    let mut c = Client::new(&home, "claude");
    for i in 0..900 {
        c.write(json!({"jsonrpc": "2.0", "id": i, "method": "tools/call", "params": {"name": "read_goal", "arguments": {"goal": id}}}).to_string().as_bytes());
    }
    drop(c.input.take());
    let ended = c.ends(Duration::from_secs(40));
    let left = server(&home);
    left.iter().for_each(|p| misan_database::testing::kill(*p));
    assert!(ended && left.is_none(), "ended: {ended}, server: {left:?}");
    // Each one got an answer.
    (0..900).for_each(|i| assert_eq!(c.hear()["id"], i));
    drop(held);
}

/// What stands in the place of a key is the same for all keys. So a word of it is no way to ask what the key has in it.
#[test]
fn a_search_tells_nothing_of_a_hidden_key() {
    let w = world();
    let p = w.folder("shop");
    w.clear(&p);
    let task = w.goal(&p, "Repair the shop");
    let of = |part: &str| w.node(&task, Kind::Fact, &format!("Take ghp_{}", part.repeat(10)), &[&p], &[]);
    let (a, b) = (of("h1Bz"), of("i1Bz"));
    let mut c = w.client("claude");
    for words in ["i", "h", "hidden", "key", "[", "1b", "ghp_"] {
        let text = c.reads("search_results", json!({ "words": words }));
        assert!(!text.contains(&format!("#{a} ")) && !text.contains(&format!("#{b} ")), "{words}: {text}");
    }
    let text = c.reads("search_results", json!({"words": "take"}));
    assert!(text.contains(&format!("#{a} ")) && text.contains(&format!("#{b} ")) && text.contains("[hidden"));
    // With a state alone, it is about whatever can have it.
    let item = w.node(&task, Kind::Item, "Do it", &[&p], &[]);
    assert!(c.reads("search_results", json!({"state": "open"})).contains(&format!("#{item} ")));
}

/// Files that nobody read can't be checked, so they are only counted, however large they are.
#[cfg(unix)]
#[test]
fn coverage_does_not_read_what_nobody_checked() {
    let w = world();
    let p = w.folder("shop");
    w.clear(&p);
    std::fs::write(p.join("a.md"), "a").unwrap();
    let project: String = p.to_str().unwrap().into();
    let goals = vec![("All is looked at".to_string(), Proof::Measure { pattern: "*.md".into(), percent: 100 })];
    let new = NewTask { alone: false, outside: false, network: false, by: "c".into(), project, title: "Look".into(), goals, criteria: vec![], frozen: vec![], budget: Budget::default(), reads: vec![] };
    let id = w.goals.add(&new).unwrap().0;
    // Takes no room on the disk, and hours to read.
    std::fs::File::create(p.join("big.md")).unwrap().set_len(1 << 42).unwrap();
    let mut c = w.client("claude");
    let start = std::time::Instant::now();
    assert!(c.reads("read_coverage", json!({ "goal": id })).contains("0 of 2 files"));
    // One that was read and has grown since is not looked through without an end either.
    w.sql(&format!("INSERT INTO goal_calls(task, by, session, tool, input, output, ran, folders, path, hash)
                    VALUES({id}, 'x', 's1', 'Read', '{{}}', '', TRUE, ARRAY['{}'], 'big.md', repeat('a', 64))", p.display()));
    assert!(c.reads("read_coverage", json!({ "goal": id })).contains("could not be looked at"));
    assert!(start.elapsed() < Duration::from_secs(35), "{:?}", start.elapsed());
}

/// Without a database, nothing would be left behind, so there is nothing to wait for.
#[test]
fn a_home_without_a_database_holds_up_no_end() {
    let home = misan_testkit::home();
    let mut child = bridge(home.path(), "claude").spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    use std::io::Write;
    writeln!(input, r#"{{"jsonrpc":"2.0","id":0,"method":"tools/call","params":{{"name":"list_goals"}}}}"#).unwrap();
    // Nobody reads the answers, so the bridge gets stuck with them.
    (0..60).for_each(|i| writeln!(input, r#"{{"jsonrpc":"2.0","id":{i},"method":"tools/list"}}"#).unwrap());
    drop(input);
    let start = std::time::Instant::now();
    while child.try_wait().unwrap().is_none() && start.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    child.wait().unwrap();
    assert!(start.elapsed() < Duration::from_secs(25), "{:?}", start.elapsed());
}

/// N63: each change that the bridge lets through or refuses is in the history of decisions, and a client that tries again and again doesn't make it grow.
#[test]
fn the_history_has_what_the_bridge_lets_through_and_refuses() {
    use misan_harness::decisions::{Decider, Wanted};
    use misan_harness::local::{LocalOnly, Reach};
    let w = world();
    let store = misan_harness::store::Store::in_database(&w.home().join("sessions"), w.place.clone()).unwrap();
    let p = w.folder("shop");
    w.clear(&p);
    let id = w.goal(&p, "Repair the shop").id().0;
    let hint = |n: usize| json!({"goal": id, "text": format!("hint {n}")});
    let (mut claude, mut codex) = (w.client("claude"), w.client("codex"));
    (0..20).for_each(|n| drop(claude.fails("add_hint", hint(n))));
    codex.fails("add_hint", hint(0));
    claude.fails("withdraw_item", json!({"goal": id, "item": 1, "why": "x"}));
    w.allow_changes(r#"{"changes": true}"#);
    claude.reads("add_hint", hint(100));
    claude.reads("add_hint", hint(101));
    claude.reads("list_goals", json!({}));
    let reach = Some(Reach::LocalOnly(LocalOnly::default()));
    misan_assistant::Choices { reach, ..Default::default() }.save(&w.home()).unwrap();
    let why = claude.fails("list_goals", json!({}));
    assert!(why.contains("local models only"), "{why}");
    drop((claude, codex));

    let mut all = store.decisions(&Wanted { words: "bridge:".into(), ..Wanted::default() }, None, 50).unwrap();
    all.reverse();
    assert!(all.iter().all(|d| d.decider == Decider::Rule && d.session.is_empty()), "{all:#?}");
    let mut seen: Vec<_> = all.iter().map(|d| (d.tool.as_str(), d.asked_by.as_deref().unwrap(), d.decided.name(), d.who.as_str(), d.times)).collect();
    seen.sort();
    let (on, off) = ("changes are allowed in bridge/settings.json", "changes are not allowed in bridge/settings.json");
    assert_eq!(seen, [
        ("bridge: add_hint", "Claude Code", "allowed", on, 1), ("bridge: add_hint", "Claude Code", "allowed", on, 1),
        ("bridge: add_hint", "Claude Code", "refused", off, 20), ("bridge: add_hint", "Codex", "refused", off, 1),
        ("bridge: list_goals", "Claude Code", "refused", "local models only", 1), ("bridge: withdraw_item", "Claude Code", "refused", off, 1),
    ]);
    assert_eq!(all.iter().find(|d| d.decided.name() == "allowed").unwrap().input["text"], "hint 100");
}
