//! What is planned for many computers, and what the lists of settings have to say.

mod saved;

use misan_plugin_engine::plan::{plan, tries, Now, State};
use misan_plugin_engine::servers::{self, llama::Llama, strata::Strata, Aim, Answers, Choice, Facts, Given, Harm, Optimization, Options, Program, Server, Start};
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

/// Q14: the size counts for all conversations together, unless they share it.
#[test]
fn a_size_for_several_conversations_is_planned_for_each() {
    let f = facts(&Llama, 0, 16, 16);
    let size = |all: &[(&str, &str)]| {
        let p = plan(&Llama, &f, &yours(all));
        let why = p.lines.iter().find(|l| l.option == "ctx-size").unwrap().why.clone();
        (p.options.get("ctx-size").and_then(|v| v.parse::<u64>().ok()), why)
    };
    let one = size(&[]).0.unwrap();
    let (four, why) = size(&[("parallel", "4")]);
    let each = four.unwrap() / 4;
    assert!(each >= 4096 && each <= one && why.contains(&format!("4 conversations, so each has room for {each} tokens")), "{four:?} {why}");
    assert_eq!(size(&[("parallel", "1")]).0, Some(one));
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

/// Q15: the same value under another name is what the plan would set, so nothing is held back.
#[test]
fn what_you_set_by_another_name_is_not_said_to_hold_back_the_same_value() {
    let mut f = facts(&Llama, 0, 16, 16);
    for (long, short) in [("ctx-size", "c"), ("cache-ram", "cram")] {
        f.program.options.iter_mut().filter(|o| o[0] == long).for_each(|o| o.push(short.into()));
    }
    let why = |all: &[(&str, &str)]| -> Vec<String> { plan(&Llama, &f, &yours(all)).lines.into_iter().filter(|l| l.state == State::Yours).map(|l| l.why).collect() };
    assert_eq!(why(&[("c", "65536"), ("cram", "2048")]), ["You set c 65536.", "You set cram 2048."]);
    assert!(why(&[("c", "9000")])[0].starts_with("You set c 9000, which keeps ctx-size 65536 from being used."));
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
            facts.program = Program { build: "old".into(), options: vec![vec!["port".into()]], ..Program::default() };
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
            assert!(!t.all.iter().any(|t| server.harms().iter().any(|h| h.is(&facts.program, &t.option, &t.value))), "{name}");
            assert!(server.harms().iter().all(|h| t.not.iter().any(|l| l.option == h.option && l.why.contains(h.why))), "{name}");
            let p = plan(server, &facts, &Now::default());
            assert!(!p.options.iter().any(|(o, v)| server.harms().iter().any(|h| h.is(&facts.program, o, v))), "{name}");
        }
    }
}

/// Q10: the reason is shown whichever name of the option you use, but not for one that turns the harm off.
#[test]
fn what_does_harm_is_known_by_all_of_its_names() {
    let mut f = facts(&Llama, 0, 16, 16);
    f.program.options.retain(|o| !["cache-disk", "agent", "no-cache-prompt"].contains(&o[0].as_str()));
    let names = [&["cdisk", "cache-disk"][..], &["ag", "agent", "no-ag", "no-agent"], &["cache-prompt", "no-cache-prompt"]];
    f.program.options.extend(names.map(|all| all.iter().map(|n| n.to_string()).collect()));
    let harm = |name: &str| plan(&Llama, &f, &yours(&[(name, "")])).lines.iter().any(|l| l.option == name && l.why.contains("does harm"));
    assert!(["cdisk", "cache-disk", "ag", "agent", "no-cache-prompt"].iter().all(|n| harm(n)));
    assert!(!["no-ag", "no-agent", "cache-prompt"].iter().any(|n| harm(n)));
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
    choose: |_, _| Choice::set(1, "It is good."),
    tries: |_, _| vec!["1".into(), "2".into()],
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
    let facts = Facts { program: Program { build: "1".into(), options: ["good", "unproven", "harmful", "changing"].map(|o| vec![o.into()]).to_vec(), ..Program::default() }, ..Facts::default() };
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
    // Q14: only the first of the two was compared with something.
    assert_eq!(why(&p, "threads"), "Tuning found it faster on this computer, and you applied it.");
    assert_eq!(why(&p, "threads-batch"), "It was set along with threads, so that nothing else changes with that.");
    let p = plan(&Llama, &facts(&Llama, 2, 48, 32), &threads);
    assert!(!p.options.contains_key("threads") && !p.options.contains_key("threads-batch"), "{p}");
    // It only came along with the other one, so it goes with it.
    let p = plan(&Llama, &facts(&Llama, 2, 16, 32), &tuned(&[("threads-batch", "8")]));
    assert!(!p.options.contains_key("threads-batch"), "{p}");
}

