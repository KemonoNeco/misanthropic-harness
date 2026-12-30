//! The switch "local models only". While it is on, a session reaches no model, no search service and no MCP server that is neither on
//! this computer nor on a list by the user.
//!
//! It holds where a connection is made, so it does not matter which part of the harness asks: the address counts that is really
//! connected to, after its name was looked up, and no proxy stands in between. A connection that can't tell its address is refused.
//! Who asks carries the switch along, see [`Asker`]. A program that asks a model outside of a session uses [`LocalOnly::hold`].
//!
//! It is saved with the session, and only the user lifts it, through [`Config::reach`](crate::session::Config::reach).
//!
//! What it can't see: programs that run on this computer, such as commands or an MCP server that is started as a program, and a model
//! server here that passes requests on to somewhere else. Of Ollama it is known how that shows, so its models in the cloud are refused,
//! by whichever interface it is asked, unless something in between keeps its own interface from us.
//! WebFetch loads pages as before, since it asks no service: only the model that reads them has to be here.

use crate::model::{Asker, ErrorKind, Heard, Model, ModelError, Reply, Request};
use crate::requests::Note;
use crate::store::{Old, Store};
use futures::future::BoxFuture;
use misan_database::Database;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{redirect, Client, ClientBuilder, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::{Arc, Mutex, PoisonError};

/// The state of a session that holds it.
pub(crate) const KEY: &str = "local_only";

/// What the user said about where models, search services and MCP servers may be.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reach {
    /// Everywhere. This lifts the switch, also for a session that was saved with it.
    Anywhere,
    /// The switch is on.
    LocalOnly(LocalOnly),
}

impl std::str::FromStr for Reach {
    type Err = String;
    /// As a user says it to a program: `on`, `off`, or `on` with other computers that are fine too, as in `192.168.0.7:8080,box`.
    fn from_str(text: &str) -> Result<Reach, String> {
        Ok(match text.trim() {
            "off" => Reach::Anywhere,
            "on" => Reach::LocalOnly(LocalOnly::default()),
            hosts => Reach::LocalOnly(LocalOnly::new(hosts.split(','))?),
        })
    }
}

/// Only what is on this computer, or on the list that the user made.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(try_from = "Vec<String>", into = "Vec<String>")]
pub struct LocalOnly {
    also: Arc<[Host]>,
}

#[derive(Clone, Debug, PartialEq)]
struct Host {
    /// As the address of a request has it: in small letters, an IPv6 one in brackets.
    name: String,
    /// Without one, all of its ports.
    port: Option<u16>,
}

impl Host {
    fn read(text: &str) -> Result<Host, String> {
        let text = text.trim();
        let wrong = || format!("{text:?} is no computer. Write its name or number, as in 192.168.0.7 or box.example:8080.");
        // What follows the last colon is a port, unless that stands inside an IPv6 address.
        let (name, port) = match text.rsplit_once(':') {
            Some((name, port)) if !port.contains(']') => (name, Some(port.parse().map_err(|_| wrong())?)),
            _ => (text, None),
        };
        // Said here, since an address leaves out a second port if it is the usual one.
        let more = if name.starts_with('[') { !name.ends_with(']') } else { name.contains(':') };
        if name.is_empty() || more || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.[]:".contains(c)) {
            return Err(wrong());
        }
        // In the form that the address of a request gets, too, such as for numbers written in another way.
        let url = Url::parse(&format!("http://{name}/")).map_err(|_| wrong())?;
        let whole = url.port().is_none() && url.path() == "/";
        let name = url.host_str().filter(|h| whole && !h.is_empty()).ok_or_else(wrong)?.to_string();
        Ok(Host { name, port })
    }
}

impl std::fmt::Display for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.name)?;
        self.port.map_or(Ok(()), |p| write!(f, ":{p}"))
    }
}

impl TryFrom<Vec<String>> for LocalOnly {
    type Error = String;
    fn try_from(all: Vec<String>) -> Result<LocalOnly, String> {
        LocalOnly::new(all)
    }
}

impl From<LocalOnly> for Vec<String> {
    fn from(l: LocalOnly) -> Vec<String> {
        l.also()
    }
}

