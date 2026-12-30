//! What a page, a script and the usual files of a website name. Nothing here is tried out or guessed: only what stands there is found.

use html5gum::{DefaultEmitter, State, Token, Tokenizer};
use serde_json::Value;
use std::collections::BTreeMap;
use url::Url;

const TITLE: usize = 200;
/// A script that was packed can hold tens of thousands of texts.
const MOST: usize = 1_000;
const URL_BYTES: usize = 1_000;

/// Something that the target answers to, as far as it says so.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Endpoint {
    pub url: String,
    pub method: String,
}

/// Endpoints, each with where it stood.
#[derive(Debug, Default)]
pub struct Found {
    pub all: BTreeMap<Endpoint, Vec<&'static str>>,
    /// The parameters that a description names, for those that have any.
    pub parameters: BTreeMap<Endpoint, Vec<String>>,
    /// How many more there were.
    pub left_out: usize,
}

impl Found {
    /// The same, with its parameters.
    pub fn describe(&mut self, url: &Url, method: &str, parameters: &[String], from: &'static str) {
        self.add(url, method, from);
        let mut url = url.clone();
        url.set_fragment(None);
        let key = Endpoint { url: url.into(), method: method.to_uppercase() };
        if !parameters.is_empty() && self.all.contains_key(&key) {
            self.parameters.insert(key, parameters.to_vec());
        }
    }

    pub fn add(&mut self, url: &Url, method: &str, from: &'static str) {
        let mut url = url.clone();
        url.set_fragment(None);
        if !matches!(url.scheme(), "http" | "https") || url.as_str().len() > URL_BYTES {
            return;
        }
        let new = Endpoint { url: url.into(), method: method.to_uppercase() };
        if self.all.len() >= MOST && !self.all.contains_key(&new) {
            self.left_out += 1;
            return;
        }
        let from_all = self.all.entry(new).or_default();
        if !from_all.contains(&from) {
            from_all.push(from);
        }
    }
}

/// What a page names.
#[derive(Debug, Default)]
pub struct Page {
    pub title: Option<String>,
    pub links: Vec<Url>,
    pub forms: Vec<(String, Url)>,
    pub scripts: Vec<Url>,
    /// Descriptions of the API that the page names as such.
    pub apis: Vec<Url>,
    /// The text of the scripts in it.
    pub inline: String,
}

pub fn page(html: &str, at: &Url) -> Page {
    let mut page = Page::default();
    let mut base = at.clone();
    let (mut in_title, mut in_script) = (false, false);
    let mut tokens = Tokenizer::new_with_emitter(html, DefaultEmitter::default());
    while let Some(Ok(token)) = tokens.next() {
        match token {
            Token::StartTag(tag) => {
                let name = String::from_utf8_lossy(&tag.name).into_owned();
                let get = |key: &str| tag.attributes.iter().find(|(k, _)| k.as_slice() == key.as_bytes()).map(|(_, v)| String::from_utf8_lossy(v).trim().to_string());
                let to = |base: &Url, text: Option<String>| base.join(&text?).ok();
                match name.as_str() {
                    "title" if page.title.is_none() => {
                        in_title = true;
                        page.title = Some(String::new());
                        tokens.set_state(State::RcData);
                    }
                    "base" => base = to(at, get("href")).unwrap_or(base),
                    "a" | "area" => page.links.extend(to(&base, get("href"))),
                    "iframe" | "frame" => page.links.extend(to(&base, get("src"))),
                    "form" => {
                        let method = get("method").filter(|m| m.eq_ignore_ascii_case("post")).map_or("GET", |_| "POST");
                        // Without an address, it goes to the page itself.
                        page.forms.extend(to(&base, get("action").or(Some(String::new()))).map(|u| (method.to_string(), u)));
                    }
                    "link" => {
                        let rel = get("rel").unwrap_or_default().to_lowercase();
                        if rel.split_whitespace().any(|r| matches!(r, "service-desc" | "describedby")) {
                            page.apis.extend(to(&base, get("href")));
                        }
                    }
                    "script" => {
                        page.scripts.extend(to(&base, get("src")));
                        in_script = true;
                        tokens.set_state(State::ScriptData);
                    }
                    _ => {}
                }
                if matches!(name.as_str(), "style" | "textarea" | "noscript") {
                    // Their text is none of the page. The one of `noscript` is, with its links.
                    match name.as_str() {
                        "style" => tokens.set_state(State::RawText),
                        "textarea" => tokens.set_state(State::RcData),
                        _ => {}
                    }
                }
            }
            Token::EndTag(tag) => match &tag.name[..] {
                b"title" => in_title = false,
                b"script" => in_script = false,
                _ => {}
            },
            Token::String(text) if in_title => {
                let title = page.title.get_or_insert_default();
                title.push_str(&String::from_utf8_lossy(&text));
                title.truncate(title.floor_char_boundary(TITLE));
            }
            Token::String(text) if in_script => {
                page.inline += &String::from_utf8_lossy(&text);
                page.inline.push('\n');
            }
            _ => {}
        }
    }
    page.title = page.title.map(|t| t.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|t| !t.is_empty());
    page
}

