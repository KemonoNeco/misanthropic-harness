//! The proxy by itself: what it passes on, whom it serves, and what it refuses.

mod common;

use common::*;
use futures::future::BoxFuture;
use misan_plugin_traffic::proxy::{Gate, News, Outcome, Proxy, To, Wanted};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};

#[test]
fn a_plain_and_an_encrypted_request_pass_and_are_heard_whole() {
    let a = Authority::new();
    let (plain, tls) = (Server::plain(hello), Server::tls(a.server("localhost", 2090), hello));
    let way = Way::new(&[&a], |_| {});
    let done = way.curl(&["-H", "X-One: 1", "-d", "a=1", &format!("http://127.0.0.1:{}/x?y=2", plain.port())]);
    assert_eq!(text(&done.stdout), "hello", "{}", text(&done.stderr));
    let url = format!("https://localhost:{}/z", tls.port());
    let done = way.curl(&["-d", "b=2", &url]);
    assert_eq!(text(&done.stdout), "hello", "{}", text(&done.stderr));

    let all = way.heard.all(2);
    assert_eq!(all[0].address, format!("http://127.0.0.1:{}/x?y=2", plain.port()));
    assert_eq!((all[1].address.as_str(), all[1].method.as_str(), all[1].status), (url.as_str(), "POST", Some(200)));
    for (p, sent) in all.iter().zip(["a=1", "b=2"]) {
        assert_eq!(p.outcome, Outcome::Read);
        assert_eq!((p.sent.body.as_deref(), p.sent.size, p.sent.whole), (Some(sent.as_bytes()), 3, true));
        assert_eq!((p.got.body.as_deref(), p.got.size, p.got.whole), (Some(&b"hello"[..]), 5, true));
    }
    assert_eq!((&all[0].sent.headers["x-one"], &all[0].got.headers["content-type"]), (&"1".parse().unwrap(), &"text/plain".parse().unwrap()));
    // The server gets the request as usual, and never the password of the proxy.
    let heard = plain.heard().remove(0);
    assert!(heard.starts_with("POST /x?y=2 HTTP/1.1\r\n") && heard.contains("X-One: 1"), "{heard}");
    assert!(!heard.to_lowercase().contains("proxy-"), "{heard}");
    assert!(way.heard.news().is_empty());
}

#[test]
fn the_proxy_serves_nobody_else() {
    let (server, way) = (Server::plain(hello), Way::new(&[], |_| {}));
    let url = format!("http://127.0.0.1:{}/", server.port());
    let at = way.proxy.at();
    let wrong = way.proxy.address().replace("misan:", "misan:0");
    for proxy in [format!("http://{at}"), wrong, format!("http://misan:@{at}"), format!("http://misan:{}@{at}", "0".repeat(48))] {
        let done = curl(&proxy, NOTHING, &["-w", "%{http_code}", &url]);
        assert!(text(&done.stdout).ends_with("407"), "{} {}", text(&done.stdout), text(&done.stderr));
        let done = curl(&proxy, NOTHING, &["-p", &url]);
        assert!(!done.status.success() && text(&done.stderr).contains("407"), "{}", text(&done.stderr));
    }
    assert_eq!(server.connections(), 0);
    // Only this computer can ask at all, and the next proxy has another password.
    assert!(at.ip().is_loopback());
    assert_ne!(Way::new(&[], |_| {}).proxy.address().split('@').next(), way.proxy.address().split('@').next());
    // With the right one it does work.
    assert_eq!(text(&way.curl(&[&url]).stdout), "hello");
    assert_eq!(server.connections(), 1);
}

