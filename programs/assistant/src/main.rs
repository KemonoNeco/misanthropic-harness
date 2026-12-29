//! `misan-assistant`: the assistant in the terminal, and the work that it does by itself while the window is closed.

use futures::future::BoxFuture;
use misan_assistant::bounds::Reviewers;
use misan_assistant::cloud::{self, Cloud};
use misan_assistant::{requests, search, Assistant, Choices, Part};
use misan_harness::model::http::{Api, Http};
use misan_harness::model::{Asker, Model};
use misan_harness::record::Summary;
use misan_harness::requests::Requests;
use misan_harness::session::Config;
use misan_harness::store::Which;
use misan_plugin_clearance::Clearance;
use misan_plugin_growth::Reviews;
use misan_plugin_habits::Habits;
use misan_plugin_outcomes::{log::Log, report::Report};
use misan_tui::{Beside, Program};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

const HELP: &str = "\
misan-assistant [options]          talk with your assistant
misan-assistant upkeep --due       go over what is due, and end
misan-assistant upkeep --retry     try again what failed too often
misan-assistant upkeep --hourly on|off
                                   let Windows do that once an hour while the assistant is closed
misan-assistant report             how the models did so far
misan-assistant stats              how fast the models were, how much came from their cache, the tokens of each role, and how often
                                   each tool ran and failed
misan-assistant requests           whether each request to a model is kept as it went out, with the reply, for you to look at. on DAYS
                                   turns that on for so many days (default: 7), and off turns it off, both from the next
                                   start. Keys are left out, but all else is in there. It is off at first
misan-assistant costs              what the model at a service cost this month that the assistant can send tasks to. It is set in
                                   cloud.json in its home: see programs/assistant/src/cloud.rs. In the same way, search.json sets a
                                   service to search the web with: see programs/assistant/src/search.rs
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
  --claude          Claude again, after another service
  --key-env NAME    the environment variable that holds the key for the service. Another --url forgets it
  --window TOKENS   how much the model can hold (default: what the service says, which llama.cpp does)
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
                    with undo), tasks (long ones that it works on by itself) or initiative (looking for something useful
                    to do by itself, only with a model on this computer)
  --quiet FROM-TO   the hours in which it does not work by itself on those, such as 23-8, which is the default
  --on PART         the same back on
  --handover on|off|PATH
                    lets it hand a coding task to Claude Code, with Sonnet or Opus and your own login there. You see
                    the text and are asked each time. PATH is the claude program, if it is not where its installer
                    puts it. Off at first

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
    Costs,
    /// To turn it on for so many days, or off. Nothing only shows it.
    Requests(Option<Option<u16>>),
    /// The service, a folder for it, and whether it may see that.
    Clear(Option<(String, PathBuf, bool)>),
    /// The one to forget, or nothing to see them all.
    Rules(Option<String>),
    Try(PathBuf),
    Finish(PathBuf),
}

#[derive(Debug, Default)]
struct Args {
    what: What,
    home: Option<PathBuf>,
    project: Option<PathBuf>,
    newest: bool,
    help: bool,
    /// What the agent of a proof can run.
    commands: Vec<String>,
}

