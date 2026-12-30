//! One home for the window and all other places: what is learned at one is there at the others, with a label, and where others read, only the owner has it told.

use super::*;
use crate::{bring, places};

const DIRECT: u64 = 77;
const OTHER: u64 = 12;

/// With the home that the window has, direct messages, and channels in two servers.
fn shared() -> Test {
    shared_in(tempfile::tempdir().unwrap())
}

fn shared_in(dir: tempfile::TempDir) -> Test {
    let front = Arc::new(Fake::default());
    *lock(&front.direct) = Some(DIRECT);
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let home = dir.path().join("home");
    let t = open_at(front, dir, OWNER, |s| (s.work, s.home) = (Some(work), Some(home)));
    t.host.keep(THREAD, 7, Some(9)).unwrap();
    t.host.keep(OTHER, 7, Some(8)).unwrap();
    t.host.keep_direct(DIRECT, None).unwrap();
    t
}

fn save(name: &str) -> Reply {
    call("MemorySave", json!({"name": name, "description": format!("About {name}"), "text": format!("All of {name}"), "scope": "user"}))
}

fn everywhere(name: &str) -> Reply {
    call("MemoryRead", json!({"names": [name], "everywhere": true}))
}

impl Test {
    /// Says this in a thread, where the agent then makes this call. Gives what came of it, and all that the model had.
    async fn at(&self, thread: u64, by: u64, does: Reply) -> (String, String) {
        self.replies([does]);
        self.host.hear(thread, said(by, "Go on")).await;
        let last = lock(&self.model.last).clone();
        (self.result().0, format!("{} {:?}", last.2, last.0))
    }
    fn memory(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.path().join("home/memory/user").join(format!("{name}.md"))).unwrap()
    }
}

#[tokio::test]
async fn what_is_learned_at_one_place_is_known_at_all_and_servers_hear_only_their_own_unless_the_owner_asks() {
    let t = shared();
    t.at(DIRECT, OWNER, save("sloops")).await;
    t.at(THREAD, OWNER, save("raids")).await;
    assert!(t.memory("sloops").contains(&format!("\nplace: town:dm:{OWNER}\n")), "{}", t.memory("sloops"));
    assert!(t.memory("raids").contains(&format!("\nplace: town:server:9:{OWNER}\n")), "{}", t.memory("raids"));

    // Another server has neither, also if someone else has the agent look.
    let (got, all) = t.at(OTHER, GUEST, everywhere("sloops")).await;
    assert!(!all.contains("About sloops") && !all.contains("About raids") && !got.contains("All of sloops"), "{got} {all}");
    // The owner has. What is saved after that says that it can hold some of it.
    let (got, _) = t.at(OTHER, OWNER, everywhere("sloops")).await;
    assert!(got.contains("All of sloops") && got.contains("Others may read"), "{got}");
    t.at(OTHER, OWNER, save("boats")).await;
    assert!(t.memory("boats").contains(&format!("\nplace: town:server:8:{OWNER}, town:dm:{OWNER}\n")), "{}", t.memory("boats"));

    // The window has it all, in the same home.
    let a = t.host.assistant().unwrap();
    let c = a.conversation(None).unwrap();
    assert!(c.place.as_ref().is_some_and(|p| p.label() == places::WINDOW && !p.is_shared()) && c.memory == Some(t.dir.path().join("home/memory")));
    // A conversation of a server stays one there, also where only the owner sits.
    let c = a.conversation(t.host.session(THREAD).as_deref()).unwrap();
    assert!(c.place.is_some_and(|p| p.is_shared() && p.labels() == [format!("town:server:9:{OWNER}")]));
}

#[tokio::test]
async fn long_tasks_and_conversations_are_not_listed_where_others_read() {
    let t = shared();
    let task = json!({"name": "masts", "goal": "Know all masts", "done_when": "All are known", "next": "Look."});
    t.replies([call("LongTask", task)]);
    tokio::join!(t.host.hear(DIRECT, said(OWNER, "Do that")), async { let (id, _) = t.question().await; t.front.answer(&id, Answer::Yes) });
    let read = || call("LongTaskRead", json!({}));
    assert!(t.at(DIRECT, OWNER, read()).await.1.contains("masts"));
    let (got, all) = t.at(THREAD, GUEST, read()).await;
    assert!(!got.contains("masts") && !all.contains("masts"), "{got} {all}");
    assert!(t.at(THREAD, OWNER, read()).await.0.contains("masts"));

    let [private, public] = [DIRECT, THREAD].map(|at| t.host.session(at).unwrap());
    let list = async |at| t.host.command(at, "resume", "").await;
    assert!(list(DIRECT).await.contains(&private) && !list(DIRECT).await.contains(&public));
    assert!(list(THREAD).await.contains(&public) && !list(THREAD).await.contains(&private));
    assert!(t.host.command(THREAD, "clear", "").await.contains("anew"));
    assert!(t.host.command(DIRECT, "resume", &public).await.contains("no such"));
    assert!(t.host.command(THREAD, "resume", &public).await.contains("goes on"));
}