#[test]
fn a_bad_certificate_is_still_refused() {
    let (trusted, other) = (Authority::new(), Authority::new());
    let way = Way::new(&[&trusted], |_| {});
    // Windows doesn't always say what is wrong with it.
    let is_general = |said: &str| cfg!(windows) && said == "it is not valid";
    for (config, why) in [
        (self_signed("localhost"), "nobody that this computer trusts"),
        (other.server("localhost", 2090), "nobody that this computer trusts"),
        (trusted.server("localhost", 2021), "expired"),
        (trusted.server("other.example", 2090), "another name"),
    ] {
        let server = Server::tls(config, hello);
        let url = format!("https://localhost:{}/", server.port());
        // Also for a program that would take any certificate, and each time.
        for args in [&["-d", "secret", &url][..], &["-k", "-d", "secret", &url], &["-k", "-d", "secret", &url]] {
            let done = way.curl(args);
            assert!(!done.status.success() && done.stdout.is_empty(), "{why}: {}", text(&done.stdout));
        }
        assert_eq!(server.heard(), Vec::<String>::new(), "{why}");
        let news = way.heard.news();
        assert!(matches!(news.last(), Some(News::BadCertificate(at, said)) if at.contains("localhost") && (said.contains(why) || is_general(said))), "{news:?}");
    }
    let all = way.heard.all(12);
    assert!(all.iter().all(|p| matches!(&p.outcome, Outcome::Failed(why) if why.contains("certificate"))), "{all:?}");
}

#[test]
fn a_host_whose_program_does_not_take_our_certificate_passes_unread_and_is_told() {
    let a = Authority::new();
    let server = Server::tls(a.server("localhost", 2090), hello);
    let way = Way::new(&[&a], |_| {});
    let mut real = tempfile::NamedTempFile::new().unwrap();
    let base64 = base64::Engine::encode(&base64::prelude::BASE64_STANDARD, &a.root);
    writeln!(real, "-----BEGIN CERTIFICATE-----\n{base64}\n-----END CERTIFICATE-----").unwrap();
    // It only trusts the real authority, as a program with a list of its own.
    let ask = |more: &[&str]| {
        let url = format!("https://localhost:{}/", server.port());
        curl(&way.proxy.address(), real.path().to_str().unwrap(), &[more, &[&url]].concat())
    };
    assert!(!ask(&[]).status.success());
    // Curl can be gone before the proxy has read why.
    until(|| !way.heard.news().is_empty());
    assert_eq!(way.heard.news(), [News::PassesUnread(format!("localhost:{}", server.port()))]);
    assert_eq!(text(&ask(&["-d", "secret"]).stdout), "hello");
    let all = way.heard.all(2);
    assert!(all.iter().all(|p| matches!(p.outcome, Outcome::Unreadable(_)) && p.method == "CONNECT"), "{all:?}");
    assert!(all[1].sent.size > 100 && all[1].got.size > 100 && all[1].sent.body.is_none() && all[1].got.body.is_none());
    assert_eq!(way.heard.news().len(), 1);
}

/// Lets only some hosts pass, and says where they are.
struct Only {
    asked: Mutex<Vec<Wanted>>,
    to: Vec<std::net::SocketAddr>,
}

impl Gate for Only {
    fn may<'a>(&'a self, w: &'a Wanted) -> BoxFuture<'a, Result<To, String>> {
        self.asked.lock().unwrap().push(w.clone());
        let yes = w.host == "shop.example" && w.method != "DELETE" && w.names.is_empty();
        Box::pin(async move { if yes { Ok(To::At(self.to.clone())) } else { Err("not on the list".into()) } })
    }
}

#[test]
fn the_gate_refuses_before_anything_is_connected_and_says_where_to() {
    let a = Authority::new();
    let (shop, other) = (Server::tls(a.server("shop.example", 2090), hello), Server::plain(hello));
    let gate = Arc::new(Only { asked: Mutex::default(), to: vec![shop.at] });
    let gives = gate.clone();
    let way = Way::new(&[&a], |o| o.gate = Some(gives));
    let base = format!("http://127.0.0.1:{}", other.port());
    for args in [vec![base.as_str()], vec!["-p", &base], vec!["-X", "DELETE", "http://shop.example/"], vec!["-H", "Host: x.example", "http://shop.example/"]] {
        let done = way.curl(&args);
        assert!(text(&done.stdout).contains("Not allowed: not on the list") || text(&done.stderr).contains("403"), "{args:?}");
    }
    assert_eq!((other.connections(), shop.connections()), (0, 0));
    assert!(way.heard.all(4).iter().all(|p| p.outcome == Outcome::Refused("not on the list".into())));

    // A name that nobody could look up leads where the gate says, and its certificate is still checked by that name.
    assert_eq!(text(&way.curl(&["https://SHOP.example./a?b"]).stdout), "hello");
    let asked = gate.asked.lock().unwrap().split_off(4);
    let connect = Wanted {
        host: "shop.example".into(), port: 443, method: "CONNECT".into(), scheme: None, sni: None, address: "shop.example:443".into(), names: vec![], is_readable: true,
    };
    assert_eq!(asked[0], connect);
    let sni = Some("shop.example".into());
    assert_eq!(asked[1], Wanted { method: "GET".into(), scheme: Some("https"), sni, address: "https://shop.example/a?b".into(), ..connect });
    // On a connection that is there, each request is asked about, and none of a refused one gets out.
    let before = (shop.heard().len(), shop.connections());
    let done = way.curl(&["-X", "DELETE", "-d", "gone", "https://shop.example/a"]);
    assert_eq!(text(&done.stdout), "Not allowed: not on the list\n");
    assert_eq!((shop.heard().len(), shop.connections()), before);
}

