//! The service with which the assistant searches the web. Without one, it has no tool for that. The user sets it in `search.json` in
//! the home, either Brave Search with a key, or a SearXNG server, which needs none and can run on the user's own computer:
//!
//! ```json
//! { "service": "brave", "key_env": "BRAVE_KEY" }
//! ```
//! ```json
//! { "service": "searxng", "url": "http://127.0.0.1:8888" }
//! ```
//!
//! `key_env` is the variable that holds the key. As long as it is not set, a search says that there is no key and sends nothing.
//! The user is asked before each search, unless a rule allows it. Only conversations can search, but no work in the background.

use misan_plugin_search::Service;
use serde::Deserialize;
use std::io;
use std::path::Path;

pub(crate) const FILE: &str = "search.json";

#[derive(Deserialize)]
#[serde(tag = "service", rename_all = "lowercase", deny_unknown_fields)]
enum File {
    Brave { key_env: String, url: Option<String> },
    Searxng { url: String },
}

/// Reads what the user set. Gives the service, and the name of the variable for its key, which the program has to remove before it runs
/// any command. `key` gives the value of a variable.
pub fn read(home: &Path, key: impl FnOnce(&str) -> Option<String>) -> Result<Option<(Service, Option<String>)>, String> {
    let file: File = match std::fs::read(home.join(FILE)) {
        Ok(t) => serde_json::from_slice(&t).map_err(|e| unreadable(e.line()))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{FILE} can't be read: {e}")),
    };
    let made = match file {
        File::Brave { key_env, url } => {
            crate::can_be_variable(&key_env, FILE)?;
            let value = key(&key_env);
            let service = Service::brave(value.as_deref().map(|v| (key_env.as_str(), v)));
            url.map_or(service.clone(), |u| service.and_then(|s| s.at(&u))).map(|s| (s, Some(key_env)))
        }
        File::Searxng { url } => Service::searxng(&url).map(|s| (s, None)),
    };
    made.map(Some).map_err(|e| format!("In {FILE}: {e}"))
}

/// Without what the reader says, since that repeats parts of the text, and somebody may have put the key itself there.
fn unreadable(line: usize) -> String {
    format!(
        "{FILE} can't be read, at line {line}. It has to look like {{\"service\": \"brave\", \"key_env\": \"NAME OF THE VARIABLE WITH THE KEY\"}} \
         or {{\"service\": \"searxng\", \"url\": \"http://127.0.0.1:8888\"}}."
    )
}