/// Q24: what came along with a setting is needed as long as that one is set at all, whoever chose its value.
#[test]
fn what_came_along_stays_when_you_change_the_setting_that_it_came_with() {
    let f = facts(&Llama, 2, 16, 32);
    let edited = Now { yours: options(&[("threads", "5")]), tuned: options(&[("threads-batch", "8")]), ..Now::default() };
    let p = plan(&Llama, &f, &edited);
    assert_eq!(p.options.get("threads-batch").map(String::as_str), Some("8"), "{p}");
    // By any of its names.
    let p = plan(&Llama, &f, &Now { yours: options(&[("t", "5")]), ..edited.clone() });
    assert_eq!(p.options.get("threads-batch"), None, "the made up build knows no short names: {p}");
    let mut short = f.clone();
    short.program.options.iter_mut().filter(|o| o[0] == "threads").for_each(|o| o.push("t".into()));
    let p = plan(&Llama, &short, &Now { yours: options(&[("t", "5")]), ..edited.clone() });
    assert_eq!(p.options.get("threads-batch").map(String::as_str), Some("8"), "{p}");
    // On a larger card, the processor has nothing to do, so it does not count there.
    let larger = plan(&Llama, &facts(&Llama, 2, 48, 32), &edited);
    assert!(!larger.options.contains_key("threads-batch") && larger.to_string().contains("only set along with threads, which tuning would not try"), "{larger}");
    // Without the other one, that is the reason, and not that it was once faster.
    let alone = plan(&Llama, &f, &Now { yours: Options::new(), ..edited });
    assert!(alone.to_string().contains("only set along with threads, which is not set any more"), "{alone}");
}

/// Facts with what a file of the server itself was made to set.
fn given(mut facts: Facts, all: &[(&str, Option<&str>)]) -> Facts {
    facts.program.given = Given { file: "run config", options: all.iter().map(|(n, v)| (n.to_string(), v.map(String::from))).collect() };
    facts
}

/// Q15: what the server itself was made to set is shown, and neither replaced nor tried.
#[test]
fn what_a_file_of_the_server_sets_stays_and_is_shown() {
    let there = [("spec", Some("4")), ("conversation-spill-mib", None), ("lookup-chain", Some("3")), ("kv-grow", Some("")), ("hf-token", Some("abc-1"))];
    let f = given(facts(&Strata, 0, 24, 32), &there);
    // Not even if it was tuned before.
    let tuned = Now { tuned: options(&[("spec", "3")]), ..Now::default() };
    let p = plan(&Strata, &f, &tuned);
    assert_eq!(p.options, Options::new(), "{p}");
    let text = p.to_string();
    for part in [
        "given   spec 4: The run config sets spec 4, so it stays.\n",
        "given   conversation-spill-mib: conversation-spill-mib was taken out of the run config, so it stays out.\n",
        "given   lookup-chain 3: The run config sets lookup-chain 3, so it stays. But it does harm: ",
        "given   kv-grow: The run config sets kv-grow, so it stays.",
        "given   hf-token (hidden): The run config sets hf-token (hidden), so it stays.",
    ] {
        assert!(text.contains(part), "{part} is not in\n{text}");
    }
    let t = tries(&Strata, &f, &tuned, &["spec".into(), "prefill".into()]);
    assert!(t.all.iter().all(|t| t.option == "prefill") && !t.all.is_empty());
    assert!(t.not.iter().any(|l| l.option == "spec" && l.state == State::Given && l.why == "The run config sets spec 4, so nothing else is tried."));
}

/// Q15: what you set in `server.json` is nearer to you than a file that the server wrote.
#[test]
fn your_setting_wins_over_the_one_in_a_file_of_the_server_and_the_plan_says_that_it_stands_in_both() {
    let f = given(facts(&Strata, 0, 24, 32), &[("spec", Some("4")), ("kv-grow", None), ("prefill", Some("auto"))]);
    let p = plan(&Strata, &f, &yours(&[("spec", "3"), ("kv-grow", ""), ("prefill", "auto")]));
    assert_eq!((p.options["spec"].as_str(), p.options["prefill"].as_str(), p.options["kv-grow"].as_str()), ("3", "auto", ""));
    let why = |option: &str| p.lines.iter().filter(|l| l.option == option).map(|l| (l.state, l.why.as_str())).collect::<Vec<_>>();
    assert_eq!(why("spec"), [(State::Yours, "You set spec 3. The run config sets spec 4, but yours wins.")]);
    assert_eq!(why("prefill"), [(State::Yours, "You set prefill auto. The run config sets it too.")]);
    let [(State::Yours, said)] = why("kv-grow")[..] else { panic!("{p}") };
    assert!(said.ends_with(" kv-grow was taken out of the run config, but yours wins."), "{said}");
}

