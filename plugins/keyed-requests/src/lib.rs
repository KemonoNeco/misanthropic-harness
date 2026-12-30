//! Lets an agent use web services with the user's keys, without ever getting a key.
//!
//! The user names each service, its address and where its key goes. The agent names the service and the path. The key is
//! put in after the guard and the user agreed, so it is in no question, no result and no record, and it can only go to the
//! address that the user gave: the agent can't name another, and redirects are not followed.
//!
//! ```no_run
//! # fn main() -> Result<(), String> {
//! use misan_plugin_keyed_requests::{KeyedRequests, Service};
//! let plugin = KeyedRequests::new([
//!     Service::bearer("github", "https://api.github.com", "GH_TOKEN")?.header("Accept", "application/vnd.github+json")?,
//!     Service::in_path("telegram", "https://api.telegram.org", "/bot{key}", "TELEGRAM_TOKEN")?,
//! ]);
//! # Ok(()) }
//! ```

use futures::future::BoxFuture;
use misan_harness::guard::Job;
use misan_harness::plugin::{Plugin, Registry};
use misan_harness::secrets::has_secret;
use misan_harness::tools::{args, cut, Access, Output, Plan, Spec, Tool};
use misan_harness::wire::{self, Part};
use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_LENGTH, CONTENT_TYPE, LOCATION, USER_AGENT};
use serde::Deserialize;
use serde_json::{json, Value};
use std::fmt;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::timeout;
use url::Url;

const TOOL: &str = "ApiRequest";
const METHODS: &[&str] = &["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"];
const WAIT: Duration = Duration::from_secs(60);
/// The most that is loaded of an answer, and that the model gets of it at once.
const BODY_BYTES: usize = 10 << 20;
const TEXT_BYTES: usize = 50_000;
const URL_BYTES: usize = 8_000;
/// What stands for the key in the place that the user gave, and in what is shown.
const KEY: &str = "{key}";
/// In a path, everything is escaped but what never has to be, and the colon of Telegram's keys.
const PLAIN: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~').remove(b':');

#[derive(Clone)]
enum Place {
    /// The name of the header, and what stands before the key in it.
    Header(HeaderName, String),
    /// Between the address and the path of the call.
    Path(String),
    /// The name of an argument in the address.
    Query(String),
}

#[derive(Clone)]
enum Key {
    /// The variable that holds it.
    Env(String),
    Value(String),
}

/// A web service that the agent may use with a key of the user. Take these only from the user, never from a project.
#[derive(Clone)]
pub struct Service {
    name: String,
    base: Url,
    place: Place,
    key: Key,
    headers: HeaderMap,
}

impl fmt::Debug for Service {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Service({} at {})", self.name, self.base)
    }
}

