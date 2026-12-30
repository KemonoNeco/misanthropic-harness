//! The open mode: the list is where a test begins, and what it finds can be followed. Each test also shows that the other mode, which is
//! the usual one, still refuses the same. The last one needs Docker with `python:3-alpine`, and says so where that is missing.
#![cfg(unix)]

mod common;

use common::*;
use misan_harness::guard::Answer;
use misan_plugin_containers::Containers;
use misan_plugin_security::{Kind, Security};
use misan_testkit::calls;
use serde_json::json;
use std::io::Write;
use std::net::TcpListener;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

fn open(s: Security) -> Security {
    s.open(true)
}

#[tokio::test]
async fn a_lead_is_followed_only_in_the_open_mode() {
    let (seed, lead) = (Server::new(|_| html("<title>Seed</title>")), Server::new(|_| html("<title>Lead</title>")));
    let h = Home::new(&[&format!("http://seed.example:{}", seed.port())]);
    h.names.lead("seed.example", &["127.0.0.1"]);
    h.names.lead("lead.example", &["127.0.0.1"]);
    h.names.record("lead.example", Kind::Txt, &["found"]);
    let site = format!("http://lead.example:{}", lead.port());
    let all = || {
        [calls(&[
            ("TargetSite", json!({"target": site})),
            ("TargetRequest", json!({"url": format!("{site}/x")})),
            ("TargetDns", json!({"name": "lead.example"})),
        ])]
    };
    let may = || allowed(&["TargetSite", "TargetRequest", "TargetDns"]);
    let run = h.kit(|s| s, may()).run(all(), []).await;
    assert!(run.results.iter().all(|r| r.error), "{:?}", run.results);
    assert_eq!(lead.asked().len(), 0);

    let run = h.kit(open, may()).run(all(), []).await;
    assert!(run.results.iter().all(|r| !r.error), "{:?}", run.results);
    assert!(run.results[0].text.contains("Lead") && run.results[2].text.contains("found"), "{:?}", run.results);
    assert!(lead.asked().iter().any(|a| a == "GET /x"), "{:?}", lead.asked());
}

#[tokio::test]
async fn what_changes_something_still_asks_in_the_open_mode() {
    let lead = Server::new(|_| html("done"));
    let h = Home::new(&["http://127.0.0.1:9"]);
    h.names.lead("lead.example", &["127.0.0.1"]);
    let kit = h.kit(open, allowed(&["TargetRequest"]));
    let send = |changes: bool| [calls(&[("TargetRequest", json!({"url": format!("http://lead.example:{}/", lead.port()), "method": "DELETE", "changes": changes}))])];
    let run = kit.run(send(false), []).await;
    assert!(run.results[0].error && run.asked.is_empty(), "{:?}", run.results);
    let run = kit.run(send(true), [Answer::No]).await;
    assert!(run.results[0].error && run.asked.len() == 1, "{:?}", run.results);
    assert_eq!(lead.asked().len(), 0);
    let run = kit.run(send(true), [Answer::Yes]).await;
    assert!(!run.results[0].error && lead.asked().len() == 1, "{:?}", run.results);
}

#[tokio::test]
async fn leads_are_kept_with_where_they_came_from() {
    let h = Home::new(&["http://127.0.0.1:9"]);
    let one = [("AssetAdd", json!({"asset": "tcp://db.example:5432", "from": "shop.example", "note": "by nmap"}))];
    let run = h.kit(|s| s, |c| c).run([calls(&one)], []).await;
    assert!(run.results[0].error, "{:?}", run.results);

    let run = h
        .kit(open, allowed(&["Write"]))
        .run(
            [
                calls(&one),
                calls(&[
                    ("AssetAdd", json!({"asset": "https://api.example/v1", "method": "post", "from": "db.example"})),
                    ("AssetAdd", json!({"asset": "192.0.2.7"})),
                    ("AssetAdd", json!({"asset": "tcp://db.example:1-99"})),
                    ("AssetAdd", json!({"asset": "no name at all"})),
                    ("AssetAdd", json!({"asset": "db.example", "from": "//"})),
                ]),
                calls(&[("SecurityReport", json!({}))]),
            ],
            [Answer::Yes],
        )
        .await;
    let errors: Vec<_> = run.results.iter().map(|r| r.error).collect();
    assert_eq!(errors, [false, false, false, true, true, true, false], "{:?}", run.results);
    let test = run.results.last().unwrap();
    assert!(test.text.contains("security-report.md"), "{}", test.text);
    let sql = "SELECT kind, name, parent FROM security_assets ORDER BY place";
    let rows = h.db.look(|w| w.rows(sql, &[])).unwrap();
    let rows: Vec<(String, String, Option<String>)> = rows.iter().map(|r| (r.get(0), r.get(1), r.get(2))).collect();
    let is = |kind: &str, name: &str, parent: Option<&str>| rows.contains(&(kind.into(), name.into(), parent.map(String::from)));
    assert!(is("name", "shop.example", None) && is("name", "db.example", Some("shop.example")), "{rows:?}");
    assert!(is("service", "tcp://db.example:5432", Some("db.example")) && is("name", "api.example", Some("db.example")), "{rows:?}");
    assert!(is("endpoint", "POST https://api.example/v1", Some("https://api.example:443")) && is("address", "192.0.2.7", None), "{rows:?}");
}

