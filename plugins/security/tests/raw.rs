//! Plain connections of commands: scans and other programs that don't speak HTTP reach the listed ports and nothing else, each time only
//! after a yes. These need Docker with `python:3-alpine`, and those with real tools the image of `plugins/security/image` as
//! `misan-security`. Where one is missing, a test says so and tests nothing.
#![cfg(unix)]

mod common;

use common::*;
use misan_database::testing;
use misan_harness::guard::Answer;
use misan_plugin_containers::Containers;
use misan_plugin_security::Security;
use misan_testkit::{calls, Kit};
use serde_json::json;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

const SMALL: &str = "python:3-alpine";
const TOOLS: &str = "misan-security";

fn there(test: &str, image: &str) -> bool {
    let out = Command::new("docker").args(["image", "inspect", "--format", "{{.Id}}", image]).output();
    let is_there = out.is_ok_and(|o| o.status.success());
    if !is_there {
        let _ = std::io::stderr().write_all(format!("SKIPPED {test}: it needs Docker with the image {image}\n").as_bytes());
    }
    is_there
}

async fn kit(h: &Home, image: &str, make: impl Fn(Security) -> Security + 'static) -> Kit {
    let own = h.dir.path().canonicalize().unwrap().join("containers");
    let room = Containers::find_in(&own, image).await.unwrap().room("test", false);
    h.kit_in(Some(room), make, allowed(&["TargetRun"]))
}

/// Speaks first and is no HTTP, as many services do. It says what it was told, too.
fn service() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let (port, count) = (listener.local_addr().unwrap().port(), Arc::new(AtomicUsize::new(0)));
    let c = count.clone();
    std::thread::spawn(move || {
        for mut line in listener.incoming().flatten() {
            c.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                let _ = line.write_all(b"220 mail.shop.example ESMTP Postfix\r\n");
                let mut said = [0; 100];
                if let Ok(n @ 1..) = line.read(&mut said) {
                    let _ = line.write_all(&[b"250 ", &said[..n]].concat());
                }
            });
        }
    });
    (port, count)
}

const TRIES: &str = r#"
import socket, sys
def to(place):
    s = socket.create_connection(("127.0.0.1", 3128), 10); s.settimeout(10)
    s.sendall(f"CONNECT {place} HTTP/1.1\r\nHost: {place}\r\n\r\n".encode())
    # What the service says first can come together with the answer of the proxy, or after it.
    first, got = s.recv(4096).decode().split("\r\n\r\n", 1)
    if " 200" not in first: return first.split("\r\n")[0]
    got = got or s.recv(4096).decode()
    s.sendall(b"EHLO me\r\n")
    return got.strip() + " | " + s.recv(4096).decode().strip()
good, other = sys.argv[1:3]
for h in ["shop.example", "127.0.0.1"]: print("good", to(f"{h}:{good}"))
for h in ["shop.example", "127.0.0.1", "localhost", "other.example", "2130706433", "127.1", "0x7f.0.0.1", "[::1]", "[::ffff:127.0.0.1]", "0.0.0.0", "shop.example."]:
    print("bad", h, to(f"{h}:{other}"))
for h in ["localhost", "other.example", "2130706433", "127.1", "[::ffff:127.0.0.1]", "moves.example"]:
    print("bad", h, to(f"{h}:{good}"))
"#;