/// A gate made of one function.
struct Says<F>(F);

impl<F: Fn(&Wanted) -> Result<To, String> + Send + Sync> Gate for Says<F> {
    fn may<'a>(&'a self, w: &'a Wanted) -> BoxFuture<'a, Result<To, String>> {
        let says = self.0(w);
        Box::pin(async move { says })
    }
}

#[test]
fn the_gate_can_answer_by_itself_and_then_nothing_is_looked_up() {
    let way = Way::new(&[], |o| {
        o.gate = Some(Arc::new(Says(|w: &Wanted| match w.method.as_str() {
            "CONNECT" if w.host == "closed.example" => Ok(To::Answer(Box::default())),
            // Such a name leads nowhere, so an attempt to look it up would fail.
            "CONNECT" => Ok(To::Named),
            _ => Ok(To::Answer(Box::new(hyper::Response::builder().status(201).header("x-by", "gate").body("made up".into()).unwrap()))),
        })));
    });
    for url in ["http://nowhere.invalid/a", "https://nowhere.invalid/a"] {
        let done = way.curl(&["-i", url]);
        assert!(text(&done.stdout).contains("201") && text(&done.stdout).ends_with("made up"), "{} {}", text(&done.stdout), text(&done.stderr));
    }
    // An answer to CONNECT never counts as a connection.
    assert!(text(&way.curl(&["https://closed.example/"]).stderr).contains("403"));
    let all = way.heard.all(3);
    assert!(all.iter().all(|p| p.outcome == Outcome::Answered), "{all:?}");
    assert_eq!((all[1].got.body.as_deref(), all[1].status), (Some(&b"made up"[..]), Some(201)));
}

#[test]
fn a_bad_certificate_is_refused_behind_a_gate_too() {
    let (trusted, other) = (Authority::new(), Authority::new());
    for config in [self_signed("localhost"), other.server("localhost", 2090), trusted.server("localhost", 2021), trusted.server("other.example", 2090)] {
        let server = Server::tls(config, hello);
        let at = server.at;
        let way = Way::new(&[&trusted], |o| o.gate = Some(Arc::new(Says(move |_: &Wanted| Ok(To::At(vec![at]))))));
        let done = way.curl(&["-k", "-d", "secret", &format!("https://localhost:{}/", server.port())]);
        assert!(!done.status.success() && done.stdout.is_empty(), "{}", text(&done.stdout));
        assert_eq!(server.heard(), Vec::<String>::new());
        assert!(matches!(&way.heard.all(1)[0].outcome, Outcome::Failed(why) if why.contains("certificate")));
        assert_eq!(way.heard.news().len(), 1);
    }
}

#[test]
fn the_gate_hears_of_another_name() {
    let a = Authority::new();
    let server = Server::tls(a.server("localhost", 2090), hello);
    let asked = Arc::new(Mutex::new(vec![]));
    let hears = asked.clone();
    let way = Way::new(&[&a], |o| {
        o.gate = Some(Arc::new(Says(move |w: &Wanted| {
            hears.lock().unwrap().push(w.clone());
            if w.names.is_empty() { Ok(To::Named) } else { Err("not that".into()) }
        })));
    });
    let port = server.port();
    // The name in the address leads to another host, as in fronting.
    let done = way.curl(&["--connect-to", &format!("::localhost:{port}"), "https://hidden.example/"]);
    assert_eq!(text(&done.stdout), "Not allowed: not that\n", "{}", text(&done.stderr));
    let last = asked.lock().unwrap().last().unwrap().clone();
    assert_eq!((last.host.as_str(), last.sni.as_deref(), &last.names[..]), ("localhost", Some("hidden.example"), &["hidden.example".to_string()][..]));
    assert_eq!(server.connections(), 0);
}

