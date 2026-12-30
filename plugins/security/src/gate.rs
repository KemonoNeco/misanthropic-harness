//! The way out of a test for the tools that the harness itself runs. A request comes here as HTTP and is sent from here.
//!
//! The gate has two modes, set once per test. Closed: it sends only to a target of the frozen list, looks up names itself and connects
//! only to the addresses that the user saw, so nothing that a name leads to later is reached. Open: the frozen list is the set of seeds
//! that the user started from, not a fence; any host the agent names is resolved fresh and reached, and what is touched is recorded in
//! the graph so that leads can be followed. Both modes keep the rate limits, ask before a request that changes something, and strip the
//! headers that say where a request goes.

use crate::resolve::Resolver;
use crate::targets::{Frozen, Host, Pinned, PinnedPorts, Ports, Target};
use misan_harness::plugin::Events;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::tls::TlsInfo;
use reqwest::{Certificate, Client, Method};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use tokio::time::Instant;
use url::Url;

const CONNECT: Duration = Duration::from_secs(10);
const WHOLE: Duration = Duration::from_secs(30);
const BODY: usize = 5 << 20;
/// As many wait for their answers at the same time.
const AT_ONCE: usize = 4;
const URL_BYTES: usize = 8_000;
/// How long a port gets to answer a command, and how many are waited for at the same time.
const PORT: Duration = Duration::from_secs(3);
const CONNECTING: usize = 64;

/// Headers that say to whom the request goes or how it is sent, which only the gate decides. One of them could lead a server in front of
/// the target to another one, or hide a second request in the first.
const OURS: &[&str] = &[
    "host", "connection", "content-length", "expect", "forwarded", "keep-alive", "proxy-authenticate", "proxy-authorization", "proxy-connection",
    "te", "trailer", "transfer-encoding", "upgrade", "x-forwarded-host", "x-forwarded-server", "x-host", "x-original-host", "x-rewrite-url",
    "x-original-url", "http2-settings",
];
/// With these, some servers take a GET for something else.
const OTHER_METHOD: &[&str] = &["x-http-method-override", "x-http-method", "x-method-override"];

