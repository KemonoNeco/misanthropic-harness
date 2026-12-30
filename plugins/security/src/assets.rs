//! What a test knows to exist: names, addresses, services and endpoints, each with what it belongs to. Most of it is no target, and knowing
//! it allows nothing.

use crate::gate::Gate;
use crate::findings::hash;
use crate::store::{Map, Records};
use crate::targets::{address, is_name, Host, Ports, Target};
use misan_plugin_goals::{Find, Pointer, Tie};
use serde_json::Value;
use std::net::IpAddr;
use url::Url;

pub const NAME: &str = "domain";
pub const ADDRESS: &str = "address";
pub const SERVICE: &str = "service";
pub const ENDPOINT: &str = "endpoint";

#[derive(Clone, Debug, PartialEq)]
pub struct Asset {
    pub kind: &'static str,
    pub name: String,
    /// The kind and the name of what it belongs to.
    pub parent: Option<(&'static str, String)>,
    pub is_target: bool,
    pub about: String,
    /// The checksum of what was seen there, if somebody looked at it just now.
    pub seen: Option<String>,
}

impl Asset {
    /// As the map of the goal takes it. A service is a part of its host, and a name in a record only led to the next one.
    pub fn find(&self, open: bool) -> Find {
        let tie = if matches!(self.kind, NAME | ADDRESS) { Tie::FoundBy } else { Tie::PartOf };
        let ties = self.parent.iter().map(|(kind, name)| (tie, kind.to_string(), name.clone())).collect();
        Find { thing: Pointer { what: self.kind.into(), name: self.name.clone(), sum: self.seen.clone() }, ties, outside: !self.is_target && !open }
    }
}

/// Whether something in the map of a goal is a target of this test. An earlier test of the same goal can have had another list.
pub fn is_target(gate: &Gate, kind: &str, name: &str) -> bool {
    let is_url = |u: &str| Url::parse(u).is_ok_and(|u| gate.is_target(&u));
    match kind {
        NAME => gate.is_name_of_target(name),
        ADDRESS => gate.targets().any(|t| *t.address_or_name() == *name),
        SERVICE => is_url(name) || gate.ports().any(|p| p.to_string() == name),
        ENDPOINT => name.split_once(' ').is_some_and(|(_, u)| is_url(u)),
        _ => false,
    }
}

/// Puts the targets into the map, where they are the first leads, and says anew of what is there already whether this test may go there.
pub fn begins(records: &Records, map: &Map, gate: &Gate) -> Result<(), misan_database::Error> {
    let mut all = Assets::default();
    for t in gate.targets() {
        if let Ok(url) = Url::parse(&t.to_string()) {
            all.service(gate, &url, "");
        }
    }
    for p in gate.ports() {
        let host = match &p.host {
            Host::Name(n) => n.clone(),
            Host::Address(a) => a.to_string(),
        };
        let host = all.host(gate, &host, None, "");
        all.add(SERVICE, p.to_string(), host, true, "");
    }
    records.assets(map, &all.all, "the user")?;
    let known = map.task.view().graph()?.things;
    let ours = known.into_iter().filter(|t| [NAME, ADDRESS, SERVICE, ENDPOINT].contains(&t.what.as_str()));
    let changed = ours.filter_map(|t| {
        let outside = !map.open && !is_target(gate, &t.what, &t.name);
        (outside != t.outside).then(|| Find { thing: Pointer { what: t.what, name: t.name, sum: None }, ties: vec![], outside })
    });
    map.task.finds(map.node, &changed.collect::<Vec<_>>()).map(|_| ())
}

/// Assets in an order in which each comes after its parent, and each once.
#[derive(Default)]
pub struct Assets {
    pub all: Vec<Asset>,
}

impl Assets {
    fn add(&mut self, kind: &'static str, name: String, parent: Option<(&'static str, String)>, is_target: bool, about: &str) -> (&'static str, String) {
        if !self.all.iter().any(|a| a.kind == kind && a.name == name) {
            // One that would be its own parent stands alone.
            let parent = parent.filter(|p| *p != (kind, name.clone()));
            self.all.push(Asset { kind, name: name.clone(), parent, is_target, about: about.into(), seen: None });
        }
        (kind, name)
    }

