//! `misan-assistant`: the assistant in the terminal, and the work that it does by itself while the window is closed.

use futures::future::BoxFuture;
use misan_assistant::bounds::Reviewers;
use misan_assistant::cloud::{self, Cloud};
use misan_assistant::connect::{Kind, OLLAMA};
use misan_assistant::{requests, search, Assistant, Base, Choices, Part};
use misan_harness::decisions::To;
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::local::Reach;
use misan_harness::model::{Asker, Model};
use misan_harness::record::Summary;
use misan_harness::requests::Requests;
use misan_harness::session::Config;
use misan_harness::store::Which;
use misan_import::{option_name, Wanted as WantedDatabase};
use misan_plugin_traffic::setting;
use misan_plugin_crew::Setup;
use misan_plugin_goals::{Desk, Order, Wanted};
use misan_plugin_growth::Reviews;
use misan_plugin_habits::Habits;
use misan_plugin_outcomes::{log::Log, report::Report};
use misan_tui::{Apart, AtTerminal, Beside, Program};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

/// How long the end of the program waits for work beside it. A conversation takes ten seconds at most to save its last step.
const ENDS: Duration = Duration::from_secs(15);
/// How long it waits before that until a goal is paused in order.
const PAUSES: Duration = Duration::from_secs(10);

const HELP: &str = "\
misan-assistant [options]          talk with your assistant
misan-assistant goal WHAT          a goal that agents work on until it is reached, without a window. In the window, /goal does the same.
                                   goal help shows what there is
misan-assistant upkeep --due       go over what is due, and end
misan-assistant upkeep --retry     try again what failed too often
misan-assistant upkeep --hourly on|off
                                   let Windows do that once an hour while the assistant is closed
misan-assistant report             how the models did so far
misan-assistant check              with --api ollama: loads the model, tries a tool call, and shows the real context, the speed and how
                                   much of the model is on the graphics card
misan-assistant stats              how fast the models were, how much came from their cache, the tokens of each role, and how often
                                   each tool ran and failed
misan-assistant requests           whether each request to a model is kept as it went out, with the reply, for you to look at. on DAYS
                                   turns that on for so many days (default: 7), and off turns it off, both from the next
                                   start. Keys are left out, but all else is in there. It is off at first
misan-assistant traffic            whether web requests are recorded: those of the assistant, and those of its commands that go
                                   through its proxy. on DAYS turns that on for so many days (default: 7), and off turns it
                                   off, both from the next start. Keys, cookies and passwords are taken out. It is off at first
misan-assistant costs              what goals cost this month, and the model at a service that the assistant can send tasks to. That is set in
                                   cloud.json in its home: see programs/assistant/src/cloud.rs. In the same way, search.json sets a
                                   service to search the web with: see plugins/search/src/settings.rs. And crew.json sets who works on
                                   goals, such as several models and a manager: see plugins/crew/src/lib.rs
misan-assistant clear [SERVICE DIR]
                                   lets a service see what is in a folder, or shows all that may be seen.
                                   unclear SERVICE DIR takes that back
misan-assistant rules              what runs without a question since you agreed to it. forget RULE takes one back
misan-assistant try PROOF          do the next run of a proof with the model, for the skill evaluate-models.
                                   --command COMMAND lets it run exactly this one. Can be repeated. What a command starts can
                                   read the rules for grading, so name none that a task can do without
misan-assistant finish PROOF       decides a proof whose runs all have points: a change that did not help is taken back, and
                                   a learned skill that did better is listed as proven

It remembers these, so you give them once:
  --model NAME      the model to use
  --url URL         an OpenAI-style service, such as http://127.0.0.1:8080/v1. Without it, Claude through its own API
  --api KIND        chat or responses, whichever the service has, or ollama for Ollama's own (default: chat, and with ollama --url is
                    http://127.0.0.1:11434). Only with ollama does --window set how much the model holds there, and what you wait
                    for goes before what it does by itself. Another --url forgets this
  --claude          Claude again, after another service
  --key-env NAME    the environment variable that holds the key for the service. Another --url forgets it
  --window TOKENS   how much the model can hold (default: what the service says, which llama.cpp does)
  --price IN,CACHED,OUT
                    what a million tokens of the model cost in dollars, such as 0.28,0.03,0.42, with those from its cache in the
                    middle, or left out. A goal needs it if the model costs money, and a limit such as goal set ... --money 5.
                    Another model or --url forgets it
  --dollars-a-month N
                    what all goals and the model in cloud.json together can cost in a month (default: 50). If cloud.json says
                    another number, the smaller one counts. Conversations with the model itself are not counted
  --clear DIR       the service of a model that is not on this computer may see what is in this folder, and go over the
                    conversations there later. For others, you are asked. Can be repeated
  --unclear DIR     takes that back
  --folder DIR      a folder besides the project that it always works in without asking. Can be repeated
  --unfolder DIR    takes that back
  --key-file FILE   a file with keys or passwords that it may ask to open. All others are refused. Can be repeated
  --no-key-files    takes all of these back
  --trust-reviews   what the model learns when it goes over a conversation counts at once, not as a draft
  --distrust-reviews  takes that back. So does another model
  --off PART        character, skills, kinds (memory of its own about people, projects and tasks), reviews, outcomes,
                    folders (asking for more), undo, scripts (in a fence), clearance (keeping folders from services),
                    rules (offering one for what you allowed several times), git (for folders that it makes itself,
                    with undo), tasks (long ones that it works on by itself), initiative (looking for something useful
                    to do by itself, only with a model on this computer), tools (writing its own and proposing MCP
                    servers. You are asked about each. /tools and /mcp in the window show them and keep your yes) or
                    terminal (for programs that ask questions. You are asked about each line, and only you type passwords)
  --quiet FROM-TO   the hours in which it does not work by itself on those, such as 23-8, which is the default
  --on PART         the same back on
  --local-only WHAT on: only models on this computer are asked, for whatever it does, and no search service, MCP server or
                    Claude Code elsewhere gets anything. HOST[:PORT],... is the same, with these other computers that you
                    trust as much. off lifts it, also for conversations that were saved with it
  --handover on|off|PATH
                    lets it hand a coding task to Claude Code, with Sonnet or Opus and your own login there. You see
                    the text and are asked each time. PATH is the claude program, if it is not where its installer
                    puts it. Off at first
  --browser on|off  lets it use a browser in conversations, with a profile of its own in the home. Yours is not touched. This
                    starts the MCP server of Playwright, which needs Node.js and Chrome, and is fetched once. You are asked
                    about each step that does something, unless a rule allows it, but not about looks at the open page. Agents of
                    a goal each get an empty profile for that time, so your sign-ins are not there. Off at first

  --database DIR    where the database of the conversations lies, if it can't be started in the home. It is a PostgreSQL server of
                    this program, which the first start fetches once (about 30 MB). Or the address of a server that you run on this
                    computer, such as postgresql://me@localhost:5432/misan, with a database for this home alone
  --database-password-env NAME
                    the environment variable that holds the password for that server. The address must not have it
  --accept-database goes on with a database that is not the one that this home had, and only does that. Then all folders have to be
                    cleared anew, also for what the assistant knows, and the costs of the month are counted on from what is there

For this time:
  --home DIR        where the assistant keeps everything (default: .misan-assistant in your own folder)
  --project DIR     the folder to work in (default: one of its own)
  --continue        go on with the newest conversation
  -h, --help        this text";

type Failure = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, Default, PartialEq)]
enum What {
    #[default]
    Talk,
    Due,
    Retry,
    Hourly(bool),
    Report,
    Stats,
    /// The connection test.
    Check,
    Costs,
    /// To turn it on for so many days, or off. Nothing only shows it.
    Requests(Option<Option<u16>>),
    /// The same for web requests.
    Traffic(Option<Option<u16>>),
    /// The service, a folder for it, and whether it may see that.
    Clear(Option<(String, PathBuf, bool)>),
    /// The one to forget, or nothing to see them all.
    Rules(Option<String>),
    Try(PathBuf),
    Finish(PathBuf),
    /// The user wants to go on with this database.
    Accept,
    /// What the user wants with their goals, with the parts of a goal that are options.
    Goal(String, Vec<(String, String)>),
}

#[derive(Debug, Default)]
struct Args {
    what: What,
    home: Option<PathBuf>,
    database: Option<String>,
    /// The variable with the password for a database at an address.
    password_env: Option<String>,
    /// What these two say, once the variable is out of the environment.
    wanted: WantedDatabase,
    project: Option<PathBuf>,
    newest: bool,
    help: bool,
    /// What the agent of a proof can run.
    commands: Vec<String>,
}

