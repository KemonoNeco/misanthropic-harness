//! What the user may test. The list lies in a folder of its own in the harness's home, which no agent can change, also not with a yes.
//! A test works with a frozen copy of it, with the addresses that its names led to when the user said yes.

use crate::area::Area;
use crate::findings::hash;
use crate::resolve::Resolver;
use misan_harness::guard::{Answer, Approver, Question, Why};
use misan_harness::plugin::{Plugin, Registry};
use misan_harness::settings::display;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use url::Url;

/// More could not be looked through before a yes.
const MOST: usize = 100;
/// Of how many goals the yes is kept. For an older one, the user is asked again.
const AGREED: usize = 200;

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Host {
    Name(String),
    Address(IpAddr),
}

/// One server that may be tested: its exact name or address, the port, and how it is spoken to.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Target {
    pub(crate) https: bool,
    pub(crate) host: Host,
    pub(crate) port: u16,
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let scheme = if self.https { "https" } else { "http" };
        match &self.host {
            Host::Name(n) => write!(f, "{scheme}://{n}:{}", self.port),
            Host::Address(a) => write!(f, "{scheme}://{}", SocketAddr::new(*a, self.port)),
        }
    }
}

impl Serialize for Target {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Target {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Target, D::Error> {
        String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
    }
}

/// A name as DNS and all programs take it, without a dot at its end. What a program could read as a number is none.
pub(crate) fn is_name(text: &str) -> bool {
    let is_label = |l: &str| {
        (1..=63).contains(&l.len()) && !l.starts_with('-') && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    };
    let last = text.rsplit('.').next().unwrap_or_default();
    let is_number = last.bytes().all(|b| b.is_ascii_digit()) || last.starts_with("0x");
    text.len() <= 253 && !is_number && text.split('.').all(is_label)
}

impl FromStr for Target {
    type Err = String;

    /// Such as `https://example.com`, `http://192.0.2.7:8080` or `https://[2001:db8::1]`. Only the one plain way to write each is taken,
    /// so that the user sees what is meant.
    fn from_str(text: &str) -> Result<Target, String> {
        let wrong = |why: &str| format!("{text:?} can't be a target: {why}. Write it as https://example.com or http://192.0.2.7:8080.");
        let text = text.trim();
        let (https, rest) = match (text.strip_prefix("https://"), text.strip_prefix("http://")) {
            (Some(rest), _) => (true, rest),
            (_, Some(rest)) => (false, rest),
            _ => return Err(wrong("it has to start with https:// or http://")),
        };
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        if rest.contains(['*', '?', ',', ' ']) {
            return Err(wrong("each target is one exact name or address, and patterns are not possible"));
        }
        if rest.contains(['/', '#', '@', '\\', '%']) {
            return Err(wrong("it is only a name or address with a port, without a path or a user"));
        }
        let (host, port) = match rest.strip_prefix('[') {
            Some(rest) => {
                let (host, after) = rest.split_once(']').ok_or_else(|| wrong("the ] is missing"))?;
                let port = if after.is_empty() { None } else { Some(after.strip_prefix(':').ok_or_else(|| wrong("only a port can follow the ]"))?) };
                let address: Ipv6Addr = host.parse().map_err(|_| wrong("this is no IPv6 address"))?;
                if address.to_canonical() != IpAddr::V6(address) {
                    return Err(wrong("this is an IPv4 address in the form of an IPv6 one. Write it as the IPv4 address"));
                }
                (Host::Address(address.into()), port)
            }
            None => {
                let (host, port) = rest.split_once(':').map_or((rest, None), |(h, p)| (h, Some(p)));
                let host = match host.parse::<IpAddr>() {
                    Ok(address) => Host::Address(address),
                    Err(_) if is_name(&host.to_ascii_lowercase()) => Host::Name(host.to_ascii_lowercase()),
                    Err(_) => return Err(wrong("this is neither an exact name nor an address in its usual form")),
                };
                (host, port)
            }
        };
        let port = match port {
            None if https => 443,
            None => 80,
            Some(p) if p.starts_with('0') || !p.bytes().all(|b| b.is_ascii_digit()) => return Err(wrong("the port has to be a plain number")),
            Some(p) => p.parse().map_err(|_| wrong("the port is too large"))?,
        };
        Ok(Target { https, host, port })
    }
}

impl Target {
    /// Which server an address leads to. The programs that send requests have to read it in the same way, so all that they could read
    /// differently is an error.
    pub fn of(url: &Url) -> Result<Target, String> {
        let https = match url.scheme() {
            "https" => true,
            "http" => false,
            other => return Err(format!("only http and https are possible, not {other}")),
        };
        if !url.username().is_empty() || url.password().is_some() {
            return Err("an address with a user name or password in it is not possible".into());
        }
        let host = match url.host() {
            Some(url::Host::Domain(name)) if is_name(name) => Host::Name(name.into()),
            Some(url::Host::Ipv4(a)) => Host::Address(a.into()),
            // Also one that is an IPv4 address inside, which then is on no list.
            Some(url::Host::Ipv6(a)) => Host::Address(a.into()),
            _ => return Err("the host in it is no plain name or address".into()),
        };
        Ok(Target { https, host, port: url.port_or_known_default().ok_or("it has no port")? })
    }