/// Whether an address is one that everybody on the internet can reach, so that a name of the user can well lead there. All others are of this
/// computer or of some network around it, or are given out to nobody.
pub fn is_public(a: IpAddr) -> bool {
    match a.to_canonical() {
        IpAddr::V4(a) => {
            let [x, y, z, _] = a.octets();
            !(x == 0 || x == 10 || x == 127 || x >= 224 || (x == 100 && (64..128).contains(&y)) || (x == 169 && y == 254)
                || (x == 172 && (16..32).contains(&y)) || (x == 192 && y == 168) || (x == 192 && y == 0 && (z == 0 || z == 2))
                || (x == 198 && (y == 18 || y == 19)) || (x == 198 && y == 51 && z == 100) || (x == 203 && y == 0 && z == 113))
        }
        // Only these are given out at all. Those that hold an IPv4 address could lead to any of the others.
        IpAddr::V6(a) => {
            let s = a.segments();
            s[0] & 0xe000 == 0x2000 && s[0] != 0x2002 && !(s[0] == 0x2001 && (s[1] < 0x200 || s[1] == 0xdb8))
        }
    }
}

/// Whether this address is one of this computer, as far as its text says.
pub fn on_this_computer(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| is_here(u.host_str().unwrap_or_default()))
}

fn is_here(host: &str) -> bool {
    let ip = host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>();
    host.eq_ignore_ascii_case("localhost") || ip.is_ok_and(|ip| ip.is_loopback())
}

impl LocalOnly {
    /// `also` are other computers that the user trusts as much as this one, each with a port if it is only about that:
    /// `192.168.0.7:8080`. Take them from nobody but the user.
    pub fn new(also: impl IntoIterator<Item = impl AsRef<str>>) -> Result<LocalOnly, String> {
        let mut all: Vec<Host> = vec![];
        for text in also {
            let host = Host::read(text.as_ref())?;
            if !all.contains(&host) {
                all.push(host);
            }
        }
        Ok(LocalOnly { also: all.into() })
    }

    /// The list of the user.
    pub fn also(&self) -> Vec<String> {
        self.also.iter().map(Host::to_string).collect()
    }

    /// The switch that the work around this runs under.
    pub fn now() -> Option<LocalOnly> {
        Asker::now()?.local
    }

    /// What a saved session was saved with, for a program that asks a model before the session is there.
    pub fn of(store: &Store, session: &str) -> io::Result<Option<LocalOnly>> {
        LocalOnly::saved(&store.read(store.get(session)?)?)
    }

    /// Whether one of these saved sessions was saved with the switch on. For a program that opens no session, but shows what came of them.
    /// Those that aren't in this database say nothing.
    pub fn is_on_in(db: &Database, sessions: &[String]) -> Result<bool, misan_database::Error> {
        db.look(|w| {
            if w.rows("SELECT 1 WHERE to_regclass('state') IS NOT NULL", &[])?.is_empty() {
                return Ok(false);
            }
            // What can't be read is no reason to take it for off.
            let found = w.rows("SELECT data FROM state WHERE key = $1 AND session = ANY($2)", &[&KEY, &sessions])?;
            Ok(found.iter().any(|r| !matches!(serde_json::from_str(r.get(0)), Ok(None::<LocalOnly>))))
        })
    }

    /// If this can't be read, the session does not start, so that nobody gets around the switch by a damaged one.
    pub(crate) fn saved(old: &Old) -> io::Result<Option<LocalOnly>> {
        Ok(old.state::<Option<LocalOnly>>(KEY)?.flatten())
    }

    /// Does this work under the switch: each connection to a model that it makes is held to it. What it starts as tasks of their own
    /// is not, so those need this again.
    pub fn hold<T>(&self, work: impl Future<Output = T>) -> impl Future<Output = T> {
        let asker = Asker { local: Some(self.clone()), ..Asker::now().unwrap_or_default() };
        asker.asks(work)
    }