impl Service {
    fn new(name: &str, address: &str, place: Place, variable: &str) -> Result<Service, String> {
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
        if name.is_empty() || name.len() > 40 || !name.chars().all(plain) {
            return Err(format!("the name of a service must be 1 to 40 letters, digits, - and _, not {name:?}"));
        }
        let base = Url::parse(address.trim_end_matches('/')).map_err(|e| format!("the address of {name} is not valid: {e}"))?;
        let here = matches!(base.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        if base.scheme() != "https" && !(here && base.scheme() == "http") {
            return Err(format!("the address of {name} must start with https://, since a key goes there"));
        }
        if base.query().is_some() || base.fragment().is_some() || !base.username().is_empty() || base.password().is_some() {
            return Err(format!("the address of {name} must have no user name, no ? and no #"));
        }
        let headers = HeaderMap::from_iter([(USER_AGENT, HeaderValue::from_static("misan"))]);
        Ok(Service { name: name.into(), base, place, key: Key::Env(variable.into()), headers })
    }

    /// The key goes along as `Authorization: Bearer`. It is in this environment variable of the program.
    pub fn bearer(name: &str, address: &str, variable: &str) -> Result<Service, String> {
        Service::in_header(name, address, "Authorization", "Bearer ", variable)
    }

    /// The key goes into this header, behind `before`, which can be empty.
    pub fn in_header(name: &str, address: &str, header: &str, before: &str, variable: &str) -> Result<Service, String> {
        let header = HeaderName::try_from(header).map_err(|_| format!("{header:?} is not a valid header name"))?;
        Service::new(name, address, Place::Header(header, before.into()), variable)
    }

    /// The key goes into the path, before that of the call, such as `/bot{key}` for Telegram.
    pub fn in_path(name: &str, address: &str, path: &str, variable: &str) -> Result<Service, String> {
        if !path.starts_with('/') || path.matches(KEY).count() != 1 || path.contains(['?', '#']) {
            return Err(format!("the path for the key of {name} must start with / and have {KEY} in it once"));
        }
        Service::new(name, address, Place::Path(path.trim_end_matches('/').into()), variable)
    }

    /// The key goes into the address as this argument. Servers often log addresses, so use a header if the service takes
    /// one.
    pub fn in_query(name: &str, address: &str, argument: &str, variable: &str) -> Result<Service, String> {
        Service::new(name, address, Place::Query(argument.into()), variable)
    }

    /// Uses this key instead of one from a variable.
    pub fn key(mut self, value: &str) -> Service {
        self.key = Key::Value(value.into());
        self
    }

    /// Sends this header with every request.
    pub fn header(mut self, name: &str, value: &str) -> Result<Service, String> {
        let bad = |_| format!("the header {name:?} is not valid");
        let (n, v) = (HeaderName::try_from(name).map_err(|_| bad(()))?, HeaderValue::try_from(value).map_err(|_| bad(()))?);
        self.headers.insert(n, v);
        Ok(self)
    }

    /// The address of a call, with `key` where it goes if that is in the address. What the agent wrote can't lead to
    /// another host, nor out of the path that the user gave.
    fn url(&self, path: &str, key: &str) -> Result<Url, String> {
        if !path.starts_with('/') || path.contains(['#', '\\']) || path.chars().any(char::is_control) {
            return Err("path must start with / and have no #, \\ or line break in it, such as /user/repos?page=2.".into());
        }
        let base = self.base.as_str().trim_end_matches('/');
        let start = match &self.place {
            Place::Path(p) => format!("{base}{}", p.replace(KEY, key)),
            _ => base.to_string(),
        };
        let mut url = Url::parse(&format!("{start}{path}")).map_err(|e| format!("This path makes no valid address: {e}."))?;
        // As the address is written once it was read, for example with escapes.
        let start = Url::parse(&format!("{start}/")).map_err(|e| format!("The address of {} is not valid: {e}.", self.name))?;
        // Some servers read an escaped slash as one, which would make a `..` before it count.
        let decoded = percent_decode_str(path.split('?').next().unwrap_or("")).decode_utf8_lossy().into_owned();
        let up = decoded.split(['/', '\\']).any(|part| part == "..");
        if up || url.origin() != self.base.origin() || !url.path().starts_with(start.path()) {
            return Err(format!("path must stay below the address of {}, without .. in it.", self.name));
        }
        if url.as_str().len() > URL_BYTES {
            return Err(format!("The path is too long. The most is {URL_BYTES} bytes."));
        }
        if let Place::Query(name) = &self.place {
            if url.query_pairs().any(|(n, _)| n == name.as_str()) {
                return Err(format!("Leave out {name}. The key is put in by itself."));
            }
            url.query_pairs_mut().append_pair(name, key);
        }
        Ok(url)
    }
}

/// Adds the tool ApiRequest for these services.
#[derive(Clone, Debug)]
pub struct KeyedRequests {
    services: Vec<Service>,
}

impl KeyedRequests {
    pub fn new(services: impl IntoIterator<Item = Service>) -> KeyedRequests {
        KeyedRequests { services: services.into_iter().collect() }
    }
}

fn wrong(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

impl Plugin for KeyedRequests {
    fn name(&self) -> &str {
        "keyed-requests"
    }

    fn register(&self, to: &mut Registry) -> io::Result<()> {
        let mut ready: Vec<Ready> = vec![];
        for s in &self.services {
            if ready.iter().any(|r| r.service.name.eq_ignore_ascii_case(&s.name)) {
                return Err(wrong(format!("two services are called {}", s.name)));
            }
            let (from, key) = match &s.key {
                Key::Env(name) => {
                    let key = std::env::var(name).map_err(|_| wrong(format!("the variable {name} with the key for {} is not set", s.name)))?;
                    (name.clone(), key)
                }
                Key::Value(v) => (format!("key for {}", s.name), v.clone()),
            };
            let key = key.trim().to_string();
            if key.is_empty() {
                return Err(wrong(format!("the key for {} is empty", s.name)));
            }
            let mut headers = s.headers.clone();
            if let Place::Header(name, before) = &s.place {
                let value = HeaderValue::try_from(format!("{before}{key}"));
                let mut value = value.map_err(|_| wrong(format!("the key for {} can't stand in a header", s.name)))?;
                value.set_sensitive(true);
                headers.insert(name.clone(), value);
            }
            // A server can repeat it, also as it stood in the address.
            let escaped = utf8_percent_encode(&key, PLAIN).to_string();
            let in_query: String = url::form_urlencoded::byte_serialize(key.as_bytes()).collect();
            let mut forms = vec![key.clone(), escaped.clone(), escaped.to_lowercase(), in_query, key.replace('/', "\\/")];
            forms.push(json!(key).to_string().trim_matches('"').to_string());
            forms.iter().for_each(|form| to.settings().hide_key(&from, form));
            // The longest first, since one can be a part of another.
            forms.sort_by_key(|f| std::cmp::Reverse(f.len()));
            forms.dedup();
            let forms = Forms { mark: format!("[hidden: {from}]"), forms };
            let key = if matches!(s.place, Place::Path(_)) { escaped } else { key };
            ready.push(Ready { service: s.clone(), key, headers, forms });
        }
        if !ready.is_empty() {
            to.tool(ApiRequest::new(ready).map_err(wrong)?);
        }
        Ok(())
    }
}

/// A service with its key.
struct Ready {
    service: Service,
    key: String,
    headers: HeaderMap,
    forms: Forms,
}

/// The key as a server can repeat it. The base hides it too, but no short one, and not where a text was cut inside it.
struct Forms {
    mark: String,
    forms: Vec<String>,
}

impl Forms {
    fn hide(&self, text: &str) -> String {
        // In one pass, so that a short key is not looked for in the marks.
        let (mut out, mut rest) = (String::with_capacity(text.len()), text);
        loop {
            let next = self.forms.iter().filter_map(|f| Some((rest.find(f.as_str())?, std::cmp::Reverse(f.len())))).min();
            let Some((at, len)) = next else { return out + rest };
            out += &rest[..at];
            out += &self.mark;
            rest = &rest[at + len.0..];
        }
    }

    fn longest(&self) -> usize {
        self.forms.iter().map(String::len).max().unwrap_or(0)
    }
}

struct ApiRequest {
    spec: Spec,
    client: reqwest::Client,
    services: Arc<[Ready]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestArgs {
    service: String,
    path: String,
    #[serde(default)]
    method: Option<String>,
    /// Taken from the input itself, where null still counts inside it.
    #[serde(default, rename = "body")]
    _body: serde::de::IgnoredAny,
}

/// A call as it would be sent.
struct Sending<'a> {
    to: &'a Ready,
    path: String,
    method: &'static str,
    body: Option<(&'static str, String)>,
}

impl ApiRequest {
    fn new(services: Vec<Ready>) -> Result<ApiRequest, String> {
        let names: Vec<&str> = services.iter().map(|r| r.service.name.as_str()).collect();
        let schema = json!({
            "type": "object",
            "properties": {
                "service": {"type": "string", "enum": names},
                "path": {"type": "string", "description": "Below the address of the service, such as /user/repos?page=2"},
                "method": {"type": "string", "enum": METHODS, "description": "Default: GET"},
                "body": {"description": "An object or list is sent as JSON, a text as it is"}
            },
            "required": ["service", "path"],
            "additionalProperties": false
        });
        let list: Vec<_> = services.iter().map(|r| format!("{} ({})", r.service.name, r.service.base.as_str().trim_end_matches('/'))).collect();
        let text = format!(
            "Sends a request to a web service that the user set up, with the user's key, which is put in by itself. Never ask \
             for the key or write one. Services: {}.",
            list.join(", ")
        );
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            // Another place must not get the key.
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .no_proxy()
            .build()
            .map_err(|e| format!("the HTTP client can't start: {e}"))?;
        Ok(ApiRequest { spec: Spec::new(TOOL, text, schema), client, services: services.into() })
    }
}

fn read<'a>(services: &'a [Ready], input: &Value) -> Result<Sending<'a>, String> {
    let a: RequestArgs = args(TOOL, input)?;
    let Some(to) = services.iter().find(|r| r.service.name == a.service) else {
        let names: Vec<_> = services.iter().map(|r| r.service.name.as_str()).collect();
        return Err(format!("There is no service {:?}. Services: {}.", a.service, names.join(", ")));
    };
    let method = a.method.as_deref().unwrap_or("GET");
    let Some(method) = METHODS.iter().copied().find(|m| m.eq_ignore_ascii_case(method)) else {
        return Err(format!("method must be one of {}.", METHODS.join(", ")));
    };
    if a.path.contains(KEY) || has_secret(&a.path) {
        return Err("Leave the key out of the path. It is put in by itself.".into());
    }
    let body = match input.get("body") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let is_json = serde_json::from_str::<Value>(s).is_ok_and(|v| v.is_object() || v.is_array());
            Some((if is_json { "application/json" } else { "text/plain; charset=utf-8" }, s.clone()))
        }
        Some(v) => Some(("application/json", v.to_string())),
    };
    if body.is_some() && matches!(method, "GET" | "HEAD") {
        return Err(format!("A {method} request has no body. Put arguments into the path, or use another method."));
    }
    Ok(Sending { to, path: a.path, method, body })
}

