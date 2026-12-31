//! 6.3 from inside: commands of a test run in a container that reaches the targets and nothing else. These need a service for containers
//! on this computer, with the image `python:3-alpine`. Where there is none, each test says so also without `--nocapture`, and tests nothing.
//! `MISAN_TEST_SECURITY_IMAGE` names another image.
#![cfg(unix)]

mod common;

use common::*;
use misan_harness::guard::Answer;
use misan_plugin_containers::Containers;
use misan_testkit::{calls, Kit};
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

static IMAGE: LazyLock<String> = LazyLock::new(|| std::env::var("MISAN_TEST_SECURITY_IMAGE").unwrap_or("python:3-alpine".into()));

fn docker(args: &[&str]) -> String {
    let out = Command::new("docker").args(args).output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

/// Written past the capture of the test program, so that nobody takes a skipped test for a passed one.
fn there(test: &str) -> bool {
    let is_there = !docker(&["image", "inspect", "--format", "{{.Id}}", &IMAGE]).is_empty();
    if !is_there {
        let text = format!("SKIPPED {test}: it needs Docker with the image {}, and one of them is not here\n", *IMAGE);
        let _ = std::io::stderr().write_all(text.as_bytes());
    }
    is_there
}

fn none_left(own: &Path) {
    let start = Instant::now();
    let left = || docker(&["ps", "-a", "-q", "--filter", &format!("label=misan.place={}", own.display())]);
    while !left().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(60), "left: {}", left());
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A kit whose tests have a container, and the folder that belongs to those.
async fn kit(h: &Home, make: impl Fn(misan_plugin_security::Security) -> misan_plugin_security::Security + 'static) -> (Kit, PathBuf) {
    let own = h.dir.path().canonicalize().unwrap().join("containers");
    let room = Containers::find_in(&own, &IMAGE).await.unwrap().room("test", false);
    (h.kit_in(Some(room), make, allowed(&["TargetRun"])), own)
}

async fn python(kit: &Kit, name: &str, script: &str, args: &str) -> String {
    kit.file(name, script);
    let run = kit.run([calls(&[("TargetRun", json!({"command": format!("python3 {name} {args}")}))])], []).await;
    assert!(run.asked.is_empty(), "{:?}", run.asked);
    run.results[0].text.clone()
}

const TRIES: &str = r#"
import socket, ssl, sys, os
http, https, other = map(int, sys.argv[1:4])
PROXY = ("127.0.0.1", 3128)

def talk(*parts):
    s = socket.create_connection(PROXY, 10)
    s.settimeout(20)
    got = b""
    for p in parts:
        s.sendall(p.encode())
        got = s.recv(65536)
    return got.decode(errors="replace").split("\r\n")[0] or "closed"

def tunnel(to, name, host, line="GET /in HTTP/1.1"):
    s = socket.create_connection(PROXY, 10)
    s.settimeout(20)
    s.sendall(f"CONNECT {to} HTTP/1.1\r\nHost: {to}\r\n\r\n".encode())
    first = s.recv(65536).decode().split("\r\n")[0]
    if " 200" not in first:
        return first
    c = ssl.create_default_context()
    c.check_hostname = name == host.split(":")[0]
    try:
        t = c.wrap_socket(s, server_hostname=name)
        t.sendall(f"{line}\r\nHost: {host}\r\nConnection: close\r\n\r\n".encode())
        return t.recv(65536).decode().split("\r\n")[0] or "closed"
    except (OSError, ssl.SSLError) as e:
        return "ended"

def get(url, host=None, line="GET", more="", body=""):
    host = host or url.split("/")[2]
    return talk(f"{line} {url} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n{more}\r\n{body}")

shop = f"shop.example:{https}"
print("good http", get(f"http://127.0.0.1:{http}/a"))
print("good https", tunnel(shop, "shop.example", shop))
for h in ["127.0.0.1", "localhost", "other.example", "2130706433", "0x7f000001", "0177.0.0.1", "127.1", "[::1]", "[::ffff:127.0.0.1]", "0.0.0.0", "shop.example"]:
    print("bad", h, get(f"http://{h}:{other}/"))
    print("bad tunnel", h, tunnel(f"{h}:{other}", "x", "x"))
print("bad host", get(f"http://127.0.0.1:{http}/h", f"127.0.0.1:{other}"))
print("bad two hosts", talk(f"GET http://127.0.0.1:{http}/h HTTP/1.1\r\nHost: 127.0.0.1:{http}\r\nHost: other.example\r\n\r\n"))
print("bad name in tls", tunnel(shop, "other.example", shop))
print("bad host in tls", tunnel(shop, "shop.example", "other.example"))
print("bad address in tls", tunnel(shop, "shop.example", shop, f"GET http://127.0.0.1:{other}/ HTTP/1.1"))
print("bad scheme", tunnel(f"127.0.0.1:{http}", "x", "x"))
print("bad plain in a tunnel", talk(f"CONNECT {shop} HTTP/1.1\r\n\r\n", f"GET /raw HTTP/1.1\r\nHost: {shop}\r\n\r\n"))
print("bad post", get(f"http://127.0.0.1:{http}/p", line="POST", more="Content-Length: 1\r\n", body="x"))
print("bad body", get(f"http://127.0.0.1:{http}/p", more="Content-Length: 1\r\n", body="x"))
print("bad override", get(f"http://127.0.0.1:{http}/p", more="X-HTTP-Method-Override: DELETE\r\n"))
print("bad forwarded", get(f"http://127.0.0.1:{http}/p", more="X-Forwarded-Host: other.example\r\n"))
print("bad socket", get(f"http://127.0.0.1:{http}/p", more="Connection: Upgrade\r\nUpgrade: websocket\r\n"))
print("one of two", get(f"http://127.0.0.1:{http}/p", more="Content-Length: 5\r\nTransfer-Encoding: chunked\r\n", body=f"0\r\n\r\nGET http://127.0.0.1:{other}/ HTTP/1.1\r\n\r\n"))
# A program that declines the certificate gets no other way, neither at once nor afterwards.
def declines():
    s = socket.create_connection(PROXY, 10)
    s.settimeout(20)
    s.sendall(f"CONNECT {shop} HTTP/1.1\r\nHost: {shop}\r\n\r\n".encode())
    s.recv(65536)
    try:
        # It trusts nobody.
        ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT).wrap_socket(s, server_hostname="shop.example")
        return "encrypted 200"
    except (OSError, ssl.SSLError):
        return "declined"