type Change = Box<dyn Fn(&mut Choices)>;

/// What the options change in the choices.
#[derive(Default)]
struct Changes {
    remembered: Vec<Change>,
    /// Folders to clear, or to take back with how that was written. In their order. They are about the service that is chosen in the
    /// end.
    clearing: Vec<(PathBuf, Option<PathBuf>)>,
    trusts: bool,
    names_key: bool,
    names_api: bool,
    names_price: bool,
}

/// Reads the options. Needs neither the choices nor the database, so that this works whatever is wrong with those.
fn read(all: &[String]) -> Result<(Args, PathBuf, Changes), Failure> {
    let (mut args, mut changes) = (Args::default(), Changes::default());
    let Changes { remembered, clearing, trusts, names_key, names_api, names_price } = &mut changes;
    let mut from = all.iter().cloned().peekable();
    match from.peek().map(String::as_str) {
        Some("upkeep") => {
            from.next();
            args.what = match (from.next().as_deref(), from.next_if(|v| v == "on" || v == "off").as_deref()) {
                (Some("--due"), None) => What::Due,
                (Some("--retry"), None) => What::Retry,
                (Some("--hourly"), Some(on)) => What::Hourly(on == "on"),
                _ => return Err("After upkeep comes --due, --retry, or --hourly with on or off.".into()),
            };
        }
        Some("goal") => {
            from.next();
            let words: Vec<_> = std::iter::from_fn(|| from.next_if(|w| !w.starts_with("--") && w != "-h")).collect();
            args.what = What::Goal(words.join(" "), vec![]);
        }
        Some("try") => {
            from.next();
            args.what = What::Try(from.next().ok_or("After try comes the folder of the proof.")?.into());
        }
        Some("finish") => {
            from.next();
            args.what = What::Finish(from.next().ok_or("After finish comes the folder of the proof.")?.into());
        }
        Some("report") => {
            from.next();
            args.what = What::Report;
        }
        Some("stats") => {
            from.next();
            args.what = What::Stats;
        }
        Some("check") => {
            from.next();
            args.what = What::Check;
        }
        Some("rules") => {
            from.next();
            args.what = What::Rules(match from.next_if(|w| w == "forget") {
                Some(_) => Some(from.next_if(|r| !r.starts_with('-')).ok_or("After rules forget comes the rule, in quotes.")?),
                None => None,
            });
        }
        Some(which @ ("requests" | "traffic")) => {
            let is_traffic = which == "traffic";
            from.next();
            let to = match from.next_if(|w| !w.starts_with('-')).as_deref() {
                None => None,
                Some("off") => Some(None),
                Some("on") => Some(Some(match from.next_if(|w| !w.starts_with('-')) {
                    Some(days) if is_traffic => setting::read_days(&days)?,
                    Some(days) => misan_tui::requests::days(&days)?,
                    None if is_traffic => setting::DAYS,
                    None => requests::DAYS,
                })),
                Some(_) => return Err(format!("After {} comes on, with a number of days, or off.", if is_traffic { "traffic" } else { "requests" }).into()),
            };
            args.what = if is_traffic { What::Traffic(to) } else { What::Requests(to) };
        }
        Some("costs") => {
            from.next();
            args.what = What::Costs;
        }
        Some(which @ ("clear" | "unclear")) => {
            let may = which == "clear";
            from.next();
            let mut word = || from.next_if(|w| !w.starts_with('-'));
            args.what = What::Clear(match (word(), word()) {
                (Some(service), Some(folder)) => Some((service, std::path::absolute(folder)?, may)),
                (None, _) if may => None,
                _ => return Err(format!("After {} come a service and a folder.", if may { "clear" } else { "unclear" }).into()),
            });
        }
        _ => {}
    }
    while let Some(name) = from.next() {
        if let (What::Goal(_, parts), Some((part, takes, _))) = (&mut args.what, Wanted::PARTS.iter().find(|(p, _, _)| name.strip_prefix("--") == Some(p))) {
            // A command can begin with anything.
            let value = if takes.is_empty() { String::new() } else { from.next().ok_or(format!("{name} needs a value."))? };
            parts.push((part.to_string(), value));
            continue;
        }
        // An option in the place of a value means that the value was forgotten.
        let mut value = || from.next_if(|v| !v.starts_with("--")).ok_or(format!("{name} needs a value."));
        let part = |name: String| {
            Part::ALL.iter().find(|(n, _)| *n == name).map(|(_, p)| *p).ok_or(format!("There is no part {name} to switch."))
        };
        match name.as_str() {
            "--model" => { let v = value()?; remembered.push(Box::new(move |c| c.model = Some(v.clone()))) }
            "--url" => { let v = address(value()?)?; remembered.push(Box::new(move |c| c.url = Some(v.clone()))) }
            "--api" => { let v: Kind = value()?.parse()?; *names_api = true; remembered.push(Box::new(move |c| c.api = Some(v))) }
            "--claude" => remembered.push(Box::new(|c| c.url = None)),
            "--key-env" => { let v = value()?; *names_key = true; remembered.push(Box::new(move |c| c.key_env = Some(v.clone()))) }
            "--window" => {
                let v = value()?.parse().map_err(|_| "--window needs a number of tokens.")?;
                remembered.push(Box::new(move |c| c.window = Some(v)));
            }
            "--price" => {
                let v = misan_plugin_budget::Price::dollars(&value()?)?;
                *names_price = true;
                remembered.push(Box::new(move |c| c.price = Some(v)));
            }
            "--dollars-a-month" => {
                let v = value()?.parse().map_err(|_| "--dollars-a-month needs a whole number.")?;
                remembered.push(Box::new(move |c| c.dollars_a_month = Some(v)));
            }
            "--clear" => {
                // The whole path, since the next start can be in another folder.
                let v = value()?;
                let v = std::fs::canonicalize(&v).map_err(|e| format!("{v}: {e}"))?;
                clearing.push((v, None));
            }
            "--unclear" => {
                // Also if the folder is gone.
                let v = std::path::absolute(value()?)?;
                let whole = std::fs::canonicalize(&v).unwrap_or_else(|_| v.clone());
                clearing.push((whole, Some(v)));
            }
            "--folder" => {
                let v = value()?;
                let v = std::fs::canonicalize(&v).map_err(|e| format!("{v}: {e}"))?;
                remembered.push(Box::new(move |c| if !c.working.contains(&v) { c.working.push(v.clone()) }));
            }
            "--unfolder" => {
                let v = std::path::absolute(value()?)?;
                let whole = std::fs::canonicalize(&v).unwrap_or_else(|_| v.clone());
                remembered.push(Box::new(move |c| c.working.retain(|f| *f != whole && !is_same(f, &v))));
            }
            "--key-file" => { let v = std::path::absolute(value()?)?; remembered.push(Box::new(move |c| if !c.key_files.contains(&v) { c.key_files.push(v.clone()) })) }
            "--no-key-files" => remembered.push(Box::new(|c| c.key_files.clear())),
            "--distrust-reviews" => remembered.push(Box::new(|c| c.passed = false)),
            "--trust-reviews" => { *trusts = true; remembered.push(Box::new(|c| c.passed = true)) }
            "--off" => { let p = part(value()?)?; remembered.push(Box::new(move |c| if !c.off.contains(&p) { c.off.push(p) })) }
            "--quiet" => {
                let text = value()?;
                let hour = |t: &str| t.trim().parse().ok().filter(|h: &u8| *h < 24);
                let hours = text.split_once('-').and_then(|(a, b)| Some((hour(a)?, hour(b)?)));
                let hours = hours.ok_or(format!("--quiet needs two hours such as 23-8, not {text:?}."))?;
                remembered.push(Box::new(move |c| c.quiet = Some(hours)));
            }
            "--local-only" => { let r: Reach = value()?.parse()?; remembered.push(Box::new(move |c| c.reach = Some(r.clone()))) }
            "--on" => { let p = part(value()?)?; remembered.push(Box::new(move |c| c.off.retain(|o| *o != p))) }
            "--handover" => {
                let claude = match value()?.as_str() {
                    "off" => None,
                    "on" => Some(misan_plugin_handover::find().ok_or("Claude Code was not found. Install it, or say where it is with --handover PATH.")?),
                    path => Some(std::path::absolute(path)?).filter(|p| p.is_file()).map(Some).ok_or(format!("There is no program at {path}."))?,
                };
                remembered.push(Box::new(move |c| c.handover = claude.clone()));
            }
            "--browser" => {
                let on = misan_tui::browser(&value()?)?;
                if let Some(why) = misan_harness::tools::browser::missing().filter(|_| on) {
                    return Err(why.into());
                }
                remembered.push(Box::new(move |c| c.browser = on));
            }
            "--home" => args.home = Some(value()?.into()),
            "--database" => args.database = Some(value()?),
            "--database-password-env" => args.password_env = Some(value()?),
            "--project" => {
                let folder = PathBuf::from(value()?);
                if folder.exists() && !folder.is_dir() {
                    return Err(format!("{} is a file. --project needs a folder.", folder.display()).into());
                }
                args.project = Some(folder);
            }
            "--accept-database" if matches!(args.what, What::Talk | What::Accept) => args.what = What::Accept,
            "--accept-database" => return Err("--accept-database only does that, so give it alone, or with --home and --database.".into()),
            "--command" => args.commands.push(value()?),
            "--continue" => args.newest = true,
            "-h" | "--help" => args.help = true,
            "upkeep" | "goal" | "try" | "finish" | "report" | "stats" | "check" | "costs" | "requests" | "traffic" | "clear" | "unclear" | "rules" => {
                return Err(format!("{name} has to stand before all options, as in: misan-assistant {name} --home DIR").into());
            }
            _ => return Err(format!("There is no option {}. --help shows them all.", option_name(&name)).into()),
        }
    }
    let home = match &args.home {
        Some(h) => std::path::absolute(h)?,
        None => std::env::home_dir().ok_or("Say with --home where the assistant should keep everything.")?.join(misan_assistant::USUAL),
    };
    Ok((args, home, changes))
}

