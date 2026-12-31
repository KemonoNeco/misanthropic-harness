//! An area is tested with all that is found in it, without another question. What is outside of it, or taken out, gets no connection.
#![cfg(unix)]

mod common;

use common::*;
use misan_harness::guard::Answer;
use misan_plugin_containers::Containers;
use misan_plugin_security::{Area, Kind};
use misan_testkit::calls;
use serde_json::{json, Value};
use std::io::Write;
use std::process::Command;
use std::sync::atomic::Ordering;

fn area(text: &str) -> Area {
    text.parse().unwrap()
}

/// `*.shop.example` and this computer's own addresses, without one name and one address.
fn home() -> Home {
    let h = Home::new(&[]);
    assert!(h.targets.add_area(area("*.shop.example")).unwrap() && !h.targets.add_area(area("*.shop.example")).unwrap());
    h.targets.add_area(area("127.0.0.0/16")).unwrap();
    h.targets.except(area("*.pay.shop.example")).unwrap();
    h.targets.except(area("127.0.9.9")).unwrap();
    for (name, to) in [
        ("shop.example", "127.0.0.1"), ("a.shop.example", "127.0.0.1"), ("pay.shop.example", "127.0.0.1"), ("x.pay.shop.example", "127.0.0.1"),
        ("badshop.example", "127.0.0.1"), ("near.shop.example", "10.1.2.3"), ("out.shop.example", "127.0.9.9"), ("meta.shop.example", "169.254.169.254"),
    ] {
        h.names.lead(name, &[to]);
    }
    h
}

#[tokio::test]
async fn all_in_an_area_is_reached_and_nothing_else() {
    let site = Server::new(|_| text("x"));
    let p = site.port();
    let h = home();
    let kit = h.kit(|s| s, |c| c);
    let get = |url: String| ("TargetRequest", json!({ "url": url }));
    for host in ["shop.example", "a.shop.example", "127.0.0.1"] {
        let before = site.connections();
        let run = kit.run([calls(&[get(format!("http://{host}:{p}/"))])], []).await;
        assert!(!run.results[0].error && run.asked.is_empty() && site.connections() == before + 1, "{host}: {:?}", run.results);
    }
    let before = site.connections();
    for host in [
        "pay.shop.example", "x.pay.shop.example", "badshop.example", "near.shop.example", "out.shop.example", "meta.shop.example", "127.0.9.9", "127.1.0.1", "[::1]",
        "[::ffff:127.0.0.1]", "2130706433", "shop.example.", "shop.example.evil.example", "nowhere.shop.example",
    ] {
        let run = kit.run([calls(&[get(format!("http://{host}:{p}/"))])], [Answer::Yes]).await;
        assert!(run.results[0].error && run.asked.is_empty(), "{host}: {:?}", run.results);
    }
    assert_eq!(site.connections(), before);
    // A name that led into the area and then elsewhere is looked up anew for each request.
    h.names.lead("a.shop.example", &["10.0.0.1", "127.0.0.1"]);
    assert!(!kit.run([calls(&[get(format!("http://a.shop.example:{p}/"))])], []).await.results[0].error);
    h.names.lead("a.shop.example", &["10.0.0.1"]);
    let run = kit.run([calls(&[get(format!("http://a.shop.example:{p}/"))])], []).await;
    assert!(run.results[0].error && run.results[0].text.contains("name its addresses"), "{:?}", run.results);
    // What changes something asks here too.
    let post = json!({"url": format!("http://shop.example:{p}/"), "method": "POST", "changes": true});
    assert_eq!(kit.run([calls(&[("TargetRequest", post)])], [Answer::No]).await.asked.len(), 1);
    assert_eq!(site.connections(), before + 1);
}

#[tokio::test]
async fn the_user_sees_the_area_and_what_it_means() {
    let h = home();
    let user = Window::says(Answer::Yes);
    h.security().begin(&user, &h.goals(), h.goal()).await.unwrap();
    let says = user.1.lock().unwrap()[0].says.clone().unwrap();
    for part in ["*.shop.example, all that is below", "all addresses in 127.0.0.0/16", "never *.pay.shop.example", "never 127.0.9.9", "without asking you again"] {
        assert!(says.contains(part), "{part}: {says}");
    }
    for text in ["*.com", "10.0.0.0/8", "mail.shop.example"] {
        assert!(h.targets.add_area(area(text)).is_err(), "{text}");
    }
    // One on the list that is also taken out is a mistake that only the user can solve.
    h.targets.add("http://pay.shop.example".parse().unwrap()).unwrap();
    let why = h.security().begin(&user, &h.goals(), h.goal()).await.err().unwrap();
    assert!(why.contains("Take out one of them"), "{why}");
}

