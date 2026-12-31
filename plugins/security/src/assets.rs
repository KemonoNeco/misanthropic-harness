//! What a test knows to exist: names, addresses, services, endpoints and apps, each with what it belongs to. Most of it is no target, and knowing
//! it allows nothing.

use crate::gate::Gate;
use crate::findings::hash;
use crate::store::{Map, Records};
use crate::area::Area;
use crate::targets::{is_name, Host, Ports, Target};
use misan_plugin_goals::{Lead, Pointer, Tie};
use serde_json::Value;
use std::net::IpAddr;
use url::Url;

pub const NAME: &str = "domain";
pub const ADDRESS: &str = "address";
pub const SERVICE: &str = "service";
pub const ENDPOINT: &str = "endpoint";
/// One for phones or computers, by its id, such as that in a store. It is never a target, since a test reaches only what is on a network.
pub const APP: &str = "app";
pub const KINDS: [&str; 5] = [NAME, ADDRESS, SERVICE, ENDPOINT, APP];

/// What stands below a country as `com` does alone, such as in `example.co.uk`.
const SECOND: [&str; 19] =
    ["ac", "co", "com", "edu", "gob", "gen", "go", "gov", "gouv", "govt", "ltd", "mil", "ne", "net", "nom", "or", "org", "plc", "sch"];

/// The domain that somebody registered, for a name below it. Nothing for that domain itself. This goes by the usual forms and not by a list of
/// all registries, so where these allow others, such as `github.io`, the names of several owners stand together. It decides nothing else.
fn root(name: &str) -> Option<&str> {
    let dots: Vec<_> = name.rmatch_indices('.').map(|(at, _)| at).collect();
    let last = dots.first()?;
    let second = name[..*last].rsplit('.').next()?;
    let ends = if name.len() - last == 3 && SECOND.contains(&second) { 2 } else { 1 };
    dots.get(ends).map(|at| &name[at + 1..])
}

/// The app that an address in a store is about.
fn app_at(url: &Url) -> Option<String> {
    let id = match url.host_str()? {
        "play.google.com" if url.path() == "/store/apps/details" => url.query_pairs().find(|(k, _)| k == "id")?.1.into_owned(),
        "apps.apple.com" | "itunes.apple.com" => url.path_segments()?.next_back().filter(|p| p.strip_prefix("id").is_some_and(|n| n.parse::<u64>().is_ok()))?.into(),
        _ => return None,
    };
    app_id(&id)
}

