//! How many conversations a model server on this computer keeps room for at once.
//!
//! A server for GGUF files sets the memory for all of them aside when it starts, on the graphics card as far as it fits. So what it says is what the
//! card holds. Another one that does not say it is taken to have room for one.

use serde_json::Value;
use std::time::Duration;

/// How long the server may take to answer.
const PATIENCE: Duration = Duration::from_secs(3);

/// So many conversations of this many tokens fit at once, as the server at this address says. Nothing if it doesn't.
pub async fn at_once(url: &str, window: u64) -> Option<usize> {
    let root = url.trim_end_matches('/').trim_end_matches("/v1");
    let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).timeout(PATIENCE).build().ok()?;
    let text = client.get(format!("{root}/props")).send().await.ok()?.error_for_status().ok()?.text().await.ok()?;
    fits(&serde_json::from_str(&text).ok()?, window)
}

/// The room of one place is what a conversation in it can have. With longer ones, fewer fit.
fn fits(props: &Value, window: u64) -> Option<usize> {
    let places = props["total_slots"].as_u64().filter(|n| *n > 0)?;
    let each = props["default_generation_settings"]["n_ctx"].as_u64().filter(|n| *n > 0);
    let most = each.map_or(places, |each| places.min(places.saturating_mul(each) / window.max(1)));
    usize::try_from(most.max(1)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn longer_conversations_leave_room_for_fewer() {
        let of = |slots: u64, each: u64| json!({"total_slots": slots, "default_generation_settings": {"n_ctx": each}});
        assert_eq!(fits(&of(4, 32_000), 32_000), Some(4));
        assert_eq!(fits(&of(4, 8_000), 16_000), Some(2));
        assert_eq!(fits(&of(1, 8_000), 32_000), Some(1));
        assert_eq!(fits(&json!({"total_slots": 3}), 32_000), Some(3));
        assert_eq!((fits(&json!({}), 1), fits(&json!({"total_slots": 0}), 1)), (None, None));
    }
}
