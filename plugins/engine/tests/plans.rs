//! What is planned for many computers, and what the lists of settings have to say.

mod saved;

use misan_plugin_engine::plan::{plan, tries, Now, State};
use misan_plugin_engine::servers::{self, llama::Llama, Aim, Answers, Choice, Facts, Harm, Optimization, Options, Program, Server, Start};
use saved::{all_facts, facts};
use std::ffi::OsString;
use std::path::Path;

fn options(all: &[(&str, &str)]) -> Options {
    all.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect()
}

fn yours(all: &[(&str, &str)]) -> Now {
    Now { yours: options(all), ..Now::default() }
}

/// Q17 and the page of Q19.
#[test]
fn saved_plans_and_the_page_about_settings_are_as_the_code_says() {
    for (path, text) in saved::files() {
        let saved = std::fs::read_to_string(&path).unwrap_or_default().replace("\r\n", "\n");
        let differs = saved.lines().zip(text.lines()).find(|(a, b)| a != b);
        assert!(saved == text, "{} is not up to date: {differs:?}\nLook at the change, and accept it with: cargo run -p misan-plugin-engine --example accept", path.display());
    }
}

/// Q14.
#[test]
fn every_setting_gets_a_reason() {
    for server in servers::all() {
        for (name, facts) in all_facts(server.as_ref()) {
            let p = plan(server.as_ref(), &facts, &Now::default());
            assert_eq!(p.lines.len(), server.optimizations().len(), "{name}");
            assert!(p.lines.iter().all(|l| l.why.len() > 10 && l.why.ends_with('.')), "{p}");
            // The server gets exactly what the plan says it chose.
            let chosen: Options = p.lines.iter().filter(|l| l.state == State::Chosen).map(|l| (l.option.clone(), l.value.clone().unwrap())).collect();
            assert_eq!(chosen, p.options);
        }
    }
}

/// Q13, for plans and for tuning.
#[test]
fn what_can_change_answers_is_neither_set_nor_tried_without_a_yes() {
    for server in servers::all() {
        let server = server.as_ref();
        let can = |option: &str| server.optimizations().iter().any(|o| o.option == option && o.answers == Answers::CanChange);
        for (name, facts) in all_facts(server) {
            let p = plan(server, &facts, &Now::default());
            assert!(!p.options.keys().any(|o| can(o)), "{name}: {p}");
            let none = tries(server, &facts, &Now::default(), &[]);
            assert!(!none.all.iter().any(|t| can(&t.option)), "{name}");
            // Each one needs a yes of its own.
            for one in server.optimizations().iter().filter(|o| o.answers == Answers::CanChange) {
                let with = tries(server, &facts, &Now::default(), &[one.option.into()]);
                assert!(with.all.iter().all(|t| !can(&t.option) || t.option == one.option), "{name}");
            }
        }
    }
    let f = facts(&Llama, 1, 24, 64);
    assert!(tries(&Llama, &f, &Now::default(), &["spec-type".into()]).all.iter().any(|t| t.option == "spec-type"));
}

/// Q15.
#[test]
fn your_own_settings_win_and_the_plan_says_what_they_hold_back() {
    let f = facts(&Llama, 0, 16, 16);
    assert_eq!(plan(&Llama, &f, &Now::default()).options, options(&[("cache-ram", "2048"), ("ctx-size", "65536")]));
    let p = plan(&Llama, &f, &yours(&[("ctx-size", "9000"), ("no-cache-prompt", ""), ("flash-attn", "on")]));
    assert_eq!(p.options, options(&[("ctx-size", "9000"), ("no-cache-prompt", ""), ("flash-attn", "on")]));
    let why = |option: &str| p.lines.iter().find(|l| l.option == option).unwrap().why.clone();
    assert!(why("ctx-size").contains("You set ctx-size 9000, which keeps ctx-size 65536 from being used"));
    assert!(why("cache-ram").contains("Your setting no-cache-prompt keeps it from being used"));
    assert!(why("no-cache-prompt").contains("does harm"));
    // Another name for the same option is yours too.
    let mut short = f.clone();
    short.program.options.iter_mut().find(|o| o[0] == "ctx-size").unwrap().push("c".into());
    assert_eq!(plan(&Llama, &short, &yours(&[("c", "9000")])).options["c"], "9000");
    assert!(!plan(&Llama, &short, &yours(&[("c", "9000")])).options.contains_key("ctx-size"));
    let t = tries(&Llama, &f, &yours(&[("ubatch-size", "256")]), &["ubatch-size".into()]);
    assert!(t.all.iter().all(|t| t.option != "ubatch-size") && t.not.iter().any(|l| l.why.contains("You set ubatch-size 256")));
}

