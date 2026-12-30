//! What an independent attack on the recording found, and what must stay repaired.

mod common;

use base64::prelude::{Engine, BASE64_STANDARD};
use common::*;
use futures::future::BoxFuture;
use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use misan_database::{testing, Database};
use misan_harness::guard::Answer;
use misan_harness::wire::{Exchange, Half, Part};
use misan_plugin_traffic::clean::{Body, Clean, Cleaner};
use misan_plugin_traffic::proxy::{pem, Gate, News, Outcome, Passed, To, Wanted};
use misan_plugin_traffic::{Limits, Store, Traffic};
use misan_testkit::{calls, Kit};
use serde_json::json;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

const S: &str = "Hunter2-Zebra_99";

struct Only(SocketAddr, Duration);
impl Gate for Only {
    fn may<'a>(&'a self, w: &'a Wanted) -> BoxFuture<'a, Result<To, String>> {
        let yes = w.host == "shop.example" && w.method != "DELETE" && w.names.is_empty();
        Box::pin(async move {
            tokio::time::sleep(self.1).await;
            if yes { Ok(To::At(vec![self.0])) } else { Err("not on the list".into()) }
        })
    }
}

#[test]
fn a_request_in_a_plain_tunnel_is_asked_about() {
    let shop = Server::plain(hello);
    let way = Way::new(&[], |o| o.gate = Some(Arc::new(Only(shop.at, Duration::ZERO))));
    way.curl(&["-p", "-X", "DELETE", "-H", "Host: x.example", "http://shop.example/a"]);
    assert_eq!(shop.heard(), Vec::<String>::new());
}

#[test]
fn a_program_can_not_turn_the_gate_off_by_refusing_our_certificate() {
    let a = Authority::new();
    let shop = Server::tls(a.server("shop.example", 2090), hello);
    let way = Way::new(&[&a], |o| o.gate = Some(Arc::new(Only(shop.at, Duration::ZERO))));
    let mut real = tempfile::NamedTempFile::new().unwrap();
    real.write_all(pem(&a.root).as_bytes()).unwrap();
    for _ in 0..2 {
        curl(&way.proxy.address(), real.path().to_str().unwrap(), &["-X", "DELETE", "-H", "Host: x.example", "https://shop.example/a"]);
        std::thread::sleep(Duration::from_millis(300));
    }
    assert_eq!(shop.heard(), Vec::<String>::new());
}

#[test]
fn an_odd_host_header_is_told_to_the_gate() {
    let shop = Server::plain(hello);
    let way = Way::new(&[], |o| o.gate = Some(Arc::new(Only(shop.at, Duration::ZERO))));
    // More than one of them, too.
    let mut s = by_hand(&way.proxy, "GET http://shop.example/ HTTP/1.1\r\nHost: shop.example\r\nHost: x.example\r\n\r\n");
    assert!(head(&mut s).starts_with("HTTP/1.1 4"));
    for h in ["x.example@shop.example", "shop.example/.x.example", "shop.example?x.example", "shop.example#x.example", "shop.example\\x.example"] {
        let mut s = by_hand(&way.proxy, &format!("GET http://shop.example/ HTTP/1.1\r\nHost: {h}\r\n\r\n"));
        assert!(head(&mut s).starts_with("HTTP/1.1 4"), "{h}: {:?}", shop.heard());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_model_never_sees_the_password_of_the_proxy() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&Database::open(testing::place(&dir.path().join("traffic"))).unwrap(), &dir.path().join("traffic")).unwrap();
    let t = Traffic::new(&store).unwrap().beside_proxy(false);
    let kit = Kit::new(move || Arc::new(t.clone()));
    let s = Server::plain(hello);
    let command = format!("printenv http_proxy > p.txt; curl -v http://127.0.0.1:{}/ 2>&1", s.port());
    let run = kit.run([calls(&[("Bash", json!({"command": command}))])], [Answer::Yes]).await;
    let real = std::fs::read_to_string(kit.project().join("p.txt")).unwrap();
    let key = BASE64_STANDARD.encode(real.trim().trim_start_matches("http://").split('@').next().unwrap());
    assert!(!run.results[0].text.contains(&key), "{}", run.results[0].text);
}

