//! The training tools, with the real supervisor and worker and a stand-in for Unsloth. They need Python.
mod common;
use common::*;
use misan_harness::agent::Agent;
use misan_harness::guard::{Answer, Why};
use misan_harness::model::{Message, Model, Request, ToolResult};
use misan_harness::record::Recorder;
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use misan_harness::tools::train::{Lab, LocalModel, Patient};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

struct Set {
    dir: tempfile::TempDir,
    lab: Arc<Lab>,
    user: Arc<Script>,
    model: Arc<Fake>,
    agent: Agent,
}

fn python(lab: &Lab, args: &[&str]) {
    let out = Command::new(lab.python()).args(args).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

/// An environment that looks like an installed engine.
fn install(home: &Path, lab: &Lab) {
    let env = home.join("envs/unsloth");
    python(lab, &["-m", "venv", "--without-pip", env.to_str().unwrap()]);
    let find = "import sys, glob; print(glob.glob(sys.argv[1] + '/[Ll]ib/**/site-packages', recursive=True)[0])";
    let out = Command::new(lab.python()).args(["-c", find, env.to_str().unwrap()]).output().unwrap();
    let packages = String::from_utf8(out.stdout).unwrap();
    std::fs::write(Path::new(packages.trim()).join("unsloth.py"), include_str!("stand_in/unsloth.py")).unwrap();
    std::fs::write(env.join("ready"), "").unwrap();
}

async fn session_in(dir: &Path, lab: Arc<Lab>, record: bool) -> (Arc<Script>, Arc<Fake>, Agent) {
    let (user, model) = (Arc::new(Script::default()), Arc::new(Fake::default()));
    let mut c = Config::new(model.clone(), Settings::new(&dir.join("project")).unwrap(), user.clone());
    c.skills.clear();
    c.hold_back.clear();
    c.options.system = "Be brief.".into();
    if record {
        c.record = Recorder::to(&dir.join("records")).unwrap();
    }
    c.training = Some(lab);
    (user, model, session::start(c).await.unwrap())
}

async fn set(change: impl FnOnce(&mut Lab, &Path)) -> Set {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("project")).unwrap();
    let home = dir.path().join("lab");
    let mut lab = Lab::new(&home).expect("these tests need Python");
    install(&home, &lab);
    lab.records = Some(dir.path().join("records"));
    std::fs::create_dir(dir.path().join("records")).unwrap();
    change(&mut lab, dir.path());
    let lab = Arc::new(lab);
    let (user, model, agent) = session_in(dir.path(), lab.clone(), false).await;
    Set { dir, lab, user, model, agent }
}