    /// Its host alone, as text.
    pub(crate) fn address_or_name(&self) -> String {
        match &self.host {
            Host::Name(n) => n.clone(),
            Host::Address(a) => a.to_string(),
        }
    }

    pub(crate) fn name(&self) -> Option<&str> {
        match &self.host {
            Host::Name(n) => Some(n),
            Host::Address(_) => None,
        }
    }
}

/// Ports of one host that commands may connect to in any way, such as for a scan. What passes there, nobody reads.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Ports {
    pub(crate) host: Host,
    pub(crate) from: u16,
    pub(crate) to: u16,
}

impl fmt::Display for Ports {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match &self.host {
            Host::Name(n) => write!(f, "tcp://{n}:{}", self.from)?,
            Host::Address(a) => write!(f, "tcp://{}", SocketAddr::new(*a, self.from))?,
        }
        if self.to == self.from { Ok(()) } else { write!(f, "-{}", self.to) }
    }
}

impl FromStr for Ports {
    type Err = String;

    /// Such as `tcp://example.com:22` or `tcp://192.0.2.7:1-65535`. The host is as exact as that of a [`Target`].
    fn from_str(text: &str) -> Result<Ports, String> {
        let wrong = || format!("{text:?} can't be tested. Write it as tcp://example.com:22 or tcp://192.0.2.7:1-1024.");
        let (host, ports) = text.trim().strip_prefix("tcp://").and_then(|r| r.rsplit_once(':')).ok_or_else(wrong)?;
        let (from, to) = ports.split_once('-').unwrap_or((ports, ports));
        // By the same rules, so that no host is possible here that is none there.
        let one = |p: &str| format!("http://{host}:{p}").parse::<Target>();
        let (from, to) = (one(from)?, one(to)?);
        if from.port > to.port {
            return Err(wrong());
        }
        Ok(Ports { host: from.host, from: from.port, to: to.port })
    }
}

