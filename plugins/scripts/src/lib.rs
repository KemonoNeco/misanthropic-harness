//! Lets an agent write a script that reads and searches a lot, and get only what the script says about it.
//!
//! A script runs in the engine that workflows use, with no files, network or programs of its own. All it can do is call tools
//! that read, and each call goes through the guard as one of the agent's own: the same rules, questions, refusals and records.
//! So a script can do nothing that the agent could not do itself, one call at a time.
//!
//! In one way it can do less. A script can turn what it read into any other form, in which nobody would recognise it in a web
//! address. So once it has looked at files or the history, it can't go to the web any more, and one that holds a key can't at all.
//!
//! Another plugin can run scripts with [`run`], also with more tools than these.

use futures::future::BoxFuture;
use misan_harness::guard::Job;
use misan_harness::plugin::{Caller, Plugin, Registry};
use misan_harness::tools::workflow::script::{check_calls, run_calls, Call, Whose, PRINT_BYTES};
use misan_harness::tools::{args, cut, Access, Output, Plan, Spec, Tool};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// What the tool is called.
pub const NAME: &str = "ToolScript";
const SCRIPT_BYTES: usize = 200_000;
/// What a script can make of the agent's time.
const CALLS: u32 = 50;
const TIME: Duration = Duration::from_secs(5 * 60);
/// How much of what it gives back the model sees. The rest is in a file.
const SHOWN: usize = 30_000;
const ERROR_BYTES: usize = 2_000;
/// How much of each pretended call is told.
const PRETENDED: usize = 500;
/// The tools that a script can call. All of them only read, these on this computer.
pub const LOOK: &[&str] = &["Read", "Glob", "Grep", "LSP", "HistorySearch", "HistoryRead"];
/// And these on the web.
pub const WEB: &[&str] = &["WebSearch", "WebFetch"];

/// Adds the tool `ToolScript` for every agent.
#[derive(Clone, Copy, Debug, Default)]
pub struct Scripts;

/// Turns a call of a script into the one that is made in its place, for an agent whose tools go by other names, such as one that works in a
/// container. Nothing leaves it as it is. Which tools a script may call goes by the names that it knows, and the guard decides about the call that is made.
pub type Turns = Arc<dyn Fn(&str, &Value) -> Option<(String, Value)> + Send + Sync>;

impl Scripts {
    /// The same for a session in which the calls are turned into others.
    pub fn turning(self, turns: Turns) -> impl Plugin {
        Turning(turns)
    }
}

struct Turning(Turns);

impl Plugin for Scripts {
    fn name(&self) -> &str {
        "scripts"
    }
    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.tool(ToolScript(spec(), None));
        Ok(())
    }
}

impl Plugin for Turning {
    fn name(&self) -> &str {
        "scripts"
    }
    fn register(&self, to: &mut Registry) -> io::Result<()> {
        to.tool(ToolScript(spec(), Some(self.0.clone())));
        Ok(())
    }
}

struct ToolScript(Spec, Option<Turns>);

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
        check(&a.script)?;
        // By itself it touches nothing. The guard decides about each of its calls.
        Ok(Access::Own.into())
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (a, turns) = (Args::read(job.input()), self.1.clone());
        Box::pin(async move {
            match a {
                Ok(a) => run(a.script, a.args, job, Rights { turns, ..Rights::default() }).await,
                Err(e) => Output::error(e),
            }
        })
    }
}

/// Says what is wrong with the syntax of a script, for the model. Nothing of it runs.
pub fn check(script: &str) -> Result<(), String> {
    check_calls(script).map_err(|e| shortened(&e, ERROR_BYTES))
}

/// What a script may ask for. None of it allows a call: the guard decides about each.
pub struct Rights {
    /// The tools that it can call. By default those that read.
    pub tools: Vec<String>,
    /// For a trial: calls of these tools don't run, and the script gets this text in place of a result.
    pub pretend: HashMap<String, String>,
    /// Set once the script knows something that it could send away in a form that nobody recognises: what it read, or a key that it
    /// was given. The web tools are closed to it from then on. Commands are not, so whoever lets it run some has to look after them.
    pub knows: Arc<AtomicBool>,
    pub turns: Option<Turns>,
}

