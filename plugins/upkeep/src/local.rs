//! Whether a job may use a local model now. Nothing here starts a server or loads a model.

use futures::future::BoxFuture;
use reqwest::{redirect, Client, Url};
use serde_json::Value;
use std::time::Duration;

/// A model on a server of the user.
#[derive(Clone, PartialEq)]
pub struct LocalModel {
    /// Such as `http://localhost:1234/v1`.
    pub address: String,
    /// Its name, as the server lists it. Without one, any loaded model will do.
    pub model: Option<String>,
    /// The key that the server wants, if any.
    pub key: Option<String>,
}

/// Without the key.
impl std::fmt::Debug for LocalModel {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("LocalModel").field("address", &self.address).field("model", &self.model).finish_non_exhaustive()
    }
}

/// How much a graphics card has to do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Card {
    pub percent: u32,
    pub memory_mb: u64,
}

/// A card that does less than this counts as free. The windows of the system need up to about 3 GB on large screens.
const FREE: Card = Card { percent: 15, memory_mb: 3_000 };
/// The most time that a question to a server or about the cards may take.
const WAIT: Duration = Duration::from_secs(3);

/// What has to be known about the computer. Tests have one of their own.
pub trait Computer: Send + Sync {
    /// Whether the server answers and has the model loaded. Asking must not load it.
    fn loaded<'a>(&'a self, model: &'a LocalModel) -> BoxFuture<'a, bool>;

    /// All graphics cards, or none if that can't be found out.
    fn cards(&self) -> BoxFuture<'_, Vec<Card>>;
}

/// A model that is loaded already takes no more memory. Else the card has to be free, since the server would load it then.
pub(crate) async fn may_run(computer: &dyn Computer, model: &LocalModel) -> bool {
    if computer.loaded(model).await {
        return true;
    }
    // The cards of this computer say nothing about another one.
    if !is_here(&model.address) {
        return false;
    }
    let cards = computer.cards().await;
    !cards.is_empty() && cards.iter().all(|c| c.percent < FREE.percent && c.memory_mb < FREE.memory_mb)
}

fn is_here(address: &str) -> bool {
    let host = Url::parse(address).ok().and_then(|u| u.host_str().map(str::to_lowercase)).unwrap_or_default();
    host == "localhost" || host == "[::1]" || (host.starts_with("127.") && host.parse::<std::net::Ipv4Addr>().is_ok())
}

/// The real computer. It asks LM Studio, Ollama, llama.cpp and vLLM what is loaded, and `nvidia-smi` about the cards. With
/// cards of other makers, only a loaded model will do.
#[derive(Clone, Copy, Debug, Default)]
pub struct ThisComputer;

/// In this order, since LM Studio lists every model under the last one, loaded or not.
const LISTS: [&str; 3] = ["/api/v0/models", "/api/ps", "/v1/models"];

impl Computer for ThisComputer {
    fn loaded<'a>(&'a self, model: &'a LocalModel) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            // A proxy or another address must not hear of it.
            let client = Client::builder().no_proxy().redirect(redirect::Policy::none()).timeout(WAIT).build();
            let (Ok(client), Ok(address)) = (client, Url::parse(&model.address)) else { return false };
            for path in LISTS {
                let Ok(url) = address.join(path) else { return false };
                let mut ask = client.get(url);
                if let Some(key) = &model.key {
                    ask = ask.bearer_auth(key);
                }
                let answer = match ask.send().await {
                    Ok(answer) => answer,
                    // Nobody is there, or too busy to answer.
                    Err(_) => return false,
                };
                let list = answer.bytes().await.ok().and_then(|b| serde_json::from_slice(&b).ok());
                if let Some(loaded) = list.and_then(|l| lists(path, &l, model.model.as_deref())) {
                    return loaded;
                }
            }
            false
        })
    }

    fn cards(&self) -> BoxFuture<'_, Vec<Card>> {
        Box::pin(async {
            let mut ask = tokio::process::Command::new("nvidia-smi");
            ask.args(["--query-gpu=utilization.gpu,memory.used", "--format=csv,noheader,nounits"]);
            ask.stdin(std::process::Stdio::null()).kill_on_drop(true);
            #[cfg(windows)]
            ask.creation_flags(0x0800_0000); // no console window
            match tokio::time::timeout(WAIT, ask.output()).await {
                Ok(Ok(out)) if out.status.success() => cards(&String::from_utf8_lossy(&out.stdout)),
                _ => vec![],
            }
        })
    }
}

