//! The commands of `misan-engine`.

use crate::bench::{self, Finding};
use crate::computer::Computer;
use crate::engine::{Bench, Tuned};
use crate::home::{self, Home, Lock, Own};
use crate::lab::{command, RealLab, Running, Target, BUSY};
use crate::servers::{settings_of, Options, Server};
use crate::tune::{Effort, Outcome, Recheck};
use misan_harness::settings::display;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::Duration;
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

  --home FOLDER        where all this is kept. Default: ~/.misan/engine, and agents are only kept away from that one";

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

/// Whether this is the folder that the programs of the harness close to their agents, however it was written.
fn is_usual(folder: &Path, usual: Option<&Path>) -> bool {
    usual.is_some_and(|u| folder == u || folder.canonicalize().is_ok_and(|f| u.canonicalize().is_ok_and(|u| f == u)))
}

fn setup(home: &Home, a: Args, servers: &[Box<dyn Server>], agrees: &mut Agrees, usual: Option<&Path>) -> Result<String, String> {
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
    let open = match is_usual(&home.folder, usual) {
        true => "",
        false => "\nThis is not the usual folder, so the agents of the harness are not kept away from it or from the program.",
    };
    Ok(format!("{}Your settings are in {}. See what could be set with: misan-engine plan{open}", aside.unwrap_or_default(), display(&home.file(home::SETTINGS))))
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
    run_on(args, servers, agrees, stop, show, BUSY, None).await
}

/// A text for the terminal. Paths and what a server prints could hold characters that control it. And whoever named a folder has to name
/// it again in each command that is suggested, since that would work on the usual folder otherwise.
fn shown(text: &str, home: Option<&str>) -> String {
    const ON_A_FOLDER: &[&str] = &["setup", "plan", "apply", "bench", "tune", "recheck", "undo", "start"];
    let clean = |text: &str| text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect::<String>();
    let Some(home) = home.map(clean) else { return clean(text) };
    let home = if home.contains(|c: char| c.is_whitespace() || "&()'$;\\".contains(c)) { format!("\"{home}\"") } else { home };
    const PROGRAM: &str = "misan-engine ";
    let mut parts = text.split(PROGRAM);
    let mut all = clean(parts.next().unwrap_or_default());
    for part in parts {
        all += PROGRAM;
        if ON_A_FOLDER.contains(&part.split(|c: char| !c.is_alphabetic()).next().unwrap_or_default()) {
            all += &format!("--home {home} ");
        }
        all += &clean(part);
    }
    all
}

/// The same, with how much something else may work meanwhile, in percent, and as if on this computer. For tests, which run beside each
/// other and anywhere.
#[doc(hidden)]
pub async fn run_on(
    args: &[String],
    servers: Vec<Box<dyn Server>>,
    agrees: &mut Agrees<'_>,
    stop: watch::Receiver<bool>,
    show: &mut (dyn FnMut(&str) + Send),
    busy: u64,
    computer: Option<Computer>,
) -> Result<(), String> {
    let home = parsed(args).ok().and_then(|a| a.home).map(|h| h.to_string_lossy().into_owned());
    let shown = |text: &str| shown(text, home.as_deref());
    let (mut show, mut agrees) = (|text: &str| show(&shown(text)), |question: &str| agrees(&shown(question)));
    done(args, servers, &mut agrees, stop, &mut show, busy, computer).await.map_err(|why| shown(&why))
}

