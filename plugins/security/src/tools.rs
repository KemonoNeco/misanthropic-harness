//! The tools of a test. Each sends only through the gate, and says before anyone is asked if the gate would refuse.

use crate::assets::{self, Asset, Assets};
use crate::certificate;
use crate::findings::{self, clean, Check, Saved, Tried, Verdict};
use crate::gate::{Gate, Got, No, Sending};
use crate::page::{self, Found};
use crate::report;
use crate::resolve::Kind;
use crate::run::Way;
use crate::store::{Finding, Map, Records};
use crate::targets::{address, is_name, Frozen, Ports, Target};
use misan_plugin_goals::Pointer;
use futures::future::BoxFuture;
use misan_harness::guard::Job;
use misan_harness::settings::Settings;
use misan_harness::tools::{args, cut, Access, Output, Plan, Spec, Tool};
use serde::Deserialize;
use serde_json::{json, Map as Fields, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use url::Url;

pub const DNS: &str = "TargetDns";
pub const SITE: &str = "TargetSite";
pub const API: &str = "TargetApi";
pub const REQUEST: &str = "TargetRequest";
pub const RUN: &str = "TargetRun";
pub const ADD: &str = "FindingAdd";
pub const RETEST: &str = "FindingRetest";
pub const LIST: &str = "FindingList";
pub const REPORT: &str = "SecurityReport";
pub const IMPORT: &str = "AssetImport";
pub const ASSET_ADD: &str = "AssetAdd";

/// What the model gets of a body, a header and a list.
const BODY: usize = 20_000;
const HEADER: usize = 500;
const LINES: usize = 200;
/// The longest name of an asset, which the database finds them by.
const ASSET: usize = 1_500;
/// How many files TargetApi loads at most.
const FILES: usize = 40;

/// What the tools of one test share.
pub(crate) struct Shared {
    pub gate: Arc<Gate>,
    pub records: Records,
    pub map: Map,
    pub test: String,
    pub list: Frozen,
    /// Open mode: the list is seeds to start from, the container has a network, and any host may be reached and recorded.
    pub open: bool,
    /// The way for commands. None if no container is to be had, or why.
    pub way: Result<Way, String>,
    /// The requests of all findings that can be tried again, so that the user sees what a retest sends.
    pub known: Arc<Mutex<HashMap<String, Again>>>,
    /// The server and the reading tools of it that the user named.
    pub import: Option<(String, Vec<String>)>,
}

/// The request of a finding, what it looks for, and whether it can change something.
#[derive(Clone)]
pub(crate) struct Again {
    sending: Sending,
    check: Check,
    changes: bool,
}

impl Again {
    /// None if it can't be read, as if there were no such finding.
    pub fn of(f: &Finding) -> Option<Again> {
        let sending = serde_json::from_str::<Saved>(&f.request).ok()?.again().ok()?;
        Some(Again { sending, check: serde_json::from_str(&f.looks_for).ok()?, changes: f.changes })
    }
}

impl Shared {
    fn known(&self, id: &str) -> Result<Again, String> {
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        known.get(id.trim()).cloned().ok_or_else(|| format!("There is no finding {id:?}."))
    }

    /// Work with the database, on a thread for that.
    async fn records<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl FnOnce(&Shared) -> Result<T, misan_database::Error> + Send + 'static,
    ) -> Result<T, String> {
        let shared = self.clone();
        let done = tokio::task::spawn_blocking(move || work(&shared)).await.map_err(|e| format!("The work with the database failed: {e}."))?;
        done.map_err(|e| format!("The database: {e}."))
    }

    /// Says in the graph of the goal what is known of a finding now.
    async fn tells(self: &Arc<Self>, id: &str, s: &Sending, tried: &Tried) -> Result<(), String> {
        let (id, name, sum) = (id.to_string(), format!("{} {}", s.method, s.url), tried.evidence.as_deref().map(findings::hash));
        self.records(move |shared| {
            let Some(f) = shared.records.finding(&id)? else { return Ok(()) };
            // The map takes no longer names. Then its service has to do.
            let service = || Target::of(&Url::parse(name.split_once(' ')?.1).ok()?).ok().map(|t| t.to_string());
            let (what, name) = if name.len() <= ASSET { (assets::ENDPOINT, name.clone()) } else { (assets::SERVICE, service().unwrap_or_default()) };
            shared.records.tells(&shared.map, &f, Pointer { what: what.into(), name, sum })
        })
        .await
    }

    /// Keeps assets, and tells the user of names that are new and no targets. It allows nothing.
    async fn keep(self: &Arc<Self>, mut all: Vec<Asset>, by: &'static str) -> Result<usize, String> {
        // None of them can be the parent of another, since those are hosts and services.
        all.retain(|a| a.name.len() <= ASSET);
        let new = self.records(move |s| s.records.assets(&s.map, &all, by)).await?;
        let others: BTreeSet<_> = new.iter().filter(|a| !a.is_target && matches!(a.kind, assets::NAME | assets::ADDRESS)).map(|a| &a.name).collect();
        if !others.is_empty() {
            let some: Vec<_> = others.iter().take(20).map(|n| n.as_str()).collect();
            let more = others.len() - some.len();
            let more = if more > 0 { format!(" and {more} more, which are in the report") } else { String::new() };
            let then = if self.open {
                "The test may follow them. Stop it if one of them is not yours to test."
            } else {
                "They are not contacted. If you may test one, add it in the window for a new test."
            };
            let text = format!("The test found names that are not on your list of targets: {}{more}. {then}", some.join(", "));
            self.gate.tell(&text, "new names");
        }
        Ok(new.len())
    }
}

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
}

