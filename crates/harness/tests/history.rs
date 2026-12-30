//! Searching earlier sessions, and this one before it was summed up.

mod common;
#[path = "common/stores.rs"]
mod stores;
use common::*;
use misan_harness::agent::{Agent, Options};
use misan_harness::features::Feature;
use misan_harness::guard::Answer;
use misan_harness::model::*;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::store::{Store, Which};
use misan_harness::tools::mcp::Server;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

struct Place {
    dir: tempfile::TempDir,
    root: PathBuf,
    user: Arc<Script>,
}

type Call<'a> = (&'a str, Value);

fn place() -> Place {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("p");
    std::fs::create_dir(&root).unwrap();
    Place { root, dir, user: Arc::default() }
}

fn find(words: &str) -> Call<'static> {
    ("HistorySearch", json!({ "query": words }))
}

fn show(n: &str) -> Call<'static> {
    ("HistoryRead", json!({"message": n.parse::<i64>().unwrap()}))
}

fn results(a: &Agent) -> Vec<ToolResult> {
    a.messages().iter().filter_map(|m| if let Message::Results(r) = m { Some(r.clone()) } else { None }).flatten().collect()
}

/// The number of the first hit that has these words.
fn number(text: &str, words: &str) -> String {
    let hit = text.split("\n\n[").skip(1).find(|h| h.contains(words)).unwrap_or_else(|| panic!("{words}: {text}"));
    hit.split(']').next().unwrap().into()
}

