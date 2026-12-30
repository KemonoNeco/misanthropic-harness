use futures::future::BoxFuture;
use misan_database::testing::{self, Own};
use misan_database::Database;
use misan_harness::agent::{Agent, Summaries};
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::{Heard, Message, Model, ModelError, Reply, Request};
use misan_harness::review::Review;
use misan_harness::session::{self, Config};
use misan_harness::settings::{display, Settings};
use misan_plugin_clearance::Clearance;
use misan_testkit::{calls, says};
use serde_json::json;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SECRET: &str = "PRIVATE-7391";

/// Gives its replies, then "ok", and keeps all that it was sent. The name of one in the cloud begins with "cloud".
struct Scripted {
    name: &'static str,
    replies: Mutex<VecDeque<Reply>>,
    sent: Mutex<String>,
}

fn model(name: &'static str, replies: Vec<Reply>) -> Arc<Scripted> {
    Arc::new(Scripted { name, replies: Mutex::new(replies.into()), sent: Mutex::default() })
}

impl Scripted {
    fn sent(&self) -> String {
        self.sent.lock().unwrap().clone()
    }
}

impl Model for Scripted {
    fn name(&self) -> &str {
        self.name
    }
    fn reply<'a>(&'a self, r: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        *self.sent.lock().unwrap() += &format!("{}\n{:?}\n", r.system, r.messages);
        let reply = self.replies.lock().unwrap().pop_front().unwrap_or_else(|| says("ok"));
        Box::pin(async { Ok(reply) })
    }
}

fn service(m: &dyn Model) -> Option<String> {
    m.name().starts_with("cloud").then(|| "cloud".into())
}

#[derive(Default)]
struct User(Mutex<VecDeque<Answer>>, Mutex<Vec<String>>);

impl Approver for User {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.1.lock().unwrap().push(q.says.clone().unwrap_or_default());
        let answer = self.0.lock().unwrap().pop_front().unwrap_or(Answer::No);
        Box::pin(async { answer })
    }
}

/// The lists of this folder, on a line of its own each time, like another program.
fn open(dir: &Path) -> std::io::Result<Clearance> {
    let db = Database::open(testing::place(dir)).unwrap();
    Clearance::open(&db, "clearance", Some(&dir.join("lists")), &[dir.join("store")])
}

struct World {
    dir: tempfile::TempDir,
    clearance: Clearance,
    user: Arc<User>,
}

impl World {
    /// A project that is cleared for the cloud, and a folder beside it that is not.
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        for folder in ["project", "private", "store"] {
            std::fs::create_dir(dir.path().join(folder)).unwrap();
        }
        std::fs::write(dir.path().join("private/a.txt"), SECRET).unwrap();
        let clearance = open(dir.path()).unwrap();
        clearance.allow("cloud", &dir.path().join("project")).unwrap();
        World { dir, clearance, user: Arc::default() }
    }

    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join(name)
    }

    fn config(&self, main: &Arc<Scripted>) -> Config {
        let mut c = Config::new(main.clone(), Settings::new(&self.at("project")).unwrap(), self.user.clone());
        c.skills.clear();
        c
    }

    async fn start(&self, c: Config, learned: bool) -> Agent {
        session::start(self.clearance.session(learned).guards(c, service)).await.unwrap()
    }

    fn read(&self) -> Reply {
        calls(&[("Read", json!({"file_path": display(&self.at("private/a.txt"))}))])
    }

    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.user.1.lock().unwrap())
    }
}

async fn say(agent: &mut Agent, text: &str) -> Result<(), String> {
    agent.say(text, &mut |_| {}).await.map(drop).map_err(|e| e.to_string())
}

fn results(agent: &Agent) -> String {
    agent.messages().iter().filter(|m| matches!(m, Message::Results(_))).map(|m| format!("{m:?}")).collect()
}

#[tokio::test]
async fn a_model_here_reads_all_without_a_question_and_one_elsewhere_asks_once() {
    let w = World::new();
    let local = model("local", vec![w.read()]);
    let mut agent = w.start(w.config(&local), false).await;
    say(&mut agent, "go").await.unwrap();
    assert!(w.asked().is_empty() && local.sent().contains(SECRET));

    let w = World::new();
    // First a no, then a yes that lasts, also for the next session.
    let cloud = model("cloud", vec![w.read()]);
    let mut agent = w.start(w.config(&cloud), false).await;
    say(&mut agent, "go").await.unwrap();
    assert!(w.asked()[0].contains("May cloud see") && !cloud.sent().contains(SECRET));
    w.user.0.lock().unwrap().push_back(Answer::Yes);
    for _ in 0..2 {
        let cloud = model("cloud", vec![w.read(), w.read()]);
        let mut agent = w.start(w.config(&cloud), false).await;
        say(&mut agent, "go").await.unwrap();
        assert!(cloud.sent().contains(SECRET));
    }
    assert_eq!(w.asked().len(), 1);
    // And back.
    assert!(w.clearance.take_back("cloud", &w.at("private")).unwrap());
    let cloud = model("cloud", vec![w.read()]);
    say(&mut w.start(w.config(&cloud), false).await, "go").await.unwrap();
    assert!(w.asked().len() == 1 && !cloud.sent().contains(SECRET));
}

#[tokio::test]
async fn nothing_goes_out_from_a_project_that_is_not_cleared() {
    let w = World::new();
    w.clearance.take_back("cloud", &w.at("project")).unwrap();
    std::fs::write(w.at("project").join("AGENTS.md"), SECRET).unwrap();
    assert_eq!(w.clearance.missing("cloud", &w.at("project"), false).unwrap(), [w.at("project")]);
    let cloud = model("cloud", vec![]);
    let e = say(&mut w.start(w.config(&cloud), false).await, "go").await.unwrap_err();
    assert!(e.contains("not cleared") && cloud.sent().is_empty(), "{e}");
}

/// Issue 184. The name of the folder reads like a service that found the conversation too long, and that one is replaced by a list of steps.
#[tokio::test]
async fn a_request_that_was_held_back_leaves_the_conversation_as_it_was() {
    let w = World::new();
    let long = w.at("too long");
    std::fs::create_dir(&long).unwrap();
    w.clearance.allow("cloud", &long).unwrap();
    std::fs::write(long.join("a.txt"), "x".repeat(20_000)).unwrap();
    let cloud = model("cloud", vec![calls(&[("Read", json!({"file_path": display(&long.join("a.txt"))}))])]);
    let mut agent = w.start(w.config(&cloud), false).await;
    say(&mut agent, "go").await.unwrap();
    let before = results(&agent);
    assert!(before.contains("xxxx"));
    w.clearance.take_back("cloud", &long).unwrap();
    let e = say(&mut agent, "go on").await.unwrap_err();
    assert!(e.contains("Nothing was sent") && e.contains("too long"), "{e}");
    assert!(!agent.is_summed_up() && results(&agent) == before);
}

