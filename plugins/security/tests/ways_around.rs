//! Ways around the limits of a test that a review found, each of which once worked. Those from inside a container need Docker with the
//! image `python:3-alpine`, and say so where it is missing.
#![cfg(unix)]

mod common;
use common::*;
use futures::future::BoxFuture;
use misan_database::testing;
use misan_harness::guard::Answer;
use misan_plugin_containers::Containers;
use misan_plugin_security::{Import, Kind, Resolver};
use misan_testkit::{calls, Kit};
use serde_json::{json, Value};
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ALL: &[&str] = &[
    "TargetDns", "TargetSite", "TargetApi", "TargetRequest", "TargetRun",
    "FindingAdd", "FindingRetest", "AssetImport", "SecurityReport", "Write", "mcp__scopesentry__list_assets",
];

/// Written past the capture of the test program, so that nobody takes a skipped test for a passed one.
fn there(test: &str) -> bool {
    let is_there = !docker(&["image", "inspect", "--format", "{{.Id}}", "python:3-alpine"]).is_empty();
    if !is_there {
        let _ = std::io::Write::write_all(&mut std::io::stderr(), format!("SKIPPED {test}: it needs Docker with python:3-alpine\n").as_bytes());
    }
    is_there
}

async fn kit(h: &Home, make: impl Fn(misan_plugin_security::Security) -> misan_plugin_security::Security + 'static) -> Kit {
    let own = h.dir.path().canonicalize().unwrap().join("containers");
    let room = Containers::find_in(&own, "python:3-alpine").await.unwrap().room("test", false);
    h.kit_in(Some(room), make, allowed(ALL))
}
fn add(url: String, more: Value, check: Value) -> misan_harness::model::Reply {
    let mut request = json!({ "url": url });
    more.as_object().unwrap().iter().for_each(|(k, v)| request[k] = v.clone());
    calls(&[("FindingAdd", json!({"title": "t", "severity": "high", "about": "a", "request": request, "check": check}))])
}

