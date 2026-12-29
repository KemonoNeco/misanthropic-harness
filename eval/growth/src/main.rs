//! The command line. See README.md.

use misan_harness::model::http::{Api, Http};
use misan_harness::model::Model;
use misan_measure_growth::measures::{self, Measure, Need};
use misan_measure_growth::model::{Make, Models};
use misan_measure_growth::run::{results, setup, Limits, Run, Setup, VERSION};
use misan_measure_growth::{agent, Res};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

const HELP: &str = "Measures whether an agent with plugins/growth learns from its user.

Use:
  misan-measure-growth <measure> --out <folder> [options]   does a measure, or goes on with it
  misan-measure-growth report --out <folder>                adds up again what is there
  misan-measure-growth list                                 names the measures

It needs a server with a model that is running already, and never starts or stops one.

Options:
  --url <address>        OpenAI-like server of the agent. Default: http://127.0.0.1:8080/v1
  --model <name>         Its model. Default: local
  --key-env <name>       The variable that holds its key
  --judge-url, --judge-model, --judge-key-env   The same for the judge. Without a judge model, there is none
  --responses            Uses /responses in place of /chat/completions, for both
  --temperature <n>      Default: what the server has
  --seed <n>             Changes the seeds of all cases. Default: 0
  --no-seed              Sends no seed, for servers that don't take one
  --window <tokens>      What the model can hold, so that long talks are summed up in time
  --cases <n>            Only the first n cases of each kind, to try it out
  --minutes <n>          The most time for one answer with all its calls. Default: 15
  --worlds <folder>      Where the temporary folders go
  --programs <folder>    Where PostgreSQL is, or goes the first time (30 MB). Default: beside this program
  --given-skill          C2 with skills written by hand
  --drafts               Changes by a review wait as drafts
  --run-code             Allows E1 to run code that the model wrote, without a sandbox
  --python <program>     The Python for that. Default: python";

const FLAGS: [&str; 5] = ["--responses", "--no-seed", "--given-skill", "--drafts", "--run-code"];
const VALUES: [&str; 15] = [
    "--out", "--url", "--model", "--key-env", "--judge-url", "--judge-model", "--judge-key-env", "--temperature", "--seed", "--window",
    "--cases", "--minutes", "--worlds", "--programs", "--python",
];

struct Args(HashMap<String, String>);

impl Args {
    fn read(all: impl Iterator<Item = String>) -> Res<Args> {
        let (mut all, mut found) = (all, HashMap::new());
        while let Some(name) = all.next() {
            let value = if FLAGS.contains(&name.as_str()) {
                String::new()
            } else if VALUES.contains(&name.as_str()) {
                all.next().ok_or(format!("{name} needs a value."))?
            } else {
                return Err(format!("There is no option {name}. `help` lists them."));
            };
            if found.insert(name.clone(), value).is_some() {
                return Err(format!("{name} is there twice."));
            }
        }
        Ok(Args(found))
    }

