//! One agent in several places: what it learned keeps the label of where, and a place that others can read recalls only its own.

mod common;
#[path = "common/stores.rs"]
mod stores;
use common::*;
use misan_harness::agent::Agent;
use misan_harness::model::*;
use misan_harness::place::Place;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::{Store, Which};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

type Call<'a> = (&'a str, Value);

struct Home {
    dir: tempfile::TempDir,
    root: PathBuf,
    user: Arc<Script>,
}

fn home() -> Home {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("p");
    std::fs::create_dir(&root).unwrap();
    Home { root, dir, user: Arc::default() }
}

fn window() -> Place {
    Place::private("window")
}

fn direct() -> Place {
    Place::private("discord:dm:5")
}

/// A server where this person speaks. Only 5 is the agent's user.
fn server(id: &str, who: &'static str) -> Place {
    Place::shared(&format!("discord:server:{id}"), move || Some(who.into()), move || who == "5")
}

fn save(name: &str, text: &str) -> Call<'static> {
    ("MemorySave", json!({"name": name, "description": format!("About {name}"), "text": text, "scope": "user"}))
}

fn read(name: &str) -> Call<'static> {
    ("MemoryRead", json!({ "names": [name] }))
}

fn everywhere(mut call: Call<'static>) -> Call<'static> {
    call.1["everywhere"] = json!(true);
    call
}

fn results(a: &Agent) -> Vec<ToolResult> {
    a.messages().iter().filter_map(|m| if let Message::Results(r) = m { Some(r.clone()) } else { None }).flatten().collect()
}

impl Home {
    fn store(&self) -> Store {
        stores::open(&self.dir.path().join("store"))
    }
    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.path().join("memory/user").join(format!("{name}.md"))).unwrap()
    }
    async fn go(&self, at: Option<Place>, say: &str, list: &[Call<'_>], change: impl FnOnce(&mut Config)) -> (Agent, Arc<Fake>) {
        let mut replies: Vec<_> = list.iter().map(|c| calls(std::slice::from_ref(c))).collect();
        replies.push(says("done"));
        let model = Arc::new(Fake { replies: Mutex::new(replies), ..Fake::default() });
        let mut c = Config::new(model.clone(), Settings::new(&self.root).unwrap(), self.user.clone());
        c.skills.clear();
        c.options = no_retries();
        c.memory = Some(self.dir.path().join("memory"));
        c.store = Some(self.store());
        c.place = at;
        change(&mut c);
        let mut agent = session::start(c).await.unwrap();
        agent.say(say, &mut |_| {}).await.unwrap();
        (agent, model)
    }
    /// The results, and all that the model got at first.
    async fn at(&self, at: Place, list: &[Call<'_>]) -> (Vec<ToolResult>, String) {
        let (agent, model) = self.go(Some(at), "go on", list, |_| {}).await;
        let first = format!("{:?}", model.sent.lock().unwrap()[0]);
        (results(&agent), first)
    }
}

#[tokio::test]
async fn each_memory_says_where_it_was_learned_and_private_places_recall_all() {
    let h = home();
    h.at(window(), &[save("tea", "green")]).await;
    h.at(direct(), &[save("cat", "Mia")]).await;
    h.at(server("7", "5"), &[save("raid", "at nine")]).await;
    assert!(h.file("tea").contains("\nplace: window\n"), "{}", h.file("tea"));
    assert!(h.file("cat").contains("\nplace: discord:dm:5\n"));
    assert!(h.file("raid").contains("\nplace: discord:server:7:5\n"));
    for at in [window(), direct()] {
        let (r, first) = h.at(at, &[read("raid")]).await;
        assert!(["About tea", "About cat", "About raid"].iter().all(|t| first.contains(t)), "{first}");
        assert!(r[0].text.contains("learned in discord:server:7:5"), "{}", r[0].text);
    }
    // Without a place, all is as it was.
    let (_, model) = h.go(None, "go on", &[save("plain", "one")], |_| {}).await;
    assert!(!h.file("plain").contains("place:") && format!("{:?}", model.sent.lock().unwrap()[0]).contains("About cat"));
}

#[tokio::test]
async fn a_server_recalls_only_its_own_unless_the_user_asks() {
    let h = home();
    h.at(direct(), &[save("cat", "Mia sleeps"), save("profile-of-mine", "secret plan")]).await;
    h.at(server("8", "5"), &[save("other", "from server eight")]).await;
    h.at(server("7", "6"), &[save("raid", "at nine")]).await;
    h.go(None, "go on", &[save("old", "unlabelled")], |_| {}).await;
    // Someone else speaks.
    let find = ("MemoryRead", json!({"query": "Mia sleeps"}));
    let (r, first) = h.at(server("7", "6"), &[("MemoryRead", json!({})), read("cat"), find.clone(), everywhere(read("cat")), save("cat", "x"), ("MemoryDelete", json!({"name": "cat"}))]).await;
    assert!(first.contains("About raid"), "{first}");
    for hidden in ["About cat", "About other", "About old", "Mia"] {
        assert!(!first.contains(hidden), "{first}");
        assert!(r.iter().all(|r| !r.text.contains(hidden)), "{r:?}");
    }
    assert!(r[1].error && r[2].error && r[3].error && r[4].error && r[5].error, "{r:?}");
    assert!(r[4].text.contains("from another place") && r[3].text.contains("only for when your user asks"), "{r:?}");
    // The user asks, and what is saved after that keeps the labels of what was told.
    let (r, first) = h.at(server("7", "5"), &[read("cat"), everywhere(find), save("both", "Mia joins the raid")]).await;
    assert!(!first.contains("About cat"));
    assert!(r[0].error && r[0].text.contains("set everywhere"), "{r:?}");
    assert!(r[1].text.contains("Mia sleeps") && r[1].text.contains("learned in discord:dm:5"), "{r:?}");
    assert!(h.file("both").contains("discord:server:7:5") && h.file("both").contains("discord:dm:5"), "{}", h.file("both"));
    let (_, first) = h.at(server("7", "6"), &[]).await;
    assert!(!first.contains("About both"), "{first}");
}

#[tokio::test]
async fn a_change_never_opens_a_memory_to_more_places() {
    let h = home();
    h.go(None, "go on", &[save("old", "unlabelled")], |_| {}).await;
    h.at(server("7", "5"), &[everywhere(read("old")), save("old", "changed")]).await;
    assert!(h.file("old").contains("before") && h.file("old").contains("changed"), "{}", h.file("old"));
    h.at(server("7", "5"), &[save("raid", "at nine")]).await;
    h.at(direct(), &[read("raid"), save("raid", "at ten, says Mia in private")]).await;
    let (_, first) = h.at(server("7", "6"), &[]).await;
    assert!(!first.contains("About raid") && !first.contains("About old"), "{first}");
}

/// A program without a place, such as one from before there were any, can have heard it anywhere.
#[tokio::test]
async fn a_change_from_nowhere_never_opens_a_memory_either() {
    let h = home();
    h.at(server("7", "5"), &[save("trip", "to the sea")]).await;
    let (_, first) = h.at(server("7", "6"), &[]).await;
    assert!(first.contains("About trip"), "{first}");
    h.go(None, "go on", &[read("trip"), save("trip", "to the clinic, says Mia in private")], |_| {}).await;
    assert!(h.file("trip").contains("clinic") && h.file("trip").contains("before"), "{}", h.file("trip"));
    let (r, first) = h.at(server("7", "6"), &[read("trip")]).await;
    assert!(!first.contains("About trip") && r[0].error && !r[0].text.contains("clinic"), "{r:?} {first}");
    let (r, _) = h.at(window(), &[read("trip")]).await;
    assert!(r[0].text.contains("clinic"), "{r:?}");
}

#[tokio::test]
async fn the_files_of_the_memory_can_not_be_read_around_the_tools_where_others_read() {
    let h = home();
    h.at(direct(), &[save("cat", "Mia")]).await;
    let path = h.dir.path().join("memory/user/cat.md");
    let (r, _) = h.at(server("7", "5"), &[("Read", json!({"file_path": path}))]).await;
    assert!(r[0].error && !r[0].text.contains("Mia"), "{r:?}");
}

#[tokio::test]
async fn the_history_of_a_server_holds_only_what_was_said_there() {
    let h = home();
    let find = ("HistorySearch", json!({"query": "zebra"}));
    h.go(Some(direct()), "my zebra is called Mia", &[], |_| {}).await;
    h.go(Some(server("8", "5")), "the zebra of server eight", &[], |_| {}).await;
    h.go(None, "an old zebra", &[], |_| {}).await;
    h.go(Some(server("7", "6")), "a zebra came to the raid", &[], |_| {}).await;
    let (r, _) = h.at(server("7", "6"), &[find.clone(), everywhere(find.clone())]).await;
    assert!(r[0].text.contains("came to the raid"), "{r:?}");
    assert!(!r[0].text.contains("Mia") && !r[0].text.contains("eight") && !r[0].text.contains("old"), "{r:?}");
    assert!(r[1].error && !r[1].text.contains("Mia"), "{r:?}");
    let (r, _) = h.at(server("7", "5"), &[everywhere(find.clone()), save("found", "a zebra")]).await;
    assert!(["Mia", "eight", "old", "raid"].iter().all(|t| r[0].text.contains(t)), "{r:?}");
    assert!(["before", "discord:dm:5", "discord:server:8"].iter().all(|t| h.file("found").contains(t)), "{}", h.file("found"));
    // The number of a message from elsewhere opens nothing.
    let hit = r[0].text.split("\n\n[").find(|t| t.contains("Mia")).unwrap().split(']').next().unwrap().parse::<i64>().unwrap();
    let show = ("HistoryRead", json!({ "message": hit }));
    let (r, _) = h.at(server("7", "5"), &[show.clone(), everywhere(show)]).await;
    assert!(r[0].error && r[1].text.contains("Mia"), "{r:?}");
    let (r, _) = h.at(window(), &[find]).await;
    assert!(["Mia", "eight", "old", "raid"].iter().all(|t| r[0].text.contains(t)), "{r:?}");
}

#[tokio::test]
async fn what_the_user_had_recalled_is_not_found_by_others_later_and_a_restart_does_not_forget_it() {
    let h = home();
    h.at(direct(), &[save("cat", "Mia sleeps on the piano")]).await;
    let (agent, _) = h.go(Some(server("7", "5")), "what of my cat", &[everywhere(read("cat"))], |_| {}).await;
    let id = h.store().list(&Which::default()).unwrap()[0].id.clone();
    drop(agent);
    let (r, _) = h.at(server("7", "6"), &[("HistorySearch", json!({"query": "piano"}))]).await;
    assert!(r[0].error, "{r:?}");
    let (r, _) = h.at(server("7", "6"), &[("HistorySearch", json!({"query": "what of my cat"}))]).await;
    let n = r[0].text.split("\n\n[").nth(1).unwrap().split(']').next().unwrap().parse::<i64>().unwrap();
    let (r, _) = h.at(server("7", "6"), &[("HistoryRead", json!({ "message": n }))]).await;
    assert!(r[0].text.contains("What it recalled from other places") && !r[0].text.contains("piano"), "{r:?}");
    h.go(Some(server("7", "5")), "note it", &[save("later", "about it")], |c| c.resume = Some(id)).await;
    assert!(h.file("later").contains("discord:dm:5"), "{}", h.file("later"));
}
