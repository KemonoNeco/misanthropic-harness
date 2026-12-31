//! HistorySearch and HistoryRead, for the main agent of a session that is saved. What they do is in [`crate::history`].

use super::*;
use crate::guard::Shared;
use crate::history::History;
use serde::Deserialize;
use serde_json::json;

/// What the model is told about looking beyond the place where it is.
pub(crate) const EVERYWHERE: &str = "Also what you learned elsewhere, such as in private messages. Without this, only what is from here is \
    found, since others read this conversation. Only when your user asks for it";
pub(crate) const SEARCH: &str = "HistorySearch";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    query: String,
    #[serde(default)]
    everywhere: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    message: i64,
    #[serde(default)]
    everywhere: bool,
}

enum Ask {
    Search(SearchArgs),
    Read(ReadArgs),
}

struct HistoryTool(Spec, Arc<History>, Arc<Shared>);

pub(crate) fn tools(history: &Arc<History>, shared: &Arc<Shared>) -> Vec<Arc<dyn Tool>> {
    let tool = |name: &str, text: &str, field: &str, about: Value| {
        let mut properties = json!({ field: about });
        if history.is_limited() {
            properties["everywhere"] = json!({"type": "boolean", "description": EVERYWHERE});
        }
        let schema = json!({"type": "object", "properties": properties, "required": [field], "additionalProperties": false});
        Arc::new(HistoryTool(Spec::new(name, text, schema), history.clone(), shared.clone())) as Arc<dyn Tool>
    };
    vec![
        tool(
            SEARCH,
            "Finds words in the saved conversations about this project: earlier sessions, and this one before it was summed up. Use \
             it when the user speaks of something from before that you don't know, or to see how an error was solved last time.",
            "query",
            json!({"type": "string", "description": "A few telling words, such as a name, a path or a part of an error"}),
        ),
        tool(
            "HistoryRead",
            "Shows a message that HistorySearch found, with those before and after it.",
            "message",
            json!({"type": "integer", "description": "Its number"}),
        ),
    ]
}

impl HistoryTool {
    fn ask(&self, input: &Value) -> Result<Ask, String> {
        let name = &self.0.name;
        Ok(if name == SEARCH { Ask::Search(args(name, input)?) } else { Ask::Read(args(name, input)?) })
    }
}

impl Tool for HistoryTool {
    fn spec(&self) -> &Spec {
        &self.0
    }

    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        self.ask(input).map(|_| Plan::from(Access::Own))
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (ask, history, shared) = (self.ask(job.input()), self.1.clone(), self.2.clone());
        blocking(move || {
            let found = ask.and_then(|ask| match ask {
                Ask::Search(a) => history.search(&a.query, a.everywhere),
                Ask::Read(a) => history.read(a.message, a.everywhere),
            });
            // What a connector or the web gave back then is still theirs, and must not get into the memory from here.
            let told = found.map(|(text, foreign)| {
                foreign.iter().for_each(|(by, theirs)| shared.heard(*by, theirs));
                text
            });
            told.into()
        })
    }
}