fn half(headers: &[(&str, &str)], body: &str) -> Half {
    let mut h = HeaderMap::new();
    headers.iter().for_each(|(n, v)| { h.append(n.parse::<HeaderName>().unwrap(), HeaderValue::from_str(v).unwrap()); });
    Half { headers: h, body: Some(body.into()), size: body.len() as u64, whole: true }
}

fn clean(address: &str, sent: Half, got: Half) -> Clean {
    let p = Passed { at: SystemTime::now(), took: Duration::ZERO, method: "POST".into(), address: address.into(), status: Some(200), outcome: Outcome::Read, sent, got };
    let settings = misan_harness::settings::Settings::new(&std::env::temp_dir()).unwrap();
    Cleaner::default().clean(p, &|t| settings.for_saving(&t))
}

#[test]
fn these_secrets_go_too() {
    let long = "x ".repeat(600);
    let after = [format!("<pre>Authorization: Bearer SECRET Accept: x {long}</pre>"), format!("var d=\"curl -H 'Authorization: Bearer SECRET' x\";var a={}", "1+".repeat(600))];
    let mut left = vec![];
    for t in [
        "user=me&password=correct SECRET staple&x=1", "user=me&password=ab\"SECRET&x=1", "user=me&password=ab'SECRET&x=1", "user=me&password=ab<SECRET&x=1",
        "x authorization=Bearer SECRET", &after[0], &after[1],
        "grant_type=authorization_code&code=SECRET&client_id=x", r#"{"grant_type":"authorization_code","code":"SECRET"}"#, "grant_type=authorization_code&code_verifier=SECRET",
        r#"{"device_code":"SECRET","interval":5}"#, "grant_type=x&device_code=SECRET", r#"<a href="https://a.example/cb?code=SECRET&state=1">go</a>"#, r#"{"redirect":"/cb?code=SECRET&state=1"}"#,
        "action=resetpass&pass1=SECRET&pass2=SECRET", "newpwd=SECRET&a=1", "userpass=SECRET&a=1", "authkey=SECRET&a=1", "accesskey=SECRET&a=1", "privatekey=SECRET&a=1", "apikey1=SECRET", r#"{"accessToken2":"SECRET"}"#,
        "passwort=SECRET&a=1", "kennwort=SECRET&a=1", "ticket=SECRET&service=x", r#"{"recovery_codes":["SECRET"]}"#, r#"{"sessions":["SECRET"]}"#, r#"{"tokens":{"SECRET":{"user":"me"}}}"#,
        r#"<input type="hidden" value="SECRET" name="csrf_token">"#, r#"<meta content="SECRET" name="csrf-token">"#, r#"<INPUT NAME="password" VALUE="SECRET">"#, r#"<textarea name="api_key">SECRET</textarea>"#, r#"<add key="ApiKey" value="SECRET"/>"#,
        "<member><name>password</name><value><string>SECRET</string></value></member>", "<my-ns:Password>SECRET</my-ns:Password>",
        "\r\n--b1\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nSECRET\r\n--b1--\r\n", "Preamble\r\n--b1\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nSECRET\r\n--b1--\r\n",
        "env:\n  - name: DB_PASSWORD\n    value: SECRET\n", "machine a.example login me password SECRET\n", "ALTER USER me WITH PASSWORD 'SECRET';",
        r#"xhr.setRequestHeader("X-Api-Key", "SECRET");"#, "{'password': b'SECRET'}", "$c['password'] = 'SECRET';", "PASSWORD='ab''SECRET'", "password = 'ab''SECRET'", r#"{"type":"password","value":"SECRET"}"#,
        "DATABASE_URL=postgres://app:x/SECRET@db.example/x",
        r#"{"type":"api_key","key":"SECRET"}"#, r#"{"id":"key_123","name":"prod key","key":"SECRET"}"#, r#"{"key":"SECRET","label":"My API key"}"#, "if (password === \"SECRET\")",
        "**Password**: SECRET", "setPassword(\"SECRET\")", "token\\u003dSECRET", "token&#61;SECRET", r#"{"name":"password","default":"SECRET"}"#, r#"{"code":"SECRET","redirect_uri":"x"}"#,
        "abc<password>SECRET</password>", "<OFX><SONRQ><USERID>me<USERPASS>SECRET<LANGUAGE>ENG</SONRQ></OFX>", "&lt;x> <password>SECRET", r#"<code id="access-token">SECRET</code>"#,
        r#"<property id="apiKey"><value>SECRET</value></property>"#, r#"<param id="password" value="SECRET"/>"#, "<label>API key</label><span>SECRET</span>", "<tr><td><b>Password</b></td><td>SECRET</td></tr>",
        "<li><b>Password</b> SECRET</li>", r#"f({"tokens":["a]b","SECRET"]})"#,
    ] {
        let Body::Text(c) = clean("https://a.example/", half(&[], &t.replace("SECRET", S)), Half::default()).sent.body else { panic!("{t}") };
        if c.contains(S) { left.push(t.chars().take(110).collect::<String>()) }
    }
    for (n, v) in [("location", "/cb?code=SECRET&state=1"), ("refresh", "0; url=https://a.example/cb?code=SECRET"), ("authentication", "SECRET"), ("x-authentication", "SECRET"), ("x-authkey", "SECRET"), ("x-foo", "Token SECRET"), ("x-foo", "ApiKey SECRET")] {
        if format!("{:?}", clean("https://a.example/", Half::default(), half(&[(n, &v.replace("SECRET", S))], "")).got.headers).contains(S) { left.push(format!("{n}: {v}")) }
    }
    for a in ["https://a.example/?next=%2Fcb%3Fcode%3DSECRET", "https://a.example/cb#/cb?code=SECRET", "https://a.example/cb?Code=SECRET", "https://a.example/reset-password/SECRET"] {
        if clean(&a.replace("SECRET", S), Half::default(), Half::default()).address.contains(S) { left.push(a.into()) }
    }
    // A key as the name for Basic, as GitHub and Stripe take it, that the server repeats.
    let basic = format!("Basic {}", BASE64_STANDARD.encode(format!("{S}:x-oauth-basic")));
    if format!("{:?}", clean("https://a.example/", half(&[("authorization", &basic)], ""), half(&[], &format!("{{\"login\":\"{S}\"}}"))).got.body).contains(S) { left.push("key as name for Basic".into()) }
    assert!(left.is_empty(), "{} are left:\n{}", left.len(), left.join("\n"));
}