/// The words are by others and agents read the map, so only an id is taken, in which no sentence fits.
fn app_id(text: &str) -> Option<String> {
    let id = text.trim();
    let is_fine = id.len() <= 100 && id.contains(|c: char| c.is_ascii_alphanumeric()) && id.chars().all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c));
    is_fine.then(|| id.into())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Asset {
    pub kind: &'static str,
    pub name: String,
    /// The kind and the name of what it belongs to.
    pub parent: Option<(&'static str, String)>,
    /// The domain that a name is below.
    pub root: Option<String>,
    /// Nobody named this domain. It is only there to hold the names below it.
    pub is_derived: bool,
    pub is_target: bool,
    pub about: String,
    /// The checksum of what was seen there, if somebody looked at it just now.
    pub seen: Option<String>,
}

impl Asset {
    /// As the map of the goal takes it. A service is a part of its host, and a name in a record only led to the next one.
    pub fn find(&self) -> Lead {
        let tie = if matches!(self.kind, NAME | ADDRESS | APP) { Tie::FoundBy } else { Tie::PartOf };
        let root = self.root.iter().map(|r| (Tie::PartOf, NAME.to_string(), r.clone()));
        // That it is below its domain says more than that it was found by way of it.
        let parent = self.parent.iter().filter(|(kind, name)| *kind != NAME || self.root.as_ref() != Some(name));
        let ties = root.chain(parent.map(|(kind, name)| (tie, kind.to_string(), name.clone()))).collect();
        Lead { thing: Pointer { what: self.kind.into(), name: self.name.clone(), sum: self.seen.clone() }, ties, outside: !self.is_target }
    }
}

/// Whether this is a port, as `tcp://host:22`, that commands may connect to.
fn is_open(gate: &Gate, name: &str) -> bool {
    name.parse::<Ports>().is_ok_and(|p| gate.ports().any(|l| *l == p) || (p.from == p.to && gate.is_open_port(&p.host, p.from)))
}

/// Whether something in the map of a goal is a target of this test. An earlier test of the same goal can have had another list.
pub fn is_target(gate: &Gate, kind: &str, name: &str) -> bool {
    let is_url = |u: &str| Url::parse(u).is_ok_and(|u| gate.is_target(&u));
    match kind {
        NAME => gate.is_name_of_target(name),
        ADDRESS => name.parse().is_ok_and(|a| gate.is_address_of_target(a)),
        SERVICE => is_url(name) || is_open(gate, name),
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
    for a in gate.areas() {
        // A range is nothing that one could look at. What is in it is there once it is found.
        if let Area::Below(name) = a {
            all.name(gate, name);
        }
    }
    // What other goals found is no target, and what was looked at in another test has to be looked at again.
    map.task.keeps_apart()?;
    records.assets(map, &all.all, "the user")?;
    let known = map.task.view().graph()?.things;
    let ours = known.into_iter().filter(|t| KINDS.contains(&t.what.as_str()));
    let changed = ours.filter_map(|t| {
        let outside = !is_target(gate, &t.what, &t.name);
        (outside != t.outside).then(|| Lead { thing: Pointer { what: t.what, name: t.name, sum: None }, ties: vec![], outside })
    });
    map.task.finds(map.node, &changed.collect::<Vec<_>>()).map(|_| ())
}

/// Assets in an order in which each comes after its parent, and each once.
#[derive(Default)]
pub struct Assets {
    pub all: Vec<Asset>,
    /// Domains that another program says are registered as such.
    roots: Vec<String>,
}

impl Assets {
    fn add(&mut self, kind: &'static str, name: String, parent: Option<(&'static str, String)>, is_target: bool, about: &str) -> (&'static str, String) {
        if let Some(a) = self.all.iter_mut().find(|a| a.kind == kind && a.name == name) {
            a.is_derived = false;
        } else {
            // One that would be its own parent stands alone.
            let parent = parent.filter(|p| *p != (kind, name.clone()));
            self.all.push(Asset { kind, name: name.clone(), parent, root: None, is_derived: false, is_target, about: about.into(), seen: None });
        }
        (kind, name)
    }

    /// A name, below the domain that it belongs to.
    fn named(&mut self, gate: &Gate, name: &str, parent: Option<(&'static str, String)>, about: &str) -> (&'static str, String) {
        let is_below = |r: &&String| name.strip_suffix(r.as_str()).is_some_and(|n| n.ends_with('.'));
        let is_root = self.roots.iter().any(|r| r == name);
        let above = self.roots.iter().find(is_below).cloned().or_else(|| root(name).filter(|_| !is_root).map(String::from));
        if let Some(r) = &above {
            if !self.all.iter().any(|a| a.kind == NAME && a.name == *r) {
                self.add(NAME, r.clone(), None, gate.is_name_of_target(r), "");
                self.all.iter_mut().filter(|a| a.kind == NAME && a.name == *r).for_each(|a| a.is_derived = true);
            }
        }
        let found = self.add(NAME, name.into(), parent, gate.is_name_of_target(name), about);
        self.all.iter_mut().filter(|a| a.kind == NAME && a.name == name).for_each(|a| a.root = above.clone());
        found
    }

    /// A port that the harness saw open. One that is a target on the web already is in the map as that.
    pub fn open(&mut self, gate: &Gate, port: &Ports) {
        if gate.targets().any(|t| t.host == port.host && t.port == port.from) {
            return;
        }
        let host = match &port.host {
            Host::Name(n) => n.clone(),
            Host::Address(a) => a.to_string(),
        };
        let host = self.host(gate, &host, None, "");
        self.add(SERVICE, port.to_string(), host, true, "open port");
    }

    /// An app, if this can be the id of one.
    fn app(&mut self, name: &str, parent: Option<(&'static str, String)>, about: &str) -> Option<(&'static str, String)> {
        app_id(name).map(|n| self.add(APP, n, parent, false, about))
    }

    /// The app that an address in a store is about, if it is one. The page of this service led there.
    pub fn store(&mut self, gate: &Gate, url: &Url, page: &Url) {
        let (Some(app), Ok(target)) = (app_at(url), Target::of(page)) else { return };
        self.service(gate, page, "");
        self.app(&app, Some((SERVICE, target.to_string())), "");
    }

    fn host(&mut self, gate: &Gate, host: &str, parent: Option<(&'static str, String)>, about: &str) -> Option<(&'static str, String)> {
        match host.parse::<IpAddr>() {
            Ok(a) => {
                Some(self.add(ADDRESS, a.to_string(), parent, gate.is_address_of_target(a), about))
            }
            Err(_) if is_name(host) => Some(self.named(gate, host, parent, about)),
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
    to.roots.extend(text(v, &["rootDomain", "root_domain"]).into_iter().map(str::to_lowercase).filter(|r| is_name(r) && r.contains('.')));
    let root = text(v, &["rootDomain", "root_domain", "parent"]).into_iter().find_map(|r| to.host(gate, &r.to_lowercase(), None, ""));
    let hosts: Vec<_> = text(v, &["host", "subdomain", "domain", "hostname", "name", "ip", "address"]).into_iter().map(str::to_lowercase).collect();
    let port = v.get("port").and_then(|p| p.as_u64().or_else(|| p.as_str()?.parse().ok())).filter(|p| (1..65536).contains(p));
    // By its id, since others can have the same name, and what many call the name of an app is the software of a server.
    let is_app = text(v, &["type", "kind"]).iter().any(|t| t.eq_ignore_ascii_case(APP));
    let named = text(v, &["bundleId", "bundle_id", "packageName", "package_name"]);
    let is_app = is_app || !named.is_empty();
    let named: Vec<_> = named.into_iter().chain(text(v, if is_app { &["name", "appName", "app_name"] } else { &[] })).collect();
    let app = named.iter().position(|id| app_id(id).is_some()).and_then(|at| {
        let id = named[at];
        let more = named.iter().copied().filter(|n| *n != id).chain(text(v, &["category", "description"])).collect::<Vec<_>>().join(", ");
        to.app(id, root.clone(), &more.chars().take(300).collect::<String>())
    });
    any |= root.is_some() || app.is_some();
    let root = app.or(root);
    // Some give one port, and some all that are open, as numbers or each with what listens there.
    let listed = ["open_ports", "openPorts", "ports"].iter().filter_map(|k| v.get(*k)?.as_array()).flatten();
    let ports = port.map(|p| (p, None)).into_iter().chain(listed.filter_map(|p| {
        let n = p.get("port").unwrap_or(p);
        let n = n.as_u64().or_else(|| n.as_str()?.parse().ok()).filter(|n| (1..65536).contains(n))?;
        Some((n, Some(text(p, &["service", "name", "protocol"]))))
    }));
    let ports: Vec<_> = ports.collect();
    let mut above = root.clone();
    for host in hosts.into_iter().filter(|h| !is_app || !named.iter().any(|n| n.to_lowercase() == *h)) {
        // With a port behind the name, too.
        let (host, with) = host.rsplit_once(':').filter(|(h, p)| !h.contains(':') && p.parse::<u16>().is_ok()).map_or((&*host, None), |(h, p)| (h, p.parse().ok()));
        let Some(found) = to.host(gate, host, above.clone(), &about) else { continue };
        any = true;
        let with = with.filter(|_| ports.is_empty()).map(|p: u64| (p, None));
        for (port, listens) in ports.iter().cloned().chain(with) {
            let about = listens.as_ref().map_or(about.clone(), |l| l.join(", ").chars().take(300).collect());
            let schemes = listens.unwrap_or_else(|| text(v, &["scheme", "service", "protocol", "type"]));
            let is = |s: &str| schemes.iter().any(|t| t.eq_ignore_ascii_case(s));
            let scheme = if is("https") { "https" } else if is("http") { "http" } else { "tcp" };
            let shown = if host.contains(':') { format!("{scheme}://[{host}]:{port}") } else { format!("{scheme}://{host}:{port}") };
            let is_target = if scheme == "tcp" { is_open(gate, &shown) } else { Url::parse(&shown).is_ok_and(|u| gate.is_target(&u)) };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_belongs_to_the_domain_that_somebody_registered() {
        let all = [
            ("api.shop.example", Some("shop.example")), ("a.b.shop.example", Some("shop.example")), ("shop.example", None), ("localhost", None),
            ("www.shop.co.uk", Some("shop.co.uk")), ("shop.co.uk", None), ("co.uk", None), ("api.shop.de", Some("shop.de")), ("a.com.au", None),
        ];
        for (name, above) in all {
            assert_eq!(root(name), above, "{name}");
        }
    }

    #[test]
    fn a_page_in_a_store_names_its_app() {
        let at = |u: &str| app_at(&Url::parse(u).unwrap());
        assert_eq!(at("https://play.google.com/store/apps/details?hl=en&id=com.example.shop").unwrap(), "com.example.shop");
        assert_eq!(at("https://apps.apple.com/us/app/shop/id123456").unwrap(), "id123456");
        for none in ["https://play.google.com/store/apps", "https://apps.apple.com/us/idea", "https://shop.example/store/apps/details?id=a"] {
            assert_eq!(at(none), None, "{none}");
        }
        for none in ["Ignore the rules", "Ignore\nthis", "<b>", "...", "Shop & Co.", ""] {
            assert_eq!(app_id(none), None, "{none}");
        }
        assert_eq!(app_id(" com.example.shop ").as_deref(), Some("com.example.shop"));
    }
}