/// The choices with these changes, but for what is cleared.
fn changed(before: &Choices, changes: &Changes) -> Choices {
    let mut chosen = before.clone();
    changes.remembered.iter().for_each(|set| set(&mut chosen));
    // Before all else, since that is another service, which gets no key of the one before.
    if chosen.api == Some(Kind::Ollama) && chosen.url.is_none() && (changes.names_api || before.url.is_none()) {
        chosen.url = Some(OLLAMA.into());
    }
    // A model that was trusted is not the one that comes after it.
    if (&chosen.model, &chosen.url) != (&before.model, &before.url) && !changes.trusts {
        chosen.passed = false;
    }
    if (&chosen.model, &chosen.url) != (&before.model, &before.url) && !changes.names_price {
        chosen.price = None;
    }
    // The key of one service is not for another.
    if chosen.url != before.url && !changes.names_key {
        chosen.key_env = None;
    }
    // Nor does another one have the same interface.
    if chosen.url != before.url && !changes.names_api {
        chosen.api = None;
    }
    chosen
}

/// The choices with all changes. `lists` gives what was cleared up to now for the service of the choices that it gets.
fn choose(before: &Choices, changes: &Changes, lists: impl FnOnce(&Choices) -> std::io::Result<Vec<PathBuf>>) -> Result<Choices, Failure> {
    let mut chosen = changed(before, changes);
    // What one service may see is not for another.
    if chosen.service() != before.service() {
        chosen.cleared = lists(&chosen)?;
    }
    let clearing = &changes.clearing;
    let had = chosen.cleared.clone();
    for (whole, given) in clearing {
        match given {
            Some(given) => chosen.cleared.retain(|f| f != whole && !is_same(f, given)),
            None if chosen.cleared.contains(whole) => {}
            None => chosen.cleared.push(whole.clone()),
        }
    }
    for (whole, given) in clearing.iter().filter_map(|(w, g)| Some((w, g.as_ref()?))) {
        if chosen.is_local() {
            return Err("The model is on this computer, so no service is in use. To take a folder back, use: unclear SERVICE DIR".into());
        }
        let holds = |f: &&PathBuf| Reviews { folders: Some(vec![f.to_path_buf()]), ..Reviews::default() }.may_see(&whole.to_string_lossy());
        // The folder itself is only there still if it was cleared again after that.
        if let Some(f) = chosen.cleared.iter().filter(|f| *f != whole && !is_same(f, given)).find(holds) {
            let (given, f) = (given.display(), f.display());
            return Err(format!("{given} is cleared as part of {f}. Take that back, and clear the folders in it that you want.").into());
        }
        if !had.iter().any(|f| f == whole || is_same(f, given)) {
            return Err(format!("{} is not cleared.", given.display()).into());
        }
    }
    Ok(chosen)
}

/// Whether two of them are the same but for what is cleared, of which the file alone doesn't know all.
fn is_same_but_cleared(a: &Choices, b: &Choices) -> bool {
    *a == Choices { cleared: a.cleared.clone(), shared: a.shared, sizes: a.sizes.clone(), ..b.clone() }
}

/// Starts the database, and tells the user in the terminal what that does.
fn database(home: &Path, args: &Args) -> Result<Base, Failure> {
    let projects: Vec<_> = args.project.iter().map(PathBuf::as_path).collect();
    let tell = |t: &str| eprintln!("{}", misan_tui::clean(t));
    Base::begin(home, &args.wanted, &projects, args.what == What::Accept, &tell).map_err(|e| {
        // What is in the way there, such as rights or a name that PostgreSQL can't take, may not be so elsewhere.
        let more = if e.kind() == std::io::ErrorKind::Other { " (--database puts the database into another folder)" } else { "" };
        format!("{e}{more}").into()
    })
}

/// The address of a service, if it can be one.
fn address(url: String) -> Result<String, String> {
    let host = url.strip_prefix("http://").or(url.strip_prefix("https://")).and_then(|r| r.split(['/', '?', '#']).next()).unwrap_or_default();
    let fits = !host.is_empty() && !host.starts_with(':') && !url.contains(char::is_whitespace);
    fits.then_some(url.clone()).ok_or(format!("{url} is no address of a service. It looks like this: http://127.0.0.1:8080/v1"))
}

/// Whether two paths are the same but for the way in which Windows writes whole ones.
fn is_same(a: &Path, b: &Path) -> bool {
    let flat = |p: &Path| p.to_string_lossy().trim_start_matches(r"\\?\").trim_end_matches(['/', '\\']).to_lowercase();
    flat(a) == flat(b)
}

/// The commands of the window that need more than one conversation.
struct Window(Assistant, Choices, Option<String>, Option<OwnGoals>);

/// The goals in the window, and the way from their work to the user.
struct OwnGoals(Desk, Arc<Apart>);

/// Lets a goal ask in the conversation that the window shows, beside what that has anyway.
struct Asks(Arc<dyn Beside>, Arc<dyn Beside>);

impl Beside for Asks {
    fn user(&self, user: Arc<dyn Approver>) -> Arc<dyn Approver> {
        self.1.user(self.0.user(user))
    }
    fn shown(&self) {
        self.0.shown();
        self.1.shown();
    }
    fn model(&self, model: Arc<dyn Model>) -> Arc<dyn Model> {
        self.1.model(model)
    }
    fn ended(&self, how: &misan_harness::agent::Ended) {
        self.1.ended(how);
    }
}

/// Nobody sits at the terminal.
struct Nobody;

impl Approver for Nobody {
    fn ask<'a>(&'a self, _: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async { Answer::Nobody })
    }
}

