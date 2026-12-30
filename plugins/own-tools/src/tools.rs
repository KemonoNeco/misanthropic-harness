//! The tools with which agents write tools, and the tools that they wrote.

use crate::text::{was_asked, About, Text, ACT, PREFIX, SCRIPT};
use crate::{Shared, TOOLS};
use futures::future::BoxFuture;
use misan_harness::guard::Job;
use misan_harness::tools::{args, blocking, Access, Output, Plan, Spec, Tool};
use misan_plugin_scripts::{check, run, Rights, LOOK, WEB};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

const DRAFT: &str = "ToolDraft";
const TRY: &str = "ToolTry";
const OFFER: &str = "ToolOffer";
const VERSIONS: &str = "ToolVersions";
const BACK: &str = "ToolBack";
/// How many versions of a tool are listed.
const LISTED: usize = 30;

fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
}

/// The name of a tool without what stands before it.
fn plain(name: &str) -> &str {
    name.strip_prefix(PREFIX).unwrap_or(name)
}

/// A call that the user is always asked about, with these words.
fn asked(says: String) -> Plan {
    Plan { always_ask: true, says: Some(says), ..Access::Own.into() }
}

/// Keys don't belong into a tool, since its text is kept and shown.
fn has_key(job: &Job, text: &Text) -> bool {
    job.holds_key(&text.meta) || job.holds_key(&text.script)
}

const CHANGED: &str =
    "The text changed while the user was asked, so it did not run. Call it again to have them asked about the new one.";

