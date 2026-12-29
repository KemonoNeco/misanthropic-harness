//! Tools between the agent and the user, and for finding other tools.

use super::shelf::Shelves;
use super::*;
use crate::guard::{Approver, Choice, Shared};
use serde::de::IgnoredAny;
use serde::Deserialize;
use serde_json::json;
use std::sync::atomic::Ordering;

fn none() -> Value {
    json!({"type": "object", "properties": {}, "additionalProperties": false})
}

pub struct EnterPlanMode(Spec, Arc<Shared>);

impl EnterPlanMode {
    pub fn new(shared: Arc<Shared>) -> EnterPlanMode {
        let text = "Starts plan mode: only reading files and web pages works until the user agrees to a plan. For work \
                    whose approach the user should see first.";
        EnterPlanMode(Spec::new("EnterPlanMode", text, none()), shared)
    }
}

impl Tool for EnterPlanMode {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, _: &Value, _: &Path) -> Result<Plan, String> {
        Ok(Access::Own.into())
    }
    fn run(&self, _: Job) -> BoxFuture<'static, Output> {
        self.1.plan_mode.store(true, Ordering::SeqCst);
        let text = "Plan mode is on. Read what you need, then show the plan with ExitPlanMode.";
        Box::pin(async move { Output::ok(text) })
    }
}

pub struct ExitPlanMode(Spec, Arc<Shared>);

impl ExitPlanMode {
    pub fn new(shared: Arc<Shared>) -> ExitPlanMode {
        let schema = json!({
            "type": "object",
            "properties": {"plan": {"type": "string", "description": "The whole plan"}},
            "required": ["plan"],
            "additionalProperties": false
        });
        ExitPlanMode(Spec::new("ExitPlanMode", "Shows the plan to the user. Plan mode ends if they agree.", schema), shared)
    }
}

impl Tool for ExitPlanMode {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            plan: String,
        }
        let a: Args = args("ExitPlanMode", input)?;
        if a.plan.trim().is_empty() {
            return Err("plan is empty.".into());
        }
        if !self.1.plan_mode.load(Ordering::SeqCst) {
            return Err("Plan mode is not on.".into());
        }
        Ok(Plan { always_ask: true, ..Access::Own.into() })
    }
    fn run(&self, _: Job) -> BoxFuture<'static, Output> {
        self.1.plan_mode.store(false, Ordering::SeqCst);
        Box::pin(async { Output::ok("The user agreed to the plan. Plan mode is off.") })
    }
}

pub struct AskUserQuestion(Spec, Arc<dyn Approver>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AskArgs {
    questions: Vec<Choice>,
    /// Claude Code's models can send this. It says nothing to the user.
    #[serde(default, rename = "metadata")]
    _metadata: IgnoredAny,
}

impl AskUserQuestion {
    pub fn new(user: Arc<dyn Approver>) -> AskUserQuestion {
        let option = json!({
            "type": "object",
            "properties": {"label": {"type": "string"}, "description": {"type": "string"}},
            "required": ["label"],
            "additionalProperties": false
        });
        let question = json!({
            "type": "object",
            "properties": {
                "question": {"type": "string"},
                "options": {"type": "array", "items": option, "minItems": 2, "maxItems": 4},
                "multi_select": {"type": "boolean"}
            },
            "required": ["question", "options"],
            "additionalProperties": false
        });
        let schema = json!({
            "type": "object",
            "properties": {"questions": {"type": "array", "items": question, "minItems": 1, "maxItems": 4}},
            "required": ["questions"],
            "additionalProperties": false
        });
        let text = "Asks the user to choose, when only they can decide. They can also answer in their own words.";
        AskUserQuestion(Spec::new("AskUserQuestion", text, schema), user)
    }
}

impl Tool for AskUserQuestion {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let a: AskArgs = args("AskUserQuestion", input)?;
        if !(1..=4).contains(&a.questions.len()) {
            return Err("Ask 1 to 4 questions.".into());
        }
        if a.questions.iter().any(|q| !(2..=4).contains(&q.options.len())) {
            return Err("Each question needs 2 to 4 options.".into());
        }
        Ok(Access::Own.into())
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let user = self.1.clone();
        Box::pin(async move {
            let Ok(a) = args::<AskArgs>("AskUserQuestion", job.input()) else { return Output::error("Wrong arguments.") };
            let Some(answers) = user.choose(&a.questions).await else {
                return Output::error("Nobody is there to answer. Decide yourself if you safely can.");
            };
            let pairs = a.questions.iter().zip(&answers).map(|(q, a)| format!("{}\nAnswer: {a}", q.question));
            let text = pairs.collect::<Vec<_>>().join("\n\n");
            // Only the answers are the user's words. The model wrote the questions.
            Output { user_said: Some(answers.join("\n")), ..Output::ok(text) }
        })
    }
}