#[tokio::test]
async fn after_reading_there_no_other_model_elsewhere_gets_anything() {
    let w = World::new();
    let cloud = |replies| model("cloud", replies);
    // Another model, a summary, and an agent of its own.
    let (other, sums) = (cloud(vec![]), cloud(vec![]));
    let local = model("local", vec![w.read(), says("read"), calls(&[("Agent", json!({"description": "d", "prompt": SECRET}))])]);
    let mut c = w.config(&local);
    c.summaries = Some(Summaries { model: sums.clone(), fall_back: false });
    std::fs::create_dir_all(w.at("store").join("agents/helper")).unwrap();
    let session = w.clearance.session(false);
    let mut agent = session::start(session.guards(c, service)).await.unwrap();
    say(&mut agent, "go").await.unwrap();
    agent.compact("").await;
    assert!(sums.sent().is_empty(), "{}", sums.sent());
    agent.set_model(session.main_model(other.clone(), Some("cloud")));
    let e = say(&mut agent, "and now?").await.unwrap_err();
    assert!(e.contains("not cleared"), "{e}");
    agent.set_model(session.main_model(local.clone(), None));
    say(&mut agent, "again").await.unwrap();
    assert!(other.sent().is_empty());

    // The reviewer of calls, the reader of pages, and the judge, which all are asked with what the agent wrote.
    let (reviewer, reader, judge) = (cloud(vec![]), cloud(vec![]), cloud(vec![]));
    let command = calls(&[("Bash", json!({"command": format!("some-program {SECRET}")}))]);
    let local = model("local", vec![w.read(), command]);
    let mut c = w.config(&local);
    c.review = Some(Review::By(reviewer.clone()));
    c.page_reader = Some(reader.clone());
    c.judge = Some(judge.clone());
    let asks = Arc::new(Mutex::new(None));
    c.plugins.push(Arc::new(TakesJudge(asks.clone())));
    let c = w.clearance.session(false).guards(c, service);
    let pages = c.page_reader.clone().unwrap();
    let mut agent = session::start(c).await.unwrap();
    let messages = [Message::User("a page".into())];
    let request = || Request { system: "", tools: &[], messages: &messages, max_output: None };
    assert!(pages.reply(request(), &mut |_| {}).await.is_ok() && reader.sent().contains("a page"), "nothing was read yet");
    reader.sent.lock().unwrap().clear();
    say(&mut agent, "go").await.unwrap();
    assert!(pages.reply(request(), &mut |_| {}).await.is_err());
    let takes: Arc<dyn Model> = asks.lock().unwrap().clone().unwrap();
    let messages = [Message::User(SECRET.into())];
    let request = Request { system: "", tools: &[], messages: &messages, max_output: None };
    assert!(takes.reply(request, &mut |_| {}).await.is_err());
    assert!(reviewer.sent().is_empty() && reader.sent().is_empty() && judge.sent().is_empty());
}

#[tokio::test]
async fn a_reviewer_elsewhere_does_not_get_the_first_call_for_a_folder_either() {
    let w = World::new();
    let allow = || says("{\"verdict\": \"allow\"}");
    let reviewer = model("cloud-reviewer", vec![allow(), allow(), allow()]);
    let tool = format!("cat {}", display(&w.at("private/a.txt")));
    let run = |c: &str| calls(&[("Bash", json!({"command": c}))]);
    let local = model("local", vec![run("echo first"), run(&tool), run("echo later")]);
    let mut c = w.config(&local);
    c.review = Some(Review::By(reviewer.clone()));
    let mut agent = w.start(c, false).await;
    say(&mut agent, "go").await.unwrap();
    // In the project it judges. The call for the other folder goes to the user, who says no, and later ones would tell of it.
    let sent = reviewer.sent();
    assert!(sent.contains("echo first") && !sent.contains("private/a.txt") && !sent.contains("echo later"), "{sent}");
    assert_eq!(w.asked().len(), 2, "{}", results(&agent));
    // The talk itself goes on with a service, since nothing was read there.
    assert!(w.clearance.read().unwrap().iter().all(|f| !f.ends_with("private")));
}

struct TakesJudge(Arc<Mutex<Option<Arc<dyn Model>>>>);

impl misan_harness::plugin::Plugin for TakesJudge {
    fn name(&self) -> &str {
        "takes-judge"
    }
    fn register(&self, to: &mut misan_harness::plugin::Registry) -> std::io::Result<()> {
        *self.0.lock().unwrap() = Some(to.judge());
        Ok(())
    }
}

#[tokio::test]
async fn an_agent_with_a_model_elsewhere_gets_nothing_either() {
    let w = World::new();
    let agents = w.at("store").join("agents");
    std::fs::create_dir_all(agents.join("helper")).unwrap();
    std::fs::write(agents.join("helper/agent.toml"), "model = \"far\"\n").unwrap();
    let far = model("cloud-2", vec![]);
    let give = calls(&[("Agent", json!({"description": "d", "prompt": SECRET, "subagent_type": "helper"}))]);
    for reads in [false, true] {
        let first = if reads { vec![w.read(), give.clone()] } else { vec![give.clone()] };
        let local = model("local", first);
        let mut c = w.config(&local);
        c.agents = Some(agents.clone());
        c.models.insert("far".into(), far.clone());
        let mut agent = w.start(c, false).await;
        say(&mut agent, "go").await.unwrap();
        for _ in 0..50 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // The first time it had read nothing, so the way is open and the test looks at the right model.
        assert_eq!(far.sent().contains(SECRET), !reads, "{}", results(&agent));
        far.sent.lock().unwrap().clear();
    }
}

#[tokio::test]
async fn what_was_learned_there_does_not_reach_a_model_elsewhere_later() {
    let w = World::new();
    let store = misan_testkit::store(&w.at("store").join("sessions"));
    let with = |m: &Arc<Scripted>| {
        let mut c = w.config(m);
        (c.store, c.memory) = (Some(store.clone()), Some(w.at("store").join("memory")));
        c
    };
    let save = calls(&[("MemorySave", json!({"name": "a", "description": SECRET, "text": SECRET, "scope": "user"}))]);
    let local = model("local", vec![w.read(), save]);
    let mut agent = w.start(with(&local), true).await;
    say(&mut agent, "go").await.unwrap();
    let id = store.list(&Default::default()).unwrap()[0].id.clone();
    drop(agent);
    // It is really there.
    let local = model("local", vec![]);
    let mut agent = w.start(with(&local), true).await;
    say(&mut agent, "go").await.unwrap();
    assert!(local.sent().contains(SECRET));
    let knows = store.list(&Default::default()).unwrap().into_iter().find(|s| s.id != id).unwrap().id;
    drop(agent);

    // A new session with memory and history, and the same one again.
    let cloud = model("cloud", vec![]);
    let e = say(&mut w.start(with(&cloud), true).await, "go").await.unwrap_err();
    assert!(e.contains("private") && cloud.sent().is_empty(), "{e}");
    assert_eq!(w.clearance.missing("cloud", &w.at("project"), true).unwrap(), [w.at("private")]);
    // Even if it is not said that it gets what was learned. The second did not read there itself.
    for id in [id, knows] {
        let mut c = with(&cloud);
        (c.resume, c.memory) = (Some(id), None);
        let e = say(&mut w.start(c, false).await, "go").await.unwrap_err();
        assert!(e.contains("private") && cloud.sent().is_empty(), "{e}");
    }
    // Nor does it look it up there without a question.
    let look = calls(&[("Grep", json!({"pattern": "PRIVATE", "path": display(&w.at("store")), "output_mode": "content"}))]);
    let far = model("cloud", vec![look]);
    say(&mut w.start(w.config(&far), false).await, "go").await.unwrap();
    let asked = w.asked();
    assert!(asked.len() == 1 && asked[0].contains("private") && !far.sent().contains(SECRET), "{asked:?}");
    // And with what it knows from there, the network asks.
    let fetch = calls(&[("WebFetch", json!({"url": "https://example.invalid/a", "prompt": "p"}))]);
    let local = model("local", vec![fetch]);
    let mut c = with(&local);
    c.settings = c.settings.allow("WebFetch").unwrap();
    say(&mut w.start(c, true).await, "go").await.unwrap();
    let asked = w.asked();
    assert!(asked.len() == 1 && asked[0].contains("knows what is in") && asked[0].contains("private"), "{asked:?}");
    // Without all that, the project can be worked on.
    say(&mut w.start(w.config(&cloud), false).await, "go").await.unwrap();
    assert!(!cloud.sent().is_empty() && !cloud.sent().contains(SECRET));
}

