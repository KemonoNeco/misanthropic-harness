//! Lets an agent search the web, with a service behind the tool WebSearch of the harness, which has none of its own:
//! [Brave Search](https://brave.com/search/api/), which needs a key, or a [SearXNG](https://docs.searxng.org) server that the user
//! runs, which needs none.
//!
//! The harness asks the user before a search, since the words leave this computer, and marks what was found as text by others. The key
//! goes along in a header, only to the address of the service, and redirects are not followed. It is in no error and no result.
//! If some engines of a SearXNG server fail while others find something, nothing says so, since the trait [`Search`] only gives results
//! or an error.
//!
//! Whoever takes the key from an environment variable has to remove that one, so that no command gets it.
//!
//! ```no_run
//! # fn offer(mut config: misan_harness::session::Config, key: Option<&str>) -> Result<(), String> {
//! use misan_plugin_search::Service;
//! Service::brave(key.map(|k| ("BRAVE_KEY", k)))?.offer(&mut config);
//! // Or a server of one's own. Its settings.yml must list json under search.formats.
//! Service::searxng("http://127.0.0.1:8888")?.offer(&mut config);
//! # Ok(()) }
//! ```

pub mod settings;

use futures::future::BoxFuture;
use misan_harness::local::Clients;
use misan_harness::session::Config;
use misan_harness::tools::web::{Hit, Search};
use misan_harness::wire::{self, Answer};
use reqwest::header::{HeaderValue, ACCEPT, USER_AGENT};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;
use url::Url;

/// The most that is loaded of an answer.
const BODY_BYTES: usize = 4 << 20;
/// How many results are looked at. The harness shows fewer, but may leave some out by their domain first.
const HITS: usize = 100;
/// How long to wait before each new try if the service is busy. The harness gives a search 30 seconds.
const AGAIN: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(2)];
/// Brave refuses longer queries.
const CHARS: usize = 400;
const WORDS: usize = 50;
/// Codes of Brave, which says a wrong key with the status of a wrong query.
const BAD_KEY: &str = "SUBSCRIPTION_TOKEN_INVALID";
const USED_UP: &str = "QUOTA_LIMITED";
/// Usual engines of SearXNG, by the names that it gives them.
const ENGINES: [&str; 10] =
    ["google", "bing", "duckduckgo", "brave", "startpage", "qwant", "mojeek", "yahoo", "wikipedia", "wikidata"];

#[derive(Clone)]
struct Key {
    /// The variable that it is from.
    name: String,
    value: String,
    header: HeaderValue,
}

#[derive(Clone)]
enum Kind {
    /// Without a key, it only says that there is none.
    Brave(Option<Key>),
    Searxng,
}

/// A search service. Take its settings only from the user, never from a project.
#[derive(Clone)]
pub struct Service {
    kind: Kind,
    base: Url,
    clients: Arc<Clients>,
}

impl fmt::Debug for Service {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} at {}", self.name(), self.base)
    }
}

/// The address of a service. No error repeats it, since it can hold a password.
fn address(text: &str, has_key: bool) -> Result<Url, String> {
    let mut url = Url::parse(text.trim()).map_err(|_| "The address of the search service is not valid. It looks like http://127.0.0.1:8888")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("The address of the search service must start with https:// or http://.".into());
    }
    let here = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if has_key && url.scheme() != "https" && !here {
        return Err("The address of the search service must start with https://, since a key goes there.".into());
    }
    if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
        return Err("The address of the search service must have no user name, no ? and no #.".into());
    }
    let path = url.path().trim_end_matches('/').to_string();
    url.set_path(&path);
    Ok(url)
}

impl Service {
    fn new(kind: Kind, at: &str) -> Result<Service, String> {
        let base = address(at, matches!(kind, Kind::Brave(_)))?;
        let client = || {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                // Another place must get neither the key nor the query.
                .redirect(reqwest::redirect::Policy::none())
                .referer(false)
                // As in WebFetch: the address of a proxy can hold a password, which would go along with each request.
                .no_proxy()
        };
        let clients = Clients::new(client).map_err(|e| format!("The HTTP client can't start: {e}"))?;
        Ok(Service { kind, base, clients: Arc::new(clients) })
    }

    /// Brave Search with a key, given with the name of the variable that it is from. Without one, each search says so and sends
    /// nothing.
    pub fn brave(key: Option<(&str, &str)>) -> Result<Service, String> {
        let key = key.map(|(name, value)| (name, value.trim())).filter(|(_, value)| !value.is_empty()).map(|(name, value)| {
            let mut header = HeaderValue::try_from(value).map_err(|_| "The key for Brave Search has characters that no key has.")?;
            header.set_sensitive(true);
            Ok::<_, String>(Key { name: name.into(), value: value.into(), header })
        });
        Service::new(Kind::Brave(key.transpose()?), "https://api.search.brave.com")
    }

    /// The SearXNG server at this address, such as one that the user runs.
    pub fn searxng(address: &str) -> Result<Service, String> {
        Service::new(Kind::Searxng, address)
    }

