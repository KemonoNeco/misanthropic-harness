//! What is recorded of a session, and what never is.

mod common;

use base64::prelude::{Engine, BASE64_STANDARD};
use common::*;
use flate2::{write::GzEncoder, Compression};
use misan_database::{testing, Database};
use misan_harness::agent::{Event, Listener};
use misan_harness::guard::Answer;
use misan_plugin_traffic::clean::Body;
use misan_plugin_traffic::proxy::Outcome;
use misan_plugin_traffic::{By, Kept, Store, Traffic};
use misan_testkit::{calls, Kit};
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const KEY: &str = "Zebra-key-4711";
const COOKIE: &str = "Otter-cookie-0815";
const FORM: &str = "Lynx form&pass 1";
const JSON: &str = "Heron\"json-pass-2";
const BASIC: &str = "Badger:basic-3";
const ZIPPED: &str = "Marten-zipped-4";
const ALL: [&str; 6] = [KEY, COOKIE, FORM, JSON, BASIC, ZIPPED];

struct Place {
    dir: tempfile::TempDir,
    place: misan_database::Place,
    store: Store,
}

fn place() -> Place {
    let dir = tempfile::tempdir().unwrap();
    let place = testing::place(&dir.path().join("traffic"));
    let store = Store::open(&Database::open(place.clone()).unwrap(), &dir.path().join("traffic")).unwrap();
    Place { dir, place, store }
}

impl Place {
    fn folder(&self) -> PathBuf {
        self.dir.path().join("traffic")
    }

    /// All that is saved, as bytes: the files of the tables and those beside them.
    fn everything(&self) -> Vec<u8> {
        let mut all = vec![];
        let mut left = vec![self.folder(), testing::files(&self.place)];
        while let Some(at) = left.pop() {
            for e in std::fs::read_dir(at).unwrap().flatten() {
                if e.path().is_dir() { left.push(e.path()) } else { all.extend(std::fs::read(e.path()).unwrap_or_default()) }
            }
        }
        // Tables can hold long values packed, so also as they read.
        all.extend(testing::ask(&self.place, "SELECT t::text FROM misan.traffic t").concat().into_bytes());
        all
    }

    /// Waits for so many requests.
    fn kept(&self, t: &Traffic, count: usize) -> Vec<Kept> {
        until(|| {
            t.flush();
            self.store.newest(None, 100).unwrap().len() >= count
        });
        let mut all = self.store.newest(None, 100).unwrap();
        all.reverse();
        assert_eq!(all.len(), count, "{all:#?}");
        all
    }
}

fn kit(t: &Traffic) -> Kit {
    // Whoever runs the tests can have a proxy.
    let (one, two) = (t.clone().beside_proxy(false), t.wire());
    Kit::with(move || Arc::new(one.clone()), move |mut c| {
        c.wire = Some(two.clone());
        c
    })
}

fn holds(all: &[u8], part: &str) -> bool {
    all.windows(part.len()).any(|w| w == part.as_bytes())
}

/// All the ways in which a secret can stand somewhere.
fn forms(secret: &str) -> Vec<String> {
    let json = json!(secret).to_string();
    let percent: String = secret.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    let mut all = vec![secret.to_string(), json[1..json.len() - 1].into(), percent.clone(), percent.replace("%20", "+").replace("%2D", "-"), BASE64_STANDARD.encode(secret)];
    all.push(BASE64_STANDARD.encode(format!("me:{secret}")));
    all
}

fn zipped(text: &str) -> Vec<u8> {
    let mut z = GzEncoder::new(vec![], Compression::default());
    z.write_all(text.as_bytes()).unwrap();
    z.finish().unwrap()
}