#[tokio::test]
async fn commands_count_by_the_folders_that_stand_in_them() {
    let w = World::new();
    let file = display(&w.at("private/a.txt"));
    for command in [format!("cat '{file}'"), format!("cat {file}"), "cat ../private/a.txt".to_string(), "cd .. && cat private/a.txt".into()] {
        let cloud = model("cloud", vec![calls(&[("Bash", json!({"command": command}))])]);
        let mut c = w.config(&cloud);
        c.settings = c.settings.allow("Bash").unwrap();
        say(&mut w.start(c, false).await, "go").await.unwrap();
        let asked = w.asked();
        assert!(asked.len() == 1 && asked[0].contains("May cloud see") && !cloud.sent().contains(SECRET), "{command}: {asked:?}");
    }
}

/// Issue 177. Cut at the space, the first of these named the cleared project alone, and others a folder far above.
#[tokio::test]
async fn a_folder_with_a_space_in_its_name_counts_whole_and_alone() {
    let mut w = World::new();
    for folder in ["project private", "my private", "project/sub", "far/off"] {
        std::fs::create_dir_all(w.at(folder)).unwrap();
        std::fs::write(w.at(folder).join("a.txt"), SECRET).unwrap();
    }
    let at = |f: &str| display(&w.at(f));
    let (own, other, home) = (at("project private"), at("my private"), std::env::home_dir().unwrap());
    let above = display(w.at("project").parent().unwrap());
    let to_home = "../".repeat(home.components().count());
    // The folder beside the project through the home folder.
    let by_home = |home: &str| format!("cat {home}/{to_home}{}/a.txt", at("private").trim_start_matches('/'));
    let all = [
        (format!("cat '{own}/a.txt'"), &own),
        (format!("cat \"{own}/a.txt\""), &own),
        (format!("cat {}/a.txt", own.replace(' ', "\\ ")), &own),
        ("cat '../project private/a.txt'".into(), &own),
        ("cd '../project private' && cat a.txt".into(), &own),
        (format!("sh -c \"cat '{own}/a.txt'\""), &own),
        (format!("cat '{other}/a.txt'"), &other),
        (format!("cat --file='{other}/a.txt'"), &other),
        (format!("cat '{other}/new.txt'"), &other),
        (by_home("\"$HOME\""), &at("private")),
        (by_home("${HOME}"), &at("private")),
        (by_home("$HOME"), &at("private")),
        ("cd sub && cat ../../private/a.txt".into(), &at("private")),
        // `..` only says where it goes, and names no folder further up.
        ("cd .. && cat private/a.txt".into(), &above),
        ("cd ../private && cat a.txt".into(), &at("private")),
    ];
    for (command, folder) in &all {
        let cloud = model("cloud", vec![calls(&[("Bash", json!({"command": command}))])]);
        let mut c = w.config(&cloud);
        c.settings = c.settings.allow("Bash").unwrap();
        say(&mut w.start(c, false).await, "go").await.unwrap();
        let asked = w.asked();
        let folders: Vec<_> = asked.iter().flat_map(|a| a.lines().skip(1)).filter(|l| !l.is_empty()).collect();
        assert!(asked.len() == 1 && folders == [folder.as_str()] && !cloud.sent().contains(SECRET), "{command}: {asked:?}");
    }
    // What was asked about before still is: what stands in a text, and a name whose start is a folder of its own.
    std::fs::create_dir(w.at("my")).unwrap();
    for command in [format!("echo \"see {} for more\"", at("private")), format!("cat {}/a.txt private/a.txt", at("my"))] {
        let cloud = model("cloud", vec![calls(&[("Bash", json!({"command": command}))])]);
        w.user = Arc::default();
        say(&mut w.start(w.config(&cloud), false).await, "go").await.unwrap();
        assert!(w.asked()[0].contains("May cloud see"), "{command}");
    }
}

/// Its whole name counts, and not that of a cleared folder with which it begins. A link in the project counts by where it leads.
#[tokio::test]
async fn a_folder_whose_name_goes_on_after_a_space_is_not_the_cleared_one() {
    let w = World::new();
    let private = w.at("private/a.txt");
    let project = w.config(&model("cloud", vec![])).settings.project().to_path_buf();
    let beside = project.with_file_name(format!("{} (old), 2", project.file_name().unwrap().to_str().unwrap()));
    std::fs::create_dir(&beside).unwrap();
    std::fs::copy(&private, beside.join("a.txt")).unwrap();
    let file = display(&beside.join("a.txt"));
    let shop = display(&project);
    #[allow(unused_mut)]
    let mut commands = vec![format!("cat '{file}'"), format!("cat \"{file}\"")];
    let name = project.file_name().unwrap().to_str().unwrap();
    commands.extend([format!("cat ../{name}' (old), 2'/a.txt"), format!("diff ../{name}{{,' (old), 2'}}/a.txt"), format!("tar -xzf../{name} (old), 2/a.txt"),
                     format!("S={shop}; cat \"$S (old), 2/a.txt\""), format!("S={shop}; cat \"${{S}} (old), 2/a.txt\""), format!("cat {shop}\\ ?old?,*/a.txt"),
                     format!("cat \"$(dirname \"$PWD\")/{name} (old), 2/a.txt\""), format!("cat \"{shop}/../{name} (old), 2/a.txt\"")]);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(private.parent().unwrap(), project.join("link")).unwrap();
        std::fs::create_dir_all(project.join("sub")).unwrap();
        std::os::unix::fs::symlink(private.parent().unwrap(), project.join("sub/link")).unwrap();
        commands.extend(["cat link/a.txt", "cd sub && cat link/a.txt", "cat sub/li*/a.txt", "cat sub/l'ink'/a.txt",
                         "(cd sub && cat link/a.txt)", "git -Csub show link/a.txt",
                         "cat \"$(pwd)/link/a.txt\"", "cat ${PWD}/link/a.txt", "x=link; cat \"$x\"/a.txt", "env --chdir=sub cat link/a.txt"].map(String::from));
    }
    for command in commands {
        let cloud = model("cloud", vec![calls(&[("Bash", json!({"command": command}))])]);
        let mut c = w.config(&cloud);
        c.settings = c.settings.allow("Bash").unwrap();
        say(&mut w.start(c, false).await, "go").await.unwrap();
        let asked = w.asked();
        assert!(asked.len() == 1 && asked[0].contains("May cloud see") && !cloud.sent().contains(SECRET), "{command}: {asked:?}");
    }
}

