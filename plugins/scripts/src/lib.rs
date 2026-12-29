//! Lets an agent write a script that reads and searches a lot, and get only what the script says about it.
//!
//! A script runs in the engine that workflows use, with no files, network or programs of its own. All it can do is call tools
//! that read, and each call goes through the guard as one of the agent's own: the same rules, questions, refusals and records.
//! So a script can do nothing that the agent could not do itself, one call at a time.
//!
//! In one way it can do less. A script can turn what it read into any other form, in which nobody would recognise it in a web
//! address. So once it has looked at files or the history, it can't go to the web any more, and one that holds a key can't at all.

use futures::future::BoxFuture;
use misan_harness::guard::Job;
use misan_harness::plugin::{Caller, Plugin, Registry};
use misan_harness::tools::output::Keeper;
use misan_harness::tools::workflow::script::{check_calls, run_calls, Call, Whose, PRINT_BYTES};
use misan_harness::tools::{args, cut, Access, Output, Plan, Spec, Tool};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

const NAME: &str = "ToolScript";
const SCRIPT_BYTES: usize = 200_000;
/// What a script can make of the agent's time.
const CALLS: u32 = 50;
const TIME: Duration = Duration::from_secs(5 * 60);
/// How much of what it gives back the model sees. The rest is in a file.
const SHOWN: usize = 30_000;
const ERROR_BYTES: usize = 2_000;
/// The tools that a script can call. All of them only read.
const LOOK: &[&str] = &["Read", "Glob", "Grep", "LSP", "HistorySearch", "HistoryRead"];
const WEB: &[&str] = &["WebSearch", "WebFetch"];

/// Adds the tool `ToolScript` for every agent.
#[derive(Clone, Copy, Debug, Default)]
pub struct Scripts;

impl Plugin for Scripts {
    fn name(&self) -> &str {
        "scripts"
    }
    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.tool(ToolScript(spec()));
        Ok(())
    }
}

struct ToolScript(Spec);

fn all() -> String {
    [LOOK, WEB].concat().join(", ")
}

fn spec() -> Spec {
    let text = format!(
        "Runs a JavaScript text that makes many reading calls in one step and gives you only what it prints. Use it when you \
         would need many calls and only want the answer. In it, await call('Grep', {{pattern: 'x'}}) gives the text that the tool \
         would give you, and throws if the call fails or is refused. print(...) and return give you the result. Promise.all makes \
         calls at the same time. It can call {}, as far as you have them: at most {CALLS} times, in {} minutes. The web tools \
         only work before it has used the others. It has no imports, files, network, timers or clock. Read a file yourself \
         before you edit it.",
        all(),
        TIME.as_secs() / 60
    );
    let schema = json!({
        "type": "object",
        "properties": {
            "script": {"type": "string", "description": "The body of an async function"},
            "args": {"description": "Any JSON value. The script sees it as args"}
        },
        "required": ["script"],
        "additionalProperties": false
    });
    Spec::new(NAME, text, schema)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    script: String,
    args: Option<Value>,
}

impl Args {
    fn read(input: &Value) -> Result<Args, String> {
        let mut a: Args = args(NAME, input)?;
        // The script gets them as they were given, with the nulls in them.
        a.args = input.get("args").filter(|v| !v.is_null()).cloned();
        Ok(a)
    }
}

impl Tool for ToolScript {
    fn spec(&self) -> &Spec {
        &self.0
    }

    fn parallel(&self) -> bool {
        true
    }

    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let a = Args::read(input)?;
        if a.script.trim().is_empty() {
            return Err("script is empty.".into());
        }
        if a.script.len() > SCRIPT_BYTES {
            return Err(format!("The script is too long. The most is {SCRIPT_BYTES} bytes."));
        }
        check_calls(&a.script).map_err(|e| shortened(&e, ERROR_BYTES))?;
        // By itself it touches nothing. The guard decides about each of its calls.
        Ok(Access::Own.into())
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (a, caller, keeper) = (Args::read(job.input()), job.caller(), job.keeper());
        // The model never sees the keys of the environment, but a user can have written one in a message.
        let in_args = |a: &Args| a.args.as_ref().is_some_and(|v| job.holds_key(&v.to_string()));
        let has_key = a.as_ref().is_ok_and(|a| job.holds_key(&a.script) || in_args(a));
        Box::pin(async move {
            match (a, caller) {
                (Ok(a), Some(caller)) => work(a, caller, keeper, has_key).await,
                (Err(e), _) => Output::error(e),
                (_, None) => Output::error("Only an agent can run a script, not another tool."),
            }
        })
    }
}

