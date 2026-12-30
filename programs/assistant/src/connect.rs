//! The connection to the service of the model, by one of its interfaces. The bot in `programs/discord` uses it too.

use misan_harness::model::http::{Api, Http, Sizes};
use misan_harness::model::ollama::{Check, Ollama};
use misan_harness::model::{Model, ModelError};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Where Ollama listens unless the user says otherwise.
pub const OLLAMA: &str = "http://127.0.0.1:11434";

/// How the service is asked.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Responses,
    Chat,
    /// Ollama's own interface, which takes the size of the context and how long the model stays loaded. Its requests wait in one
    /// line for the whole program, where those that somebody waits for go first.
    Ollama,
}

impl std::str::FromStr for Kind {
    type Err = String;
    fn from_str(text: &str) -> Result<Kind, String> {
        Ok(match text {
            "responses" => Kind::Responses,
            "chat" => Kind::Chat,
            "ollama" => Kind::Ollama,
            other => return Err(format!("--api is responses, chat or ollama, not {other}.")),
        })
    }
}

/// What is known of the service and its model.
#[derive(Clone, Copy)]
pub struct Connection<'a> {
    pub kind: Kind,
    pub url: &'a str,
    pub model: &'a str,
    pub key: Option<&'a str>,
    /// How much the user wants the model to hold. Ollama loads it with this much.
    pub window: Option<u64>,
    pub effort: Option<&'a str>,
    pub sizes: &'a Sizes,
}

impl Connection<'_> {
    fn http(&self, api: Api) -> Http {
        let model = Http::new(api, self.url, self.model).sizes(self.sizes);
        let model = self.key.iter().fold(model, |m, key| m.key(key));
        let model = self.window.iter().fold(model, |m, tokens| m.window(*tokens));
        self.effort.iter().fold(model, |m, level| m.effort(level))
    }

    fn ollama(&self) -> Ollama {
        let model = Ollama::new(self.url, self.model).sizes(self.sizes);
        let model = self.key.iter().fold(model, |m, key| m.key(key));
        let model = self.window.iter().fold(model, |m, tokens| m.context(*tokens));
        self.effort.iter().fold(model, |m, level| m.effort(level))
    }

    fn api(&self) -> Option<Api> {
        match self.kind {
            Kind::Responses => Some(Api::Responses),
            Kind::Chat => Some(Api::ChatCompletions),
            Kind::Ollama => None,
        }
    }

    pub fn model(&self) -> Arc<dyn Model> {
        match self.api() {
            Some(api) => Arc::new(self.http(api)),
            None => Arc::new(self.ollama()),
        }
    }

    /// Asks the service how much the model can hold, unless the user said so. Ollama is asked then too, since the model may hold less
    /// than the user wants. The models that were made with these sizes know it then.
    pub async fn find_size(&self) {
        match self.api() {
            None => self.ollama().find_size().await,
            Some(api) if self.window.is_none() => drop(self.sizes.find(&self.http(api)).await),
            Some(_) => {}
        }
    }

    /// The names of the models that the service has.
    pub async fn models(&self) -> Result<Vec<String>, ModelError> {
        match self.api() {
            Some(api) => self.sizes.models(&self.http(api)).await,
            None => self.ollama().models().await,
        }
    }

    /// The connection test, which only Ollama's own interface has.
    pub async fn check(&self) -> Result<Check, String> {
        if self.kind != Kind::Ollama {
            return Err("The check needs --api ollama.".into());
        }
        self.ollama().check().await.map_err(|e| e.to_string())
    }
}