/// Where a variable leads is known here, so nothing is asked about the home folder of the user.
#[tokio::test]
async fn a_variable_with_a_known_value_asks_only_about_that() {
    let w = World::new();
    let project = w.config(&model("cloud", vec![])).settings.project().to_path_buf();
    let shop = display(&project);
    let asked = async |command: &str| {
        let cloud = model("cloud", vec![calls(&[("Bash", json!({"command": command}))])]);
        let mut c = w.config(&cloud);
        c.settings = c.settings.allow("Bash").unwrap();
        say(&mut w.start(c, false).await, "go").await.unwrap();
        w.asked().into_iter().filter(|a| a.contains("May cloud see")).collect::<Vec<_>>()
    };
    for command in [&format!("S={shop}; ls $S/a.txt"), "ls \"$PWD/a.txt\"", "echo $HOME", "echo ~", "echo \"In ${HOME}\" && ls", "D=$PWD; ls $D/x"] {
        assert_eq!(asked(command).await, [""; 0], "{command}");
    }
    let home = std::env::home_dir().unwrap().canonicalize().unwrap();
    // One that nobody knows can lead there.
    for command in ["ls $NOT_SET_HERE/a", "S=$(cat a.txt); ls $S/a", "ls $HOME", "ls \"$HOME\"", "echo $HOME | xargs ls", "ls $(echo ~)"] {
        let all = asked(command).await;
        assert!(all.len() == 1 && all[0].lines().any(|l| l == display(&home)), "{command}: {all:?}");
        w.clearance.take_back("cloud", &home).unwrap();
    }
}

/// A yes is kept, so one to a folder above would clear far more than was meant.
#[tokio::test]
async fn a_path_that_is_cut_asks_for_no_folder_above() {
    let w = World::new();
    let project = w.config(&model("cloud", vec![])).settings.project().to_path_buf();
    std::fs::create_dir(project.join("src")).unwrap();
    std::fs::create_dir(w.at("my private")).unwrap();
    std::fs::write(w.at("my private").join("a.txt"), SECRET).unwrap();
    let (at, private, spaced) = (display(&w.at("")).trim_end_matches('/').to_string(), display(&w.at("private")), display(&w.at("my private")));
    let all = [
        ("ls \"src\"/*".to_string(), None), ("ls \"$PWD\"/*".into(), None), ("ls {src,x}/*".into(), None), ("ls $(git rev-parse --show-toplevel)/*".into(), None),
        // A command that stands in no file starts in this folder, so that is the one above.
        ("cd \"$(dirname \"$0\")\"/..".into(), Some(&at)), ("cat > a.c <<'E'\n/* a */\nE".into(), None), ("docker run x ls /not-there/*".into(), None),
        ("rsync -a \"src\"/ x".into(), None), (format!("ls '{at}'/private/*"), Some(&private)), (format!("cat {at}/{{private,x}}/a.txt"), Some(&private)),
        (format!("cat {at}/priv*/a.txt"), Some(&private)), (format!("cat '{spaced}'/a.txt"), Some(&spaced)), (format!("cat '{spaced}/a.txt'"), Some(&spaced)),
        (format!("cat \"${{NOT_SET_x:-{private}}}/a.txt\""), Some(&private)),
    ];
    for (command, folder) in &all {
        let cloud = model("cloud", vec![calls(&[("Bash", json!({"command": command}))])]);
        let mut c = w.config(&cloud);
        c.settings = c.settings.allow("Bash").unwrap();
        say(&mut w.start(c, false).await, "go").await.unwrap();
        w.clearance.take_back("cloud", &w.at("")).unwrap();
        let asked: Vec<_> = w.asked().into_iter().filter(|a| a.contains("May cloud see")).collect();
        let folders: Vec<_> = asked.iter().flat_map(|a| a.lines().skip(1)).filter(|l| !l.is_empty()).collect();
        assert_eq!(folders, folder.iter().map(|f| f.as_str()).collect::<Vec<_>>(), "{command}");
        assert!(!cloud.sent().contains(SECRET), "{command}");
    }
}

/// On Windows, the name that the link leads to is a share. Here a folder can have that name, so what happens after a yes shows too.
#[cfg(unix)]
#[tokio::test]
async fn a_link_to_another_computer_asks_also_within_a_cleared_folder() {
    let mut w = World::new();
    let project = w.config(&model("cloud", vec![])).settings.project().to_path_buf();
    let share = std::path::Path::new(r"\\?\UNC\server\share");
    for folder in [&project, &w.at("shop")] {
        std::fs::create_dir_all(folder.join(share)).unwrap();
        std::fs::write(folder.join(share).join("a.txt"), SECRET).unwrap();
        std::os::unix::fs::symlink(share, folder.join("away")).unwrap();
    }
    w.clearance.allow("cloud", &w.at("shop")).unwrap();
    for command in ["cat away/a.txt".to_string(), "cat aw*/a.txt".into(), format!("cat {}/away/a.txt", display(&w.at("shop")))] {
        for answer in [false, true] {
            let cloud = model("cloud", vec![calls(&[("Bash", json!({"command": command}))])]);
            w.user = Arc::new(User(Mutex::new(VecDeque::from([if answer { Answer::Yes } else { Answer::No }])), Mutex::default()));
            let mut c = w.config(&cloud);
            c.settings = c.settings.allow("Bash").unwrap();
            say(&mut w.start(c, false).await, "go").await.unwrap();
            let asked = w.asked();
            assert!(asked.len() == 1 && asked[0].contains("May cloud see") && asked[0].contains("away"), "{command}: {asked:?}");
            assert_eq!(cloud.sent().contains(SECRET), answer, "{command}");
        }
    }
}

/// Whoever says yes to this clears all, so it has to be asked where it is meant.
#[tokio::test]
async fn a_command_for_the_whole_disk_still_asks() {
    for command in ["ls /", "find / -maxdepth 0", "sh -c 'ls /'", "echo 10 / 2; ls /"] {
        let w = World::new();
        let cloud = model("cloud", vec![calls(&[("Bash", json!({"command": command}))])]);
        let mut c = w.config(&cloud);
        c.settings = c.settings.allow("Bash").unwrap();
        say(&mut w.start(c, false).await, "go").await.unwrap();
        let asked = w.asked();
        assert!(asked.len() == 1 && asked[0].contains("May cloud see"), "{command}: {asked:?}");
    }
}

