//! Strata, a server of its own for some models. It takes no model file but a run config that its setup writes, so that is the
//! `model` of the settings. What stands here was read in its source and not run, see `evidence/strata.md`.

use super::*;
use crate::bench::hex;
use misan_harness::settings::is_library;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::Write;

pub struct Strata;

const REVIEW: &str = "2027-06-30";

fn none(_: &Facts, _: &Options) -> Vec<String> {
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
        choose: |_, _| Choice::leave("The setup of Strata chose it for this computer."),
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
        choose: |_, _| Choice::set(0, "By itself, Strata can write conversations to disk, with any keys in them."),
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
        choose: |_, _| Choice::Measure,
        tries: |f, _| {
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
        choose: |_, _| Choice::Measure,
        tries: |_, _| vec!["3".into(), "4".into()],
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

/// An option with all groups that it begins. Some can stand there more than once.
type Said = (String, Vec<Vec<String>>);

fn by_option(list: &Value) -> Vec<Said> {
    let mut all: Vec<Said> = vec![];
    for group in groups(list).into_iter().filter(|g| g[0].starts_with("--")) {
        match all.iter_mut().find(|(option, _)| *option == group[0]) {
            Some((_, has)) => has.push(group),
            None => all.push((group[0].clone(), vec![group])),
        }
    }
    all
}

/// What the run config was made to set, as Strata tells it from what its setup chose (`user_args.py`, `capture`): all in `user_args`,
/// and over that what is not the same in `args` as in `args_written`, the copy that the setup kept of them. An option that was taken
/// out of `args` since then has nothing.
fn set_there(config: &Value) -> Vec<Said> {
    let (mut all, now, written) = (by_option(&config["user_args"]), by_option(&config["args"]), by_option(&config["args_written"]));
    if !config["args_written"].is_array() {
        return all;
    }
    for (option, groups) in now.iter().filter(|one| !written.contains(one)) {
        all.retain(|(o, _)| o != option);
        all.push((option.clone(), groups.clone()));
    }
    for (option, _) in written.iter().filter(|(option, _)| !now.iter().any(|(o, _)| o == option)) {
        all.retain(|(o, _)| o != option);
        all.push((option.clone(), vec![]));
    }
    all
}

/// The options that say where the model is. They are no settings.
const PATHS: [&str; 4] = ["--native", "--model", "--pack", "--ple-gguf"];

/// The file that one of these options names. As Strata does, this takes what was set there before what its setup chose.
fn file(config: &Value, model: &Path, options: &[&str]) -> Option<PathBuf> {
    let mut all = set_there(config).into_iter().flat_map(|(_, groups)| groups).chain(groups(&config["args"]));
    let named = all.find(|g| g.len() > 1 && options.contains(&g[0].as_str()))?;
    Some(folder(config, model).join(&named[1]))
}

fn joined(groups: Vec<Vec<String>>) -> String {
    groups.iter().map(|g| g[1..].join(" ")).collect::<Vec<_>>().join(", ")
}

fn given(config: &Value) -> Given {
    let mut all = set_there(config);
    // One of the two ways to calibrate brings the copy up to date, and notes here what it chose.
    let measured = |option: &str| config["calibrated"]["settings"].get(option).is_some();
    let more: Vec<_> = by_option(&config["args"]).into_iter().filter(|(option, _)| measured(option) && !all.iter().any(|(o, _)| o == option)).collect();
    all.extend(more);
    let all = all.into_iter().filter(|(option, _)| !PATHS.contains(&option.as_str()));
    let options = all.map(|(option, groups)| (option[2..].to_string(), Some(groups).filter(|g| !g.is_empty()).map(joined)));
    Given { file: "run config", options: options.collect() }
}

fn config(model: &Path) -> Result<Value, String> {
    let shown = display(model);
    let text = std::fs::read_to_string(model).map_err(|e| format!("The run config {shown} can't be read: {e}."))?;
    let config: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("The run config {shown} is not valid: {e}."))?;
    if config["args"].is_array() { Ok(config) } else { Err(format!("{shown} is no run config of Strata, since it has no \"args\".")) }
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

/// The engine that a start with this run config takes. Its setup writes no path but `component:strata-engine`, or the name of another
/// component for some models. Which engine that is depends on what is installed, on the cards and on the run config. So Strata is
/// asked, which looks for it here as it does at a start.
async fn engine(server: &dyn Server, program: &Path, model: &Path, config: &Value) -> Result<PathBuf, String> {
    let (shown, exe) = (display(model), text(&config["exe"]));
    if exe.rsplit(['/', '\\']).next().is_some_and(|name| name.trim_end_matches(".exe") == "strata-q4-lite") {
        // A start would write a new run config first, and take the main engine.
        let how = format!("strata models move-to-main --config \"{shown}\"");
        return Err(format!("Strata has no engine for the run config {shown} any more. Move the model to the main engine first: {how}"));
    }
    let path = model.to_str().ok_or("The path of the run config has characters that Strata can't be given.")?;
    let out = asked(server, program, &["doctor", "--profile", path, "--output", "json"], &[]).await?;
    // It ends with an error if anything at all is missing. Only the engine matters here, a start says the rest.
    let said = String::from_utf8_lossy(&out.stdout);
    let said = said.find('{').and_then(|at| serde_json::Deserializer::from_str(&said[at..]).into_iter::<Value>().next()?.ok()).unwrap_or_default();
    let parts = said["report"]["components"].as_array();
    let found = parts.and_then(|all| all.iter().find(|c| c["name"] == "engine"));
    let why = found.map_or(&said["error"]["message"], |f| &f["reason"]).as_str();
    let why = why.map(|w| format!(" It says: {}.", w.trim_end_matches('.'))).unwrap_or_default();
    match found.and_then(|f| Some((f["path"].as_str()?, f["status"] == "ok"))) {
        Some((engine, true)) => Ok(folder(config, model).join(engine)),
        Some((_, false)) if exe.starts_with("component:") => {
            let get = if exe == "component:strata-engine" { "strata update" } else { "strata launch" };
            let how = format!("Get it with \"{get}\" or in the app of Strata. This shows what is installed: strata components engine");
            Err(format!("Strata has no engine that works here for the run config {shown}, which wants {exe}.{why} {how}"))
        }
        Some((engine, false)) => Err(format!("The engine {engine} of the run config {shown} can't be started.{why}")),
        None => Err(format!("Strata did not say which engine it would start for the run config {shown}.{why}")),
    }
}

/// The folders where the engine finds its libraries, as Strata puts them first for a start: its own, those that its package names,
/// and those of the run config.
fn libraries(engine: &Path, config: &Value) -> Vec<PathBuf> {
    let own = engine.parent().map(PathBuf::from).unwrap_or_default();
    let package = std::fs::read_to_string(own.join("BUILD.json")).unwrap_or_default();
    let package: Value = serde_json::from_str(package.trim_start_matches('\u{feff}')).unwrap_or_default();
    let names = |from: &Value| from["lib_dirs"].as_array().into_iter().flatten().filter_map(|d| d.as_str().map(PathBuf::from)).collect::<Vec<_>>();
    let beside = names(&package).into_iter().map(|d| own.join(d));
    std::iter::once(own.clone()).chain(beside).chain(names(config)).filter(|d| d.is_absolute() && d.is_dir()).collect()
}

/// The option for the size of a conversation, as the engines for different models call it (`models.py`, `context_flags`). Each of these
/// names will do in `server.json`, see [`Strata::arguments`].
const CONTEXT: [&str; 4] = ["max-context", "max-ctx", "ctx", "context"];

/// All names that look like options. The engine lists them in free text.
fn options_in(help: &str) -> Vec<Vec<String>> {
    let words = help.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')).filter_map(|w| w.strip_prefix("--"));
    let all: BTreeSet<_> = words.map(|w| w.trim_end_matches('-')).filter(|w| w.starts_with(|c: char| c.is_ascii_lowercase())).collect();
    let (context, rest): (Vec<_>, Vec<_>) = all.into_iter().partition(|w| CONTEXT.contains(w));
    let context = context.first().map(|_| CONTEXT.map(String::from).to_vec());
    rest.into_iter().map(|w| vec![w.to_string()]).chain(context).collect()
}

impl Server for Strata {
    fn name(&self) -> &'static str {
        "strata"
    }

    fn ask<'a>(&'a self, program: &'a Path, model: &'a Path) -> BoxFuture<'a, Result<Program, String>> {
        Box::pin(async move {
            let own = config(model)?;
            let version = printed(self, program, &["--version"], &[]).await?;
            // It names the folder that it lies in after the version.
            let build = version.lines().find(|l| l.starts_with("strata ")).map(|l| l.split(" at ").next().unwrap_or(l).trim_end_matches([';', ' ']).to_string());
            let build = build.ok_or("The server did not say which version it is. Is this strata?")?;
            let engine = engine(self, program, model, &own).await?;
            let beside = libraries(&engine, &own);
            let options = options_in(&printed(self, &engine, &["--help"], &beside).await?);
            let mut starts = vec![engine.clone()];
            starts.extend(beside.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().filter_map(|e| Some(e.ok()?.path())).filter(|f| is_library(f)));
            starts.sort();
            let given = given(&own);
            let written = by_option(&own["args"]).into_iter().map(|(option, groups)| (option[2..].to_string(), joined(groups))).collect();
            // Strata only starts the engine, and the run config says how. A result depends on both, and nothing else names them.
            let engine = tokio::task::spawn_blocking(move || crate::home::program(&engine)).await.map_err(|e| e.to_string())??;
            let build = format!("{build}, engine {}, run config {}", &engine.sha256[..12], &stands_for(own)[..12]);
            Ok(Program { build, options, given, written, starts, ..Program::default() })
        })
    }

    fn weights(&self, model: &Path) -> Result<PathBuf, String> {
        let config = config(model)?;
        // `--pack` is a folder with what Strata made from it.
        file(&config, model, &["--native", "--model"]).ok_or("The run config does not name the file of the model.".into())
    }

    /// The table can lie in a file of its own, and the experts in the folder that Strata made from the model.
    fn whole(&self, model: &Path, mut read: Model) -> Model {
        let Ok(config) = config(model) else { return read };
        let parts = self.weights(model).map(|first| gguf::parts(&first)).unwrap_or_default();
        let size = |file: &Path| file.metadata().map_or(0, |m| m.len());
        // A table in the file of the model is not used if another one is named.
        if let Some(table) = file(&config, model, &["--ple-gguf"]).filter(|f| read.table_bytes == 0 && !parts.contains(f)) {
            let bytes = gguf::read(&table).map(|t| t.table_bytes).ok().filter(|b| *b > 0).unwrap_or_else(|| size(&table));
            read.table_bytes = bytes;
            read.bytes += bytes;
        }
        // Where the file of the model has experts, the pack can hold a copy of them. Only one of the two is read.
        if let Some(pack) = file(&config, model, &["--pack"]).filter(|_| !read.experts_inside) {
            read.bytes += size(&pack.join("experts.bin"));
        }
        read
    }

    fn files(&self, model: &Path) -> Result<Vec<PathBuf>, String> {
        let mut all = gguf::parts(&self.weights(model)?);
        // The table can also lie in a file that is no part of the model.
        let table = file(&config(model)?, model, &["--ple-gguf"]).filter(|f| !all.contains(f));
        all.extend(table);
        Ok(all)
    }

    fn held(&self, facts: &Facts, options: &Options) -> u64 {
        let said = |option: &str| facts.program.value(option, options);
        // It reads the table from the disk, or through a cache that the system takes back, unless it is told to keep it in memory.
        let table = if matches!(said("ple-io"), Some("ram" | "anon")) { facts.model.table_bytes } else { 0 };
        let rest = facts.model.bytes - facts.model.table_bytes;
        // On a computer with little memory, the setup lets it read experts from the disk too. So many gigabytes of them stay in memory.
        if let Some(gb) = said("resident-budget-gib").or_else(|| said("ram-experts-gb")).and_then(|v| v.parse::<f64>().ok()) {
            return table + rest.min((gb * 1_073_741_824.0) as u64);
        }
        // Or as many as there is room for, which can be none.
        if ["mmap-experts", "ssd-experts", "resident-experts"].iter().any(|option| said(option).is_some()) { table } else { table + rest }
    }

    fn conversation(&self, facts: &Facts, options: &Options, tokens: u64) -> u64 {
        // How exactly it is kept. The last stands for those with about four bits (`setup.py`, `UD_FIT_KV_BYTES`).
        let share = match facts.program.value("kv", options) {
            None | Some("fp16" | "bf16") => 1.0,
            Some("int8" | "fp8" | "k8v8" | "q8_0" | "auto") => 0.5,
            Some(_) => 0.27,
        };
        (facts.model.token_bytes.unwrap_or(0) as f64 * tokens as f64 * share) as u64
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
        // For the same option, Strata takes these instead of those in `args`. What the run config was made to set stays among them, since
        // Strata treats that in another way than what its setup chose. Our settings replace it, as it takes the first of two at times.
        let there = set_there(&config);
        // The engine only knows the name for the size of a conversation that stands there.
        let context = |name: &str| CONTEXT.contains(&name);
        let called = there.iter().chain(&by_option(&config["args"])).map(|(option, _)| option[2..].to_string()).find(|name| context(name));
        let named = |name: &String| called.as_ref().filter(|_| context(name)).unwrap_or(name).clone();
        let ours: Options = start.options.iter().map(|(name, value)| (named(name), value.clone())).collect();
        let there = there.into_iter().filter(|(option, _)| !ours.contains_key(&option[2..])).flat_map(|(_, groups)| groups.concat());
        let ours = ours.iter().flat_map(|(name, value)| [Some(format!("--{name}")), Some(value.clone()).filter(|v| !v.is_empty())]).flatten();
        config["user_args"] = there.chain(ours).collect();
        // With this copy, Strata would look for changes in `args` again, which would win over our settings.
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
        // These say which Python to use, and where the engines are installed.
        variable.starts_with("STRATA_") && !["STRATA_PYTHON", "STRATA_COMPONENTS_DIR"].contains(&variable)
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
        // The system ends its engine if memory runs out, and Strata itself goes on. This is what it says then (`engines.py`).
        let signs = [
            "killed by signal 9", "out of memory", "expert cache: no room", "no vram is left", "too little free vram", "weight arena failed",
            "weight arena does not fit", "do not fit in this pc's memory", "bad_alloc",
        ];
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
        let all = Strata.arguments(&Start { model: &model, port: 5, options: &options, short: &BTreeSet::new(), scratch: scratch.path() }).unwrap();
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

    /// Q3 and Q20: a result depends on each file, also on a table that lies apart. That is no setting.
    #[test]
    fn all_files_of_a_model_are_named() {
        let dir = tempfile::tempdir().unwrap();
        let model = dir.path().join("strata-m.json");
        let files = |args: Value| {
            std::fs::write(&model, json!({"args": args, "args_written": []}).to_string()).unwrap();
            assert!(given(&config(&model).unwrap()).options.is_empty());
            Strata.files(&model).unwrap()
        };
        let at = |name: &str| dir.path().join(name);
        let parts = [at("m-00001-of-00002.gguf"), at("m-00002-of-00002.gguf")];
        assert_eq!(files(json!(["--native", "m-00001-of-00002.gguf"])), parts);
        assert_eq!(files(json!(["--native", "m-00001-of-00002.gguf", "--ple-gguf", "m-00002-of-00002.gguf"])), parts);
        assert_eq!(files(json!(["--native", "trunk.gguf", "--ple-gguf", "m-00002-of-00002.gguf"])), [at("trunk.gguf"), at("m-00002-of-00002.gguf")]);
    }

    /// Q11: with the paths that the setup writes for a pack that is ready made. It has experts in no other file.
    #[test]
    fn a_table_and_experts_in_files_of_their_own_belong_to_the_size() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let size = |name: &str, bytes: u64| {
            std::fs::create_dir_all(at(name).parent().unwrap()).unwrap();
            std::fs::File::create(at(name)).unwrap().set_len(bytes).unwrap();
        };
        size("pack/experts.bin", 68_000);
        size("ple.gguf", 29_000);
        let model = at("strata-m.json");
        let whole = |more: Value, read: Model| {
            let args = [json!(["--pack", "pack", "--native", "dense.gguf"]), more].iter().flat_map(|a| a.as_array().unwrap().clone()).collect::<Vec<_>>();
            std::fs::write(&model, json!({"args": args}).to_string()).unwrap();
            let m = Strata.whole(&model, read);
            (m.bytes, m.table_bytes)
        };
        let dense = Model { bytes: 6_000, ..Model::default() };
        let table = json!(["--native-dense-gguf", "dense.gguf", "--ple-gguf", "ple.gguf"]);
        assert_eq!(whole(table.clone(), dense.clone()), (6_000 + 29_000 + 68_000, 29_000));
        assert_eq!(whole(json!([]), dense.clone()), (6_000 + 68_000, 0));
        // The file of the model can have both, and the others are copies then, or the same file.
        let all = Model { bytes: 103_000, table_bytes: 29_000, experts_inside: true, ..Model::default() };
        assert_eq!(whole(table, all.clone()), (103_000, 29_000));
        assert_eq!(whole(json!(["--ple-gguf", "dense.gguf"]), Model { table_bytes: 0, ..all }), (103_000, 0));
        // What is not there is not counted.
        std::fs::remove_file(at("pack/experts.bin")).unwrap();
        assert_eq!(whole(json!(["--ple-gguf", "gone.gguf"]), dense), (6_000, 0));
    }

    /// Q15: what somebody or a calibration set in the run config is told, so that a plan can leave it alone. It was refused once.
    #[test]
    fn what_a_run_config_was_made_to_set_is_told_by_name() {
        let args = json!(["--native", "m.gguf", "--spec", "4", "--vram-reserve-mib", 700]);
        let there = |config: Value| -> Vec<String> {
            let given = given(&config);
            assert_eq!(given.file, "run config");
            given.options.iter().map(|(option, value)| format!("{option}={}", value.as_deref().unwrap_or("taken out"))).collect()
        };
        // As the setup writes them, also from before it kept a copy.
        for fine in [json!({"args": args}), json!({"args": args, "args_written": args}), json!({"args": args, "args_written": args, "user_args": []})] {
            assert!(there(fine).is_empty());
        }
        let own = json!(["--spec", "2", "--control-vector-layer-range", "4", 44, "--kv-grow", "--loop-adapter", "a", "--loop-adapter", "b"]);
        let own = json!({"args": args, "args_written": args, "user_args": own});
        assert_eq!(there(own), ["control-vector-layer-range=4 44", "kv-grow=", "loop-adapter=a, b", "spec=2"]);
        // Changed, added and taken out in `args`, by hand or by a calibration. That is newer than what stands in `user_args`.
        let edited = json!(["--native", "m.gguf", "--spec", "2", "--kv-grow"]);
        let edited = json!({"args": edited, "args_written": args, "user_args": ["--spec", "3", "--vram-reserve-mib", "0"]});
        assert_eq!(there(edited), ["kv-grow=", "spec=2", "vram-reserve-mib=taken out"]);
        // This calibration brought the copy up to date.
        let calibrated = json!({"settings": {"--spec": "4"}});
        assert_eq!(there(json!({"args": args, "args_written": args, "calibrated": calibrated})), ["spec=4"]);
        // Where the model is is no setting.
        let moved = json!(["--native", "n.gguf", "--spec", "4", "--vram-reserve-mib", 700, "--pack", "p"]);
        assert!(there(json!({"args": moved, "args_written": args, "user_args": ["--model", "o.gguf"]})).is_empty());
    }

    /// Q15: a start is the same as without the harness, but for what stands in `server.json`.
    #[test]
    fn what_a_run_config_was_made_to_set_is_passed_on_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let model = dir.path().join("strata-m.json");
        let copy = |config: Value, options: &[(&str, &str)]| -> Value {
            std::fs::write(&model, config.to_string()).unwrap();
            let options = options.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect();
            let all = Strata.arguments(&Start { model: &model, port: 5, options: &options, short: &BTreeSet::new(), scratch: dir.path() }).unwrap();
            serde_json::from_str(&std::fs::read_to_string(&all[2]).unwrap()).unwrap()
        };
        let written = json!(["--native", "m.gguf", "--spec", "4", "--mtp"]);
        // The path was corrected, one option was changed, one was added, and one was taken out.
        let args = json!(["--native", "n.gguf", "--spec", "2", "--kv-grow"]);
        let config = json!({"args": args, "args_written": written, "user_args": ["--control-vector-layer-range", "4", "44", "--mtp"]});
        let own = ["--control-vector-layer-range", "4", "44", "--native", "n.gguf", "--spec", "2", "--kv-grow"];
        let same = copy(config.clone(), &[]);
        assert_eq!((&same["user_args"], &same["args"], &same["args_written"]), (&json!(own), &args, &Value::Null));
        assert_eq!(Strata.weights(&model).unwrap(), dir.path().join("n.gguf"));
        // What stands in server.json wins, and Strata finds no second value for it.
        let more = copy(config, &[("prefill", "auto"), ("spec", "3")]);
        assert_eq!(more["user_args"], json!([&own[..5], &["--kv-grow", "--prefill", "auto", "--spec", "3"]].concat()));
        // `user_args` win for the model too.
        copy(json!({"args": args, "user_args": ["--native", "o.gguf"]}), &[]);
        assert_eq!(Strata.weights(&model).unwrap(), dir.path().join("o.gguf"));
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

    /// A folder with a stand-in for Strata, which says that `doctor` found `engine`, and with a run config that names `exe`.
    #[cfg(unix)]
    struct Installed(tempfile::TempDir);

    #[cfg(unix)]
    impl Installed {
        fn write(&self, name: &str, text: &str) {
            let path = self.0.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        }
        /// It ends with an error, as Strata does if anything at all is missing.
        fn finds(&self, engine: Value) {
            let said = json!({"schema_version": 1, "ok": false, "report": {"ok": false, "components": [{"name": "runtime", "status": "missing"}, engine]}});
            let doctor = format!("[ \"$*\" = \"doctor --profile {} --output json\" ] && echo '{said}' && exit 5", self.model().display());
            self.write("bin/strata", &format!("#!/bin/sh\n{doctor}\n[ \"$*\" = --version ] && echo \"strata 1.2 at $0\"\n"));
        }
        fn runs(&self, exe: &str, more: &str) {
            self.write("strata-m.json", &format!(r#"{{"exe": "{exe}", "args": ["--native", "m", {more}}}"#));
        }
        fn model(&self) -> PathBuf {
            self.0.path().join("strata-m.json")
        }
        async fn ask(&self) -> Result<Program, String> {
            Strata.ask(&self.0.path().join("bin/strata"), &self.model()).await
        }
    }

    /// Q3, Q4 and Q20: what Strata starts and how is a part of the build, which every result names.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_build_changes_with_the_engine_and_the_run_config() {
        let w = Installed(tempfile::tempdir().unwrap());
        w.finds(json!({"name": "engine", "status": "ok", "path": "engine/strata"}));
        w.write("engine/strata", "#!/bin/sh\necho usage: --native P --spec N\n");
        let build = async || {
            let p = w.ask().await.unwrap();
            assert!(p.has("spec"));
            p.build
        };
        w.runs("engine/strata", r#""--spec", "4"], "port": 1, "api_key": "a""#);
        let first = build().await;
        assert!(first.starts_with("strata 1.2, engine ") && first.contains(", run config ") && first.len() < 70, "{first}");
        // Neither the port nor a key makes a difference to the speed.
        w.runs("engine/strata", r#""--spec", "4"], "port": 2, "api_key": "b""#);
        assert_eq!(build().await, first);
        w.runs("engine/strata", r#""--spec", "0"]"#);
        let other = build().await;
        assert!(other != first && other.split(", run").next() == first.split(", run").next(), "{other}");
        w.write("engine/libfast.so", "new");
        let newer = build().await;
        assert!(newer != other && newer.split(", run").last() == other.split(", run").last(), "{newer}");
    }

    /// Q3 and Q20: the setup of Strata only names a component. The engine that this means today is a part of the build.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_engine_of_a_component_is_the_one_that_strata_finds() {
        let w = Installed(tempfile::tempdir().unwrap());
        let engine = |version: &str| w.0.path().join(format!("components/strata-engine/{version}/strata"));
        for version in ["1", "2"] {
            // It only runs with the libraries beside it and those that its package and the run config name. On a Mac, no shell sees that.
            let found = format!("Darwin* | *strata-engine/{version}:*/{version}/rocm:*/cuda*");
            let program = format!("#!/bin/sh\ncase $(uname)$LD_LIBRARY_PATH in {found}) echo usage: --native P --spec N ;; *) exit 127 ;; esac\n");
            w.write(&format!("components/strata-engine/{version}/strata"), &program);
            w.write(&format!("components/strata-engine/{version}/BUILD.json"), r#"{"lib_dirs": ["rocm", "gone"]}"#);
            w.write(&format!("components/strata-engine/{version}/rocm/libhip.so"), version);
        }
        w.write("cuda/libcudart.so", "");
        let more = format!(r#""--spec", "4"], "args_written": ["--native", "m", "--spec", "3"], "lib_dirs": ["{}"]"#, w.0.path().join("cuda").display());
        w.runs("component:strata-engine", &more);
        w.finds(json!({"name": "engine", "status": "ok", "path": engine("1")}));
        let first = w.ask().await.unwrap();
        assert!(first.has("spec") && first.in_file("spec") == Some(("spec", Some("4"))), "{first:?}");
        // After an update of Strata, the same run config starts another engine.
        w.write("components/strata-engine/2/libfast.so", "new");
        w.finds(json!({"name": "engine", "status": "ok", "path": engine("2")}));
        // What only the setup chose is told apart from what somebody made different.
        assert!(first.in_file("native").is_none() && first.value("native", &Options::new()) == Some("m"), "{first:?}");
        let second = w.ask().await.unwrap().build;
        assert!(second != first.build && second.split(", run").last() == first.build.split(", run").last(), "{second}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_engine_that_is_not_installed_is_said_with_what_to_do() {
        let w = Installed(tempfile::tempdir().unwrap());
        let path = "component:strata-engine (no engine for this PC)";
        w.finds(json!({"name": "engine", "status": "missing", "path": path, "reason": "strata: its hash is not right"}));
        for (exe, get) in [("component:strata-engine", "strata update"), ("component:strata-hy4", "strata launch")] {
            w.runs(exe, r#""--spec", "4"]"#);
            let why = w.ask().await.unwrap_err();
            assert!([exe, get, "its hash is not right", "strata components engine"].iter().all(|part| why.contains(part)), "{why}");
        }
        // A path is wrong in the run config itself.
        w.finds(json!({"name": "engine", "status": "missing", "path": "/gone/strata"}));
        w.runs("/gone/strata", r#""--spec", "4"]"#);
        let why = w.ask().await.unwrap_err();
        assert!(why.contains("The engine /gone/strata of the run config") && !why.contains("strata update"), "{why}");
        // To ask for this one would make Strata write another run config.
        w.runs("component:strata-q4-lite/strata-q4-lite", r#""--spec", "4"]"#);
        assert!(w.ask().await.unwrap_err().contains("strata models move-to-main --config"));
        // An old Strata, or one that is broken.
        w.write("bin/strata", "#!/bin/sh\necho strata 1.2\n");
        w.runs("component:strata-engine", r#""--spec", "4"]"#);
        assert!(w.ask().await.unwrap_err().contains("did not say which engine"));
    }

    /// Q11 and Q20: the setup writes the size of a conversation as the engine for the model calls it.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_context_that_the_setup_wrote_counts_by_each_of_its_names() {
        let w = Installed(tempfile::tempdir().unwrap());
        w.finds(json!({"name": "engine", "status": "ok", "path": "engine/strata"}));
        for name in ["max-context", "context", "ctx"] {
            w.write("engine/strata", &format!("#!/bin/sh\necho usage: --native P --spec N --{name} N --context-file F\n"));
            let args = format!(r#""--{name}", "131072"]"#);
            w.runs("engine/strata", &format!(r#"{args}, "args_written": ["--native", "m", {args}"#));
            let program = w.ask().await.unwrap();
            assert!(program.given.options.is_empty() && !program.same("max-context", "context-file"), "{program:?}");
            let facts = Facts { program, ..Facts::default() };
            assert_eq!(tokens(&Strata, &facts, &Options::new()), Some(131_072), "{name}");
            // Yours wins by any of them, and the engine gets it by the one that it knows.
            let options = Options::from([("max-context".into(), "4096".into())]);
            assert_eq!(tokens(&Strata, &facts, &options), Some(4096));
            let model = w.model();
            let all = Strata.arguments(&Start { model: &model, port: 5, options: &options, short: &BTreeSet::new(), scratch: w.0.path() }).unwrap();
            let copy: Value = serde_json::from_str(&std::fs::read_to_string(&all[2]).unwrap()).unwrap();
            assert_eq!(copy["user_args"], json!([format!("--{name}"), "4096"]));
        }
    }

    /// Q11: Strata goes on when the system ended its engine, and says so in these words.
    #[test]
    fn an_engine_that_the_system_ended_most_likely_ran_out_of_memory() {
        assert!(Strata.no_memory("the engine stopped unexpectedly (killed by signal 9 (SIGKILL, Killed)): loading"));
        assert!(!Strata.no_memory("the engine stopped unexpectedly (killed by signal 11 (SIGSEGV, Segmentation fault))"));
    }

    /// No variable changes the settings, but Strata has to find what is installed.
    #[test]
    fn a_variable_that_says_where_something_is_reaches_strata() {
        assert!(["STRATA_API_KEY", "STRATA_DF2_HEAD"].iter().all(|v| Strata.is_setting(v)));
        assert!(!["STRATA_PYTHON", "STRATA_COMPONENTS_DIR", "PATH"].iter().any(|v| Strata.is_setting(v)));
    }

    #[test]
    fn options_are_found_in_free_text() {
        let names: Vec<_> = options_in("usage: strata --native P [--spec N] (--kv-grow), see --spec-min-p.\n---- x").concat();
        assert_eq!(names, ["kv-grow", "native", "spec", "spec-min-p"]);
    }
}
