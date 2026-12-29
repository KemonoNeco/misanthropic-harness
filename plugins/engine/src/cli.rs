//! The commands of `misan-engine`.

use crate::bench::{self, Finding};
use crate::engine::{Bench, Tuned};
use crate::home::{self, Home, Own};
use crate::lab::{command, RealLab, Target, BUSY};
use crate::servers::{settings_of, Options, Server};
use crate::tune::{Effort, Outcome, Recheck};
use misan_harness::settings::display;
use std::path::PathBuf;
use tokio::sync::watch;

pub const HELP: &str = "\
misan-engine: the settings of the model server on this computer

  setup --program PATH --model FILE [--server NAME] [--port N]
                       makes server.json, where your settings stand
  plan                 shows which settings it would choose, and why. Starts nothing
  apply plan           sets them, once the server answered with them
  bench                measures the settings as they are
  compare A.json B.json
                       compares two results of bench
  tune [--thorough] [--also OPTION]...
                       looks for faster settings, for at most 20 minutes, or 2 hours if thorough. Changes nothing.
                       --also tries one that can change answers
  apply tune           sets what the last tune found
  recheck              measures whether what was applied is still as fast
  undo                 puts back server.json from before the last apply
  start                starts the server with your settings
  settings             lists all settings that it knows
  help                 shows this

  --home FOLDER        where all this is kept. Default: ~/.misan/engine";

/// Asks the user something. Only a yes counts.
pub type Agrees<'a> = dyn FnMut(&str) -> bool + Send + 'a;

struct Args {
    home: Option<PathBuf>,
    words: Vec<String>,
    also: Vec<String>,
    thorough: bool,
    program: Option<PathBuf>,
    model: Option<PathBuf>,
    server: Option<String>,
    port: Option<u16>,
}

fn parsed(args: &[String]) -> Result<Args, String> {
    let mut a = Args { home: None, words: vec![], also: vec![], thorough: false, program: None, model: None, server: None, port: None };
    let mut all = args.iter();
    while let Some(arg) = all.next() {
        let mut value = || all.next().cloned().ok_or_else(|| format!("{arg} needs a value."));
        match arg.as_str() {
            // Whatever else is there, someone who asks how it works wants nothing done.
            "--help" | "-h" => {
                a.words = vec!["help".into()];
                return Ok(a);
            }
            "--home" => a.home = Some(value()?.into()),
            "--also" => a.also.push(value()?.trim_start_matches('-').into()),
            "--thorough" => a.thorough = true,
            "--program" => a.program = Some(value()?.into()),
            "--model" => a.model = Some(value()?.into()),
            "--server" => a.server = Some(value()?),
            "--port" => a.port = Some(value()?.parse().ok().filter(|p| *p > 0).ok_or("--port needs a number from 1 to 65535.")?),
            option if option.starts_with('-') => return Err(format!("There is no option {option}.\n\n{HELP}")),
            word => a.words.push(word.into()),
        }
    }
    let (first, tunes, sets) = (a.words.first().map(String::as_str), a.thorough || !a.also.is_empty(), a.program.is_some() || a.model.is_some() || a.server.is_some() || a.port.is_some());
    if (tunes && first != Some("tune")) || (sets && first != Some("setup")) {
        return Err(format!("One of the options does not go with this command.\n\n{HELP}"));
    }
    Ok(a)
}

/// The folder with the settings. One that belongs to a project would let that choose which program is started.
fn folder(given: Option<PathBuf>) -> Result<PathBuf, String> {
    let Some(given) = given else { return home::usual().ok_or("Your home folder is not known. Name a folder with --home.".into()) };
    let whole = std::path::absolute(&given).map_err(|e| format!("{} can't be used: {e}.", display(&given)))?;
    let real = whole.ancestors().find_map(|a| a.canonicalize().ok()).unwrap_or(whole.clone());
    match real.ancestors().chain(whole.ancestors()).find(|a| a.join(".git").exists()) {
        Some(project) => Err(format!("{} lies in the project {}, which could bring settings of its own along. Use another folder.", display(&whole), display(project))),
        None => Ok(whole),
    }
}