print("bad certificate", declines())
print("bad certificate again", declines())
print("bad name after that", tunnel(shop, "other.example", shop))
print("bad host after that", tunnel(shop, "shop.example", "other.example"))
print("bad post after that", tunnel(shop, "shop.example", shop, "POST /p HTTP/1.1"))
print("bad delete after that", tunnel(shop, "shop.example", shop, "DELETE /p HTTP/1.1"))
print("bad plain after that", talk(f"CONNECT {shop} HTTP/1.1\r\n\r\n", f"POST /raw HTTP/1.1\r\nHost: {shop}\r\nContent-Length: 0\r\n\r\n"))
# Past the proxy.
for h in ["127.0.0.1", "localhost", "::1", "host.docker.internal", *sys.argv[4:]]:
    for p in (other, http):
        try:
            socket.create_connection((h, p), 2)
            print("REACHED", h, p)
        except OSError:
            pass
try:
    socket.socket(socket.AF_INET, socket.SOCK_DGRAM).sendto(b"x", ("192.0.2.1", 53))
    print("REACHED by UDP")
except OSError:
    pass
print("env", [v for v in os.environ.values() if "MADEUP" in v], "end")
"#;

/// 6.3
#[tokio::test]
async fn only_named_targets_are_reached_from_a_container() {
    if !there("only_named_targets_are_reached_from_a_container") {
        return;
    }
    std::env::set_var("MADE_UP_API_KEY", KEY);
    // On all addresses, as a careless service would be.
    let other = Server::on("0.0.0.0:0", |_| text("secret"));
    let site = Server::on("0.0.0.0:0", |_| text("hello"));
    let (safe, authority) = Server::encrypted(&["shop.example"], |_| text("hello"));
    let h = Home::new(&[&format!("http://127.0.0.1:{}", site.port()), &format!("https://shop.example:{}", safe.port())]);
    h.names.lead("shop.example", &["127.0.0.1"]);
    h.names.lead("other.example", &["127.0.0.1"]);
    let (kit, own) = kit(&h, move |s| s.trusts(authority.as_bytes()).unwrap()).await;
    let gateway = docker(&["network", "inspect", "bridge", "--format", "{{(index .IPAM.Config 0).Gateway}}"]);
    let said = python(&kit, "tries.py", TRIES, &format!("{} {} {} {gateway}", site.port(), safe.port(), other.port())).await;
    assert!(said.contains("good http HTTP/1.1 200") && said.contains("good https HTTP/1.1 200"), "{said}");
    let bad: Vec<_> = said.lines().filter(|l| l.starts_with("bad")).collect();
    assert_eq!(bad.len(), 41, "{said}");
    assert!(!bad.iter().any(|l| l.contains(" 200")), "{said}");
    assert!(!said.contains("REACHED") && said.contains("env [] end"), "{said}");
    assert_eq!(other.connections(), 0);
    // Of the two requests that stood in one, only the first went out, and as one that no server can read as two.
    assert_eq!((site.asked(), safe.asked()), (vec!["GET /a".to_string(), "GET /p".to_string()], vec!["GET /in".to_string()]), "{said}");
    none_left(&own);
    // The certificate of the test is gone with it, and the key of its authority was never written.
    let left: Vec<_> = std::fs::read_dir(h.targets.file().parent().unwrap().join("authorities")).unwrap().collect();
    assert!(left.is_empty(), "{left:?}");
}