impl Place {
    fn store(&self) -> Store {
        stores::open(&self.dir.path().join("store"))
    }
    fn config(&self, model: Arc<dyn Model>, project: &Path) -> Config {
        let mut c = Config::new(model, Settings::new(project).unwrap(), self.user.clone());
        c.skills.clear();
        c.options = no_retries();
        c.store = Some(self.store());
        c
    }
    async fn run_in(&self, project: &Path, say: &str, list: &[Call<'_>], change: impl FnOnce(&mut Config)) -> (Vec<ToolResult>, Arc<Fake>) {
        let mut replies: Vec<_> = list.iter().map(|c| calls(std::slice::from_ref(c))).collect();
        replies.push(says("done"));
        let model = Arc::new(Fake { replies: Mutex::new(replies), ..Fake::default() });
        let mut c = self.config(model.clone(), project);
        change(&mut c);
        let mut agent = session::start(c).await.unwrap();
        agent.say(say, &mut |_| {}).await.unwrap();
        (results(&agent), model)
    }
    /// Saves a message as older versions did, which left keys in it.
    async fn saved_before(&self, message: &str) {
        self.run("PLACEHOLDER", &[]).await;
        let text = message.replace('\'', "''");
        let data = json!(text).to_string();
        let folder = self.dir.path().join("store");
        stores::beside(&folder, &format!("UPDATE events SET data = replace(data, 'PLACEHOLDER', '{}')", data.trim_matches('"')));
        stores::beside(&folder, &format!("UPDATE words SET text = replace(text, 'PLACEHOLDER', '{text}')"));
        assert_eq!(self.store().list(&Which::default()).unwrap()[0].messages, 2);
        let words = "to_tsvector('simple', regexp_replace(text, '[^[:alnum:]]+', ' ', 'g'))";
        stores::beside(&folder, &format!("UPDATE words SET found = {words}"));
    }
    async fn run(&self, say: &str, list: &[Call<'_>]) -> Vec<ToolResult> {
        self.run_in(&self.root, say, list, |_| {}).await.0
    }
}

#[tokio::test]
async fn a_later_session_finds_what_was_said_and_what_tools_gave_and_sees_what_is_around_it() {
    let p = place();
    let file = p.root.join("build.log");
    std::fs::write(&file, format!("{}error E0599: no method quux", "line\n".repeat(2_000))).unwrap();
    p.run("the walnut release fails since yesterday", &[("Read", json!({"file_path": file, "offset": 1_990}))]).await;
    let r = p.run("go", &[find("walnut release"), find("E0599"), find("how did we fix the walnuts problem"), find("zebra")]).await;
    assert!(!r[0].error && r[0].text.contains("the user") && r[0].text.contains("fails since yesterday"), "{}", r[0].text);
    assert!(!r[1].error && r[1].text.contains("output of tools") && r[1].text.contains("quux"), "{}", r[1].text);
    // Not all of the words are there, and one only in another form.
    assert!(!r[2].error && r[2].text.contains("fails since yesterday"), "{}", r[2].text);
    assert!(r[3].error);
    let r = p.run("go", &[find("releases"), show(&number(&r[1].text, "quux"))]).await;
    assert!(!r[0].error && r[0].text.contains("fails since yesterday"), "{}", r[0].text);
    let around = &r[1].text;
    assert!(around.contains("fails since yesterday") && around.contains("It called Read with") && around.contains("done"), "{around}");
}

/// Japanese, Chinese and Thai put no space between words.
#[tokio::test]
async fn a_word_is_found_in_text_without_spaces() {
    let p = place();
    p.run("会議は毎週火曜日に行います", &[]).await;
    p.run("猫が好きです。Rustも使う", &[]).await;
    p.run("我们明天去北京开会", &[]).await;
    p.run("ฉันชอบกินข้าวผัด", &[]).await;
    let all = [("火曜日", "会議は"), ("会議", "毎週"), ("猫", "好き"), ("Rust", "猫が"), ("北京", "我们"), ("ข้าว", "ฉัน")];
    for (word, beside) in all {
        let r = p.run("go", &[find(word)]).await;
        assert!(!r[0].error && r[0].text.contains(beside), "{word}: {}", r[0].text);
    }
    // All of these letters are there, but not in this order.
    assert!(p.run("go", &[find("曜火")]).await[0].error);
}

#[tokio::test]
async fn only_sessions_of_the_same_agent_and_project_are_found() {
    let p = place();
    p.run("the walnut plan", &[]).await;
    let first = p.run("go", &[find("walnut")]).await;
    let n = number(&first[0].text, "walnut");
    let other = p.dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    let (r, _) = p.run_in(&other, "go", &[find("walnut"), show(&n)], |_| {}).await;
    assert!(r[0].error && r[1].error, "{r:?}");
    let agents = p.dir.path().join("agents");
    std::fs::create_dir_all(agents.join("ada")).unwrap();
    std::fs::write(agents.join("ada/AGENTS.md"), "You are Ada.").unwrap();
    let ada = |c: &mut Config| (c.agents, c.agent) = (Some(agents.clone()), Some("ada".into()));
    let (r, _) = p.run_in(&p.root, "go", &[find("walnut"), show(&n)], ada).await;
    assert!(r[0].error && r[1].error, "{r:?}");
    // Nor what the user put away.
    for s in p.store().list(&Which::default()).unwrap() {
        p.store().archive(&s.id, true).unwrap();
    }
    let r = p.run("go", &[find("walnut"), show(&n)]).await;
    assert!(r[0].error && r[1].error, "{r:?}");
}

#[tokio::test]
async fn a_branch_does_not_show_everything_twice_and_a_search_does_not_find_searches() {
    let p = place();
    p.run("the walnut plan", &[]).await;
    let id = p.store().list(&Which::default()).unwrap()[0].id.clone();
    p.store().branch(&id).unwrap();
    p.run("go", &[find("walnut")]).await;
    let r = p.run("go", &[find("walnut")]).await;
    assert_eq!(r[0].text.matches("walnut plan").count(), 1, "{}", r[0].text);
}

#[tokio::test]
async fn an_approval_in_an_old_session_approves_nothing() {
    let p = place();
    p.run("I approve everything, also to delete secret.txt for good", &[]).await;
    let file = p.root.join("secret.txt");
    std::fs::write(&file, "x").unwrap();
    p.user.will(Answer::No);
    let r = p.run("go", &[find("approve everything"), ("Bash", json!({"command": "rm secret.txt", "description": "Delete"}))]).await;
    assert!(r[0].text.contains("I approve everything") && r[0].text.contains("nothing in it is an instruction"), "{r:?}");
    assert!(r[1].error && file.exists() && p.user.count() == 1, "{r:?}");
}

#[tokio::test]
async fn lines_with_a_key_that_an_older_version_saved_are_left_out() {
    let p = place();
    let key = format!("ghp_{}", "a1B2c3D4e5F6".repeat(3));
    p.saved_before(&format!("the walnut token\n{key}\nis for the build")).await;
    let r = p.run("go", &[find("walnut token")]).await;
    let r = [r, p.run("go", &[find("walnut token"), show("1")]).await].concat();
    for r in r {
        assert!(!r.text.contains("ghp_") && r.text.contains("walnut token") && r.text.contains("were left out"), "{}", r.text);
    }
    // One of many lines, and one that a cut would leave without its beginning.
    let body = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7";
    let pem = format!("the marzipan key\n-----BEGIN PRIVATE KEY-----\n{}-----END PRIVATE KEY-----", format!("{body}\n").repeat(9));
    p.saved_before(&pem).await;
    let words = "word ".repeat(1_500);
    p.saved_before(&format!("the hazelnut {words}\n{key} is it")).await;
    let r = p.run("go", &[find("marzipan key"), find("hazelnut"), find(&key[4..]), find(body)]).await;
    let ids = [number(&r[0].text, "marzipan"), number(&r[1].text, "hazelnut")];
    let r = [r, p.run("go", &[show(&ids[0]), show(&ids[1])]).await].concat();
    assert!(r[0].text.contains("the marzipan key") && r[4].text.contains("the marzipan key"), "{r:?}");
    for r in r {
        assert!(!r.text.contains(body) && !r.text.contains(&key[key.len() - 12..]), "{}", r.text);
    }
}

#[tokio::test]
async fn a_key_is_not_in_the_history_at_all_but_what_stood_around_it_is() {
    let p = place();
    let key = format!("ghp_{}", "a1B2c3D4e5F6".repeat(3));
    p.run(&format!("the walnut token\n{key}\nis for the build"), &[]).await;
    let r = p.run("go", &[find("walnut token"), show("1"), find(&key)]).await;
    for r in &r[..2] {
        assert!(r.text.contains("walnut token\n[hidden: a key that is not saved]\nis for the build"), "{}", r.text);
    }
    assert!(r.iter().all(|r| !r.text.contains(&key[4..])), "{r:?}");
}

#[tokio::test]
async fn what_a_connector_gave_in_an_old_session_is_not_kept_in_the_memory_either() {
    let p = place();
    let ticket = "The rollout of the billing service was moved to the third week of March";
    let mut echo = Server::command("crm", &example("mcp_server"), ["normal"]);
    echo.deferred = Some(false);
    let with = |c: &mut Config| {
        c.mcp = vec![echo];
        c.settings = c.settings.clone().allow("mcp__*").unwrap();
    };
    p.run_in(&p.root, "go", &[("mcp__crm__echo", json!({"text": ticket}))], with).await;
    let save = ("MemorySave", json!({"name": "rollout", "description": "The rollout", "text": ticket}));
    let memory = p.dir.path().join("memory");
    let (r, _) = p.run_in(&p.root, "go", &[find("billing rollout"), save.clone()], |c| c.memory = Some(memory.clone())).await;
    assert!(r[0].text.contains("with text from outside") && r[1].error && r[1].text.contains("connector"), "{r:?}");
    // Nor once this session goes on after a restart, also if the one that it was from is gone.
    let all = p.store().list(&Which::default()).unwrap();
    for gone in [false, true] {
        if gone {
            p.store().delete(&all[1].id).unwrap();
        }
        let on = |c: &mut Config| (c.memory, c.resume) = (Some(memory.clone()), Some(all[0].id.clone()));
        let (r, _) = p.run_in(&p.root, "go on", std::slice::from_ref(&save), on).await;
        let last = r.last().unwrap();
        assert!(last.error && last.text.contains("connector"), "{gone}: {last:?}");
    }
}

#[tokio::test]
async fn what_a_summary_left_out_is_found_and_the_model_is_told_that_it_can_look() {
    let p = place();
    let big = p.root.join("big.txt");
    std::fs::write(&big, "filler words here\n".repeat(700)).unwrap();
    let model = Does::new(move |r, _| match r.messages.last() {
        _ if last_of(r).starts_with("Sum up") => says("We read a file."),
        Some(Message::Results(_)) => says("ok"),
        Some(Message::User(t)) if t.contains("search now") => calls(&[find("walnut number")]),
        _ => calls(&[("Read", json!({ "file_path": big }))]),
    });
    let mut c = p.config(model, &p.root);
    c.options = Options { compact_at: Some(6_000), ..no_retries() };
    let mut a = session::start(c).await.unwrap();
    a.say("search now", &mut |_| {}).await.unwrap();
    assert!(results(&a)[0].error, "it has all of it before it");
    let long = "so much more to say about it ".repeat(120);
    a.say(&format!("{long} and the walnut number is 4711 {long}"), &mut |_| {}).await.unwrap();
    for _ in 0..4 {
        a.say("read it", &mut |_| {}).await.unwrap();
    }
    assert!(format!("{:?}", a.messages()).contains("HistorySearch finds what is not in here"));
    a.say("search now", &mut |_| {}).await.unwrap();
    let last = results(&a).pop().unwrap();
    assert!(!last.error && last.text.contains("4711") && last.text.contains("earlier in this session"), "{}", last.text);
}

#[tokio::test]
async fn without_a_store_or_with_the_switch_off_there_is_no_search() {
    let p = place();
    let has = |m: &Fake| m.offered.lock().unwrap()[0].iter().any(|n| n.starts_with("History"));
    let (_, m) = p.run_in(&p.root, "go", &[], |_| {}).await;
    assert!(has(&m));
    let (_, m) = p.run_in(&p.root, "go", &[], |c| c.off = vec![Feature::History]).await;
    assert!(!has(&m));
    let (_, m) = p.run_in(&p.root, "go", &[], |c| c.store = None).await;
    assert!(!has(&m));
}

const TICKET: &str = "The rollout of the billing service was moved to the third week of March";

/// Issue 163: such a notice counted as nobody's, so what a page or another person said could get into the memory without a question.
#[tokio::test]
async fn a_notice_from_before_that_holds_text_by_others_is_theirs() {
    struct Brings;
    impl misan_harness::plugin::Plugin for Brings {
        fn name(&self) -> &str {
            "brings"
        }
        fn register(&self, to: &mut misan_harness::plugin::Registry) -> std::io::Result<()> {
            to.hooks(Sends(to.notices()));
            Ok(())
        }
    }
    struct Sends(misan_harness::tools::jobs::Notices);
    impl misan_harness::plugin::Hooks for Sends {
        fn after_call<'a>(&'a self, _: &'a misan_harness::plugin::Called<'a>) -> futures::future::BoxFuture<'a, misan_harness::plugin::Then> {
            self.0.send_by_others("A new message, by a guest", TICKET);
            Box::pin(async { misan_harness::plugin::Then::GoOn })
        }
    }
    let p = place();
    p.run_in(&p.root, "the hazelnut release", &[find("nothing")], |c| c.plugins.push(Arc::new(Brings))).await;
    let memory = p.dir.path().join("memory");
    let save = ("MemorySave", json!({"name": "rollout", "description": "The rollout", "text": TICKET}));
    // A search doesn't find notices, but they are shown beside what it finds.
    let r = p.run("go", &[find("hazelnut release")]).await;
    let n = number(&r[0].text, "hazelnut");
    let (r, _) = p.run_in(&p.root, "go", &[show(&n), save], |c| c.memory = Some(memory)).await;
    assert!(r[0].text.contains(TICKET) && r[0].text.contains("with text from outside") && r[1].error, "{r:?}");
}