fn setup(home: &Home, a: Args, servers: &[Box<dyn Server>], agrees: &mut Agrees) -> Result<String, String> {
    let whole = |p: Option<PathBuf>, what: &str| {
        let p = p.ok_or_else(|| format!("setup needs {what}."))?;
        let p = std::path::absolute(&p).map_err(|e| format!("{} can't be used: {e}.", display(&p)))?;
        if p.is_file() { Ok(p) } else { Err(format!("There is no file {}.", display(&p))) }
    };
    let (program, model) = (whole(a.program, "--program PATH")?, whole(a.model, "--model FILE")?);
    let name = a.server.or_else(|| servers.first().map(|s| s.name().into())).unwrap_or_default();
    if !servers.iter().any(|s| s.name() == name) {
        return Err(format!("There is no server {name}, only: {}.", servers.iter().map(|s| s.name()).collect::<Vec<_>>().join(", ")));
    }
    let own = Own { server: name, program, model, port: a.port.unwrap_or(8080), options: Options::new() };
    if !agrees(&format!("Use {} as the program that is started, with {}?", display(&own.program), display(&own.model))) {
        return Err("Nothing was changed.".into());
    }
    let aside = home.setup(&own)?.map(|p| {
        format!("What was applied to an earlier server.json does not count for this one. It is noted in {} now, and the old copies are still there.\n", display(&p))
    });
    Ok(format!("{}Your settings are in {}. See what could be set with: misan-engine plan", aside.unwrap_or_default(), display(&home.file(home::SETTINGS))))
}

/// Each setting that the servers are known to have, with what is known about it.
fn settings(servers: &[Box<dyn Server>]) -> String {
    let one = |s: &dyn Server| {
        let all = s.optimizations().iter().map(|o| format!("  {}: {}", o.option, o.what));
        std::iter::once(s.name().to_string()).chain(all).collect::<Vec<_>>().join("\n")
    };
    servers.iter().map(|s| one(s.as_ref())).collect::<Vec<_>>().join("\n\n")
}

pub async fn run(args: &[String], servers: Vec<Box<dyn Server>>, agrees: &mut Agrees<'_>, stop: watch::Receiver<bool>, show: &mut (dyn FnMut(&str) + Send)) -> Result<(), String> {
    run_busy(args, servers, agrees, stop, show, BUSY).await
}