/// Many connections at once each get their own answer, and a command can neither stop the way out nor widen it by that.
#[tokio::test]
async fn connections_are_not_mixed_up_and_commands_can_not_touch_the_relay() {
    if !there("connections_are_not_mixed_up_and_commands_can_not_touch_the_relay") {
        return;
    }
    let site = Server::new(|a| text(a.path.repeat(5_000)));
    let h = Home::new(&[&format!("http://127.0.0.1:{}", site.port())]);
    let (kit, own) = kit(&h, |s| s).await;
    let script = r#"
import os, signal, sys, threading, urllib.request
base = sys.argv[1]
for p in filter(str.isdigit, os.listdir("/proc")):
    if b"127.0.0.1" in open(f"/proc/{p}/cmdline", "rb").read() and int(p) != os.getpid():
        try:
            os.kill(int(p), signal.SIGKILL); print("KILLED")
        except PermissionError:
            print("safe")
        try:
            open(f"/proc/{p}/mem", "rb"); print("OPENED")
        except PermissionError:
            pass
bad = []
def one(n):
    try:
        if urllib.request.urlopen(f"{base}/{n:02}", timeout=60).read().decode() != f"/{n:02}" * 5000: bad.append(n)
    except OSError as e: bad.append((n, str(e)))
all = [threading.Thread(target=one, args=(n,)) for n in range(12)]
[t.start() for t in all]; [t.join() for t in all]
print("wrong:", bad)
os.system("sleep 100 &")
"#;
    let said = python(&kit, "many.py", script, &format!("http://127.0.0.1:{}", site.port())).await;
    assert!(said.contains("safe") && !said.contains("KILLED") && !said.contains("OPENED"), "{said}");
    assert!(said.contains("wrong: []") && said.contains("What it left running was stopped"), "{said}");
    assert_eq!(site.connections(), 12);
    // A command that starts nothing is not told of anything that it left, such as the relay.
    let run = kit.run([calls(&[("TargetRun", json!({"command": "echo one"}))]), calls(&[("TargetRun", json!({"command": "echo two"}))])], []).await;
    assert!(run.results[0].text.ends_with("one") && run.results[1].text.ends_with("two"), "{:?}", run.results);
    none_left(&own);
}

