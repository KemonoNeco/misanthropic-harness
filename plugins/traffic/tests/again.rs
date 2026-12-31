//! More that somebody found who tried to get around the recording: strangers without end, and texts that are hard to clean.

mod common;

use common::*;
use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use misan_harness::wire::Half;
use misan_plugin_traffic::clean::{Body, Clean, Cleaner};
use misan_plugin_traffic::proxy::{Outcome, Passed};
use std::time::{Duration, Instant, SystemTime};

const S: &str = "Hunter2-Zebra_99";

fn half(headers: &[(&str, &str)], body: &str) -> Half {
    let mut h = HeaderMap::new();
    headers.iter().for_each(|(n, v)| { h.append(n.parse::<HeaderName>().unwrap(), HeaderValue::from_str(v).unwrap()); });
    Half { headers: h, body: Some(body.into()), size: body.len() as u64, whole: true }
}

fn clean_with(c: &mut Cleaner, sent: Half) -> Clean {
    c.clean(Passed { at: SystemTime::now(), took: Duration::ZERO, method: "POST".into(), address: "https://a.example/".into(), status: Some(200), outcome: Outcome::Read, sent, got: Half::default() }, &|t| t)
}

fn cleaned(t: &str) -> String {
    match clean_with(&mut Cleaner::default(), half(&[], t)).sent.body { Body::Text(t) => t, Body::Not(why) => why.into() }
}

/// Runs one session with these variables in a program of its own. Gives how it ended, or none if it did not within `most`.
fn starts(env: &[(&str, &std::path::Path)], most: Duration) -> (Option<bool>, String, Duration) {
    let out = tempfile::NamedTempFile::new().unwrap();
    let mut c = std::process::Command::new(std::env::current_exe().unwrap());
    c.args(["a_session_for_again", "--exact", "--ignored", "--nocapture"]).env("AGAIN", "1").stdout(out.reopen().unwrap()).stderr(out.reopen().unwrap());
    for n in ["SSL_CERT_FILE", "SSL_CERT_DIR", "CURL_CA_BUNDLE", "REQUESTS_CA_BUNDLE", "NODE_EXTRA_CA_CERTS", "GIT_SSL_CAINFO"] {
        c.env_remove(n);
    }
    env.iter().for_each(|(n, v)| { c.env(n, v); });
    let (mut child, start) = (c.spawn().unwrap(), Instant::now());
    let ended = loop {
        if let Some(s) = child.try_wait().unwrap() { break Some(s.success()) }
        if start.elapsed() > most { let _ = child.kill(); let _ = child.wait(); break None }
        std::thread::sleep(Duration::from_millis(20));
    };
    (ended, std::fs::read_to_string(out.path()).unwrap(), start.elapsed())
}

/// Only for [`starts`].
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_session_for_again() {
    use misan_harness::guard::Answer;
    if std::env::var_os("AGAIN").is_none() { return }
    let dir = tempfile::tempdir().unwrap();
    let place = misan_database::testing::place(&dir.path().join("traffic"));
    let store = misan_plugin_traffic::Store::open(&misan_database::Database::open(place).unwrap(), &dir.path().join("traffic")).unwrap();
    let t = misan_plugin_traffic::Traffic::new(&store).unwrap().beside_proxy(false);
    let kit = misan_testkit::Kit::new(move || std::sync::Arc::new(t.clone()));
    let start = Instant::now();
    let run = kit.run([misan_testkit::calls(&[("Bash", serde_json::json!({"command": "echo it ran; wc -c < $SSL_CERT_FILE"}))])], [Answer::Yes]).await;
    println!("session took {:?}: {}", start.elapsed(), run.results[0].text);
    assert!(run.results[0].text.contains("it ran"));
}

fn one_request(at: std::net::SocketAddr, key: &str, server: u16) -> (Duration, String) {
    use std::io::{Read, Write};
    let start = Instant::now();
    let go = || -> std::io::Result<String> {
        let mut s = std::net::TcpStream::connect_timeout(&at, Duration::from_secs(20))?;
        s.set_read_timeout(Some(Duration::from_secs(20)))?;
        s.write_all(format!("GET http://127.0.0.1:{server}/ HTTP/1.1\r\nHost: 127.0.0.1:{server}\r\nProxy-Authorization: Basic {key}\r\nConnection: close\r\n\r\n").as_bytes())?;
        let mut all = String::new();
        s.read_to_string(&mut all)?;
        Ok(if all.ends_with("hello") { String::new() } else { format!("answer {all:?}") })
    };
    let said = go().unwrap_or_else(|e| e.to_string());
    (start.elapsed(), said)
}