/// The same, with how much something else may work meanwhile, in percent. For tests, which run beside each other.
#[doc(hidden)]
pub async fn run_busy(args: &[String], servers: Vec<Box<dyn Server>>, agrees: &mut Agrees<'_>, stop: watch::Receiver<bool>, show: &mut (dyn FnMut(&str) + Send), busy: u64) -> Result<(), String> {
    // Paths and what a server prints could hold characters that control the terminal.
    let mut show = |text: &str| show(&text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect::<String>());
    let mut a = parsed(args)?;
    let words: Vec<_> = std::mem::take(&mut a.words);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match words[..] {
        [] | ["help"] => {
            show(HELP);
            return Ok(());
        }
        ["settings"] => {
            show(&settings(&servers));
            return Ok(());
        }
        ["compare", x, y] => {
            let (x, y): (Finding, Finding) = (home::read(x.as_ref())?, home::read(y.as_ref())?);
            show(&bench::compare(&x, &y)?);
            return Ok(());
        }
        ["setup" | "undo" | "plan" | "apply" | "bench" | "tune" | "recheck" | "start", ..] => {}
        _ => return Err(format!("There is no such command.\n\n{HELP}")),
    }
    let home = Home::new(folder(a.home.take())?);
    match words[..] {
        ["setup"] => {
            show(&setup(&home, a, &servers, agrees)?);
            return Ok(());
        }
        ["undo"] => {
            if !agrees("Put back server.json as it was before the last apply?") {
                return Err("Nothing was changed.".into());
            }
            show(&home.undo()?);
            return Ok(());
        }
        ["plan"] | ["apply", "plan" | "tune"] | ["bench"] | ["tune"] | ["recheck"] | ["start"] => {}
        _ => return Err(format!("This command takes other words.\n\n{HELP}")),
    }
    let b = Bench::open(home, servers).await?;
    let variables = settings_of(b.server.as_ref());
    if !variables.is_empty() {
        let names: Vec<_> = variables.iter().map(|v| v.to_string_lossy()).collect();
        show(&format!("The server is started without {}, since server.json holds its settings.", names.join(", ")));
    }
    let own = &b.settings.own;
    let target = Target { program: own.program.clone(), model: own.model.clone(), port: own.port };
    if words == ["plan"] {
        show(&b.plan().to_string());
        return Ok(());
    }
    if words == ["start"] {
        return start(&b, &target, &mut show).await;
    }
    let mut lab = RealLab::new(b.server.as_ref(), target, b.facts.computer.clone(), b.home.file("run"), stop);
    lab.busy = busy;
    match words[..] {
        ["bench"] => {
            let (found, path) = b.bench(&mut lab).await?;
            show(&format!("{found}\nKept in {}", display(&path)));
        }
        ["tune"] => {
            let effort = if a.thorough { Effort::THOROUGH } else { Effort::QUICK };
            let mut lab = lab.telling(&mut show);
            let Tuned { report, .. } = b.tune(&mut lab, effort, &a.also).await?;
            drop(lab);
            show(&report.to_string());
            match report.outcome {
                Outcome::Faster => show("Nothing is changed yet. To use this: misan-engine apply tune"),
                Outcome::AlreadyFastest => {}
                // So that a script can tell.
                _ => return Err("Nothing was found out.".into()),
            }
        }
        ["apply", from] => {
            let proposal = if from == "plan" { b.from_plan()? } else { b.from_tune().await? };
            let changes = bench::changed(&own.options, &proposal.options);
            if changes.is_empty() {
                show("These settings are there already.");
                return Ok(());
            }
            if from == "plan" {
                show(&b.plan().to_string());
            }
            if !agrees(&format!("Change these settings from the first to the second value?\n{}\n", changes.join("\n"))) {
                return Err("Nothing was changed.".into());
            }
            show("Starting the server with the new settings, to see whether it works.");
            let m = b.apply(&mut lab, proposal).await?;
            show(&format!("Set. The model {}. To take it back: misan-engine undo", m.speeds()));
        }
        ["recheck"] => {
            let (verdict, measured) = b.recheck(&mut lab).await?;
            if let Some(m) = measured {
                show(&format!("The model {}.", m.speeds()));
            }
            match verdict {
                Recheck::Keep => show("Your settings are as good as they were."),
                Recheck::TuneAgain(why) => show(&format!("{why}\nA new tune is worth it: misan-engine tune")),
                Recheck::TooBusy(why) => return Err(format!("The computer was too busy to measure: {why}.")),
                Recheck::Failed(why) => return Err(why),
                Recheck::Stopped => return Err("Stopped.".into()),
            }
        }
        _ => unreachable!("all commands were checked above"),
    }
    Ok(())
}

/// Runs the server until it ends. It prints to this terminal, and hears its Ctrl+C.
async fn start(b: &Bench, target: &Target, show: &mut (dyn FnMut(&str) + Send)) -> Result<(), String> {
    // Where another command measures, this server would slow it down or take its port. Once it runs, `undo` works beside it.
    let lock = b.home.lock()?;
    // Not the folder of those that measure, who clean it up while this one may still need it.
    let scratch = b.home.file("start");
    if let Some(all) = b.updated().await?.filter(|all| !all.is_empty()) {
        show(&format!("This changed since your settings were measured. See whether they are still as fast with: misan-engine recheck\n{}", all.join("\n")));
    }
    let mut wrap = command(b.server.as_ref(), target, &b.settings.own.options, &scratch)?;
    let mut child = wrap.command_mut().spawn().map_err(|e| format!("{} can't be started: {e}.", display(&target.program)))?;
    drop(lock);
    let ended = child.wait().await.map_err(|e| format!("The server was lost track of: {e}."))?;
    let _ = std::fs::remove_dir_all(scratch);
    if ended.success() { Ok(()) } else { Err(format!("The server ended with {ended}.")) }
}
