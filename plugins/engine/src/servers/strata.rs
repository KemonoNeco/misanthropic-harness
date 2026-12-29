//! Strata, a server of its own for some models. It takes no model file but a run config that its setup writes, so that is the
//! `model` of the settings. What stands here was read in its source and not run, see `evidence/strata.md`.

use super::*;
use serde_json::json;

pub struct Strata;

const REVIEW: &str = "2027-06-30";

fn none(_: &Facts) -> Vec<String> {
    vec![]
}

const OPTIMIZATIONS: &[Optimization] = &[
    Optimization {
        option: "max-context",
        what: "How many tokens a conversation can have.",
        answers: Answers::Same,
        aim: Aim::Nothing,
        evidence: &["evidence/strata.md#Context size"],
        review: REVIEW,
        blocked_by: &[],
        choose: |_| Choice::leave("The setup of Strata chose it for this computer."),
        tries: none,
    },
    Optimization {
        option: "conversation-spill-mib",
        what: "How much of earlier conversations is moved to disk when memory is short.",
        answers: Answers::Same,
        aim: Aim::Nothing,
        evidence: &["evidence/strata.md#Conversations on disk"],
        review: REVIEW,
        blocked_by: &[],
        choose: |_| Choice::set(0, "By itself, Strata can write conversations to disk, with any keys in them."),
        tries: none,
    },
    Optimization {
        option: "prefill",
        what: "How many tokens of a prompt are read in one go. It takes about 4 GB more memory.",
        answers: Answers::CanChange,
        aim: Aim::Read,
        evidence: &["evidence/strata.md#Reading in larger parts"],
        review: REVIEW,
        blocked_by: &[],
        choose: |_| Choice::leave("What it brings depends on the computer. Tuning can try it."),
        tries: |f| {
            let large = f.computer.cards.iter().flatten().any(|c| c.memory_mb >= 24_000);
            if large { vec!["auto:16384".into(), "auto:32768".into()] } else { vec![] }
        },
    },
    Optimization {
        option: "spec",
        what: "How many words are guessed ahead.",
        answers: Answers::CanChange,
        aim: Aim::Write,
        evidence: &["evidence/strata.md#Guessing ahead"],
        review: REVIEW,
        blocked_by: &[],
        choose: |_| Choice::leave("What it brings depends on the computer. Tuning can try it."),
        tries: |_| vec!["3".into(), "4".into()],
    },
];

const SAVES: &str = "It writes what was said to disk, with any keys in it.";

const HARMS: &[Harm] = &[
    Harm { option: "conversation-spill-persist", values: &[], why: SAVES },
    Harm { option: "conversation-cache-dir", values: &[], why: SAVES },
    Harm { option: "lookup-chain", values: &[], why: "Strata's own measurements found it 3% to 8.5% slower." },
    Harm { option: "expert-cache", values: &["0"], why: "Without experts on the card, it is much slower." },
    Harm { option: "expert-skip", values: &[], why: "It leaves out parts of the model, so that some words differ." },
];

/// The run config as it was written by the setup of Strata.
fn config(model: &Path) -> Result<Value, String> {
    let shown = misan_harness::settings::display(model);
    let text = std::fs::read_to_string(model).map_err(|e| format!("The run config {shown} can't be read: {e}."))?;
    let config: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("The run config {shown} is not valid: {e}."))?;
    if config["args"].is_array() { Ok(config) } else { Err(format!("{shown} is no run config of Strata, since it has no \"args\".")) }
}

/// All names that look like options. The engine lists them in free text.
fn options_in(help: &str) -> Vec<Vec<String>> {
    let words = help.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')).filter_map(|w| w.strip_prefix("--"));
    let all: std::collections::BTreeSet<_> = words.map(|w| w.trim_end_matches('-')).filter(|w| w.starts_with(|c: char| c.is_ascii_lowercase())).collect();
    all.into_iter().map(|w| vec![w.to_string()]).collect()
}

