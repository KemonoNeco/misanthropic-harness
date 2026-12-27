//! The REST API of Discord.

use futures::future::BoxFuture;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};
use reqwest::{Method, StatusCode};
use serde_json::Value;
use std::time::Duration;

/// Longer than this, a call is not tried again once Discord says to wait.
const MOST_WAIT: f64 = 30.0;

#[derive(Debug, PartialEq)]
pub struct Failed {
    /// Zero if Discord was not reached.
    pub status: u16,
    pub why: String,
}

pub trait Api: Send + Sync {
    /// `path` begins with a slash and can have a query. `reason` is for the audit log of the server. Gives `Null` for an empty answer.
    fn call<'a>(&'a self, method: Method, path: &'a str, body: Option<&'a Value>, reason: Option<&'a str>) -> BoxFuture<'a, Result<Value, Failed>>;
}

pub struct Rest {
    client: reqwest::Client,
}

impl Rest {
    pub fn new(token: &str) -> Result<Rest, String> {
        let mut auth = HeaderValue::from_str(&format!("Bot {token}")).map_err(|_| "The token of the bot has characters that can't be sent.")?;
        auth.set_sensitive(true);
        let headers = HeaderMap::from_iter([(AUTHORIZATION, auth)]);
        let client = reqwest::Client::builder()
            .default_headers(headers)
            .user_agent("DiscordBot (misan, 1.0)")
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Rest { client })
    }
}

impl Api for Rest {
    fn call<'a>(&'a self, method: Method, path: &'a str, body: Option<&'a Value>, reason: Option<&'a str>) -> BoxFuture<'a, Result<Value, Failed>> {
        Box::pin(async move {
            let lost = |e: reqwest::Error| Failed { status: 0, why: format!("Discord can't be reached: {}", e.without_url()) };
            let mut tries = 0;
            loop {
                tries += 1;
                let mut r = self.client.request(method.clone(), format!("https://discord.com/api/v10{path}"));
                if let Some(body) = body {
                    r = r.json(body);
                }
                if let Some(reason) = reason {
                    let short: String = reason.chars().take(400).collect();
                    r = r.header("X-Audit-Log-Reason", utf8_percent_encode(&short, NON_ALPHANUMERIC).to_string());
                }
                let r = r.send().await.map_err(lost)?;
                let status = r.status();
                let text = r.text().await.map_err(lost)?;
                let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                if status == StatusCode::TOO_MANY_REQUESTS && tries < 5 {
                    let wait = value["retry_after"].as_f64().unwrap_or(1.0);
                    if wait <= MOST_WAIT {
                        tokio::time::sleep(Duration::from_secs_f64(wait.max(0.1))).await;
                        continue;
                    }
                }
                if !status.is_success() {
                    let mut why = value["message"].as_str().unwrap_or("no reason given").to_string();
                    // Which field was wrong, if Discord says so.
                    if !value["errors"].is_null() {
                        why = format!("{why}: {}", value["errors"]);
                    }
                    return Err(Failed { status: status.as_u16(), why: why.chars().take(600).collect() });
                }
                return Ok(value);
            }
        })
    }
}