impl Serialize for Ports {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Ports {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Ports, D::Error> {
        String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
    }
}

/// Reads the address of a call. The user sees its text, so that must name the server as it is.
pub fn address(text: &str) -> Result<Url, String> {
    // Some programs read one as a slash and others don't, and then they mean different hosts.
    if text.contains('\\') {
        return Err("An address can't have a \\ in it. Write %5C for it.".into());
    }
    let url = Url::parse(text.trim()).map_err(|_| "Write the full address, such as https://example.com/page.")?;
    let target = Target::of(&url).map_err(|e| format!("This address can't be used: {e}."))?;
    let start = format!("{}://{}", url.scheme(), url.host_str().unwrap_or_default());
    let rest = text.trim().get(..start.len()).filter(|t| t.eq_ignore_ascii_case(&start)).map(|_| &text.trim()[start.len()..]);
    match rest {
        Some(rest) if rest.is_empty() || rest.starts_with([':', '/', '?', '#']) => Ok(url),
        _ => Err(format!("The address must start with {start} in plain letters, since it leads to {target}.")),
    }
}

#[cfg(unix)]
fn names(m: &std::fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::nlink(m)
}

/// Not known without a call of Windows.
#[cfg(not(unix))]
fn names(_: &std::fs::Metadata) -> u64 {
    1
}

/// How much a test may do, and where its commands run. The user sets them, and they count for the tests that start from then on.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// Requests in all, and in a second. None is no limit.
    pub most: Option<u32>,
    pub pace: Option<u32>,
    /// Connections of commands to ports in a second.
    pub scan: Option<u32>,
    pub image: String,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { most: Some(2_000), pace: Some(5), scan: Some(200), image: "misan-security".into() }
    }
}

impl fmt::Display for Limits {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let n = |n: Option<u32>| n.map_or("no limit".into(), |n| n.to_string());
        write!(f, "Limits of a test: most {}, pace {} in a second, scan {} in a second. Commands run in the image {}.", n(self.most), n(self.pace), n(self.scan), self.image)
    }
}

/// What the file holds.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Listed {
    /// Whether the user turned security testing on at all.
    #[serde(default)]
    on: bool,
    #[serde(default)]
    targets: BTreeSet<Target>,
    #[serde(default)]
    ports: BTreeSet<Ports>,
    #[serde(default)]
    areas: BTreeSet<Area>,
    /// What nobody may test, wherever else it is in.
    #[serde(default)]
    except: BTreeSet<Area>,
    #[serde(default)]
    limits: Limits,
    /// The scanner whose assets a test may read.
    #[serde(default)]
    import: Option<crate::Import>,
    /// What the user said yes to, each as a checksum of the goal with all that they were shown. The newest is the last.
    #[serde(default)]
    agreed: Vec<String>,
}

/// The list in the harness's home. Only what the user does in the window of the program may call what changes it: never a tool, a message
/// or an option of a program, since an agent could write those.
#[derive(Clone, Debug)]
pub struct Targets {
    file: PathBuf,
}

impl Targets {
    /// `home` is the folder of the harness, which lies in no project.
    pub fn in_home(home: &Path) -> Targets {
        Targets { file: home.join("security").join("targets.json") }
    }