impl Server for Strata {
    fn name(&self) -> &'static str {
        "strata"
    }

    fn ask<'a>(&'a self, program: &'a Path, model: &'a Path) -> BoxFuture<'a, Result<Program, String>> {
        Box::pin(async move {
            let version = printed(self, program, &["--version"]).await?;
            // It names the folder that it lies in after the version.
            let build = version.lines().find(|l| l.starts_with("strata ")).map(|l| l.split(" at ").next().unwrap_or(l).trim_end_matches([';', ' ']).to_string());
            let build = build.ok_or("The server did not say which version it is. Is this strata?")?;
            let config = model.to_str().ok_or("The path of the run config has characters that Strata can't be given.")?;
            // Works out what would run, without starting it.
            let plan = printed(self, program, &["serve", "--config", config, "--plan", "--output", "json"]).await?;
            let plan = plan.find('{').and_then(|at| serde_json::Deserializer::from_str(&plan[at..]).into_iter::<Value>().next()?.ok());
            let engine = plan.as_ref().and_then(|p| p["plan"]["engine_exe"].as_str()).ok_or("Strata did not say which engine it would start.")?;
            Ok(Program { build, options: options_in(&printed(self, Path::new(engine), &["--help"]).await?) })
        })
    }

    fn weights(&self, model: &Path) -> Result<PathBuf, String> {
        let config = config(model)?;
        let args: Vec<&str> = config["args"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let named = args.windows(2).find(|w| ["--native", "--model", "--pack"].contains(&w[0])).map(|w| PathBuf::from(w[1]));
        let file = named.ok_or("The run config does not name the file of the model.")?;
        // As the engine sees it, which starts in the folder that the config names.
        let from = config["cwd"].as_str().map(PathBuf::from).or_else(|| model.parent().map(PathBuf::from)).unwrap_or_default();
        Ok(from.join(file))
    }

    fn context(&self) -> &'static str {
        "max-context"
    }

    fn optimizations(&self) -> &'static [Optimization] {
        OPTIMIZATIONS
    }

    fn harms(&self) -> &'static [Harm] {
        HARMS
    }

    fn arguments(&self, start: &Start) -> Result<Vec<OsString>, String> {
        let mut config = config(start.model)?;
        // Those that the user set there go first, since the last one counts.
        let mut own = config["user_args"].as_array().cloned().unwrap_or_default();
        for (name, value) in start.options {
            own.push(json!(format!("--{name}")));
            if !value.is_empty() {
                own.push(json!(value));
            }
        }
        config["user_args"] = own.into();
        if config["cwd"].is_null() {
            config["cwd"] = json!(start.model.parent());
        }
        let copy = start.scratch.join("strata.json");
        std::fs::write(&copy, config.to_string()).map_err(|e| format!("The run config can't be written for the start: {e}."))?;
        Ok(vec!["serve".into(), "--config".into(), copy.into(), "--port".into(), start.port.to_string().into()])
    }

    fn is_setting(&self, variable: &str) -> bool {
        // This one says which Python to use.
        variable.starts_with("STRATA_") && variable != "STRATA_PYTHON"
    }

    fn ready(&self, port: u16) -> BoxFuture<'_, bool> {
        // It answers there also when its engine is gone, and says so in the text.
        let loaded = |t: &str| serde_json::from_str::<Value>(t).is_ok_and(|v| v["loaded"] == true);
        Box::pin(async move { answers(&format!("http://127.0.0.1:{port}/health"), loaded).await })
    }

    fn no_memory(&self, printed: &str) -> bool {
        let lower = printed.to_lowercase();
        let signs = ["out of memory", "expert cache: no room", "no vram is left", "too little free vram", "weight arena failed", "weight arena does not fit", "do not fit in this pc's memory", "bad_alloc"];
        lower.lines().any(|l| signs.iter().any(|s| l.contains(s)) && !l.contains("trying"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_config_is_copied_with_the_settings_and_stays_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let model = dir.path().join("strata-m.json");
        let text = r#"{"exe": "engine", "args": ["--native", "packs/m.gguf", "--spec", "4"], "user_args": ["--spec", "4"], "other": 1}"#;
        std::fs::write(&model, text).unwrap();
        assert_eq!(Strata.weights(&model).unwrap(), dir.path().join("packs/m.gguf"));
        let scratch = tempfile::tempdir().unwrap();
        let options = Options::from([("spec".into(), "3".into()), ("kv-grow".into(), String::new())]);
        let all = Strata.arguments(&Start { model: &model, port: 5, options: &options, scratch: scratch.path() }).unwrap();
        assert_eq!((&all[0], &all[1], &all[3], &all[4]), (&"serve".into(), &"--config".into(), &"--port".into(), &"5".into()));
        let copy: Value = serde_json::from_str(&std::fs::read_to_string(&all[2]).unwrap()).unwrap();
        assert_eq!((&copy["user_args"], &copy["other"]), (&json!(["--spec", "4", "--kv-grow", "--spec", "3"]), &json!(1)));
        assert_eq!(std::fs::read_to_string(&model).unwrap(), text);
        std::fs::write(&model, "{}").unwrap();
        assert!(Strata.weights(&model).is_err());
    }

    #[test]
    fn options_are_found_in_free_text() {
        let names: Vec<_> = options_in("usage: strata --native P [--spec N] (--kv-grow), see --spec-min-p.\n---- x").concat();
        assert_eq!(names, ["kv-grow", "native", "spec", "spec-min-p"]);
    }
}