/// Finds tools whose schema is held back to keep requests small.
pub struct ToolSearch {
    spec: Spec,
    held: Vec<(Spec, XTool)>,
    /// What came since the session began, if anything can.
    shelves: Option<Arc<Shelves>>,
}

/// Else a model takes a tool that it has for one that is missing.
const NONE: &str = "No tool matches. This only finds tools that are not in your list yet. All others are in it already, and you can call them right \
    away. Those of an MCP server are called mcp__server__tool.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    query: String,
    max_results: Option<usize>,
}

impl ToolSearch {
    pub(crate) fn new(held: Vec<(Spec, XTool)>, shelves: Option<Arc<Shelves>>) -> ToolSearch {
        let names: Vec<_> = held.iter().map(|(s, _)| s.name.as_str()).collect();
        let more = if shelves.is_some() { ". More can come while you work, which you are told then" } else { "" };
        let text = format!(
            "Loads tools that are not in your list yet, so that you can call them. Query: \"select:Name,Name\" for exact \
             names, or words to search for; +word must be in the name. Available: {}{more}",
            names.join(", ")
        );
        let schema = json!({
            "type": "object",
            "properties": {
                "query": {"type": "string"},
                "max_results": {"type": "integer", "description": "Default: 5"}
            },
            "required": ["query"],
            "additionalProperties": false
        });
        ToolSearch { spec: Spec::new("ToolSearch", text, schema), held, shelves }
    }

    /// The tools, and the names that none has.
    fn find<'a>(&self, a: &'a SearchArgs) -> (Vec<(Spec, XTool)>, Vec<&'a str>) {
        let came = self.shelves.iter().flat_map(|s| s.all()).map(|t| (t.spec().clone(), t.kind()));
        let held: Vec<_> = self.held.iter().cloned().chain(came).collect();
        if let Some(names) = a.query.strip_prefix("select:") {
            let mut names: Vec<_> = names.split(',').map(str::trim).filter(|n| !n.is_empty()).collect();
            let found: Vec<_> = held.into_iter().filter(|(s, _)| names.contains(&s.name.as_str())).collect();
            names.retain(|n| found.iter().all(|(s, _)| s.name != *n));
            return (found, names);
        }
        let query = a.query.to_lowercase();
        let score = |s: &Spec| -> usize {
            let (name, text) = (s.name.to_lowercase(), s.description.to_lowercase());
            let needed = |w: &str| w.strip_prefix('+').is_none_or(|w| name.contains(w));
            if !query.split_whitespace().all(needed) {
                return 0;
            }
            let words = query.split_whitespace().map(|w| w.trim_start_matches('+')).filter(|w| !w.is_empty());
            words.map(|w| 3 * name.contains(w) as usize + text.contains(w) as usize).sum()
        };
        let mut hits: Vec<_> = held.into_iter().map(|t| (score(&t.0), t)).filter(|(n, _)| *n > 0).collect();
        hits.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
        (hits.into_iter().take(a.max_results.unwrap_or(5).max(1)).map(|(_, t)| t).collect(), vec![])
    }
}

impl Tool for ToolSearch {
    fn spec(&self) -> &Spec {
        &self.spec
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        args::<SearchArgs>("ToolSearch", input)?;
        Ok(Access::Own.into())
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let out = match args::<SearchArgs>("ToolSearch", job.input()) {
            Err(e) => Output::error(e),
            Ok(a) => match self.find(&a) {
                (f, _) if f.is_empty() => Output::ok(NONE),
                (f, missing) => {
                    let mut text: String = f.iter().map(|(s, _)| format!("{}: {}\n", s.name, s.description)).collect();
                    if !missing.is_empty() {
                        text += &format!("Not among the tools to load: {}", missing.join(", "));
                    }
                    let loaded = f.iter().map(|(s, k)| (s.name.clone(), *k)).collect();
                    Output { loaded, ..Output::ok(format!("You can call these from your next step on:\n{text}")) }
                }
            },
        };
        Box::pin(async move { out })
    }
}
