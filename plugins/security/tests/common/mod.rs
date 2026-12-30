//! What the tests share: servers on this computer that count who connects, names that lead where a test wants, and a test that a made-up
//! user agreed to. Nothing here ever leaves this computer.
#![allow(dead_code)]

use futures::future::BoxFuture;
use misan_database::{testing, Database};
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::plugin::Plugin;
use misan_harness::session::Config;
use misan_plugin_goals::{Budget, Goals, NewTask, Proof, TaskId};
use misan_plugin_security::{Kind, Resolver, Security, Targets, Test};
use misan_testkit::Kit;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A key that nobody has. It must never be saved anywhere.
pub const KEY: &str = "sk-ant-api03-MADEUPMADEUPMADEUPMADEUP0123456789";

pub struct Asked {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Asked {
    pub fn header(&self, name: &str) -> &str {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map_or("", |(_, v)| v)
    }
}

/// The status, headers and body of an answer.
pub type Answered = (u16, Vec<(&'static str, String)>, String);

pub fn html(body: impl Into<String>) -> Answered {
    (200, vec![("Content-Type", "text/html".into())], body.into())
}

pub fn text(body: impl Into<String>) -> Answered {
    (200, vec![("Content-Type", "text/plain".into())], body.into())
}

pub fn missing() -> Answered {
    (404, vec![], "not here".into())
}

/// A server on this computer.
pub struct Server {
    pub at: SocketAddr,
    connections: Arc<AtomicUsize>,
    pub asked: Arc<Mutex<Vec<String>>>,
}

impl Server {
    pub fn new(answer: impl Fn(&Asked) -> Answered + Send + Sync + 'static) -> Server {
        Server::on("127.0.0.1:0", answer)
    }

    pub fn on(place: &str, answer: impl Fn(&Asked) -> Answered + Send + Sync + 'static) -> Server {
        Server::with(place, None, answer)
    }

    /// One that encrypts, with a certificate for these names, and the authority to trust for it.
    pub fn encrypted(names: &[&str], answer: impl Fn(&Asked) -> Answered + Send + Sync + 'static) -> (Server, String) {
        let mut p = rcgen::CertificateParams::new(vec![]).unwrap();
        p.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        p.distinguished_name.push(rcgen::DnType::CommonName, "Practice authority");
        let key = rcgen::KeyPair::generate().unwrap();
        let authority = p.self_signed(&key).unwrap().pem();
        let issuer = rcgen::Issuer::new(p, key);
        let own = rcgen::KeyPair::generate().unwrap();
        let mut c = rcgen::CertificateParams::new(names.iter().map(|n| n.to_string()).collect::<Vec<_>>()).unwrap();
        (c.not_before, c.not_after) = (rcgen::date_time_ymd(2026, 1, 1), rcgen::date_time_ymd(2126, 1, 20));
        let c = c.signed_by(&own, &issuer).unwrap();
        let key = rustls::pki_types::PrivatePkcs8KeyDer::from(own.serialize_der());
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap();
        let config = config.with_no_client_auth().with_single_cert(vec![c.der().clone()], key.into()).unwrap();
        (Server::with("127.0.0.1:0", Some(Arc::new(config)), answer), authority)
    }

    fn with(place: &str, tls: Option<Arc<rustls::ServerConfig>>, answer: impl Fn(&Asked) -> Answered + Send + Sync + 'static) -> Server {
        let listener = TcpListener::bind(place).unwrap();
        let server = Server { at: listener.local_addr().unwrap(), connections: Arc::default(), asked: Arc::default() };
        let (count, asked, answer) = (server.connections.clone(), server.asked.clone(), Arc::new(answer));
        std::thread::spawn(move || {
            for line in listener.incoming().flatten() {
                count.fetch_add(1, Ordering::SeqCst);
                let (asked, answer, tls) = (asked.clone(), answer.clone(), tls.clone());
                std::thread::spawn(move || {
                    let _ = line.set_read_timeout(Some(Duration::from_secs(20)));
                    match tls {
                        None => serve(line, &asked, &*answer),
                        Some(c) => serve(rustls::StreamOwned::new(rustls::ServerConnection::new(c).unwrap(), line), &asked, &*answer),
                    }
                });
            }
        });
        server
    }

    pub fn port(&self) -> u16 {
        self.at.port()
    }

    /// How often anyone connected, also without sending anything.
    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

fn serve(line: impl Read + Write, asked: &Mutex<Vec<String>>, answer: &dyn Fn(&Asked) -> Answered) -> Option<()> {
    let mut from = BufReader::new(line);
    let mut first = String::new();
    from.read_line(&mut first).ok().filter(|n| *n > 0)?;
    let mut words = first.split_whitespace().map(String::from);
    let mut a = Asked { method: words.next()?, path: words.next()?, headers: vec![], body: String::new() };
    loop {
        let mut one = String::new();
        from.read_line(&mut one).ok()?;
        let Some((n, v)) = one.trim_end().split_once(':') else { break };
        a.headers.push((n.into(), v.trim().into()));
    }
    let mut body = vec![0; a.header("content-length").parse().unwrap_or(0)];
    from.read_exact(&mut body).ok()?;
    a.body = String::from_utf8_lossy(&body).into_owned();
    asked.lock().unwrap().push(format!("{} {}", a.method, a.path));
    let (status, headers, body) = answer(&a);
    let mut out = format!("HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
    headers.iter().for_each(|(n, v)| out += &format!("{n}: {v}\r\n"));
    let to = from.get_mut();
    to.write_all(format!("{out}\r\n").as_bytes()).ok()?;
    if a.method != "HEAD" {
        to.write_all(body.as_bytes()).ok()?;
    }
    to.flush().ok()
}

/// Names as a test wants them.
#[derive(Default)]
pub struct Names {
    addresses: Mutex<HashMap<String, Vec<IpAddr>>>,
    records: Mutex<HashMap<(String, String), Vec<String>>>,
    pub looked_up: AtomicUsize,
}

impl Names {
    pub fn lead(&self, name: &str, to: &[&str]) {
        self.addresses.lock().unwrap().insert(name.into(), to.iter().map(|a| a.parse().unwrap()).collect());
    }

    pub fn record(&self, name: &str, kind: Kind, values: &[&str]) {
        self.records.lock().unwrap().insert((name.into(), kind.to_string()), values.iter().map(|v| v.to_string()).collect());
    }
}

impl Resolver for Names {
    fn addresses<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Vec<IpAddr>, String>> {
        self.looked_up.fetch_add(1, Ordering::SeqCst);
        let found = self.addresses.lock().unwrap().get(name).cloned().ok_or_else(|| "no such name".to_string());
        Box::pin(async { found })
    }
    fn records<'a>(&'a self, name: &'a str, kind: Kind) -> BoxFuture<'a, Result<Vec<String>, String>> {
        let found = self.records.lock().unwrap().get(&(name.to_string(), kind.to_string())).cloned().unwrap_or_default();
        Box::pin(async { Ok(found) })
    }
}

/// A user who gives one answer to all, and remembers what they were asked.
pub struct Window(pub Answer, pub Mutex<Vec<Question>>);

impl Window {
    pub fn says(answer: Answer) -> Window {
        Window(answer, Mutex::default())
    }
}

impl Approver for Window {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        self.1.lock().unwrap().push(q.clone());
        Box::pin(async { self.0.clone() })
    }
}

/// A goal of the user for one test.
pub fn goal(goals: &Goals) -> TaskId {
    static NUMBER: AtomicUsize = AtomicUsize::new(0);
    let new = NewTask {
        alone: false, outside: false, network: false,
        by: format!("test {}", NUMBER.fetch_add(1, Ordering::SeqCst)),
        project: "/p".into(),
        title: "Look for weaknesses".into(),
        goals: vec![("Look for weaknesses".into(), Proof::Judged)],
        criteria: vec![],
        frozen: vec![],
        budget: Budget::default(),
        reads: vec![],
    };
    goals.add(&new).unwrap()
}

/// A home with its list and its database, and where names lead.
pub struct Home {
    pub dir: tempfile::TempDir,
    pub targets: Targets,
    pub db: Database,
    pub names: Arc<Names>,
}

impl Home {
    pub fn new(targets: &[&str]) -> Home {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let list = Targets::in_home(&home);
        list.turn(true).unwrap();
        for t in targets {
            list.add(t.parse().unwrap()).unwrap();
        }
        let db = Database::open(testing::place(&home.join("database"))).unwrap();
        Home { dir, targets: list, db, names: Arc::default() }
    }

    pub fn security(&self) -> Security {
        Security::new(self.targets.clone(), self.db.clone(), None).resolver(self.names.clone())
    }

    pub fn goals(&self) -> Goals {
        Goals::open(&self.db).unwrap()
    }

    /// A new one.
    pub fn goal(&self) -> TaskId {
        goal(&self.goals())
    }

    pub async fn begin(&self) -> Test {
        self.security().begin(&Window::says(Answer::Yes), &self.goals(), self.goal()).await.unwrap()
    }

    /// Runs each session of the kit as a test of its own that the user agreed to.
    pub fn kit(&self, make: impl Fn(Security) -> Security + 'static, change: impl Fn(Config) -> Config + 'static) -> Kit {
        self.kit_in(None, make, change)
    }

    pub fn kit_in(
        &self,
        room: Option<misan_plugin_containers::Room>,
        make: impl Fn(Security) -> Security + 'static,
        change: impl Fn(Config) -> Config + 'static,
    ) -> Kit {
        let (targets, db, names, goals) = (self.targets.clone(), self.db.clone(), self.names.clone(), self.goals());
        let begin = move || {
            let security = make(Security::new(targets.clone(), db.clone(), room.clone()).resolver(names.clone()));
            // The kit makes its plugins in the middle of async work, where nothing may wait. So this gets a thread of its own.
            let goals = goals.clone();
            let test = std::thread::scope(|s| {
                let work = || {
                    let r = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                    r.block_on(security.begin(&Window::says(Answer::Yes), &goals, goal(&goals))).unwrap()
                };
                s.spawn(work).join().unwrap()
            });
            Arc::new(test) as Arc<dyn Plugin>
        };
        Kit::with(begin, change)
    }
}

/// Lets the agent call these without a question, as a user can set it.
pub fn allowed(tools: &'static [&'static str]) -> impl Fn(Config) -> Config {
    move |mut c| {
        for t in tools {
            c.settings = c.settings.allow(t).unwrap();
        }
        c
    }
}