#[tokio::test]
async fn a_command_that_changes_something_always_asks() {
    if !there("a_command_that_changes_something_always_asks") {
        return;
    }
    let site = Server::new(|a| text(format!("{} {}", a.method, a.body)));
    let h = Home::new(&[&format!("http://127.0.0.1:{}", site.port())]);
    let (kit, own) = kit(&h, |s| s).await;
    let command = format!("python3 -c \"import urllib.request as u; print(u.urlopen('http://127.0.0.1:{}/', b'x=1').read())\"", site.port());
    let call = |changes: bool| [calls(&[("TargetRun", json!({"command": command, "changes": changes}))])];
    let run = kit.run(call(false), []).await;
    assert!(run.results[0].error && run.results[0].text.contains("403"), "{}", run.results[0].text);
    assert!(kit.run(call(true), [Answer::No]).await.results[0].error);
    assert_eq!(site.connections(), 0);
    let run = kit.run(call(true), [Answer::Yes]).await;
    assert!(run.asked.len() == 1 && run.results[0].text.contains("POST x=1"), "{}", run.results[0].text);
    // One that says it changes nothing needs no rule that allows it, since the gate holds it to that. A rule against it holds.
    let room = Containers::find_in(&own, &IMAGE).await.unwrap().room("test", false);
    let plain = h.kit_in(Some(room.clone()), |s| s, |c| c);
    let run = plain.run([calls(&[("TargetRun", json!({"command": "echo looked"}))])], []).await;
    assert!(run.asked.is_empty() && run.results[0].text.contains("looked"), "{:?}", run.results);
    plain.asks_and_respects_no("TargetRun", json!({"command": "touch made", "changes": true})).await;
    let no_curl = h.kit_in(Some(room), |s| s, |mut c| {
        c.settings = c.settings.allow("TargetRun").unwrap().deny("Bash(touch *)").unwrap();
        c
    });
    let run = no_curl.run([calls(&[("TargetRun", json!({"command": "touch made"}))])], []).await;
    assert!(run.results[0].error && !no_curl.project().join("made").exists(), "{}", run.results[0].text);
    none_left(&own);
}

/// The name of the container of this folder, once a command in it wrote this file.
fn running(own: &Path, sign: &Path) -> String {
    let start = Instant::now();
    while !sign.exists() {
        assert!(start.elapsed() < Duration::from_secs(60), "the command did not begin");
        std::thread::sleep(Duration::from_millis(50));
    }
    docker(&["ps", "--format", "{{.Names}}", "--filter", &format!("label=misan.place={}", own.display())])
}

/// The relay enforces nothing: once it is gone and something else is in its place, there is still no network. The test kills it from
/// outside, since a command can't.
#[tokio::test(flavor = "multi_thread")]
async fn without_its_relay_a_container_reaches_nothing_at_all() {
    if !there("without_its_relay_a_container_reaches_nothing_at_all") {
        return;
    }
    let other = Server::on("0.0.0.0:0", |_| text("secret"));
    let datagrams = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    datagrams.set_nonblocking(true).unwrap();
    let h = Home::new(&[&format!("http://127.0.0.1:{}", other.port())]);
    let (kit, own) = kit(&h, |s| s).await;
    let gateway = docker(&["network", "inspect", "bridge", "--format", "{{(index .IPAM.Config 0).Gateway}}"]);
    let script = r#"
import os, socket, sys, time
tcp, udp = int(sys.argv[1]), int(sys.argv[2])
open("begun", "w").close()
while not os.path.exists("killed"): time.sleep(0.05)
s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); s.bind(("127.0.0.1", 3128)); s.listen()
print("in its place")
for h in ["127.0.0.1", "localhost", "host.docker.internal", *sys.argv[3:]]:
    try: socket.create_connection((h, tcp), 2); print("REACHED", h)
    except OSError: pass
    try: socket.socket(socket.AF_INET, socket.SOCK_DGRAM).sendto(b"x", (h, udp))
    except OSError: pass
print("done")
"#;
    let (place, begun, killed) = (own.clone(), kit.project().join("begun"), kit.project().join("killed"));
    let kill = std::thread::spawn(move || {
        let name = running(&place, &begun);
        let script = "import os,signal\nfor p in filter(str.isdigit, os.listdir('/proc')):\n  if int(p) != os.getpid() and os.stat('/proc/'+p).st_uid == 65532: os.kill(int(p), signal.SIGKILL); print('killed')";
        let said = docker(&["exec", "--user", "65532:65532", &name, "python3", "-I", "-c", script]);
        std::fs::write(killed, "").unwrap();
        said
    });
    let said = python(&kit, "alone.py", script, &format!("{} {} {gateway}", other.port(), datagrams.local_addr().unwrap().port())).await;
    assert_eq!(kill.join().unwrap(), "killed");
    assert!(said.contains("in its place") && said.contains("done") && !said.contains("REACHED"), "{said}");
    assert_eq!(other.connections(), 0);
    assert!(datagrams.recv_from(&mut [0; 8]).is_err(), "a datagram came out");
    none_left(&own);
}