    /// What holds under both.
    pub fn and(&self, other: &LocalOnly) -> LocalOnly {
        let mut all: Vec<Host> = vec![];
        for (a, b) in self.also.iter().flat_map(|a| other.also.iter().map(move |b| (a, b))).filter(|(a, b)| a.name == b.name) {
            let both = match (a.port, b.port) {
                (Some(a), Some(b)) if a != b => continue,
                (a, b) => a.or(b),
            };
            let host = Host { name: a.name.clone(), port: both };
            // Else a list with a computer both with and without a port would grow each time that it meets itself.
            if !all.contains(&host) {
                all.push(host);
            }
        }
        LocalOnly { also: all.into() }
    }

    /// Says why this address may not be connected to. The text names its host and nothing else of it, which could be a key.
    pub fn check(&self, address: &str) -> Result<(), String> {
        let url = Url::parse(address).map_err(|_| refusal("its address can't be read"))?;
        let (host, port) = (url.host_str().unwrap_or_default(), url.port_or_known_default());
        if is_here(host) || self.also.iter().any(|h| h.name == host && (h.port.is_none() || h.port == port)) {
            return Ok(());
        }
        Err(refusal(&format!("{host} is neither on this computer nor on the user's list")))
    }

    /// Says why this model may not be asked. Whether its name leads to where it seems to is only known once it is connected to.
    pub fn may_ask(&self, model: &dyn Model) -> Result<(), String> {
        match model.address() {
            _ if model.is_local() => Ok(()),
            Some(address) => self.check(&address),
            None => Err(refusal(&format!("{} does not say that it runs on this computer", model.behind()))),
        }
    }

    /// The same model, which only answers as far as the switch allows, whoever asks it and from wherever.
    pub fn model(&self, model: Arc<dyn Model>) -> Arc<dyn Model> {
        Arc::new(Held(self.clone(), model))
    }

    /// Makes a client that connects to nothing else, once the address of each request was [checked](Self::check). It asks no proxy,
    /// which could be anywhere, and follows no redirect. Whoever sets another policy for those has to check each address again.
    pub fn client(&self, made: ClientBuilder) -> ClientBuilder {
        made.no_proxy().redirect(redirect::Policy::none()).dns_resolver(Arc::new(Names { local: self.clone(), look_up }))
    }

    /// Whether the user trusts this name, at whatever port.
    fn lists(&self, name: &str) -> bool {
        self.also.iter().any(|h| h.name.eq_ignore_ascii_case(name))
    }
}

fn refusal(why: &str) -> String {
    format!("Nothing was sent, since only local models and services may be used here, and {why}. Only the user can change that")
}

pub(crate) fn error(why: String) -> ModelError {
    ModelError::new(ErrorKind::NotAllowed, format!("{why}."))
}

/// Where Ollama passes requests on to for the models that it does not run itself.
pub(crate) const OLLAMA: &str = "https://ollama.com";

/// Refuses a model that Ollama would pass on to `place`, unless the user trusts that.
pub(crate) fn passed_on(model: &str, place: &str) -> Result<(), ModelError> {
    let refused = |why| error(format!("{why}. Ollama does not run {model} itself but passes it on there"));
    LocalOnly::now().map_or(Ok(()), |l| l.check(place)).map_err(refused)
}

/// Whether the name of a model says that Ollama passes it on to its maker, as in `kimi-k2:cloud` and `gpt-oss:120b-cloud`. Then what
/// it is asked leaves this computer, although the server is on it.
pub fn is_cloud_name(model: &str) -> bool {
    let tag = model.rsplit('/').next().and_then(|last| last.rsplit_once(':')).map(|(_, tag)| tag.trim().to_lowercase());
    tag.is_some_and(|t| t == "cloud" || t.ends_with("-cloud"))
}

/// Refuses such a one, whatever interface it is asked by, unless the user trusts that. Gives whether it is one.
pub(crate) fn cloud_by_name(model: &str) -> Result<bool, ModelError> {
    if is_cloud_name(model) { passed_on(model, OLLAMA).map(|()| true) } else { Ok(false) }
}