/// Q14 and Q15: a setting in a file of the server counts for all others as one of yours does.
#[test]
fn a_setting_in_a_file_of_the_server_counts_for_the_others() {
    let first = facts(&Llama, 2, 16, 32);
    let batch = options(&[("threads-batch", "8")]);
    let with = |f: &Facts| tries(&Llama, f, &Now::default(), &[]).all.into_iter().find(|t| t.option == "threads").unwrap().with;
    assert_eq!((with(&first), with(&given(first.clone(), &[("threads-batch", Some("5"))]))), (batch.clone(), Options::new()));
    // What came along with a setting stays with it here as well.
    let tuned = Now { tuned: batch, ..Now::default() };
    assert!(plan(&Llama, &given(first.clone(), &[("threads", Some("5"))]), &tuned).options.contains_key("threads-batch"));
    assert!(!plan(&Llama, &given(first.clone(), &[("threads", None)]), &tuned).options.contains_key("threads-batch"));
    // One that rules another one out does so from there, but not once it was taken out.
    let mut f = first.clone();
    f.program.options.push(vec!["no-cache-prompt".into()]);
    let cache = |f: &Facts| plan(&Llama, f, &Now::default()).lines.into_iter().find(|l| l.option == "cache-ram").unwrap();
    assert_eq!(cache(&given(f.clone(), &[("no-cache-prompt", Some(""))])).why, "The setting no-cache-prompt in the run config keeps it from being used.");
    assert_eq!(cache(&given(f.clone(), &[("no-cache-prompt", None)])), cache(&f));
    // The memory for a start depends on the context, wherever it is set.
    let need = |f: &Facts, own: &[(&str, &str)]| servers::need_mb(&Llama, f, &options(own)).unwrap();
    let large = given(first.clone(), &[("ctx-size", Some("40000"))]);
    assert_eq!(need(&large, &[]), need(&first, &[("ctx-size", "40000")]));
    assert!(need(&large, &[]) > need(&first, &[]) && need(&large, &[("ctx-size", "4096")]) == need(&first, &[]));
    // Also if only the setup of the server chose it, unless somebody took it out or set another one there since.
    let mut chosen = first.clone();
    chosen.program.written = options(&[("ctx-size", "40000")]);
    assert_eq!(need(&chosen, &[]), need(&large, &[]));
    assert!(need(&chosen, &[("ctx-size", "4096")]) == need(&first, &[]) && need(&given(chosen.clone(), &[("ctx-size", None)]), &[]) == need(&first, &[]));
    assert_eq!(need(&given(chosen, &[("ctx-size", Some("50000"))]), &[]), need(&first, &[("ctx-size", "50000")]));
}

/// Q15: what only the setup of a server chose is no wish of yours. Tuning may change it, but need not try what is there already.
#[test]
fn what_the_setup_of_a_server_chose_is_free_to_change() {
    let mut f = facts(&Strata, 0, 24, 32);
    f.program.written = options(&[("spec", "4"), ("conversation-spill-mib", "100")]);
    let p = plan(&Strata, &f, &Now::default());
    assert_eq!(p.options, options(&[("conversation-spill-mib", "0")]), "{p}");
    let all: Vec<_> = tries(&Strata, &f, &Now::default(), &["spec".into()]).all.into_iter().map(|t| t.value).collect();
    assert_eq!(all, ["3"]);
}

const MB: u64 = 1_048_576;

/// Q11: a table that stays on the disk needs no memory. Which one does depends on the server and its settings.
#[test]
fn a_part_of_the_model_that_stays_on_the_disk_needs_no_memory() {
    let need = |server: &dyn Server, f: &Facts, own: &[(&str, &str)]| servers::need_mb(server, f, &options(own)).unwrap();
    // The sizes of a real one.
    let mut f = facts(&Strata, 0, 12, 48);
    (f.model.bytes, f.model.table_bytes, f.model.token_bytes) = (66_423_878_624, 28_800_138_400, Some(26_624));
    let rest = (66_423_878_624 - 28_800_138_400) / MB;
    let about = |mb: u64, model: u64| (model + 512..model + 700).contains(&mb);
    assert!(about(need(&Strata, &f, &[]), rest), "{}", need(&Strata, &f, &[]));
    assert!(about(need(&Strata, &f, &[("ple-io", "mmap")]), rest));
    // It is held if you or the setup say so.
    f.program.written = options(&[("ple-io", "ram")]);
    assert!(about(need(&Strata, &f, &[]), 66_423_878_624 / MB) && about(need(&Strata, &f, &[("ple-io", "direct")]), rest));
    // Where the setup made it read experts from the disk too, only those count that it keeps.
    f.program.written = options(&[("resident-budget-gib", "20")]);
    assert!(about(need(&Strata, &f, &[]), 20 * 1024) && about(need(&Strata, &f, &[("resident-budget-gib", "900")]), rest));
    f.program.written = options(&[("mmap-experts", "")]);
    assert!(about(need(&Strata, &f, &[]), 0));

    let mut f = Facts { program: facts(&Llama, 0, 12, 48).program, ..f };
    assert!(about(need(&Llama, &f, &[]), 66_423_878_624 / MB), "this build can't leave it there");
    f.program.options.push(vec!["lzm".into(), "lazy-mode".into()]);
    assert!(about(need(&Llama, &f, &[]), rest) && about(need(&Llama, &f, &[("lzm", "off")]), 66_423_878_624 / MB));
    // By itself, it only does that with a large one.
    f.model.table_bytes = 3 << 30;
    assert!(about(need(&Llama, &f, &[]), 66_423_878_624 / MB) && about(need(&Llama, &f, &[("lazy-mode", "on")]), 66_423_878_624 / MB - 3072));
}

/// Q11: the setup of a server can choose how exactly a conversation is kept.
#[test]
fn a_conversation_that_is_kept_less_exactly_needs_less_memory() {
    let mut f = facts(&Strata, 0, 24, 32);
    let need = |f: &Facts, own: &[(&str, &str)]| servers::need_mb(&Strata, f, &options(own)).unwrap() - 4_693 - 512;
    f.program.written = options(&[("max-context", "32768"), ("kv", "int8")]);
    assert_eq!((need(&f, &[]), need(&f, &[("kv", "fp16")])), (2048, 4096));
    assert!(need(&f, &[("kv", "q4_0")]) < 1200);
}