#[tokio::test]
async fn threads_from_before_there_were_labels_count_as_read_by_others() {
    let t = shared();
    let forget = |at| t.host.change(at, |t| t.label = None).unwrap();
    [THREAD, DIRECT].into_iter().for_each(forget);
    t.host.direct().await;
    assert_eq!([THREAD, DIRECT].map(|at| t.host.label_of(at)), ["town:server:0".to_string(), format!("town:dm:{OWNER}")]);
    t.host.settle(THREAD, Some(9)).unwrap();
    assert_eq!(t.host.label_of(THREAD), "town:server:9");
}

/// Else somebody else would get to know what the first one said in private.
#[test]
fn a_home_belongs_to_one_owner() {
    let t = shared();
    let Test { dir, host, .. } = t;
    let setup = |owner| Setup { owner, model: Arc::new(Scripted::default()), data: dir.path().join("other"), home: Some(dir.path().join("home")), database: Wanted::Last, project: None, work: Some(dir.path().join("work")), mcp: vec![], allow: vec![], choices: Choices::default(), key: None, web: false, keys: vec![], thinks: None, efforts: vec![], pause: Pause::default() };
    drop(host);
    let open = |owner| {
        let setup = setup(owner);
        let base = base(&setup);
        Host::open(setup, Arc::new(Place(Arc::default())), &base).map(drop)
    };
    let why = open(GUEST).unwrap_err().to_string();
    assert!(why.contains("--home"), "{why}");
    open(OWNER).unwrap();
}

/// Before, the place had a home of its own.
#[tokio::test]
async fn what_was_learned_in_a_home_of_its_own_comes_over_once_and_stays_there_too() {
    let dir = tempfile::tempdir().unwrap();
    let t = work_in(dir, |_| {});
    let task = json!({"name": "masts", "goal": "Know all masts", "done_when": "All are known", "next": "Look."});
    t.at(THREAD, OWNER, save("sloops")).await;
    t.replies([call("LongTask", task)]);
    tokio::join!(t.hear(OWNER, "Do that"), async { let (id, _) = t.question().await; t.front.answer(&id, Answer::Yes) });
    let session = t.host.session(THREAD).unwrap();
    let old = t.host.setup.home();
    let Test { dir, host, .. } = t;
    drop(host);
    // As it was before there were labels.
    let memory = old.join("memory/user/sloops.md");
    let text = std::fs::read_to_string(&memory).unwrap();
    std::fs::write(&memory, text.lines().filter(|l| !l.starts_with("place:")).map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    let skill = |home: &Path| home.join("agents/assistant/learned/skills/knots/SKILL.md");
    let character = |home: &Path| home.join("agents/assistant/SELF.md");
    let new = dir.path().join("home");
    for (home, about) in [(&old, "Old"), (&new, "New")] {
        std::fs::create_dir_all(skill(home).parent().unwrap()).unwrap();
        std::fs::write(skill(home), format!("---\nname: knots\ndescription: {about}\n---\n{about}\n")).unwrap();
        std::fs::write(character(home), format!("{about} character")).unwrap();
    }
    let (there, here) = (base_of(&old), base_of(&new));
    crate::Choices::lists(&there).unwrap().session(true).counts(&[dir.path().join("work")]).unwrap();
    let said = Mutex::new(vec![]);
    for _ in 0..2 {
        bring::copy(&there, &here, "town", OWNER, &|t| lock(&said).push(t.to_string())).unwrap();
    }
    let said = lock(&said).clone();
    assert!(said[0].contains("1 conversations, 1 memories, 1 notes") && said[0].contains("1 open long") && said[0].contains("SELF.md"), "{said:?}");
    assert!(said[1].contains("0 conversations"), "{said:?}");
    assert_eq!(std::fs::read_to_string(character(&new)).unwrap(), "New character");
    let beside = std::fs::read_to_string(new.join("agents/assistant/learned/skills/knots-town/SKILL.md")).unwrap();
    assert!(beside.contains("name: knots-town\n") && beside.contains("Old"), "{beside}");
    assert!(memory.exists() && std::fs::read_to_string(character(&old)).unwrap() == "Old character");
    assert_eq!(here.store().get(&session).unwrap().place.as_deref(), Some("town:server:9"), "it had one");
    assert!(crate::Choices::lists(&here).unwrap().read().unwrap().iter().any(|f| f.ends_with("work")));
    drop((there, here));

    let t = shared_in(dir);
    assert!(t.memory("sloops").contains("\nplace: town:before\n"), "{}", t.memory("sloops"));
    assert_eq!(t.host.session(THREAD), Some(session));
    // The conversation goes on where it was, and only in private it is recalled unasked.
    t.hear(OWNER, "Still there?").await;
    assert_eq!(users(&t.sent()), ["Go on", "Do that", "Still there?"]);
    let (_, all) = t.at(DIRECT, OWNER, call("LongTaskRead", json!({}))).await;
    assert!(all.contains("About sloops") && all.contains("masts"), "{all}");
}