impl Default for Rights {
    fn default() -> Rights {
        Rights { tools: [LOOK, WEB].concat().iter().map(|t| t.to_string()).collect(), pretend: HashMap::new(), knows: Arc::default(), turns: None }
    }
}

/// Makes the calls of one script.
#[derive(Clone)]
struct Calls {
    caller: Caller,
    turns: Option<Turns>,
    /// Whose words it got so far.
    whose: Arc<Mutex<Whose>>,
}

impl Calls {
    async fn make(self, c: Call) -> Result<String, String> {
        let turned = self.turns.as_ref().and_then(|t| t(&c.tool, &c.input));
        let (tool, input) = turned.unwrap_or_else(|| (c.tool.clone(), c.input));
        let gave = self.caller.call(&tool, input).await;
        self.whose.lock().unwrap_or_else(PoisonError::into_inner).hears(&tool, &gave);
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

/// Runs a script to its end for the tool that was called with `job`, and puts together what the model gets. Each call that the
/// script makes goes through the guard as one of the agent's own.
pub async fn run(script: String, args: Option<Value>, job: Job, rights: Rights) -> Output {
    let Some(caller) = job.caller() else {
        return Output::error("Only an agent can run a script, not another tool.");
    };
    let keeper = job.keeper();
    // The model never sees the keys of the environment, but a user can have written one in a message.
    let has_key = job.holds_key(&script) || args.as_ref().is_some_and(|v| job.holds_key(&v.to_string()));
    drop(job);
    let Rights { tools, pretend, knows, turns } = rights;
    knows.fetch_or(has_key, Ordering::SeqCst);
    let calls = Calls { caller, turns, whose: Arc::default() };
    let mut pretended = vec![];
    // The calls come here in the order in which the script makes them, so none overtakes the first look.
    let ran = run_calls(script, args.map(|v| v.to_string()), (CALLS, TIME), |c| {
        let tool = c.tool.as_str();
        let (looks, web) = (LOOK.contains(&tool), WEB.contains(&tool));
        let instead = pretend.get(tool).cloned();
        let no = if !tools.contains(&c.tool) {
            Some(format!("A script can't call {tool}. It can call {}. Call other tools yourself.", tools.join(", ")))
        } else if instead.is_some() || !web {
            None
        } else if has_key {
            Some(format!(
                "This script or its args holds a key or password, so it can't call {tool}: it could send the key in a form that \
                 nobody recognises. Leave the key out, or call {tool} yourself."
            ))
        } else if knows.load(Ordering::SeqCst) {
            Some(format!(
                "This script already read files or the history, so it can't call {tool} any more: what it read could get out that \
                 way. Go to the web first, in a script of its own, or call {tool} yourself."
            ))
        } else {
            None
        };
        let gives = match (no, instead) {
            (Some(why), _) => Some(Err(why)),
            (None, Some(text)) => {
                pretended.push(shortened(&format!("{tool} {}", c.input), PRETENDED));
                Some(Ok(text))
            }
            (None, None) => None,
        };
        if looks && gives.is_none() {
            knows.store(true, Ordering::SeqCst);
        }
        let (calls, knows) = (calls.clone(), knows.clone());
        async move {
            match gives {
                Some(gives) => gives,
                None => {
                    let gave = calls.make(c).await;
                    // Such as a command, whose output can be a file. The script only knows it now.
                    if !web {
                        knows.store(true, Ordering::SeqCst);
                    }
                    gave
                }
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
    if !pretended.is_empty() {
        text += "\n[These calls did not run. The script got what this trial pretends:]";
        pretended.iter().for_each(|c| text += &format!("\n{c}"));
    }
    Output { error, ..Output::ok(whose.marks(text)) }
}

fn shortened(s: &str, most: usize) -> String {
    let short = cut(s, most);
    if short.len() == s.len() { short.into() } else { format!("{short} [{} more bytes were left out]", s.len() - short.len()) }
}