/// The addresses that stand in quotes in a script.
pub fn in_script(script: &str, at: &Url) -> Vec<Url> {
    let mut found = vec![];
    let mut rest = script;
    while let Some(from) = rest.find(['"', '\'', '`']) {
        let quote = rest[from..].chars().next().unwrap_or('"');
        rest = &rest[from + 1..];
        // A quote that ends one text can't begin the next, but which is which can't be told without reading the whole language. So each
        // is tried as a beginning, and what is not all of one address is none.
        let Some(end) = rest.find(quote) else { continue };
        let text = &rest[..end];
        let fits = |c: char| c.is_ascii_alphanumeric() || "/_-.~%?=&:{}$+@,".contains(c);
        let is_path = text.starts_with('/') && !text.starts_with("//") && text.contains(|c: char| c.is_ascii_alphanumeric());
        let is_whole = text.starts_with("https://") || text.starts_with("http://");
        if text.len() <= URL_BYTES && text.chars().all(fits) && (is_path || (is_whole && text.len() > 8)) {
            // What a script puts in later stands as {name}.
            found.extend(at.join(&text.replace("${", "{")).ok());
            rest = &rest[end + 1..];
        }
    }
    found
}

/// What robots.txt names: paths, and the addresses of site maps. The third are lines with patterns, which name no single path.
pub fn robots(text: &str, at: &Url) -> (Vec<Url>, Vec<Url>, usize) {
    let (mut paths, mut maps, mut patterns) = (vec![], vec![], 0);
    for line in text.lines() {
        let Some((key, value)) = line.split('#').next().unwrap_or_default().split_once(':') else { continue };
        let value = value.trim();
        match key.trim().to_lowercase().as_str() {
            "allow" | "disallow" if value.starts_with('/') && value != "/" => {
                if value.contains('*') {
                    patterns += 1;
                } else {
                    paths.extend(at.join(value.trim_end_matches('$')).ok());
                }
            }
            "sitemap" => maps.extend(at.join(value).ok()),
            _ => {}
        }
    }
    (paths, maps, patterns)
}

/// The addresses in a site map, and whether they are those of further maps.
pub fn site_map(text: &str) -> (Vec<Url>, bool) {
    let (mut all, mut is_index, mut place) = (vec![], false, None);
    for Ok(token) in Tokenizer::new(text) {
        match token {
            Token::StartTag(tag) => {
                is_index |= tag.name.eq_ignore_ascii_case(b"sitemapindex");
                place = tag.name.eq_ignore_ascii_case(b"loc").then(String::new);
            }
            Token::String(s) => {
                if let Some(p) = &mut place {
                    p.push_str(&String::from_utf8_lossy(&s));
                }
            }
            Token::EndTag(_) => all.extend(place.take().and_then(|p| Url::parse(p.trim()).ok())),
            _ => {}
        }
    }
    (all, is_index)
}