/// The same by what `/api/show` of Ollama says about the model, whatever the user called it. Gives whether the server runs it itself.
pub(crate) fn runs_itself(model: &str, about: &Value) -> Result<bool, ModelError> {
    let said = |field: &str| about[field].as_str().filter(|t| !t.is_empty());
    match (said("remote_host"), said("remote_model")) {
        (None, None) => Ok(true),
        (at, _) => passed_on(model, at.unwrap_or(OLLAMA)).map(|()| false).map_err(|e| {
            // Programs that treat a model here in another way than one elsewhere go by the name.
            error(format!("{} Its name should say so, by an end such as :cloud", e.message))
        }),
    }
}

/// Asks the model, unless a switch that this runs under says no. Then the request is kept as refused, if requests are kept.
pub(crate) fn ask<'a>(model: &'a dyn Model, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
    match LocalOnly::now().map(|l| l.may_ask(model)) {
        Some(Err(why)) => Box::pin(async move { Note::keeps(&model.behind(), async |_| Err(error(why))).await }),
        _ => model.reply(r, heard),
    }
}

struct Held(LocalOnly, Arc<dyn Model>);

impl Model for Held {
    fn name(&self) -> &str {
        self.1.name()
    }
    fn behind(&self) -> String {
        self.1.behind()
    }
    fn window(&self) -> Option<u64> {
        self.1.window()
    }
    fn is_local(&self) -> bool {
        self.1.is_local()
    }
    fn address(&self) -> Option<String> {
        self.1.address()
    }
    fn reply<'a>(&'a self, r: Request<'a>, heard: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
        Box::pin(self.0.hold(async move { ask(self.1.as_ref(), r, heard).await }))
    }
}

type LookUp = fn(&str) -> io::Result<Vec<SocketAddr>>;

fn look_up(name: &str) -> io::Result<Vec<SocketAddr>> {
    Ok((name, 0).to_socket_addrs()?.collect())
}

/// Looks names up for a client. A name of this computer that leads elsewhere is not followed there.
struct Names {
    local: LocalOnly,
    look_up: LookUp,
}

impl Resolve for Names {
    fn resolve(&self, name: Name) -> Resolving {
        let (name, look_up) = (name.as_str().to_string(), self.look_up);
        let may_be_elsewhere = !is_here(&name) && self.local.lists(&name);
        Box::pin(async move {
            // The system can take seconds for it.
            let mut all = tokio::task::spawn_blocking({
                let name = name.clone();
                move || look_up(&name)
            }).await??;
            if !may_be_elsewhere {
                all.retain(|a| a.ip().is_loopback());
                if all.is_empty() {
                    return Err(Elsewhere(refusal(&format!("{name} leads to no address of this computer"))).into());
                }
            }
            Ok(Box::new(all.into_iter()) as Addrs)
        })
    }
}

/// A name that does not lead to where it may.
#[derive(Debug)]
struct Elsewhere(String);

impl std::fmt::Display for Elsewhere {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Elsewhere {}

/// Why the switch did not let this connection be made, if that is what the error is about.
pub(crate) fn why_refused(e: &reqwest::Error) -> Option<String> {
    let mut at: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(e) = at {
        if let Some(no) = e.downcast_ref::<Elsewhere>() {
            return Some(no.0.clone());
        }
        at = e.source();
    }
    None
}

/// The clients for one service: the usual one, and one for whoever asks under the switch.
pub struct Clients {
    usual: Client,
    make: Box<dyn Fn() -> ClientBuilder + Send + Sync>,
    /// It keeps its connections, so it is made anew only for another list.
    held: Arc<Mutex<Option<(LocalOnly, Client)>>>,
}

impl Clients {
    pub fn new(make: impl Fn() -> ClientBuilder + Send + Sync + 'static) -> reqwest::Result<Clients> {
        Ok(Clients { usual: make().build()?, make: Box::new(make), held: Arc::default() })
    }

