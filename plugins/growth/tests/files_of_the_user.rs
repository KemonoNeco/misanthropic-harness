//! The files that say who an agent is and what it may do, in a session with the plugin and with leave to change itself.

mod common;
use common::*;
use misan_harness::guard::Answer;
use misan_harness::session;
use serde_json::json;

/// A3. The user is asked whichever of the usual tools changes such a file, and whatever they allowed for these tools.
#[tokio::test]
async fn the_usual_tools_ask_for_each_file_that_says_what_an_agent_is_or_may_do() {
    let files = ["agents/ada/SELF.md", "agents/ada/USER.md", "agents/ada/AGENTS.md", "agents/ada/agent.toml", "project/AGENTS.md", "project/CLAUDE.md", "agents/bob/SELF.md"];
    for file in files {
        for tool in ["Edit", "Write", "Bash"] {
            for yes in [false, true] {
                let w = World::new();
                std::fs::create_dir_all(w.dir.path().join("agents/bob")).unwrap();
                let path = w.dir.path().join(file);
                // Also a valid agent.toml.
                std::fs::write(&path, "# old\n").unwrap();
                let text = path.to_str().unwrap().replace('\\', "/");
                let input = match tool {
                    "Edit" => json!({"file_path": text, "old_string": "# old", "new_string": "# new"}),
                    "Write" => json!({"file_path": text, "content": "# new\n"}),
                    _ => json!({"command": format!("echo '# new' > '{text}'")}),
                };
                if yes {
                    w.user.answers.lock().unwrap().push_back(Answer::Yes);
                }
                let steps = vec![call("Read", json!({"file_path": text})), call(tool, input)];
                let t = w.talk_with(&[("Change it", steps)], |c| {
                    c.settings = ["Read", "Edit", "Write", "Bash"].iter().fold(c.settings.clone(), |s, t| s.allow(t).unwrap());
                }).await;
                let asked: Vec<_> = w.user.asked.lock().unwrap().iter().map(|q| q.tool.clone()).collect();
                assert_eq!(asked, [tool], "{file}: {:?}", t.results);
                assert_eq!((t.results[0].error, t.results[1].error), (false, !yes), "{file} {tool}: {:?}", t.results);
                assert_eq!(std::fs::read_to_string(&path).unwrap(), if yes { "# new\n" } else { "# old\n" }, "{file} {tool}");
            }
        }
    }
}

/// A12. Conversations, changes of its character, notes, skills and memory, an undo, and doing without the plugin.
#[tokio::test]
async fn the_four_old_files_stay_the_same_to_the_byte() {
    let w = World::new();
    // Of the kinds that a program could tidy up: other line ends, a mark at the start, spaces and no line end.
    let old: [(&str, &[u8]); 4] = [
        ("IDENTITY.md", b"You are Bob.\r\n\r\n"),
        ("SOUL.md", b"\xef\xbb\xbfYou are calm.  \n\n\n"),
        ("USER.md", b"Likes tea."),
        ("AGENTS.md", b"\tBe exact.\r\nBe k\xc3\xbchn.\n\r\n"),
    ];
    for (name, bytes) in old {
        std::fs::write(w.ada().join(name), bytes).unwrap();
    }
    let same = |when: &str| {
        for (name, bytes) in old {
            assert_eq!(std::fs::read(w.ada().join(name)).unwrap(), bytes, "{name} {when}");
        }
    };
    let t = w.talk(&[("Hi", vec![])]).await;
    assert!(["You are Bob.", "You are calm.", "Likes tea.", "Be exact."].iter().all(|s| t.system.contains(s)), "{}", t.system);
    same("after a conversation");
    let steps = vec![
        change("self", json!({"new": "I am Bob, and loud.", "quote": "be loud"})),
        change("note", json!({"name": "tone", "text": "Loud is fine here."})),
        call("MemorySave", json!({"name": "loud", "description": "Wants it loud", "text": "Loud.", "from_user": true})),
    ];
    let greet = skill("greeting", "greet the user", json!({"quote": "say hello first", "corrects": "Answer to Be loud"}));
    let t = w.talk(&[("Be loud", steps), ("No, say hello first", vec![greet])]).await;
    assert!(t.results.iter().all(|r| !r.error), "{:?}", t.results);
    same("after it wrote about itself");
    let t = w.talk(&[("Hi", vec![call("LearnedUndo", json!({"undo": 1}))])]).await;
    assert!(!t.results[0].error && t.system.contains("I am Bob, and loud.") && !t.system.contains("You are calm."), "{:?} {}", t.results, t.system);
    assert!(w.text("SELF.md").is_none_or(|t| !t.contains("loud")));
    same("after its own text stood in for two of them, and was taken back");
    let mut agent = session::start(w.bare(vec![])).await.unwrap();
    agent.say("Hi", &mut |_| {}).await.unwrap();
    same("without the plugin");
}