/// What a plan leaves for the system and all other programs, and what the server keeps of earlier prompts unless it is told otherwise.
const SYSTEM_MB: u64 = 4_096;
const PROMPTS_MB: u64 = 8_192;

/// Q14: earlier prompts only fill the memory after the start, so no start would show that they don't fit.
#[test]
fn earlier_prompts_only_get_what_the_model_and_a_conversation_leave() {
    let left = |f: &Facts, own: &[(&str, &str)]| {
        let p = plan(&Llama, f, &yours(own));
        let size: u64 = p.options.get("ctx-size").map_or(16_384, |v| v.parse().unwrap());
        let held = f.model.bytes / MB + size * f.model.token_bytes.unwrap() / MB;
        let cards: u64 = f.computer.cards.iter().flatten().map(|c| c.memory_mb - 3072).sum();
        let keeps = p.options.get("cache-ram").map_or(PROMPTS_MB, |v| v.parse().unwrap());
        (f.computer.memory_mb.unwrap().saturating_sub(SYSTEM_MB + held.saturating_sub(cards)), keeps, p)
    };
    for (name, f) in all_facts(&Llama).iter().filter(|(_, f)| f.model.bytes > 0) {
        let (left, keeps, p) = left(f, &[]);
        assert!(keeps <= left, "{name}: {left} MB are left\n{p}");
        // No more than a computer of this size had before, and all of it where there is room.
        assert!(keeps <= f.computer.memory_mb.unwrap() / 4 && (left < PROMPTS_MB || keeps >= 2048), "{name}: {left} MB are left\n{p}");
    }
    // This one was said to be fine once, with 34438 MB in use on a computer with 32768 MB.
    let f = facts(&Llama, 2, 0, 32);
    let (_, keeps, p) = left(&f, &[]);
    let why = "but the model, a conversation and the system leave only 2426 MB of the 32768 MB of this computer.";
    assert!(p.options["ctx-size"] == "16384" && keeps == 2048 && p.to_string().contains(why), "{p}");
    // A longer conversation of yours leaves less.
    let (_, keeps, p) = left(&f, &[("ctx-size", "30000")]);
    assert!(keeps == 0 && p.to_string().contains("leave less than 1024 MB of the 32768 MB"), "{p}");
    assert_eq!(left(&f, &[("ctx-size", "4096")]).1, 5120);
}

/// Q11, Q14 and Q15: what you keep off the card is not there, whichever way you say it.
#[test]
fn layers_that_you_keep_off_the_card_are_not_counted_as_on_it() {
    let mut f = facts(&Llama, 0, 24, 16);
    f.program.options.iter_mut().filter(|o| o[0] == "n-gpu-layers").for_each(|o| o.extend(["ngl".into(), "gpu-layers".into()]));
    f.program.options.extend([vec!["dev".into(), "device".into()], vec!["n-cpu-ffn".into()]]);
    let none = facts(&Llama, 0, 0, 16);
    let without = plan(&Llama, &none, &Now::default()).options;
    let size = |p: &misan_plugin_engine::plan::Plan| p.options["ctx-size"].clone();
    let threads = |f: &Facts, now: &Now| tries(&Llama, f, now, &[]).all.into_iter().filter(|t| t.option.starts_with("threads")).count();
    // By any of its names, and also if a file of the server says it, whoever chose it there.
    let mut written = f.clone();
    written.program.written = options(&[("n-gpu-layers", "0")]);
    let cases = [
        (f.clone(), &[("n-gpu-layers", "0")][..]),
        (f.clone(), &[("ngl", "0")]),
        (f.clone(), &[("gpu-layers", "0")]),
        (f.clone(), &[("dev", "none")]),
        (given(f.clone(), &[("ngl", Some("0"))]), &[]),
        (written, &[]),
    ];
    for (f, own) in &cases {
        let now = yours(own);
        let p = plan(&Llama, f, &now);
        let chosen: Options = p.options.iter().filter(|(n, _)| !now.yours.contains_key(*n)).map(|(n, v)| (n.clone(), v.clone())).collect();
        assert_eq!(chosen, without, "{p}");
        assert!(!p.to_string().contains("fits on the card") && !p.to_string().contains("The whole model is on the card"), "{p}");
        assert_eq!(threads(f, &now), 3);
        assert_eq!(Llama.on_cards(f, &now.yours), 0.0);
    }
    // All of it fits, unless you keep a part off. The end of the model counts as a layer, so with 32 the first one stays off.
    for (own, all) in [("20", false), ("32", false), ("33", true), ("999", true), ("-1", true), ("auto", true), ("all", true)] {
        let now = yours(&[("ngl", own)]);
        let p = plan(&Llama, &f, &now);
        assert_eq!((size(&p) == "131072", threads(&f, &now) == 0), (all, all), "{own}: {p}");
        assert_eq!(Llama.on_cards(&f, &now.yours) == 1.0, all);
    }
    assert!((Llama.on_cards(&f, &options(&[("ngl", "11")])) - 1.0 / 3.0).abs() < 1e-9);
    // With 11 of 33, no more than a third of the model and its conversation is there, although there is room for more.
    let mut large = facts(&Llama, 3, 48, 32);
    large.model.layers = Some(32);
    large.program = f.program.clone();
    assert!(plan(&Llama, &large, &Now::default()).options.contains_key("ctx-size"));
    let p = plan(&Llama, &large, &yours(&[("ngl", "11")]));
    assert!(!p.options.contains_key("ctx-size") && p.to_string().contains("don't fit into the memory"), "{p}");

    // A mixture has nothing to keep on a card that you keep free, and one whose experts you keep off is not all on the card.
    let mut mixture = facts(&Llama, 1, 12, 32);
    mixture.program = f.program.clone();
    mixture.program.options.extend([vec!["cmoe".into(), "cpu-moe".into()], vec!["ncmoe".into(), "n-cpu-moe".into()]]);
    let fit = |now: &Now| tries(&Llama, &mixture, now, &["moe-cache-fit".into()]).all.iter().any(|t| t.option == "moe-cache-fit");
    assert!(fit(&Now::default()) && fit(&yours(&[("ngl", "20")])) && !fit(&yours(&[("ngl", "0")])));
    assert!(plan(&Llama, &mixture, &yours(&[("ngl", "0")])).to_string().contains("Your settings keep all of the model off the card."));
    mixture.computer.cards.iter_mut().flatten().for_each(|c| c.memory_mb = 48 * 1024);
    for (own, off) in [(&[][..], false), (&[("cmoe", "")], true), (&[("ncmoe", "5")], true), (&[("ncmoe", "0")], false), (&[("n-cpu-ffn", "2")], true)] {
        assert_eq!(threads(&mixture, &yours(own)) > 0, off, "{own:?}");
    }
}