/// Q15: a setting that stands in the way does so under each of its names, but not where it says the opposite.
#[test]
fn a_setting_in_the_way_counts_by_all_of_its_names() {
    let mut f = facts(&Llama, 0, 16, 16);
    f.program.options.retain(|o| o[0] != "no-cache-prompt");
    f.program.options.extend([vec!["b".into(), "batch-size".into()], vec!["cache-prompt".into(), "no-cache-prompt".into()]]);
    for name in ["b", "batch-size"] {
        let t = tries(&Llama, &f, &yours(&[(name, "512")]), &["ubatch-size".into()]);
        assert!(t.all.iter().all(|t| t.option != "ubatch-size"), "{name}");
        assert!(t.not.iter().any(|l| l.option == "ubatch-size" && l.why.contains(&format!("Your setting {name} 512 keeps it from being used"))), "{name}");
    }
    assert!(plan(&Llama, &f, &yours(&[("cache-prompt", "")])).options.contains_key("cache-ram"));
    assert!(!plan(&Llama, &f, &yours(&[("no-cache-prompt", "")])).options.contains_key("cache-ram"));
}

/// Q3: a key is in no text that people pass on.
#[test]
fn a_plan_does_not_show_a_key() {
    let mut f = facts(&Llama, 0, 16, 16);
    f.program.options.extend([vec!["api-key".into()], vec!["api-key-file".into()], vec!["hft".into(), "hf-token".into()]]);
    let p = plan(&Llama, &f, &yours(&[("api-key", "abc-1"), ("hft", "abc-2"), ("api-key-file", "/my/keys")]));
    let text = p.to_string();
    assert!(!text.contains("abc") && text.contains("api-key (hidden)") && text.contains("hft (hidden)") && text.contains("/my/keys"), "{text}");
    // The server gets it all the same.
    assert_eq!(p.options["api-key"], "abc-1");
}

/// Q16.
#[test]
fn an_option_that_the_build_does_not_have_is_declined() {
    for server in servers::all() {
        let server = server.as_ref();
        for (name, mut facts) in all_facts(server) {
            facts.program = Program { build: "old".into(), options: vec![vec!["port".into()]] };
            let p = plan(server, &facts, &Now::default());
            assert!(p.options.is_empty() && p.lines.iter().all(|l| l.state == State::Declined && l.why.contains("does not have it")), "{name}: {p}");
            let also: Vec<_> = server.optimizations().iter().map(|o| o.option.to_string()).collect();
            assert!(tries(server, &facts, &Now::default(), &also).all.is_empty());
        }
    }
}

/// Q10.
#[test]
fn what_does_harm_is_never_chosen_or_tried_and_the_reason_is_shown() {
    for server in servers::all() {
        let server = server.as_ref();
        let also: Vec<_> = server.optimizations().iter().map(|o| o.option.to_string()).collect();
        for (name, facts) in all_facts(server) {
            let t = tries(server, &facts, &Now::default(), &also);
            assert!(!t.all.iter().any(|t| server.harms().iter().any(|h| h.is(&t.option, &t.value))), "{name}");
            assert!(server.harms().iter().all(|h| t.not.iter().any(|l| l.option == h.option && l.why.contains(h.why))), "{name}");
            let p = plan(server, &facts, &Now::default());
            assert!(!p.options.iter().any(|(o, v)| server.harms().iter().any(|h| h.is(o, v))), "{name}");
        }
    }
}

/// A server whose list has something wrong with each entry.
struct Careless;

const NOTHING: Optimization = Optimization {
    option: "",
    what: "",
    answers: Answers::Same,
    aim: Aim::Read,
    evidence: &["x"],
    review: "",
    blocked_by: &[],
    choose: |_| Choice::set(1, "It is good."),
    tries: |_| vec!["1".into(), "2".into()],
};