impl Program for Window {
    fn config(&self, resume: Option<&str>) -> Result<Config, String> {
        self.0.conversation(resume)
    }
    fn model(&self, name: &str, _: Option<&str>) -> Result<Arc<dyn Model>, String> {
        self.0.model(name)
    }
    fn folders(&self) -> Option<Vec<PathBuf>> {
        self.0.granted()
    }
    fn take_back(&self, folder: &Path) -> Result<String, String> {
        self.0.take_back(folder)
    }
    fn beside(&self) -> Arc<dyn Beside> {
        match &self.3 {
            Some(OwnGoals(_, apart)) => Arc::new(Asks(apart.beside(), self.0.beside())),
            None => self.0.beside(),
        }
    }
    fn news(&self) -> BoxFuture<'_, String> {
        match &self.3 {
            Some(OwnGoals(_, apart)) => Box::pin(apart.next()),
            None => Box::pin(std::future::pending()),
        }
    }
    fn commands(&self) -> Vec<misan_tui::Command> {
        let mut all = vec![];
        if self.0.keep().is_some() {
            all.extend([misan_tui::own::TOOLS, misan_tui::own::SERVERS]);
        }
        all.push(misan_tui::Command::new("traffic", "[which]", "the newest web requests, if they are recorded, or one of them"));
        if self.0.grows() {
            all.push(misan_tui::Command::new("learned", "", "what the assistant learned lately"));
            all.push(misan_tui::Command::new("undo-learned", "number", "take back something that it learned"));
        }
        if self.3.is_some() {
            all.push(misan_tui::Command::new("goal", "[what]", "goals that agents work on until they are reached. /goal help shows all"));
            all.push(misan_tui::Command::new("targets", "[what]", "what of yours may be tested for weaknesses, and such tests. /targets help shows all"));
        }
        all.push(misan_tui::own::DECISIONS);
        all
    }
    fn command(&self, name: &str, rest: &str) -> BoxFuture<'_, Result<String, String>> {
        let (assistant, name, rest) = (self.0.clone(), name.to_string(), rest.to_string());
        let goals = self.3.as_ref().filter(|_| ["goal", "targets"].contains(&&*name)).map(|g| (g.0.clone(), g.1.clone()));
        Box::pin(async move {
            if let Some((goals, apart)) = goals {
                let text = if name == "targets" { assistant.targets(&rest, &goals).await? } else { goals.command(&rest).await? };
                // To whatever conversation the window shows by then: the user has to see what they say yes to next.
                apart.say(&text);
                return Ok(String::new());
            }
            // A review may hold the lock on the files.
            let work = move || match (name.as_str(), assistant.keep()) {
                ("tools", Some(k)) => k.for_tools(&rest),
                ("mcp", Some(k)) => k.for_servers(&rest),
                ("traffic", _) => assistant.show_traffic(&rest),
                ("learned", _) => Ok(assistant.learned()),
                ("undo-learned", _) => assistant.undo_learned(&rest),
                ("decisions", _) => {
                    let here = std::env::current_dir().map_err(|e| e.to_string())?;
                    assistant.show_decisions("/decisions", &rest, To::Anywhere(&here))
                }
                _ => Err(format!("This program does not offer /{name}.")),
            };
            tokio::task::spawn_blocking(work).await.unwrap_or_else(|_| Err("It stopped unexpectedly.".into()))
        })
    }
    fn models(&self) -> BoxFuture<'_, Result<Vec<String>, String>> {
        Box::pin(async {
            let Some(service) = self.1.connection("", self.2.as_deref()) else { return Ok(self.1.model.iter().cloned().collect()) };
            service.models().await.map_err(|e| e.to_string())
        })
    }
}

/// Asks the user in the terminal, before the window is there. Without a terminal, that is a no.
fn agrees(question: &str) -> bool {
    use std::io::{BufRead, IsTerminal, Write};
    if !std::io::stdin().is_terminal() {
        return false;
    }
    print!("{} [y/N] ", misan_tui::clean(question));
    let mut line = String::new();
    let _ = std::io::stdout().flush().and_then(|()| std::io::stdin().lock().read_line(&mut line));
    matches!(line.trim().to_lowercase().as_str(), "y" | "yes")
}

/// How fast the models were and what came from their cache. What goes over conversations later has a record of its own.
fn stats(home: &Path) -> std::io::Result<String> {
    let read = |folder: PathBuf| if folder.is_dir() { Summary::read(&folder) } else { Ok(Summary::default()) };
    let (all, later) = (read(home.join("record"))?, read(home.join("record").join("review"))?);
    Ok(if later.work.is_empty() && later.model_errors == 0 { all.to_string() } else { format!("{all}\n\nReviews and tidying up:\n{later}") })
}

/// Has the user clear what a conversation with a model elsewhere needs. They can also do without what was learned.
fn cleared(assistant: Assistant, resume: Option<&str>) -> Result<Assistant, Failure> {
    let (own, learned) = assistant.missing(resume)?;
    let service = assistant.service().unwrap_or_default();
    let list = |all: &[PathBuf]| all.iter().map(|p| misan_harness::settings::display(p)).collect::<Vec<_>>().join("\n  ");
    if let Some(own) = own {
        if !agrees(&format!("May {service} see what is in this folder, now and later?\n  {}\n", list(std::slice::from_ref(&own)))) {
            return Err(format!("Nothing was sent. This lets {service} see what is in there: {}", assistant.to_clear(&service, &own)).into());
        }
        assistant.clear(&[own])?;
    }
    if learned.is_empty() {
        return Ok(assistant);
    }
    if agrees(&format!("What the assistant knows also comes from these folders. May {service} see them, too?\n  {}\n", list(&learned))) {
        assistant.clear(&learned)?;
        return Ok(assistant);
    }
    println!("Then this conversation goes without what it learned in others. If it has some of that already, nothing is sent.");
    Ok(assistant.apart())
}

/// Does this one thing with the goals, and stays until what it began is over.
async fn goal(assistant: Assistant, order: Order) -> Result<(), Failure> {
    // Whoever reads it can be gone, such as after `| head`. The work goes on.
    let says = |t: &str| _ = std::io::Write::write_all(&mut std::io::stdout(), format!("{}\n", misan_tui::clean(t)).as_bytes());
    let terminal = AtTerminal::new().map(Arc::new);
    let user: Arc<dyn Approver> = terminal.clone().map_or_else(|| Arc::new(Nobody) as _, |t| t as _);
    let at = terminal.clone();
    // Not between a question and its answer: a text of an agent there could look like another question.
    let beside = move |t: &str| at.as_ref().map_or_else(|| says(t), |at| at.when_free(t, says));
    let desk = assistant.goals("misan-assistant goal ", user, beside).await?;
    let asks = async |text: &str| match &terminal {
        Some(t) => t.line(text).await,
        None => None,
    };
    tokio::select! {
        done = desk.alone(order, asks, says) => if done? { Ok(()) } else { Err("The goal is not reached.".into()) },
        _ = tokio::signal::ctrl_c() => {
            desk.closes(PAUSES).await;
            Err("Stopped. A goal that was worked on is paused, and misan-assistant goal go goes on with it.".into())
        }
    }
}

fn goal_help() -> String {
    let parts: Vec<_> = Wanted::PARTS.iter().map(|(name, takes, about)| format!("  --{:<20} {about}", format!("{name} {takes}"))).collect();
    format!("{}\n\nWith set and suggest:\n{}", Order::help("misan-assistant goal "), parts.join("\n"))
}

async fn talk(assistant: Assistant, choices: Choices, key: Option<String>, newest: bool) -> Result<(), Failure> {
    let resume = match newest {
        true => Some(assistant.store().list(&Which { most: 1, ..Which::default() })?.pop().ok_or("There is no conversation yet.")?.id),
        false => None,
    };
    let assistant = cleared(assistant, resume.as_deref())?;
    let config = assistant.conversation(resume.as_deref())?;
    if let Some(why) = assistant.no_fence() {
        println!("Scripts can't run in a fence here, so commands ask as they always do: {why}.");
    }
    if assistant.upkeep().is_some() && !assistant.learns(resume.as_deref()) {
        println!("The assistant won't go over what you say here later, since {} may not see all that it knows. --clear DIR allows a folder.", choices.service().unwrap_or_default());
    }
    if let Some((service, folders)) = assistant.cloud_waits(resume.as_deref())? {
        println!("The assistant can send no task from this folder to {service} yet. For that, clear these folders for it:");
        folders.iter().for_each(|f| println!("  {}", assistant.to_clear(&service, f)));
    }
    let upkeep = assistant.upkeep().cloned();
    let works = tokio::spawn(async move {
        if let Some(u) = upkeep {
            u.keep_up().await;
        }
    });
    let apart = Arc::<Apart>::default();
    let to = apart.clone();
    let desk = assistant.goals("/goal ", apart.clone(), move |t| to.say(t)).await?;
    let waits = desk.clone();
    if let Some(text) = tokio::task::spawn_blocking(move || waits.waits()).await?? {
        apart.say(&text);
    }
    let closed = misan_tui::run_with(config, Arc::new(Window(assistant, choices, key, Some(OwnGoals(desk.clone(), apart))))).await;
    if desk.closes(PAUSES).await {
        println!("The goal that was worked on is paused. /goal go in the window goes on with it.");
    }
    works.abort();
    closed?;
    Ok(())
}