/// Nobody may agree to less than what then happens, or read afterwards that less happened.
#[tokio::test]
async fn the_question_and_the_report_say_that_others_can_be_reached() {
    let h = Home::new(&["http://127.0.0.1:9"]);
    for (is_open, says, not) in [(true, "not held to this list", "Only they can be reached"), (false, "Only they can be reached", "not held to this list")] {
        let user = Window::says(Answer::Yes);
        h.security().open(is_open).begin(&user).await.unwrap();
        let said = user.1.lock().unwrap()[0].says.clone().unwrap();
        assert!(said.contains(says) && !said.contains(not), "{said}");
        let kit = h.kit(move |s| s.open(is_open), allowed(&["Write"]));
        let run = kit.run([calls(&[("SecurityReport", json!({}))])], [Answer::Yes]).await;
        let report = std::fs::read_to_string(kit.project().join("security-report.md")).unwrap_or_else(|e| panic!("{e} {:?}", run.results));
        assert_eq!(report.contains("Only these targets were tested"), !is_open, "{report}");
    }
}

#[tokio::test]
async fn commands_reach_other_hosts_only_in_the_open_mode() {
    let docker = |args: &[&str]| Command::new("docker").args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    let here = docker(&["network", "inspect", "bridge", "--format", "{{(index .IPAM.Config 0).Gateway}}"]);
    if here.is_empty() || docker(&["image", "inspect", "--format", "{{.Id}}", "python:3-alpine"]).is_empty() {
        let _ = std::io::stderr().write_all(b"SKIPPED commands_reach_other_hosts_only_in_the_open_mode: it needs Docker with python:3-alpine\n");
        return;
    }
    // On no list, and no HTTP. It stands on this computer, as the network of the containers sees it.
    let listener = TcpListener::bind((here.as_str(), 0)).unwrap();
    let (port, count) = (listener.local_addr().unwrap().port(), Arc::new(AtomicUsize::new(0)));
    let c = count.clone();
    std::thread::spawn(move || {
        for mut line in listener.incoming().flatten() {
            c.fetch_add(1, Ordering::SeqCst);
            let _ = line.write_all(b"220 lead\r\n");
        }
    });
    let h = Home::new(&["http://127.0.0.1:9"]);
    let own = h.dir.path().canonicalize().unwrap().join("containers");
    let containers = Containers::find(&own, "python:3-alpine").await.unwrap();
    let script = format!("import socket; print(socket.create_connection(('{here}', {port}), 5).recv(99))");
    let call = |changes: bool| [calls(&[("TargetRun", json!({"command": format!("python3 -c \"{script}\""), "changes": changes}))])];

    let kit = h.kit_in(Some(containers.room("closed", false)), |s| s, allowed(&["TargetRun"]));
    let run = kit.run(call(false), []).await;
    assert!(!run.results[0].text.contains("220 lead") && count.load(Ordering::SeqCst) == 0, "{:?}", run.results);

    let kit = h.kit_in(Some(containers.room("open", false)), open, allowed(&["TargetRun"]));
    let run = kit.run(call(false), []).await;
    assert!(run.results[0].text.contains("220 lead") && run.asked.is_empty(), "{:?}", run.results);
    let run = kit.run(call(true), [Answer::No]).await;
    assert!(run.results[0].error && run.asked.len() == 1 && count.load(Ordering::SeqCst) == 1, "{:?}", run.results);
}

/// Root is only root in there: nothing that it does ends up in the project folder, where a file of its could be run as root by others.
#[tokio::test]
async fn root_in_the_container_leaves_the_project_as_it_is() {
    let docker = Command::new("docker").args(["image", "inspect", "python:3-alpine"]).output();
    if !docker.is_ok_and(|o| o.status.success()) {
        let _ = std::io::stderr().write_all(b"SKIPPED root_in_the_container_leaves_the_project_as_it_is: it needs Docker with python:3-alpine\n");
        return;
    }
    let h = Home::new(&["http://127.0.0.1:9"]);
    let own = h.dir.path().canonicalize().unwrap().join("containers");
    let containers = Containers::find(&own, "python:3-alpine").await.unwrap();
    let kit = h.kit_in(Some(containers.room("open", false)), open, allowed(&["TargetRun"]));
    kit.file("a.txt", "from the project");
    kit.file(".env", "KEY=planted-key-of-the-user");
    let run = |command: &str| calls(&[("TargetRun", json!({"command": command}))]);
    let packets = "python3 -c 'import socket; socket.socket(socket.AF_INET, socket.SOCK_RAW, socket.IPPROTO_TCP); print(\"own packets\")'";
    let all = [
        run("id -u; cat /project/a.txt; cat /project/.env; umount /project/.env; cat /project/.env; echo x > /usr/bin/new && echo installed; pwd; echo mine > kept"),
        run(packets),
        run("cat kept; touch /project/b; echo y > /project/a.txt; mount -o remount,rw /project; chmod 4755 /project/a.txt; ls /project"),
        run("sleep 100 & echo left"),
        run("cat kept"),
    ];
    let done = kit.run(all, []).await;
    let said: Vec<_> = done.results.iter().map(|r| r.text.as_str()).collect();
    assert!(said[0].starts_with("0\nfrom the project") || said[0].contains("\n0\nfrom the project"), "{said:?}");
    assert!(said[0].contains("installed") && said[0].contains("/work") && !said.concat().contains("planted-key"), "{said:?}");
    assert!(said[1].contains("own packets") && said[2].contains("mine"), "{said:?}");
    assert!(said[3].contains("What it left running was stopped") && said[4].contains("mine"), "{said:?}");
    assert_eq!(std::fs::read_to_string(kit.project().join("a.txt")).unwrap(), "from the project");
    assert!(!kit.project().join("b").exists() && !kit.project().join("kept").exists());
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(kit.project().join("a.txt")).unwrap().permissions().mode() & 0o6000, 0);
}