/// All texts of a body, each on a line of its own, so that the guard sees a key or address after a line break.
fn texts(v: &Value, to: &mut String) {
    match v {
        Value::Object(o) => o.iter().for_each(|(k, v)| {
            to.push('\n');
            to.push_str(k);
            texts(v, to);
        }),
        Value::Array(a) => a.iter().for_each(|v| texts(v, to)),
        Value::String(s) => {
            to.push('\n');
            to.push_str(s);
        }
        v => {
            to.push('\n');
            to.push_str(&v.to_string());
        }
    }
}

impl Tool for ApiRequest {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let s = read(&self.services, input)?;
        let service = &s.to.service;
        // Never with the key: the question, the rules and the reviewer see this.
        let shown = service.url(&s.path, KEY)?.to_string().replace("%7Bkey%7D", KEY);
        let says = Some(format!("{} {shown} with your key for {}", s.method, service.name));
        // Rules can be about a service or one way to use it, such as `ApiRequest(github:GET)` or `ApiRequest(github:*)`.
        let names = vec![format!("{}:{}", service.name, s.method)];
        if matches!(s.method, "GET" | "HEAD") {
            return Ok(Plan { says, names, ..Access::Web(shown).into() });
        }
        // The user gave the address itself, so only what the agent wrote counts as sent.
        let mut sends = s.path.clone();
        input.get("body").into_iter().for_each(|b| texts(b, &mut sends));
        Ok(Plan { says, names, sends: Some(sends), ..Access::Outside.into() })
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (client, services) = (self.client.clone(), self.services.clone());
        Box::pin(async move {
            let work = async {
                let s = read(&services, job.input())?;
                let (service, method) = (&s.to.service, s.method);
                let url = service.url(&s.path, &s.to.key)?;
                let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
                let mut request = client.request(method, url).headers(s.to.headers.clone());
                if let Some((kind, body)) = s.body {
                    if !s.to.headers.contains_key(CONTENT_TYPE) {
                        request = request.header(CONTENT_TYPE, kind);
                    }
                    request = request.body(body);
                } else if !matches!(s.method, "GET" | "HEAD" | "DELETE") {
                    // Some servers refuse a change that does not say so.
                    request = request.header(CONTENT_LENGTH, 0);
                }
                let changes = !matches!(s.method, "GET" | "HEAD");
                let done = match timeout(WAIT, answer(request, &s.to.forms)).await {
                    Ok(done) => done,
                    Err(_) => Err(format!("no whole answer came within {} seconds", WAIT.as_secs())),
                };
                done.map(|a| (service.name.clone(), a)).map_err(|e| {
                    let half = if changes { " It may have been done all the same, so look before you send it again." } else { "" };
                    format!("The request to {} failed: {e}.{half}", service.name)
                })
            };
            let (name, a) = match work.await {
                Ok(done) => done,
                Err(e) => return Output::error(e),
            };
            let mut text = format!("{}\nFrom the service {name}:\n", a.status);
            let part = cut(&a.text, TEXT_BYTES);
            text += part;
            if part.len() < a.text.len() {
                text += &format!("\n[{} bytes left out. {}]", a.text.len() - part.len(), job.keeper().keep(&a.text, true));
            }
            if a.cut {
                text += &format!("\n[Only the first {BODY_BYTES} bytes were loaded.]");
            }
            Output { text, error: !a.fine, ..Output::default() }
        })
    }
}