/// Lets everything out, and says whether that may be unread.
struct Unread(bool);

impl Gate for Unread {
    fn may<'a>(&'a self, _: &'a Wanted) -> BoxFuture<'a, Result<To, String>> {
        Box::pin(async { Ok(To::Named) })
    }
    fn may_pass_unread(&self, _: &Wanted) -> bool {
        self.0
    }
}

fn ended(way: &Way) -> usize {
    until(|| !way.heard.news().is_empty());
    way.heard.news().iter().filter(|n| matches!(n, News::Ended(..))).count()
}

#[test]
fn behind_a_gate_no_host_passes_unread_because_a_program_refused_our_certificate() {
    let a = Authority::new();
    let mut real = tempfile::NamedTempFile::new().unwrap();
    real.write_all(misan_plugin_traffic::proxy::pem(&a.root).as_bytes()).unwrap();
    for may in [false, true] {
        let server = Server::tls(a.server("localhost", 2090), hello);
        let way = Way::new(&[&a], |o| o.gate = Some(Arc::new(Unread(may))));
        let ask = || curl(&way.proxy.address(), real.path().to_str().unwrap(), &[&format!("https://localhost:{}/", server.port())]);
        assert!(!ask().status.success());
        until(|| !way.heard.news().is_empty());
        for _ in 0..3 {
            assert_eq!(text(&ask().stdout), if may { "hello" } else { "" });
        }
        until(|| way.heard.passed.lock().unwrap().len() == 4);
        assert_eq!((server.connections(), ended(&way)), if may { (3, 0) } else { (0, 4) });
        // Without a yes, one that does take it still gets there, read.
        assert!(may || text(&way.curl(&[&format!("https://localhost:{}/", server.port())]).stdout) == "hello");
    }
}

#[test]
fn behind_a_gate_no_web_socket_passes() {
    let up = |_: &[u8]| b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n".to_vec();
    for may in [false, true] {
        let server = Server::plain(up);
        let way = Way::new(&[], |o| o.gate = Some(Arc::new(Unread(may))));
        let q = format!("GET http://localhost:{}/ws HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n", server.port());
        assert!(head(&mut by_hand(&way.proxy, &q)).starts_with(if may { "HTTP/1.1 101" } else { "HTTP/1.1 403" }));
        assert_eq!(server.connections(), usize::from(may));
        assert!(may || ended(&way) == 1);
    }
}

