//! Strata, a server of its own for some models. It takes no model file but a run config that its setup writes, so that is the
//! `model` of the settings. What stands here was read in its source and not run, see `evidence/strata.md`.

use super::*;
use crate::bench::hex;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::Write;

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

/// A list of arguments in groups: an option with all that stands after it, up to the next one.
fn groups(list: &Value) -> Vec<Vec<String>> {
    let mut all: Vec<Vec<String>> = vec![];
    for word in list.as_array().into_iter().flatten().map(text) {
        match all.last_mut() {
            Some(last) if !word.starts_with("--") => last.push(word),
            _ => all.push(vec![word]),
        }
    }
    all
}

fn text(value: &Value) -> String {
    value.as_str().map_or_else(|| value.to_string(), String::from)
}

/// The options that the user set in the run config, as Strata tells them from those of its setup: all in `user_args`, and what is
/// not the same in `args` as in the copy that the setup kept of them.
fn by_hand(config: &Value) -> Vec<String> {
    let written = config["args_written"].is_array().then(|| groups(&config["args_written"]));
    let edited = groups(&config["args"]).into_iter().filter(|g| written.as_ref().is_some_and(|w| !w.contains(g)));
    let all: std::collections::BTreeSet<_> = groups(&config["user_args"]).into_iter().chain(edited).map(|g| g[0].clone()).collect();
    all.into_iter().collect()
}

/// The run config as it was written by the setup of Strata. With settings that the user made there it is refused, since they would
/// be seen in no plan and no result, and a plan could replace them without a word.
fn config(model: &Path) -> Result<Value, String> {
    let shown = display(model);
    let text = std::fs::read_to_string(model).map_err(|e| format!("The run config {shown} can't be read: {e}."))?;
    let config: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("The run config {shown} is not valid: {e}."))?;
    if !config["args"].is_array() {
        return Err(format!("{shown} is no run config of Strata, since it has no \"args\"."));
    }
    match by_hand(&config)[..] {
        [] => Ok(config),
        ref all => Err(format!(
            "You set {} in the run config {shown}, which no plan or result would show. Move that to the options in server.json, and take it out of \"args\" and \"user_args\" there.",
            all.join(", ")
        )),
    }
}

/// The folder from which the engine starts and sees all paths.
fn folder(config: &Value, model: &Path) -> PathBuf {
    config["cwd"].as_str().map(PathBuf::from).or_else(|| model.parent().map(PathBuf::from)).unwrap_or_default()
}