fn key(way: &Way) -> String {
    use base64::prelude::{Engine, BASE64_STANDARD};
    BASE64_STANDARD.encode(way.proxy.address().trim_start_matches("http://").split('@').next().unwrap())
}

/// Strangers that go on opening connections and say nothing.
fn flood(at: std::net::SocketAddr, threads: usize, held: usize, wait: Duration, stop: &std::sync::Arc<std::sync::atomic::AtomicBool>) -> Vec<std::thread::JoinHandle<usize>> {
    (0..threads).map(|_| {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let (mut all, mut n) = (std::collections::VecDeque::new(), 0);
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                if let Ok(s) = std::net::TcpStream::connect_timeout(&at, wait) {
                    n += 1;
                    all.push_back(s);
                    if all.len() > held { all.pop_front(); }
                }
            }
            n
        })
    }).collect()
}

/// One thread of a stranger that opens connections and says nothing. Each gets half a second that nobody can shorten, and nobody else is
/// accepted while 256 of them have theirs.
#[test]
fn one_stranger_does_not_keep_commands_out() {
    use std::sync::{atomic::{AtomicBool, Ordering}, Arc};
    let (server, way) = (Server::plain(hello), Way::new(&[], |_| {}));
    let (key, stop) = (key(&way), Arc::new(AtomicBool::new(false)));
    let all = flood(way.proxy.at(), 1, 1000, Duration::from_millis(1), &stop);
    std::thread::sleep(Duration::from_secs(2));
    let mut said = vec![];
    for _ in 0..4 {
        said.push(one_request(way.proxy.at(), &key, server.port()));
        if !said.last().unwrap().1.is_empty() { break }
    }
    stop.store(true, Ordering::SeqCst);
    let n: usize = all.into_iter().map(|t| t.join().unwrap()).sum();
    assert!(said.iter().all(|r| r.1.is_empty() && r.0 < Duration::from_secs(5)), "with {n} connections of one stranger: {said:?}");
}

#[test]
fn a_thousand_commands_at_once_get_through() {
    let (server, way) = (Server::plain(hello), Way::new(&[], |_| {}));
    let (key, at, port) = (key(&way), way.proxy.at(), server.port());
    let all: Vec<_> = (0..1000).map(|_| { let key = key.clone(); std::thread::spawn(move || one_request(at, &key, port)) }).collect();
    let bad: Vec<_> = all.into_iter().map(|t| t.join().unwrap().1).filter(|r| !r.is_empty()).collect();
    assert!(bad.is_empty(), "{bad:?}");
}

#[test]
fn many_different_secrets_take_no_longer_than_the_text_is() {
    let time = |count: usize| {
        let h = half(&[], &format!("{{\"tokens\":[{}]}}", (0..count).map(|i| format!("\"a{i:08}\"")).collect::<Vec<_>>().join(",")));
        let start = Instant::now();
        clean_with(&mut Cleaner::default(), h);
        start.elapsed()
    };
    let (one, four) = (time(10_000), time(40_000));
    assert!(four < one * 8, "{one:?} for 10000 tokens (120 KB), {four:?} for 40000 (480 KB)");
}

fn left(all: &[&str]) -> Vec<String> {
    let long = "QUJD".repeat(1100);
    let one = |t: &&str| cleaned(&t.replace("SECRET", S).replace("LONG", &long)).contains(S).then(|| t.to_string());
    all.iter().filter_map(one).collect()
}

#[test]
fn a_password_in_xml_goes_also_if_it_looks_like_a_name() {
    let left: Vec<_> = ["Password123", "MySecret1", "S3cret-Key", "auth-7f3a9c11d0", "session_4f8e2b7d"].into_iter()
        .filter(|s| cleaned(&format!("<user><name>me</name><password>{s}</password></user>")).contains(s)).collect();
    assert!(left.is_empty(), "still there: {left:?}");
}