#[test]
fn behind_a_gate_nothing_passes_that_is_neither_http_nor_tls() {
    for may in [false, true] {
        let server = Server::plain(hello);
        let way = Way::new(&[], |o| o.gate = Some(Arc::new(Unread(may))));
        let mut s = by_hand(&way.proxy, &format!("CONNECT localhost:{} HTTP/1.1\r\n\r\n", server.port()));
        assert!(head(&mut s).starts_with("HTTP/1.1 200"));
        // A request in plain text is of this kind too, since the gate was only told of a connection.
        s.write_all(b"DELETE / HTTP/1.1\r\n\r\n").unwrap();
        assert_eq!(head(&mut s).starts_with("HTTP/1.1 200"), may);
        assert_eq!(server.connections(), usize::from(may));
        assert!(may || ended(&way) == 1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_can_come_over_any_stream_and_needs_the_password_too() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (server, way) = (Server::plain(hello), Way::new(&[], |_| {}));
    let address = way.proxy.address_by("elsewhere:1");
    let key = address.trim_start_matches("http://").trim_end_matches("@elsewhere:1");
    let key = base64::Engine::encode(&base64::prelude::BASE64_STANDARD, key);
    for (more, code) in [(String::new(), "407"), (format!("Proxy-Authorization: Basic {key}\r\n"), "200")] {
        let (mut ours, theirs) = tokio::io::duplex(4096);
        way.proxy.serve(theirs);
        let q = format!("GET http://localhost:{}/ HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{more}\r\n", server.port());
        ours.write_all(q.as_bytes()).await.unwrap();
        let mut all = String::new();
        ours.read_to_string(&mut all).await.unwrap();
        assert!(all.starts_with(&format!("HTTP/1.1 {code}")), "{all}");
    }
    assert_eq!(server.connections(), 1);
}

#[test]
fn an_address_in_another_spelling_is_the_same_host_for_the_gate() {
    let gate = Arc::new(Only { asked: Mutex::default(), to: vec![] });
    let gives = gate.clone();
    let way = Way::new(&[], |o| o.gate = Some(gives));
    for host in ["0x7f.1", "2130706433", "127.0.0.1", "127.1"] {
        let mut s = by_hand(&way.proxy, &format!("GET http://{host}:81/ HTTP/1.1\r\nHost: {host}:81\r\n\r\n"));
        assert!(head(&mut s).starts_with("HTTP/1.1 403"));
        let mut s = by_hand(&way.proxy, &format!("CONNECT {host}:81 HTTP/1.1\r\n\r\n"));
        assert!(head(&mut s).starts_with("HTTP/1.1 403"));
    }
    let asked = gate.asked.lock().unwrap();
    assert!(asked.len() == 8 && asked.iter().all(|w| w.host == "127.0.0.1" && w.port == 81 && w.names.is_empty()), "{asked:?}");
}

#[test]
fn several_requests_share_a_connection() {
    let keeps = |_: &[u8]| answer("text/plain", "Connection: keep-alive\r\n", b"hello");
    let a = Authority::new();
    let (plain, tls) = (Server::plain(keeps), Server::tls(a.server("localhost", 2090), keeps));
    let way = Way::new(&[&a], |_| {});
    for (server, url) in [(&plain, format!("http://localhost:{}/", plain.port())), (&tls, format!("https://localhost:{}/", tls.port()))] {
        let done = way.curl(&[&url, &url, &url]);
        assert_eq!(text(&done.stdout), "hellohellohello", "{}", text(&done.stderr));
        assert_eq!((server.connections(), server.heard().len()), (1, 3));
    }
    way.heard.all(6);
}

#[test]
fn a_server_that_closes_after_each_answer_is_connected_to_again() {
    let (server, way) = (Server::plain(hello), Way::new(&[], |_| {}));
    let url = format!("http://localhost:{}/", server.port());
    assert_eq!(text(&way.curl(&[&url, &url, &url]).stdout), "hellohellohello");
    assert_eq!(server.connections(), 3);
}

#[test]
fn a_web_socket_passes_and_only_its_sizes_are_known() {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (mut s, _) = server.accept().unwrap();
        assert!(head(&mut s).to_lowercase().contains("upgrade: websocket"));
        s.write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n").unwrap();
        let mut five = [0; 5];
        s.read_exact(&mut five).unwrap();
        s.write_all(&five.map(|b| b.to_ascii_uppercase())).unwrap();
    });
    let way = Way::new(&[], |_| {});
    let mut s = by_hand(&way.proxy, &format!("GET http://localhost:{port}/ws HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n"));
    assert!(head(&mut s).starts_with("HTTP/1.1 101"));
    s.write_all(b"\xffabcd").unwrap();
    let mut five = [0; 5];
    s.read_exact(&mut five).unwrap();
    assert_eq!(&five, b"\xffABCD");
    drop(s);
    let p = way.heard.all(1).remove(0);
    assert!(matches!(p.outcome, Outcome::Unreadable(_)) && p.status == Some(101), "{p:?}");
    assert_eq!((p.sent.size, p.got.size, p.sent.body, p.got.body), (5, 5, None, None));
}

#[test]
fn what_is_too_long_passes_and_is_not_kept() {
    const LONG: usize = misan_harness::wire::MOST + 1;
    let (server, way) = (Server::plain(|_| answer("text/plain", "", &vec![b'x'; LONG])), Way::new(&[], |_| {}));
    assert_eq!(way.curl(&[&format!("http://localhost:{}/", server.port())]).stdout.len(), LONG);
    let p = way.heard.all(1).remove(0);
    assert_eq!((p.got.size, p.got.body, p.got.whole), (LONG as u64, None, true));
}

#[test]
fn nothing_passes_once_the_proxy_is_gone() {
    let (server, way) = (Server::plain(hello), Way::new(&[], |_| {}));
    let (at, address) = (way.proxy.at(), way.proxy.address());
    let url = format!("http://localhost:{}/", server.port());
    assert_eq!(text(&way.curl(&[&url]).stdout), "hello");
    let mut open = TcpStream::connect(at).unwrap();
    let Way { proxy, .. } = way;
    drop::<Proxy>(proxy);
    assert!(matches!(open.read(&mut [0; 1]), Ok(0) | Err(_)));
    // Something else can have got the port by now, so only this counts.
    curl(&address, NOTHING, &[&url]);
    assert_eq!(server.connections(), 1);
}