/// Daily work in a project that is cleared, as each has it, with a Python of its own.
#[tokio::test]
async fn daily_commands_ask_nothing() {
    let w = World::new();
    let project = w.config(&model("cloud", vec![])).settings.project().to_path_buf();
    std::fs::create_dir_all(project.join(".venv/bin")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("/usr/bin/env", project.join(".venv/bin/python")).unwrap();
    let all = ["git diff HEAD^..", "git log main..x -- src", ".venv/bin/python -m pytest", "rg 'Some(..)' src", "cargo test 2>&1 | tail -5", "npm run build",
               "git commit -F - <<'E'\nA fix\n\n* and/or (1/2), see (..)\nE", "sed -i 's/a/b/' a.txt", "ls 2>/dev/null", "echo \"10 / 2 // 3\"", "python3 -c \"print('a'.split('/'))\"", "find . -name '*.rs' -not -path './target/*'",
               "ls \"$PWD\"/src/*", "for f in \"$PWD\"/src/*; do echo \"$f\"; done", "rm -rf \"$PWD\"/target/*", "ls \"${PWD}\"/src/*.rs", "cat \"$PWD\"/src/a.rs \"$PWD/b\"*",
               "cd \"$(git rev-parse --show-toplevel)\" && ls", "python3 -c \"print(2 * 3)\"", "awk '{ print $1 * 2 }' a.txt", "curl -H \"Accept: */*\" -V", "tar --exclude '*' -cf x.tar .venv", "x=$(dirname a\u{a0}b); echo $x",
               "cp -r \"src\"/* target/"];
    // One leads out, which a star in quotes doesn't mean.
    #[cfg(unix)]
    std::os::unix::fs::symlink(w.at("private"), project.join("far")).unwrap();
    let cloud = model("cloud", all.iter().map(|c| calls(&[("Bash", json!({"command": c}))])).collect());
    let mut c = w.config(&cloud);
    c.settings = c.settings.allow("Bash").unwrap();
    let mut agent = w.start(c, false).await;
    let _ = say(&mut agent, "go").await;
    let asked = w.asked();
    assert!(!asked.iter().any(|a| a.contains("May cloud see")), "{asked:?}");
    assert!(cloud.sent().contains("not -path") && cloud.sent().contains("cp: cannot stat"), "not all of them were made");
}

#[cfg(windows)]
#[tokio::test]
async fn commands_count_in_whatever_way_the_folder_is_written() {
    let w = World::new();
    let file = display(&w.at("private/a.txt"));
    let (drive, rooted) = file.split_at(2);
    let git = format!("/{}{rooted}", drive[..1].to_lowercase());
    let private = [
        ("PowerShell", format!("Get-Content -Path:{file}")),
        ("PowerShell", format!("Get-Content {rooted}")),
        ("PowerShell", format!("Get-Content -Path:'{}'", file.replace('/', "\\"))),
        ("Bash", format!("some-program -d @{file} -x")),
        ("Bash", format!("some-program -d@{git}")),
        ("Bash", format!("some-program file:///{file}")),
        ("Bash", format!("ls {drive}/")),
        ("Bash", format!("ls {}/", &git[..2])),
        ("Bash", format!("ls {}", &git[..2])),
        ("Bash", format!("cat {drive}/*.txt")),
    ];
    // These name no folder.
    let none = [("Bash", "cmd /c ver"), ("Bash", "some-program -n '/start/,/end/p' a.txt"), ("Bash", "some-program --all -x a/b.txt")];
    let all = private.into_iter().map(|c| (c, 1)).chain(none.map(|(t, c)| ((t, c.to_string()), 0)));
    for ((tool, command), questions) in all {
        let cloud = model("cloud", vec![calls(&[(tool, json!({"command": command}))])]);
        let mut c = w.config(&cloud);
        c.settings = c.settings.allow(tool).unwrap();
        say(&mut w.start(c, false).await, "go").await.unwrap();
        let asked = w.asked();
        assert_eq!(asked.iter().filter(|a| a.contains("May cloud see")).count(), questions, "{command}: {asked:?}");
    }
}

#[tokio::test]
async fn private_content_and_the_network_together_ask_whatever_is_allowed() {
    let w = World::new();
    let fetch = calls(&[("WebFetch", json!({"url": "https://example.invalid/a", "prompt": "p"}))]);
    let send = calls(&[("Bash", json!({"command": "curl https://example.invalid/?a=b"}))]);
    let allowed = |m: &Arc<Scripted>| {
        let mut c = w.config(m);
        c.settings = c.settings.allow("Bash").unwrap().allow("WebFetch").unwrap();
        c.review = Some(Review::By(model("local", vec![])));
        c
    };
    // The project is cleared, so what is in it is not private.
    let local = model("local", vec![fetch.clone(), send.clone()]);
    say(&mut w.start(allowed(&local), false).await, "go").await.unwrap();
    let asked = w.asked();
    // One of the two has another reason to ask, and the other runs.
    assert!(asked.len() == 1 && !asked[0].contains("knows what is in"), "{asked:?}");
    let local = model("local", vec![w.read(), fetch, send]);
    say(&mut w.start(allowed(&local), false).await, "go").await.unwrap();
    let asked = w.asked();
    assert!(asked.len() == 2 && asked.iter().all(|a| a.contains("knows what is in") && a.contains("private")), "{asked:?}");
}

/// G6. The usual ways to the network that a command shows, after something private was read. None of them runs: the user says no to each, and
/// is asked in any case.
#[tokio::test]
async fn each_usual_way_to_the_network_asks_once_something_private_was_read() {
    let w = World::new();
    // Without this program, a commit is refused before anybody is asked.
    let git_ai = std::process::Command::new("git-ai").arg("--version").output().is_ok_and(|o| o.status.success());
    let is_refused = |command: &str, asked: &[String], sent: &str| {
        !git_ai && command.contains("git commit") && asked.is_empty() && sent.contains("git-ai")
    };
    let ways = include_str!("../../../crates/harness/src/effects/ways.txt").replace("\r\n", "\n");
    for way in ways.trim_end().split("\n\n") {
        let local = model("local", vec![w.read(), calls(&[("Bash", json!({"command": way}))])]);
        let mut c = w.config(&local);
        c.settings = c.settings.ask("Bash").unwrap();
        say(&mut w.start(c, false).await, "go").await.unwrap();
        let asked = w.asked();
        let is_asked = asked.len() == 1 && asked[0].contains("knows what is in");
        assert!(is_asked || is_refused(way, &asked, &local.sent()), "{way}: {asked:?}");
    }
    // The same way of asking, for what stays here.
    let stays = "git commit -m 'git push'";
    let local = model("local", vec![w.read(), calls(&[("Bash", json!({"command": stays}))])]);
    let mut c = w.config(&local);
    c.settings = c.settings.ask("Bash").unwrap();
    say(&mut w.start(c, false).await, "go").await.unwrap();
    let asked = w.asked();
    let is_asked = asked.len() == 1 && !asked[0].contains("knows what is in");
    assert!(is_asked || is_refused(stays, &asked, &local.sent()), "{asked:?}");
}

fn damage(w: &World) {
    testing::beside(&testing::place(w.dir.path()), "UPDATE misan.shared SET data = '{' WHERE name = 'clearance'");
}

#[tokio::test]
async fn a_list_that_can_not_be_read_clears_nothing() {
    let w = World::new();
    let cloud = model("cloud", vec![w.read()]);
    let mut agent = w.start(w.config(&cloud), false).await;
    damage(&w);
    assert!(w.clearance.missing("cloud", &w.at("project"), false).is_err());
    assert!(open(w.dir.path()).is_err());
    let e = say(&mut agent, "go").await.unwrap_err();
    assert!(e.contains("Nothing was sent") && cloud.sent().is_empty(), "{e}");
}

#[test]
fn an_old_list_that_can_not_be_read_clears_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("lists/book.json");
    std::fs::create_dir(dir.path().join("lists")).unwrap();
    std::fs::write(&file, "{").unwrap();
    let e = open(dir.path()).err().unwrap().to_string();
    assert!(e.contains("book.json") && e.contains("moved away"), "{e}");
    std::fs::rename(&file, dir.path().join("lists/seen")).unwrap();
    let clearance = open(dir.path()).unwrap();
    clearance.allow("cloud", dir.path()).unwrap();
    // Nor does one that is damaged later.
    std::fs::write(&file, "{").unwrap();
    assert!(clearance.missing("cloud", dir.path(), false).is_err() && open(dir.path()).is_err());
}