#[test]
fn an_apostrophe_in_a_comment_hides_no_element_from_the_cleaning() {
    let left = left(&["<settings>\n<!-- Don't commit this -->\n<server><password>SECRET</password></server>\n<!-- it's the mirror -->\n</settings>"]);
    assert!(left.is_empty(), "{left:#?}");
}

/// Pages of every kind, on which an earlier repair hid too much or too little.
#[test]
fn what_one_repair_of_the_cleaning_would_break_stays_as_it_is() {
    // These go.
    let left = left(&[
        "<td>Private key</td><td><textarea>SECRET</textarea></td>", r#"<th>API key</th><td><input type="hidden" name="id" value=""><code>SECRET</code></td>"#,
        "<p>Your new password is <b>SECRET</b></p>", r#"<code id="auth-token">SECRET</code>"#, "<h3>Session token</h3><code>eyJhbGciOiJIUzI1NiJ9.eyJzdWIi.SECRET</code>",
        "key=my-api-key-SECRET&q=berlin", "<!-- <td>Password</td><td>SECRET --><p>x</p>",
        r#"<input name="q" placeholder="5" screen"><td>Password</td><td>SECRET</td><p>LONG</p><input name="q" placeholder="5" screen">"#,
    ]);
    assert!(left.is_empty(), "{left:#?}");
    // These hold nothing.
    for t in [
        r#"<a href="/reset">Forgot password?</a><form><input type="hidden" name="lang" value="English"></form><p>English</p>"#,
        "&lt;td&gt;Password&lt;/td&gt;&lt;td&gt;String&lt;/td&gt; A String in Java", r#"<select aria-label="Sort by key"><option>Newest first</option></select>"#,
        r#"<div id="password-reset"><h3>Help</h3><p>Windows11</p></div>"#, r#"<user type="session"><!-- shown in the menu --></user>"#,
        r#"{"client_id":"c1","code":"E1042","text":"see E1042"}"#, "name=Session&content=We+met+on+Monday",
    ] {
        assert_eq!(cleaned(t), t);
    }
    let old = r#"<a name="session"><h2>Session</h2><a href="/x">here</a><p>All is free.</p>"#;
    assert!(cleaned(old).contains("All is free."), "{}", cleaned(old));
}

/// As the page of a sign-in with SAML has it, where the value is always this long.
#[test]
fn a_field_with_a_long_value_goes() {
    let left = left(&[r#"<input name="SAMLResponse" type="hidden" value="LONGSECRET"/>"#, r#"<input type="hidden" value="LONGSECRET" name="SAMLResponse">"#]);
    assert!(left.is_empty(), "{left:#?}");
}

#[test]
fn all_goes_that_an_element_with_the_name_of_a_secret_holds() {
    let left = left(&[
        r#"<node key="secrets"><node key="db">a</node><node key="smtp">SECRET</node></node>"#, "<password>SECRET<![CDATA[x]]></password>",
    ]);
    assert!(left.is_empty(), "{left:#?}");
}

#[test]
fn a_short_code_of_a_sign_in_goes() {
    let c = cleaned(r#"{"client_id":"a","redirect_uri":"https://b.example/cb","code":"482913"}"#);
    assert!(!c.contains("482913"), "{c}");
}

/// The menu of any documentation. What is taken for a secret there goes from all that is recorded after it, too.
#[test]
fn a_page_without_secrets_stays_and_changes_no_other() {
    let page = "<ul><li><a>Authentication</a></li><li><a>OAuth2.0</a></li></ul><h2>Session</h2><time>2026-12-30T10:00</time>";
    let mut c = Cleaner::default();
    let first = clean_with(&mut c, half(&[], page)).sent.body;
    let next = clean_with(&mut c, half(&[], "We support OAuth2.0 since 2026-12-30T10:00.")).sent.body;
    assert_eq!((first, next), (Body::Text(page.into()), Body::Text("We support OAuth2.0 since 2026-12-30T10:00.".into())));
}

/// It calls itself a file of no length, and never ends. Needs root, or whoever may read it.
#[test]
fn a_file_that_never_ends_does_not_stop_the_start() {
    if std::fs::File::open("/proc/kmsg").is_err() { return }
    let (ended, said, _) = starts(&[("NODE_EXTRA_CA_CERTS", std::path::Path::new("/proc/kmsg"))], Duration::from_secs(10));
    assert_eq!(ended, Some(true), "no session after 10 s: {said}");
}