#[test]
fn cleaning_takes_no_longer_than_the_text_is() {
    let settings = misan_harness::settings::Settings::new(&std::env::temp_dir()).unwrap();
    for (name, piece) in [("key", "key "), ("tag", "<key/>"), ("block", "PRIVATE KEY-----"), ("open tag", "<a "), ("brace", "token={"), ("escaped", "%3Dkey"), ("quote", "<input name=password a=\""), ("code", "code=1&"), ("close", "</"), ("comment", "<!-- a<b -->"), ("open comment", "<!--"), ("escaped tag", "&lt;/key&gt;"), ("open field", "<input "), ("open quote", "<input a=\"b"), ("same", "<key><a>")] {
        let form = &[("content-type", "application/x-www-form-urlencoded")][..];
        let time = |n: usize| {
            let (p, start) = (half(if name == "code" { form } else { &[] }, &(piece.repeat(n / piece.len()) + ">")), Instant::now());
            Cleaner::default().clean(Passed { at: SystemTime::now(), took: Duration::ZERO, method: "GET".into(), address: "https://a.example/".into(), status: None, outcome: Outcome::Read, sent: p, got: Half::default() }, &|t| settings.for_saving(&t));
            start.elapsed()
        };
        // This one takes long enough only with more of it.
        let size = if name == "code" { 100_000 } else { 30_000 };
        let (one, four) = (time(size), time(4 * size));
        assert!(four < one * 8, "{name}: {one:?} for {size} bytes, {four:?} for four times as many");
    }
}