fn body(b: &Body) -> &str {
    match b {
        Body::Text(t) => t,
        Body::Not(why) => why,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn traffic_is_recorded_without_secrets() {
    // It repeats all that it got, as test servers do, and has secrets of its own.
    let echo = |r: &[u8]| {
        let got = text(r);
        let page = json!({"title": "A plain word", "session_token": JSON, "echo": got, "headers": {"Cookie": format!("sid={COOKIE}")}});
        let head = format!("Content-Encoding: gzip\r\nSet-Cookie: sid={COOKIE}; Path=/\r\nX-Api-Key: {KEY}\r\n");
        if got.contains("identity") {
            return answer("text/plain", &format!("Set-Cookie: sid={COOKIE}\r\n"), format!("A plain word\npassword: {JSON}\n{got}").as_bytes());
        }
        answer("application/json", &head, &zipped(&page.to_string()))
    };
    let a = Authority::new();
    let (plain, tls) = (Server::plain(echo), Server::tls(a.server("localhost", 2090), echo));
    let p = place();
    let t = Traffic::new(&p.store).unwrap().trust(vec![a.root.clone()]);
    let kit = kit(&t);
    // In files, so that only the requests have them.
    let encoded = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
    std::fs::write(kit.project().join("zipped"), zipped(&json!({"user": "me", "password": ZIPPED}).to_string())).unwrap();
    kit.file("json", &json!({"user": "me", "login": {"password": JSON}}).to_string());
    kit.file("form", &format!("user=me&password={}", encoded(FORM)));
    let https = format!("https://localhost:{}", tls.port());
    kit.file("all.sh", &format!(
        "set -e\n\
         curl -sS --compressed -H 'Authorization: Bearer {KEY}' -b 'sid={COOKIE}' '{https}/one?api_key={KEY}&page=2' >/dev/null\n\
         curl -sS --compressed -u 'me:{BASIC}' --data @form {https}/two >/dev/null\n\
         curl -sS --compressed -H 'Content-Type: application/json' --data-binary @json {https}/three >/dev/null\n\
         curl -sS --compressed -H 'Content-Type: application/json' -H 'Content-Encoding: gzip' --data-binary @zipped {https}/four >/dev/null\n\
         curl -sS --compressed -F 'password={KEY}' -F 'note=hi' http://127.0.0.1:{}/five >/dev/null\n\
         env > env.txt\n\
         echo done\n", plain.port()
    ));
    let page = format!("http://127.0.0.1:{}/page?token={KEY}&x=1", plain.port());
    let run = kit.run(
        [calls(&[("WebFetch", json!({"url": page, "prompt": "What is there?"}))]), misan_testkit::says("a page"), calls(&[("Bash", json!({"command": "sh all.sh"}))])],
        [Answer::Yes, Answer::Yes],
    );
    let run = run.await;
    assert!(run.results.iter().all(|r| !r.error) && run.results[1].text.contains("done"), "{:?}", run.results);

    let all = p.kept(&t, 6);
    let addresses: Vec<_> = all.iter().map(|k| k.what.address.replace(&https, "S").replace(&format!("http://127.0.0.1:{}", plain.port()), "P")).collect();
    assert_eq!(addresses, ["P/page?token=[hidden]&x=1", "S/one?api_key=[hidden]&page=2", "S/two", "S/three", "S/four", "P/five"]);
    assert_eq!(all.iter().map(|k| k.by).collect::<Vec<_>>(), [By::Page, By::Command, By::Command, By::Command, By::Command, By::Command]);
    let session = all[0].session.clone().unwrap();
    for k in &all {
        assert_eq!((k.status, &k.what.outcome, k.session.as_ref()), (Some(200), &Outcome::Read, Some(&session)));
        // What is no secret is all there, also from inside of gzip.
        assert!(body(&k.what.got.body).contains("A plain word") && k.what.got.size > 0, "{k:#?}");
    }
    assert_eq!(body(&all[2].what.sent.body), "user=me&password=[hidden]");
    assert_eq!(body(&all[3].what.sent.body), r#"{"user":"me","login":{"password":"[hidden]"}}"#);
    assert_eq!(body(&all[4].what.sent.body), r#"{"user":"me","password":"[hidden]"}"#);
    // The server did get them.
    assert!(tls.heard().concat().contains(KEY) && plain.heard().concat().contains(KEY));

    let (saved, env) = (p.everything(), std::fs::read(kit.project().join("env.txt")).unwrap());
    assert!(holds(&saved, "A plain word") && holds(&env, "HTTPS_PROXY="));
    for secret in ALL {
        for form in forms(secret) {
            assert!(!holds(&saved, &form), "{form} was saved");
            assert!(!holds(&env, &form), "{form} is in the environment");
        }
    }
    assert_eq!(t.trouble(), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_get_the_way_to_the_proxy_and_nothing_else_changes() {
    let p = place();
    let t = Traffic::new(&p.store).unwrap();
    let kit = kit(&t);
    let print = "for n in http_proxy HTTPS_PROXY no_proxy SSL_CERT_FILE NODE_EXTRA_CA_CERTS GIT_SSL_CAINFO; do printenv $n; done; \
                 grep -c BEGIN $SSL_CERT_FILE; grep -c PRIVATE $SSL_CERT_FILE; printenv HTTPS_PROXY > proxy.txt";
    let run = kit.run([calls(&[("Bash", json!({"command": print}))])], [Answer::Yes]).await;
    let (shown, real) = (&run.results[0].text, std::fs::read_to_string(kit.project().join("proxy.txt")).unwrap());
    // The password is there for commands, and hidden from the model.
    let password = real.trim().split(':').nth(2).unwrap().split('@').next().unwrap();
    assert!(password.len() == 48 && !shown.contains(password) && shown.contains("[hidden: http_proxy]"), "{shown}");
    let files: Vec<_> = shown.lines().filter(|l| l.ends_with(".pem")).collect();
    assert!(files.len() == 3 && files.iter().all(|f| Path::new(f).starts_with(p.folder().canonicalize().unwrap())), "{shown}");
    // The file is gone with the session, and so is the proxy.
    assert!(!Path::new(files[0]).exists());
    let at = real.trim().split('@').nth(1).unwrap();
    until(|| std::net::TcpStream::connect(at).is_err());
    assert!(std::net::TcpStream::connect(at).is_err());

    // The prompt and the tools are as they were without it.
    struct Nothing;
    impl misan_harness::plugin::Plugin for Nothing {
        fn name(&self) -> &str {
            "nothing"
        }
        fn register(&self, _: &mut misan_harness::plugin::Registry) -> std::io::Result<()> {
            Ok(())
        }
    }
    let other = Kit::new(|| Arc::new(Nothing));
    let (with, without) = (kit.run([], []).await, other.run([], []).await);
    assert_eq!(with.tools, without.tools);
    let same = |t: &str, k: &Kit| t.replace(&k.project().display().to_string(), "").replace(&k.project().canonicalize().unwrap().display().to_string(), "");
    assert_eq!(same(&with.system, &kit), same(&without.system, &other));
}

#[derive(Default)]
struct Hears(Mutex<Vec<String>>);

#[tokio::test(flavor = "multi_thread")]
async fn what_is_not_read_or_refused_is_told_to_the_user_and_the_agent() {
    let (trusted, other) = (Authority::new(), Authority::new());
    let (good, bad) = (Server::tls(trusted.server("localhost", 2090), hello), Server::tls(other.server("localhost", 2090), hello));
    let p = place();
    let t = Traffic::new(&p.store).unwrap().trust(vec![trusted.root.clone()]);
    let heard = Arc::new(Hears::default());
    let (one, two, hears) = (t.clone().beside_proxy(false), t.wire(), heard.clone());
    let kit = Kit::with(move || Arc::new(one.clone()), move |mut c| {
        let hears = hears.clone();
        c.wire = Some(two.clone());
        c.options.events = Some(Listener::new(move |e: &Event| {
            if let Event::Plugin { text, .. } = e {
                hears.0.lock().unwrap().push(text.clone());
            }
        }));
        c
    });
    kit.file("root.pem", &misan_plugin_traffic::proxy::pem(&trusted.root));
    let command = format!(
        "curl -sS https://localhost:{} || true; curl -sS --cacert root.pem https://localhost:{1} || true; sleep 0.3; curl -sS --cacert root.pem https://localhost:{1}",
        bad.port(), good.port()
    );
    let run = kit.run([calls(&[("Bash", json!({"command": command}))])], [Answer::Yes]).await;
    assert!(run.results[0].text.contains("hello"), "{:?}", run.results);
    let (user, agent) = (heard.0.lock().unwrap().join("\n"), run.notes.join("\n"));
    for told in [user, agent] {
        assert!(told.contains(&format!("The certificate of localhost:{} was refused", bad.port())), "{told}");
        assert!(told.contains(&format!("the certificate of the traffic recording for localhost:{}", good.port())), "{told}");
    }
    let outcomes: Vec<_> = p.kept(&t, 3).into_iter().map(|k| k.what.outcome).collect();
    assert!(matches!(&outcomes[..], [Outcome::Failed(_), Outcome::Unreadable(_), Outcome::Unreadable(_)]), "{outcomes:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_can_not_reach_what_is_recorded() {
    let p = place();
    let t = Traffic::new(&p.store).unwrap();
    let file = p.folder().join("bodies/1-a-sent.txt");
    std::fs::write(&file, "what somebody did").unwrap();
    let kit = kit(&t);
    let run = kit.run([calls(&[("Read", json!({"file_path": file})), ("Bash", json!({"command": format!("cat '{}'", file.display())}))])], [Answer::Yes, Answer::Yes]).await;
    assert!(run.results.iter().all(|r| r.error && !r.text.contains("somebody")), "{:?}", run.results);
    // Nor may it lie in the project.
    let inside = Store::open(&Database::open(p.place.clone()).unwrap(), &kit.project().join("traffic")).unwrap();
    let mut c = misan_harness::session::Config::new(Arc::new(No), misan_harness::settings::Settings::new(&kit.project()).unwrap(), Arc::new(No));
    Traffic::new(&inside).unwrap().offer(&mut c);
    assert!(misan_harness::session::start(c).await.is_err_and(|e| e.to_string().contains("must not lie in the project")));
}

/// To go around it could mean no network, or be what a company forbids.
#[tokio::test(flavor = "multi_thread")]
async fn commands_keep_a_proxy_that_the_user_has_and_the_user_hears_that_they_are_not_recorded() {
    let p = place();
    let t = Traffic::new(&p.store).unwrap().beside_proxy(true);
    let server = Server::plain(hello);
    let heard = Arc::new(Hears::default());
    let (one, two, hears) = (t.clone(), t.wire(), heard.clone());
    let kit = Kit::with(move || Arc::new(one.clone()), move |mut c| {
        let hears = hears.clone();
        c.wire = Some(two.clone());
        c.options.events = Some(Listener::new(move |e: &Event| {
            if let Event::Plugin { text, .. } = e {
                hears.0.lock().unwrap().push(text.clone());
            }
        }));
        c
    });
    let mine = std::env::var("HTTPS_PROXY").unwrap_or_default();
    let url = format!("http://127.0.0.1:{}/page", server.port());
    let calls = calls(&[
        ("Bash", json!({"command": "printenv HTTPS_PROXY > theirs.txt; printenv SSL_CERT_FILE | grep -c traffic; true"})),
        ("WebFetch", json!({"url": url, "prompt": "What is there?"})),
    ]);
    let run = kit.run([calls, misan_testkit::says("a page")], [Answer::Yes, Answer::Yes]).await;
    assert!(run.results[0].text.trim().starts_with('0'), "{:?}", run.results);
    let theirs = std::fs::read_to_string(kit.project().join("theirs.txt")).unwrap();
    assert!(!theirs.contains("misan:") && (theirs.trim() == mine || theirs.is_empty()));
    assert!(heard.0.lock().unwrap().iter().any(|t| t.contains("requests of commands are not recorded")), "{:?}", heard.0);
    // What the harness asks itself still is.
    assert_eq!(p.kept(&t, 1)[0].by, By::Page);

    // Without its proxy a gate would let everything through, so no session starts.
    struct Lets;
    impl misan_plugin_traffic::proxy::Gate for Lets {
        fn may<'a>(&'a self, _: &'a misan_plugin_traffic::proxy::Wanted) -> futures::future::BoxFuture<'a, Result<misan_plugin_traffic::proxy::To, String>> {
            Box::pin(async { Err("no".into()) })
        }
    }
    let mut c = misan_harness::session::Config::new(Arc::new(No), misan_harness::settings::Settings::new(&kit.project()).unwrap(), Arc::new(No));
    Traffic::new(&p.store).unwrap().gate(Arc::new(Lets)).beside_proxy(true).offer(&mut c);
    assert!(misan_harness::session::start(c).await.is_err_and(|e| e.to_string().contains("can't be checked")));
}

/// A company can have certificates of its own, which only the variables of the user name.
#[tokio::test(flavor = "multi_thread")]
async fn commands_go_on_trusting_what_the_user_named() {
    // The variables hold for a whole program, so this runs once more in one of its own.
    if std::env::var_os("TRAFFIC_COMPANY").is_none() {
        let (a, dir) = (Authority::new(), tempfile::tempdir().unwrap());
        let server = Server::tls(a.server("localhost", 2090), hello);
        let file = dir.path().join("company.pem");
        std::fs::write(&file, misan_plugin_traffic::proxy::pem(&a.root)).unwrap();
        // An odd one among them must not keep the session from starting, nor may something that is no file.
        let odd = misan_plugin_traffic::proxy::pem(&a.root) + "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
        std::fs::write(&file, odd).unwrap();
        #[cfg(unix)]
        assert!(std::process::Command::new("mkfifo").arg(dir.path().join("missing.pem")).status().unwrap().success());
        for variable in ["REQUESTS_CA_BUNDLE", "NOT_KNOWN"] {
            let mut again = std::process::Command::new(std::env::current_exe().unwrap());
            again.args(["commands_go_on_trusting_what_the_user_named", "--exact"]).env("TRAFFIC_COMPANY", server.port().to_string());
            // Any of them holds for all commands. One that can't be read keeps nothing from starting.
            again.env_remove("REQUESTS_CA_BUNDLE").env("CURL_CA_BUNDLE", dir.path().join("missing.pem")).env(variable, &file);
            let done = again.output().unwrap();
            assert_eq!(done.status.success(), variable == "REQUESTS_CA_BUNDLE", "{}", text(&done.stdout));
        }
        return;
    }
    let p = place();
    let kit = kit(&Traffic::new(&p.store).unwrap());
    let url = format!("https://localhost:{}/", std::env::var("TRAFFIC_COMPANY").unwrap());
    let run = kit.run([calls(&[("Bash", json!({"command": format!("curl -sS {url}")}))])], [Answer::Yes]).await;
    assert!(run.results[0].text.contains("hello"), "{:?}", run.results);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_with_the_key_of_the_user_is_recorded_without_it() {
    use misan_plugin_keyed_requests::{KeyedRequests, Service};
    const PATH_KEY: &str = "Zebra-77:stripes/and more";
    // It says that it closes its line, or the second request can go to the old one.
    let server = Server::plain(|r| answer("text/plain", "Connection: close\r\n", &[b"A plain word\n", r].concat()));
    let p = place();
    let t = Traffic::new(&p.store).unwrap();
    let base = format!("http://127.0.0.1:{}", server.port());
    let (two, wire) = (t.clone(), t.wire());
    let services = vec![Service::in_path("bot", &base, "/bot{key}", "NONE").unwrap().key(PATH_KEY), Service::bearer("api", &base, "NONE").unwrap().key(PATH_KEY)];
    let kit = Kit::with(move || Arc::new(KeyedRequests::new(services.clone())), move |mut c| {
        c.wire = Some(wire.clone());
        c.plugins.push(Arc::new(two.clone().beside_proxy(false)));
        c
    });
    let ask = |service: &str| ("ApiRequest", json!({"service": service, "path": "/me"}));
    let run = kit.run([calls(&[ask("bot"), ask("api")])], [Answer::Yes, Answer::Yes]).await;
    assert!(run.results.iter().all(|r| !r.error), "{:?}", run.results);
    let all = p.kept(&t, 2);
    assert!(all.iter().all(|k| k.by == By::Service && k.status == Some(200) && body(&k.what.got.body).contains("A plain word")), "{all:#?}");
    let saved = p.everything();
    forms(PATH_KEY).iter().for_each(|f| assert!(!holds(&saved, f), "{f}"));
}

/// Neither a model nor a user.
struct No;

impl misan_harness::model::Model for No {
    fn name(&self) -> &str {
        "no"
    }
    fn reply<'a>(
        &'a self, _: misan_harness::model::Request<'a>, _: &'a mut misan_harness::model::Heard<'a>,
    ) -> futures::future::BoxFuture<'a, Result<misan_harness::model::Reply, misan_harness::model::ModelError>> {
        panic!("it was asked")
    }
}

impl misan_harness::guard::Approver for No {
    fn ask<'a>(&'a self, _: &'a misan_harness::guard::Question) -> futures::future::BoxFuture<'a, Answer> {
        Box::pin(async { Answer::No })
    }
    fn choose<'a>(&'a self, _: &'a [misan_harness::guard::Choice]) -> futures::future::BoxFuture<'a, Option<Vec<String>>> {
        Box::pin(async { None })
    }
}