    /// The one list of this user, for all programs, so that each of them keeps its agents from it. None if nobody knows where their home is.
    pub fn of_user() -> Option<Targets> {
        std::env::home_dir().filter(|h| h.is_absolute()).map(|h| Targets::in_home(&h.join(".misan")))
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    /// No agent can change what is in here.
    pub(crate) fn folder(&self) -> &Path {
        self.file.parent().unwrap_or(&self.file)
    }

    fn read(&self) -> Result<Listed, String> {
        let failed = |e: String| format!("The list of targets in {} can't be read: {e}.", display(&self.file));
        // Under another name, a tool could change it that knows only this one.
        if std::fs::symlink_metadata(&self.file).is_ok_and(|m| !m.is_file() || names(&m) != 1) {
            return Err(failed("it is a link or has a second name, by which others could change it. Delete it and make the list anew".into()));
        }
        match std::fs::read_to_string(&self.file) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| failed(e.to_string())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Listed::default()),
            Err(e) => Err(failed(e.to_string())),
        }
    }

    /// Reads, changes and writes the list, with nobody else in between, such as another window.
    fn change<T>(&self, change: impl FnOnce(&mut Listed) -> Result<T, String>) -> Result<T, String> {
        let failed = |e: io::Error| format!("The list of targets can't be locked: {e}.");
        std::fs::create_dir_all(self.folder()).map_err(failed)?;
        // Windows locks no file that is only open to append to.
        let lock = std::fs::File::options().read(true).create(true).append(true).open(self.file.with_extension("lock")).map_err(failed)?;
        lock.lock().map_err(failed)?;
        let mut listed = self.read()?;
        let done = change(&mut listed)?;
        self.write(&listed).map(|()| done)
    }

    fn write(&self, listed: &Listed) -> Result<(), String> {
        let failed = |e: io::Error| format!("The list of targets in {} can't be written: {e}.", display(&self.file));
        // A cut in between leaves the old list.
        let new = self.file.with_extension("new");
        std::fs::write(&new, serde_json::to_vec_pretty(listed).unwrap_or_default()).map_err(failed)?;
        std::fs::rename(&new, &self.file).map_err(failed)
    }

    /// Whether the user turned security testing on. If the list can't be read, it is off.
    pub fn is_on(&self) -> bool {
        self.read().is_ok_and(|l| l.on)
    }

    pub fn turn(&self, on: bool) -> Result<(), String> {
        self.change(|l| {
            l.on = on;
            // Who turns it off takes back what they agreed to.
            if !on {
                l.agreed.clear();
            }
            Ok(())
        })
    }

    fn has_agreed(&self, to: &str) -> bool {
        self.read().is_ok_and(|l| l.agreed.iter().any(|a| a == to))
    }

    fn agrees(&self, to: String) -> Result<(), String> {
        self.change(|l| {
            l.agreed.retain(|a| *a != to);
            l.agreed.push(to);
            let over = l.agreed.len().saturating_sub(AGREED);
            l.agreed.drain(..over);
            Ok(())
        })
    }

    /// The scanner that the user named.
    pub fn import(&self) -> Result<Option<crate::Import>, String> {
        Ok(self.read()?.import)
    }

    /// Names it for the tests that start from now on, or takes it out.
    pub fn set_import(&self, import: Option<crate::Import>) -> Result<(), String> {
        self.change(|l| {
            l.import = import;
            Ok(())
        })
    }

    pub fn list(&self) -> Result<Vec<Target>, String> {
        Ok(self.read()?.targets.into_iter().collect())
    }

    /// Adds one, for the tests that start from now on. False if it was there.
    pub fn add(&self, target: Target) -> Result<bool, String> {
        self.change(|l| {
            if l.targets.len() >= MOST {
                return Err(format!("The list is full with {MOST} targets. Take out some first."));
            }
            Ok(l.targets.insert(target))
        })
    }

    /// Takes one out, for the tests that start from now on. False if it was not there.
    pub fn remove(&self, target: &Target) -> Result<bool, String> {
        self.change(|l| Ok(l.targets.remove(target)))
    }

    pub fn list_ports(&self) -> Result<Vec<Ports>, String> {
        Ok(self.read()?.ports.into_iter().collect())
    }

    /// Lets commands connect to these ports in any way, once the user agreed to each such command. False if it was there.
    pub fn add_ports(&self, ports: Ports) -> Result<bool, String> {
        self.change(|l| {
            if l.ports.len() >= MOST {
                return Err(format!("The list is full with {MOST} hosts with ports. Take out some first."));
            }
            Ok(l.ports.insert(ports))
        })
    }

    pub fn remove_ports(&self, ports: &Ports) -> Result<bool, String> {
        self.change(|l| Ok(l.ports.remove(ports)))
    }

    pub fn list_areas(&self) -> Result<Vec<Area>, String> {
        Ok(self.read()?.areas.into_iter().collect())
    }

    /// Lets tests reach all that is in there, also what they only find on the way: by HTTP on any port, and by commands with a yes for each on any
    /// other. False if it was there.
    pub fn add_area(&self, area: Area) -> Result<bool, String> {
        area.is_for_tests()?;
        self.change(|l| {
            if l.areas.len() >= MOST {
                return Err(format!("The list is full with {MOST} areas. Take out some first."));
            }
            Ok(l.areas.insert(area))
        })
    }

    pub fn remove_area(&self, area: &Area) -> Result<bool, String> {
        self.change(|l| Ok(l.areas.remove(area)))
    }

    pub fn list_except(&self) -> Result<Vec<Area>, String> {
        Ok(self.read()?.except.into_iter().collect())
    }

    /// Takes this out of all that may be tested. It goes before everything else on the list.
    pub fn except(&self, what: Area) -> Result<bool, String> {
        self.change(|l| {
            if l.except.len() >= MOST {
                return Err(format!("The list is full with {MOST} exceptions. Take out some first."));
            }
            Ok(l.except.insert(what))
        })
    }

    pub fn remove_except(&self, what: &Area) -> Result<bool, String> {
        self.change(|l| Ok(l.except.remove(what)))
    }

    pub fn limits(&self) -> Result<Limits, String> {
        Ok(self.read()?.limits)
    }

    pub fn limit(&self, change: impl FnOnce(&mut Limits)) -> Result<(), String> {
        self.change(|l| {
            change(&mut l.limits);
            Ok(())
        })
    }

    /// For **every** session of the program, also those that test nothing: closes the list, so that no agent of theirs can change it.
    /// It adds nothing else.
    pub fn keeper(&self) -> Arc<dyn Plugin> {
        Arc::new(Keeper(self.clone()))
    }

    /// For a conversation whose agent can propose goals: tells it how it begins a test. It adds nothing while testing is off.
    pub fn told(&self) -> Arc<dyn Plugin> {
        Arc::new(Told(self.clone()))
    }

    pub(crate) fn close(&self, to: &mut Registry) -> io::Result<()> {
        // What is not there yet counts by the folder that it will be in.
        let real = |p: &Path| p.ancestors().find_map(|a| Some(a.canonicalize().ok()?.join(p.strip_prefix(a).ok()?))).unwrap_or_else(|| p.into());
        if real(&self.file).starts_with(real(to.settings().project())) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the list of targets must not lie in the project"));
        }
        to.close(&self.file);
        Ok(())
    }
}