/// Whether this needs the database, to end with these choices.
fn needs_database(home: &Path, args: &Args, before: &Choices, chosen: &Choices, changes: &Changes) -> Result<bool, Failure> {
    let (was, is) = (before.service(), chosen.service());
    // What is cleared changes for all programs, or is that of another service now. Without a database, the file has it all, but only
    // for one service.
    let lists = || {
        // Before a look at the database, which can be missing.
        if was == is && changes.clearing.is_empty() {
            return Ok(false);
        }
        match has_lists(home, args)? {
            true => Ok::<_, Failure>(is.is_some() && (was != is || !changes.clearing.is_empty())),
            false => Ok(was.is_some() && was != is && !before.cleared.is_empty()),
        }
    };
    Ok(match args.what {
        What::Talk | What::Due | What::Retry | What::Clear(Some(_)) | What::Accept | What::Goal(..) => true,
        // Only a service has to be cleared for what it gets.
        What::Try(_) => (is.is_some() && !chosen.off.contains(&Part::Clearance)) || lists()?,
        What::Report => Base::has_old(home) || Base::is_there(home, &args.wanted)? || lists()?,
        What::Costs => cloud::has_old_count(home) || Base::is_there(home, &args.wanted)? || lists()?,
        What::Clear(None) => has_lists(home, args)? || lists()?,
        What::Hourly(_) | What::Stats | What::Check | What::Rules(_) | What::Requests(_) | What::Traffic(_) | What::Finish(_) => lists()?,
    })
}

/// Whether anything can be cleared that the file with the choices doesn't know.
fn has_lists(home: &Path, args: &Args) -> Result<bool, Failure> {
    Ok(home.join("clearance/book.json").exists() || Base::is_there(home, &args.wanted)?)
}

fn start() -> Result<(), Failure> {
    let all: Vec<_> = std::env::args().skip(1).collect();
    let (mut args, home, changes) = read(&all)?;
    if args.help {
        println!("{HELP}");
        return Ok(());
    }
    if let What::Goal(text, parts) = &args.what {
        if text == "help" {
            println!("{}", goal_help());
            return Ok(());
        }
        // What can't be meant is told before anything is remembered or started.
        Order::of(text, parts)?;
    }
    // Before there are other threads or any command, which must not get the password.
    args.wanted = Base::wanted(&home, args.database.as_deref(), args.password_env.as_deref())?;
    let alone = Choices::alone(&home)?;
    let before = Choices::read(&home)?;
    let mut choices = changed(&before, &changes);
    let needs = needs_database(&home, &args, &before, &choices, &changes)?;
    if !needs && args.database.is_some() {
        return Err("This needs no database, so --database would do nothing. Give it when you talk with the assistant.".into());
    }
    if args.what == What::Due && !Base::is_there(&home, &args.wanted)? {
        // Nobody would see what the set-up tells, nor why it takes a while.
        let at = args.home.as_ref().map(|h| format!(" --home \"{}\"", h.display())).unwrap_or_default();
        return Err(format!("The assistant has no database yet. Start it once by hand, which sets that up: misan-assistant{at}").into());
    }
    // Else each later start would fail for it, too.
    if let Some(name) = choices.key_env.as_ref().filter(|n| before.key_env.as_ref() != Some(n) && std::env::var_os(n).is_none()) {
        return Err(format!("The variable {name} is not set, so nothing was remembered.").into());
    }
    if !needs {
        choices = choose(&before, &changes, |_| Ok(vec![]))?;
        if choices != before {
            choices.save(&home)?;
        }
        drop(alone);
        tell_new(&before, &choices);
        return without_database(&args, &home, &choices);
    }
    // The database can take a while to start.
    drop(alone);
    // Before there are other threads or the server, which must not get the keys either.
    let is_changed = !is_same_but_cleared(&before, &choices) || !changes.clearing.is_empty();
    let forgets = |e: Failure| if is_changed { format!("{e}\nNothing was remembered, so give the options again.").into() } else { e };
    let keys = match args.what {
        What::Talk | What::Due | What::Retry | What::Try(_) | What::Goal(..) => Some(Keys::take(&home, &choices).map_err(forgets)?),
        _ => None,
    };
    let base = database(&home, &args).map_err(forgets)?;
    if !is_changed && matches!(args.what, What::Report | What::Costs) {
        // They only look, so a list that can't be read is not in their way.
        return with_database(&args, &base, &choices);
    }
    let chosen = remember(&base, &changes)?;
    if !is_same_but_cleared(&choices, &chosen) {
        return Err("Another program changed the choices while this one started. Start again.".into());
    }
    choices = chosen;
    tell_new(&before, &choices);
    let of = |c: &Choices| (c.model.clone(), c.url.clone(), c.api, c.key_env.clone());
    let is_new = of(&before) != of(&choices);
    match keys {
        Some(keys) => with_model(args, &base, choices, keys, is_new),
        None => with_database(&args, &base, &choices),
    }
}

/// Makes the changes and saves them, with what is cleared for all programs.
fn remember(base: &Base, changes: &Changes) -> Result<Choices, Failure> {
    let _alone = Choices::alone(base.home())?;
    let mut now = Choices::read(base.home())?;
    now.share(base)?;
    let mut had = now.cleared.clone();
    let chosen = choose(&now, changes, |c| {
        had = c.cleared_before(base)?;
        Ok(had.clone())
    })?;
    chosen.change(base, &had)?;
    chosen.save(base.home())?;
    Ok(chosen)
}

fn tell_new(before: &Choices, choices: &Choices) {
    if before.is_local() && !choices.is_local() {
        println!("The new model is not on this computer. Its service sees a folder, and what was learned there, only once you clear it.");
    }
}

fn report(home: &Path, base: Option<&Base>) -> Result<(), Failure> {
    let report = Report::read(&Log::open(&home.join("outcomes"))?, base.map(Base::store), Some(&home.join("record")))?;
    println!("{}", misan_tui::clean(&report.to_string()));
    Ok(())
}

fn show_cleared(all: BTreeMap<String, BTreeSet<PathBuf>>) {
    for (service, folders) in all.into_iter().filter(|(_, all)| !all.is_empty()) {
        println!("{service} may see:");
        folders.iter().for_each(|f| println!("  {}", misan_harness::settings::display(f)));
    }
}