struct Answer {
    status: String,
    fine: bool,
    text: String,
    cut: bool,
}

/// An error without the address, since the key can be in it.
fn why(e: reqwest::Error) -> String {
    let e = e.without_url();
    let mut last: &dyn std::error::Error = &e;
    while let Some(next) = last.source() {
        last = next;
    }
    last.to_string()
}

/// The key is taken out before anything is cut, since a part of it would not be recognised.
async fn answer(request: reqwest::RequestBuilder, key: &Forms) -> Result<Answer, String> {
    let (client, request) = request.build_split();
    let mut r = wire::send(Part::Service, &client, request.map_err(why)?).await.map_err(why)?;
    let status = r.status();
    let kind = r.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let moved = r.headers().get(LOCATION).filter(|_| status.is_redirection());
    let moved = moved.map(|to| format!("It leads to another address, which was not followed: {}\n", cut(&key.hide(&String::from_utf8_lossy(to.as_bytes())), 2000)));
    let (mut body, mut too_long) = (vec![], false);
    while let Some(b) = r.chunk().await.map_err(why)? {
        let room = BODY_BYTES - body.len();
        body.extend_from_slice(&b[..b.len().min(room)]);
        if b.len() > room {
            too_long = true;
            break;
        }
    }
    let text = if body.contains(&0) {
        format!("[{} bytes of the type {:?} that are no text, left out]", body.len(), cut(&key.hide(&kind), 100))
    } else {
        // The last bytes that were loaded may be the start of a key.
        let whole = if too_long { body.len().saturating_sub(key.longest()) } else { body.len() };
        key.hide(&String::from_utf8_lossy(&body[..whole]))
    };
    let text = if text.trim().is_empty() { "[No text]".into() } else { text };
    Ok(Answer { status: format!("Status {status}"), fine: status.is_success(), text: moved.unwrap_or_default() + &text, cut: too_long })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_can_not_lead_to_another_host_or_out_of_the_address() {
        let s = Service::bearer("x", "https://api.example.test/v1", "K").unwrap();
        assert_eq!(s.url("/a b?c=d", "").unwrap().as_str(), "https://api.example.test/v1/a%20b?c=d");
        assert_eq!(s.url("//evil.test/a", "").unwrap().host_str(), Some("api.example.test"));
        assert_eq!(s.url("/@evil.test", "").unwrap().host_str(), Some("api.example.test"));
        for path in ["", "a", "https://evil.test/", "@evil.test/", ".evil.test/", ":80/", "/../admin", "/a/%2e%2e/%2E./b", "/a#b", "/..%2fadmin", "/a%2F..%2f../b", "/%2e%2E%5cb", "/\\evil.test", "/a\nb"] {
            assert!(s.url(path, "").is_err(), "{path:?}");
        }
        let t = Service::in_path("t", "https://api.telegram.org/", "/bot{key}", "K").unwrap();
        assert_eq!(t.url("/getMe", "12:ab").unwrap().as_str(), "https://api.telegram.org/bot12:ab/getMe");
        assert!(t.url("/../getMe", "12:ab").is_err());
    }

    #[test]
    fn services_that_would_give_a_key_away_are_errors() {
        for address in ["http://api.example.test", "ftp://x.test", "https://a:b@x.test", "https://x.test/?a=b", "x"] {
            assert!(Service::bearer("x", address, "K").is_err(), "{address}");
        }
        assert!(Service::bearer("x", "http://localhost:80", "K").is_ok());
        assert!(Service::bearer("a b", "https://x.test", "K").is_err());
        assert!(Service::in_path("x", "https://x.test", "/bot", "K").is_err());
        assert!(Service::bearer("x", "https://x.test", "K").unwrap().header("a b", "c").is_err());
    }
}