/// Whether this answer of a server says that the model is loaded. Nothing if it does not say.
fn lists(path: &str, answer: &Value, model: Option<&str>) -> Option<bool> {
    let entries = answer.get(if path == "/api/ps" { "models" } else { "data" })?.as_array()?;
    let is_it = |e: &Value| {
        let named = |name: &str| ["id", "name", "model"].iter().any(|k| e[*k].as_str() == Some(name));
        model.is_none_or(|m| named(m) || named(&format!("{m}:latest")))
    };
    // A llama.cpp server for one model answers to every name.
    let only = entries.len() == 1 && entries[0]["owned_by"] == "llamacpp" && entries[0].get("status").is_none();
    let loaded = |e: &Value| match path {
        "/api/v0/models" => e["state"] == "loaded",
        "/api/ps" => true,
        // A llama.cpp server for several models says it for each. Else these two only list what they have loaded.
        _ if e.get("status").is_some() => e["status"]["value"] == "loaded",
        _ => e["owned_by"] == "llamacpp" || e["owned_by"] == "vllm",
    };
    Some(entries.iter().any(|e| (only || is_it(e)) && loaded(e)))
}

/// One line for each card. If one can't be read, nothing is known about all of them.
fn cards(text: &str) -> Vec<Card> {
    let card = |line: &str| {
        let (percent, memory) = line.split_once(',')?;
        Some(Card { percent: percent.trim().parse().ok()?, memory_mb: memory.trim().parse().ok()? })
    };
    text.lines().filter(|l| !l.trim().is_empty()).map(card).collect::<Option<Vec<_>>>().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn what_a_server_has_loaded_is_told_from_what_it_could_load() {
        let studio = json!({"data": [{"id": "small", "state": "loaded"}, {"id": "large", "state": "not-loaded"}]});
        let of = |path, list: &Value, model| lists(path, list, model);
        assert_eq!(of(LISTS[0], &studio, None), Some(true));
        assert_eq!(of(LISTS[0], &studio, Some("small")), Some(true));
        assert_eq!(of(LISTS[0], &studio, Some("large")), Some(false));
        let ollama = json!({"models": [{"name": "small:latest", "model": "small:latest"}]});
        assert_eq!((of(LISTS[1], &ollama, Some("small")), of(LISTS[1], &ollama, Some("x"))), (Some(true), Some(false)));
        assert_eq!(of(LISTS[1], &json!({"models": []}), None), Some(false));
        let all = json!({"data": [{"id": "large", "owned_by": "organization_owner"}]});
        assert_eq!(of(LISTS[2], &all, None), Some(false));
        assert_eq!(of(LISTS[2], &json!({"data": [{"id": "m", "owned_by": "llamacpp"}]}), None), Some(true));
        assert_eq!(of(LISTS[2], &json!({"data": [{"id": "C:/m/q.gguf", "owned_by": "llamacpp"}]}), Some("qwen")), Some(true));
        let several = json!({"data": [{"id": "m", "owned_by": "llamacpp", "status": {"value": "unloaded"}}]});
        assert_eq!(of(LISTS[2], &several, None), Some(false));
        // LM Studio answers with this and status 200 to addresses that it does not know.
        LISTS.iter().for_each(|p| assert_eq!(of(p, &json!({"error": "Unexpected endpoint"}), None), None));
    }

    #[test]
    fn cards_that_can_not_be_read_are_not_taken_for_free() {
        let two = [Card { percent: 3, memory_mb: 1200 }, Card { percent: 97, memory_mb: 9000 }];
        assert_eq!(cards("3, 1200\r\n 97, 9000\r\n"), two);
        assert!(cards("3, 1200\n[N/A], 100\n").is_empty() && cards("No devices were found\n").is_empty() && cards("").is_empty());
    }

    #[test]
    fn only_addresses_of_this_computer_are_here() {
        assert!(["http://localhost:1234/v1", "http://127.0.0.1:8080", "http://[::1]:1"].iter().all(|a| is_here(a)));
        assert!(!["http://192.168.0.2:1234", "http://127.example.test", "", "localhost"].iter().any(|a| is_here(a)));
    }

    #[tokio::test]
    async fn a_server_is_only_asked_for_its_lists_and_one_that_is_not_there_has_nothing_loaded() {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/v1", server.local_addr().unwrap());
        let served = tokio::spawn(async move {
            let mut asked = vec![];
            for body in [r#"{"error":"Unexpected endpoint"}"#, r#"{"models":[{"name":"m"}]}"#] {
                let (mut line, mut got) = (server.accept().await.unwrap().0, vec![0; 4096]);
                let n = line.read(&mut got).await.unwrap();
                let got = String::from_utf8_lossy(&got[..n]).into_owned();
                assert!(got.to_lowercase().contains("authorization: bearer k-1"), "{got}");
                asked.push(got.lines().next().unwrap_or_default().to_string());
                let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                line.write_all(head.as_bytes()).await.unwrap();
            }
            asked
        });
        let model = LocalModel { address, model: Some("m".into()), key: Some("k-1".into()) };
        assert!(!format!("{model:?}").contains("k-1"));
        assert!(ThisComputer.loaded(&model).await);
        assert_eq!(served.await.unwrap(), ["GET /api/v0/models HTTP/1.1", "GET /api/ps HTTP/1.1"]);
        assert!(!ThisComputer.loaded(&model).await);
    }
}