#[derive(Clone, Copy, PartialEq)]
enum Which {
    Dns,
    Site,
    Api,
    Request,
    Run,
    Add,
    List,
    Retest,
    Report,
    Import,
    Asset,
}

pub(crate) struct TestTool {
    which: Which,
    spec: Spec,
    shared: Arc<Shared>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DnsArgs {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SiteArgs {
    target: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApiArgs {
    target: String,
    #[serde(default)]
    pages: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestArgs {
    #[serde(default)]
    method: Option<String>,
    url: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    changes: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunArgs {
    command: String,
    #[serde(default)]
    changes: bool,
    #[serde(default)]
    raw: bool,
    seconds: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddArgs {
    title: String,
    severity: String,
    #[serde(default)]
    about: String,
    request: RequestArgs,
    check: Check,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetestArgs {
    finding: String,
    note: Option<String>,
    #[serde(default)]
    changes: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportArgs {
    file_path: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportArgs {
    tool: String,
    #[serde(default)]
    arguments: Fields<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssetAddArgs {
    asset: String,
    method: Option<String>,
    from: Option<String>,
    note: Option<String>,
}

impl RequestArgs {
    fn sending(self) -> Result<(Sending, bool), String> {
        let method = self.method.unwrap_or("GET".into()).to_uppercase();
        let (headers, body) = (self.headers.into_iter().collect(), self.body.unwrap_or_default().into_bytes());
        Ok((Sending { method, url: address(&self.url)?, headers, body }, self.changes))
    }
}

/// The texts of a request that leave this computer.
fn sends(s: &Sending) -> String {
    let headers: String = s.headers.iter().map(|(n, v)| format!("\n{n}: {v}")).collect();
    format!("{}{headers}\n{}", s.url, String::from_utf8_lossy(&s.body))
}

const CHANGES: &str = "This can change something on the target. The agent says so itself.";

impl TestTool {
    fn new(which: Which, shared: &Arc<Shared>) -> TestTool {
        let targets: Vec<_> = shared.list.targets.iter().map(|p| p.target.to_string()).collect();
        let text = |about: &str| json!({"type": "string", "description": about});
        let changes = json!({"type": "boolean", "description": "Set this if it can change something on the target. The user is then always asked"});
        // In open mode a target may be a seed or a host discovered while following a lead; closed mode holds to the frozen list.
        let target_field = if shared.open {
            text("The full URL, with http:// or https://, of a seed or of a host that you found")
        } else {
            json!({"type": "string", "enum": targets})
        };
        let request = json!({
            "method": {"type": "string", "enum": ["GET", "HEAD", "OPTIONS", "POST", "PUT", "PATCH", "DELETE"], "description": "Default: GET"},
            "url": text(if shared.open { "The full address" } else { "The full address, on a target" }),
            "headers": {"type": "object", "additionalProperties": {"type": "string"}},
            "body": {"type": "string"},
            "changes": changes
        });
        let spec = match which {
            Which::Dns => Spec::new(
                DNS,
                "Shows what the DNS says about a name: A, AAAA, CNAME, MX, TXT, NS and CAA records, from the user's own resolver.",
                schema(json!({"name": text(if shared.open { "A name, such as example.com" } else { "The name of a target, such as example.com" })}), &["name"]),
            ),
            Which::Site => Spec::new(
                SITE,
                "Looks at the website of a target: status, title, headers, certificate, and whether robots.txt, sitemap.xml and security.txt are there. \
                 Takes 4 requests.",
                schema(json!({"target": target_field}), &["target"]),
            ),
            Which::Api => Spec::new(
                API,
                format!("Finds the endpoints that a target names itself: in links, forms and scripts of its start page, robots.txt, sitemap.xml, and \
                         descriptions in the form of OpenAPI that one of them leads to. It guesses nothing and calls none of the endpoints. Loads up to {FILES} files."),
                schema(json!({"target": target_field, "pages": {"type": "array", "items": {"type": "string"}, "maxItems": 20,
                    "description": "Paths of more pages, scripts or OpenAPI files to look through, such as /docs"}}), &["target"]),
            ),
            Which::Request => Spec::new(
                REQUEST,
                "Sends one request to a target and shows the answer. Redirects are not followed. GET, HEAD and OPTIONS without a body need nothing more. \
                 All others need changes set to true.",
                schema(request, &["url"]),
            ),
            Which::Run => {
                let secs = format!("How long it may take, {} at most. {} if not given", Way::SECONDS.1, Way::SECONDS.0);
                if shared.open {
                    // Raw means nothing where all can be reached.
                    Spec::new(
                        RUN,
                        "Runs a command as root with the shell in a container with a network, so tools reach hosts directly. apt-get and pip can add what is \
                         missing (apt-get update first). It starts in /work, which is its own and goes with the session, as all that was installed. The \
                         project folder is in /project and can only be read: print what is to be kept, and save it with Write. Set changes for anything that can change something on a host; the user is then asked. Record what you find with \
                         AssetAdd. Go only where the user's permission for this test reaches. Nothing runs if there is no container.",
                        schema(json!({"command": {"type": "string"}, "changes": changes, "seconds": {"type": "integer", "description": secs}}), &["command"]),
                    )
                } else {
                    Spec::new(
                        RUN,
                        "Runs a command with the shell in a container that has the project folder as /work and reaches only the targets, by HTTP and HTTPS \
                         through a proxy that is set in the environment. Without changes, only GET, HEAD and OPTIONS without a body get through. With raw, \
                         CONNECT of that proxy leads to the listed tcp:// ports in any way. Programs that know no proxy need proxychains for it, such as \
                         proxychains4 -q nmap -sT -Pn -n --unprivileged. SYN scans, ping, UDP and DNS never work. Nothing runs if there is no container.",
                        schema(json!({"command": {"type": "string"}, "changes": changes, "raw": {"type": "boolean",
                            "description": "Set this to connect to tcp:// ports, for scans and programs that don't speak HTTP. The user is then always asked"}, "seconds": {"type": "integer",
                            "description": secs}}), &["command"]),
                    )
                }
            }
            Which::Add => Spec::new(
                ADD,
                "Proposes a finding: a request, and a check that shows the weakness in its answer. The harness sends the request itself, and the finding \
                 counts only if all of the check holds then. Choose a check that would fail if the weakness were gone. Neither may hold a key or password.",
                schema(json!({
                    "title": text("One line"),
                    "severity": {"type": "string", "enum": ["info", "low", "medium", "high", "critical"]},
                    "about": text("What it means, and how to repair it"),
                    "request": schema(request, &["url"]),
                    "check": schema(json!({
                        "status": {"type": "integer"},
                        "text": text("Stands in the body, letter by letter"),
                        "no_text": text("Does not stand in the body"),
                        "header": text("This header is there. With a colon and a text behind it, that has to be in its value"),
                        "no_header": text("This header is missing")
                    }), &[])
                }), &["title", "severity", "request", "check"]),
            ),
            Which::List => Spec::new(
                LIST,
                "Lists the findings about the targets of this test, also those of earlier tests, with number, severity, state and request.",
                schema(json!({}), &[]),
            ),
            Which::Retest => Spec::new(
                RETEST,
                "Lets the harness send the request of a finding again, also one of an earlier test, and says whether it is still there, gone, or unclear, \
                 such as when the target doesn't answer.",
                schema(json!({"finding": text("Its number"), "note": text("What was repaired, or under what conditions this is tried"), "changes": changes}), &["finding"]),
            ),
            Which::Report => Spec::new(
                REPORT,
                "Writes the report of this test as a Markdown file, with the evidence of each finding.",
                schema(json!({"file_path": text("A new file in the project. Default: security-report.md")}), &[]),
            ),
            Which::Import => {
                let (server, reads) = shared.import.clone().unwrap_or_default();
                Spec::new(
                    IMPORT,
                    format!("Takes over the assets that a reading tool of the scanner {server} lists. What is not on the list of targets is noted as \
                             such, and this contacts none of them."),
                    schema(json!({"tool": {"type": "string", "enum": reads}, "arguments": {"type": "object", "description": "For that tool"}}), &["tool"]),
                )
            }
            Which::Asset => Spec::new(
                ASSET_ADD,
                "Records a host, a service or an endpoint that you found, for example with a command, so that leads are tracked. It contacts nothing.",
                schema(json!({
                    "asset": text("Such as https://api.example.com, tcp://192.0.2.7:22, or a plain name or address"),
                    "method": text("Only for an endpoint: its method, such as GET"),
                    "from": text("The name or address of the host that led there"),
                    "note": text("What it is, and how you found it")
                }), &["asset"]),
            ),
        };
        TestTool { which, spec, shared: shared.clone() }
    }

    fn base(&self, text: &str) -> Result<Url, String> {
        let target: Target = text.parse()?;
        let url = Url::parse(&target.to_string()).map_err(|e| e.to_string())?;
        self.shared.gate.check(&Sending::get(url.clone()), false).map(|_| url)
    }

    fn request(&self, a: RequestArgs) -> Result<(Sending, bool, Plan), String> {
        let (s, changes) = a.sending()?;
        self.shared.gate.check(&s, changes)?;
        let says = changes.then(|| CHANGES.into());
        let plan = Plan { sends: Some(sends(&s)), always_ask: changes, says, ..Access::Web(s.url.to_string()).into() };
        Ok((s, changes, plan))
    }

    /// The finding as it was proposed, once all is checked that needs no request.
    fn finding(&self, input: &Value) -> Result<(AddArgs, Sending, bool, Plan), String> {
        let mut a: AddArgs = args(ADD, input)?;
        a.check.is_whole(&a.request.method.as_deref().unwrap_or("GET").to_uppercase())?;
        if a.title.trim().is_empty() || a.title.len() > 200 || a.about.len() > 10_000 {
            return Err("The title needs 1 to 200 bytes, and about has room for 10000.".into());
        }
        if !matches!(a.severity.as_str(), "info" | "low" | "medium" | "high" | "critical") {
            return Err("severity is one of info, low, medium, high and critical.".into());
        }
        let request = std::mem::replace(
            &mut a.request,
            RequestArgs { method: None, url: String::new(), headers: BTreeMap::new(), body: None, changes: false },
        );
        let (s, changes, plan) = self.request(request)?;
        Ok((a, s, changes, plan))
    }
}

/// All tools of a test.
pub(crate) fn all(shared: &Arc<Shared>) -> Vec<TestTool> {
    let mut all = vec![Which::Dns, Which::Site, Which::Api, Which::Request, Which::Run, Which::Add, Which::List, Which::Retest, Which::Report];
    all.extend(shared.import.is_some().then_some(Which::Import));
    // Open mode follows leads, so it gets a tool to record what commands find into the graph.
    all.extend(shared.open.then_some(Which::Asset));
    all.into_iter().map(|w| TestTool::new(w, shared)).collect()
}

impl Tool for TestTool {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn plan(&self, input: &Value, _: &Path) -> Result<Plan, String> {
        let gate = &self.shared.gate;
        match self.which {
            Which::Dns => {
                let a: DnsArgs = args(DNS, input)?;
                if self.shared.open {
                    if !is_name(&a.name) {
                        return Err(format!("{:?} is not a name. Write it like example.com.", a.name));
                    }
                } else if !gate.is_name_of_target(&a.name) {
                    let all: Vec<_> = gate.targets().filter_map(Target::name).collect();
                    return Err(format!("{:?} is not the name of a target. Names on the list: {}.", a.name, if all.is_empty() { "none".into() } else { all.join(", ") }));
                }
                Ok(Plan { sends: Some(a.name), ..Access::Outside.into() })
            }
            Which::Site => {
                let url = self.base(&args::<SiteArgs>(SITE, input)?.target)?;
                Ok(Access::Web(url.into()).into())
            }
            Which::Api => {
                let a: ApiArgs = args(API, input)?;
                let url = self.base(&a.target)?;
                pages(&url, &a.pages)?;
                Ok(Plan { sends: Some(format!("{url}\n{}", a.pages.join("\n"))), ..Access::Web(url.into()).into() })
            }
            Which::Request => Ok(self.request(args(REQUEST, input)?)?.2),
            Which::Run => {
                let a: RunArgs = args(RUN, input)?;
                if let Err(why) = &self.shared.way {
                    // The claim about reach differs by mode, but either way nothing runs without a container.
                    let scope = if self.shared.open { "a container" } else { "a container that reaches nothing but the targets" };
                    return Err(format!("Nothing was run: commands of a test only run in {scope}, and there is none. {why}"));
                }
                if a.command.trim().is_empty() || a.command.contains('\0') {
                    return Err("command is empty, or holds a character with the number 0.".into());
                }
                let seconds = a.seconds.unwrap_or(Way::SECONDS.0);
                if !(1..=Way::SECONDS.1).contains(&seconds) {
                    return Err(format!("A command gets between 1 and {} seconds.", Way::SECONDS.1));
                }
                if self.shared.open {
                    // The container has a real network; raw has no meaning, and only a changing command is always asked about.
                    let mut says = "It runs in a container that has a network and reaches hosts directly.".to_string();
                    if a.changes {
                        says = format!("{says} {CHANGES}");
                    }
                    return Ok(Plan { sends: Some(a.command), always_ask: a.changes, timeout_ms: Some(seconds * 1000), says: Some(says), ..Access::Outside.into() });
                }
                let mut says = "It runs in a container that reaches nothing but the targets of this test.".to_string();
                if a.changes {
                    says = format!("{says} {CHANGES}");
                }
                if a.raw {
                    let all: Vec<_> = gate.ports().map(Ports::to_string).collect();
                    if all.is_empty() {
                        return Err("Nothing was run: raw needs hosts with tcp:// on the user's list, and there are none. Only the user can add them, for a new test.".into());
                    }
                    says = format!("{says} It can send anything to {}, and nobody sees what.", all.join(", "));
                }
                Ok(Plan { sends: Some(a.command), always_ask: a.changes || a.raw, timeout_ms: Some(seconds * 1000), says: Some(says), ..Access::Outside.into() })
            }
            Which::Add => Ok(self.finding(input)?.3),
            Which::List => {
                args::<ListArgs>(LIST, input)?;
                Ok(Access::Own.into())
            }
            Which::Retest => {
                let a: RetestArgs = args(RETEST, input)?;
                if a.note.as_ref().is_some_and(|n| n.len() > 2_000) {
                    return Err("The note is longer than 2000 bytes.".into());
                }
                let again = self.shared.known(&a.finding)?;
                if again.changes && !a.changes {
                    return Err(format!("Nothing was sent: the request of {} can change something on the target. Set changes to true, and the user is asked.", a.finding));
                }
                // One of an earlier test can be about a target that is not on the list any more.
                gate.check(&again.sending, a.changes)?;
                let change = if a.changes { format!(" {CHANGES}") } else { String::new() };
                let says = Some(format!("It sends the request of this finding again.{change}\n{} {}", again.sending.method, sends(&again.sending)));
                Ok(Plan { always_ask: a.changes, says, sends: Some(sends(&again.sending)), ..Access::Web(again.sending.url.to_string()).into() })
            }
            Which::Report => {
                args::<ReportArgs>(REPORT, input)?;
                // The file is written by a call of its own, which the guard decides about.
                Ok(Access::Own.into())
            }
            Which::Import => {
                let a: ImportArgs = args(IMPORT, input)?;
                let (server, reads) = self.shared.import.as_ref().ok_or("There is nothing to import from.")?;
                if !reads.contains(&a.tool) {
                    return Err(format!("{:?} is none of the reading tools of {server} that the user named: {}.", a.tool, reads.join(", ")));
                }
                // The same: the other tool is called through the guard.
                Ok(Access::Own.into())
            }
            Which::Asset => {
                args::<AssetAddArgs>(ASSET_ADD, input)?;
                // It only writes to the test's own records and reaches nothing.
                Ok(Access::Own.into())
            }
        }
    }

    fn run(&self, job: Job) -> BoxFuture<'static, Output> {
        let shared = self.shared.clone();
        let ready = match self.which {
            Which::Add => self.finding(job.input()).map(|(a, s, changes, _)| Some((a, s, changes))),
            _ => Ok(None),
        };
        let which = self.which;
        Box::pin(async move {
            let done = match (which, ready) {
                (_, Err(e)) => Err(e),
                (Which::Dns, _) => dns(&shared, &job).await,
                (Which::Site, _) => site(&shared, &job).await,
                (Which::Api, _) => api(&shared, &job).await,
                (Which::Request, _) => request(&shared, &job).await,
                (Which::Run, _) => return run(&shared, &job).await,
                (Which::Add, Ok(Some((a, s, changes)))) => add(&shared, &job, a, s, changes).await,
                (Which::Add, _) => Err("The finding is empty.".into()),
                (Which::List, _) => list(&shared).await,
                (Which::Retest, _) => retest(&shared, &job).await,
                (Which::Report, _) => report(&shared, &job).await,
                (Which::Import, _) => import(&shared, &job).await,
                (Which::Asset, _) => asset_add(&shared, &job).await,
            };
            done.into()
        })
    }
}

fn pages(base: &Url, all: &[String]) -> Result<Vec<Url>, String> {
    let one = |p: &String| {
        let url = Some(p).filter(|p| p.starts_with('/') && !p.starts_with("//") && !p.contains('\\')).and_then(|p| base.join(p).ok());
        url.filter(|u| u.origin() == base.origin()).ok_or_else(|| format!("{p:?} is no path of the target. Write it like /docs."))
    };
    all.iter().map(one).collect()
}

async fn dns(shared: &Arc<Shared>, job: &Job) -> Result<String, String> {
    let a: DnsArgs = args(DNS, job.input())?;
    let (mut out, mut assets) = (format!("{}\n", a.name), Assets::default());
    let mut failed = 0;
    for kind in Kind::ALL {
        match shared.gate.records(&a.name, kind).await {
            Ok(all) if all.is_empty() => _ = writeln!(out, "{kind}: none"),
            Ok(all) => {
                for r in &all {
                    let r = clean(job.settings(), r);
                    let _ = writeln!(out, "{kind}: {}", cut(&r.replace(['\n', '\r'], " "), 1_000));
                }
                named(&shared.gate, &a.name, kind, &all, &mut assets);
            }
            Err(e) => {
                failed += 1;
                let _ = writeln!(out, "{kind}: not known, since {e}");
            }
        }
    }
    assets.name(&shared.gate, &a.name);
    assets.looked(assets::NAME, &a.name, out.as_bytes());
    shared.keep(assets.all, DNS).await?;
    if failed == Kind::ALL.len() { Err(out) } else { Ok(out) }
}

/// The names and addresses in records, below the name that has them.
fn named(gate: &Gate, name: &str, kind: Kind, all: &[String], to: &mut Assets) {
    let is = |n: &str| match kind {
        Kind::A | Kind::Aaaa => Some(n.to_string()),
        Kind::Cname | Kind::Ns => Some(n.trim_end_matches('.').to_lowercase()),
        Kind::Mx => n.split(' ').nth(1).map(|n| n.trim_end_matches('.').to_lowercase()),
        Kind::Txt | Kind::Caa => None,
    };
    for found in all.iter().filter_map(|r| is(r)) {
        to.below(gate, name, &found, &kind.to_string());
    }
}

/// How an answer looks, without its body.
fn head(settings: &Settings, s: &Sending, got: &Got) -> String {
    let mut out = format!("Status: {}\n", got.status);
    for h in findings::cleaned(settings, s, &got.headers, "").2.headers {
        if h.to_lowercase().starts_with("location: ") && (300..400).contains(&got.status) {
            let _ = writeln!(out, "[It leads to {}, which was not followed.]", cut(&h[10..], HEADER));
        }
        let _ = writeln!(out, "{}", cut(&h, HEADER));
    }
    out
}

/// A whole body without keys, on a thread of its own, since a long one takes time.
async fn clean_body(job: &Job, got: &Got) -> Result<String, String> {
    let (settings, text) = (job.shared_settings(), body(got));
    tokio::task::spawn_blocking(move || clean(&settings, &text)).await.map_err(|e| format!("The answer could not be read: {e}."))
}

fn body(got: &Got) -> String {
    String::from_utf8_lossy(&got.body).into_owned()
}

fn join(base: &Url, path: &str) -> Result<Url, String> {
    base.join(path).map_err(|e| e.to_string())
}

async fn site(shared: &Arc<Shared>, job: &Job) -> Result<String, String> {
    let a: SiteArgs = args(SITE, job.input())?;
    let base = join(&Url::parse(&a.target).map_err(|e| e.to_string())?, "/")?;
    let start = Sending::get(base.clone());
    let got = shared.gate.send(&start, false).await.map_err(|e| e.to_string())?;
    let mut out = format!("{}\n{}", a.target, head(job.settings(), &start, &got));
    let title = page::page(&body(&got), &base).title;
    let _ = writeln!(out, "Title: {}", title.as_ref().map_or("none".into(), |t| clean(job.settings(), t)));
    // Kept with the service, for the report.
    let mut about = format!("status {}, {} bytes", got.status, got.body.len());
    for (what, text) in [("title", title.as_deref()), ("server", got.header("server")), ("made with", got.header("x-powered-by"))] {
        text.into_iter().for_each(|t| about += &format!(", {what} {}", cut(&clean(job.settings(), t), 200)));
    }
    let _ = writeln!(out, "Length: {}{} bytes", if got.cut { "more than " } else { "" }, got.body.len());
    match got.certificate.as_deref().map(certificate::about) {
        None => out += "Certificate: none, since the target speaks plain HTTP\n",
        Some(None) => out += "Certificate: valid, but it can't be read\n",
        Some(Some(c)) => {
            about += &format!(", certificate by {}, until {}", c.issuer, c.until);
            let _ = writeln!(out, "Certificate: valid, by {}, from {} until {}, for {}", c.issuer, c.from, c.until, c.names.join(", "));
        }
    }
    for path in ["/robots.txt", "/sitemap.xml", "/.well-known/security.txt"] {
        let said = match shared.gate.send(&Sending::get(join(&base, path)?), false).await {
            // Many sites answer with a page for whatever is asked.
            Ok(g) if g.status == 200 && g.header("content-type").is_some_and(|t| t.contains("html")) => "a web page instead of the file".into(),
            Ok(g) if g.status == 200 => format!("{} bytes\n{}", g.body.len(), indented(&clean_body(job, &g).await?)),
            Ok(g) => format!("not there (status {})", g.status),
            Err(e) => format!("not known: {e}"),
        };
        let _ = writeln!(out, "{path}: {}", said.trim_end());
    }
    let mut assets = Assets::default();
    assets.service(&shared.gate, &base, &about);
    if let Ok(target) = Target::of(&base) {
        assets.looked(assets::SERVICE, &target.to_string(), &got.body);
    }
    shared.keep(assets.all, SITE).await?;
    Ok(out)
}

fn indented(text: &str) -> String {
    let short = cut(text, 2_000);
    let left = if short.len() < text.len() { format!("\n  [{} more bytes]", text.len() - short.len()) } else { String::new() };
    format!("{}{left}", short.lines().map(|l| format!("  {l}")).collect::<Vec<_>>().join("\n"))
}

async fn api(shared: &Arc<Shared>, job: &Job) -> Result<String, String> {
    let a: ApiArgs = args(API, job.input())?;
    let base = join(&Url::parse(&a.target).map_err(|e| e.to_string())?, "/")?;
    let (mut found, mut notes, mut loaded) = (Found::default(), vec![], BTreeSet::new());
    // What kind of file each is, as far as that is known.
    let mut left: Vec<(Url, &'static str)> = pages(&base, &a.pages)?.into_iter().rev().map(|u| (u, "page")).collect();
    left.extend([(join(&base, "/sitemap.xml")?, "sitemap"), (join(&base, "/robots.txt")?, "robots"), (base.clone(), "page")]);
    let (mut patterns, mut foreign) = (0, BTreeSet::new());
    while let Some((url, kind)) = left.pop() {
        if !shared.gate.is_target(&url) {
            foreign.insert(url);
            continue;
        }
        if !loaded.insert(url.clone()) {
            continue;
        }
        if loaded.len() > FILES {
            notes.push(format!("{} files were not loaded any more, the first of them {url}", left.len() + 1));
            break;
        }
        let got = match shared.gate.send(&Sending::get(url.clone()), false).await {
            Ok(got) if got.status == 200 => got,
            Ok(got) => {
                if kind != "robots" && kind != "sitemap" {
                    notes.push(format!("{url} answered with {}", got.status));
                }
                continue;
            }
            Err(e @ No::Refused(_)) => return Err(e.to_string()),
            Err(No::Failed(e)) if loaded.len() == 1 => return Err(e),
            Err(No::Failed(e)) => {
                notes.push(e);
                continue;
            }
        };
        if got.cut {
            notes.push(format!("{url} is too long, so only its first part was looked through"));
        }
        let text = body(&got);
        let is_html = got.header("content-type").is_some_and(|t| t.contains("html"));
        if let Some(all) = page::open_api(&text, &url) {
            all.iter().for_each(|(method, url, with)| found.describe(url, method, with, "OpenAPI"));
        } else if kind == "robots" && !is_html {
            let (paths, maps, more) = page::robots(&text, &url);
            paths.iter().for_each(|u| found.add(u, "GET", "robots"));
            left.extend(maps.into_iter().map(|u| (u, "sitemap")));
            patterns += more;
        } else if kind == "sitemap" && !is_html {
            let (all, is_index) = page::site_map(&text);
            if is_index {
                left.extend(all.into_iter().map(|u| (u, "sitemap")));
            } else {
                all.iter().for_each(|u| found.add(u, "GET", "sitemap"));
            }
        } else if kind == "script" || got.header("content-type").is_some_and(|t| t.contains("javascript")) {
            scripts(&page::in_script(&text, &url), &mut found, &mut left);
        } else if is_html || text.trim_start().starts_with('<') {
            let p = page::page(&text, &url);
            for u in &p.links {
                found.add(u, "GET", "link");
            }
            p.forms.iter().for_each(|(method, u)| found.add(u, method, "form"));
            scripts(&page::in_script(&p.inline, &url), &mut found, &mut left);
            left.extend(p.links.into_iter().filter(page::may_be_api).map(|u| (u, "OpenAPI")));
            left.extend(p.scripts.into_iter().map(|u| (u, "script")));
            left.extend(p.apis.into_iter().map(|u| (u, "OpenAPI")));
        } else if kind == "OpenAPI" || page::may_be_api(&url) {
            notes.push(format!("{url} is no description of an API in JSON. Other forms, such as YAML, can't be read"));
        }
    }
    if let Some(first) = foreign.first() {
        notes.push(format!("{} files were not loaded, since they are not on targets, such as {first}", foreign.len()));
    }
    if patterns > 0 {
        notes.push(format!("robots.txt has {patterns} lines with patterns, which name no single path"));
    }
    if found.left_out > 0 {
        notes.push(format!("{} more endpoints were left out", found.left_out));
    }
    let mut assets = Assets::default();
    let mut out = format!("{} endpoints that {} names. None of them was called.\n", found.all.len(), a.target);
    for (i, (e, from)) in found.all.iter().enumerate() {
        let url = clean(job.settings(), &e.url);
        let with = found.parameters.get(e).map(|p| clean(job.settings(), &format!(", with {}", p.join(", ")))).unwrap_or_default();
        if let Ok(u) = Url::parse(&url) {
            assets.url(&shared.gate, &u, Some(&e.method), None, &format!("{}{with}", from.join(", ")));
        }
        if i < LINES {
            let is_target = Url::parse(&e.url).is_ok_and(|u| shared.gate.is_target(&u));
            let not = if is_target { "" } else { ", not a target" };
            let _ = writeln!(out, "{} {} ({}{with}{not})", e.method, url.replace("%7B", "{").replace("%7D", "}"), from.join(", "));
        }
    }
    shared.keep(assets.all, API).await?;
    if found.all.len() > LINES {
        let _ = writeln!(out, "[{} more are in the report.]", found.all.len() - LINES);
    }
    for n in notes {
        let _ = writeln!(out, "[{}.]", clean(job.settings(), &n).trim_end_matches('.'));
    }
    Ok(out)
}

fn scripts(all: &[Url], found: &mut Found, left: &mut Vec<(Url, &'static str)>) {
    for u in all {
        found.add(u, "GET", "script");
        if page::may_be_api(u) {
            left.push((u.clone(), "OpenAPI"));
        }
    }
}

async fn request(shared: &Arc<Shared>, job: &Job) -> Result<String, String> {
    let (s, changes) = args::<RequestArgs>(REQUEST, job.input())?.sending()?;
    let got = shared.gate.send(&s, changes).await.map_err(|e| e.to_string())?;
    let mut out = head(job.settings(), &s, &got);
    let text = clean_body(job, &got).await?;
    // With a key in it, the address is not for the map.
    if job.settings().for_saving(s.url.as_str()) == s.url.as_str() {
        let mut assets = Assets::default();
        assets.url(&shared.gate, &s.url, Some(&s.method), None, &format!("status {}", got.status));
        assets.looked(assets::ENDPOINT, &format!("{} {}", s.method, s.url), &got.body);
        shared.keep(assets.all, REQUEST).await?;
    }
    let short = cut(&text, BODY);
    let _ = write!(out, "\n{short}");
    if short.len() < text.len() || got.cut {
        let _ = write!(out, "\n[The rest was left out. All that was loaded are {} bytes.]", got.body.len());
    }
    Ok(out)
}

async fn run(shared: &Arc<Shared>, job: &Job) -> Output {
    let a: RunArgs = match args(RUN, job.input()) {
        Ok(a) => a,
        Err(e) => return Output::error(e),
    };
    match &shared.way {
        Ok(way) => way.command(&shared.gate, &job.shared_settings(), &a.command, a.seconds.unwrap_or(Way::SECONDS.0), a.changes, a.raw).await,
        Err(why) => Output::error(format!("Nothing was run: {why}")),
    }
}

fn verdict(t: &Tried, id: &str) -> String {
    match t.verdict {
        Verdict::There => format!("{id}: the harness sent the request itself, and all of the check holds."),
        Verdict::Gone => format!("{id}: the harness sent the request itself, and it is not there: {}.", t.why),
        Verdict::Unclear => format!("{id}: unclear. {}", t.why),
    }
}

/// On a thread of its own, as for [`clean_body`].
async fn judged(settings: &Arc<Settings>, s: &Sending, check: &Check, got: Result<Got, No>) -> Result<Tried, String> {
    let (settings, s, check) = (settings.clone(), s.clone(), check.clone());
    tokio::task::spawn_blocking(move || findings::judge(&settings, &s, &check, got)).await.map_err(|e| format!("The answer could not be read: {e}."))
}

async fn add(shared: &Arc<Shared>, job: &Job, a: AddArgs, s: Sending, changes: bool) -> Result<String, String> {
    let settings = job.shared_settings();
    findings::repeatable(&settings, &s, &a.check)?;
    let tried = judged(&settings, &s, &a.check, shared.gate.send(&s, changes).await).await?;
    let (title, about) = (clean(&settings, &a.title), clean(&settings, &a.about));
    let (kept, again, sent) = (tried.clone(), Again { sending: s.clone(), check: a.check.clone(), changes }, s.clone());
    let id = shared
        .records(move |shared| shared.records.propose(&shared.test, &title, &a.severity, &about, &Saved::of(&s), &a.check, changes, &kept))
        .await?;
    shared.known.lock().unwrap_or_else(PoisonError::into_inner).insert(id.clone(), again);
    shared.tells(&id, &sent, &tried).await?;
    let text = verdict(&tried, &id);
    match tried.verdict {
        Verdict::There => Ok(format!("Confirmed. {text}")),
        _ => Err(format!("Not confirmed. {text} It is noted as proposed only.")),
    }
}

async fn list(shared: &Arc<Shared>) -> Result<String, String> {
    let all = shared.records(|s| s.records.all()).await?;
    let (mut out, mut others, mut left) = (String::new(), 0, 0);
    for (i, f) in all.iter().rev().enumerate() {
        let Some(again) = Again::of(f).filter(|a| shared.gate.is_target(&a.sending.url)) else {
            others += 1;
            continue;
        };
        if i - others >= LINES {
            left += 1;
            continue;
        }
        let _ = writeln!(out, "{} [{}, {}] {}: {} {}", f.id, f.severity, f.state, f.title.replace(['\n', '\r'], " "), again.sending.method, again.sending.url);
    }
    if out.is_empty() {
        out += "No findings about these targets.\n";
    }
    if left > 0 {
        let _ = writeln!(out, "[{left} older ones were left out.]");
    }
    if others > 0 {
        let _ = writeln!(out, "[{others} more are about what is not a target of this test.]");
    }
    Ok(out)
}

async fn retest(shared: &Arc<Shared>, job: &Job) -> Result<String, String> {
    let a: RetestArgs = args(RETEST, job.input())?;
    let id = a.finding.trim().to_string();
    let Again { sending, check, changes } = shared.known(&id)?;
    if changes && !a.changes {
        return Err(format!("Nothing was sent: the request of {id} can change something on the target."));
    }
    let of = id.clone();
    let f = shared.records(move |s| s.records.finding(&of)).await?.ok_or_else(|| format!("There is no finding {id:?}."))?;
    let tried = judged(&job.shared_settings(), &sending, &check, shared.gate.send(&sending, a.changes).await).await?;
    let (kept, of) = (tried.clone(), id.clone());
    let note = a.note.map(|n| clean(job.settings(), &n));
    shared.records(move |s| s.records.retest(&s.test, &of, &kept, note.as_deref())).await?;
    // A try that is unclear says nothing about it.
    if tried.verdict != Verdict::Unclear {
        shared.tells(&id, &sending, &tried).await?;
    }
    let was = if f.state == "proposed" { " It was never confirmed before." } else { "" };
    Ok(match tried.verdict {
        Verdict::There => format!("Still there. {}", verdict(&tried, &id)),
        Verdict::Gone => format!("Gone. {}{was}", verdict(&tried, &id)),
        Verdict::Unclear => format!("{} This does not say that it is gone.", verdict(&tried, &id)),
    })
}

async fn report(shared: &Arc<Shared>, job: &Job) -> Result<String, String> {
    let a: ReportArgs = args(REPORT, job.input())?;
    let caller = job.caller().ok_or("This can't be called by another tool.")?;
    let text = shared.records(|s| report::write(&s.records, &s.map, &s.test, &s.list, &s.gate.coverage(), s.open)).await?;
    let project = job.settings().project().to_path_buf();
    let file = match a.file_path {
        Some(f) => f,
        // An earlier report stays.
        None => {
            let name = |n: usize| if n == 1 { "security-report.md".to_string() } else { format!("security-report-{n}.md") };
            (1..1000).map(name).find(|n| !project.join(n).exists()).ok_or("There are too many reports in the project.")?
        }
    };
    let wrote = caller.call("Write", json!({"file_path": file, "content": text})).await;
    if wrote.error { Err(format!("The report was not written: {}", wrote.text)) } else { Ok(format!("The report is in {file}.")) }
}

/// Notes what the agent found with a command. It reaches nothing itself.
async fn asset_add(shared: &Arc<Shared>, job: &Job) -> Result<String, String> {
    let a: AssetAddArgs = args(ASSET_ADD, job.input())?;
    if a.asset.len() > 1_000 || a.note.as_ref().is_some_and(|n| n.len() > 2_000) {
        return Err("asset has room for 1000 bytes, and note for 2000.".into());
    }
    // A key can stand in an address, and then nothing of it is kept.
    if job.settings().for_saving(&a.asset) != a.asset {
        return Err("The address holds a key or password. Leave that out.".into());
    }
    let note = clean(job.settings(), &a.note.unwrap_or_default());
    let method = a.method.map(|m| m.to_uppercase());
    let mut assets = Assets::default();
    assets.found(&shared.gate, a.asset.trim(), method.as_deref(), a.from.as_deref(), &note)?;
    let new = shared.keep(assets.all, ASSET_ADD).await?;
    Ok(if new == 0 { "It was known already.".into() } else { format!("Recorded, {new} new with what it belongs to.") })
}

async fn import(shared: &Arc<Shared>, job: &Job) -> Result<String, String> {
    let a: ImportArgs = args(IMPORT, job.input())?;
    let (server, _) = shared.import.as_ref().ok_or("There is nothing to import from.")?;
    let caller = job.caller().ok_or("This can't be called by another tool.")?;
    let gave = caller.call(&format!("mcp__{server}__{}", a.tool), Value::Object(a.arguments)).await;
    if gave.error {
        return Err(format!("{} of {server} gave no assets: {}", a.tool, gave.text));
    }
    let (assets, mut odd) = assets::read(&shared.gate, &gave.text)?;
    // A key can stand where a name should. Then neither it nor what belongs to it is kept.
    let is_clean = |t: &str| job.settings().for_saving(t) == t;
    // One without its parent could not be kept, and that would lose all of them. Each comes after its parent.
    let (mut all, mut gone) = (vec![], std::collections::HashSet::new());
    for a in assets.all {
        let is_kept = a.name.len() <= ASSET && is_clean(&a.name) && a.parent.as_ref().is_none_or(|p| !gone.contains(p));
        if is_kept {
            all.push(a);
        } else {
            gone.insert((a.kind, a.name));
        }
    }
    odd += gone.len();
    let all: Vec<_> = all.into_iter().map(|a| Asset { about: clean(job.settings(), &a.about), ..a }).collect();
    let (count, targets) = (all.len(), all.iter().filter(|a| a.is_target).count());
    // Only what can be nothing but a name or an address, since the words are by others.
    let list: Vec<_> = all.iter().filter(|a| a.kind != assets::ENDPOINT).take(LINES).map(|a| (a.name.clone(), a.is_target)).collect();
    let new = shared.keep(all, IMPORT).await?;
    let mut out = format!("{count} assets, {new} of them new. {targets} belong to targets of this test. The others are only noted.\n");
    for (name, is_target) in &list {
        let _ = writeln!(out, "{name}: {}", if *is_target { "target" } else { "not a target" });
    }
    if list.len() < count {
        let _ = writeln!(out, "[{} more are in the report.]", count - list.len());
    }
    if odd > 0 {
        let _ = writeln!(out, "[{odd} entries named nothing that can be an asset, and were left out.]");
    }
    Ok(out)
}