struct Keeper(Targets);

impl Plugin for Keeper {
    fn name(&self) -> &str {
        "security-list"
    }
    fn register(&self, to: &mut Registry) -> io::Result<()> {
        // Somebody can work in their home. Then the file is as closed as elsewhere, only no test can run there.
        to.close(&self.0.file);
        Ok(())
    }
}

struct Told(Targets);

impl Plugin for Told {
    fn name(&self) -> &str {
        "security-tests"
    }
    fn register(&self, to: &mut Registry) -> io::Result<()> {
        if self.0.is_on() {
            to.instructions(&format!(
                "The user turned security tests on. If they want one, propose a goal that begins with \"{}\", and say in it what to look for. It can only \
                 reach what is on their list of targets, which only they can see and change, with /targets in the window at their computer.",
                crate::desk::TEST
            ));
        }
        Ok(())
    }
}

/// A target with the addresses that may be connected to.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Pinned {
    pub target: Target,
    pub addresses: Vec<IpAddr>,
}

/// Ports with the addresses that may be connected to.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PinnedPorts {
    pub ports: Ports,
    pub addresses: Vec<IpAddr>,
}

/// All that the user agreed to.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Frozen {
    pub targets: Vec<Pinned>,
    pub ports: Vec<PinnedPorts>,
    pub areas: Vec<Area>,
    /// Goes before all others.
    pub except: Vec<Area>,
}

impl Frozen {
    /// Each with its addresses, a line for each.
    pub(crate) fn lines(&self, address: impl Fn(IpAddr) -> String) -> Vec<String> {
        let line = |what: String, all: &[IpAddr]| format!("- {what} at {}", all.iter().map(|a| address(*a)).collect::<Vec<_>>().join(", "));
        let targets = self.targets.iter().map(|p| line(p.target.to_string(), &p.addresses));
        let all = targets.chain(self.ports.iter().map(|p| line(p.ports.to_string(), &p.addresses)));
        let areas = self.areas.iter().map(|a| match a {
            Area::Range(..) => format!("- all addresses in {a}"),
            _ => format!("- {a}, all that is below this domain and the domain itself"),
        });
        all.chain(areas).chain(self.except.iter().map(|e| format!("- never {e}"))).collect()
    }