impl Server for Careless {
    fn name(&self) -> &'static str {
        "careless"
    }
    fn ask<'a>(&'a self, _: &'a Path, _: &'a Path) -> futures::future::BoxFuture<'a, Result<Program, String>> {
        unreachable!()
    }
    fn context(&self) -> &'static str {
        "size"
    }
    fn optimizations(&self) -> &'static [Optimization] {
        &[
            Optimization { option: "good", ..NOTHING },
            Optimization { option: "unproven", evidence: &[], ..NOTHING },
            Optimization { option: "harmful", ..NOTHING },
            Optimization { option: "changing", answers: Answers::CanChange, ..NOTHING },
        ]
    }
    fn harms(&self) -> &'static [Harm] {
        &[Harm { option: "harmful", values: &["1"], why: "It breaks things." }]
    }
    fn arguments(&self, _: &Start) -> Result<Vec<OsString>, String> {
        unreachable!()
    }
    fn is_setting(&self, _: &str) -> bool {
        false
    }
    fn ready(&self, _: u16) -> futures::future::BoxFuture<'_, bool> {
        unreachable!()
    }
    fn no_memory(&self, _: &str) -> bool {
        false
    }
}

/// Q10, Q13 and Q18, also if a list is wrong.
#[test]
fn a_mistake_in_a_list_does_not_set_anything() {
    let facts = Facts { program: Program { build: "1".into(), options: ["good", "unproven", "harmful", "changing"].map(|o| vec![o.into()]).to_vec() }, ..Facts::default() };
    let p = plan(&Careless, &facts, &Now::default());
    assert_eq!(p.options, options(&[("good", "1")]));
    let t = tries(&Careless, &facts, &Now::default(), &["unproven".into(), "harmful".into()]);
    let all: Vec<_> = t.all.iter().map(|t| format!("{} {}", t.option, t.value)).collect();
    assert_eq!(all, ["good 1", "good 2", "harmful 2"]);
    assert!(t.not.iter().any(|l| l.option == "unproven" && l.why.contains("Nothing in the repository shows")));
}

/// Q24: a plan keeps what was tuned, and leaves out what you took out.
#[test]
fn a_plan_keeps_what_was_tuned_and_leaves_out_what_you_took_out() {
    let f = facts(&Llama, 0, 16, 16);
    let now = Now { tuned: options(&[("ubatch-size", "2048")]), taken_out: vec!["cache-ram".into()], ..Now::default() };
    let p = plan(&Llama, &f, &now);
    assert_eq!(p.options, options(&[("ctx-size", "65536"), ("ubatch-size", "2048")]));
    assert!(p.lines.iter().any(|l| l.option == "cache-ram" && l.why.contains("You took it out")));
}

/// Q24: what was tuned for another model or computer goes, and the plan says so.
#[test]
fn what_tuning_would_not_try_any_more_does_not_count() {
    let mut f = facts(&Llama, 0, 16, 16);
    let tuned = |all: &[(&str, &str)]| Now { tuned: options(all), ..Now::default() };
    // The server does not start with this if the model has no layers for it.
    let guessed = tuned(&[("spec-type", "draft-mtp")]);
    f.model.guesses = true;
    assert_eq!(plan(&Llama, &f, &guessed).options["spec-type"], "draft-mtp");
    f.model.guesses = false;
    let p = plan(&Llama, &f, &guessed);
    assert!(!p.options.contains_key("spec-type"));
    let why = |p: &misan_plugin_engine::plan::Plan, option: &str| p.lines.iter().find(|l| l.option == option).unwrap().why.clone();
    assert!(why(&p, "spec-type").starts_with("Tuning once found spec-type draft-mtp faster, but would not try it with this model and computer."), "{p}");
    // Half of the model was beside the card. On a larger card, the processor has nothing to do.
    let threads = tuned(&[("threads", "6"), ("threads-batch", "8")]);
    let p = plan(&Llama, &facts(&Llama, 2, 16, 32), &threads);
    assert_eq!((&p.options["threads"], &p.options["threads-batch"]), (&"6".to_string(), &"8".to_string()));
    let p = plan(&Llama, &facts(&Llama, 2, 48, 32), &threads);
    assert!(!p.options.contains_key("threads") && !p.options.contains_key("threads-batch"), "{p}");
    // It only came along with the other one, so it goes with it.
    let p = plan(&Llama, &facts(&Llama, 2, 16, 32), &tuned(&[("threads-batch", "8")]));
    assert!(!p.options.contains_key("threads-batch"), "{p}");
}