/// Writes a draft.
pub struct Draft(Spec, Arc<Shared>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DraftArgs {
    name: String,
    about: String,
    script: String,
    #[serde(default)]
    args: Map<String, Value>,
    #[serde(default)]
    needs: Vec<String>,
    #[serde(default)]
    calls: Vec<String>,
}

impl Draft {
    pub fn new(shared: Arc<Shared>) -> Draft {
        let acts = if shared.files.acts { format!(", {}", ACT.join(", ")) } else { String::new() };
        let text = format!(
            "Writes a draft of a new tool for the main agent, or of a new version of one, for work that comes again and again. It is a \
             JavaScript text: the body of an async function that gets args. await call('Grep', {{pattern: args.word}}) gives the text \
             that the tool would give you, and throws if the call fails or is refused. print(...) and return give the result. There \
             are no imports, files, network, timers or clock. Try it with {TRY}. A sub-agent in the background can do both, and gives \
             the number of the draft to the main agent, which offers it to the user with {OFFER}."
        );
        let schema = object(
            json!({
                "name": {"type": "string", "description": "Small letters, digits and _, without own_ before it"},
                "about": {"type": "string", "description": "One line on what it does and when to use it"},
                "script": {"type": "string", "description": format!("At most {SCRIPT} bytes, since the user reads all of it")},
                "args": {"type": "object", "description":
                    "Each argument with its schema: {\"word\": {\"type\": \"string\", \"description\": \"...\"}}"},
                "needs": {"type": "array", "items": {"type": "string"}, "description": "The arguments that must be given"},
                "calls": {"type": "array", "items": {"type": "string"}, "description":
                    format!("The tools that it calls. It can call no others. Of these: {}{acts}", [LOOK, WEB].concat().join(", "))}
            }),
            &["name", "about", "script"],
        );
        Draft(Spec::new(DRAFT, text, schema), shared)
    }

    fn text(&self, input: &Value, heard_others: bool) -> Result<Text, String> {
        let a: DraftArgs = args(DRAFT, input)?;
        let name = plain(&a.name).to_string();
        let mut calls = vec![];
        for c in a.calls {
            if !calls.contains(&c) {
                calls.push(c);
            }
        }
        let about = About { name, about: a.about.trim().into(), args: a.args, needs: a.needs, calls, heard_others };
        Text::new(about, a.script.replace("\r\n", "\n"), self.1.files.acts)
    }
}

impl Tool for Draft {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn deferred(&self) -> bool {
        true
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        check(&self.text(input, false)?.script)?;
        Ok(Access::Own.into())
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let text = match self.text(job.input(), job.heard_others()) {
            Ok(t) if has_key(&job, &t) => {
                return Box::pin(async { Output::error("This holds a key or password, which no tool gets. Leave it out.") });
            }
            Ok(t) => t,
            Err(e) => return Box::pin(async { Output::error(e) }),
        };
        let (shared, sub) = (self.1.clone(), job.sender().agent.is_some());
        blocking(move || {
            let name = text.about.name.clone();
            // What an earlier version was shaped by, this one may be too.
            let before = |v: u64| shared.files.read(&name, v).is_ok_and(|t| t.about.heard_others);
            let heard = shared.now().drafts.heard || shared.files.versions(&name).into_iter().any(before);
            let text = match heard && !text.about.heard_others {
                true => match Text::new(About { heard_others: true, ..text.about }, text.script, shared.files.acts) {
                    Ok(t) => t,
                    Err(e) => return Output::error(e),
                },
                false => text,
            };
            let (number, gone) = shared.keep(text);
            let next = if sub { "Then give this number to the main agent, which can offer it." } else { "Then offer it with ToolOffer." };
            let mut text = format!("Draft {number} of {PREFIX}{name} is kept. Try it with {TRY}. {next}");
            if let Some(gone) = gone {
                text += &format!(" Draft {gone} had to go for it.");
            }
            Output::ok(text)
        })
    }
}

/// Runs a draft with the tools that only read.
pub struct Try(Spec, Arc<Shared>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TryArgs {
    draft: u64,
    #[serde(default)]
    pretend: HashMap<String, String>,
}

impl Try {
    pub fn new(shared: Arc<Shared>) -> Try {
        let mut text = format!("Runs a draft of {DRAFT} once, to see whether it works. It only calls tools that read.");
        let mut properties = json!({
            "draft": {"type": "integer"},
            "args": {"type": "object", "description": "The arguments for it"}
        });
        if shared.files.acts {
            text += " Others fail, unless you give in pretend what the script gets instead of a call.";
            properties["pretend"] = json!({"type": "object", "description": "By the name of the tool: {\"Bash\": \"the output\"}"});
        }
        Try(Spec::new(TRY, text, object(properties, &["draft"])), shared)
    }

    /// The draft, its arguments as they were given, and what is pretended.
    fn read(&self, input: &Value) -> Result<(u64, Text, Value, HashMap<String, String>), String> {
        // Its nulls are for the draft.
        let mut rest = input.clone();
        let given = rest.as_object_mut().and_then(|r| r.remove("args")).filter(|v| !v.is_null()).unwrap_or_else(|| json!({}));
        let a: TryArgs = args(TRY, &rest)?;
        let text = self.1.draft(a.draft)?;
        text.takes(&given)?;
        if let Some(t) = a.pretend.keys().find(|t| !text.about.calls.contains(t)) {
            return Err(format!("This draft doesn't call {t}, so there is nothing to pretend."));
        }
        Ok((a.draft, text, given, a.pretend))
    }
}

impl Tool for Try {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn deferred(&self) -> bool {
        true
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        self.read(input)?;
        // By itself it touches nothing. The guard decides about each of its calls.
        Ok(Access::Own.into())
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (all, shared) = (self.read(job.input()), self.1.clone());
        Box::pin(async move {
            let (number, text, given, pretend) = match all {
                Ok(all) => all,
                Err(e) => return Output::error(e),
            };
            // Nobody agreed to this text yet.
            let may = |t: &String| !ACT.contains(&t.as_str()) || pretend.contains_key(t);
            let tools = text.about.calls.iter().filter(|t| may(t)).cloned().collect();
            let out = run(text.script, Some(given), job, Rights { tools, pretend, ..Rights::default() }).await;
            let mut now = shared.now();
            let tried = now.tried.entry(number).or_default();
            *tried = (tried.0 + 1, !out.error);
            out
        })
    }
}

/// Puts a draft to the user.
pub struct Offer(Spec, Arc<Shared>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OfferArgs {
    draft: u64,
}

impl Offer {
    pub fn new(shared: Arc<Shared>) -> Offer {
        let text = format!(
            "Shows the user the whole text of a draft and asks whether you may have it as a tool. After a yes it is there at once, and \
             in later sessions, where they are asked again before its first use. Offer only what {TRY} showed to work."
        );
        Offer(Spec::new(OFFER, text, object(json!({"draft": {"type": "integer"}}), &["draft"])), shared)
    }
}

impl Tool for Offer {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn deferred(&self) -> bool {
        true
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let OfferArgs { draft } = args(OFFER, input)?;
        let (s, text) = (&self.1, self.1.draft(draft)?);
        let base = &text.about.name;
        let mut head = vec![];
        match s.version(base) {
            Some(v) if s.files.read(base, v).is_ok_and(|t| t.fingerprint() == text.fingerprint()) && s.has_yes(&text) => {
                return Err(format!("The user agreed to this already. It is version {v} of {PREFIX}{base}."));
            }
            Some(v) => head.push(format!("It takes the place of version {v}, which is kept.")),
            None => {}
        }
        let names = s.files.names();
        if names.len() >= TOOLS && !names.contains(base) {
            let text = "Make a new version of one, or tell the user.";
            return Err(format!("There are {} tools already, and the most is {TOOLS}. {text}", names.len()));
        }
        head.push(match s.now().tried.get(&draft) {
            None => "It was never tried in this session.".into(),
            Some((n, fine)) => format!("Tried so far: {n}. The last trial {}.", if *fine { "ended without an error" } else { "failed" }),
        });
        // The number always means this text, so it is what is kept after the yes.
        Ok(asked(text.question(&head)))
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (input, shared) = (job.input().clone(), self.1.clone());
        blocking(move || {
            let kept = args(OFFER, &input).and_then(|a: OfferArgs| {
                let text = shared.draft(a.draft)?;
                let base = &text.about.name;
                let newest = shared.files.versions(base).pop();
                let same = |v: &u64| shared.files.read(base, *v).is_ok_and(|t| t.fingerprint() == text.fingerprint());
                let version = newest.filter(same).map_or_else(|| shared.files.save(&text), Ok)?;
                Ok((text, version))
            });
            kept.map(|(text, version)| there(&shared, &text, version)).into()
        })
    }
}

/// Lets the agent have a version that the user just agreed to, and says so.
fn there(shared: &Arc<Shared>, text: &Text, version: u64) -> String {
    shared.agree(text);
    let base = &text.about.name;
    match shared.puts(text, version) {
        Ok(name) => format!(
            "The user agreed. Version {version} of {PREFIX}{base} is there now as {name}. Load it with ToolSearch before you call it, if \
             you have not loaded {name} yet."
        ),
        Err(e) => format!(
            "The user agreed, and version {version} of {PREFIX}{base} is saved. But it can't be used in this session: {e}"
        ),
    }
}

/// Lists what there is.
pub struct Versions(Spec, Arc<Shared>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VersionsArgs {
    name: Option<String>,
    version: Option<u64>,
}

impl Versions {
    pub fn new(shared: Arc<Shared>) -> Versions {
        let text = "Lists the tools that agents wrote, or with a name the versions of that one, or with a version too its whole text.";
        let schema = object(json!({"name": {"type": "string"}, "version": {"type": "integer"}}), &[]);
        Versions(Spec::new(VERSIONS, text, schema), shared)
    }
}

fn list(shared: &Shared, a: VersionsArgs) -> Result<String, String> {
    let files = &shared.files;
    let about = |name: &str, v: u64| files.read(name, v).map_or_else(|e| e, |t| t.about.about);
    let Some(name) = a.name.as_deref().map(plain) else {
        if a.version.is_some() {
            return Err("Say of which tool, with name.".into());
        }
        let line = |n: &String| {
            let versions = files.versions(n);
            let newest = versions.last().copied().unwrap_or_default();
            format!("{PREFIX}{n}, newest version {newest}: {}", about(n, newest))
        };
        let all: Vec<_> = files.names().iter().map(line).collect();
        return Ok(if all.is_empty() { "No agent wrote a tool yet.".into() } else { all.join("\n") });
    };
    let versions = if crate::text::check_name(name).is_ok() { files.versions(name) } else { vec![] };
    if versions.is_empty() {
        return Err(format!("There is no tool {PREFIX}{name}. {VERSIONS} without a name lists all."));
    }
    if let Some(v) = a.version {
        return if versions.contains(&v) { shown(shared, name, v) } else { Err(none(name, v)) };
    }
    let now = shared.version(name);
    let line = |v: &u64| format!("version {v}{}: {}", if Some(*v) == now { ", in use" } else { "" }, about(name, *v));
    let left = versions.len().saturating_sub(LISTED);
    let mut all: Vec<_> = versions[left..].iter().map(line).collect();
    if left > 0 {
        all.insert(0, format!("{left} older ones, from version {} on, are not listed.", versions[0]));
    }
    Ok(all.join("\n"))
}

fn shown(shared: &Shared, name: &str, version: u64) -> Result<String, String> {
    let text = shared.files.read(name, version)?;
    if text.about.heard_others {
        shared.hears();
    }
    Ok(text.others().map(|o| format!("{o}\n")).unwrap_or_default() + &text.shown())
}

fn none(name: &str, version: u64) -> String {
    format!("There is no version {version} of {PREFIX}{name}. {VERSIONS} lists them.")
}

impl Tool for Versions {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn deferred(&self) -> bool {
        true
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        args::<VersionsArgs>(VERSIONS, input)?;
        Ok(Access::Own.into())
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (input, shared) = (job.input().clone(), self.1.clone());
        blocking(move || args(VERSIONS, &input).and_then(|a| list(&shared, a)).into())
    }
}

/// Brings an earlier version back.
pub struct Back(Spec, Arc<Shared>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BackArgs {
    name: String,
    version: u64,
}

impl Back {
    pub fn new(shared: Arc<Shared>) -> Back {
        let text = "Brings back an earlier version of a tool that an agent wrote, as its newest one. The user is asked, with its \
                    whole text.";
        let schema = object(json!({"name": {"type": "string"}, "version": {"type": "integer"}}), &["name", "version"]);
        Back(Spec::new(BACK, text, schema), shared)
    }

    fn read(shared: &Shared, input: &Value) -> Result<(Text, u64, String), String> {
        let a: BackArgs = args(BACK, input)?;
        let (name, v) = (plain(&a.name), a.version);
        if crate::text::check_name(name).is_err() || !shared.files.versions(name).contains(&v) {
            return Err(none(name, v));
        }
        let text = shared.files.read(name, v)?;
        let now = shared.version(name);
        if now == Some(v) {
            return Err(format!("Version {v} of {PREFIX}{name} is the one in use."));
        }
        let place = now.map_or(String::new(), |n| format!(" It takes the place of version {n}, which is kept."));
        let says = text.question(&[format!("This brings back version {v}.{place}")]);
        Ok((text, v, says))
    }
}

impl Tool for Back {
    fn spec(&self) -> &Spec {
        &self.0
    }
    fn deferred(&self) -> bool {
        true
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        Back::read(&self.1, input).map(|(_, _, says)| asked(says))
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let shared = self.1.clone();
        blocking(move || {
            let back = Back::read(&shared, job.input()).and_then(|(text, v, says)| {
                if !was_asked(job.says(), &says) {
                    return Err(CHANGED.into());
                }
                // A copy, so that the newest one is always the one in use, also in the next session.
                let is_newest = shared.files.versions(&text.about.name).last() == Some(&v);
                let version = if is_newest { v } else { shared.files.save(&text)? };
                Ok(there(&shared, &text, version))
            });
            back.into()
        })
    }
}

/// A tool that an agent wrote.
pub struct Own {
    shared: Arc<Shared>,
    base: String,
    spec: Spec,
    at: Arc<AtomicU64>,
}

impl Own {
    pub fn new(shared: Arc<Shared>, base: String, spec: Spec, at: Arc<AtomicU64>) -> Own {
        Own { shared, base, spec, at }
    }

    /// The text as the files have it now, and the question that it needs, if any.
    fn read(&self) -> Result<(Text, Option<String>), String> {
        let (shared, base) = (&self.shared, &self.base);
        let v = self.at.load(Ordering::SeqCst);
        if v == 0 {
            let live = shared.now().live.iter().find(|l| l.base == *base && l.at.load(Ordering::SeqCst) > 0).map(|l| l.name.clone());
            let now = live.map_or(String::new(), |n| format!(" Load {n} with ToolSearch and use that."));
            return Err(format!("Another version took the place of {}.{now}", self.spec.name));
        }
        let text = shared.files.read(base, v)?;
        let says = (!shared.has_yes(&text)).then(|| text.question(&[format!("This is version {v}.")]));
        Ok((text, says))
    }
}

/// Marks a tool as running until it ends, in whatever way.
struct Running(Arc<Shared>, Arc<AtomicBool>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.now().running.retain(|(_, k)| !Arc::ptr_eq(k, &self.1));
    }
}

impl Tool for Own {
    fn spec(&self) -> &Spec {
        &self.spec
    }
    fn deferred(&self) -> bool {
        true
    }
    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let (text, says) = self.read()?;
        text.takes(input)?;
        Ok(match says {
            Some(says) => asked(says),
            // By itself it touches nothing. The guard decides about each of its calls.
            None => Access::Own.into(),
        })
    }
    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let (read, shared, name) = (self.read(), self.shared.clone(), self.spec.name.clone());
        Box::pin(async move {
            let (text, says) = match read {
                Ok(all) => all,
                Err(e) => return Output::error(e),
            };
            // What was read just now runs, and nothing else. So this has to be what the user agreed to.
            if says.as_ref().is_some_and(|s| !was_asked(job.says(), s)) {
                return Output::error(CHANGED);
            }
            if has_key(&job, &text) {
                return Output::error("The text of this tool holds a key or password now, so it did not run. Tell the user.");
            }
            // Not with a yes that the user keeps in a setting: once they take that back, it counts no longer.
            if says.is_some() {
                shared.agree(&text);
            }
            let knows = Arc::new(AtomicBool::new(false));
            shared.now().running.push((name, knows.clone()));
            let _running = Running(shared, knows.clone());
            let given = Some(job.input().clone());
            run(text.script, given, job, Rights { tools: text.about.calls, knows, ..Rights::default() }).await
        })
    }
}