    /// The names of all of them in one line, for a model.
    pub(crate) fn names(&self) -> String {
        let all = self.targets.iter().map(|p| p.target.to_string()).chain(self.ports.iter().map(|p| p.ports.to_string()));
        let all = all.chain(self.areas.iter().map(Area::to_string)).collect::<Vec<_>>().join(", ");
        let except = self.except.iter().map(Area::to_string).collect::<Vec<_>>().join(", ");
        if except.is_empty() { all } else { format!("{all}, but never {except}") }
    }
}

/// Where a host of the list leads now.
async fn pinned(host: &Host, what: &dyn fmt::Display, resolver: &dyn Resolver) -> Result<Vec<IpAddr>, String> {
    let mut addresses = match host {
        Host::Address(a) => vec![*a],
        Host::Name(n) => resolver.addresses(n).await.map_err(|e| format!("{what} is on the list, but its name leads nowhere: {e}."))?,
    };
    addresses.sort();
    addresses.dedup();
    if addresses.is_empty() { Err(format!("{what} is on the list, but its name leads nowhere.")) } else { Ok(addresses) }
}

/// What the user should know about an address before they say yes.
fn place(address: IpAddr) -> &'static str {
    match address.to_canonical() {
        a if a.is_loopback() || a.is_unspecified() => " (this computer)",
        IpAddr::V4(a) if a.is_private() || a.is_link_local() => " (your own network)",
        IpAddr::V6(a) if a.is_unique_local() || a.is_unicast_link_local() => " (your own network)",
        _ => "",
    }
}