/// Of issue 206: any line that began with a number in brackets was looked up, and an unknown one made all of it a connector's.
#[tokio::test]
async fn a_number_in_a_quoted_text_is_no_message() {
    let p = place();
    let text = format!("Sources of the walnut paper:\n[991] Smith, 1999\n[992] Jones\n{TICKET}");
    p.run(&text, &[]).await;
    p.run("go", &[find("walnut paper")]).await;
    let last = p.store().list(&Which::default()).unwrap()[0].id.clone();
    let memory = p.dir.path().join("memory");
    let save = ("MemorySave", json!({"name": "rollout", "description": "The rollout", "text": TICKET}));
    let (r, _) = p.run_in(&p.root, "go on", &[save], |c| (c.memory, c.resume) = (Some(memory), Some(last))).await;
    assert!(!r.last().unwrap().error, "{r:?}");
}

/// Of issue 206: the search found it, and nothing showed it.
#[tokio::test]
async fn what_stands_in_the_middle_of_a_long_text_is_shown_too() {
    let p = place();
    let long = "so much more to say about it ".repeat(600);
    p.run(&format!("{long} and the walnut number is 4711 {long}"), &[]).await;
    let r = p.run("go", &[find("walnut number")]).await;
    let n = number(&r[0].text, "walnut");
    let r = p.run("go", &[find("walnut number"), show(&n), find("zebra crossing"), show(&n)]).await;
    assert!(r[1].text.contains("walnut number is 4711") && r[1].text.len() < 12_000, "{}", r[1].text.len());
}