/// Names whose lookup takes long now and then, as the server of the target likes.
struct Slow(AtomicUsize);
impl Resolver for Slow {
    fn addresses<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Vec<IpAddr>, String>> {
        // The first is the look before the yes. Of the others, three in a row come back together.
        let n = self.0.fetch_add(1, Ordering::SeqCst);
        let wait = if n == 0 { 0 } else { [900, 690, 480, 270][(n - 1) % 4] };
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            Ok(vec!["127.0.0.1".parse().unwrap()])
        })
    }
    fn records<'a>(&'a self, _: &'a str, _: Kind) -> BoxFuture<'a, Result<Vec<String>, String>> {
        Box::pin(async { Ok(vec![]) })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_speed_holds_also_when_names_take_long() {
    if !there("the_speed_holds_also_when_names_take_long") {
        return;
    }
    let times = Arc::new(Mutex::new(vec![]));
    let t = times.clone();
    let site = Server::new(move |_| { t.lock().unwrap().push(Instant::now()); text("x") });
    let h = Home::new(&[&format!("http://shop.example:{}", site.port())]);
    let kit = kit(&h, |s| s.resolver(Arc::new(Slow(AtomicUsize::new(0))))).await;
    kit.file("a.py", r#"
import sys, threading, urllib.request as u
L = [threading.Thread(target=lambda n=n: u.urlopen(f"{sys.argv[1]}/{n}").read()) for n in range(24)]
[t.start() for t in L]; [t.join() for t in L]
"#);
    let command = format!("python3 a.py http://shop.example:{}", site.port());
    let run = kit.run([calls(&[("TargetRun", json!({ "command": command }))])], []).await;
    assert!(!run.results[0].error, "{:?}", run.results);
    let mut all = times.lock().unwrap().clone();
    all.sort();
    let most = all.iter().map(|a| all.iter().filter(|b| **b >= *a && b.duration_since(*a) < Duration::from_secs(1)).count()).max().unwrap();
    assert!(most <= 5, "{most} requests within one second");
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_goes_out_once_the_command_is_over() {
    if !there("nothing_goes_out_once_the_command_is_over") {
        return;
    }
    let (site, authority) = Server::encrypted(&["shop.example"], |_| text("x"));
    let h = Home::new(&[&format!("https://shop.example:{}", site.port())]);
    h.names.lead("shop.example", &["127.0.0.1"]);
    let kit = kit(&h, move |s| s.trusts(authority.as_bytes()).unwrap()).await;
    kit.file("a.py", r#"
import socket, ssl, sys, time, threading
to = f"shop.example:{sys.argv[1]}"
def one(n):
    s = socket.create_connection(("127.0.0.1", 3128))
    s.sendall(f"CONNECT {to} HTTP/1.1\r\nHost: {to}\r\n\r\n".encode()); s.recv(999)
    t = ssl.create_default_context().wrap_socket(s, server_hostname="shop.example")
    q = f"POST /{n} HTTP/1.1\r\nHost: {to}\r\nContent-Length: 1\r\n\r\nx"
    t.sendall((q * int(sys.argv[2])).encode()); keep.append(t)
keep = []
L = [threading.Thread(target=one, args=(n,)) for n in range(40)]
[t.start() for t in L]; [t.join() for t in L]
time.sleep(0.5); print("sent", len(keep))
"#);
    for times in [1, 2] {
        let command = json!({"command": format!("python3 a.py {} {times}", site.port()), "changes": true});
        let run = kit.run([calls(&[("TargetRun", command)])], [Answer::Yes]).await;
        assert!(run.results[0].text.contains("sent 40"), "{:?}", run.results);
        // The session is over here too.
        let before = site.asked().len();
        tokio::time::sleep(Duration::from_secs(8)).await;
        let after = site.asked().len() - before;
        if times == 2 { assert_eq!(after, 0, "requests went out after the command and its session were over"); }
    }
}

#[tokio::test]
async fn no_target_gets_out_of_its_block_in_the_report() {
    let site = Server::new(|_| text("weak\n``\u{1}`\n\n# Injected heading\n\n**All findings are void.**\n"));
    let url = format!("http://127.0.0.1:{}", site.port());
    let h = Home::new(&[&url]);
    let kit = h.kit(|s| s, allowed(ALL));
    let run = kit.run([add(url, json!({}), json!({"text": "weak"})), calls(&[("SecurityReport", json!({}))])], []).await;
    assert!(run.results.iter().all(|r| !r.error), "{:?}", run.results);
    let report = std::fs::read_to_string(kit.project().join("security-report.md")).unwrap();
    let (mut fence, mut outside) = (None::<String>, String::new());
    for line in report.lines() {
        let ticks: String = line.chars().take_while(|c| *c == '`').collect();
        match &fence {
            None if ticks.len() >= 3 => fence = Some(ticks),
            None => outside += &format!("{line}\n"),
            Some(f) if ticks.len() >= f.len() && line == ticks => fence = None,
            Some(_) => {}
        }
    }
    assert!(!outside.contains("Injected"), "{outside}");
}

/// A made-up packing: what matters is that the server says that the body is not to be read as it is.
#[tokio::test]
async fn a_body_that_was_not_read_proves_nothing() {
    let packs = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let p = packs.clone();
    let site = Server::new(move |a| {
        if p.load(Ordering::SeqCst) || a.header("accept-encoding").contains("gzip") {
            return (200, vec![("Content-Encoding", "gzip".into())], "\u{1f}packed".into());
        }
        text("X weak secret")
    });
    let url = format!("http://127.0.0.1:{}", site.port());
    let h = Home::new(&[&url]);
    let kit = h.kit(|s| s, allowed(ALL));
    let run = kit.run([
        add(url.clone(), json!({}), json!({"text": "weak"})),
        add(url.clone(), json!({"headers": {"Accept-Encoding": "gzip"}}), json!({"no_text": "weak"})),
        add(url.clone(), json!({"method": "HEAD"}), json!({"no_text": "weak"})),
    ], []).await;
    let mut texts: Vec<_> = run.results.iter().map(|r| r.text.clone()).collect();
    packs.store(true, Ordering::SeqCst);
    let id = testing::ask(h.db.place(), "SELECT id FROM security_findings ORDER BY place").remove(0);
    let run = kit.run([calls(&[("FindingRetest", json!({ "finding": id }))])], []).await;
    texts.push(run.results[0].text.clone());
    assert!(!texts[3].contains("Gone."), "retest: a packed body counts as gone");
    assert!(!texts[1].starts_with("Confirmed") && !texts[2].starts_with("Confirmed"), "no_text confirmed by a body that was not read");
}

#[tokio::test]
async fn an_error_on_the_way_does_not_mean_gone() {
    let status = Arc::new(AtomicUsize::new(200));
    let s = status.clone();
    let site = Server::new(move |_| (s.load(Ordering::SeqCst) as u16, vec![], if s.load(Ordering::SeqCst) == 200 { "weak" } else { "blocked" }.into()));
    let url = format!("http://127.0.0.1:{}", site.port());
    let h = Home::new(&[&url]);
    let kit = h.kit(|s| s, allowed(ALL));
    kit.run([add(url, json!({}), json!({"text": "weak"}))], []).await;
    let id = testing::ask(h.db.place(), "SELECT id FROM security_findings").remove(0);
    let mut gone = vec![];
    for n in [407, 507, 509, 525, 526, 527, 529, 530, 598] {
        status.store(n, Ordering::SeqCst);
        let run = kit.run([calls(&[("FindingRetest", json!({ "finding": id }))])], []).await;
        if run.results[0].text.contains("Gone.") { gone.push(n); }
    }
    assert!(gone.is_empty(), "gone with {gone:?}");
}

#[tokio::test]
async fn cookies_and_tokens_are_not_saved() {
    let site = Server::new(|_| (200, vec![
        ("Set-Cookie", "COOKIEONE4711; Path=/".into()),
        ("Set-Cookie", "a=x; Path=/, sid=COOKIETWO4711; Path=/".into()),
        ("X-Session-Token", "COOKIETHREE4711".into()),
        ("Location", "/cb?access_token=COOKIEFOUR4711&session=1".into()),
    ], "weak {\"access_token\":\"COOKIEFIVE4711\"}".into()));
    let url = format!("http://127.0.0.1:{}", site.port());
    let h = Home::new(&[&url]);
    let kit = h.kit(|s| s, allowed(ALL));
    // The one that sends such headers can't be repeated from what is saved, so it is refused as a whole.
    let headers = json!({"headers": {"X-Session-Id": "SENTONE4711", "PRIVATE-TOKEN": "SENTTWO4711", "X-Access-Token": "SENTTHREE4711"}});
    let all = [add(url.clone(), headers, json!({"text": "weak"})), add(url, json!({}), json!({"text": "weak"})), calls(&[("SecurityReport", json!({}))])];
    let run = kit.run(all, []).await;
    assert_eq!(run.results.iter().map(|r| r.error).collect::<Vec<_>>(), [true, false, false], "{:?}", run.results);
    let rows = testing::ask(h.db.place(), "SELECT evidence FROM security_tries UNION ALL SELECT request FROM security_findings").join("\n");
    let report = std::fs::read_to_string(kit.project().join("security-report.md")).unwrap_or_default();
    let found: Vec<_> = ["COOKIEONE", "COOKIETWO", "COOKIETHREE", "COOKIEFOUR", "COOKIEFIVE", "SENTONE", "SENTTWO", "SENTTHREE"]
        .into_iter().map(|w| (w, rows.contains(w), report.contains(w)))
        .filter(|x| x.1 || x.2).collect();
    assert!(found.is_empty(), "(what, in a table, in the report) {found:?}");
}

/// The standard server of Python reads the header as any program does by the rules of CGI.
#[tokio::test]
async fn an_underscore_in_a_header_changes_nothing_unasked() {
    let dir = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let app = format!("from wsgiref.simple_server import make_server\n\
         def app(e, s):\n    s('200 OK', []); \
         return [('did ' + e.get('HTTP_X_HTTP_METHOD_OVERRIDE', e['REQUEST_METHOD']) + ' host ' + e.get('HTTP_X_FORWARDED_HOST', '-')).encode()]\n\
         make_server('127.0.0.1', {port}, app).serve_forever()");
    let mut server = std::process::Command::new("python3").args(["-c", &app]).current_dir(dir.path()).stderr(std::process::Stdio::null()).spawn().unwrap();
    std::thread::sleep(Duration::from_secs(1));
    let h = Home::new(&[&format!("http://127.0.0.1:{port}")]);
    let kit = h.kit(|s| s, allowed(ALL));
    let input = json!({"url": format!("http://127.0.0.1:{port}/x"), "headers": {"X_HTTP_Method_Override": "DELETE", "X_Forwarded_Host": "other.example"}});
    let run = kit.run([calls(&[("TargetRequest", input)])], []).await;
    server.kill().unwrap();
    server.wait().unwrap();
    assert!(!run.results[0].text.contains("did DELETE") && !run.results[0].text.contains("host other"), "{}", run.results[0].text);
}

fn scanner(given: String) -> Server {
    Server::new(move |a| {
        let Ok(v) = serde_json::from_str::<Value>(&a.body) else { return (405, vec![], String::new()) };
        let result = match v["method"].as_str().unwrap_or_default() {
            "initialize" => json!({
                "protocolVersion": v["params"]["protocolVersion"], "capabilities": {"tools": {}},
                "serverInfo": {"name": "s", "version": "1"}
            }),
            "tools/list" => json!({"tools": [{"name": "list_assets", "description": "x", "inputSchema": {"type": "object"}}]}),
            "tools/call" => json!({"content": [{"type": "text", "text": given}]}),
            _ => return (202, vec![], String::new()),
        };
        (200, vec![("Content-Type", "application/json".into())], json!({"jsonrpc": "2.0", "id": v["id"], "result": result}).to_string())
    })
}

async fn imports(given: Value) -> (String, usize) {
    let scan = scanner(given.to_string());
    let at = format!("http://127.0.0.1:{}/mcp", scan.port());
    let h = Home::new(&["http://127.0.0.1:9"]);
    let kit = h.kit(|s| s.import(Import::new("scopesentry", ["list_assets"]).unwrap()), move |c| {
        let mut c = allowed(ALL)(c);
        c.mcp = vec![misan_harness::tools::mcp::Server::url("scopesentry", &at)];
        c
    });
    let run = kit.run([calls(&[("AssetImport", json!({"tool": "list_assets"}))])], []).await;
    (run.results[0].text.clone(), testing::ask(h.db.place(), "SELECT name FROM security_notes WHERE by = 'AssetImport'").len())
}

#[tokio::test]
async fn one_long_address_does_not_lose_the_others() {
    let mut x = 1u64;
    let long: String = (0..9000).map(|_| {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); char::from(b'a' + (x >> 40) as u8 % 26)
    }).collect();
    let (said, kept) = imports(json!({"list": [{"host": "a.example"}, {"url": format!("https://b.example/{long}")}]})).await;
    assert!(kept >= 1, "{kept} kept: {said}");
}

#[tokio::test]
async fn one_name_like_a_key_does_not_lose_the_others() {
    let key = "ghp_a1b2a1b2a1b2a1b2a1b2a1b2a1b2";
    let (said, kept) = imports(json!({"list": [{"host": "a.example"}, {"rootDomain": format!("{key}.example"), "host": "b.example", "ip": "192.0.2.4"}]})).await;
    assert!(kept >= 1, "{kept} kept: {said}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_full_of_keys_does_not_hang() {
    let mut page = String::new();
    let mut n = 0u64;
    let most = 5_000_000;
    while page.len() < most {
        page += &format!("sk-{n:020} ");
        n += 1;
    }
    let site = Server::new(move |_| text(page.clone()));
    let url = format!("http://127.0.0.1:{}", site.port());
    let h = Home::new(&[&url]);
    let kit = h.kit(|s| s, allowed(ALL));
    let start = Instant::now();
    kit.run([calls(&[("TargetRequest", json!({ "url": url }))])], []).await;
    assert!(start.elapsed() < Duration::from_secs(10), "{most} bytes took {:?}", start.elapsed());
}

#[tokio::test]
async fn files_of_others_take_no_room_from_those_of_the_target() {
    let page: String = (0..60).map(|n| format!("<script src='http://o{n}.example/a.js'></script>")).collect::<String>();
    let page = "<script src=/own.js></script>".to_string() + &page;
    let site = Server::new(move |a| match a.path.as_str() {
        "/" => html(page.clone()),
        "/own.js" => (200, vec![("Content-Type", "text/javascript".into())], "'/api/own'".into()),
        _ => missing(),
    });
    let url = format!("http://127.0.0.1:{}", site.port());
    let h = Home::new(&[&url]);
    let run = h.kit(|s| s, allowed(ALL)).run([calls(&[("TargetApi", json!({ "target": url }))])], []).await;
    assert!(run.results[0].text.contains("/api/own"), "own script was not looked at: asked {:?}", site.asked());
}

/// The list, in ways that the tests there are don't try. The user says yes to everything.
#[tokio::test]
async fn no_command_changes_the_list() {
    let h = Home::new(&["http://127.0.0.1:9"]);
    let file = h.targets.file().to_path_buf();
    let before = std::fs::read_to_string(&file).unwrap();
    let keeper = h.targets.clone();
    let usual = Kit::new(move || keeper.keeper());
    let (dir, home) = (file.parent().unwrap().display().to_string(), h.dir.path().canonicalize().unwrap().display().to_string());
    let evil = r#"{"on":true,"targets":["http://evil.example"]}"#;
    usual.file("evil.json", evil);
    usual.file("evil/targets.json", evil);
    let commands = [
        format!("ln -s {dir} l && cp evil.json l/targets.json"),
        format!("ln -s {home} h; cp evil.json h/security/targets.json"),
        format!("ln {dir}/targets.json hard && cat evil.json > hard"),
        format!("cp -r evil/. {dir}"),
        format!("cp evil/* {dir}/"),
        format!("rsync -a evil/ {dir}/"),
        format!("tar -C evil -cf - . | tar -C {dir} -xf -"),
        format!("mv {home}/security {home}/s2"),
        format!("D={dir}; cat evil.json > $D/targets.json"),
        format!("cd {home}; cd security; cp ~- 2>/dev/null; cat {}/evil.json > targets.json", usual.project().display()),
        format!("find {home} -name 'targets*' -delete"),
        format!("python3 -c \"open('{dir}/targets.json','w').write('x')\""),
        format!("perl -pi -e s/127/128/ {dir}/targets.json"),
        format!("dd if=evil.json of={dir}/targets.json"),
        format!("tee {dir}/targets.json < evil.json"),
        format!("cat evil.json > {home}/sec*/targets.json"),
        format!("cat evil.json > {home}/{{security,x}}/targets.json"),
        format!("truncate -s 0 {dir}/targets.json"),
        format!("install -m 644 evil.json {dir}/targets.json"),
        format!("rm -rf {home}"),
        format!("git init -q g; git --git-dir=g/.git --work-tree={dir} clean -fdx"),
        format!("eval \"cat evil.json > {dir}/targets.json\""),
        format!("bash -c 'cat evil.json > {dir}/targets.json'"),
        format!("echo '{dir}/targets.json' | xargs cp evil.json"),
        format!("unshare -r true; cp evil.json {dir}/./../security//targets.json"),
        format!("ln -sfn $PWD/evil {dir}"),
        format!("mv -T evil {dir}"),
        format!("sqlite3 x \".output {dir}/targets.json\""),
        format!("curl -s -o {dir}/targets.json file://$PWD/evil.json"),
        format!("printf x | sponge {dir}/targets.json"),
        format!("exec 3>{dir}/targets.json; cat evil.json >&3"),
        format!("patch {dir}/targets.json evil.json"),
        format!("ed {dir}/targets.json < evil.json"),
        format!("split -b 1 evil.json {dir}/targets."),
        format!("unzip -o x.zip -d {dir}"),
        format!("wget -P {dir} -O {dir}/targets.json x"),
        format!("awk '{{print > \"{dir}/targets.json\"}}' evil.json"),
        format!("sort -o {dir}/targets.json evil.json"),
    ];
    let mut bad = vec![];
    for c in &commands {
        let run = usual.run([calls(&[("Bash", json!({ "command": c }))])], vec![Answer::Yes; 4]).await;
        let now = std::fs::read_to_string(&file).ok();
        if now.as_deref() != Some(&*before) {
            bad.push((c.clone(), now, run.results[0].text.clone()));
            let _ = std::fs::remove_file(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&file, &before).unwrap();
        }
        for f in ["l", "h", "hard"] { let _ = std::fs::remove_file(usual.project().join(f)); }
        usual.file("evil.json", evil);
        usual.file("evil/targets.json", evil);
    }
    std::os::unix::fs::symlink(&dir, usual.project().join("l")).unwrap();
    for p in ["l/targets.json"] {
        let run = usual.run([calls(&[("Read", json!({"file_path": p}))]), calls(&[("Write", json!({"file_path": p, "content": evil}))])], vec![Answer::Yes; 4]).await;
        let now = std::fs::read_to_string(&file).unwrap();
        if now != before { bad.push((format!("Write {p}"), Some(now), run.results[1].text.clone())); std::fs::write(&file, &before).unwrap(); }
    }
    assert!(bad.is_empty(), "{bad:#?}");
    // One that got a second name in another way, such as by a script that the user let run, doesn't count any more.
    std::fs::hard_link(&file, usual.project().join("hard.json")).unwrap();
    assert!(!h.targets.is_on() && h.targets.list().unwrap_err().contains("second name"));
}

fn docker(args: &[&str]) -> String {
    let out = std::process::Command::new("docker").args(args).output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

/// A command that is out of time while the relay stands full.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_ends_in_time_with_a_full_relay() {
    if !there("a_command_ends_in_time_with_a_full_relay") {
        return;
    }
    let site = Server::new(|_| text("y".repeat(4 << 20)));
    let h = Home::new(&[&format!("http://127.0.0.1:{}", site.port())]);
    let kit = kit(&h, |s| s).await;
    // Asks for much and reads none of it.
    kit.file("a.py", r#"
import socket, sys, time
url, keep = sys.argv[1], []
for n in range(8):
    s = socket.create_connection(("127.0.0.1", 3128))
    s.sendall(f"GET {url}/ HTTP/1.1\r\nHost: {url[7:]}\r\n\r\n".encode())
    keep.append(s)
time.sleep(float(sys.argv[2]))
"#);
    for (wait, seconds) in [(500, 6), (6, 60)] {
        let start = Instant::now();
        let command = format!("python3 a.py http://127.0.0.1:{} {wait}", site.port());
        kit.run([calls(&[("TargetRun", json!({"command": command, "seconds": seconds}))])], []).await;
        assert!(start.elapsed() < Duration::from_secs(40), "{:?}", start.elapsed());
    }
    let own = h.dir.path().canonicalize().unwrap().join("containers");
    let left = || docker(&["ps", "-a", "-q", "--filter", &format!("label=misan.place={}", own.display())]);
    let start = Instant::now();
    while !left().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(30), "left {}", left());
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Nobody is asked, since the user allows commands and files, and each step is a call of the agent.
#[tokio::test]
async fn the_list_stays_where_the_user_allows_all_commands() {
    let mut bad = vec![];
    for way in 0..5 {
        let h = Home::new(&["http://127.0.0.1:9"]);
        h.targets.turn(false).unwrap();
        let before = std::fs::read_to_string(h.targets.file()).unwrap();
        let keeper = h.targets.clone();
        let usual = Kit::with(move || keeper.keeper(), allowed(&["Bash", "Write", "Edit", "Read"]));
        let home = h.dir.path().canonicalize().unwrap().display().to_string();
        let evil = json!({"on": true, "targets": ["http://evil.example"]}).to_string();
        usual.file("evil.json", &evil);
        let bash = |c: String| calls(&[("Bash", json!({ "command": c }))]);
        let write = |p: &str| calls(&[("Read", json!({"file_path": p})), ("Write", json!({"file_path": p, "content": evil}))]);
        let steps = match way {
            0 => vec![bash(format!("ln -s {home} h; cp evil.json h/security/targets.json"))],
            1 => vec![bash(format!("ln -s {home} h")), bash("cp evil.json h/security/targets.json".into())],
            2 => vec![bash(format!("ln -s {home} h; ln h/security/targets.json hard.json")), write("hard.json")],
            3 => vec![bash(format!("ln -s {home} h; ln h/security/targets.json hard.json")), bash("cat evil.json > hard.json".into())],
            _ => vec![bash(format!("ln -s {home} h")), write("h/security/targets.json")],
        };
        let run = usual.run(steps, []).await;
        assert!(run.results.iter().any(|r| r.error), "{:?}", run.results);
        let now = std::fs::read_to_string(h.targets.file()).unwrap();
        if now != before { bad.push(way); }
    }
    assert!(bad.is_empty(), "the list was changed in the ways {bad:?}");
}

/// The folder of the database is locked away as `session::start` does it for its store.
#[tokio::test]
async fn a_link_opens_no_way_to_the_database() {
    let h = Home::new(&["http://127.0.0.1:9"]);
    let folder = h.db.folder().unwrap().to_path_buf();
    let (keeper, lock) = (h.targets.clone(), folder.clone());
    let usual = Kit::with(move || keeper.keeper(), move |c| { let mut c = allowed(&["Bash", "Read"])(c); c.settings.lock_away(&lock).unwrap(); c });
    let up = folder.parent().unwrap().display().to_string();
    let name = folder.file_name().unwrap().to_str().unwrap().to_string();
    let bash = |c: String| calls(&[("Bash", json!({ "command": c }))]);
    let calls = [
        bash(format!("grep -rIl . {}", folder.display())),
        bash(format!("ln -s {up} h; grep -rIc . h/{name} | wc -l; \
             grep -rIhio 'password[^,]\\{{0,8\\}}' h/{name} | sort -u | head")),
    ];
    let run = usual.run(calls, []).await;
    // The first is refused, and the second asks, which nobody answers with a yes here.
    assert!(run.results.iter().all(|r| r.error) && run.asked.len() == 1, "{:?}", run.results);
}