    /// The same service at another address, such as a gateway of a company. It gets the key.
    pub fn at(mut self, at: &str) -> Result<Service, String> {
        self.base = address(at, matches!(self.kind, Kind::Brave(_)))?;
        Ok(self)
    }

    /// The host that gets each query, with its port if that is not the usual one.
    pub fn host(&self) -> String {
        let host = self.base.host_str().unwrap_or_default();
        self.base.port().map_or_else(|| host.into(), |p| format!("{host}:{p}"))
    }

    /// The variable with its key, and the key.
    pub fn key(&self) -> Option<(&str, &str)> {
        match &self.kind {
            Kind::Brave(Some(key)) => Some((&key.name, &key.value)),
            _ => None,
        }
    }

    /// Whether it can find nothing, since it needs a key and has none.
    pub fn lacks_key(&self) -> bool {
        matches!(self.kind, Kind::Brave(None))
    }

    /// Puts it behind the tool WebSearch of a session, which keeps the key out of all that it saves or shows.
    pub fn offer(&self, to: &mut Config) {
        if let Some((name, key)) = self.key() {
            to.settings.hide_key(name, key);
        }
        to.search = Some(Arc::new(self.clone()));
    }

    fn name(&self) -> &'static str {
        match self.kind {
            Kind::Brave(_) => "Brave Search",
            Kind::Searxng => "The SearXNG server",
        }
    }

    fn failed(&self, what: impl fmt::Display) -> String {
        format!("{} {what}.", self.name())
    }

    async fn find(&self, query: &str, allowed: &[String], blocked: &[String]) -> Result<Vec<Hit>, String> {
        let query = with_domains(query, allowed, blocked);
        let mut url = self.base.clone();
        // It only reaches this computer if the user wants that.
        let client = self.clients.to(url.as_str()).map_err(|why| format!("{why}."))?;
        let request = match &self.kind {
            Kind::Brave(None) => return Err("There is no key for Brave Search. Nothing was sent. Only the user can set one up.".into()),
            Kind::Brave(Some(key)) => {
                if query.chars().count() > CHARS || query.split_whitespace().count() > WORDS {
                    return Err(format!("Nothing was sent. Brave Search takes at most {CHARS} characters and {WORDS} words, with the domains."));
                }
                url.set_path(&format!("{}/res/v1/web/search", url.path().trim_end_matches('/')));
                let more = [("count", "20"), ("result_filter", "web"), ("text_decorations", "false")];
                url.query_pairs_mut().append_pair("q", &query).extend_pairs(more);
                client.get(url).header("X-Subscription-Token", key.header.clone())
            }
            Kind::Searxng => {
                url.set_path(&format!("{}/search", url.path().trim_end_matches('/')));
                url.query_pairs_mut().append_pair("q", &query).append_pair("format", "json");
                client.get(url)
            }
        };
        let request = request.header(ACCEPT, "application/json").header(USER_AGENT, "misan").build();
        let request = request.map_err(|e| self.failed(format!("can't be asked: {}", why(e))))?;
        let mut waits = AGAIN.iter();
        loop {
            // It has no body, so it can always be copied.
            let again = request.try_clone().ok_or("The request can't be repeated.")?;
            let r = wire::send(wire::Part::Search, &client, again).await.map_err(|e| self.failed(format!("can't be reached: {}", why(e))))?;
            let status = r.status().as_u16();
            if status == 200 {
                return self.read(&body(r).await.map_err(|e| self.failed(e))?);
            }
            // Its own words go to nobody, since they can be by anyone and repeat the key.
            let said = body(r).await.unwrap_or_default();
            let said: Value = serde_json::from_slice(&said).unwrap_or_default();
            let code = said["error"]["code"].as_str().unwrap_or_default();
            // Several searches at once are too many for a small plan. A server of SearXNG would only lock the user out for longer.
            if let (429, Kind::Brave(_), false) = (status, &self.kind, code == USED_UP) {
                if let Some(wait) = waits.next() {
                    tokio::time::sleep(*wait).await;
                    continue;
                }
            }
            return Err(self.failed(self.refused(status, code, &query)));
        }
    }

    /// What an answer without results means.
    fn refused(&self, status: u16, code: &str, query: &str) -> String {
        match (&self.kind, status) {
            (Kind::Brave(_), 429) if code == USED_UP => {
                "gives no more results, since what the key allows is used up. The user has to look at their plan".into()
            }
            (_, 429) => "gets too many searches at the moment. Try again later".into(),
            (Kind::Brave(_), 401 | 403) => "did not take the key. The user has to look at it".into(),
            (Kind::Brave(_), _) if code == BAD_KEY => "did not take the key. The user has to look at it".into(),
            (Kind::Searxng, 403) => "refused. The user has to add json to search.formats in its settings.yml, or its limiter is on".into(),
            // SearXNG takes such a word as a wish to go to another service.
            (Kind::Searxng, 300..=399) if query.split_whitespace().any(|w| w.starts_with("!!")) => {
                "leads to another address, which is not followed, since a word of the query starts with !!. Search without that".into()
            }
            (_, 300..=399) => "leads to another address, which is not followed. The user has to look at the one in the settings".into(),
            _ => format!("answered with the status {status}"),
        }
    }

    fn read(&self, body: &[u8]) -> Result<Vec<Hit>, String> {
        let strange = || self.failed("gave no answer of a search. The address in the settings may be wrong");
        // The error of the reader can hold a part of the text.
        let all: Value = serde_json::from_slice(body).map_err(|_| strange())?;
        let (list, text) = match self.kind {
            // Without a page, that part is missing.
            Kind::Brave(_) if all["type"] == "search" && all["web"].is_null() => return Ok(vec![]),
            Kind::Brave(_) => (&all["web"]["results"], "description"),
            Kind::Searxng => (&all["results"], "content"),
        };
        let list = list.as_array().ok_or_else(strange)?;
        let hits: Vec<_> = list.iter().filter_map(|r| self.hit(r, text)).take(HITS).collect();
        if hits.is_empty() {
            // Results in another form than ours are not the same as none.
            if !list.is_empty() {
                return Err(strange());
            }
            if let Some(silent) = silent(&all["unresponsive_engines"]) {
                return Err(self.failed(format!("found nothing, but {silent}")));
            }
        }
        Ok(hits)
    }

    /// Nothing for what has no address.
    fn hit(&self, r: &Value, text: &str) -> Option<Hit> {
        let clean = |name: &str| {
            let text: String = r[name].as_str().unwrap_or_default().chars().filter(|c| !c.is_control() || c.is_whitespace()).collect();
            match &self.kind {
                // The session hides the key too, but not a part of it, once a long text was cut.
                Kind::Brave(Some(key)) => plain(&text).replace(&key.value, "[hidden key]"),
                _ => text,
            }
        };
        Some(Hit { title: clean("title"), url: r["url"].as_str().map(|_| clean("url"))?, snippet: clean(text) })
    }
}