/// Makes the calls of one script.
#[derive(Clone)]
struct Calls {
    caller: Caller,
    /// Whose words it got so far.
    whose: Arc<Mutex<Whose>>,
}

impl Calls {
    async fn make(self, c: Call) -> Result<String, String> {
        let gave = self.caller.call(&c.tool, c.input).await;
        self.whose.lock().unwrap_or_else(PoisonError::into_inner).hears(&c.tool, &gave);
        if gave.error {
            return Err(format!("{}: {}", c.tool, gave.text));
        }
        Ok(match gave.images.len() {
            0 => gave.text,
            1 => format!("{}\n[1 picture is not in here, since a script can't see it. Read it yourself.]", gave.text),
            n => format!("{}\n[{n} pictures are not in here, since a script can't see them. Read them yourself.]", gave.text),
        })
    }
}

/// Runs a script to its end, and puts together what the model gets.
async fn work(a: Args, caller: Caller, keeper: Keeper, has_key: bool) -> Output {
    let calls = Calls { caller, whose: Arc::default() };
    let mut has_looked = false;
    // The calls come here in the order in which the script makes them, so none overtakes the first look.
    let ran = run_calls(a.script, a.args.map(|v| v.to_string()), (CALLS, TIME), |c| {
        let tool = c.tool.as_str();
        let no = if LOOK.contains(&tool) {
            has_looked = true;
            None
        } else if !WEB.contains(&tool) {
            Some(format!("A script can't call {tool}. It can call {}. Call other tools yourself.", all()))
        } else if has_key {
            Some(format!(
                "This script or its args holds a key or password, so it can't call {tool}: it could send the key in a form that \
                 nobody recognises. Leave the key out, or call {tool} yourself."
            ))
        } else if has_looked {
            Some(format!(
                "This script already read files or the history, so it can't call {tool} any more: what it read could get out that \
                 way. Go to the web first, in a script of its own, or call {tool} yourself."
            ))
        } else {
            None
        };
        let calls = calls.clone();
        async move {
            match no {
                Some(why) => Err(why),
                None => calls.make(c).await,
            }
        }
    });
    let ran = ran.await;
    let whose = *calls.whose.lock().unwrap_or_else(PoisonError::into_inner);

    let (mut text, error, mut gave) = match ran.result {
        Ok(returned) => (String::new(), false, ran.log + &returned),
        Err(why) => {
            let why = shortened(why.trim_end_matches('.'), ERROR_BYTES);
            let had = if ran.log.is_empty() { "" } else { " Until then it printed:\n" };
            (format!("The script failed after {} calls: {why}.{had}", ran.asked), true, ran.log)
        }
    };
    gave.truncate(gave.trim_end().len());
    if gave.is_empty() && !error {
        gave = "The script printed and returned nothing.".into();
    }
    text += cut(&gave, SHOWN);
    if gave.len() > SHOWN {
        text += &format!("\n[{} more bytes were left out. {}]", gave.len() - cut(&gave, SHOWN).len(), whose.keep(&gave, ran.lost, &keeper));
    }
    if ran.lost > 0 {
        text += &format!(
            "\n[{} more bytes that the script printed are lost, since it can print about {} MB. Print less, or in several scripts.]",
            ran.lost,
            PRINT_BYTES / 1_000_000
        );
    }
    text += &match ran.unfinished {
        0 => String::new(),
        1 => "\n[1 call was not waited for, and was stopped.]".into(),
        n => format!("\n[{n} calls were not waited for, and were stopped.]"),
    };
    Output { error, ..Output::ok(whose.marks(text)) }
}

fn shortened(s: &str, most: usize) -> String {
    let short = cut(s, most);
    if short.len() == s.len() { short.into() } else { format!("{short} [{} more bytes were left out]", s.len() - short.len()) }
}
