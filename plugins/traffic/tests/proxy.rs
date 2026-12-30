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
        let done = curl(&proxy, "/dev/null", &["-w", "%{http_code}", &url]);
        assert!(text(&done.stdout).ends_with("407"), "{}", text(&done.stdout));
        let done = curl(&proxy, "/dev/null", &["-p", &url]);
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
        assert!(matches!(news.last(), Some(News::BadCertificate(at, said)) if at.contains("localhost") && said.contains(why)), "{news:?}");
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
    let names = vec![];
    let connect = Wanted { host: "shop.example".into(), port: 443, method: "CONNECT".into(), address: "shop.example:443".into(), names: names.clone() };
    assert_eq!(asked[0], connect);
    assert_eq!(asked[1], Wanted { method: "GET".into(), address: "https://shop.example/a?b".into(), ..connect });
    // On a connection that is there, each request is asked about, and none of a refused one gets out.
    let before = shop.heard().len();
    let done = way.curl(&["-X", "DELETE", "-d", "gone", "https://shop.example/a"]);
    assert_eq!(text(&done.stdout), "Not allowed: not on the list\n");
    assert_eq!(shop.heard().len(), before);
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
fn nothing_answers_once_the_proxy_is_gone() {
    let way = Way::new(&[], |_| {});
    let at = way.proxy.at();
    let mut open = TcpStream::connect(at).unwrap();
    let Way { proxy, .. } = way;
    drop::<Proxy>(proxy);
    assert!(TcpStream::connect(at).is_err());
    assert!(matches!(open.read(&mut [0; 1]), Ok(0) | Err(_)));
}