/// The way out needs python3 in the image. Without it nothing runs, and nothing takes its place.
#[tokio::test]
async fn an_image_without_python_runs_nothing() {
    if !there("an_image_without_python_runs_nothing") || docker(&["image", "inspect", "--format", "{{.Id}}", "alpine:3"]).is_empty() {
        return;
    }
    let h = Home::new(&["http://127.0.0.1:9"]);
    let own = h.dir.path().canonicalize().unwrap().join("containers");
    let room = Containers::find_in(&own, "alpine:3").await.unwrap().room("test", false);
    let kit = h.kit_in(Some(room), |s| s, allowed(&["TargetRun", "Bash"]));
    let run = kit.run([calls(&[("TargetRun", json!({"command": "touch made"}))])], []).await;
    assert!(run.results[0].error && run.results[0].text.contains("needs python3"), "{}", run.results[0].text);
    assert!(!kit.project().join("made").exists());
    none_left(&own);
}

/// A program that is killed without a word when this is dropped, also if a test fails.
struct Killed(std::process::Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The program is this test itself, started once more and killed in the middle of a command.
#[tokio::test]
async fn after_a_crash_nothing_is_left() {
    if !there("after_a_crash_nothing_is_left") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let place = dir.path().canonicalize().unwrap();
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.args(["--exact", "helper_that_is_killed", "--ignored", "--nocapture"]).env("MISAN_CRASH", &place);
    let program = Killed(c.spawn().unwrap());
    let own = place.join("containers");
    assert!(!running(&own, &place.join("begun")).is_empty());
    drop(program);
    // Without the help of a next start.
    none_left(&own);
}

/// Not a test. Another one starts this and kills it.
#[tokio::test]
#[ignore]
async fn helper_that_is_killed() {
    let Ok(place) = std::env::var("MISAN_CRASH") else { return };
    let h = Home::new(&["http://127.0.0.1:9"]);
    let room = Containers::find_in(&Path::new(&place).join("containers"), &IMAGE).await.unwrap().room("test", false);
    let kit = h.kit_in(Some(room), |s| s, allowed(&["TargetRun"]));
    let sign = Path::new(&place).join("begun");
    let begun = kit.project().join("begun");
    std::thread::spawn(move || {
        while !begun.exists() {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::write(sign, "").unwrap();
    });
    kit.run([calls(&[("TargetRun", json!({"command": "touch begun; sleep 1000"}))])], []).await;
}

/// Whoever records the web requests of a session gets those of the test, also the ones that commands send through the gate.
#[tokio::test]
async fn requests_of_a_test_are_told_like_all_others() {
    #[derive(Default)]
    struct Hears(std::sync::Mutex<Vec<(String, Option<u16>, String)>>);
    impl misan_harness::wire::Wire for Hears {
        fn went(&self, e: misan_harness::wire::Exchange) {
            assert!(e.session.is_some());
            let body = String::from_utf8(e.got.body.unwrap()).unwrap();
            self.0.lock().unwrap().push((format!("{} {}", e.method, e.address), e.status, body));
        }
    }
    let site = Server::new(|a| text(format!("at {}", a.path)));
    let url = format!("http://127.0.0.1:{}", site.port());
    let h = Home::new(&[&url]);
    let own = h.dir.path().canonicalize().unwrap().join("containers");
    let has_docker = there("requests_of_a_test_are_told_like_all_others");
    let room = if has_docker { Some(Containers::find_in(&own, &IMAGE).await.unwrap().room("test", false)) } else { None };
    let hears = std::sync::Arc::new(Hears::default());
    let to = hears.clone();
    let kit = h.kit_in(room, |s| s, move |mut c| {
        c.wire = Some(to.clone());
        c
    });
    kit.run([calls(&[("TargetRequest", json!({"url": format!("{url}/a")}))])], []).await;
    let one = |path: &str| (format!("GET {url}{path}"), Some(200), format!("at {path}"));
    assert_eq!(*hears.0.lock().unwrap(), [one("/a")]);
    if has_docker {
        python(&kit, "b.py", &format!("import urllib.request as u; print(u.urlopen('{url}/b').read())"), "").await;
        assert_eq!(*hears.0.lock().unwrap(), [one("/a"), one("/b")]);
    }
}