    fn has(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    fn text(&self, name: &str, default: &str) -> String {
        self.0.get(name).cloned().unwrap_or_else(|| default.into())
    }

    fn number<T: std::str::FromStr>(&self, name: &str) -> Res<Option<T>> {
        self.0.get(name).map(|v| v.parse().map_err(|_| format!("{name} needs a number, not {v}."))).transpose()
    }
}

/// A model on a server. Its address and key are only here, and never in the results.
fn model(args: &Args, url: &str, name: &str, key: Option<&String>) -> Res<Make> {
    let api = if args.has("--responses") { Api::Responses } else { Api::ChatCompletions };
    let key = key.map(|k| std::env::var(k).map_err(|_| format!("The variable {k} is not set."))).transpose()?;
    let (window, temperature) = (args.number::<u64>("--window")?, args.number::<f64>("--temperature")?);
    let (url, name, seeds) = (url.to_string(), name.to_string(), !args.has("--no-seed"));
    Ok(Arc::new(move |seed| {
        let mut m = Http::new(api, &url, &name);
        if let Some(k) = &key {
            m = m.key(k);
        }
        if let Some(w) = window {
            m = m.window(w);
        }
        if let Some(t) = temperature {
            m = m.with("temperature", t.into());
        }
        if seeds {
            m = m.with("seed", seed.into());
        }
        Arc::new(m) as Arc<dyn Model>
    }))
}

fn open(m: &Measure, args: &Args) -> Res<Run> {
    let out = args.0.get("--out").ok_or("Say with --out where the results go.")?;
    let url = args.text("--url", "http://127.0.0.1:8080/v1");
    let name = args.text("--model", "local");
    let judge = args.0.get("--judge-model").cloned();
    let models = Models {
        agent: model(args, &url, &name, args.0.get("--key-env"))?,
        judge: judge.as_ref().map(|j| model(args, &args.text("--judge-url", &url), j, args.0.get("--judge-key-env"))).transpose()?,
    };
    for need in m.needs {
        match need {
            Need::Review if !agent::REVIEWS => return Err(agent::NO_REVIEW.into()),
            Need::Judge if judge.is_none() => eprintln!("Without --judge-model, a part of this stays open."),
            Need::Python if !args.has("--run-code") => {
                return Err("This runs code that the model wrote, without a sandbox. Allow that with --run-code.".into());
            }
            _ => {}
        }
    }
    let setup = Setup {
        measure: m.id.into(),
        model: name,
        judge,
        temperature: args.number("--temperature")?,
        seed: if args.has("--no-seed") { None } else { Some(args.number("--seed")?.unwrap_or(0)) },
        window: args.number("--window")?,
        given_skill: args.has("--given-skill"),
        review: agent::REVIEWS,
        drafts: args.has("--drafts"),
        data: m.stamp(),
        version: VERSION.into(),
    };
    let usual = Limits::default();
    let limits = Limits {
        cases: args.number("--cases")?,
        answer: Duration::from_secs(60 * args.number::<u64>("--minutes")?.unwrap_or(15)),
        worlds: args.0.get("--worlds").map_or(usual.worlds, PathBuf::from),
        programs: args.0.get("--programs").map_or(usual.programs, PathBuf::from),
        python: args.has("--run-code").then(|| args.text("--python", "python")),
    };
    std::fs::create_dir_all(&limits.worlds).map_err(|e| format!("{}: {e}", limits.worlds.display()))?;
    Run::open(&Path::new(out).join(m.id), setup, limits, models)
}

/// Adds up what is in the folder of a measure, and writes it there.
fn report(folder: &Path) -> Res<()> {
    let setup = setup(folder).ok_or_else(|| format!("{} has no results.", folder.display()))?;
    let m = measures::by_id(&setup.measure).ok_or_else(|| format!("There is no measure {}.", setup.measure))?;
    let mut text = m.add_up(&results(folder), &setup)?.write(&m, &setup);
    if m.stamp() != setup.data {
        text += "\n**The data or the checks have changed since this was measured.** So the sums above may not fit the cases.\n";
    }
    let path = folder.join("summary.md");
    std::fs::write(&path, &text).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("{text}");
    Ok(())
}

async fn start() -> Res<()> {
    let mut all = std::env::args().skip(1);
    let what = all.next().unwrap_or_else(|| "help".into());
    match what.as_str() {
        "help" | "--help" | "-h" => {
            println!("{HELP}");
            return Ok(());
        }
        "list" => {
            measures::ALL.iter().for_each(|m| println!("{:4} {}. Needs: {:?}", m.id, m.holds_when, m.needs));
            return Ok(());
        }
        _ => {}
    }
    let args = Args::read(all)?;
    if what == "report" {
        let out = PathBuf::from(args.0.get("--out").ok_or("Say with --out where the results are.")?);
        let mut found = 0;
        for m in measures::ALL.iter().map(|m| out.join(m.id)).filter(|f| setup(f).is_some()) {
            report(&m)?;
            found += 1;
        }
        return if found == 0 { Err(format!("{} has no results.", out.display())) } else { Ok(()) };
    }
    let m = measures::by_id(&what).ok_or_else(|| format!("There is no measure {what}. `list` names them."))?;
    let run = open(&m, &args)?;
    let folder = run.folder().to_path_buf();
    // Leaving here drops the case at work, and with it its temporary folder.
    let ended = tokio::select! {
        r = m.run(&run) => r,
        _ = tokio::signal::ctrl_c() => Err("Stopped. The same command goes on with the next case.".into()),
    };
    // What is there is worth adding up, however it ended.
    report(&folder).and(ended)
}

/// A session needs more stack than the first thread of a Windows program has.
const STACK: usize = 16 * 1024 * 1024;

fn work() -> Res<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().thread_stack_size(STACK).build();
    runtime.map_err(|e| format!("The program can't start: {e}"))?.block_on(start())
}

fn main() -> ExitCode {
    let ended = std::thread::Builder::new().stack_size(STACK).spawn(work).map(|t| t.join());
    match ended {
        Ok(Ok(Ok(()))) => ExitCode::SUCCESS,
        Ok(Ok(Err(e))) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
        // A panic has said already what it is about.
        _ => ExitCode::FAILURE,
    }
}