#[test]
fn a_server_that_hangs_up_is_connected_to_a_few_times_at_most() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let (port, n) = (l.local_addr().unwrap().port(), Arc::new(AtomicUsize::new(0)));
    let m = n.clone();
    std::thread::spawn(move || l.incoming().for_each(|s| { m.fetch_add(1, Ordering::SeqCst); drop(s) }));
    let way = Way::new(&[], |_| {});
    (0..10).for_each(|_| drop(way.curl(&[&format!("http://127.0.0.1:{port}/")])));
    assert!(n.load(Ordering::SeqCst) <= 20, "{} connections for 10 requests", n.load(Ordering::SeqCst));
}

#[test]
fn what_never_went_out_is_not_called_read() {
    let shop = Server::plain(hello);
    let way = Way::new(&[], |o| o.gate = Some(Arc::new(Only(shop.at, Duration::from_secs(2)))));
    way.curl(&["--max-time", "0.5", "-d", "buy=1", "http://shop.example/"]);
    let p = way.heard.all(1).remove(0);
    assert_eq!(shop.connections(), 0);
    assert_ne!(p.outcome, Outcome::Read);
}

#[test]
fn a_program_gets_the_same_through_the_proxy() {
    let server = Server::plain(|r| {
        let r = text(r);
        let many: String = (0..120).map(|n| format!("X-{n}: a\r\n")).collect();
        match r.split(' ').nth(1).unwrap_or_default() {
            "/many" => answer("text/plain", &many, b"ok"),
            "/fold" => answer("text/plain", "X-A: a\r\n b\r\n", b"ok"),
            "/space" => answer("text/plain", "X-A : a\r\n", b"ok"),
            _ => answer("text/plain", "", if r.contains("{\"query\":1}") { b"it came" } else { b"ok" }),
        }
    });
    let way = Way::new(&[], |_| {});
    let base = format!("http://127.0.0.1:{}", server.port());
    let mut wrong = vec![];
    for (args, path, expected) in [
        (&["-X", "GET", "-H", "Transfer-Encoding: chunked", "-d", "{\"query\":1}"][..], "/search", "it came"),
        (&[], "/many", "ok"), (&[], "/fold", "ok"), (&[], "/space", "ok"),
    ] {
        let done = way.curl(&[args, &[&format!("{base}{path}")]].concat());
        if text(&done.stdout) != expected { wrong.push(format!("{path}: {:?} {}", text(&done.stdout), text(&done.stderr).trim())) }
    }
    let date = text(&way.curl(&["-i", &base]).stdout).to_lowercase().contains("date:");
    if date { wrong.push("there is a Date that the server did not send".into()) }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_server_that_only_speaks_http2_passes_unread() {
    let a = Authority::new();
    let mut c = (*a.server("localhost", 2090)).clone();
    c.alpn_protocols = vec![b"h2".to_vec()];
    let server = Server::tls(Arc::new(c), hello);
    let way = Way::new(&[&a], |_| {});
    for _ in 0..3 {
        way.curl(&["--http2", &format!("https://localhost:{}/", server.port())]);
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(way.heard.news().len(), 1, "{:?}", way.heard.news());
    assert!(server.connections() > 1 && way.heard.passed.lock().unwrap().iter().skip(1).all(|p| matches!(p.outcome, Outcome::Unreadable(_))));
}

#[test]
fn a_stranger_can_not_hold_connections_for_long() {
    let way = Way::new(&[], |_| {});
    let all: Vec<_> = (0..50).map(|_| TcpStream::connect(way.proxy.at()).unwrap()).collect();
    std::thread::sleep(Duration::from_secs(13));
    let held = all.iter().filter(|s| { let mut s: &TcpStream = s; s.set_nonblocking(true).unwrap(); matches!(s.read(&mut [0; 1]), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock) }).count();
    assert_eq!(held, 0);
}

fn went(t: &Traffic, name: &str, body: &str) {
    let half = Half { body: Some(body.into()), size: body.len() as u64, whole: true, ..Half::default() };
    t.wire().went(Exchange { part: Part::Page, session: None, at: SystemTime::now(), took: Duration::ZERO, method: "GET".into(), address: format!("https://a.example/{name}"), status: Some(200), sent: Half::default(), got: half });
    t.flush();
}

#[test]
fn one_missing_file_does_not_hide_the_other_requests() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&Database::open(testing::place(&dir.path().join("traffic"))).unwrap(), &dir.path().join("traffic")).unwrap();
    let t = Traffic::new(&store).unwrap();
    went(&t, "a", "short");
    went(&t, "b", &"x".repeat(100_000));
    std::fs::remove_file(std::fs::read_dir(store.bodies()).unwrap().next().unwrap().unwrap().path()).unwrap();
    assert!(store.newest(None, 10).is_ok());
}