impl Set {
    /// One turn with this call, which the user agrees to if asked.
    async fn call(&mut self, name: &str, input: Value) -> ToolResult {
        *self.model.replies.lock().unwrap() = vec![calls(&[(name, input)]), says("done")];
        *self.user.answers.lock().unwrap() = [Answer::Yes].into();
        self.agent.say("go", &mut |_| {}).await.unwrap();
        let sent = self.model.sent.lock().unwrap();
        let last = sent.last().unwrap().iter().rev();
        last.into_iter().find_map(|m| if let Message::Results(r) = m { Some(r[0].clone()) } else { None }).unwrap()
    }
    async fn ok(&mut self, name: &str, input: Value) -> String {
        let r = self.call(name, input).await;
        assert!(!r.error, "{}", r.text);
        r.text
    }
    async fn fails(&mut self, name: &str, input: Value) -> String {
        let r = self.call(name, input).await;
        assert!(r.error, "{}", r.text);
        r.text
    }
    async fn ended(&self, run: &str) -> String {
        for _ in 0..400 {
            let r = self.lab.run(run).unwrap();
            if !r.is_active() {
                return r.state.state;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{run} did not end: {}", self.log(run));
    }
    fn run_dir(&self, run: &str) -> PathBuf {
        self.dir.path().join("lab/runs").join(run)
    }
    fn log(&self, run: &str) -> String {
        std::fs::read_to_string(self.run_dir(run).join("log.txt")).unwrap_or_default()
    }
    fn json(&self, run: &str, file: &str) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.run_dir(run).join(file)).unwrap()).unwrap()
    }
    /// A dataset d of ten small examples, and a model folder. Gives the model's path.
    async fn prepare(&mut self) -> String {
        let rows: String =
            (0..10).map(|i| json!({"prompt": format!("q{i}"), "completion": "a"}).to_string() + "\n").collect();
        std::fs::write(self.dir.path().join("project/d.jsonl"), rows).unwrap();
        self.ok("TrainData", json!({"name": "d", "files": ["d.jsonl"]})).await;
        let model = self.dir.path().join("project/model");
        std::fs::create_dir_all(&model).unwrap();
        model.to_str().unwrap().into()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_trains_reports_exports_and_is_compared() {
    let mut s = set(|_, _| {}).await;
    let model = s.prepare().await;
    let said = s.ok("TrainStart", json!({"model": model, "data": "d", "steps": 5, "name": "first"})).await;
    assert!(said.contains("Run first has started") && said.contains("goes on without you"), "{said}");
    assert_eq!(s.user.asked.lock().unwrap().last().unwrap().tool, "TrainStart");
    assert_eq!(s.ended("first").await, "done", "{}", s.log("first"));

    let rows = s.json("first", "rows.json");
    let first = rows["labels"][0].as_array().unwrap();
    let learned: Vec<_> = first.iter().filter(|l| **l != json!(-100)).collect();
    assert_eq!(learned, [&json!('a' as u32), &json!('|' as u32)], "only the reply counts");
    let result = s.json("first", "result.json");
    assert_eq!((&result["test_loss_before"], &result["test_loss_after"]), (&json!(3.0), &json!(1.5)));
    let status = s.ok("TrainStatus", json!({"run": "first"})).await;
    assert!(status.contains("done after") && status.contains("Step 5 of 5"), "{status}");

    s.ok("TrainExport", json!({"run": "first", "format": "adapter_gguf"})).await;
    assert_eq!(s.ended("first-export").await, "done", "{}", s.log("first-export"));
    assert!(s.json("first-export", "result.json")["files"][0]["path"].as_str().unwrap().ends_with("lora-q8_0.gguf"));

    s.ok("TrainCompare", json!({"run": "first"})).await;
    assert_eq!(s.ended("first-compare").await, "done", "{}", s.log("first-compare"));
    let r = s.json("first-compare", "result.json");
    assert_eq!((&r["test_loss_before"], &r["test_loss_after"]), (&json!(2.0), &json!(1.0)));
    let answers = s.json("first-compare", "out/answers.json");
    assert_eq!((&answers[0]["before"], &answers[0]["after"]), (&json!("old"), &json!("new")));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_hears_when_a_run_ends() {
    let mut s = set(|_, _| {}).await;
    let model = s.prepare().await;
    s.ok("TrainStart", json!({"model": model, "data": "d", "steps": 1, "name": "r"})).await;
    s.ended("r").await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    s.ok("TrainStatus", json!({})).await;
    let sent = format!("{:?}", s.model.sent.lock().unwrap().last().unwrap());
    assert!(sent.contains("Run r (trains") && sent.contains("Result:"), "{sent}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_run_goes_on_from_where_it_was_in_another_session() {
    let mut s = set(|_, _| {}).await;
    let model = s.prepare().await;
    s.ok("TrainStart", json!({"model": model, "data": "d", "steps": 60, "name": "long"})).await;
    let busy = s.fails("TrainStart", json!({"model": model, "data": "d", "steps": 1})).await;
    assert!(busy.contains("Run long is using"), "{busy}");
    while s.lab.run("long").unwrap().progress().len() < 3 {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // The session ends, and the run does not.
    let (user, fake, agent) = session_in(s.dir.path(), s.lab.clone(), false).await;
    (s.user, s.model, s.agent) = (user, fake, agent);
    assert!(s.lab.run("long").unwrap().is_active());
    s.ok("TrainStop", json!({"run": "long"})).await;
    let asked = s.user.asked.lock().unwrap().last().cloned().expect("another session's run is not stopped unasked");
    assert_eq!((asked.tool.as_str(), asked.why), ("TrainStop", Why::NeedsYes));
    assert_eq!(s.ended("long").await, "stopped", "{}", s.log("long"));
    let kept = s.lab.run("long").unwrap().progress().len();
    assert!(kept < 60);

    let bad = s.fails("TrainStart", json!({"resume": "long", "steps": 5})).await;
    assert!(bad.contains("give nothing else"), "{bad}");
    s.ok("TrainStart", json!({"resume": "long"})).await;
    assert_eq!(s.ended("long").await, "done", "{}", s.log("long"));
    assert!(s.log("long").contains(&format!("checkpoint-{kept}")), "{}", s.log("long"));
    assert_eq!(s.lab.run("long").unwrap().progress().len(), 60, "no step was done twice");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failure_is_told_in_plain_words() {
    let mut s = set(|_, _| {}).await;
    s.prepare().await;
    s.ok("TrainStart", json!({"model": "too/big", "data": "d", "name": "big"})).await;
    let asked = s.user.asked.lock().unwrap().last().cloned().unwrap();
    assert_eq!(asked.why, Why::NeedsYes, "a model that is not here is a download");
    assert!(asked.says.unwrap().contains("Downloads too/big from Hugging Face"));
    assert_eq!(s.ended("big").await, "failed");
    let status = s.ok("TrainStatus", json!({"run": "big"})).await;
    assert!(status.contains("ran out of memory") && status.contains("smaller max_length"), "{status}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_local_model_makes_room_and_comes_back() {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port().to_string();
    let mut server = vec![];
    let mut s = set(|lab, _| {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stand_in/server.py");
        server = vec![lab.python().to_str().unwrap().into(), script.into(), port.clone()];
        let stop = [&server[..], &["stop".to_string()]].concat();
        lab.local_model = Some(LocalModel { stop, start: server.clone(), ready: format!("http://127.0.0.1:{port}/") });
    })
    .await;
    let up = || std::net::TcpStream::connect(format!("127.0.0.1:{port}")).is_ok();
    let mut first = Command::new(&server[0]).args(&server[1..]).spawn().unwrap();
    while !up() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let model = s.prepare().await;
    let said = s.ok("TrainStart", json!({"model": model, "data": "d", "steps": 3, "name": "r"})).await;
    assert!(said.contains("local model is unloaded"), "{said}");
    // An agent on that model waits for it.
    let fake = Arc::new(Fake::default());
    fake.replies.lock().unwrap().push(says("hi"));
    let patient = Patient::new(fake, s.lab.clone());
    let request = Request { system: "", messages: &[], tools: &[], max_output: None };
    patient.reply(request, &mut |_| {}).await.unwrap();
    assert!(!s.lab.run("r").unwrap().is_active() && up(), "the request came while the model was gone");
    let state = s.ended("r").await;
    let gone = first.try_wait().unwrap().is_some();
    let back = up();
    python(&s.lab, &[&server[1], &port, "stop"]);
    assert!(state == "done" && gone && back, "{state} {gone} {back} {}", s.log("r"));
}

#[tokio::test(flavor = "multi_thread")]
async fn past_sessions_become_a_dataset() {
    let mut s = set(|_, _| {}).await;
    std::fs::write(s.dir.path().join("project/a.txt"), "hello").unwrap();
    {
        let (_user, model, mut agent) = session_in(s.dir.path(), s.lab.clone(), true).await;
        *model.replies.lock().unwrap() = vec![
            calls(&[("Read", json!({"file_path": "a.txt"})), ("Read", json!({"file_path": "no.txt"}))]),
            says("It says hello."),
        ];
        agent.say("What does a.txt say?", &mut |_| {}).await.unwrap();
    }
    let said = s.ok("TrainData", json!({"name": "mine", "records": true})).await;
    assert!(said.contains("1 examples to learn from"), "{said}");
    let text = std::fs::read_to_string(s.dir.path().join("lab/data/mine/train.jsonl")).unwrap();
    let e: Value = serde_json::from_str(text.trim()).unwrap();
    let roles: Vec<_> = e["messages"].as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["system", "user", "assistant", "tool", "tool", "assistant"]);
    assert_eq!(e["messages"][0]["content"], "Be brief.");
    for i in 0..2 {
        // The two calls ran side by side, so either may come first.
        let (call, result) = (&e["messages"][2]["tool_calls"][i], &e["messages"][3 + i]);
        assert_eq!(call["id"], result["tool_call_id"]);
        let text = result["content"].as_str().unwrap();
        match call["function"]["arguments"]["file_path"].as_str().unwrap() {
            "a.txt" => assert!(text.contains("hello"), "{text}"),
            _ => assert!(text.starts_with("Error: "), "{text}"),
        }
    }
    assert!(e["tools"].as_array().unwrap().iter().any(|t| t["function"]["name"] == "Read"));
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_calls_are_refused_before_anything_starts() {
    let mut s = set(|_, _| {}).await;
    let model = s.prepare().await;
    std::fs::write(s.dir.path().join("project/m.gguf"), "x").unwrap();
    for (tool, input, says) in [
        ("TrainStart", json!({"model": model, "data": "nope"}), "no dataset nope"),
        ("TrainStart", json!({"model": "-x/y", "data": "d"}), "neither a Hugging Face name"),
        ("TrainStart", json!({"model": model, "data": "d", "name": "../x"}), "can't be a name"),
        ("TrainStart", json!({"model": model, "data": "d", "steps": 1, "epochs": 1}), "not both"),
        ("TrainStart", json!({"model": "./m.gguf", "data": "d", "method": "lora"}), "only be trained with method gguf"),
        ("TrainStart", json!({"model": model, "data": "d", "method": "gguf"}), "gguf_file"),
        ("TrainAblate", json!({"model": model, "change": "refusals"}), "heretic is not installed"),
        ("TrainExport", json!({"run": "x", "format": "merged"}), "no run called x"),
        ("TrainData", json!({"name": "d", "files": ["d.jsonl"]}), "already"),
        ("TrainSetup", json!({"engine": "unsloth"}), "installed already"),
    ] {
        let said = s.fails(tool, input).await;
        assert!(said.contains(says), "{tool}: {said}");
    }
    assert!(s.lab.runs().is_empty());
    let check = s.ok("TrainCheck", json!({})).await;
    assert!(check.contains("Datasets: d") && check.contains("heretic: not installed"), "{check}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ablation_answers_everything_heretic_would_ask() {
    let mut s = set(|_, _| {}).await;
    let model = s.prepare().await;
    std::fs::create_dir_all(s.dir.path().join("lab/envs/heretic")).unwrap();
    std::fs::write(s.dir.path().join("lab/envs/heretic/ready"), "").unwrap();
    s.ok("TrainAblate", json!({"model": model, "change": "slop", "trials": 7, "name": "a"})).await;
    assert_eq!(s.ended("a").await, "failed", "there is no heretic to run");
    let step = &s.json("a", "job.json")["steps"][0];
    let run: Vec<_> = step["run"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    for pair in
        [["--n-trials", "7"], ["--checkpoint-action", "continue"], ["--trial-index", "0"], ["--model-action", "save"]]
    {
        assert!(run.windows(2).any(|w| w == pair), "{run:?}");
    }
    assert!(step["env"]["HERETIC_CONFIG_FILE"].as_str().unwrap().ends_with("config.noslop.toml"));
}
