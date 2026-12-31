//! The only way out of a test. Whatever a tool or a command in the container wants to reach comes by here as a request of HTTP, and is
//! sent from here if it goes to a target of the frozen list. The gate looks up names itself and connects only to the addresses that the
//! user saw, so nothing that a name leads to later is reached.

use crate::area::Area;
use crate::resolve::Resolver;
use crate::targets::{Frozen, Host, Pinned, PinnedPorts, Ports, Target};
use misan_harness::local::is_public;
use misan_harness::plugin::Events;
use misan_harness::wire;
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
    list: Vec<Pinned>,
    ports: Vec<PinnedPorts>,
    areas: Vec<Area>,
    except: Vec<Area>,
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
    /// Ports that a command connected to since somebody last asked.
    opened: Mutex<BTreeSet<Ports>>,
    /// When the next one may go out.
    next: tokio::sync::Mutex<Option<Instant>>,
    busy: Semaphore,
    events: Mutex<Option<Events>>,
    /// What the user heard already.
    told: Mutex<BTreeSet<String>>,
}

impl Gate {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(list: Frozen, scan: Option<u32>, resolver: Arc<dyn Resolver>, roots: Vec<Certificate>, most: Option<u32>, pace: Option<u32>) -> Gate {
        // A little more than the even part, since what goes out evenly need not arrive so.
        let apart = pace.map_or(Duration::ZERO, |n| Duration::from_secs(1).mul_f64(1.05) / n.max(1));
        let (used, next, busy) = (Mutex::new(0), Default::default(), Semaphore::new(AT_ONCE));
        let between = scan.map_or(Duration::ZERO, |n| Duration::from_secs(1) / n.max(1));
        let (list, ports, areas, except, connecting) = (list.targets, list.ports, list.areas, list.except, Semaphore::new(CONNECTING));
        Gate { list, ports, areas, except, between, begins: Default::default(), connecting, resolver, roots, most, apart, answered: Mutex::default(), opened: Mutex::default(), used, next, busy, events: Mutex::default(), told: Mutex::default() }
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

    pub fn areas(&self) -> &[Area] {
        &self.areas
    }

    /// Whether this host is in an area, and nothing takes it out.
    fn is_in_area(&self, host: &Host) -> bool {
        let is_in = |a: &Area| match host {
            Host::Name(n) => a.has_name(n),
            Host::Address(at) => a.has_address(*at),
        };
        self.areas.iter().any(is_in) && !self.except.iter().any(is_in)
    }

    /// The targets with how many requests each of them answered, and then those of the areas that did.
    pub fn coverage(&self) -> Vec<(String, u32)> {
        let answered = self.answered.lock().unwrap_or_else(PoisonError::into_inner);
        let others = answered.iter().filter(|(t, _)| !self.targets().any(|l| l == *t)).map(|(t, n)| (t.to_string(), *n));
        self.targets().map(|t| (t.to_string(), answered.get(t).copied().unwrap_or(0))).chain(others).collect()
    }