/// Q6: with fewer threads that write, as many as before still read, unless somebody said how many.
#[test]
fn the_threads_that_read_stay_as_they_are_while_those_that_write_change() {
    let f = facts(&Llama, 2, 16, 32);
    let with = |now: &Now| -> Vec<Options> { tries(&Llama, &f, now, &[]).all.into_iter().filter(|t| t.option == "threads").map(|t| t.with).collect() };
    let eight = options(&[("threads-batch", "8")]);
    assert_eq!(with(&Now::default()), [eight.clone(), eight]);
    let nothing = [Options::new(), Options::new()];
    assert_eq!(with(&yours(&[("threads-batch", "5")])), nothing);
    assert_eq!(with(&Now { tuned: options(&[("threads-batch", "16")]), ..Now::default() }), nothing);
    assert_eq!(with(&Now { taken_out: vec!["threads-batch".into()], ..Now::default() }), nothing);
    let mut old = f.clone();
    old.program.options.retain(|o| o[0] != "threads-batch");
    assert!(tries(&Llama, &old, &Now::default(), &[]).all.iter().all(|t| t.with.is_empty()));
}

/// Q6: more threads than cores only make sense where a core works on two at once.
#[test]
fn reading_is_tried_with_all_threads_of_the_processor_if_there_are_more_than_cores() {
    let mut f = facts(&Llama, 2, 16, 32);
    let mut read = |cores, threads| -> Vec<String> {
        (f.computer.cores, f.computer.threads) = (Some(cores), threads);
        tries(&Llama, &f, &Now::default(), &[]).all.into_iter().filter(|t| t.option == "threads-batch").map(|t| t.value).collect()
    };
    assert_eq!(read(8, Some(16)), ["16"]);
    // Some of the cores do two at once, the others don't.
    assert_eq!(read(24, Some(32)), ["32"]);
    assert!(read(8, Some(8)).is_empty() && read(8, None).is_empty());
}

/// Q17: what `--fit` wants to see free is free, also with a desktop on the card.
#[test]
fn a_context_leaves_room_for_the_desktop() {
    let mut f = facts(&Llama, 0, 16, 32);
    f.model.bytes = 6_144 * 1_048_576;
    let size: u64 = plan(&Llama, &f, &Now::default()).options["ctx-size"].parse().unwrap();
    let held = 6_144 + size * f.model.token_bytes.unwrap() / 1_048_576;
    // 1 GB each for the desktop and the work, and 1 GB that stays free.
    assert!(size >= 32_768 && held + 3 * 1024 <= 16 * 1024, "{size} tokens and the model take {held} MB");
}

/// Q18 and Q32.
#[test]
fn every_optimization_has_evidence_that_is_there_and_a_date_that_has_not_passed() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let today = jiff::ZonedDateTime::now().date();
    for server in servers::all() {
        for o in server.optimizations() {
            assert!(!o.what.is_empty() && !o.evidence.is_empty(), "{} has no label or no evidence", o.option);
            let review: jiff::civil::Date = o.review.parse().unwrap_or_else(|e| panic!("{}: {e}", o.option));
            assert!(review >= today, "See whether what is said about {} {} still holds, then set a new date. The old one was {review}.", server.name(), o.option);
            for e in o.evidence {
                let (file, heading) = e.split_once('#').unwrap_or_else(|| panic!("{e} names no heading"));
                let text = std::fs::read_to_string(here.join(file)).unwrap_or_else(|x| panic!("{file}: {x}"));
                let (_, after) = text.split_once(&format!("\n## {heading}\n")).unwrap_or_else(|| panic!("{file} has no heading {heading}"));
                assert!(after.split("\n## ").next().is_some_and(|t| t.trim().len() > 80), "{e} says nothing");
            }
        }
    }
}

fn sources(folder: &Path) -> Vec<(String, String)> {
    let all = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path());
    all.flat_map(|p| if p.is_dir() { sources(&p) } else { vec![(p.to_string_lossy().replace('\\', "/"), std::fs::read_to_string(&p).unwrap())] }).collect()
}

/// Q19.
#[test]
fn no_setting_of_the_harness_is_an_environment_variable() {
    for (path, text) in sources(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src")) {
        for word in ["env::var(", "env::var_os(", "MISAN_"] {
            assert!(!text.contains(word), "{path} has {word}");
        }
        // Once, to leave out those that would change the settings of the server.
        assert_eq!(text.matches("vars_os()").count(), path.ends_with("servers/mod.rs") as usize, "{path}");
    }
}

/// Q36: only the file of a server and the list of all name it.
#[test]
fn nothing_but_its_own_file_knows_a_server_by_name() {
    for (path, text) in sources(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src")) {
        if path.contains("/servers/") {
            continue;
        }
        let text = text.to_lowercase();
        assert!(!text.contains("llama") && !text.contains("strata"), "{path} names a server");
    }
}