    /// The one to ask this address with now, or why it may not be asked. Each request has to come here first.
    pub fn to(&self, address: &str) -> Result<Client, String> {
        let Some(local) = LocalOnly::now() else { return Ok(self.usual.clone()) };
        local.check(address)?;
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, client)) = held.as_ref().filter(|(of, _)| *of == local) {
            return Ok(client.clone());
        }
        let client = local.client((self.make)()).build().map_err(|e| format!("The HTTP client can't start: {e}"))?;
        *held = Some((local, client.clone()));
        Ok(client)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_near_this_computer_is_not_public() {
        for a in ["8.8.8.8", "172.32.0.1", "100.128.0.1", "2606:4700::1"] {
            assert!(is_public(a.parse().unwrap()), "{a}");
        }
        for a in ["127.0.0.1", "10.1.1.1", "172.16.0.1", "192.168.1.1", "169.254.169.254", "100.64.0.1", "0.0.0.0", "224.0.0.1", "255.255.255.255", "192.0.2.1", "::1", "::",
            "fe80::1", "fd00::1", "ff02::1", "::ffff:127.0.0.1", "::ffff:10.0.0.1", "64:ff9b::7f00:1", "2002:7f00:1::", "2001:0:1::", "2001:db8::1"] {
            assert!(!is_public(a.parse().unwrap()), "{a}");
        }
    }
    use crate::model::http::{Api, Http};
    use crate::model::Message;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn only_this_computer_and_the_list_of_the_user_are_allowed() {
        let l = LocalOnly::new(["192.168.0.7:8080", "Box.Example", " [FD00::1]:80 ", "10.0.0.1:443"]).unwrap();
        for url in [
            "http://127.0.0.1:1/v1", "http://localhost:1234", "http://LOCALHOST/", "http://[::1]:80/v1", "http://127.8.9.1", "http://192.168.0.7:8080/v1",
            "https://box.example/x", "http://box.example:99", "http://[fd00::1]/v1", "https://10.0.0.1/v1", "http://0x7f.1/",
        ] {
            assert_eq!(l.check(url), Ok(()), "{url}");
        }
        for url in [
            "http://192.168.0.7/v1", "http://192.168.0.7:8081", "http://box.example.evil.test", "http://a.box.example/", "http://[fd00::1]:81/", "http://10.0.0.1/",
            "http://localhost.evil.example/", "http://localhost@evil.example/", "http://127.0.0.1.evil.example/", "http://0.0.0.0:1/", "http://localhost./",
            "https://api.example.com/v1", "http://[::ffff:192.168.0.2]/", "127.0.0.1:80", "", "file:///x", "http://127.0.0.1 .evil.example/",
        ] {
            assert!(l.check(url).is_err(), "{url}");
        }
        let said = LocalOnly::default().check("https://me:hidden@api.example.com/v1?key=alsohidden").unwrap_err();
        assert!(said.contains("api.example.com") && !said.contains("hidden"), "{said}");
    }

    /// A server on this computer that passes the model on makes it none of this computer, with or without the switch.
    #[test]
    fn a_model_in_the_cloud_of_ollama_does_not_count_as_local() {
        use crate::model::ollama::Ollama;
        for (name, local) in [("m", true), ("m:8b", true), ("cloud", true), ("m:cloud", false), ("me/m:8b-Cloud", false)] {
            let url = "http://127.0.0.1:11434";
            assert_eq!(Http::new(Api::ChatCompletions, url, name).is_local(), local, "{name}");
            assert_eq!(Ollama::new(url, name).is_local(), local, "{name}");
        }
    }