/// Stands for the run config without its keys and its port, which make no difference to the speed.
fn stands_for(mut config: Value) -> String {
    if let Some(all) = config.as_object_mut() {
        all.retain(|name, _| !["api_key", "api_keys", "telemetry_read_key", "port"].contains(&name.as_str()));
    }
    hex(Sha256::digest(config.to_string()))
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
            let own = config(model)?;
            let version = printed(self, program, &["--version"]).await?;
            // It names the folder that it lies in after the version.
            let build = version.lines().find(|l| l.starts_with("strata ")).map(|l| l.split(" at ").next().unwrap_or(l).trim_end_matches([';', ' ']).to_string());
            let build = build.ok_or("The server did not say which version it is. Is this strata?")?;
            let path = model.to_str().ok_or("The path of the run config has characters that Strata can't be given.")?;
            // Works out what would run, without starting it.
            let plan = printed(self, program, &["serve", "--config", path, "--plan", "--output", "json"]).await?;
            let plan = plan.find('{').and_then(|at| serde_json::Deserializer::from_str(&plan[at..]).into_iter::<Value>().next()?.ok());
            let engine = plan.as_ref().and_then(|p| p["plan"]["engine_exe"].as_str()).ok_or("Strata did not say which engine it would start.")?;
            if engine.starts_with("component:") {
                return Err(format!("The run config {} leaves it to Strata which engine starts, so no result could name it. Write the path of the engine into \"exe\".", display(model)));
            }
            let engine = folder(&own, model).join(engine);
            let options = options_in(&printed(self, &engine, &["--help"]).await?);
            // Strata only starts the engine, and the run config says how. A result depends on both, and nothing else names them.
            let engine = tokio::task::spawn_blocking(move || crate::home::program(&engine)).await.map_err(|e| e.to_string())??;
            let build = format!("{build}, engine {}, run config {}", &engine.sha256[..12], &stands_for(own)[..12]);
            Ok(Program { build, options })
        })
    }

    fn weights(&self, model: &Path) -> Result<PathBuf, String> {
        let config = config(model)?;
        // `--pack` is a folder with what Strata made from it.
        let named = groups(&config["args"]).into_iter().find(|g| g.len() > 1 && ["--native", "--model"].contains(&g[0].as_str()));
        let file = named.ok_or("The run config does not name the file of the model.")?.remove(1);
        Ok(folder(&config, model).join(file))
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
        config["cwd"] = json!(folder(&config, start.model));
        // For the same option, Strata takes these instead of those in `args`.
        let options = start.options.iter().flat_map(|(name, value)| [Some(format!("--{name}")), Some(value.clone()).filter(|v| !v.is_empty())]);
        config["user_args"] = options.flatten().collect();
        // With this copy, Strata would take out of `user_args` what was once taken out of `args`.
        config.as_object_mut().map(|all| all.remove("args_written"));
        let copy = start.scratch.join("strata.json");
        let mut file = std::fs::OpenOptions::new();
        file.write(true).create(true).truncate(true);
        // There can be a key in it.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
        let written = file.open(&copy).and_then(|mut f| f.write_all(config.to_string().as_bytes()));
        written.map_err(|e| format!("The run config can't be written for the start: {e}."))?;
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

    fn key(&self, model: &Path, _: &Options) -> Result<Option<String>, String> {
        // One, several with commas between them, a list, or the word that says that there is none. Some have limits of their own.
        let config = config(model)?;
        let all = match &config["api_key"] {
            Value::Null => vec![],
            Value::Array(all) => all.iter().map(text).collect(),
            one if text(one).trim().eq_ignore_ascii_case("none") => vec![],
            one => text(one).split(',').map(String::from).collect(),
        };
        let limited = config["api_keys"].as_object().into_iter().flat_map(|all| all.keys().cloned());
        Ok(all.into_iter().chain(limited).map(|k| k.trim().to_string()).find(|k| !k.is_empty()))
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
        let args = r#"["--pack", "packs/m", "--native", "packs/m.gguf", "--mtp", "--spec", "4"]"#;
        let text = format!(r#"{{"exe": "engine", "args": {args}, "args_written": {args}, "user_args": [], "other": 1}}"#);
        std::fs::write(&model, &text).unwrap();
        // Not the folder of `--pack`, which stands before it.
        assert_eq!(Strata.weights(&model).unwrap(), dir.path().join("packs/m.gguf"));
        let scratch = tempfile::tempdir().unwrap();
        let options = Options::from([("spec".into(), "3".into()), ("kv-grow".into(), String::new())]);
        let all = Strata.arguments(&Start { model: &model, port: 5, options: &options, scratch: scratch.path() }).unwrap();
        assert_eq!((&all[0], &all[1], &all[3], &all[4]), (&"serve".into(), &"--config".into(), &"--port".into(), &"5".into()));
        let copy: Value = serde_json::from_str(&std::fs::read_to_string(&all[2]).unwrap()).unwrap();
        assert_eq!((&copy["user_args"], &copy["other"], &copy["cwd"]), (&json!(["--kv-grow", "--spec", "3"]), &json!(1), &json!(dir.path())));
        assert!(copy["args_written"].is_null() && copy["args"].is_array());
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&all[2]).unwrap().permissions()) & 0o777, 0o600);
        assert_eq!(std::fs::read_to_string(&model).unwrap(), text);
        std::fs::write(&model, "{}").unwrap();
        assert!(Strata.weights(&model).is_err());
    }

    /// Q15: what the user set in the run config is neither replaced nor passed over.
    #[test]
    fn a_run_config_with_settings_of_the_user_is_refused_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let model = dir.path().join("strata-m.json");
        let args = json!(["--native", "m.gguf", "--spec", "4", "--vram-reserve-mib", 700]);
        let why = |config: Value| {
            std::fs::write(&model, config.to_string()).unwrap();
            Strata.weights(&model).err().unwrap_or_default()
        };
        // As the setup writes them, also from before it kept a copy.
        for fine in [json!({"args": args}), json!({"args": args, "args_written": args}), json!({"args": args, "args_written": args, "user_args": []})] {
            assert_eq!(why(fine), "");
        }
        let said = why(json!({"args": args, "args_written": args, "user_args": ["--spec", "2", "--conversation-spill-mib", "4096"]}));
        assert!(said.contains("You set --conversation-spill-mib, --spec in the run config") && said.contains("server.json"), "{said}");
        // Changed or added in `args` by hand.
        let edited = json!(["--native", "m.gguf", "--spec", "2", "--vram-reserve-mib", 700, "--kv-grow"]);
        let said = why(json!({"args": edited, "args_written": args}));
        assert!(said.contains("You set --kv-grow, --spec in the run config"), "{said}");
        let options = Options::new();
        assert!(Strata.arguments(&Start { model: &model, port: 5, options: &options, scratch: dir.path() }).is_err());
    }

    #[test]
    fn requests_carry_the_key_of_the_run_config() {
        let dir = tempfile::tempdir().unwrap();
        let model = dir.path().join("strata-m.json");
        let key = |more: &str| {
            std::fs::write(&model, format!(r#"{{"args": []{more}}}"#)).unwrap();
            Strata.key(&model, &Options::new()).unwrap()
        };
        assert_eq!((key(""), key(r#", "api_key": """#), key(r#", "api_key": " None ""#)), (None, None, None));
        assert_eq!(key(r#", "api_key": " one , two""#).as_deref(), Some("one"));
        assert_eq!(key(r#", "api_key": ["a,b", "c"]"#).as_deref(), Some("a,b"));
        assert_eq!(key(r#", "api_keys": {"mine": {"max_concurrent": 1}}"#).as_deref(), Some("mine"));
    }

    /// Q3, Q4 and Q20: what Strata starts and how is a part of the build, which every result names.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_build_changes_with_the_engine_and_the_run_config() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path
        };
        let plan = r#"{"ok": true, "plan": {"engine_exe": "engine/strata"}}"#;
        let strata = write("bin/strata", &format!("#!/bin/sh\n[ $1 = serve ] && echo '{plan}' || echo \"strata 1.2 at $0\"\n"));
        write("engine/strata", "#!/bin/sh\necho usage: --native P --spec N\n");
        let run = |more: &str| write("strata-m.json", &format!(r#"{{"exe": "engine/strata", "args": ["--native", "m", {more}}}"#));
        let build = async || {
            let p = Strata.ask(&strata, &dir.path().join("strata-m.json")).await.unwrap();
            assert!(p.has("spec"));
            p.build
        };
        run(r#""--spec", "4"], "port": 1, "api_key": "a""#);
        let first = build().await;
        assert!(first.starts_with("strata 1.2, engine ") && first.contains(", run config ") && first.len() < 70, "{first}");
        // Neither the port nor a key makes a difference to the speed.
        run(r#""--spec", "4"], "port": 2, "api_key": "b""#);
        assert_eq!(build().await, first);
        run(r#""--spec", "0"]"#);
        let other = build().await;
        assert!(other != first && other.split(", run").next() == first.split(", run").next(), "{other}");
        write("engine/libfast.so", "new");
        let newer = build().await;
        assert!(newer != other && newer.split(", run").last() == other.split(", run").last(), "{newer}");
        // Strata would look for one itself, which can be another one tomorrow.
        let plan = plan.replace("engine/strata", "component:strata-engine");
        write("bin/strata", &format!("#!/bin/sh\n[ $1 = serve ] && echo '{plan}' || echo \"strata 1.2 at $0\"\n"));
        assert!(Strata.ask(&strata, &dir.path().join("strata-m.json")).await.unwrap_err().contains("Write the path of the engine"));
    }

    #[test]
    fn options_are_found_in_free_text() {
        let names: Vec<_> = options_in("usage: strata --native P [--spec N] (--kv-grow), see --spec-min-p.\n---- x").concat();
        assert_eq!(names, ["kv-grow", "native", "spec", "spec-min-p"]);
    }
}