async fn done(
    args: &[String],
    servers: Vec<Box<dyn Server>>,
    agrees: &mut Agrees<'_>,
    stop: watch::Receiver<bool>,
    show: &mut (dyn FnMut(&str) + Send),
    busy: u64,
    computer: Option<Computer>,
) -> Result<(), String> {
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
            show(&setup(&home, a, &servers, agrees, home::usual().as_deref())?);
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
    let b = match computer {
        Some(c) => Bench::open_on(home, servers, c).await?,
        None => Bench::open(home, servers).await?,
    };
    let variables = settings_of(b.server.as_ref());
    if !variables.is_empty() {
        let names: Vec<_> = variables.iter().map(|v| v.to_string_lossy()).collect();
        show(&format!("The server is started without {}, since server.json holds its settings.", names.join(", ")));
    }
    let own = &b.settings.own;
    let target = Target { program: own.program.clone(), model: own.model.clone(), port: own.port, short: b.facts.program.short.clone() };
    if words == ["plan"] {
        show(&b.plan().to_string());
        return Ok(());
    }
    if words == ["start"] {
        return start(&b, &target, show).await;
    }
    let unused = b.server.unused(&b.facts, &own.options);
    let mut lab = RealLab::new(b.server.as_ref(), target, b.facts.computer.clone(), b.home.file("run"), stop);
    (lab.busy, lab.unused) = (busy, unused);
    match words[..] {
        ["bench"] => {
            let (found, path) = b.bench(&mut lab).await?;
            show(&format!("{found}\nKept in {}", display(&path)));
        }
        ["tune"] => {
            let effort = if a.thorough { Effort::THOROUGH } else { Effort::QUICK };
            let mut lab = lab.telling(&mut *show);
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

/// A folder of its own for the files of a start, and the lock that says that they are in use. Only for someone who holds the lock of
/// the home folder.
fn scratch(home: &Home, port: u16) -> Result<(PathBuf, Lock), String> {
    let all = home.file("start");
    // A start that was killed left its folder here, and the system let go of its lock. Its server may still run, but then it answers.
    let answers = |port: u16| TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(2)).is_ok();
    let port_of = |folder: &Path| folder.file_name()?.to_str()?.split('-').next()?.parse().ok();
    for old in std::fs::read_dir(&all).into_iter().flatten().flatten().map(|e| e.path()) {
        if port_of(&old).is_some_and(|p| Home::new(&old).lock().is_ok() && !answers(p)) {
            let _ = std::fs::remove_dir_all(old);
        }
    }
    let new = (1..).map(|n| all.join(format!("{port}-{n}"))).find(|f| !f.exists()).unwrap_or_default();
    std::fs::create_dir_all(&new).map_err(|e| format!("The folder {} can't be made: {e}.", display(&new)))?;
    let used = Home::new(&new).lock()?;
    Ok((new, used))
}

/// Runs the server until it ends. It prints to this terminal, and hears its Ctrl+C.
async fn start(b: &Bench, target: &Target, show: &mut (dyn FnMut(&str) + Send)) -> Result<(), String> {
    // Where another command measures, this server would slow it down or take its port. Once it runs, `undo` works beside it.
    let lock = b.home.lock()?;
    if let Some(all) = b.updated().await?.filter(|all| !all.is_empty()) {
        let what = match b.is_measured() {
            true => "This changed since your settings were measured. See whether they are still as fast with: misan-engine recheck",
            // Then nothing can be compared, but another program or model is still worth a look.
            false => "This changed since settings were measured last. You also edited them since then.",
        };
        show(&format!("{what}\n{}", all.join("\n")));
    }
    let (scratch, used) = scratch(&b.home, target.port)?;
    let ended = async {
        let mut wrap = command(b.server.as_ref(), target, &b.settings.own.options, &scratch)?;
        // It ends with this program, also if something else than its own end or Ctrl+C ends that.
        let mut child = Running(wrap.spawn().map_err(|e| format!("{} can't be started: {e}.", display(&target.program)))?);
        drop(lock);
        child.0.wait().await.map_err(|e| format!("The server was lost track of: {e}."))
    }.await;
    // First the lock, since Windows may not delete a file that is open.
    drop(used);
    let _ = std::fs::remove_dir_all(scratch);
    let ended = ended?;
    if ended.success() { Ok(()) } else { Err(format!("The server ended with {ended}.")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_shown_controls_no_terminal_and_names_your_folder_again() {
        assert_eq!(shown("a\u{1b}[2Jb\tc\n", None), "a[2Jb\tc\n");
        let said = "Set. To take it back: misan-engine undo\nOr misan-engine tune --also x. Another misan-engine command";
        assert_eq!(shown(said, None), said);
        let with = |home: &str| shown(said, Some(home));
        assert_eq!(with("/e"), "Set. To take it back: misan-engine --home /e undo\nOr misan-engine --home /e tune --also x. Another misan-engine command");
        assert!(with("/my \u{1b}e").contains("misan-engine --home \"/my e\" undo"));
        assert_eq!(shown(HELP, Some("/e")), HELP);
    }

    /// Q25: only the usual folder is closed to agents, so whoever takes another one has to know that.
    #[test]
    fn setup_says_so_if_agents_are_not_kept_away_from_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| dir.path().join(name);
        std::fs::write(file("server"), "").unwrap();
        std::fs::write(file("model"), "").unwrap();
        // The home folder of whoever runs this has nothing to do with it.
        let usual = file("usual");
        let said = |folder: PathBuf| {
            let words = ["setup".into(), "--program".into(), display(&file("server")), "--model".into(), display(&file("model"))];
            let said = setup(&Home::new(&folder), parsed(&words).unwrap(), &crate::servers::all(), &mut |_| true, Some(&usual)).unwrap();
            std::fs::remove_file(folder.join(home::SETTINGS)).unwrap();
            said
        };
        let open = |said: String| said.contains("This is not the usual folder, so the agents of the harness are not kept away from it");
        assert!(open(said(file("other"))));
        assert!(!open(said(usual.clone())));
        assert!(!open(said(file("other").join("..").join("usual"))));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&usual, file("link")).unwrap();
            assert!(!open(said(file("link"))));
        }
        assert!(HELP.contains("agents are only kept away from that one"));
    }
}