    fn host(&mut self, gate: &Gate, host: &str, parent: Option<(&'static str, String)>, about: &str) -> Option<(&'static str, String)> {
        match host.parse::<IpAddr>() {
            Ok(a) => {
                let a = a.to_string();
                let is_target = gate.targets().any(|t| *t.address_or_name() == *a);
                Some(self.add(ADDRESS, a, parent, is_target, about))
            }
            Err(_) if is_name(host) => Some(self.add(NAME, host.into(), parent, gate.is_name_of_target(host), about)),
            Err(_) => None,
        }
    }

    /// Notes that somebody looked at this one, and what was there.
    pub fn looked(&mut self, kind: &str, name: &str, what: &[u8]) {
        if let Some(a) = self.all.iter_mut().find(|a| a.kind == kind && a.name == name) {
            a.seen = Some(hash(&String::from_utf8_lossy(what)));
        }
    }

    /// A name by itself.
    pub fn name(&mut self, gate: &Gate, name: &str) {
        self.host(gate, name, None, "");
    }

    /// What a record of a name leads to.
    pub fn below(&mut self, gate: &Gate, name: &str, found: &str, about: &str) {
        let above = self.host(gate, name, None, "");
        self.host(gate, found, above, about);
    }

    /// The service that an address leads to.
    pub fn service(&mut self, gate: &Gate, url: &Url, about: &str) {
        if let Ok(target) = Target::of(url) {
            let host = self.host(gate, &target.address_or_name(), None, "");
            self.add(SERVICE, target.to_string(), host, gate.is_target(url), about);
        }
    }

    /// What the agent found by itself, such as with a command: an address on the web, a port as `tcp://host:22`, or a host. `from` is the
    /// host that led there, so that the way to each lead can be seen later.
    pub fn found(&mut self, gate: &Gate, what: &str, method: Option<&str>, from: Option<&str>, about: &str) -> Result<(), String> {
        let wrong = || format!("{what:?} can't be recorded. Write it as https://example.com, tcp://example.com:22, or a plain name or address.");
        let above = match from {
            Some(f) => Some(self.host(gate, &f.trim().to_lowercase(), None, "").ok_or("from is the name or the address of a host.")?),
            None => None,
        };
        if what.starts_with("http://") || what.starts_with("https://") {
            let url = address(what)?;
            let target = Target::of(&url)?;
            if method.is_none() {
                let host = self.host(gate, &target.address_or_name(), above, "").ok_or_else(wrong)?;
                self.add(SERVICE, target.to_string(), Some(host), gate.is_target(&url), about);
                return Ok(());
            }
            return if self.url(gate, &url, method, above, about) { Ok(()) } else { Err(wrong()) };
        }
        if what.starts_with("tcp://") {
            let port: Ports = what.parse()?;
            if port.from != port.to {
                return Err("Record each open port by itself.".into());
            }
            let host = match &port.host {
                Host::Name(n) => n.clone(),
                Host::Address(a) => a.to_string(),
            };
            let host = self.host(gate, &host, above, "").ok_or_else(wrong)?;
            let is_target = gate.ports().any(|p| p.host == port.host && (p.from..=p.to).contains(&port.from));
            self.add(SERVICE, port.to_string(), Some(host), is_target, about);
            return Ok(());
        }
        self.host(gate, &what.to_lowercase(), above, about).map(|_| ()).ok_or_else(wrong)
    }

    /// An address on the web, with its service and its host. `method` is given for an endpoint.
    pub fn url(&mut self, gate: &Gate, url: &Url, method: Option<&str>, parent: Option<(&'static str, String)>, about: &str) -> bool {
        let Ok(target) = Target::of(url) else { return false };
        let Some(host) = self.host(gate, &target.address_or_name(), parent, "") else { return false };
        let is_target = gate.is_target(url);
        let service = self.add(SERVICE, target.to_string(), Some(host), is_target, "");
        if let Some(method) = method {
            self.add(ENDPOINT, format!("{method} {url}"), Some(service), is_target, about);
        }
        true
    }
}

fn text<'a>(o: &'a Value, keys: &[&str]) -> Vec<&'a str> {
    let all = keys.iter().filter_map(|k| o.get(*k)).flat_map(|v| match v {
        Value::Array(all) => all.iter().filter_map(Value::as_str).collect(),
        v => v.as_str().into_iter().collect::<Vec<_>>(),
    });
    all.map(str::trim).filter(|t| !t.is_empty()).collect()
}