/// Many servers take `_` in the name of a header for `-`.
fn is_among(name: &str, all: &[&str]) -> bool {
    all.contains(&&*name.trim().to_ascii_lowercase().replace('_', "-"))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sending {
    pub method: String,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Sending {
    pub fn get(url: Url) -> Sending {
        Sending { method: "GET".into(), url, headers: vec![], body: vec![] }
    }

    /// Whether this may change something, as far as its form says. What a server does with a GET, nobody knows.
    pub fn changes(&self) -> bool {
        !matches!(self.method.as_str(), "GET" | "HEAD" | "OPTIONS")
            || !self.body.is_empty()
            || self.headers.iter().any(|(n, _)| is_among(n, OTHER_METHOD))
    }
}

#[derive(Clone, Debug)]
pub struct Got {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// There was more, which was not loaded.
    pub cut: bool,
    /// Of the target itself, as DER.
    pub certificate: Option<Vec<u8>>,
}

impl Got {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum No {
    /// The gate didn't let it out. Nothing was sent.
    Refused(String),
    /// The target could not be reached, or broke off.
    Failed(String),
}

impl std::fmt::Display for No {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let (No::Refused(why) | No::Failed(why)) = self;
        f.write_str(why)
    }
}

pub struct Gate {
    /// Chooses between the two modes of the module doc: closed holds to the frozen list, open treats it as seeds and reaches any host.
    open: bool,
    list: Vec<Pinned>,
    ports: Vec<PinnedPorts>,
    /// Between two connections of commands, and when the next one may begin.
    between: Duration,
    begins: tokio::sync::Mutex<Option<Instant>>,
    connecting: Semaphore,
    resolver: Arc<dyn Resolver>,
    roots: Vec<Certificate>,
    most: Option<u32>,
    /// Between two requests.
    apart: Duration,
    used: Mutex<u32>,
    /// How many requests each target answered.
    answered: Mutex<BTreeMap<Target, u32>>,
    /// When the next one may go out.
    next: tokio::sync::Mutex<Option<Instant>>,
    busy: Semaphore,
    events: Mutex<Option<Events>>,
    /// What the user heard already.
    told: Mutex<BTreeSet<String>>,
}

impl Gate {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(list: Frozen, scan: Option<u32>, resolver: Arc<dyn Resolver>, roots: Vec<Certificate>, most: Option<u32>, pace: Option<u32>, open: bool) -> Gate {
        // A little more than the even part, since what goes out evenly need not arrive so.
        let apart = pace.map_or(Duration::ZERO, |n| Duration::from_secs(1).mul_f64(1.05) / n.max(1));
        let (used, next, busy) = (Mutex::new(0), Default::default(), Semaphore::new(AT_ONCE));
        let between = scan.map_or(Duration::ZERO, |n| Duration::from_secs(1) / n.max(1));
        let (list, ports, connecting) = (list.targets, list.ports, Semaphore::new(CONNECTING));
        Gate { open, list, ports, between, begins: Default::default(), connecting, resolver, roots, most, apart, answered: Mutex::default(), used, next, busy, events: Mutex::default(), told: Mutex::default() }
    }

    pub(crate) fn tells(&self, events: Events) {
        *self.events.lock().unwrap_or_else(PoisonError::into_inner) = Some(events);
    }

    /// Each text once, since a script can try the same a thousand times.
    pub(crate) fn tell(&self, text: &str, what: &str) {
        if !self.told.lock().unwrap_or_else(PoisonError::into_inner).insert(text.into()) {
            return;
        }
        if let Some(e) = &*self.events.lock().unwrap_or_else(PoisonError::into_inner) {
            e.tell(text, json!({ "security": what }));
        }
    }

    pub fn targets(&self) -> impl Iterator<Item = &Target> {
        self.list.iter().map(|p| &p.target)
    }

    /// The targets with how many requests each of them answered, and in the open mode also the others that did.
    pub fn coverage(&self) -> Vec<(String, u32)> {
        let answered = self.answered.lock().unwrap_or_else(PoisonError::into_inner);
        let others = answered.iter().filter(|(t, _)| !self.targets().any(|l| l == *t)).map(|(t, n)| (t.to_string(), *n));
        self.targets().map(|t| (t.to_string(), answered.get(t).copied().unwrap_or(0))).chain(others).collect()
    }

    /// Whether this address leads to a target. Asks nobody.
    pub fn is_target(&self, url: &Url) -> bool {
        Target::of(url).is_ok_and(|t| self.targets().any(|l| *l == t))
    }

    /// Whether this name is that of a target.
    pub fn is_name_of_target(&self, name: &str) -> bool {
        self.targets().any(|t| t.name() == Some(name)) || self.ports().any(|p| matches!(&p.host, Host::Name(n) if n == name))
    }

    /// Whether this request may be sent, or why it is refused. `changes` says that the call was announced to change something, which the
    /// user then agreed to. In closed mode the address has to be a target of the frozen list; in open mode any host that parses is let by.
    pub fn check(&self, s: &Sending, changes: bool) -> Result<(), String> {
        let target = Target::of(&s.url).map_err(|e| format!("Nothing was sent: {e}."))?;
        // The list is a fence only when closed. Open, it is the seeds the user began with, and leads off it are reached too.
        if !self.open && !self.list.iter().any(|p| p.target == target) {
            let all: Vec<_> = self.targets().map(Target::to_string).collect();
            return Err(format!(
                "Nothing was sent: {target} is not on the user's list of targets for this test. On it are {}. Only the user can change the list, \
                 for a new test. If this one should be tested, tell them.",
                all.join(", ")
            ));
        }
        if s.url.as_str().len() > URL_BYTES {
            return Err(format!("Nothing was sent: the address is longer than {URL_BYTES} bytes."));
        }
        if !matches!(s.method.as_str(), "GET" | "HEAD" | "OPTIONS" | "POST" | "PUT" | "PATCH" | "DELETE") {
            return Err(format!("Nothing was sent: the method {:?} is not possible here.", s.method));
        }
        if s.changes() && !changes {
            return Err(
                "Nothing was sent: only GET, HEAD and OPTIONS without a body go out unless the call says that it changes something. Set changes to \
                 true, and the user is asked."
                    .into(),
            );
        }
        if let Some((name, _)) = s.headers.iter().find(|(n, _)| is_among(n, OURS)) {
            return Err(format!("Nothing was sent: the header {name} is set by the harness, since it says where a request goes or how it is sent."));
        }
        Ok(())
    }

    /// Takes one from what the test may send.
    fn count(&self) -> Result<(), String> {
        let mut used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(most) = self.most.filter(|m| *used >= *m) {
            let text = format!("The {most} requests of this test are used up, so nothing more goes out. A new test needs a new yes.");
            self.tell(&text, "used up");
            return Err(text);
        }
        *used = used.saturating_add(1);
        Ok(())
    }

    /// Waits until the next request may go out.
    async fn turn(&self) {
        Self::turn_of(&self.next, self.apart).await;
    }

    async fn turn_of(next: &tokio::sync::Mutex<Option<Instant>>, apart: Duration) {
        let mut next = next.lock().await;
        if let Some(at) = *next {
            tokio::time::sleep_until(at).await;
        }
        *next = Some(Instant::now() + apart);
    }

    pub fn ports(&self) -> impl Iterator<Item = &Ports> {
        self.ports.iter().map(|p| &p.ports)
    }

    /// Connects to a host and port for a command whose user agreed to that. Closed, the port has to be on the list, letter by letter; open,
    /// any host and port is reached, the host resolved fresh.
    pub async fn connect(&self, host: &str, port: u16) -> Result<TcpStream, No> {
        let plain = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
        // Closed mode refuses an unlisted port before it takes a slot or waits.
        let found = if self.open {
            None
        } else {
            let is = |h: &Host| match h {
                Host::Name(n) => plain.eq_ignore_ascii_case(n),
                Host::Address(a) => plain.parse() == Ok(*a),
            };
            match self.ports.iter().find(|p| is(&p.ports.host) && (p.ports.from..=p.ports.to).contains(&port)) {
                Some(found) => Some(found),
                None => {
                    let all: Vec<_> = self.ports().map(Ports::to_string).collect();
                    return Err(No::Refused(format!("Nothing was sent: port {port} of {host} is not on the user's list. On it are {}.", all.join(", "))));
                }
            }
        };
        let _busy = self.connecting.acquire().await.map_err(|e| No::Refused(e.to_string()))?;
        let addresses = match found {
            Some(found) => self.addresses(&found.ports.host, &found.addresses).await?,
            // Open: the host may stand there as an address or as a name to look up now.
            None => {
                let h = if let Ok(a) = plain.parse::<IpAddr>() { Host::Address(a) } else { Host::Name(plain.to_string()) };
                self.addresses(&h, &[]).await?
            }
        };
        Self::turn_of(&self.begins, self.between).await;
        let mut why = String::new();
        for a in addresses {
            match tokio::time::timeout(PORT, TcpStream::connect(SocketAddr::new(a, port))).await {
                Ok(Ok(s)) => return Ok(s),
                Ok(Err(e)) => why = format!("{:?}", e.kind()),
                Err(_) => why = "no answer".into(),
            }
        }
        Err(No::Failed(format!("Port {port} of {host} can't be reached: {why}.")))
    }

    /// Asks for records of a name. Closed, it has to be a target; open, any name is looked up, so records can follow a lead.
    pub(crate) async fn records(&self, name: &str, kind: crate::resolve::Kind) -> Result<Vec<String>, String> {
        if !self.open && !self.is_name_of_target(name) {
            return Err(format!("{name} is not the name of a target"));
        }
        self.count()?;
        self.turn().await;
        self.resolver.records(name, kind).await
    }

    /// The addresses to reach now. Open, these are what the name leads to this moment. Closed, only those the user saw, so one that a name
    /// leads to later is never among them.
    async fn addresses(&self, host: &Host, pinned: &[IpAddr]) -> Result<Vec<IpAddr>, No> {
        let name = match host {
            Host::Address(a) => return Ok(vec![*a]),
            Host::Name(name) => name,
        };
        let now = self.resolver.addresses(name).await.map_err(|e| No::Failed(format!("The name {name} can't be looked up now: {e}.")))?;
        if self.open {
            // There is nothing pinned to hold a name to; the graph grows from where it leads now.
            return if now.is_empty() { Err(No::Failed(format!("The name {name} leads to no address now."))) } else { Ok(now) };
        }
        let same: Vec<IpAddr> = pinned.iter().filter(|a| now.contains(a)).copied().collect();
        if same.is_empty() {
            let list = |all: &[IpAddr]| all.iter().map(IpAddr::to_string).collect::<Vec<_>>().join(", ");
            let text = format!(
                "{} leads to {} now, and to {} when you agreed to the test. Nothing is sent there. If that is right, begin a new test.",
                name,
                if now.is_empty() { "nothing".into() } else { list(&now) },
                list(pinned)
            );
            self.tell(&text, "moved");
            return Err(No::Refused(format!("Nothing was sent. The user was told: {text}")));
        }
        Ok(same)
    }

    /// Sends this if it may go out. Redirects are not followed: where they lead is for a new request, with the same checks.
    pub async fn send(&self, s: &Sending, changes: bool) -> Result<Got, No> {
        self.check(s, changes).map_err(No::Refused)?;
        let target = Target::of(&s.url).map_err(|e| No::Refused(format!("Nothing was sent: {e}.")))?;
        // Open mode resolves the name fresh; closed mode holds it to the addresses the user saw.
        let pinned: Vec<IpAddr> = if self.open { vec![] } else { self.list.iter().find(|p| p.target == target).map(|p| p.addresses.clone()).unwrap_or_default() };
        let mut headers = HeaderMap::new();
        for (name, value) in &s.headers {
            let wrong = |_| No::Refused(format!("Nothing was sent: {name:?} is no valid header."));
            headers.append(HeaderName::try_from(name).map_err(|_| wrong(()))?, HeaderValue::try_from(value).map_err(|_| wrong(()))?);
        }
        let method = Method::from_bytes(s.method.as_bytes()).map_err(|e| No::Refused(e.to_string()))?;
        self.count().map_err(No::Refused)?;
        let _busy = self.busy.acquire().await.map_err(|e| No::Refused(e.to_string()))?;
        // First, since a server of names can take its time, and then several would go out together.
        let addresses = self.addresses(&target.host, &pinned).await?;
        self.turn().await;
        let failed = |e: reqwest::Error| No::Failed(format!("{} can't be reached: {}.", target, why(e)));
        // A new one each time, so that no connection outlives the check of its address.
        let places: Vec<_> = addresses.iter().map(|a| SocketAddr::new(*a, target.port)).collect();
        let mut client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .retry(reqwest::retry::never())
            .http1_only()
            .http1_max_headers(300)
            .pool_max_idle_per_host(0)
            .tls_info(true)
            .connect_timeout(CONNECT)
            .timeout(WHOLE)
            .user_agent("misan-security-test");
        if let Host::Name(name) = &target.host {
            client = client.resolve_to_addrs(name, &places);
        }
        if !self.roots.is_empty() {
            client = client.tls_certs_merge(self.roots.iter().cloned());
        }
        let client = client.build().map_err(failed)?;
        let mut url = s.url.clone();
        url.set_fragment(None);
        let mut request = client.request(method, url).headers(headers);
        if !s.body.is_empty() {
            request = request.body(s.body.clone());
        }
        let mut r = request.send().await.map_err(failed)?;
        *self.answered.lock().unwrap_or_else(PoisonError::into_inner).entry(target.clone()).or_default() += 1;
        let mut got = Got {
            status: r.status().as_u16(),
            headers: r.headers().iter().map(|(n, v)| (n.to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned())).collect(),
            body: vec![],
            cut: false,
            certificate: r.extensions().get::<TlsInfo>().and_then(|t| t.peer_certificate()).map(<[u8]>::to_vec),
        };
        while let Some(part) = r.chunk().await.map_err(|e| No::Failed(format!("{} broke off its answer: {}.", target, why(e))))? {
            let room = BODY - got.body.len();
            got.body.extend_from_slice(&part[..part.len().min(room)]);
            if part.len() > room {
                got.cut = true;
                break;
            }
        }
        Ok(got)
    }
}

fn why(e: reqwest::Error) -> String {
    let e = e.without_url();
    let mut last: &dyn std::error::Error = &e;
    while let Some(next) = last.source() {
        last = next;
    }
    last.to_string()
}