    /// The ports that commands connected to since the last time that this was asked. The harness itself saw them open.
    pub fn opened(&self) -> BTreeSet<Ports> {
        std::mem::take(&mut self.opened.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Whether this address leads to a target. Asks nobody.
    pub fn is_target(&self, url: &Url) -> bool {
        Target::of(url).is_ok_and(|t| self.targets().any(|l| *l == t) || self.is_in_area(&t.host))
    }

    /// Whether this name is that of a target.
    pub fn is_name_of_target(&self, name: &str) -> bool {
        self.targets().any(|t| t.name() == Some(name)) || self.ports().any(|p| matches!(&p.host, Host::Name(n) if n == name))
            || self.is_in_area(&Host::Name(name.into()))
    }

    /// The same for an address by itself, without a name that leads there.
    pub fn is_address_of_target(&self, address: IpAddr) -> bool {
        self.targets().any(|t| t.host == Host::Address(address)) || self.is_in_area(&Host::Address(address))
    }

    /// Whether commands may connect to this port in any way, once the user agreed to that.
    pub fn is_open_port(&self, host: &Host, port: u16) -> bool {
        self.ports().any(|p| p.host == *host && (p.from..=p.to).contains(&port)) || self.is_in_area(host)
    }

    /// The target that this leads to, or why it is refused. `changes` says that the call was announced to change something, which the user
    /// then agreed to.
    pub fn check(&self, s: &Sending, changes: bool) -> Result<(Target, Option<&Pinned>), String> {
        let target = Target::of(&s.url).map_err(|e| format!("Nothing was sent: {e}."))?;
        let pinned = self.list.iter().find(|p| p.target == target);
        if pinned.is_none() && !self.is_in_area(&target.host) {
            let all: Vec<_> = self.targets().map(Target::to_string).chain(self.areas.iter().map(Area::to_string)).collect();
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
        Ok((target, pinned))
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

    /// Connects to a port of the list for a command whose user agreed to that. The host has to stand there letter by letter.
    pub async fn connect(&self, host: &str, port: u16) -> Result<TcpStream, No> {
        let plain = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
        let is = |h: &Host| match h {
            Host::Name(n) => plain.eq_ignore_ascii_case(n),
            Host::Address(a) => plain.parse() == Ok(*a),
        };
        let found = self.ports.iter().find(|p| is(&p.ports.host) && (p.ports.from..=p.ports.to).contains(&port));
        // By the same rules as for a request, so that no other form of an address gets through.
        let in_area = || format!("http://{host}:{port}").parse::<Target>().ok().map(|t| t.host).filter(|h| self.is_in_area(h));
        let Some((to, pinned)) = found.map(|f| (f.ports.host.clone(), Some(&*f.addresses))).or_else(|| Some((in_area()?, None))) else {
            let all: Vec<_> = self.ports().map(Ports::to_string).chain(self.areas.iter().map(Area::to_string)).collect();
            return Err(No::Refused(format!("Nothing was sent: port {port} of {host} is not on the user's list. On it are {}.", all.join(", "))));
        };
        let _busy = self.connecting.acquire().await.map_err(|e| No::Refused(e.to_string()))?;
        let addresses = self.addresses(&to, pinned).await?;
        Self::turn_of(&self.begins, self.between).await;
        let mut why = String::new();
        for a in addresses {
            match tokio::time::timeout(PORT, TcpStream::connect(SocketAddr::new(a, port))).await {
                Ok(Ok(s)) => {
                    self.opened.lock().unwrap_or_else(PoisonError::into_inner).insert(Ports { host: to, from: port, to: port });
                    return Ok(s);
                }
                Ok(Err(e)) => why = format!("{:?}", e.kind()),
                Err(_) => why = "no answer".into(),
            }
        }
        Err(No::Failed(format!("Port {port} of {host} can't be reached: {why}.")))
    }

    /// Asks for records of a name on the list.
    pub(crate) async fn records(&self, name: &str, kind: crate::resolve::Kind) -> Result<Vec<String>, String> {
        if !self.is_name_of_target(name) {
            return Err(format!("{name} is not the name of a target"));
        }
        self.count()?;
        self.turn().await;
        self.resolver.records(name, kind).await
    }

    /// The addresses of the target that count now. One that the user did not see is never among them.
    async fn addresses(&self, host: &Host, pinned: Option<&[IpAddr]>) -> Result<Vec<IpAddr>, No> {
        let name = match host {
            // One that is taken out was refused before.
            Host::Address(a) => return Ok(vec![*a]),
            Host::Name(name) => name,
        };
        let now = self.resolver.addresses(name).await.map_err(|e| No::Failed(format!("The name {name} can't be looked up now: {e}.")))?;
        let Some(pinned) = pinned else {
            // Nobody saw these before. A name of the user can lead to a server that is rented, but one that leads into a network around this
            // computer could open what nobody meant, so that has to be named.
            let is_except = |a: &IpAddr| self.except.iter().any(|e| e.has_address(*a));
            let may = |a: &IpAddr| !is_except(a) && (is_public(*a) || self.areas.iter().any(|r| r.has_address(*a)));
            let good: Vec<IpAddr> = now.iter().copied().filter(may).collect();
            if good.is_empty() {
                let to = now.iter().map(IpAddr::to_string).collect::<Vec<_>>().join(", ");
                let text = format!("{name} is in an area of the test, but leads to {}, where the test may not go. To test that too, name its addresses.", if to.is_empty() { "nothing" } else { &to });
                self.tell(&text, "leads elsewhere");
                return Err(No::Refused(format!("Nothing was sent. The user was told: {text}")));
            }
            return Ok(good);
        };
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
        let (target, pinned) = self.check(s, changes).map_err(No::Refused)?;
        let mut headers = HeaderMap::new();
        for (name, value) in &s.headers {
            let wrong = |_| No::Refused(format!("Nothing was sent: {name:?} is no valid header."));
            headers.append(HeaderName::try_from(name).map_err(|_| wrong(()))?, HeaderValue::try_from(value).map_err(|_| wrong(()))?);
        }
        let method = Method::from_bytes(s.method.as_bytes()).map_err(|e| No::Refused(e.to_string()))?;
        self.count().map_err(No::Refused)?;
        let _busy = self.busy.acquire().await.map_err(|e| No::Refused(e.to_string()))?;
        // First, since a server of names can take its time, and then several would go out together.
        let addresses = self.addresses(&target.host, pinned.map(|p| &*p.addresses)).await?;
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
        // Whoever records the web requests of the session hears of these too.
        let request = request.build().map_err(failed)?;
        let mut r = wire::send(wire::Part::Page, &client, request).await.map_err(failed)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::Assets;
    use crate::resolve::System;

    #[tokio::test]
    async fn a_port_that_was_open_is_told_once_and_a_closed_one_never() {
        let bind = || std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (there, port_of) = (bind(), |l: &std::net::TcpListener| l.local_addr().unwrap().port());
        let (open, closed) = (port_of(&there), port_of(&bind()));
        let pin = |p: u16| PinnedPorts { ports: format!("tcp://127.0.0.1:{p}").parse().unwrap(), addresses: vec!["127.0.0.1".parse().unwrap()] };
        let list = Frozen { targets: vec![], ports: vec![pin(open), pin(closed)], areas: vec![], except: vec![] };
        let gate = Gate::new(list, None, Arc::new(System::default()), vec![], None, None);
        assert!(gate.connect("127.0.0.1", open).await.is_ok() && gate.connect("127.0.0.1", closed).await.is_err());
        let all = gate.opened();
        assert!(all.len() == 1 && gate.opened().is_empty(), "{all:?}");
        let mut assets = Assets::default();
        all.iter().for_each(|p| assets.open(&gate, p));
        let got: Vec<_> = assets.all.iter().map(|a| (a.kind, a.name.clone(), a.is_target)).collect();
        assert_eq!(got, [("address", "127.0.0.1".into(), false), ("service", format!("tcp://127.0.0.1:{open}"), true)]);
    }
}