impl Search for Service {
    fn address(&self) -> Option<String> {
        Some(self.base.to_string())
    }

    fn search<'a>(&'a self, query: &'a str, allowed: &'a [String], blocked: &'a [String]) -> BoxFuture<'a, Result<Vec<Hit>, String>> {
        Box::pin(self.find(query, allowed, blocked))
    }
}

/// Both services, and most engines behind the second, know `site:`. The harness leaves out what comes all the same.
fn with_domains(query: &str, allowed: &[String], blocked: &[String]) -> String {
    let sites: Vec<_> = allowed.iter().map(|d| format!("site:{d}")).collect();
    let mut all = query.trim().to_string();
    match &sites[..] {
        [] => {}
        [one] => all += &format!(" {one}"),
        many => all += &format!(" ({})", many.join(" OR ")),
    }
    blocked.iter().for_each(|d| all += &format!(" -site:{d}"));
    all
}

/// The innermost reason, without the address, which holds the query.
fn why(e: reqwest::Error) -> String {
    let e = e.without_url();
    let mut last: &dyn std::error::Error = &e;
    while let Some(next) = last.source() {
        last = next;
    }
    last.to_string().chars().take(200).collect()
}

async fn body(mut r: Answer) -> Result<Vec<u8>, String> {
    let mut all = vec![];
    while let Some(b) = r.chunk().await.map_err(|e| format!("broke off its answer: {}", why(e)))? {
        if all.len() + b.len() > BODY_BYTES {
            return Err("gave an answer that is too long".into());
        }
        all.extend_from_slice(&b);
    }
    Ok(all)
}

/// Which engines of SearXNG failed, if any. A server can write anything there, so only names that are in our own list are told.
fn silent(all: &Value) -> Option<String> {
    let names: BTreeSet<_> = all.as_array()?.iter().filter_map(|e| e[0].as_str()).collect();
    let known: Vec<_> = ENGINES.into_iter().filter(|e| names.contains(e)).collect();
    let such = if known.is_empty() { String::new() } else { format!(", such as {}", known.join(", ")) };
    (!names.is_empty()).then(|| format!("{} of its engines gave no answer{such}", names.len()))
}

/// Brave writes its texts for a web page, with some characters as names and the words that were looked for in bold.
fn plain(text: &str) -> String {
    let bold = [("<strong>", ""), ("</strong>", "")];
    let names = [("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#x27;", "'"), ("&#39;", "'"), ("&nbsp;", " "), ("&amp;", "&")];
    // In one pass, so that what comes out is not read again.
    let (mut out, mut rest) = (String::with_capacity(text.len()), text);
    while let Some(at) = rest.find(['<', '&']) {
        out += &rest[..at];
        rest = &rest[at..];
        let (mark, stands_for) = bold.iter().chain(&names).find(|(m, _)| rest.starts_with(m)).copied().unwrap_or((&rest[..1], &rest[..1]));
        out += stands_for;
        rest = &rest[mark.len()..];
    }
    out + rest
}