#[tokio::test]
async fn plain_connections_reach_only_listed_ports_after_a_yes() {
    if !there("plain_connections_reach_only_listed_ports_after_a_yes", SMALL) {
        return;
    }
    let ((good, count), (other, others)) = (service(), service());
    let h = Home::new(&["http://127.0.0.1:9"]);
    let list = |t: String| h.targets.add_ports(t.parse().unwrap()).unwrap();
    list(format!("tcp://shop.example:{good}"));
    list(format!("tcp://127.0.0.1:{good}-{good}"));
    list(format!("tcp://moves.example:{good}"));
    h.names.lead("shop.example", &["127.0.0.1"]);
    h.names.lead("other.example", &["127.0.0.1"]);
    h.names.lead("moves.example", &["192.0.2.1"]);
    let names = h.names.clone();
    let kit = kit(&h, SMALL, |s| s).await;
    kit.file("a.py", TRIES);
    // The name leads to this computer only once the test has begun.
    let lead = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(600));
        names.lead("moves.example", &["127.0.0.1"]);
    });
    let command = format!("sleep 1; python3 a.py {good} {other}");
    let call = |raw: bool| [calls(&[("TargetRun", json!({"command": command, "raw": raw}))])];
    let run = kit.run(call(true), [Answer::Yes]).await;
    lead.join().unwrap();
    let said = &run.results[0].text;
    assert_eq!(run.asked.len(), 1);
    assert!(run.asked[0].says.as_ref().unwrap().contains("can send anything to"), "{:?}", run.asked[0].says);
    assert_eq!(said.matches("good 220 mail.shop.example ESMTP Postfix | 250 EHLO me").count(), 2, "{said}");
    let bad: Vec<_> = said.lines().filter(|l| l.starts_with("bad")).collect();
    assert!(bad.len() == 17 && bad.iter().all(|l| l.contains(" 403")), "{said}");
    assert_eq!((count.load(Ordering::SeqCst), others.load(Ordering::SeqCst)), (2, 0), "{said}");
    // What was open is in the map, and nothing else.
    let sql = "SELECT concat_ws(' ', t.name, e.what, o.name) FROM goal_things t JOIN goal_ties e ON e.thing = t.id JOIN goal_things o ON o.id = e.other
               JOIN security_notes n ON (n.task, n.kind, n.name) = (t.task, t.what, t.name) WHERE n.about = 'open port' ORDER BY t.name";
    let open = testing::ask(h.db.place(), sql);
    assert_eq!(open, [format!("tcp://127.0.0.1:{good} part_of 127.0.0.1"), format!("tcp://shop.example:{good} part_of shop.example")], "{said}");
    // Without a yes, and without saying so, there is no such way at all.
    h.names.lead("moves.example", &["192.0.2.1"]);
    assert!(kit.run(call(true), [Answer::No]).await.results[0].error);
    let run = kit.run(call(false), []).await;
    assert!(!run.results[0].text.contains("220 ") && run.asked.is_empty(), "{}", run.results[0].text);
    assert_eq!((count.load(Ordering::SeqCst), others.load(Ordering::SeqCst)), (2, 0));
}

#[tokio::test]
async fn without_listed_ports_there_are_no_plain_connections() {
    if !there("without_listed_ports_there_are_no_plain_connections", SMALL) {
        return;
    }
    let h = Home::new(&["http://127.0.0.1:9"]);
    let kit = kit(&h, SMALL, |s| s).await;
    let run = kit.run([calls(&[("TargetRun", json!({"command": "touch made", "raw": true}))])], [Answer::Yes]).await;
    assert!(run.results[0].error && run.asked.is_empty() && run.results[0].text.contains("needs hosts with tcp://"), "{:?}", run.results);
    assert!(!kit.project().join("made").exists());
}

/// The real tools find what is there, by the way that they are told of.
#[tokio::test]
async fn a_port_scan_and_other_tools_work() {
    if !there("a_port_scan_and_other_tools_work", TOOLS) {
        return;
    }
    let ((good, count), (other, others)) = (service(), service());
    let site = Server::new(|_| html("<title>Practice</title>"));
    let h = Home::new(&["http://127.0.0.1:9"]);
    // One closed port beside the open ones. The other service is on no list.
    let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    for p in [good, site.port(), closed] {
        h.targets.add_ports(format!("tcp://shop.example:{p}").parse().unwrap()).unwrap();
    }
    h.names.lead("shop.example", &["127.0.0.1"]);
    let kit = kit(&h, TOOLS, |s| s).await;
    let ports = format!("{good},{},{closed},{other}", site.port());
    let command = format!(
        "proxychains4 -q nmap -sT -Pn -n --unprivileged -sV --version-light -p {ports} shop.example; echo; \
         echo QUIT | proxychains4 -q nc -w 5 shop.example {good}; proxychains4 -q nc -w 5 -z shop.example {other} && echo REACHED"
    );
    let run = kit.run([calls(&[("TargetRun", json!({"command": command, "raw": true, "seconds": 200}))])], [Answer::Yes]).await;
    let said = &run.results[0].text;
    let line = |p: u16| said.lines().find(|l| l.starts_with(&format!("{p}/tcp"))).unwrap_or_default().to_string();
    assert!(line(good).contains("open") && line(good).contains("Postfix"), "{said}");
    assert!(line(site.port()).contains("open") && line(closed).contains("closed") && !line(other).contains("open"), "{said}");
    assert!(said.contains("250 QUIT") && !said.contains("REACHED"), "{said}");
    assert!(count.load(Ordering::SeqCst) >= 2 && others.load(Ordering::SeqCst) == 0, "{said}");
}
