//! Plays programs in the tests: a trainer, one that stops and starts the local model, and a harness that is killed in a round.

use futures::future::BoxFuture;
use misan_harness::store::Store;
use misan_plugin_outcomes::log::{Clean, Log};
use misan_plugin_training::measure::{Answer, Tested};
use misan_plugin_training::*;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["train", how, model, "--base", base, "--examples", examples, "--output", output] => train(how, Path::new(model), base, examples, Path::new(output)),
        ["stop", model] => {
            let _ = std::fs::remove_file(model);
        }
        ["start", model, ref with @ ..] => {
            if with.iter().any(|w| w.ends_with("broken")) || Path::new(model).with_extension("broken").exists() {
                std::process::exit(4);
            }
            // Two at once would not fit on the card.
            if Path::new(model).exists() {
                std::process::exit(5);
            }
            std::fs::write(model, with.join("\n")).unwrap();
        }
        ["harness", folder] => harness(Path::new(folder)),
        _ => panic!("wrong arguments: {args:?}"),
    }
}

/// The local model is a file with what it runs with.
fn train(how: &str, model: &Path, base: &str, examples: &str, output: &Path) {
    if model.exists() {
        eprintln!("the model still takes the memory of the card");
        std::process::exit(6);
    }
    std::fs::write(output.join("part.bin"), "half").unwrap();
    match how {
        "ok" => {}
        "memory" => {
            eprintln!("out of memory");
            std::process::exit(137);
        }
        "nothing" => return std::fs::remove_file(output.join("part.bin")).unwrap(),
        _ => {
            std::fs::write(model.with_extension("training"), "x").unwrap();
            // Ends when the harness does.
            let _ = std::io::stdin().read_to_end(&mut vec![]);
            std::process::exit(7);
        }
    }
    println!("{}", std::fs::read_to_string(examples).unwrap());
    std::fs::remove_file(output.join("part.bin")).unwrap();
    std::fs::copy(examples, output.join("learned.jsonl")).unwrap();
    std::fs::write(output.join("base.txt"), base).unwrap();
}

struct OneTest;

impl Tests for OneTest {
    fn names(&self, _: For) -> Vec<String> {
        vec!["one".into()]
    }
    fn ask<'a>(&'a self, _: Running<'a>, _: &'a [Example]) -> BoxFuture<'a, Result<Vec<Answer>, String>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn judge(&self, _: For, _: &[Answer], _: &[Answer]) -> Vec<Tested> {
        vec![]
    }
}

/// Begins a round whose training never ends.
#[tokio::main]
async fn harness(folder: &Path) {
    let me = std::env::current_exe().unwrap();
    let model = folder.join("model").display().to_string();
    let program = |args: &[&str]| Program { path: PathBuf::from(&me), args: args.iter().map(|a| a.to_string()).collect() };
    let limit = Duration::from_secs(60);
    let (store, log) = (Store::open(&folder.join("store")).unwrap(), Log::open(&folder.join("outcomes")).unwrap());
    let options = Options {
        base: "base-1".into(),
        trainer: Arc::new(ProgramTrainer { program: program(&["train", "hang", &model]), limit }),
        local: Arc::new(ProgramModel {
            stop: program(&["stop", &model]),
            start: program(&["start", &model]),
            for_each_adapter: vec!["{for}={adapter}".into()],
            limit,
        }),
        tests: Arc::new(OneTest),
        log: log.clone(),
        set_aside: 0.5,
    };
    let given = |(at, text): (u64, &str)| Given {
        purpose: For::Talk,
        system: None,
        turns: vec![Turn::user(text)],
        answer: format!("answer {at}"),
        origin: Origin::General { source: "made up".into() },
        service: None,
        at,
        group: None,
    };
    let (training, _) = Training::open(&folder.join("training"), options).await.unwrap();
    let sources = Sources {
        store: &store,
        log: &log,
        given: [(1, "Why is the sky blue?"), (2, "Name a river in Austria")].map(given).into(),
        asked: vec![],
        facts: vec![],
        keys: Clean::default(),
        service: &|_| None,
        fixed_tests: vec![],
    };
    let _ = training.round(&sources, For::Talk).unwrap().wait().await;
}