/// What a description in the form of OpenAPI or Swagger names. None if it is something else.
pub fn open_api(text: &str, at: &Url) -> Option<Vec<(String, Url, Vec<String>)>> {
    let all: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let paths = all["paths"].as_object().filter(|_| all["openapi"].is_string() || all["swagger"].is_string())?;
    let base = match all["servers"][0]["url"].as_str() {
        Some(server) => at.join(server).ok()?,
        None => match (all["host"].as_str(), all["basePath"].as_str().unwrap_or("/")) {
            (Some(host), path) => Url::parse(&format!("{}://{host}{path}", all["schemes"][0].as_str().unwrap_or(at.scheme()))).ok()?,
            (None, path) => at.join(path).ok()?,
        },
    };
    let mut found = vec![];
    for (path, item) in paths {
        // Joined as text, since a path starts with / and would else lose the one of the server.
        let Ok(url) = Url::parse(&format!("{}{path}", base.as_str().trim_end_matches('/'))) else { continue };
        for method in ["get", "put", "post", "delete", "options", "head", "patch"] {
            if item[method].is_object() {
                let both = [&item["parameters"], &item[method]["parameters"]].into_iter().filter_map(Value::as_array).flatten();
                let one = |p: &Value| Some(format!("{} in {}", p["name"].as_str()?, p["in"].as_str()?));
                found.push((method.to_string(), url.clone(), both.filter_map(one).take(50).collect()));
            }
        }
    }
    Some(found)
}

/// Whether an address looks like a description of an API, by its name.
pub fn may_be_api(url: &Url) -> bool {
    let last = url.path().rsplit('/').next().unwrap_or_default().to_lowercase();
    last.ends_with(".json") && ["openapi", "swagger", "api-docs"].iter().any(|n| last.contains(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> Url {
        Url::parse("https://a.example/dir/page").unwrap()
    }

    fn texts(all: &[Url]) -> Vec<&str> {
        all.iter().map(Url::as_str).collect()
    }

    #[test]
    fn a_page_gives_its_title_links_forms_and_scripts() {
        let p = page(
            "<title>Shop &amp;\n more</title><style>a{content:'<a href=no>'}</style><a href='x?a=1&amp;b=2'>x</a><!-- <a href=/hidden> -->\
             <form method=POST action=/login></form><form></form><script src=/app.js></script><script>if (a<b) fetch('/v1/me')</script>\
             <link rel=service-desc href=/spec.json><link rel=stylesheet href=/s.css>",
            &at(),
        );
        assert_eq!(p.title.as_deref(), Some("Shop & more"));
        assert_eq!(texts(&p.links), ["https://a.example/dir/x?a=1&b=2"]);
        assert_eq!(p.forms, [("POST".into(), at().join("/login").unwrap()), ("GET".into(), at())]);
        assert_eq!((texts(&p.scripts), texts(&p.apis)), (vec!["https://a.example/app.js"], vec!["https://a.example/spec.json"]));
        assert_eq!(texts(&in_script(&p.inline, &at())), ["https://a.example/v1/me"]);
    }

    #[test]
    fn a_script_gives_whole_addresses_only() {
        let script = "const a=\"it's\", b='/api/v2/users', c=`/api/items/${id}`, d='https://other.example/x', e='/', f='//', g='text/html', h='/ /'";
        let found = in_script(script, &at());
        assert_eq!(texts(&found), ["https://a.example/api/v2/users", "https://a.example/api/items/%7Bid%7D", "https://other.example/x"]);
    }

    #[test]
    fn robots_maps_and_descriptions_are_read() {
        let (paths, maps, patterns) = robots("User-agent: *\nDisallow: /admin # not for all\nDisallow: /*.bak$\nAllow: /\nSitemap: https://a.example/m.xml", &at());
        assert_eq!((texts(&paths), texts(&maps), patterns), (vec!["https://a.example/admin"], vec!["https://a.example/m.xml"], 1));
        let (all, index) = site_map("<?xml version='1.0'?><urlset><url><loc> https://a.example/x?a=1&amp;b=2 </loc></url></urlset>");
        assert_eq!((texts(&all), index), (vec!["https://a.example/x?a=1&b=2"], false));
        assert!(site_map("<sitemapindex><sitemap><loc>https://a.example/2.xml</loc></sitemap></sitemapindex>").1);
        let found = open_api(r#"{"openapi":"3.0.0","servers":[{"url":"/v1"}],"paths":{"/users/{id}":{"get":{"parameters":[{"name":"full","in":"query"}]},"delete":{},"parameters":[{"name":"id","in":"path"}]}}}"#, &at()).unwrap();
        let id = Url::parse("https://a.example/v1/users/%7Bid%7D").unwrap();
        assert_eq!(found, [("get".into(), id.clone(), vec!["id in path".to_string(), "full in query".into()]), ("delete".into(), id, vec!["id in path".to_string()])]);
        assert!(open_api("{\"paths\":{}}", &at()).is_none());
    }
}