/// Q14: the size of a conversation that you set decides whether all of the model still fits on the card.
#[test]
fn a_long_conversation_of_yours_can_push_a_part_of_the_model_off_the_card() {
    let f = facts(&Llama, 0, 16, 32);
    let threads = |own: &[(&str, &str)]| tries(&Llama, &f, &yours(own), &[]).all.iter().any(|t| t.option == "threads");
    assert!(!threads(&[]) && threads(&[("ctx-size", "131072")]));
    // Kept less exactly, it takes half of that, and twice as much fits for a plan too.
    assert!(!threads(&[("ctx-size", "120000"), ("cache-type-k", "q4_0"), ("cache-type-v", "q4_0")]));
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

/// Q6: where some cores are slow, the server leaves them out by itself, for reading as well.
#[test]
fn slow_cores_do_not_count_for_the_threads_that_the_server_uses_by_itself() {
    let mut f = facts(&Llama, 2, 16, 32);
    (f.computer.cores, f.computer.threads, f.computer.fast_cores) = (Some(24), Some(32), Some(8));
    let t = tries(&Llama, &f, &Now::default(), &[]).all;
    let all: Vec<_> = t.iter().map(|t| (t.option.as_str(), t.value.as_str(), t.with.get("threads-batch").map(String::as_str))).collect();
    assert_eq!(all, [("threads", "6", Some("8")), ("threads", "4", Some("8")), ("threads-batch", "32", None)]);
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

/// What only a measurement can judge is not said to be tried where it is not.
#[test]
fn a_plan_says_of_each_setting_whether_tuning_tries_it() {
    let mut seen = [0; 3];
    for server in servers::all() {
        let server = server.as_ref();
        for (name, facts) in all_facts(server) {
            for line in plan(server, &facts, &Now::default()).lines {
                let tried = |also: &[String]| tries(server, &facts, &Now::default(), also).all.iter().any(|t| t.option == line.option);
                let (alone, agreed) = (tried(&[]), tried(std::slice::from_ref(&line.option)));
                let said = ["so tuning tries it", &format!("--also {}", line.option), "no value is known"].map(|s| line.why.contains(s));
                assert_eq!((said[0], said[1]), (alone, agreed && !alone), "{name}: {line}");
                assert!(!(said[2] && agreed), "{name}: {line}");
                (0..3).for_each(|i| seen[i] += said[i] as u32);
            }
        }
    }
    assert!(seen.iter().all(|n| *n > 0), "{seen:?}");
}

/// The facts with the names that build 4ce0974 of llama-server has for what these tests set.
fn real(mut f: Facts) -> Facts {
    let names = [
        "c ctx-size", "ngl gpu-layers n-gpu-layers", "dev device", "sm split-mode", "mg main-gpu", "fit", "fitc fit-ctx", "np parallel",
        "kvu kv-unified no-kvu no-kv-unified", "kvo kv-offload nkvo no-kv-offload", "swa-full", "b batch-size", "ub ubatch-size",
        "ctk cache-type-k", "ctv cache-type-v", "cmoe cpu-moe", "ncmoe n-cpu-moe",
    ];
    let names: Vec<Vec<String>> = names.iter().map(|all| all.split(' ').map(String::from).collect()).collect();
    f.program.options.retain(|old| !names.iter().any(|new| new.contains(&old[0])));
    f.program.options.extend(names);
    f
}

fn need(f: &Facts, own: &[(&str, &str)]) -> u64 {
    servers::need_mb(&Llama, f, &options(own)).unwrap()
}

/// The reason for a setting.
fn why(f: &Facts, own: &[(&str, &str)], option: &str) -> String {
    plan(&Llama, f, &yours(own)).lines.into_iter().find(|l| l.option == option).unwrap().why
}

fn size(f: &Facts, own: &[(&str, &str)]) -> Option<String> {
    plan(&Llama, f, &yours(own)).options.remove("ctx-size")
}

/// Q11: without a size, the server begins with all that the model was made for. Only what is too much for a card, or for all memory
/// of the computer, makes it take less.
#[test]
fn a_server_that_is_not_told_how_much_counts_with_what_it_would_take() {
    let of = |model, card, memory| real(facts(&Llama, model, card, memory));
    // The model, 131072 tokens with 128 KB each, and the work.
    let all = 4_693 + 16_384 + 512;
    assert_eq!(need(&of(0, 0, 32), &[]), all);
    // All memory less one gigabyte, with a size in steps of 256 tokens. So much is hardly ever free.
    for (model, memory) in [(0, 16), (1, 32), (2, 32)] {
        let most = memory * 1024 - 1024;
        let need = need(&of(model, 0, memory), &[]);
        assert!((most - 65..=most).contains(&need), "{need} of {most}");
    }
    // It goes no lower than 4096 tokens, or what you say, and starts even if that does not fit.
    assert_eq!(need(&of(3, 0, 16), &[]), 40_552 + 1_280 + 512);
    assert_eq!(need(&of(3, 0, 16), &[("fit-ctx", "32768")]), 40_552 + 10_240 + 512);
    // A card makes it smaller, unless you say how many layers go there. Then only their part has to fit.
    assert_eq!(need(&of(0, 24, 16), &[]), 4_693 + 512 + 512);
    assert_eq!((need(&of(0, 24, 16), &[("ngl", "0")]), need(&of(0, 24, 16), &[("ngl", "99")])), (all, all));
    // 20 of 33 layers with 29952 tokens take 5113 MB, and 5120 MB of the card can be used.
    assert_eq!(need(&of(0, 8, 32), &[("ngl", "20")]), 4_693 + 3_744 + 512);
    // The conversation is beside the card, so it does not matter for it.
    assert_eq!(need(&of(0, 24, 16), &[("nkvo", "")]), all);
    // Without the card, all memory counts again. The same goes for a build that finds none.
    let mut blind = of(0, 24, 16);
    blind.program.devices = Some(vec![]);
    assert_eq!((need(&of(0, 24, 16), &[("dev", "none")]), need(&blind, &[])), (need(&of(0, 0, 16), &[]), need(&of(0, 0, 16), &[])));
    blind.model.experts = true;
    assert_eq!(why(&blind, &[], "moe-cache-fit"), "This build of the server finds no graphics card.");
    // Nothing is made smaller if you turn that off, or ask for all of it.
    for own in [("fit", "off"), ("sm", "tensor"), ("ctx-size", "0"), ("c", "0")] {
        assert_eq!((need(&of(0, 0, 16), &[own]), need(&of(0, 24, 16), &[own])), (all, all), "{own:?}");
    }
    // With a number of conversations, each gets as much, unless they share it.
    assert_eq!(need(&of(0, 0, 64), &[("np", "2")]), 4_693 + 2 * 16_384 + 512);
    assert_eq!((need(&of(0, 0, 64), &[("np", "2"), ("kvu", "")]), need(&of(0, 0, 64), &[("np", "2"), ("fit", "off")])), (all, all));
    // What is not known is not made up.
    let mut unknown = of(0, 24, 32);
    unknown.computer.cards = None;
    assert_eq!(need(&unknown, &[]), 4_693 + 512 + 512);
    // A plan sets a size that fits also here, and says what would come without it.
    assert_eq!(size(&of(1, 0, 32), &[]).as_deref(), Some("32768"));
    assert!(why(&of(1, 0, 32), &[], "ctx-size").ends_with("Without it, the server makes room for 144128 tokens and does not look at how much memory is free."));
    // On a card it does look.
    for own in [&[][..], &[("ngl", "99")]] {
        assert!(why(&of(0, 12, 32), own, "ctx-size").ends_with("shrinks the conversation to as little as 4096 tokens if memory is short."));
    }
}

/// Q14: 0 is all that the model was made for, so it leaves nothing for earlier prompts here.
#[test]
fn a_size_of_0_is_the_largest_one() {
    let f = real(facts(&Llama, 1, 0, 32));
    assert_eq!(need(&f, &[("ctx-size", "0")]), need(&f, &[("ctx-size", "262144")]));
    assert_eq!(why(&f, &[("ctx-size", "0")], "cache-ram"), why(&f, &[("ctx-size", "262144")], "cache-ram"));
    assert_eq!(plan(&Llama, &f, &yours(&[("ctx-size", "0")])).options["cache-ram"], "0");
}

/// Q11 and Q14 with the sizes of Gemma 3 27B: 10 of 62 layers look back all the way, and the others over 1024 tokens.
#[test]
fn layers_with_a_window_keep_only_a_little_of_a_long_conversation() {
    let mut f = real(facts(&Llama, 0, 24, 32));
    (f.model.bytes, f.model.layers, f.model.token_bytes) = (16_896 * MB, Some(62), Some(62 * 8_192));
    (f.model.window, f.model.window_bytes) = (1_024, 52 * 8_192);
    let talk = |own: &[(&str, &str)]| need(&f, own) - 16_896 - 512;
    // Four conversations share it, and 512 tokens are read in one go: 4608 tokens.
    assert_eq!(talk(&[("c", "131072")]), 10_240 + 1_872);
    assert_eq!((talk(&[("c", "4096")]), talk(&[("c", "131072"), ("swa-full", "")])), (62 * 32, 62 * 1_024));
    // More that is read in one go, but no more than `batch-size`.
    assert_eq!(talk(&[("c", "131072"), ("ub", "2048")]), 10_240 + 6_144 * 52 / 128);
    assert_eq!(talk(&[("c", "131072"), ("ub", "2048"), ("b", "1024")]), 10_240 + 5_120 * 52 / 128);
    // Two that share nothing keep 1536 tokens each, and one has no other beside it.
    assert_eq!((talk(&[("c", "131072"), ("np", "2")]), talk(&[("c", "131072"), ("np", "1")])), (10_240 + 1_248, 10_240 + 624));
    // It takes half with a type of half the size.
    assert_eq!(talk(&[("c", "131072"), ("ctk", "f8_e4m3"), ("ctv", "f8_e4m3")]), 5_120 + 936);
    // 32768 tokens fit on the card beside the model, so the processor has nothing to do.
    assert_eq!((size(&f, &[]).as_deref(), why(&f, &[], "threads").as_str()), (Some("32768"), "The whole model is on the card, so the processor has little to do."));
    // The smaller one with a long conversation leaves the memory of the computer alone.
    (f.model.bytes, f.model.layers, f.model.token_bytes, f.model.window_bytes) = (7_475 * MB, Some(48), Some(393_216), 40 * 8_192);
    f.computer.memory_mb = Some(16_384);
    assert_eq!((size(&f, &[]).as_deref(), need(&f, &[("c", "131072")])), (Some("131072"), 7_475 + 8_192 + 1_440 + 512));
    assert_eq!(plan(&Llama, &f, &yours(&[("c", "131072")])).options["cache-ram"], "2048");
}

/// Q11 and Q14: a conversation that you keep off the card fills the memory of the computer.
#[test]
fn a_conversation_that_you_keep_off_the_card_is_not_counted_as_on_it() {
    let f = real(facts(&Llama, 0, 24, 16));
    for own in ["no-kv-offload", "nkvo"] {
        // 12288 MB are left beside the system, and 32768 tokens take 4096 MB of that.
        assert_eq!(size(&f, &[(own, "")]).as_deref(), Some("32768"));
        assert!(why(&f, &[(own, "")], "ctx-size").starts_with("Your settings keep the conversation off the card, so more would be slow to read."));
        assert_eq!(Llama.on_cards(&f, &options(&[(own, ""), ("c", "32768")])), 4_693.0 / (4_693.0 + 4_096.0));
        assert_eq!(tries(&Llama, &f, &yours(&[(own, "")]), &[]).all.iter().filter(|t| t.option.starts_with("threads")).count(), 3);
    }
    // These say that it is on the card.
    for own in ["kvo", "kv-offload"] {
        assert_eq!((size(&f, &[(own, "")]).as_deref(), Llama.on_cards(&f, &options(&[(own, "")]))), (Some("131072"), 1.0));
    }
    // All experts are on the card, wherever the conversation is.
    let experts = |card| why(&real(facts(&Llama, 1, card, 64)), &[("nkvo", "")], "moe-cache-fit");
    assert_eq!(experts(24), "All experts fit on the card.");
    assert!(experts(16).contains("--also moe-cache-fit"));
    // Where the model does not fit there, that is the reason.
    assert!(why(&real(facts(&Llama, 1, 16, 64)), &[("nkvo", "")], "ctx-size").starts_with("Part of the model is not on a card"));
}

/// Q11 and Q14: some builds have no name that turns it on.
#[test]
fn a_switch_that_only_has_names_to_turn_it_off_is_known_by_all_of_them() {
    let mut f = real(facts(&Llama, 0, 24, 16));
    f.program.options.retain(|all| all[0] != "kvo");
    f.program.options.push(vec!["nkvo".into(), "no-kv-offload".into()]);
    for own in ["no-kv-offload", "nkvo"] {
        assert_eq!(size(&f, &[(own, "")]).as_deref(), Some("32768"), "{own}");
    }
}

/// Q14: the server moves no layer off the card if you say how many go there, so a plan only sets what fits beside them.
#[test]
fn layers_that_you_put_on_the_card_stay_there() {
    let of = |model, card, memory| real(facts(&Llama, model, card, memory));
    for all in ["99", "all", "-2"] {
        let own = &[("ngl", all)][..];
        // 4693 MB and 2048 MB for 16384 tokens don't fit into the 5120 MB that can be used.
        assert_eq!(size(&of(0, 8, 32), own), None, "{all}");
        assert_eq!(
            why(&of(0, 8, 32), own, "ctx-size"),
            "The layers that you put on the card don't fit there with a conversation of 16384 tokens. With fewer, or without n-gpu-layers, there is room for more."
        );
        assert_eq!((size(&of(0, 12, 32), own).as_deref(), size(&of(0, 24, 32), own).as_deref()), (Some("32768"), Some("131072")));
        assert!(why(&of(0, 12, 32), own, "ctx-size").starts_with("This is the most that fits on the card beside the model."));
        // The processor has no part of it.
        assert!(!tries(&Llama, &of(0, 8, 32), &yours(own), &[]).all.iter().any(|t| t.option.starts_with("threads")), "{all}");
    }
    // 20 of 33 layers with 16384 tokens take 4085 MB, and with 32768 tokens 5327 MB.
    assert_eq!((size(&of(0, 8, 32), &[("ngl", "20")]).as_deref(), size(&of(0, 8, 32), &[("ngl", "28")])), (Some("16384"), None));
    // The server moves layers where you leave that to it, and experts that you keep off make room.
    for own in [&[][..], &[("ngl", "auto")], &[("ngl", "-1")]] {
        assert_eq!(size(&of(0, 8, 32), own).as_deref(), Some("32768"), "{own:?}");
    }
    assert_eq!(size(&of(1, 16, 64), &[("ngl", "99")]), None);
    assert_eq!(size(&of(1, 16, 64), &[("ngl", "99"), ("cmoe", "")]).as_deref(), Some("32768"));
}

/// Q11 and Q14: what your settings leave out does not help.
#[test]
fn only_cards_that_the_server_may_use_count() {
    let with = |model, cards: &[u64], devices: Option<&[(&str, u64)]>| {
        let mut f = real(facts(&Llama, model, 24, 32));
        let one = f.computer.cards.as_ref().unwrap()[0].clone();
        f.computer.cards = Some(cards.iter().map(|gb| misan_plugin_engine::computer::Card { memory_mb: gb * 1024, ..one.clone() }).collect());
        f.program.devices = devices.map(|all| all.iter().map(|(name, gb)| (name.to_string(), gb * 1024)).collect());
        f
    };
    // A model with 22150 MB and 256 KB for each token. Both cards hold all of it, and one does not.
    let two = with(2, &[24, 24], None);
    assert_eq!(size(&two, &[]).as_deref(), Some("40960"));
    for own in [&[("device", "CUDA0")][..], &[("dev", "CUDA1")], &[("split-mode", "none")], &[("sm", "none"), ("mg", "1")]] {
        let one = with(2, &[24], None);
        assert_eq!((size(&two, own), why(&two, own, "threads")), (size(&one, &[]), why(&one, &[], "threads")), "{own:?}");
        // Of the 22150 + 8192 MB, no more than 24576 can be on that card.
        let mut own = options(own);
        own.insert("c".into(), "32768".into());
        assert_eq!(Llama.on_cards(&two, &own), 24_576.0 / 30_342.0);
    }
    for own in [&[("device", "CUDA0,CUDA1")][..], &[("sm", "layer")], &[("mg", "1")]] {
        assert_eq!((size(&two, own).as_deref(), Llama.on_cards(&two, &options(own))), (Some("40960"), 1.0), "{own:?}");
    }
    // The driver counts them in another order than the server, so the names tell which is which. Without them, the smaller one counts.
    let devices = [("CUDA0", 24), ("CUDA1", 8)];
    let (named, unnamed) = (with(0, &[8, 24], Some(&devices)), with(0, &[8, 24], None));
    let sizes = |f: &Facts| [&[("dev", "CUDA0")][..], &[("dev", "CUDA1")], &[("sm", "none")], &[("sm", "none"), ("mg", "1")]].map(|own| size(f, own).unwrap());
    assert_eq!(sizes(&named), ["131072", "32768", "131072", "32768"]);
    assert_eq!(sizes(&unnamed), ["32768"; 4]);
    assert_eq!(size(&named, &[]), size(&unnamed, &[]));
}

/// Q14: what is not known is no lack of memory.
#[test]
fn a_card_that_is_not_known_is_the_reason_also_if_you_keep_experts_off_it() {
    let mut f = real(facts(&Llama, 1, 24, 64));
    f.program.options.push(vec!["ot".into(), "override-tensor".into()]);
    f.computer.cards = None;
    for own in [&[][..], &[("cpu-moe", "")], &[("ncmoe", "20")], &[("ot", "exps=CPU")]] {
        assert_eq!(why(&f, own, "ctx-size"), "How much memory this computer has could not be found out.", "{own:?}");
    }
}

/// Q11: the setup of Strata can put the table and the experts into files of their own.
#[test]
fn what_lies_apart_from_the_model_file_is_held_too() {
    let mut f = facts(&Strata, 0, 24, 128);
    // The sizes of a real one: 5714 MB, a table with 48828 MB and experts with 64800 MB.
    (f.model.bytes, f.model.table_bytes, f.model.token_bytes) = ((5_714 + 48_828 + 64_800) * MB, 48_828 * MB, None);
    let need = |f: &Facts, own: &[(&str, &str)]| servers::need_mb(&Strata, f, &options(own)).unwrap() - 512;
    assert_eq!((need(&f, &[]), need(&f, &[("ple-io", "ram")])), (5_714 + 64_800, 5_714 + 48_828 + 64_800));
    // The table is no expert, so what is said for those does not hold for it.
    assert_eq!(need(&f, &[("resident-budget-gib", "47")]), 47 * 1_024);
    assert_eq!(need(&f, &[("resident-budget-gib", "47"), ("ple-io", "ram")]), 48_828 + 47 * 1_024);
    assert_eq!(need(&f, &[("mmap-experts", ""), ("ple-io", "ram")]), 48_828);
}