/// Reads the options. Those that are remembered go into `choices` at the end, which the home has to give first.
fn read(all: &[String], choices: impl FnOnce(&Path) -> std::io::Result<Choices>) -> Result<(Args, PathBuf, Choices), Failure> {
    let mut args = Args::default();
    let mut remembered: Vec<Box<dyn FnOnce(&mut Choices)>> = vec![];
    // In their order. They are about the service that is chosen in the end.
    let mut clearing: Vec<(PathBuf, Option<PathBuf>)> = vec![];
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
        Some("rules") => {
            from.next();
            args.what = What::Rules(match from.next_if(|w| w == "forget") {
                Some(_) => Some(from.next_if(|r| !r.starts_with('-')).ok_or("After rules forget comes the rule, in quotes.")?),
                None => None,
            });
        }
        Some("requests") => {
            from.next();
            args.what = What::Requests(match from.next_if(|w| !w.starts_with('-')).as_deref() {
                None => None,
                Some("off") => Some(None),
                Some("on") => Some(Some(match from.next_if(|w| !w.starts_with('-')) {
                    Some(days) => misan_tui::requests::days(&days)?,
                    None => requests::DAYS,
                })),
                Some(_) => return Err("After requests comes on, with a number of days, or off.".into()),
            });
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
        // An option in the place of a value means that the value was forgotten.
        let mut value = || from.next_if(|v| !v.starts_with("--")).ok_or(format!("{name} needs a value."));
        let part = |name: String| {
            Part::ALL.iter().find(|(n, _)| *n == name).map(|(_, p)| *p).ok_or(format!("There is no part {name} to switch."))
        };
        match name.as_str() {
            "--model" => { let v = value()?; remembered.push(Box::new(|c| c.model = Some(v))) }
            "--url" => { let v = address(value()?)?; remembered.push(Box::new(|c| c.url = Some(v))) }
            "--claude" => remembered.push(Box::new(|c| c.url = None)),
            "--key-env" => { let v = value()?; remembered.push(Box::new(|c| c.key_env = Some(v))) }
            "--window" => {
                let v = value()?.parse().map_err(|_| "--window needs a number of tokens.")?;
                remembered.push(Box::new(move |c| c.window = Some(v)));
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
                remembered.push(Box::new(|c| if !c.working.contains(&v) { c.working.push(v) }));
            }
            "--unfolder" => {
                let v = std::path::absolute(value()?)?;
                let whole = std::fs::canonicalize(&v).unwrap_or_else(|_| v.clone());
                remembered.push(Box::new(move |c| c.working.retain(|f| *f != whole && !is_same(f, &v))));
            }
            "--key-file" => { let v = std::path::absolute(value()?)?; remembered.push(Box::new(|c| if !c.key_files.contains(&v) { c.key_files.push(v) })) }
            "--no-key-files" => remembered.push(Box::new(|c| c.key_files.clear())),
            "--distrust-reviews" => remembered.push(Box::new(|c| c.passed = false)),
            "--trust-reviews" => remembered.push(Box::new(|c| c.passed = true)),
            "--off" => { let p = part(value()?)?; remembered.push(Box::new(move |c| if !c.off.contains(&p) { c.off.push(p) })) }
            "--quiet" => {
                let text = value()?;
                let hour = |t: &str| t.trim().parse().ok().filter(|h: &u8| *h < 24);
                let hours = text.split_once('-').and_then(|(a, b)| Some((hour(a)?, hour(b)?)));
                let hours = hours.ok_or(format!("--quiet needs two hours such as 23-8, not {text:?}."))?;
                remembered.push(Box::new(move |c| c.quiet = Some(hours)));
            }
            "--on" => { let p = part(value()?)?; remembered.push(Box::new(move |c| c.off.retain(|o| *o != p))) }
            "--handover" => {
                let claude = match value()?.as_str() {
                    "off" => None,
                    "on" => Some(misan_plugin_handover::find().ok_or("Claude Code was not found. Install it, or say where it is with --handover PATH.")?),
                    path => Some(std::path::absolute(path)?).filter(|p| p.is_file()).map(Some).ok_or(format!("There is no program at {path}."))?,
                };
                remembered.push(Box::new(|c| c.handover = claude));
            }
            "--home" => args.home = Some(value()?.into()),
            "--project" => {
                let folder = PathBuf::from(value()?);
                if folder.exists() && !folder.is_dir() {
                    return Err(format!("{} is a file. --project needs a folder.", folder.display()).into());
                }
                args.project = Some(folder);
            }
            "--command" => args.commands.push(value()?),
            "--continue" => args.newest = true,
            "-h" | "--help" => args.help = true,
            "upkeep" | "try" | "finish" | "report" | "stats" | "costs" | "requests" | "clear" | "unclear" | "rules" => {
                return Err(format!("{name} has to stand before all options, as in: misan-assistant {name} --home DIR").into());
            }
            _ => return Err(format!("There is no option {name}. --help shows them all.").into()),
        }
    }
    let home = match &args.home {
        Some(h) => std::path::absolute(h)?,
        None => std::env::home_dir().ok_or("Say with --home where the assistant should keep everything.")?.join(".misan-assistant"),
    };
    let mut chosen = if args.help { Choices::default() } else { choices(&home)? };
    let before = chosen.clone();
    remembered.into_iter().for_each(|set| set(&mut chosen));
    // What one service may see is not for another.
    if chosen.service() != before.service() {
        chosen.cleared = chosen.cleared_before(&home)?;
    }
    let had = chosen.cleared.clone();
    for (whole, given) in &clearing {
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
    // A model that was trusted is not the one that comes after it.
    if (&chosen.model, &chosen.url) != (&before.model, &before.url) && !all.iter().any(|a| a == "--trust-reviews") {
        chosen.passed = false;
    }
    // The key of one service is not for another.
    if chosen.url != before.url && !all.iter().any(|a| a == "--key-env") {
        chosen.key_env = None;
    }
    Ok((args, home, chosen))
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
struct Window(Assistant, Choices, Option<String>);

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
        self.0.beside()
    }
    fn commands(&self) -> &'static [misan_tui::Command] {
        const OWN: &[misan_tui::Command] = &[
            misan_tui::Command::new("learned", "", "what the assistant learned lately"),
            misan_tui::Command::new("undo-learned", "number", "take back something that it learned"),
        ];
        if self.0.grows() { OWN } else { &[] }
    }
    fn command(&self, name: &str, rest: &str) -> BoxFuture<'_, Result<String, String>> {
        let (assistant, name, rest) = (self.0.clone(), name.to_string(), rest.to_string());
        Box::pin(async move {
            // A review may hold the lock on the files.
            let work = move || if name == "learned" { Ok(assistant.learned()) } else { assistant.undo_learned(&rest) };
            tokio::task::spawn_blocking(work).await.unwrap_or_else(|_| Err("It stopped unexpectedly.".into()))
        })
    }
    fn models(&self) -> BoxFuture<'_, Result<Vec<String>, String>> {
        Box::pin(async {
            let Some(url) = &self.1.url else { return Ok(self.1.model.iter().cloned().collect()) };
            let service = Http::new(Api::ChatCompletions, url, "");
            let service = if let Some(key) = &self.2 { service.key(key) } else { service };
            self.1.sizes.models(&service).await.map_err(|e| e.to_string())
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

/// Has the user clear what a conversation with a model elsewhere needs. They can also do without what was learned.
fn cleared(assistant: Assistant, resume: Option<&str>) -> Result<Assistant, Failure> {
    let (own, learned) = assistant.missing(resume)?;
    let service = assistant.service().unwrap_or_default();
    let list = |all: &[PathBuf]| all.iter().map(|p| misan_harness::settings::display(p)).collect::<Vec<_>>().join("\n  ");
    if let Some(own) = own {
        if !agrees(&format!("May {service} see what is in this folder, now and later?\n  {}\n", list(std::slice::from_ref(&own)))) {
            return Err(format!("Nothing was sent. This lets {service} see what is in there: misan-assistant clear {service} \"{}\"", list(&[own])).into());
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
        folders.iter().for_each(|f| println!("  misan-assistant clear {service} \"{}\"", misan_harness::settings::display(f)));
    }
    let upkeep = assistant.upkeep().cloned();
    let works = tokio::spawn(async move {
        if let Some(u) = upkeep {
            u.keep_up().await;
        }
    });
    let closed = misan_tui::run_with(config, Arc::new(Window(assistant, choices, key))).await;
    works.abort();
    closed?;
    Ok(())
}

fn start() -> Result<(), Failure> {
    let all: Vec<_> = std::env::args().skip(1).collect();
    let (args, home, choices) = read(&all, Choices::read)?;
    if args.help {
        println!("{HELP}");
        return Ok(());
    }
    let before = Choices::read(&home)?;
    // Else each later start would fail for it, too.
    if let Some(name) = choices.key_env.as_ref().filter(|n| before.key_env.as_ref() != Some(n) && std::env::var_os(n).is_none()) {
        return Err(format!("The variable {name} is not set, so nothing was remembered.").into());
    }
    choices.save(&home)?;
    let is_new = (&before.model, &before.url, &before.key_env) != (&choices.model, &choices.url, &choices.key_env);
    if before.is_local() && !choices.is_local() {
        println!("The new model is not on this computer. Its service sees a folder, and what was learned there, only once you clear it.");
    }
    match args.what {
        What::Hourly(on) => {
            let task = misan_assistant::hourly(&std::env::current_exe()?, &home)?;
            if on { task.turn_on()? } else { task.turn_off()? }
            println!("{}", if on { "Windows now starts it once an hour." } else { "Windows does not start it any more." });
            return Ok(());
        }
        What::Report => {
            let store = misan_harness::store::Store::open(&home.join("sessions"))?;
            let report = Report::read(&Log::open(&home.join("outcomes"))?, Some(&store), Some(&home.join("record")))?;
            println!("{}", misan_tui::clean(&report.to_string()));
            return Ok(());
        }
        What::Stats => {
            let folder = home.join("record");
            let figures = if folder.is_dir() { Summary::read(&folder)? } else { Summary::default() };
            println!("{}", misan_tui::clean(&figures.to_string()));
            return Ok(());
        }
        What::Requests(to) => {
            if let Some(days) = to {
                requests::set(&home, days)?;
            }
            println!("{}", misan_tui::clean(&requests::status(&home)?));
            return Ok(());
        }
        What::Finish(proof) => {
            println!("{}", misan_tui::clean(&misan_assistant::trial::finish(&home, &proof)?));
            return Ok(());
        }
        _ => {}
    }
    match &args.what {
        What::Costs => {
            println!("{}", misan_tui::clean(&cloud::costs(&home, offset())?));
            return Ok(());
        }
        What::Rules(forget) => {
            let habits = Habits::open(&home.join("habits"))?;
            if let Some(rule) = forget {
                if !habits.forget(rule)? {
                    return Err(format!("There is no rule {rule}. misan-assistant rules shows them all.").into());
                }
            }
            let all = habits.rules()?;
            println!("{}", if all.is_empty() { "You agreed to no rules.".into() } else { misan_tui::clean(&all.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("\n")) });
            return Ok(());
        }
        What::Clear(which) => {
            let clearance = Clearance::open(&home.join("clearance"), std::slice::from_ref(&home))?;
            match which {
                Some((service, folder, true)) => clearance.allow(service, folder)?,
                Some((service, folder, false)) => {
                    if !clearance.take_back(service, folder)? {
                        return Err(format!("{} is not cleared for {service} by itself.", folder.display()).into());
                    }
                    // Else the next start would clear it again.
                    if choices.service().as_ref() == Some(service) {
                        let mut left = choices.clone();
                        left.cleared = left.cleared_before(&home)?;
                        left.save(&home)?;
                    }
                }
                _ => {}
            }
            for (service, folders) in clearance.cleared()?.into_iter().filter(|(_, all)| !all.is_empty()) {
                println!("{service} may see:");
                folders.iter().for_each(|f| println!("  {}", misan_harness::settings::display(f)));
            }
            return Ok(());
        }
        _ => {}
    }
    // Without the name, since somebody may have put the key itself there.
    let variable = |file| move |name: &str| std::env::var(name).map_err(|_| format!("The variable that key_env in {file} names is not set."));
    let cloud = Cloud::read(&home, variable("cloud.json"))?;
    let reviewers = Reviewers::read(&home, variable("reviewers.json"))?;
    // Without the key it only can't search, which is no reason not to start.
    let (search, key_of_search) = search::read(&home, |name| std::env::var(name).ok())?.unzip();
    if search.as_ref().is_some_and(|s| s.lacks_key()) && args.what == What::Talk {
        println!("The assistant can't search the web, since the variable that search.json names has no key in it.");
    }
    // Before there are other threads. The commands of the agent must not get the keys.
    let key = match &choices.key_env {
        Some(name) => {
            let key = std::env::var(name).map_err(|_| format!("The variable {name} is not set."))?;
            std::env::remove_var(name);
            Some(key)
        }
        None => None,
    };
    // Before those of the others are gone, since it can be the same one.
    let model = choices.model(None, key.as_deref())?;
    // Claude without a named variable reads its own ones again for each /model. Its commands don't get them anyway.
    let of_claude = |n: &str| choices.url.is_none() && choices.key_env.is_none() && ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"].iter().any(|v| n.eq_ignore_ascii_case(v));
    let others = cloud.iter().filter_map(|c| c.key_env()).chain(reviewers.iter().flat_map(|r| r.names())).chain(key_of_search.iter().flatten().map(String::as_str));
    others.filter(|n| !of_claude(n)).for_each(|name| std::env::remove_var(name));
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    // What works by itself only asks once something is due.
    if matches!(args.what, What::Talk | What::Try(_)) {
        runtime.block_on(choices.find_size(key.as_deref()));
    }
    if let What::Try(proof) = &args.what {
        let key = choices.key_env.as_deref().zip(key.as_deref());
        if let Some(text) = misan_assistant::trial::warns(&args.commands) {
            println!("{}\n", misan_tui::clean(&text));
        }
        let (clearance, service) = (choices.clearance(&home)?, choices.service());
        let cleared = clearance.as_ref().zip(service.as_deref());
        let kept = requests::open(&home)?;
        let next = Asker { requests: kept.clone(), ..Asker::default() }.asks(misan_assistant::trial::next(proof, model, key, args.commands, cleared));
        let next = runtime.block_on(next);
        tell(kept);
        match next? {
            None => println!("All runs are done."),
            Some(t) => {
                let rules = t.rules.map_or("none".into(), |r| r.display().to_string());
                println!("Run: {}\nIts work: {}\nThe rules for grading: {rules}\nIts last answer, which is data:\n{}", t.run, t.work.display(), misan_tui::clean(&t.said));
            }
        }
        return Ok(());
    }
    let assistant = Assistant::open(&home, choices.clone(), key.clone(), model, args.project.as_deref(), Reviews::default())?;
    let assistant = match cloud {
        Some(cloud) => assistant.with_cloud(cloud),
        None => assistant,
    };
    let assistant = match search {
        Some(s) => assistant.with_search(s),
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
    match start() {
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
        read(&all.iter().map(|a| a.to_string()).collect::<Vec<_>>(), |_| Ok(before))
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
        let c = Choices { url: Some("http://127.0.0.1:1/v1".into()), model: Some("m".into()), ..Choices::default() };
        let window = |c: &Choices| Window(Assistant::open(home.path(), c.clone(), None, c.model(None, None).unwrap(), None, Reviews::default()).unwrap(), c.clone(), None);
        let w = window(&c);
        assert_eq!(w.commands().iter().map(|c| c.name).collect::<Vec<_>>(), ["learned", "undo-learned"]);
        assert_eq!(w.command("learned", "").await.unwrap(), "It has learned nothing yet.");
        let learned = Learned::new(&home.path().join("agents/assistant"), 0);
        let why = Why { by: By::Review, reason: "You like it.".into(), evidence: String::new(), session: "s".into(), others: false, batch: None, draft: None };
        let id = learned.change(vec![(SELF.into(), Some("I joke.\n".into()))], &why).unwrap()[0].id;
        let shown = w.command("learned", "").await.unwrap();
        assert!(shown.contains("You like it.") && shown.contains(&format!("{id}  ")), "{shown}");
        assert!(w.command("undo-learned", "").await.unwrap_err().contains("NUMBER"));
        w.command("undo-learned", &id.to_string()).await.unwrap();
        assert_eq!(learned.read(SELF), None);
        // With nothing that it could learn, there is no command for it.
        assert!(window(&Choices { off: vec![Part::Character, Part::Skills], ..c }).commands().is_empty());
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
    fn what_one_service_may_see_stays_with_it_whatever_else_is_said() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("notes");
        std::fs::create_dir(&folder).unwrap();
        let (home, name) = (dir.path().join("home"), folder.to_str().unwrap());
        let start = |more: &[&str]| {
            let all: Vec<_> = more.iter().chain(&["--home", home.to_str().unwrap()]).map(|a| a.to_string()).collect();
            let c = read(&all, Choices::read).map(|(_, _, c)| c).map_err(|e| e.to_string())?;
            c.save(&home).unwrap();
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
