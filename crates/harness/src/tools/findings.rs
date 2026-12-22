//! Hands the findings of a code review to the program that runs the session, as data instead of text.

use super::*;
use serde::{Deserialize, Serialize};
use serde_json::json;

const MOST: usize = 32;

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    /// As the model named it. Nothing checks that there is such a file.
    pub file: String,
    pub line: Option<u32>,
    pub summary: String,
    pub failure_scenario: String,
    pub category: Option<String>,
    pub severity: Option<Severity>,
    pub verdict: Option<Verdict>,
    // Claude Code's models can send these too. They are not in the schema.
    /// The summary in a few words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_summary: Option<String>,
    /// What became of it, if fixes were made since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Fixed,
    Skipped,
    NoChangeNeeded,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// The change made it or made it worse.
    Important,
    /// It was there before the change.
    PreExisting,
    Nit,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Verdict {
    Confirmed,
    Plausible,
}

/// Gets the findings of each call, most severe first.
pub type Receiver = Arc<dyn Fn(Vec<Finding>) + Send + Sync>;

pub struct ReportFindings(Spec, Receiver);

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Level {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportArgs {
    findings: Vec<Finding>,
    /// Only checked: the program knows what it asked for.
    #[serde(rename = "level")]
    _level: Option<Level>,
}

impl ReportFindings {
    pub fn new(to: Receiver) -> ReportFindings {
        let finding = json!({
            "type": "object",
            "properties": {
                "file": {"type": "string", "description": "Path from the top of the project"},
                "line": {"type": "integer", "minimum": 1},
                "summary": {"type": "string", "description": "What is wrong"},
                "failure_scenario": {"type": "string", "description": "What input or state gives what wrong result"},
                "category": {"type": "string", "description": "Such as correctness or test-coverage"},
                "severity": {"type": "string", "enum": ["important", "pre_existing", "nit"], "description":
                             "important: the change causes it; pre_existing: it was there before"},
                "verdict": {"type": "string", "enum": ["CONFIRMED", "PLAUSIBLE"], "description": "If you checked it"}
            },
            "required": ["file", "summary", "failure_scenario"],
            "additionalProperties": false
        });
        let schema = json!({
            "type": "object",
            "properties": {
                "findings": {"type": "array", "items": finding, "maxItems": MOST},
                "level": {"type": "string", "enum": ["low", "medium", "high", "xhigh", "max"], "description":
                          "How thorough the review was"}
            },
            "required": ["findings"],
            "additionalProperties": false
        });
        let text = "Reports the result of a code review. Call it once, most severe findings first, with an empty list \
                    if there are none. Don't repeat them in your answer.";
        ReportFindings(Spec::new("ReportFindings", text, schema), to)
    }

    fn read(input: &Value) -> Result<Vec<Finding>, String> {
        let a: ReportArgs = args("ReportFindings", input)?;
        if a.findings.len() > MOST {
            return Err(format!("At most {MOST} findings fit. Leave out the least important ones."));
        }
        for (i, f) in a.findings.iter().enumerate() {
            if [&f.file, &f.summary, &f.failure_scenario].iter().any(|t| t.trim().is_empty()) {
                return Err(format!("Finding {} needs file, summary and failure_scenario.", i + 1));
            }
            if f.line == Some(0) {
                return Err(format!("Finding {} has line 0. Lines count from 1.", i + 1));
            }
        }
        Ok(a.findings)
    }
}

impl Tool for ReportFindings {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        ReportFindings::read(input)?;
        Ok(Access::Own.into())
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let to = self.1.clone();
        blocking(move || match ReportFindings::read(job.input()) {
            Ok(all) => {
                let n = all.len();
                to(all);
                Output::ok(format!("Reported {n} findings."))
            }
            Err(e) => Output::error(e),
        })
    }
}