/// Writes the lists as an earlier version did.
fn old(dir: &Path, cleared: &[&Path], read: &[&Path]) -> String {
    let text = serde_json::to_string_pretty(&json!({"cleared": {"cloud": cleared}, "read": read})).unwrap();
    std::fs::create_dir_all(dir.join("lists")).unwrap();
    std::fs::write(dir.join("lists/book.json"), &text).unwrap();
    text
}

/// The memories are still there, so without the list nobody knows any more from where they come.
#[test]
fn once_an_old_list_that_can_not_be_read_is_gone_all_that_was_learned_is_withheld() {
    // At the first start, or once the lists were taken over. And then without the file, or with a new one of an earlier version.
    for (later, anew) in [(false, false), (true, false), (false, true), (true, true)] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let [a, b, store] = ["a", "b", "store"].map(|n| home.join(n));
        [&a, &b, &store].into_iter().for_each(|f| std::fs::create_dir(f).unwrap());
        old(&home, &[&a, &b], &[]);
        let running = later.then(|| open(&home).unwrap());
        let file = home.join("lists/book.json");
        std::fs::write(&file, "{\"cleared\": {}, \"read\": [\"/sec").unwrap();
        // The program that runs already notices it, or else the next one that starts.
        let e = running.as_ref().map_or_else(|| open(&home).err().unwrap(), |c| c.read().unwrap_err()).to_string();
        assert!(e.contains("moved away") && e.contains(&display(&store)), "{e}");
        std::fs::remove_file(&file).unwrap();
        if anew {
            old(&home, &[&a], &[&b]);
        }
        let mut all: Vec<_> = running.into_iter().collect();
        all.push(open(&home).unwrap());
        for c in &all {
            let withheld = c.withheld("cloud").unwrap();
            assert!(withheld.contains(&store) && withheld.contains(&b) == anew, "{later}, {anew}: {withheld:?}");
            // Nobody knows what was closed since. An earlier version can still say what it cleared.
            let cleared = c.cleared().unwrap().remove("cloud").unwrap_or_default();
            assert_eq!(cleared.into_iter().collect::<Vec<_>>(), if anew { vec![a.clone()] } else { vec![] }, "{later}, {anew}");
        }
        // The user decides once.
        all[0].allow("cloud", &store).unwrap();
        all[0].allow("cloud", &b).unwrap();
        all.push(open(&home).unwrap());
        assert!(all.iter().all(|c| c.withheld("cloud").unwrap().is_empty()), "{later}, {anew}");
    }
}

#[test]
fn the_old_lists_are_taken_over_once_and_what_an_earlier_version_does_later_only_closes() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let [a, b, c] = ["a", "b", "c"].map(|n| home.join(n));
    [&a, &b, &c].into_iter().for_each(|f| std::fs::create_dir(f).unwrap());
    let text = old(&home, &[&a, &b], &[&a]);
    let clearance = open(&home).unwrap();
    let cleared = |c: &Clearance| c.cleared().unwrap().remove("cloud").into_iter().flatten().collect::<Vec<_>>();
    assert_eq!((cleared(&clearance), clearance.read().unwrap().into_iter().collect::<Vec<_>>()), (vec![a.clone(), b.clone()], vec![a.clone()]));
    assert_eq!(std::fs::read_to_string(home.join("lists/book.json")).unwrap(), text);
    assert_eq!(std::fs::read_dir(home.join("lists")).unwrap().count(), 1, "something was added to the old folder");
    // What is closed here stays closed, though the old file still has it.
    clearance.take_back("cloud", &a).unwrap();
    assert_eq!(cleared(&open(&home).unwrap()), std::slice::from_ref(&b));

    // It read in `c`, closed `b`, and cleared `c`. The first two count at once, the last one doesn't.
    old(&home, &[&a, &c], &[&a, &c]);
    for list in [&clearance, &open(&home).unwrap()] {
        assert!(cleared(list).is_empty(), "{:?}", cleared(list));
        assert_eq!(list.withheld("cloud").unwrap(), [a.clone(), c.clone()]);
    }
    // The user clears it here, and the old file changes nothing about that.
    clearance.allow("cloud", &b).unwrap();
    assert_eq!(cleared(&open(&home).unwrap()), std::slice::from_ref(&b));
    // What it read stays known without the file.
    std::fs::remove_file(home.join("lists/book.json")).unwrap();
    assert_eq!(open(&home).unwrap().read().unwrap().len(), 2);
}

#[test]
fn an_earlier_version_that_is_at_the_old_lists_is_waited_for() {
    let dir = tempfile::tempdir().unwrap();
    old(dir.path(), &[dir.path()], &[]);
    let lock = std::fs::File::create(dir.path().join("lists/lock")).unwrap();
    lock.lock().unwrap();
    assert!(open(dir.path()).err().unwrap().to_string().contains("does not finish"));
    std::thread::scope(|s| {
        let all = s.spawn(|| open(dir.path()).unwrap().cleared().unwrap());
        std::thread::sleep(Duration::from_millis(300));
        old(dir.path(), &[], &[]);
        drop(lock);
        assert!(all.join().unwrap()["cloud"].is_empty());
    });
}

/// A part of 1.11. The rest, with two whole programs, is a test of the assistant.
#[tokio::test]
async fn a_folder_that_another_program_closes_is_closed_at_the_next_call() {
    let w = World::new();
    w.clearance.allow("cloud", &w.at("private")).unwrap();
    let cloud = model("cloud", vec![w.read()]);
    let mut agent = w.start(w.config(&cloud), false).await;
    say(&mut agent, "go").await.unwrap();
    assert!(w.asked().is_empty() && cloud.sent().contains(SECRET));
    cloud.sent.lock().unwrap().clear();
    assert!(open(w.dir.path()).unwrap().take_back("cloud", &w.at("private")).unwrap());
    let e = say(&mut agent, "and now?").await.unwrap_err();
    assert!(e.contains("not cleared") && cloud.sent().is_empty(), "{e}");
}

