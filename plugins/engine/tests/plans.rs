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