/// As with the encryption of Windows, which looks at the certificate only once it encrypts, and then goes.
#[test]
fn a_program_that_leaves_without_a_word_did_not_take_our_certificate() {
    let a = Authority::new();
    for silently in [true, false] {
        let server = Server::tls(a.server("localhost", 2090), hello);
        let way = Way::new(&[&a], |o| o.leaves_silently = silently);
        let at = format!("localhost:{}", server.port());
        let mut s = by_hand(&way.proxy, &format!("CONNECT {at} HTTP/1.1\r\nHost: {at}\r\n\r\n"));
        assert!(head(&mut s).starts_with("HTTP/1.1 200"));
        encrypts(&mut s, &way);
        drop(s);
        if silently {
            until(|| !way.heard.news().is_empty());
            assert_eq!(way.heard.news(), [News::PassesUnread(at)]);
        } else {
            std::thread::sleep(std::time::Duration::from_millis(300));
            assert_eq!(way.heard.news(), []);
        }
        // One that does speak is read, as long as nobody declined.
        let done = way.curl(&["-k", &format!("https://localhost:{}/", server.port())]);
        assert_eq!(text(&done.stdout), "hello", "{}", text(&done.stderr));
        assert_eq!(way.heard.passed.lock().unwrap().iter().any(|p| p.outcome == Outcome::Read), !silently);
    }
}

/// Programs that ask for the list of certificates that were called back get one, without a password, and nothing else.
#[test]
fn the_certificates_name_a_list_of_those_called_back() {
    let a = Authority::new();
    let server = Server::tls(a.server("localhost", 2090), hello);
    let way = Way::new(&[&a], |_| {});
    let at = format!("localhost:{}", server.port());
    let mut s = by_hand(&way.proxy, &format!("CONNECT {at} HTTP/1.1\r\nHost: {at}\r\n\r\n"));
    assert!(head(&mut s).starts_with("HTTP/1.1 200"));
    let certificate = encrypts(&mut s, &way);
    let shown = String::from_utf8_lossy(&certificate).into_owned();
    let list = format!("/{}.crl", shown.split_once(&format!("http://{}/", way.proxy.at())).unwrap().1.split_once(".crl").unwrap().0);
    let ask = |path: &str| {
        let mut s = TcpStream::connect(way.proxy.at()).unwrap();
        write!(s, "GET {path} HTTP/1.1\r\nHost: {}\r\n\r\n", way.proxy.at()).unwrap();
        let first = head(&mut s);
        let mut body = vec![];
        s.read_to_end(&mut body).unwrap();
        (first, body)
    };
    let (first, body) = ask(&list);
    assert!(first.starts_with("HTTP/1.1 200") && first.contains("application/pkix-crl"), "{first}");
    // It has to come from the authority that made the certificate, and be in time.
    let folder = tempfile::tempdir().unwrap();
    let (root, own, der) = (folder.path().join("root.pem"), folder.path().join("own.pem"), folder.path().join("list.crl"));
    std::fs::write(&root, way.proxy.authority()).unwrap();
    std::fs::write(&own, misan_plugin_traffic::proxy::pem(&certificate.into())).unwrap();
    std::fs::write(&der, body).unwrap();
    if std::process::Command::new("openssl").arg("version").output().is_ok_and(|o| o.status.success()) {
        let pem = std::process::Command::new("openssl").args(["crl", "-inform", "DER", "-in"]).arg(&der).output().unwrap();
        std::fs::write(&der, pem.stdout).unwrap();
        let done = std::process::Command::new("openssl").args(["verify", "-crl_check", "-CAfile"]).arg(&root).arg("-CRLfile").arg(&der).arg(&own).output().unwrap();
        assert!(done.status.success(), "{}{}", text(&done.stdout), text(&done.stderr));
    }
    for path in ["/", "", "/crl", ".crl"] {
        assert!(!ask(path).0.starts_with("HTTP/1.1 200"), "{path}");
    }
}