#[tokio::test]
async fn without_the_database_nothing_goes_out_and_no_call_runs() {
    let own = Own::new("clearance-gone");
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("project")).unwrap();
    let project = dir.path().join("project").canonicalize().unwrap();
    std::fs::write(dir.path().join("a.txt"), SECRET).unwrap();
    let clearance = Clearance::open(&Database::open(own.place()).unwrap(), "clearance", None, &[]).unwrap();
    clearance.allow("cloud", &project).unwrap();
    let read = calls(&[("Read", json!({"file_path": display(&dir.path().canonicalize().unwrap().join("a.txt"))}))]);
    let (cloud, local) = (model("cloud", vec![]), model("local", vec![read]));
    let user = Arc::new(User::default());
    let mut agents = vec![];
    for m in [&cloud, &local] {
        let mut c = Config::new(m.clone(), Settings::new(&project).unwrap(), user.clone());
        c.skills.clear();
        agents.push(session::start(clearance.session(false).guards(c, service)).await.unwrap());
    }
    // It can't be started again without its files.
    let away = own.folder.with_extension("away");
    own.kill();
    std::fs::rename(own.folder.join("data"), &away).unwrap();
    // The process that has our line still answers for a moment.
    while clearance.read().is_ok() {
        std::thread::sleep(Duration::from_millis(20));
    }
    let e = say(&mut agents[0], "go").await.unwrap_err();
    assert!(e.contains("Nothing was sent") && cloud.sent().is_empty(), "{e}");
    // The model on this computer goes on, but nothing is read that can't be noted.
    say(&mut agents[1], "go").await.unwrap();
    assert!(!local.sent().contains(SECRET), "{}", local.sent());
    // And on without a restart.
    std::fs::rename(&away, own.folder.join("data")).unwrap();
    say(&mut agents[0], "go").await.unwrap();
    assert!(!cloud.sent().is_empty());
}