/// What is there in files alone.
fn without_database(args: &Args, home: &Path, choices: &Choices) -> Result<(), Failure> {
    match &args.what {
        What::Hourly(on) => {
            let task = misan_assistant::hourly(&std::env::current_exe()?, home)?;
            if *on { task.turn_on()? } else { task.turn_off()? }
            println!("{}", if *on { "Windows now starts it once an hour." } else { "Windows does not start it any more." });
        }
        What::Report => report(home, None)?,
        What::Costs => println!("{}", misan_tui::clean(&cloud::costs(home, None, choices, offset())?)),
        What::Clear(_) => show_cleared(choices.service().map(|s| (s, choices.cleared.iter().cloned().collect())).into_iter().collect()),
        What::Stats => println!("{}", misan_tui::clean(&stats(home)?)),
        What::Check => check(home, choices)?,
        What::Requests(to) => {
            if let Some(days) = to {
                requests::set(home, *days)?;
            }
            println!("{}", misan_tui::clean(&requests::status(home)?));
        }
        What::Traffic(to) => {
            let folder = home.join(misan_assistant::TRAFFIC);
            if let Some(days) = to {
                setting::set(&folder, *days)?;
            }
            println!("{}", setting::status(&folder)?);
        }
        What::Finish(proof) => println!("{}", misan_tui::clean(&misan_assistant::trial::finish(home, proof)?)),
        What::Rules(forget) => {
            let habits = Habits::open(&home.join("habits"))?;
            if let Some(rule) = forget {
                if !habits.forget(rule)? {
                    return Err(format!("There is no rule {rule}. misan-assistant rules shows them all.").into());
                }
            }
            let all = habits.rules()?;
            println!("{}", if all.is_empty() { "You agreed to no rules.".into() } else { misan_tui::clean(&all.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n")) });
        }
        What::Try(proof) => try_proof(proof, args.commands.clone(), choices, Keys::take(home, choices)?, home, None)?,
        // The start of the database did it.
        What::Accept => {}
        What::Talk | What::Due | What::Retry | What::Goal(..) => return Err("This needs the database.".into()),
    }
    Ok(())
}

/// What shows or changes something in the database, and needs no model.
fn with_database(args: &Args, base: &Base, choices: &Choices) -> Result<(), Failure> {
    match &args.what {
        What::Report => report(base.home(), Some(base)),
        What::Costs => {
            println!("{}", misan_tui::clean(&cloud::costs(base.home(), Some(base), choices, offset())?));
            Ok(())
        }
        What::Clear(which) => {
            let clearance = Choices::lists(base)?;
            // However the user writes it.
            let which = which.as_ref().map(|(service, folder, may)| (misan_plugin_crew::meant(service), folder, *may));
            match &which {
                Some((service, folder, true)) => clearance.allow(service, folder)?,
                Some((service, folder, false)) => {
                    let _alone = Choices::alone(base.home())?;
                    if !clearance.take_back(service, folder)? {
                        return Err(format!("{} is not cleared for {service} by itself.", folder.display()).into());
                    }
                    // Else the next start would clear it again.
                    let mut left = Choices::read(base.home())?;
                    if left.service().as_ref() == Some(service) {
                        left.cleared = left.cleared_before(base)?;
                        left.save(base.home())?;
                    }
                }
                _ => {}
            }
            show_cleared(clearance.cleared()?);
            Ok(())
        }
        // The database was only needed for what the options changed.
        _ => without_database(args, base.home(), choices),
    }
}

/// The keys of all models, which are in the environment no more, and what is set up with them.
struct Keys {
    key: Option<String>,
    model: Arc<dyn Model>,
    cloud: Option<Cloud>,
    reviewers: Option<Reviewers>,
    search: Option<misan_plugin_search::Service>,
    crew: Option<Setup>,
}

impl Keys {
    fn take(home: &Path, choices: &Choices) -> Result<Keys, Failure> {
        // Without the name, since somebody may have put the key itself there.
        let variable = |file| move |name: &str| std::env::var(name).map(|k| k.trim().to_string()).map_err(|_| format!("The variable that key_env in {file} names is not set."));
        let cloud = Cloud::read(home, variable("cloud.json"))?;
        let reviewers = Reviewers::beside(home, choices, variable("reviewers.json"))?;
        // Without the key it only can't search, which is no reason not to start.
        let file = home.join(misan_plugin_crew::FILE);
        // Also a link that leads nowhere is one that the user meant.
        let crew = file.symlink_metadata().is_ok().then(|| Setup::read(&file, &mut |name| std::env::var(name).map_err(|_| "a variable that key_env names is not set".into()))).transpose()?;
        let (search, key_of_search) = search::read(home, |name| std::env::var(name).ok())?.unzip();
        // Before there are other threads. The commands of the agent must not get the keys.
        let key = match &choices.key_env {
            Some(name) => {
                let key = std::env::var(name).map_err(|_| format!("The variable {name} is not set."))?;
                std::env::remove_var(name);
                // Without a line break at its end, so that it is also hidden where it stands without one.
                Some(key.trim().to_string())
            }
            None => None,
        };
        // Before those of the others are gone, since it can be the same one.
        let model = choices.model(None, key.as_deref())?;
        // Claude without a named variable reads its own ones again for each /model. Its commands don't get them anyway.
        let of_claude = |n: &str| choices.url.is_none() && choices.key_env.is_none() && ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"].iter().any(|v| n.eq_ignore_ascii_case(v));
        let others = cloud.iter().filter_map(|c| c.key_env()).chain(reviewers.iter().flat_map(|r| r.names())).chain(crew.iter().flat_map(|c| c.keys().keys().map(String::as_str))).chain(key_of_search.iter().flatten().map(String::as_str));
        others.filter(|n| !of_claude(n)).for_each(|name| std::env::remove_var(name));
        Ok(Keys { key, model, cloud, reviewers, search, crew })
    }
}

/// Tests the connection to the model, held to the switch for local models only as all else is.
fn check(home: &Path, choices: &Choices) -> Result<(), Failure> {
    let key = choices.key_env.as_ref().map(|n| std::env::var(n).map_err(|_| format!("The variable {n} is not set."))).transpose()?;
    let name = choices.model.as_deref().ok_or("Say with --model which model to check.")?;
    let service = choices.connection(name, key.as_deref()).ok_or("The check needs --api ollama.")?;
    let kept = requests::open(home)?;
    let found = Asker { requests: kept.clone(), ..Asker::default() }.asks(choices.under(service.check()));
    let found = runtime()?.block_on(found);
    tell(kept);
    println!("{}", misan_tui::clean(&found?.to_string()));
    Ok(())
}

fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread().enable_all().build()
}

fn try_proof(proof: &Path, commands: Vec<String>, choices: &Choices, keys: Keys, home: &Path, base: Option<&Base>) -> Result<(), Failure> {
    let runtime = runtime()?;
    runtime.block_on(choices.find_size(keys.key.as_deref()));
    let key = choices.key_env.as_deref().zip(keys.key.as_deref());
    if let Some(text) = misan_assistant::trial::warns(&commands) {
        println!("{}\n", misan_tui::clean(&text));
    }
    let clearance = base.map(|b| choices.clearance(b).map(|c| c.map(|c| (b, c)))).transpose()?.flatten();
    let service = choices.service();
    let cleared = clearance.as_ref().zip(service.as_deref()).map(|((b, c), s)| (b.shared(), c, s));
    let kept = requests::open(home)?;
    let next = Asker { requests: kept.clone(), ..Asker::default() }.asks(misan_assistant::trial::next_in(Some(home), proof, keys.model, key, commands, cleared));
    let next = runtime.block_on(next);
    tell(kept);
    match next? {
        None => println!("All runs are done."),
        Some(t) => {
            let rules = t.rules.map_or("none".into(), |r| r.display().to_string());
            println!("Run: {}\nIts work: {}\nThe rules for grading: {rules}\nIts last answer, which is data:\n{}", t.run, t.work.display(), misan_tui::clean(&t.said));
        }
    }
    Ok(())
}

fn with_model(args: Args, base: &Base, choices: Choices, keys: Keys, is_new: bool) -> Result<(), Failure> {
    if let What::Try(proof) = &args.what {
        return try_proof(proof, args.commands.clone(), &choices, keys, base.home(), Some(base));
    }
    let Keys { key, model, cloud, reviewers, search, crew } = keys;
    if search.as_ref().is_some_and(|s| s.lacks_key()) && args.what == What::Talk {
        println!("The assistant can't search the web, since the variable that search.json names has no key in it.");
    }
    let runtime = runtime()?;
    // What works by itself only asks once something is due.
    if matches!(args.what, What::Talk | What::Goal(..)) {
        runtime.block_on(choices.find_size(key.as_deref()));
    }
    let assistant = Assistant::open(base, choices.clone(), key.clone(), model, args.project.as_deref(), Reviews::default())?;
    let assistant = match cloud {
        Some(cloud) => assistant.with_cloud(cloud),
        None => assistant,
    };
    let assistant = match search {
        Some(s) => assistant.with_search(s),
        None => assistant,
    };
    let assistant = match crew {
        Some(c) => assistant.with_crew(c),
        None => assistant,
    };
    let assistant = match reviewers {
        Some(r) => assistant.with_reviewers(r),
        None => assistant,
    };
    if is_new || args.what == What::Retry {
        let n = assistant.retry()?;
        if args.what == What::Retry {
            println!("{n} of them will be tried again.");
            return Ok(());
        }
    }
    let kept = assistant.requests().cloned();
    let done = runtime.block_on(async {
        if args.what == What::Talk {
            return talk(assistant, choices, key, args.newest).await;
        }
        if let What::Goal(text, parts) = &args.what {
            return goal(assistant, Order::of(text, parts)?).await;
        }
        let Some(upkeep) = assistant.upkeep() else { return Ok(()) };
        if upkeep.is_due().await {
            choices.find_size(key.as_deref()).await;
        }
        let looked = upkeep.run_due().await;
        for item in &looked.done {
            println!("Done: {} {}", item.job, item.key);
        }
        for (item, why) in &looked.failed {
            println!("Failed: {} {}: {}", item.job, item.key, misan_tui::clean(why));
        }
        if looked.problems.is_empty() { Ok(()) } else { Err(looked.problems.join(" ").into()) }
    });
    // What still waits for a database that doesn't answer is not waited for much longer than for the last step of a conversation.
    runtime.shutdown_timeout(ENDS);
    tell(kept);
    done
}

/// Says what went wrong with keeping requests to models, once all is written.
fn tell(kept: Option<Requests>) {
    if let Some(what) = kept.and_then(|k| k.trouble()) {
        eprintln!("{}", misan_tui::clean(&what));
    }
}

/// Minutes east of UTC.
fn offset() -> i32 {
    jiff::ZonedDateTime::now().offset().seconds() / 60
}

fn main() -> ExitCode {
    let done = start();
    // Before anything is printed, which fails if the terminal is gone.
    misan_assistant::let_go();
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}", misan_tui::clean(&e.to_string()));
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn given(all: &[&str], before: Choices) -> Result<(Args, PathBuf, Choices), Failure> {
        let (args, home, changes) = read(&all.iter().map(|a| a.to_string()).collect::<Vec<_>>())?;
        let chosen = choose(&before, &changes, |_| Ok(vec![]))?;
        Ok((args, home, chosen))
    }

    /// Without --url too, it is another service.
    #[test]
    fn the_key_of_claude_does_not_go_to_ollama() {
        let claude = Choices { key_env: Some("CLAUDE".into()), model: Some("m".into()), passed: true, ..Choices::default() };
        let (_, _, c) = given(&["--api", "ollama"], claude).unwrap();
        assert_eq!((c.url.as_deref(), c.key_env, c.passed), (Some(OLLAMA), None, false));
        let (_, _, c) = given(&["--api", "ollama", "--key-env", "MINE"], Choices::default()).unwrap();
        assert_eq!((c.api, c.key_env.as_deref()), (Some(Kind::Ollama), Some("MINE")));
        let e = given(&["--database=postgresql://ann:zebra@localhost/x"], Choices::default()).unwrap_err().to_string();
        assert!(e.contains("--database") && !e.contains("zebra"), "{e}");
    }

    #[test]
    fn choices_are_kept_and_trust_is_not_passed_on_to_another_model() {
        let (_, _, c) = given(&["--model", "a", "--url", "http://x", "--trust-reviews", "--off", "skills"], Choices::default()).unwrap();
        assert!(c.passed && c.off == [Part::Skills]);
        let (args, _, same) = given(&["upkeep", "--due", "--home", "h"], c.clone()).unwrap();
        assert!(args.what == What::Due && same == c);
        let (_, _, other) = given(&["--model", "b", "--on", "skills"], c).unwrap();
        assert!(!other.passed && other.off.is_empty() && other.url.as_deref() == Some("http://x"));
    }

    #[tokio::test]
    async fn the_window_shows_what_was_learned_and_takes_it_back() {
        use misan_plugin_growth::learned::{By, Learned, Why, SELF};
        let home = tempfile::tempdir().unwrap();
        let base = Base::at(home.path(), misan_database::testing::place(&home.path().join("sessions"))).unwrap();
        let c = Choices { url: Some("http://127.0.0.1:1/v1".into()), model: Some("m".into()), ..Choices::default() };
        let window = |c: &Choices| Window(Assistant::open(&base, c.clone(), None, c.model(None, None).unwrap(), None, Reviews::default()).unwrap(), c.clone(), None, None);
        let w = window(&c);
        assert_eq!(w.commands().iter().map(|c| c.name).collect::<Vec<_>>(), ["tools", "mcp", "traffic", "learned", "undo-learned", "decisions"]);
        assert_eq!(w.command("learned", "").await.unwrap(), "It has learned nothing yet.");
        let learned = Learned::new(&home.path().join("agents/assistant"), 0);
        let why = Why { by: By::Review, reason: "You like it.".into(), evidence: String::new(), session: "s".into(), others: false, batch: None, draft: None };
        let id = learned.change(vec![(SELF.into(), Some("I joke.\n".into()))], &why).unwrap()[0].id;
        let shown = w.command("learned", "").await.unwrap();
        assert!(shown.contains("You like it.") && shown.contains(&format!("{id}  ")), "{shown}");
        assert!(w.command("undo-learned", "").await.unwrap_err().contains("NUMBER"));
        w.command("undo-learned", &id.to_string()).await.unwrap();
        assert_eq!(learned.read(SELF), None);
        // With nothing that it could learn, there is no command for it. The same goes for tools.
        let names = |off| window(&Choices { off, ..c.clone() }).commands().iter().map(|c| c.name).collect::<Vec<_>>();
        assert_eq!(names(vec![Part::Character, Part::Skills, Part::Tools]), ["traffic", "decisions"]);
        assert_eq!(names(vec![Part::Character, Part::Skills]), ["tools", "mcp", "traffic", "decisions"]);
        assert_eq!(names(vec![Part::Tools]), ["traffic", "learned", "undo-learned", "decisions"]);
    }

    /// 6.2 in this program. The files go where the user is.
    #[tokio::test]
    async fn the_window_shows_and_exports_who_decided() {
        let home = tempfile::tempdir().unwrap();
        let base = Base::at(home.path(), misan_database::testing::place(&home.path().join("sessions"))).unwrap();
        let project = home.path().join("project");
        std::fs::create_dir(&project).unwrap();
        misan_testkit::decided_by_all(base.store(), &project).await;
        let c = Choices { url: Some("http://127.0.0.1:1/v1".into()), model: Some("m".into()), ..Choices::default() };
        let w = Window(Assistant::open(&base, c.clone(), None, c.model(None, None).unwrap(), None, Reviews::default()).unwrap(), c.clone(), None, None);
        assert!(w.commands().iter().any(|c| c.name == "decisions"));
        let shown = w.command("decisions", "").await.unwrap();
        for (by, line) in [("person", "by person: Bash echo by-person"), ("rule", "by rule (only reads, or stays in the harness): Read"), ("model", "by model (judge-1): Bash echo by-model"), ("time", "by time limit (user): Bash echo by-time")] {
            assert!(shown.contains(line), "{shown}");
            let one = w.command("decisions", &format!("by:{by}")).await.unwrap();
            assert!(one.contains(line) && one.lines().count() == 2, "{one}");
        }
        let file = home.path().join("who.csv");
        assert!(w.command("decisions", &format!("export {}", file.display())).await.unwrap().starts_with("4 decisions are in "));
        let table = std::fs::read_to_string(&file).unwrap();
        assert!(["person", "rule", "model", "time limit"].iter().all(|by| table.contains(&format!(",\"{by}\","))), "{table}");
        assert!(w.command("decisions", &format!("export {}", file.display())).await.unwrap_err().contains("can't be written"));
    }

    #[test]
    fn a_goal_is_read_with_its_parts_in_their_order() {
        let read = |all: &[&str]| given(all, Choices::default()).map(|(a, _, _)| a.what).map_err(|e| e.to_string());
        let What::Goal(text, parts) = read(&["goal", "set", "Make it", "--criterion", "It is fast", "--check", "--weird", "--look", "--home", "h"]).unwrap() else { panic!() };
        assert_eq!(text, "set Make it");
        assert_eq!(parts.iter().map(|(a, b)| format!("{a}={b}")).collect::<Vec<_>>(), ["criterion=It is fast", "check=--weird", "look="]);
        assert!(read(&["--rounds", "5"]).is_err() && read(&["goal", "--check"]).is_err() && read(&["--home", "h", "goal"]).is_err());
    }

    #[test]
    fn what_can_not_be_meant_is_refused_and_not_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "a").unwrap();
        for (all, says) in [
            (vec!["--model", "--continue"], "--model needs a value"),
            (vec!["--url", "not a url"], "no address"),
            (vec!["--url", "ftp://127.0.0.1/x"], "no address"),
            (vec!["--url", "http:///v1"], "no address"),
            (vec!["--home", "h", "report"], "before all options"),
            (vec!["--project", file.to_str().unwrap()], "is a file"),
        ] {
            let error = given(&all, Choices::default()).unwrap_err().to_string();
            assert!(error.contains(says), "{all:?}: {error}");
        }
    }

    #[test]
    fn the_limit_of_the_month_is_remembered_whatever_the_model() {
        let (_, _, c) = given(&["--model", "a", "--price", "1,2", "--dollars-a-month", "20"], Choices::default()).unwrap();
        let (_, _, c) = given(&["--model", "b"], c).unwrap();
        assert!(c.dollars_a_month == Some(20) && c.price.is_none());
        assert!(given(&["--dollars-a-month", "2.5"], c).unwrap_err().to_string().contains("a whole number"));
    }

    #[test]
    fn a_key_goes_to_no_other_service_and_consent_can_be_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("notes");
        std::fs::create_dir(&folder).unwrap();
        let name = folder.to_str().unwrap();
        let (_, _, c) = given(&["--url", "https://a/v1", "--key-env", "A_KEY", "--clear", name, "--trust-reviews"], Choices::default()).unwrap();
        assert!(c.key_env.as_deref() == Some("A_KEY") && c.cleared.len() == 1);
        assert_eq!(given(&["--url", "https://b/v1"], c.clone()).unwrap().2.key_env, None);
        let claude = given(&["--claude"], c.clone()).unwrap().2;
        assert!(claude.url.is_none() && claude.key_env.is_none() && !claude.passed && claude.cleared.is_empty());
        assert_eq!(given(&["--claude", "--clear", name], c.clone()).unwrap().2.cleared.len(), 1);
        assert_eq!(given(&["--model", "x"], c.clone()).unwrap().2.key_env.as_deref(), Some("A_KEY"));
        assert!(!given(&["--distrust-reviews"], c.clone()).unwrap().2.passed);
        assert!(given(&["--unclear", name], c.clone()).unwrap().2.cleared.is_empty());
        std::fs::remove_dir(&folder).unwrap();
        assert!(given(&["--unclear", name], c).unwrap().2.cleared.is_empty(), "also once it is gone");
    }

    /// A size that was found must not look like one that the user gave, since the next model may hold less.
    #[tokio::test]
    async fn what_the_service_says_of_its_model_is_used_and_not_remembered() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", l.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let _ = s.read(&mut [0; 4096]).await.unwrap();
            s.write_all(b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n{\"data\":[{\"id\":\"a\",\"meta\":{\"n_ctx\":8192}}]}").await.unwrap();
        });
        let (_, _, c) = given(&["--model", "a", "--url", &url], Choices::default()).unwrap();
        let before = c.model(None, None).unwrap();
        assert_eq!(before.window(), None);
        c.find_size(None).await;
        // Also for a model that was made before.
        assert_eq!((before.window(), c.model(None, None).unwrap().window()), (Some(8192), Some(8192)));
        let home = tempfile::tempdir().unwrap();
        c.save(home.path()).unwrap();
        let again = Choices::read(home.path()).unwrap();
        assert_eq!((again.window, again.model(None, None).unwrap().window()), (None, None));
    }

    #[test]
    fn the_figures_are_shown_by_a_word_of_their_own() {
        assert!(given(&["stats", "--home", "h"], Choices::default()).unwrap().0.what == What::Stats);
        assert!(given(&["--home", "h", "stats"], Choices::default()).is_err());
    }

    #[test]
    fn the_figures_hold_what_went_over_conversations_later_too() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(stats(home.path()).unwrap(), "There are no replies in the record.");
        let line = |folder: &str, model: &str| {
            let folder = home.path().join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            let line = format!(r#"{{"at":1,"kind":"reply","model":"{model}","text":"","calls":0,"stop":"Done","refused":false,"input":10,"cached":5,"output":1,"first_ms":null,"took_ms":1,"about":"talk","attempt":1}}"#);
            std::fs::write(folder.join("a.jsonl"), line + "\n").unwrap();
        };
        line("record", "one");
        assert!(!stats(home.path()).unwrap().contains("Reviews"));
        line("record/review", "two");
        let all = stats(home.path()).unwrap();
        let (talk, later) = all.split_once("\n\nReviews and tidying up:\n").unwrap();
        assert!(talk.starts_with("one\n  talk: 1 reply") && later.starts_with("two\n  talk: 1 reply"), "{all}");
    }

    #[test]
    fn what_one_service_may_see_stays_with_it_whatever_else_is_said() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("notes");
        std::fs::create_dir(&folder).unwrap();
        let (home, name) = (dir.path().join("home"), folder.to_str().unwrap());
        let base = Base::at(&home, misan_database::testing::place(&home.join("sessions"))).unwrap();
        let start = |more: &[&str]| {
            let all: Vec<_> = more.iter().chain(&["--home", home.to_str().unwrap()]).map(|a| a.to_string()).collect();
            let (_, _, changes) = read(&all).map_err(|e| e.to_string())?;
            let c = remember(&base, &changes).map_err(|e| e.to_string())?;
            Ok::<_, String>(c.cleared.len())
        };
        let other = "https://other.example/v1";
        assert_eq!(start(&["--clear", name]), Ok(1));
        // Naming the folder for something else is no yes.
        assert_eq!(start(&["--url", other, "--folder", name]), Ok(0));
        assert_eq!(start(&["--clear", name]), Ok(1));
        // It is taken back from the service that is chosen, wherever that stands.
        assert_eq!(start(&["--unclear", name, "--claude"]), Ok(0));
        assert_eq!(start(&["--url", other]), Ok(1));
        assert_eq!(start(&["--claude"]), Ok(0));
        // A model here belongs to no service, so it says how to do it.
        assert!(start(&["--url", "http://localhost:1/v1", "--unclear", name]).unwrap_err().contains("unclear SERVICE DIR"));
    }

    #[test]
    fn a_folder_that_was_not_cleared_itself_is_not_taken_back_in_silence() {
        let dir = tempfile::tempdir().unwrap();
        let (all, part) = (dir.path().join("code"), dir.path().join("code/secret"));
        std::fs::create_dir_all(&part).unwrap();
        let (_, _, c) = given(&["--clear", all.to_str().unwrap()], Choices::default()).unwrap();
        let no = given(&["--unclear", part.to_str().unwrap()], c.clone()).unwrap_err().to_string();
        assert!(no.contains("as part of"), "{no}");
        let again = given(&["--unclear", all.to_str().unwrap(), "--clear", all.to_str().unwrap()], c.clone()).unwrap();
        assert_eq!(again.2.cleared.len(), 1);
        // Also if it was cleared on its own besides.
        let (_, _, both) = given(&["--clear", part.to_str().unwrap()], c.clone()).unwrap();
        assert!(both.cleared.len() == 2 && given(&["--unclear", part.to_str().unwrap()], both.clone()).is_err());
        assert!(given(&["--unclear", part.to_str().unwrap(), "--unclear", all.to_str().unwrap()], both).unwrap().2.cleared.is_empty());
        assert!(given(&["--unclear", dir.path().join("typo").to_str().unwrap()], c).unwrap_err().to_string().contains("is not cleared"));
    }

    #[test]
    fn folders_and_key_files_can_be_given_and_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        let name = dir.path().to_str().unwrap();
        let (_, _, c) = given(&["--folder", name, "--key-file", name], Choices::default()).unwrap();
        assert!(c.working.len() == 1 && c.key_files.len() == 1);
        let (_, _, c) = given(&["--unfolder", name, "--no-key-files"], c).unwrap();
        assert!(c.working.is_empty() && c.key_files.is_empty());
    }

    #[test]
    fn local_models_only_is_remembered_until_the_user_lifts_it() {
        let (_, _, c) = given(&["--local-only", "on"], Choices::default()).unwrap();
        let home = tempfile::tempdir().unwrap();
        c.save(home.path()).unwrap();
        let c = Choices::read(home.path()).unwrap();
        assert_eq!(c.local_only().map(|l| l.also()), Some(vec![]));
        // Nothing that is said about other things changes it.
        let (_, _, c) = given(&["--model", "b", "--url", "https://x.example"], c).unwrap();
        assert!(c.local_only().is_some());
        let (_, _, c) = given(&["--local-only", "box:80"], c).unwrap();
        assert_eq!(c.local_only().unwrap().also(), ["box:80"]);
        // Lifted is not the same as never said, since saved conversations have it too.
        let (_, _, c) = given(&["--local-only", "off"], c).unwrap();
        assert!(c.local_only().is_none() && c.reach == Some(Reach::Anywhere));
        assert!(given(&["--local-only", "http://box"], c).is_err());
        // A file with a list that can't be read does not start, rather than start without it.
        std::fs::write(home.path().join("choices.json"), r#"{"reach":{"local_only":["*"]}}"#).unwrap();
        assert!(Choices::read(home.path()).is_err());
    }

    #[test]
    fn a_handover_is_off_until_the_user_turns_it_on() {
        assert_eq!(Choices::default().handover, None);
        let program = std::env::current_exe().unwrap();
        let (_, _, c) = given(&["--handover", program.to_str().unwrap()], Choices::default()).unwrap();
        assert_eq!(c.handover, Some(program));
        assert_eq!(given(&["--handover", "off"], c).unwrap().2.handover, None);
        assert!(given(&["--handover", "no/such/program"], Choices::default()).is_err());
    }

    #[test]
    fn options_that_make_no_sense_are_told() {
        for bad in [&["--modle"][..], &["--model"], &["--off", "guard"], &["upkeep"], &["upkeep", "--hourly"], &["--window", "x"]] {
            assert!(given(bad, Choices::default()).is_err(), "{bad:?}");
        }
        assert_eq!(given(&["upkeep", "--hourly", "off"], Choices::default()).unwrap().0.what, What::Hourly(false));
    }
}
