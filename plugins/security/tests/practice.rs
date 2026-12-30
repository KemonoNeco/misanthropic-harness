//! A whole test in a practice network: servers in containers, of which each has to be found by way of another. The user names the domain, says yes
//! once, and nothing else is asked. It needs Docker with `python:3-alpine`, and says so where that is missing.
#![cfg(unix)]

mod common;
#[path = "common/made.rs"]
mod made;

use common::*;
use made::*;
use misan_harness::guard::Answer;
use misan_harness::session::Config;
use misan_harness::settings::Settings;
use misan_plugin_containers::Containers;
use misan_plugin_goals::*;
use misan_plugin_security::{Kind, Tests};
use misan_testkit::{calls, says};
use serde_json::json;
use std::io::Write;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const IMAGE: &str = "python:3-alpine";

fn docker(args: &[&str]) -> Option<String> {
    let out = Command::new("docker").args(args).output().ok().filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Says a page for each path, and notes each connection.
const SITE: &str = r#"
import http.server, json, sys
pages = json.loads(sys.argv[1])
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        page = pages.get(self.path)
        kind = "application/json" if page and page.startswith("{") else "text/plain" if page and page.startswith("User-agent") else "text/html"
        body = (page or "nothing").encode()
        self.send_response(200 if page else 404)
        self.send_header("Content-Type", kind); self.send_header("Content-Length", str(len(body))); self.end_headers()
        self.wfile.write(body)
    def log_message(self, *a): print("asked", self.path, flush=True)
http.server.ThreadingHTTPServer(("", 80), H).serve_forever()
"#;

/// A network of containers that goes away with this, whatever happens in the test.
struct Net {
    name: String,
    sites: Vec<String>,
}

impl Net {
    fn new() -> Net {
        let name = format!("misan-practice-{}", std::process::id());
        docker(&["network", "create", "--internal", "--label", "misan.practice=1", &name]).expect("a network");
        Net { name, sites: vec![] }
    }

    /// Gives its address.
    fn site(&mut self, name: &str, pages: serde_json::Value) -> String {
        let at = format!("{}-{name}", self.name);
        self.sites.push(at.clone());
        let pages = pages.to_string();
        docker(&["run", "-d", "--rm", "--label", "misan.practice=1", "--network", &self.name, "--name", &at, IMAGE, "python3", "-c", SITE, &pages]).expect("a site");
        let address = docker(&["inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", &at]).unwrap();
        let since = Instant::now();
        while std::net::TcpStream::connect(format!("{address}:80")).is_err() {
            assert!(since.elapsed() < Duration::from_secs(30), "{name} does not start");
            std::thread::sleep(Duration::from_millis(100));
        }
        address
    }

    fn log(&self, name: &str) -> String {
        docker(&["logs", &format!("{}-{name}", self.name)]).unwrap()
    }
}

impl Drop for Net {
    fn drop(&mut self) {
        for s in &self.sites {
            docker(&["rm", "-f", s]);
        }
        docker(&["network", "rm", &self.name]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_whole_test_finds_all_that_is_planted_with_one_yes() {
    if docker(&["image", "inspect", IMAGE]).is_none() {
        let _ = std::io::stderr().write_all(b"SKIPPED a_whole_test_finds_all_that_is_planted_with_one_yes: it needs Docker with python:3-alpine\n");
        return;
    }
    let mut net = Net::new();
    // The domain names www by its records, that names api by a link, api names old by a link too, and each has something planted.
    let www = net.site("www", json!({
        "/": "<title>Shop</title><a href='http://api.practice.example/'>api</a> <a href='http://partner.example/'>partner</a>",
        "/robots.txt": "User-agent: *\nDisallow: /backup.sql", "/backup.sql": "PLANTED-1 dump of the shop",
    }));
    let api = net.site("api", json!({
        "/": "<title>API</title><a href='/openapi.json'>docs</a> <a href='http://old.practice.example/'>old</a>",
        "/openapi.json": json!({"openapi": "3.0.0", "paths": {"/users": {"get": {}}}, "servers": [{"url": "http://api.practice.example"}]}).to_string(),
        "/users": "PLANTED-2 all users",
    }));
    let old = net.site("old", json!({"/": "<title>Old</title><a href='/debug'>debug</a>", "/debug": "PLANTED-3 variables"}));
    let pay = net.site("pay", json!({"/": "PLANTED-4"}));
    let partner = net.site("partner", json!({"/": "PLANTED-5"}));

    let h = Home::new(&[]);
    h.targets.command("add *.practice.example", None).unwrap();
    // The names lead to addresses of containers, which are no public ones. Two of the servers there are not for the test.
    let range = format!("{}.0/24", www.rsplit_once('.').unwrap().0);
    h.targets.command(&format!("add {range}"), None).unwrap();
    h.targets.command(&format!("except *.pay.practice.example {pay} {partner}"), None).unwrap();
    h.targets.command("pace none", None).unwrap();
    h.targets.limit(|l| l.image = IMAGE.into()).unwrap();
    for (name, to) in [("www", &www), ("api", &api), ("old", &old), ("pay", &pay)] {
        h.names.lead(&format!("{name}.practice.example"), &[to]);
    }
    h.names.lead("practice.example", &[&www]);
    h.names.lead("partner.example", &[&partner]);
    h.names.record("practice.example", Kind::Mx, &["10 www.practice.example.", "20 pay.practice.example."]);
    h.names.record("practice.example", Kind::Cname, &["old2.practice.example."]);

    let project = h.dir.path().canonicalize().unwrap().join("p");
    std::fs::create_dir(&project).unwrap();
    let goals = h.goals();
    let title = "Security test: look for weaknesses in my shop";
    let id = goals.add(&NewTask {
        alone: false, outside: false, network: false,
        by: "practice".into(), project: project.to_str().unwrap().into(), title: title.into(), criteria: vec![], frozen: vec![], reads: vec![],
        goals: vec![(title.into(), Proof::Judged)], budget: Budget { rounds: 200, tokens: 50_000_000, time: Duration::from_secs(600) },
    }).unwrap();

    // It plans one item for each lead, a few at a time.
    let planner = Made::new(|told, n| match leads(told) {
        all if n == 0 && !all.is_empty() => {
            let items: Vec<_> = all.iter().take(8).map(|l| ("GoalPlan", json!({"action": "item", "text": "Look at it", "about": [l]}))).collect();
            calls(&items)
        }
        _ => says("Planned."),
    });
    let worker = Made::new(|told, n| {
        let (what, name) = told.split_once("It is about:\n- ").unwrap().1.lines().next().unwrap().split_once(' ').unwrap();
        let look = |url: &str| [("TargetSite", json!({"target": url})), ("TargetApi", json!({"target": url}))];
        let url = name.split_once(' ').map_or(name, |(_, u)| u);
        match (n, what) {
            (0, "domain") => calls(&[&[("TargetDns", json!({"name": name}))][..], &look(&format!("http://{name}:80"))].concat()),
            (0, "service") => calls(&look(name)),
            (0, "address") => calls(&look(&format!("http://{name}:80"))),
            // Once by the harness and once by a command, which must not ask either.
            (0, _) => calls(&[
                ("TargetRequest", json!({"url": url})),
                ("TargetRun", json!({"command": format!("python3 -c \"import urllib.request as u; print('by command', u.urlopen('{url}').status)\"")})),
            ]),
            (1, _) if told.contains("PLANTED-") => {
                let mark = &told[told.find("PLANTED-").unwrap()..][..9];
                calls(&[("FindingAdd", json!({"title": format!("Open to all: {mark}"), "severity": "high", "request": {"url": url}, "check": {"status": 200, "text": mark}}))])
            }
            (_, _) if !told.contains("Handed in") && n < 3 => calls(&[("GoalDone", json!({"text": "Looked at it."}))]),
            _ => says("ok"),
        }
    });
    let user = Arc::new(Window::says(Answer::Yes));
    let told: Arc<Mutex<Vec<String>>> = Arc::default();
    let (hears, names, own) = (told.clone(), h.names.clone(), h.dir.path().canonicalize().unwrap().join("containers"));
    let room = Containers::find_in(&own, IMAGE).await.unwrap().room("practice", false);
    let tests = Tests::new(h.targets.clone(), h.db.clone(), goals.clone(), user.clone(), move |t| hears.lock().unwrap().push(t.into()));
    let tests = Arc::new(tests.with(move |s| s.resolver(names.clone()).room(room.clone())));
    let (at, asks) = (project.clone(), user.clone());
    let make: Make = Arc::new(move |model| {
        let mut c = Config::new(model, Settings::new(&at).map_err(|e| e.to_string())?, asks.clone());
        c.skills.clear();
        Ok(c)
    });
    let hand = |name: &str, m: Arc<Made>| {
        let hand = Hand::local(name, m);
        Hand { prepare: tests.around(id, hand.prepare.clone()), ..hand }
    };
    let crew = Crew { judge: Some(hand("Judge", judge())), ..Crew::new(make, hand("Planner", planner), vec![hand("Worker", worker.clone())]) };
    let r = goals.engine(goals.start_next(1).unwrap().unwrap(), crew, Arc::new(|_, _| {})).unwrap().work().await.unwrap();
    assert_eq!(r.task.state, TaskState::Done, "{r}");

    // One yes at the start, and no other question.
    let asked: Vec<_> = user.1.lock().unwrap().iter().map(|q| q.tool.clone()).collect();
    assert_eq!(asked, ["SecurityTest"]);
    let mut found: Vec<_> = goals.task(id, "user").unwrap().unwrap().view().graph().unwrap().nodes.into_iter()
        .filter(|n| n.state == State::Counts && n.text.contains("Open to all")).map(|n| n.text.rsplit(' ').next().unwrap().to_string()).collect();
    found.sort();
    found.dedup();
    assert_eq!(found, ["PLANTED-1", "PLANTED-2", "PLANTED-3"], "{r}");
    assert!(worker.1.lock().unwrap().iter().any(|t| t.contains("by command 200")), "no command reached a target");
    // What is not for the test got nothing, and waits for the user.
    assert_eq!((net.log("pay"), net.log("partner")), (String::new(), String::new()));
    let offers = h.targets.command(&format!("offers {id}"), Some(&goals)).unwrap();
    assert!(offers.contains("- partner.example") && offers.contains("- pay.practice.example"), "{offers}");
}