/// What is found in the area is a lead right away. What is outside is noted and waits.
#[tokio::test]
async fn finds_in_the_area_are_leads() {
    let h = home();
    h.names.record("shop.example", Kind::Mx, &["10 mail.shop.example.", "20 mx.other.example."]);
    h.names.record("shop.example", Kind::Cname, &["x.pay.shop.example."]);
    let (goals, goal) = (h.goals(), h.goal());
    let test = std::sync::Arc::new(h.security().begin(&Window::says(Answer::Yes), &goals, goal).await.unwrap());
    let kit = misan_testkit::Kit::new(move || test.clone());
    let run = kit.run([calls(&[("TargetDns", json!({"name": "shop.example"}))])], []).await;
    assert!(!run.results[0].error, "{:?}", run.results);
    let graph = goals.task(goal, "user").unwrap().unwrap().view().graph().unwrap();
    let leads: Vec<_> = graph.leads().iter().map(|t| t.name.as_str()).collect();
    assert_eq!(leads, ["mail.shop.example"]);
    let mut outside: Vec<_> = graph.things.iter().filter(|t| t.outside).map(|t| t.name.as_str()).collect();
    outside.sort();
    // With the domain that the first is below, which nobody named and nobody is offered.
    assert_eq!(outside, ["mx.other.example", "other.example", "x.pay.shop.example"]);
    let offers = || h.targets.command(&format!("offers {}", goal.0), Some(&goals)).unwrap();
    assert!(offers().contains("- mx.other.example, from shop.example") && !offers().contains("- other.example"), "{}", offers());
    // Once a record names it, it is one like others.
    h.names.record("mail.shop.example", Kind::Cname, &["other.example."]);
    let run = kit.run([calls(&[("TargetDns", json!({"name": "mail.shop.example"}))])], []).await;
    assert!(!run.results[0].error, "{:?}", run.results);
    assert!(offers().contains("- other.example, from mail.shop.example"), "{}", offers());
}