/// Looks up where the names lead now, and asks the user whether these may be tested. Only their yes gives a list.
pub(crate) async fn freeze(from: &Targets, resolver: &dyn Resolver, most: Option<u32>, user: &dyn Approver) -> Result<Frozen, String> {
    let (targets, ports) = (from.list()?, from.list_ports()?);
    let (areas, except) = (from.list_areas()?, from.list_except()?);
    if targets.is_empty() && ports.is_empty() && areas.is_empty() {
        return Err("There are no targets on the list, so there is nothing to test. The user adds them in the window.".into());
    }
    let mut list = Frozen { targets: vec![], ports: vec![], areas, except };
    for target in targets {
        let addresses = pinned(&target.host, &target, resolver).await?;
        list.targets.push(Pinned { target, addresses });
    }
    for ports in ports {
        let addresses = pinned(&ports.host, &ports, resolver).await?;
        list.ports.push(PinnedPorts { ports, addresses });
    }
    let of = |h: &Host, all: &[IpAddr]| list.except.iter().find(|e| all.iter().any(|a| e.has_address(*a)) || matches!(h, Host::Name(n) if e.has_name(n)));
    let hosts = list.targets.iter().map(|p| (p.target.to_string(), &p.target.host, &p.addresses));
    let hosts = hosts.chain(list.ports.iter().map(|p| (p.ports.to_string(), &p.ports.host, &p.addresses)));
    if let Some((what, except)) = hosts.filter_map(|(what, h, all)| Some((what, of(h, all)?))).next() {
        return Err(format!("{what} is on the list, and {except} among what is never tested. Take out one of them."));
    }
    // Anything else than what they saw gives another checksum. The file is closed to all agents, so none can write a yes there.
    let agreed = hash(&json!([list, most]).to_string());
    if from.has_agreed(&agreed) {
        return Ok(list);
    }
    let raw = if list.ports.is_empty() && list.areas.is_empty() { "" } else { " To those with tcp:// and to areas, commands can send anything. Each such command asks you first." };
    let grows = if list.areas.iter().any(|a| matches!(a, Area::Below(_))) {
        " What is found below a domain is tested without asking you again, wherever on the internet its name leads, but in no network of yours that is \
         not named here."
    } else {
        ""
    };
    // Behind a proxy, that one would look up the names, and nobody could say any more which address a request went to.
    let is_set = |n: &str| [n.to_string(), n.to_uppercase()].iter().any(|n| std::env::var_os(n).is_some_and(|v| !v.is_empty()));
    let around = if ["http_proxy", "https_proxy", "all_proxy"].into_iter().any(is_set) {
        " Your variables name a proxy. The test goes around it and connects by itself, so don't agree if your network forbids that."
    } else {
        ""
    };
    let says = format!(
        "A security test of these targets begins. Only they can be reached, at these addresses, with {} in each test.{raw}{grows}{around} Say yes only if all of them are yours \
         to test, or their owner allowed it. The yes is for later tests too, also those that an agent begins, until the list or an address changes or \
         you turn testing off.\n{}",
        most.map_or("no limit on the number of requests".into(), |n| format!("at most {n} requests")),
        list.lines(|a| format!("{a}{}", place(a))).join("\n")
    );
    // It holds for the whole session, so no model may answer it for the user.
    let question = Question { says: Some(says), lasts: true, ..Question::new("SecurityTest", json!(list), Why::AlwaysAsks) };
    match user.ask(&question).await {
        Answer::Yes => from.agrees(agreed).map(|()| list),
        Answer::No => Err("The user didn't agree to the test, so it did not begin.".into()),
        Answer::NoBecause(why) => Err(format!("The user didn't agree to the test, so it did not begin: {why}")),
        Answer::YesBy(_) => Err("A test needs the yes of the user in person, and only a model said yes, so it did not begin.".into()),
        Answer::Nobody => Err("A test needs the user's yes, and nobody is there to give it.".into()),
        Answer::Late => Err("A test needs the user's yes, and no answer came in time, so it did not begin.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_exact_targets_in_their_plain_form_are_taken() {
        for (text, is) in [
            ("https://Example.com/", "https://example.com:443"),
            ("http://a-b.example.com:8080", "http://a-b.example.com:8080"),
            ("http://127.0.0.1:81", "http://127.0.0.1:81"),
            ("https://[2001:db8::1]:8443", "https://[2001:db8::1]:8443"),
            ("http://localhost", "http://localhost:80"),
        ] {
            assert_eq!(text.parse::<Target>().unwrap().to_string(), is);
        }
        for text in [
            "*.example.com", "https://*.example.com", "https://example.com/admin", "https://me@example.com", "example.com", "ftp://example.com",
            "http://2130706433", "http://0x7f.0.0.1", "http://0x7f000001", "http://127.1", "http://0177.0.0.1", "http://[::ffff:127.0.0.1]",
            "http://example.com.", "http://192.0.2.0/24", "http://a:0", "http://a:99999", "http://a:080", "http://ex ample.com", "http://a,b",
            "http://例え.example", "https://", "http://[::1%25eth0]", "http://a..b", "http://127.0.0.1.",
        ] {
            assert!(text.parse::<Target>().is_err(), "{text}");
        }
    }

    #[test]
    fn ports_are_as_exact_as_targets() {
        for text in ["tcp://a.example:22", "tcp://192.0.2.1:1-65535", "tcp://[2001:db8::1]:80-81"] {
            assert_eq!(text.parse::<Ports>().unwrap().to_string(), text);
        }
        for text in ["tcp://a.example", "tcp://a.example:0-9", "tcp://a.example:9-1", "tcp://*:22", "tcp://192.0.2.0/24:22", "tcp://127.1:22", "udp://a.example:53", "tcp://a@b:22", "tcp://a:1-2-3", "tcp://a:-"] {
            assert!(text.parse::<Ports>().is_err(), "{text}");
        }
    }

    #[test]
    fn an_address_has_to_name_its_server_as_it_is() {
        for text in ["http://127.0.0.1:80/x", "HTTP://LocalHost/x?y", "http://[::1]/"] {
            address(text).unwrap();
        }
        for text in ["http://2130706433/", "http://0x7f.1/", "http://127.1/", "http://①27.0.0.1/", "http://a@b/", "http:\\\\b/", "file:///etc/passwd", "http:b/"] {
            assert!(address(text).is_err(), "{text}");
        }
    }
}