/// Finds assets in what a tool of another program gave, which is JSON, perhaps with text around it. Gives how many entries named nothing
/// that can be one.
pub fn read(gate: &Gate, given: &str) -> Result<(Assets, usize), String> {
    let mut whole = None;
    for (at, _) in given.match_indices(['{', '[']) {
        if let Some(Ok(v)) = serde_json::Deserializer::from_str(&given[at..]).into_iter::<Value>().next() {
            // A few words in brackets are none.
            if v.as_object().is_some_and(|o| !o.is_empty()) || v.as_array().is_some_and(|a| a.iter().any(Value::is_object)) {
                whole = Some(v);
                break;
            }
        }
    }
    let whole = whole.ok_or("What the tool gave holds no whole JSON. If it was cut off, ask for fewer entries at once.")?;
    let (mut assets, mut odd, mut left) = (Assets::default(), 0, vec![&whole]);
    while let Some(v) = left.pop() {
        match v {
            Value::Array(all) => left.extend(all.iter().rev()),
            Value::Object(o) if !entry(gate, v, &mut assets) => {
                let inner: Vec<_> = o.values().filter(|v| v.is_array() || v.is_object()).collect();
                odd += usize::from(inner.is_empty());
                left.extend(inner.into_iter().rev());
            }
            _ => {}
        }
    }
    Ok((assets, odd))
}

/// One entry of a list. It says false if it names nothing.
fn entry(gate: &Gate, v: &Value, to: &mut Assets) -> bool {
    let about: Vec<_> = text(v, &["title", "service", "webServer", "webserver", "server", "technologies", "status"]);
    let about = about.join(", ").chars().take(300).collect::<String>();
    let mut any = false;
    let root = text(v, &["rootDomain", "root_domain", "parent"]).into_iter().find_map(|r| to.host(gate, &r.to_lowercase(), None, ""));
    let hosts: Vec<_> = text(v, &["host", "subdomain", "domain", "hostname", "name", "ip", "address"]).into_iter().map(str::to_lowercase).collect();
    let port = v.get("port").and_then(|p| p.as_u64().or_else(|| p.as_str()?.parse().ok())).filter(|p| (1..65536).contains(p));
    let mut above = root.clone();
    any |= root.is_some();
    for host in hosts {
        // With a port behind the name, too.
        let (host, with) = host.rsplit_once(':').filter(|(h, p)| !h.contains(':') && p.parse::<u16>().is_ok()).map_or((&*host, None), |(h, p)| (h, p.parse().ok()));
        let Some(found) = to.host(gate, host, above.clone(), &about) else { continue };
        any = true;
        if let Some(port) = port.or(with) {
            let schemes = text(v, &["scheme", "service", "protocol", "type"]);
            let is = |s: &str| schemes.iter().any(|t| t.eq_ignore_ascii_case(s));
            let scheme = if is("https") { "https" } else if is("http") { "http" } else { "tcp" };
            let shown = if host.contains(':') { format!("{scheme}://[{host}]:{port}") } else { format!("{scheme}://{host}:{port}") };
            let is_target = shown.parse().is_ok_and(|t: Target| gate.targets().any(|l| *l == t));
            to.add(SERVICE, shown, Some(found.clone()), is_target, &about);
        }
        // An address belongs to the name that stands beside it.
        above = Some(found);
    }
    for url in text(v, &["url", "urls", "link", "endpoint"]) {
        if let Ok(url) = Url::parse(url) {
            let method = text(v, &["method"]).first().map_or("GET".into(), |m| m.to_uppercase());
            any |= to.url(gate, &url, Some(&method), root.clone(), &about);
        }
    }
    any
}