#[tokio::test]
async fn commands_are_held_to_the_area() {
    let out = Command::new("docker").args(["image", "inspect", "python:3-alpine"]).output();
    if !out.is_ok_and(|o| o.status.success()) {
        let _ = std::io::stderr().write_all(b"SKIPPED commands_are_held_to_the_area: it needs Docker with python:3-alpine\n");
        return;
    }
    let site = Server::new(|_| text("reached"));
    let h = home();
    let own = h.dir.path().canonicalize().unwrap().join("containers");
    let room = Containers::find_in(&own, "python:3-alpine").await.unwrap().room("test", false);
    let kit = h.kit_in(Some(room), |s| s, |c| c);
    kit.file("a.py", r#"
import socket, sys
port = sys.argv[1]
def say(line, more=b""):
    s = socket.create_connection(("127.0.0.1", 3128), 10); s.settimeout(10)
    s.sendall(line.encode() + b"\r\n\r\n")
    got = s.recv(999)
    if more and b" 200" in got: s.sendall(more); got = b""
    # An answer can come in pieces.
    while b" 403" not in got and b"reached" not in got:
        part = s.recv(999)
        if not part: break
        got += part
    return "reached" if b"reached" in got else got.split(b"\r\n")[0].decode()
for h in ["a.shop.example", "127.0.0.1", "pay.shop.example", "badshop.example", "near.shop.example", "127.0.9.9", "127.1.0.1", "0x7f.0.0.1", "localhost"]:
    print("web", h, say(f"GET http://{h}:{port}/ HTTP/1.1\r\nHost: {h}:{port}\r\nConnection: close"))
    print("raw", h, say(f"CONNECT {h}:{port} HTTP/1.1\r\nHost: {h}:{port}", b"GET / HTTP/1.1\r\nHost: x\r\n\r\n"))
"#);
    let run = async |raw: bool| {
        let input: Value = json!({"command": format!("python3 a.py {}", site.port()), "raw": raw});
        kit.run([calls(&[("TargetRun", input)])], [Answer::Yes]).await
    };
    let done = run(true).await;
    let said = &done.results[0].text;
    let reached: Vec<_> = said.lines().filter(|l| l.ends_with(" reached")).collect();
    assert_eq!(reached, ["web a.shop.example reached", "raw a.shop.example reached", "web 127.0.0.1 reached", "raw 127.0.0.1 reached"], "{said}");
    assert_eq!((said.matches(" 403").count(), site.connections(), done.asked.len()), (14, 4, 1), "{said}");
    // Without raw, which asks, only the web.
    let done = run(false).await;
    assert!(done.asked.is_empty() && !done.results[0].text.contains("raw a.shop.example reached") && done.results[0].text.contains("web a.shop.example reached"), "{:?}", done.results);
    assert!(h.names.looked_up.load(Ordering::SeqCst) > 0);
}

/// The command of the window, line by line as the user types it.
#[tokio::test]
async fn the_user_changes_the_list_by_what_they_type() {
    let dir = tempfile::tempdir().unwrap();
    let t = misan_plugin_security::Targets::in_home(dir.path());
    let does = |typed: &str| t.command(typed, None);
    assert!(does("").unwrap().contains("is off") && !t.file().exists());
    does("on").unwrap();
    let said = does("add https://a.example tcp://a.example:22 *.b.example 192.0.2.0/24 c.example 192.0.2.7").unwrap();
    assert_eq!(said.matches("may be tested now").count(), 6, "{said}");
    does("except *.pay.b.example mail.b.example").unwrap();
    let shown = does("").unwrap();
    for line in ["- https://a.example:443", "- tcp://a.example:22", "- *.b.example", "- 192.0.2.0/24", "- 192.0.2.7/32", "- https://c.example:443", "And never these:\n- *.pay.b.example\n- mail.b.example"] {
        assert!(shown.contains(line), "{line}: {shown}");
    }
    // A mistake in one of them takes none of them.
    let before = std::fs::read_to_string(t.file()).unwrap();
    for wrong in ["add https://d.example *.com", "add d.example ftp://x", "add", "except https://a.example", "most", "most -1", "most 0", "pace x", "nonsense", "import", "import https://s.example/mcp", "import ftp://s.example list", "import https://me:x@s.example list", "import https://s.example/?key=x list", "import https://s.example a.b", "offers x", "on now", "image"] {
        assert!(does(wrong).is_err(), "{wrong}");
    }
    assert_eq!(std::fs::read_to_string(t.file()).unwrap(), before);
    assert!(does("remove *.b.example c.example").unwrap().matches("is off the list").count() == 2 && does("allow mail.b.example").unwrap().contains("no exception any more"));
    assert!(!does("import https://s.example/mcp list_assets").unwrap().contains("No key") && does("").unwrap().contains("from https://s.example/mcp, by list_assets"));
    assert!(does("import http://s.example/mcp list_assets").unwrap().contains("No key is sent"));
    does("import none").unwrap();
    assert!(!does("").unwrap().contains("s.example"));
    does("most none").unwrap();
    let said = does("pace 20").unwrap();
    assert!(said.contains("most no limit, pace 20"), "{said}");
    does("image my-tools").unwrap();
    let limits = t.limits().unwrap();
    assert_eq!((limits.most, limits.pace, limits.scan, &*limits.image), (None, Some(20), Some(200), "my-tools"));
    assert_eq!(misan_plugin_security::as_goal("test Look at my shop").as_deref(), Some("set Security test: Look at my shop"));
    assert!(misan_plugin_security::as_goal("test ").is_none() && misan_plugin_security::as_goal("testing x").is_none());
}

/// A look in another goal is none in this test, so all that is on the list is looked at anew, and no goal gets its targets from another.
#[tokio::test]
async fn a_security_test_shares_its_map_with_no_other_goal() {
    let h = Home::new(&["http://127.0.0.1:81"]);
    let (goals, other, id) = (h.goals(), h.goal(), h.goal());
    let task = |id| goals.task(id, "user").unwrap().unwrap();
    let thing = |sum: Option<String>| misan_plugin_goals::Pointer { what: "service".into(), name: "http://127.0.0.1:81".into(), sum };
    let fact = misan_plugin_goals::NewNode::new("looked", misan_plugin_goals::Kind::Fact, "It is fine");
    task(other).add(&misan_plugin_goals::NewNode { things: vec![thing(Some("ab".repeat(32)))], ..fact.clone() }).unwrap();
    let shared = h.goal();
    let fact = task(shared).add(&fact).unwrap();
    task(shared).finds(fact, &[misan_plugin_goals::Lead { thing: thing(None), ties: vec![], outside: false }]).unwrap();
    let open = |id| task(id).view().graph().unwrap().leads().iter().filter(|t| t.what == "service").count();
    assert_eq!(open(shared), 0, "goals share looks");
    h.security().begin(&Window::says(Answer::Yes), &goals, id).await.unwrap();
    assert_eq!(open(id), 1, "a test looks for itself");
}