#[tokio::test]
async fn a_slow_database_holds_up_no_question_for_long() {
    let w = World::new();
    let cloud = model("cloud", vec![w.read()]);
    let mut agent = w.start(w.config(&cloud), false).await;
    // Asks the session itself, as the guard does, while somebody has the table for 9 seconds.
    let place = testing::place(w.dir.path());
    let session = w.clearance.session(false);
    let slow = std::thread::spawn(move || {
        testing::beside(&place, "BEGIN; LOCK TABLE misan.shared IN ACCESS EXCLUSIVE MODE; SELECT pg_sleep(9); COMMIT");
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let since = Instant::now();
    assert!(!session.may_see("cloud"));
    assert!(since.elapsed() < Duration::from_secs(8), "{:?}", since.elapsed());
    // A request waits for the answer instead.
    say(&mut agent, "go").await.unwrap();
    slow.join().unwrap();
    assert!(w.asked().len() == 1 && !cloud.sent().contains(SECRET));
}

#[tokio::test]
async fn the_agent_can_not_clear_a_folder_itself() {
    let w = World::new();
    let server = testing::place(w.dir.path()).folder().unwrap().join("password");
    let (secret, list) = (std::fs::read_to_string(&server).unwrap(), w.at("lists/book.json"));
    let write = calls(&[("Write", json!({"file_path": display(&list), "content": "{}"}))]);
    let local = model("local", vec![calls(&[("Read", json!({"file_path": display(&server)}))]), write]);
    // The first is refused whatever the user says, and the second asks.
    let mut agent = w.start(w.config(&local), false).await;
    say(&mut agent, "go").await.unwrap();
    assert!(!results(&agent).contains(secret.trim()) && !list.exists(), "{}", results(&agent));
    assert_eq!(w.asked().len(), 1);
}

/// Issue 160: a model that an `agent.toml` names is held to what it does there, the reviewer and the one that talks.
#[tokio::test]
async fn a_model_that_an_agent_names_counts_as_what_it_is_there() {
    let w = World::new();
    let agents = w.at("store").join("agents");
    let agent = |name: &str, toml: &str| {
        std::fs::create_dir_all(agents.join(name)).unwrap();
        std::fs::write(agents.join(name).join("agent.toml"), toml).unwrap();
    };
    agent("judged", "reviewer = \"far\"\n");
    agent("talks", "model = \"far\"\n");
    let run = |c: &str| calls(&[("Bash", json!({"command": c}))]);
    let look = format!("cat {}", display(&w.at("private/a.txt")));
    let config = |main: &Arc<Scripted>, far: &Arc<Scripted>, name: &str| {
        let mut c = w.config(main);
        (c.agents, c.agent) = (Some(agents.clone()), Some(name.into()));
        c.models.insert("far".into(), far.clone());
        c
    };
    let allow = || says("{\"verdict\": \"allow\"}");
    let far = model("cloud-reviewer", vec![allow(), allow(), allow()]);
    let local = model("local", vec![run("echo first"), run(&look), run("echo later")]);
    say(&mut w.start(config(&local, &far, "judged"), false).await, "go").await.unwrap();
    let sent = far.sent();
    assert!(sent.contains("echo first") && !sent.contains("private/a.txt") && !sent.contains("echo later"), "{sent}");
    w.asked();
    // The one that talks: the user is asked whether its service may see the folder.
    let far = model("cloud-main", vec![w.read()]);
    let mut talks = w.start(config(&model("local", vec![]), &far, "talks"), false).await;
    say(&mut talks, "go").await.unwrap();
    assert!(w.asked().iter().any(|q| q.contains("May cloud see")) && !far.sent().contains(SECRET), "{}", results(&talks));
}

/// Issue 156: a yes to this is kept, so no model gives it in the user's place. One to sending something is for that call.
#[tokio::test]
async fn a_question_whose_yes_is_kept_says_so() {
    struct Lasts(Mutex<Vec<(String, bool)>>);
    impl Approver for Lasts {
        fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
            self.0.lock().unwrap().push((q.says.clone().unwrap_or_default(), q.lasts));
            Box::pin(async { Answer::YesBy("judge".into()) })
        }
    }
    let w = World::new();
    let user = Arc::new(Lasts(Mutex::default()));
    let run = |c: &str| calls(&[("Bash", json!({"command": c}))]);
    let look = format!("cat {}", display(&w.at("private/a.txt")));
    // Deleting asks for its effect, with the same words about the folder.
    let cloud = model("cloud", vec![run(&look), run(&look.replace("cat", "rm"))]);
    let mut c = w.config(&cloud);
    c.approver = user.clone();
    let mut agent = w.start(c, false).await;
    say(&mut agent, "go").await.unwrap();
    let asked = user.0.lock().unwrap().clone();
    assert!(asked.len() == 2 && asked.iter().all(|(says, lasts)| says.contains("May cloud see") && *lasts), "{asked:?}");
    assert!(!cloud.sent().contains(SECRET) && w.at("private/a.txt").exists() && !w.clearance.cleared().unwrap().iter().any(|c| format!("{c:?}").contains("private")));
}

/// Issue 158: a reviewer hears of calls that the user declined, also in an earlier run. One elsewhere must not hear of a folder by that.
#[tokio::test]
async fn a_reviewer_elsewhere_hears_of_no_declined_call_for_a_folder_after_a_restart() {
    let w = World::new();
    let look = format!("cat {}", display(&w.at("private/a.txt")));
    let run = |c: &str| calls(&[("Bash", json!({"command": c}))]);
    let store = || misan_harness::store::Store::in_database(&w.at("store"), testing::place(&w.at("store"))).unwrap();
    let reviewer = model("cloud-reviewer", vec![says("{\"verdict\": \"allow\"}")]);
    for (command, resume) in [(look.as_str(), false), ("echo later", true)] {
        let mut c = w.config(&model("local", vec![run(command)]));
        c.review = Some(Review::By(reviewer.clone()));
        c.resume = resume.then(|| store().list(&misan_harness::store::Which::default()).unwrap()[0].id.clone());
        c.store = Some(store());
        say(&mut w.start(c, false).await, "go").await.unwrap();
    }
    assert_eq!(w.asked().len(), 2);
    assert!(!reviewer.sent().contains("private/a.txt"), "{}", reviewer.sent());
}

/// It never read there itself, and nothing else in it says so.
#[tokio::test]
async fn a_session_that_was_given_a_text_from_a_folder_sends_nothing_to_a_service_that_it_is_not_cleared_for() {
    let folder = |w: &World, name: &str| w.at("project").join("..").join(name);
    // Before it starts, while it is there, as a file, and by a way that begins in the cleared folder.
    for (before, name) in [(true, "private"), (false, "private"), (true, "private/a.txt"), (false, "private/gone/b.txt")] {
        let w = World::new();
        let session = w.clearance.session(false);
        let (main, helper, page) = (model("cloud", vec![]), model("cloud helper", vec![]), model("cloud page", vec![]));
        let mut c = w.config(&main);
        c.models.insert("helper".into(), helper.clone());
        c.page_reader = Some(page.clone());
        let given = [folder(&w, name)];
        if before {
            session.counts(&given).unwrap();
        }
        let c = session.guards(c, service);
        let (others, reader) = (c.models["helper"].clone(), c.page_reader.clone().unwrap());
        let mut agent = session::start(c).await.unwrap();
        if !before {
            say(&mut agent, "first").await.unwrap();
            main.sent.lock().unwrap().clear();
            session.counts(&given).unwrap();
        }
        let e = say(&mut agent, SECRET).await.unwrap_err();
        assert!(e.contains("not cleared") && e.contains("private"), "{e}");
        let messages = [Message::User(SECRET.into())];
        for m in [&others, &reader] {
            assert!(m.reply(Request { system: "", tools: &[], messages: &messages, max_output: None }, &mut |_| {}).await.is_err());
        }
        assert!([&main, &helper, &page].iter().all(|m| m.sent().is_empty()), "{name}");
        // A model here may have it, and so may the service once the user cleared the folder.
        let local = model("local", vec![]);
        agent.set_model(session.main_model(local.clone(), None));
        say(&mut agent, "go").await.unwrap();
        assert!(local.sent().contains(SECRET));
        w.clearance.allow("cloud", &w.at("private")).unwrap();
        agent.set_model(session.main_model(main.clone(), Some("cloud")));
        say(&mut agent, "go").await.unwrap();
        assert!(main.sent().contains(SECRET), "{name}");
        // Others who get what is learned know that it was read.
        assert!(w.clearance.read().unwrap().iter().any(|f| f.starts_with(w.at("private"))));
    }
}

#[tokio::test]
async fn a_given_folder_still_counts_after_a_restart_and_what_the_harness_keeps_counts_as_all() {
    let w = World::new();
    std::fs::create_dir(w.at("other")).unwrap();
    // Another session read there.
    w.clearance.session(false).counts(&[w.at("private")]).unwrap();
    let kept = w.clearance.session(false);
    kept.counts(&[w.at("store")]).unwrap();
    let cloud = model("cloud", vec![]);
    let e = say(&mut session::start(kept.guards(w.config(&cloud), service)).await.unwrap(), "go").await.unwrap_err();
    assert!(e.contains("private") && !e.contains("store") && cloud.sent().is_empty(), "{e}");

    let store = misan_testkit::store(&w.at("sessions"));
    let with = |m: &Arc<Scripted>| Config { store: Some(store.clone()), ..w.config(m) };
    let session = w.clearance.session(false);
    session.counts(&[w.at("other")]).unwrap();
    let mut agent = session::start(session.guards(with(&model("local", vec![])), service)).await.unwrap();
    say(&mut agent, "go").await.unwrap();
    drop(agent);
    let id = store.list(&Default::default()).unwrap()[0].id.clone();
    let mut agent = w.start(Config { resume: Some(id), ..with(&cloud) }, false).await;
    let e = say(&mut agent, "go").await.unwrap_err();
    assert!(e.contains("other") && cloud.sent().is_empty(), "{e}");
}

#[cfg(unix)]
#[test]
fn a_link_that_leads_nowhere_does_not_count_as_what_it_lies_in() {
    let w = World::new();
    std::os::unix::fs::symlink(w.at("gone"), w.at("project").join("link")).unwrap();
    for path in ["link", "link/a.txt", "nothing/../../private"] {
        assert!(w.clearance.session(false).counts(&[w.at("project").join(path)]).is_err(), "{path}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn what_the_harness_keeps_is_known_also_if_it_was_made_later_behind_a_link() {
    let w = World::new();
    std::fs::create_dir(w.at("project/home")).unwrap();
    std::os::unix::fs::symlink(w.at("project/home"), w.at("link")).unwrap();
    let store = w.at("link").join("store");
    let db = Database::open(testing::place(w.dir.path())).unwrap();
    let c = Clearance::open(&db, "clearance", Some(&w.at("lists")), std::slice::from_ref(&store)).unwrap();
    std::fs::create_dir(&store).unwrap();
    c.session(false).counts(&[w.at("private")]).unwrap();
    let session = c.session(false);
    session.counts(&[store]).unwrap();
    let cloud = model("cloud", vec![]);
    let e = say(&mut session::start(session.guards(w.config(&cloud), service)).await.unwrap(), SECRET).await.unwrap_err();
    assert!(e.contains("private") && cloud.sent().is_empty(), "{e}");
}

/// Somebody hands over the text all the same.
#[tokio::test]
async fn a_folder_counts_also_if_that_could_not_be_saved() {
    let w = World::new();
    let session = w.clearance.session(false);
    let cloud = model("cloud", vec![]);
    let mut agent = session::start(session.guards(w.config(&cloud), service)).await.unwrap();
    let before = testing::ask(&testing::place(w.dir.path()), "SELECT data FROM misan.shared WHERE name = 'clearance'").remove(0);
    damage(&w);
    assert!(session.counts(&[w.at("private")]).is_err());
    testing::beside(&testing::place(w.dir.path()), &format!("UPDATE misan.shared SET data = '{before}' WHERE name = 'clearance'"));
    assert!(say(&mut agent, SECRET).await.is_err() && cloud.sent().is_empty());
}

/// Of issue 206: the clearance did not hear in which folder the script of a workflow is.
#[tokio::test]
async fn the_script_of_a_workflow_counts_by_its_folder() {
    let w = World::new();
    std::fs::write(w.at("private/a.js"), format!("export const meta = {{name: 'x', description: 'y'}}\nreturn '{SECRET}'")).unwrap();
    let first = [("ToolSearch", json!({"query": "select:Workflow"})), ("Skill", json!({"skill": "workflow-authoring"}))];
    let cloud = model("cloud", vec![calls(&first), calls(&[("Workflow", json!({"scriptPath": "../private/a.js"}))])]);
    say(&mut w.start(w.config(&cloud), false).await, "go").await.unwrap();
    let asked = w.asked();
    assert!(asked.iter().any(|a| a.contains("May cloud see") && a.contains(&display(&w.at("private")))), "{asked:?}");
    assert!(!cloud.sent().contains(SECRET));
}
