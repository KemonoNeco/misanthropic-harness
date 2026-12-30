//! The tools that the client sees. There is none that sets a goal, a budget, a limit or a proof, closes a goal or answers a question: that
//! is only for the user, in the harness itself.

use serde::Deserialize;
use serde_json::{json, Value};

/// A call that was understood.
#[derive(Debug, PartialEq)]
pub enum Ask {
    List { from: usize },
    Read { goal: i64, number: Option<i64>, call: Option<i64>, from: usize },
    Search { words: String, goal: Option<i64>, from: usize },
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
    words: String,
    goal: Option<i64>,
    #[serde(default)]
    from: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Items {
    goal: Option<i64>,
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
            "search_results" => one(input, |a: Search| Ask::Search { words: a.words, goal: a.goal, from: a.from }),
            "list_items" => one(input, |a: Items| Ask::Items { goal: a.goal, from: a.from }),
            "add_hint" => one(input, |a: Hint| Ask::Hint { goal: a.goal, text: a.text }),
            "withdraw_item" => one(input, |a: Withdraw| Ask::Withdraw { goal: a.goal, item: a.item, why: a.why }),
            _ => return None,
        })
    }

    pub fn changes(&self) -> bool {
        matches!(self, Ask::Hint { .. } | Ask::Withdraw { .. })
    }

    /// Where the answer begins.
    pub fn from(&self) -> usize {
        match self {
            Ask::List { from } | Ask::Read { from, .. } | Ask::Search { from, .. } | Ask::Items { from, .. } => *from,
            Ask::Hint { .. } | Ask::Withdraw { .. } => 0,
        }
    }

    /// For the record, without the text of a hint, which is in the goal.
    pub fn say(&self, clean: impl Fn(&str) -> String) -> Value {
        match self {
            Ask::List { .. } => json!({}),
            Ask::Read { goal, number, call, .. } => json!({"goal": goal, "number": number, "call": call}),
            Ask::Search { words, goal, .. } => {
                let words = clean(words);
                json!({"words": words[..words.floor_char_boundary(1_000)], "goal": goal})
            }
            Ask::Items { goal, .. } => json!({ "goal": goal }),
            Ask::Hint { goal, .. } => json!({ "goal": goal }),
            Ask::Withdraw { goal, item, .. } => json!({"goal": goal, "item": item}),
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
            "Shows one goal: its state, how it is proven, its work items and facts, and the tool calls that these rest on as evidence. With `number` \
             or `call`, one of these as a whole.",
            json!({
                "goal": number("The number of the goal"),
                "number": number("Only this work item, fact or hint of it, as a whole: the number after #"),
                "call": number("Only this saved call of it, as a whole"),
                "from": from
            }),
            json!(["goal"])
        ),
        tool(
            "search_results",
            "Search results",
            "Finds facts, work items and hints of all goals, or of one, that have all of these words. It doesn't look into saved calls.",
            json!({"words": text("The words, or parts of words"), "goal": number("Only in this goal"), "from": from}),
            json!(["words"])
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
