//! The tools that the client sees. There is none that sets a goal, a budget, a limit or a proof, closes a goal or answers a question: that
//! is only for the user, in the harness itself.

use serde::Deserialize;
use serde_json::{json, Value};

/// What can be looked for.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Sort {
    Goal,
    /// What has to be so for a goal.
    Criterion,
    Item,
    Fact,
    Hint,
}

/// A call that was understood.
#[derive(Debug, PartialEq)]
pub enum Ask {
    List { from: usize },
    Read { goal: i64, number: Option<i64>, call: Option<i64>, from: usize },
    Search { words: String, goal: Option<i64>, kind: Option<Sort>, state: Option<String>, from: usize },
    /// How far the map of a goal was gone through, and how many of the files are checked that it is proven by.
    Coverage { goal: i64 },
    /// What was found, and nobody looked at yet.
    Leads { goal: Option<i64>, from: usize },
    /// What changed in a goal after the change with this number.
    Changes { goal: i64, after: i64, from: usize },
    Items { goal: Option<i64>, from: usize },
    Hint { goal: i64, text: String },
    Withdraw { goal: i64, item: i64, why: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    #[serde(default)]
    from: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    goal: i64,
    number: Option<i64>,
    call: Option<i64>,
    #[serde(default)]
    from: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    #[serde(default)]
    words: String,
    goal: Option<i64>,
    kind: Option<Sort>,
    state: Option<String>,
    #[serde(default)]
    from: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Coverage {
    goal: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Several {
    goal: Option<i64>,
    #[serde(default)]
    from: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Changes {
    goal: i64,
    #[serde(default)]
    after: i64,
    #[serde(default)]
    from: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hint {
    goal: i64,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Withdraw {
    goal: i64,
    item: i64,
    why: String,
}

impl Ask {
    /// Nothing if there is no such tool. The inner error says what is wrong with the arguments.
    pub fn read(tool: &str, input: Value) -> Option<Result<Ask, String>> {
        fn one<T: for<'a> Deserialize<'a>>(input: Value, to: impl FnOnce(T) -> Ask) -> Result<Ask, String> {
            serde_json::from_value(input).map(to).map_err(|e| format!("The arguments don't fit: {e}"))
        }
        Some(match tool {
            "list_goals" => one(input, |a: List| Ask::List { from: a.from }),
            "read_goal" => one(input, |a: Read| Ask::Read { goal: a.goal, number: a.number, call: a.call, from: a.from }).and_then(|a| match a {
                Ask::Read { number: Some(_), call: Some(_), .. } => Err("Give `number` or `call`, not both.".into()),
                a => Ok(a),
            }),
            "search_results" => one(input, |a: Search| Ask::Search { words: a.words, goal: a.goal, kind: a.kind, state: a.state, from: a.from }),
            "read_coverage" => one(input, |a: Coverage| Ask::Coverage { goal: a.goal }),
            "list_leads" => one(input, |a: Several| Ask::Leads { goal: a.goal, from: a.from }),
            "list_changes" => one(input, |a: Changes| Ask::Changes { goal: a.goal, after: a.after, from: a.from }),
            "list_items" => one(input, |a: Several| Ask::Items { goal: a.goal, from: a.from }),
            "add_hint" => one(input, |a: Hint| Ask::Hint { goal: a.goal, text: a.text }),
            "withdraw_item" => one(input, |a: Withdraw| Ask::Withdraw { goal: a.goal, item: a.item, why: a.why }),
            _ => return None,
        })
    }

    /// Its tool, and what the history of decisions keeps of the arguments.
    pub fn shown(&self, clean: &dyn Fn(&str) -> String) -> (&'static str, Value) {
        match self {
            Ask::List { .. } => ("list_goals", json!({})),
            Ask::Read { goal, number, call, .. } => ("read_goal", json!({"goal": goal, "number": number, "call": call})),
            Ask::Search { words, goal, .. } => ("search_results", json!({"words": clean(words), "goal": goal})),
            Ask::Coverage { goal } => ("read_coverage", json!({ "goal": goal })),
            Ask::Leads { goal, .. } => ("list_leads", json!({ "goal": goal })),
            Ask::Changes { goal, after, .. } => ("list_changes", json!({"goal": goal, "after": after})),
            Ask::Items { goal, .. } => ("list_items", json!({ "goal": goal })),
            Ask::Hint { goal, text } => ("add_hint", json!({"goal": goal, "text": clean(text)})),
            Ask::Withdraw { goal, item, why } => ("withdraw_item", json!({"goal": goal, "item": item, "why": clean(why)})),
        }
    }

    pub fn changes(&self) -> bool {
        matches!(self, Ask::Hint { .. } | Ask::Withdraw { .. })
    }

    /// Where the answer begins.
    pub fn from(&self) -> usize {
        match self {
            Ask::List { from } | Ask::Read { from, .. } | Ask::Search { from, .. } | Ask::Items { from, .. } | Ask::Leads { from, .. }
            | Ask::Changes { from, .. } => *from,
            Ask::Coverage { .. } | Ask::Hint { .. } | Ask::Withdraw { .. } => 0,
        }
    }
}

/// Always the same, whatever the user allows, so that the client can keep it.
pub fn list() -> Value {
    let from = json!({"type": "integer", "minimum": 0, "description": "Where a long answer goes on, as the part before it said"});
    let number = |about: &str| json!({"type": "integer", "description": about});
    let text = |about: &str| json!({"type": "string", "description": about});
    let tool = |name: &str, title: &str, about: &str, fields: Value, required: Value| {
        let changes = matches!(name, "add_hint" | "withdraw_item");
        json!({
            "name": name, "title": title, "description": about,
            "inputSchema": {"type": "object", "properties": fields, "required": required, "additionalProperties": false},
            "annotations": {"readOnlyHint": !changes, "destructiveHint": name == "withdraw_item", "idempotentHint": !changes, "openWorldHint": false}
        })
    };
    json!([
        tool("list_goals", "List goals", "Lists the goals of the harness on this computer with their states, the newest first.", json!({"from": from}), json!([])),
        tool(
            "read_goal",
            "Read a goal",
            "Shows one goal: its state and budget, its criteria with how each is proven and who found it so, whether it needs the user, its work items \
             and facts, and the tool calls that these rest on as evidence. With `number` or `call`, one of these as a whole.",
            json!({
                "goal": number("The number of the goal"),
                "number": number("Only this criterion, work item, fact or hint of it, as a whole: the number after #"),
                "call": number("Only this saved call of it, as a whole"),
                "from": from
            }),
            json!(["goal"])
        ),
        tool(
            "search_results",
            "Search results",
            "Lists what the agents found: the facts of all goals, or of one. With `words`, or with a `state` alone, it finds whatever fits, also work items and \
             hints. It doesn't look into saved calls.",
            json!({
                "words": text("The words, or parts of words, up to 1,000 bytes"),
                "goal": number("Only in this goal"),
                "kind": {"type": "string", "enum": ["fact", "item", "hint", "goal", "criterion"], "description": "Only of this kind"},
                "state": {"type": "string", "enum": misan_plugin_goals::State::ALL.iter().map(|s| s.name()).collect::<Vec<_>>(), "description":
                    "Only in this state. A fact is reported, counts, turned_down or withdrawn"},
                "from": from
            }),
            json!([])
        ),
        tool(
            "read_coverage",
            "Read the coverage of a goal",
            "Counts how far the map of a goal was gone through: for each kind of thing that agents found, how many were looked at, by this goal or another \
             one of the project, and how many are planned or set aside. For a goal that is proven by a share of files, it also counts how many of them are \
             checked. That looks at the files as they are now, so one that changed since it was checked doesn't count.",
            json!({"goal": number("The number of the goal")}),
            json!(["goal"])
        ),
        tool(
            "list_leads",
            "List open leads",
            "Lists what the agents of all goals that have not ended, or of the one that you name, found and nobody looked at yet, with what led there. No work item is about these. Those that lie \
             outside of what the user allowed stand apart, since they wait for the user.",
            json!({"goal": number("Only of this goal"), "from": from}),
            json!([])
        ),
        tool(
            "list_changes",
            "List changes of a goal",
            "Lists what happened in a goal, the oldest first, and how it stands now. To follow one that is worked on, call it again with the `after` that the \
             answer names, which gives only what came since.",
            json!({
                "goal": number("The number of the goal"),
                "after": {"type": "integer", "minimum": 0, "description": "Only what came after the change with this number. Default: all"},
                "from": from
            }),
            json!(["goal"])
        ),
        tool(
            "list_items",
            "List work items",
            "Lists the work items of all goals, or of one, with their states.",
            json!({"goal": number("Only of this goal"), "from": from}),
            json!([])
        ),
        tool(
            "add_hint",
            "Add a hint",
            "Adds a hint for the agents that work on a goal. They get it as a text by others, never as the word of the user. Refused unless the user \
             allowed changes.",
            json!({"goal": number("The number of the goal"), "text": text("What the agents should heed, up to 10,000 bytes")}),
            json!(["goal", "text"])
        ),
        tool(
            "withdraw_item",
            "Withdraw a work item",
            "Takes a work item out of a goal, so that no agent does it. Refused unless the user allowed changes.",
            json!({"goal": number("The number of the goal"), "item": number("The number of the work item, after #"), "why": text("The reason")}),
            json!(["goal", "item", "why"])
        )
    ])
}