    #[test]
    fn a_list_that_can_not_be_meant_is_refused() {
        for text in ["", " ", "*", "*.example", "http://box", "box/v1", "box:", "box:99999", "a b", "me@box", "box:80:80", "[::1]:80:80", "fd00::1", "box?x", ":80", "[::1", "b\u{f6}x"] {
            assert!(LocalOnly::new([text]).is_err(), "{text:?}");
        }
        // Also in what was saved, so that a damaged file does not allow more or less without a word.
        assert!(serde_json::from_str::<Reach>(r#"{"local_only":["*"]}"#).is_err());
        let l = Reach::LocalOnly(LocalOnly::new(["box:80", "box:80", "[::2]"]).unwrap());
        let text = serde_json::to_string(&l).unwrap();
        assert_eq!(text, r#"{"local_only":["box:80","[::2]"]}"#);
        assert_eq!(serde_json::from_str::<Reach>(&text).unwrap(), l);
        assert_eq!(serde_json::to_string(&Reach::Anywhere).unwrap(), r#""anywhere""#);
        assert_eq!("on".parse(), Ok(Reach::LocalOnly(LocalOnly::default())));
        assert_eq!("off".parse(), Ok(Reach::Anywhere));
        assert_eq!("box:80, [::2]".parse(), Ok(l));
        assert!("".parse::<Reach>().is_err() && "on,".parse::<Reach>().is_err());
    }

    #[tokio::test]
    async fn work_under_two_switches_is_held_to_both() {
        let new = |all: &[&str]| LocalOnly::new(all).unwrap();
        let (a, b) = (new(&["x", "y:1", "z:2"]), new(&["x:5", "y:1", "z:3", "w"]));
        assert_eq!(a.and(&b).also(), ["x:5", "y:1"]);
        // A list within itself stays as it is, however often.
        let c = new(&["box", "box:80"]);
        assert_eq!(c.hold(c.hold(c.hold(async { LocalOnly::now() }))).await, Some(c.clone()));
        assert_eq!(LocalOnly::now(), None);
        let inside = a.hold(b.hold(async { Asker::default().asks(async { LocalOnly::now() }).await })).await;
        assert_eq!(inside, Some(a.and(&b)));
    }

    /// An address of this computer that is not one of its own names, as another computer would have.
    fn elsewhere() -> IpAddr {
        let s = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        // Sends nothing.
        let ip = s.connect("192.0.2.1:9").and_then(|()| s.local_addr()).map(|a| a.ip()).ok();
        ip.filter(|ip| !ip.is_loopback()).unwrap_or(std::net::Ipv4Addr::UNSPECIFIED.into())
    }

    #[tokio::test]
    async fn a_name_of_this_computer_that_leads_elsewhere_is_not_followed() {
        let l = tokio::net::TcpListener::bind((elsewhere(), 0)).await.unwrap();
        let (port, count) = (l.local_addr().unwrap().port(), Arc::new(AtomicUsize::new(0)));
        let counts = count.clone();
        tokio::spawn(async move {
            while l.accept().await.is_ok() {
                counts.fetch_add(1, Ordering::SeqCst);
            }
        });
        fn wrong(name: &str) -> io::Result<Vec<SocketAddr>> {
            assert!(name == "localhost" || name == "box");
            Ok(vec![SocketAddr::new(elsewhere(), 0)])
        }
        let get = |local: LocalOnly, host: &str| {
            let made = local.client(Client::builder()).timeout(std::time::Duration::from_secs(1));
            made.dns_resolver(Arc::new(Names { local, look_up: wrong })).build().unwrap().get(format!("http://{host}:{port}/")).send()
        };
        let e = get(LocalOnly::default(), "localhost").await.unwrap_err();
        assert!(why_refused(&e).is_some_and(|w| w.contains("localhost leads to no address")), "{e:?}");
        // Nor if somebody listed it.
        assert!(why_refused(&get(LocalOnly::new(["localhost"]).unwrap(), "localhost").await.unwrap_err()).is_some());
        assert_eq!(count.load(Ordering::SeqCst), 0);
        // The same way does lead there for one that the user trusts.
        assert!(why_refused(&get(LocalOnly::new(["box"]).unwrap(), "box").await.unwrap_err()).is_none());
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_model_that_does_not_say_where_it_is_gets_nothing() {
        struct Unknown;
        impl Model for Unknown {
            fn name(&self) -> &str {
                "unknown"
            }
            fn reply<'a>(&'a self, _: Request<'a>, _: &'a mut Heard<'a>) -> BoxFuture<'a, Result<Reply, ModelError>> {
                panic!("it was asked")
            }
        }
        let messages = [Message::User("Hello".into())];
        let request = Request { system: "", tools: &[], messages: &messages, max_output: None };
        for model in [Arc::new(Unknown) as Arc<dyn Model>, Arc::new(Http::new(Api::ChatCompletions, "http://192.0.2.1:9/v1", "far"))] {
            let e = LocalOnly::default().model(model).reply(request, &mut |_| {}).await.unwrap_err();
            assert!(e.kind == ErrorKind::NotAllowed && !e.may_pass() && e.message.contains("Nothing was sent"), "{e}");
        }
    }
}