#[test]
fn a_clock_that_was_wrong_for_a_moment_costs_nothing_without_a_word() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(testing::place(&dir.path().join("traffic"))).unwrap();
    let store = Store::open(&db, &dir.path().join("traffic")).unwrap();
    went(&Traffic::new(&store).unwrap(), "a", "short");
    let wrong = Store::with(&db, &dir.path().join("traffic"), Limits::default(), || SystemTime::now() - Limits::default().keep - Duration::from_secs(3600)).unwrap();
    assert!(store.newest(None, 10).unwrap().len() == 1 || wrong.trouble().is_some());
}

#[test]
fn the_record_says_what_was_there() {
    let c = clean("http://a.example/static/../../etc/passwd", Half::default(), half(&[], r#"{"id":123456789012345678901234567890,"a":1,"a":2}"#));
    assert_eq!(c.address, "http://a.example/static/../../etc/passwd");
    assert_eq!(c.got.body, Body::Text(r#"{"id":123456789012345678901234567890,"a":1,"a":2}"#.into()));
}

/// Hyper reads no address with such signs in it. The user at least hears of it.
#[test]
fn a_request_that_can_not_be_read_is_told() {
    let a = Authority::new();
    let server = Server::tls(a.server("localhost", 2090), hello);
    let way = Way::new(&[&a], |_| {});
    way.curl(&["-g", &format!("https://localhost:{}/query?a={{b=\"x\"}}", server.port())]);
    assert_eq!(way.heard.all(1)[0].status, None);
    assert_eq!(way.heard.news().len(), 1);
    assert_eq!(server.heard(), Vec::<String>::new());
    // Where nothing of it could be read, not even the password.
    way.curl(&["-g", "http://localhost:1/query?a={b=\"x\"}"]);
    until(|| way.heard.news().len() == 2);
    assert_eq!(way.heard.news().len(), 2);
}

/// More than any reader that calls itself has room for on its stack.
#[test]
fn deep_nesting_does_not_end_the_program() {
    for t in [format!("{}{}", "[".repeat(100_000), "]".repeat(100_000)), format!("{}1{}", "{\"a\":".repeat(100_000), "}".repeat(100_000))] {
        assert!(matches!(clean("https://a.example/", half(&[], &t), Half::default()).sent.body, Body::Text(_)));
    }
}

#[test]
fn a_page_with_odd_spaces_and_ordinary_text_stays_readable() {
    let code = "fn all(some: Vec<Key>) -> usize {\n    let x = a < b;\n    some.len()\n}\nfn b() -> Promise<Session> { 1 }\n";
    for t in [
        "<a\u{a0}b=1>", "<a\u{3000}b=1>x</a>", code, "a=1\n", r#"{"usage":{"input_tokens":12,"output_tokens":3}}"#, "<h2 id=\"api-keys\">API keys</h2><p>How to use them.</p>",
        "<section id=\"authentication\"><p>Read this.</p></section>",
        "if (token !== null) { go(); }", r#"{"client_id":"a","code":"US"}"#,
    ] {
        assert_eq!(clean("https://a.example/", half(&[], t), Half::default()).sent.body, Body::Text(t.into()));
    }
}

#[test]
fn strangers_do_not_keep_commands_from_getting_through() {
    let (server, way) = (Server::plain(hello), Way::new(&[], |_| {}));
    let mut all: Vec<_> = (0..300).map(|_| TcpStream::connect(way.proxy.at()).unwrap()).collect();
    // One that asks without a password is not kept either.
    all[299].write_all(b"GET http://a/ HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
    all[299].set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut said = String::new();
    all[299].read_to_string(&mut said).unwrap();
    assert!(said.starts_with("HTTP/1.1 407"), "{said}");
    let start = Instant::now();
    assert_eq!(text(&way.curl(&[&format!("http://127.0.0.1:{}/", server.port())]).stdout), "hello");
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
}

/// As many as a build or a package manager starts.
#[test]
fn many_commands_at_once_all_get_through() {
    let (server, way) = (Server::plain(hello), Way::new(&[], |_| {}));
    let done = way.curl(&["-Z", "--parallel-immediate", "--parallel-max", "200", "-w", "\\n", &format!("http://127.0.0.1:{}/[1-200]", server.port())]);
    assert_eq!(text(&done.stdout).matches("hello").count(), 200, "{}", text(&done.stderr));
}

/// A certificate that is good for one name says nothing about another host.
#[test]
fn a_host_does_not_pass_unread_for_the_certificate_of_another_name() {
    let (trusted, other) = (Authority::new(), Authority::new());
    let mut c = (*trusted.server("localhost", 2090)).clone();
    c.alpn_protocols = vec![b"h2".to_vec()];
    for (config, ours) in [(Arc::new(c), true), (trusted.server("localhost", 2090), false)] {
        let (good, bad) = (Server::tls(config, hello), Server::tls(other.server("127.0.0.1", 2090), hello));
        let (l, swapped) = (TcpListener::bind("127.0.0.1:0").unwrap(), Arc::new(AtomicUsize::new(0)));
        let (port, to, now) = (l.local_addr().unwrap().port(), [good.at, bad.at], swapped.clone());
        std::thread::spawn(move || l.incoming().flatten().for_each(|mut s| {
            let mut server = TcpStream::connect(to[now.load(Ordering::SeqCst)]).unwrap();
            let (mut a, mut b) = (s.try_clone().unwrap(), server.try_clone().unwrap());
            std::thread::spawn(move || std::io::copy(&mut a, &mut b));
            std::thread::spawn(move || std::io::copy(&mut server, &mut s));
        }));
        let way = Way::new(&[&trusted], |_| {});
        let args = ["--http2", "--connect-to", &format!("localhost:{port}:127.0.0.1:{port}"), &format!("https://localhost:{port}/")];
        let done = if ours { way.curl(&args) } else { curl(&way.proxy.address(), "/dev/null", &args) };
        assert!(!done.status.success());
        until(|| !way.heard.news().is_empty());
        assert!(matches!(&way.heard.news()[..], [News::NotReached(..)]), "{:?}", way.heard.news());
        swapped.store(1, Ordering::SeqCst);
        assert!(!way.curl(&["-k", "-d", "secret", &format!("https://127.0.0.1:{port}/")]).status.success());
        assert_eq!(bad.heard(), Vec::<String>::new());
    }
}

/// Somebody on the way breaks off the start of the encryption, to have the host pass unread, and then has a certificate of their own.
#[test]
fn nobody_can_bring_about_that_a_bad_certificate_passes() {
    let (trusted, other) = (Authority::new(), Authority::new());
    let bad = Server::tls(other.server("localhost", 2090), hello);
    let (l, first) = (TcpListener::bind("127.0.0.1:0").unwrap(), AtomicUsize::new(0));
    let (port, to) = (l.local_addr().unwrap().port(), bad.at);
    std::thread::spawn(move || l.incoming().flatten().for_each(|mut s| {
        if first.fetch_add(1, Ordering::SeqCst) == 0 {
            let _ = s.read(&mut [0; 2000]);
            let _ = s.write_all(&[0x15, 3, 3, 0, 2, 2, 40]);
            return;
        }
        let mut server = TcpStream::connect(to).unwrap();
        let (mut a, mut b) = (s.try_clone().unwrap(), server.try_clone().unwrap());
        std::thread::spawn(move || std::io::copy(&mut a, &mut b));
        std::thread::spawn(move || std::io::copy(&mut server, &mut s));
    }));
    let way = Way::new(&[&trusted], |_| {});
    for _ in 0..3 {
        assert!(!way.curl(&["-k", "-d", "secret", &format!("https://localhost:{port}/")]).status.success());
    }
    assert_eq!(bad.heard(), Vec::<String>::new());
}
