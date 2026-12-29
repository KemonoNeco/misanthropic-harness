//! Plans for computers and models that are made up from the sizes of real ones, and the page about the settings. The test
//! `plans` compares both with the files, and `cargo run -p misan-plugin-engine --example accept` writes the files again.

use misan_plugin_engine::computer::{Card, Computer};
use misan_plugin_engine::gguf::Model;
use misan_plugin_engine::plan::{plan, shown, tries, Now};
use misan_plugin_engine::servers::{self, Answers, Facts, Program, Server};
use std::path::{Path, PathBuf};

const GB: u64 = 1024;

/// Name, megabytes, layers, context, bytes for a token, and whether it is a mixture of experts.
const MODELS: [(&str, u64, u64, u64, u64, bool); 4] = [
    ("dense-8b-q4", 4_693, 32, 131_072, 131_072, false),
    ("mixture-30b-q4", 17_697, 48, 262_144, 98_304, true),
    ("dense-32b-q5", 22_150, 64, 40_960, 262_144, false),
    ("dense-70b-q4", 40_552, 80, 131_072, 327_680, false),
];
const CARDS: [u64; 6] = [0, 8, 12, 16, 24, 48];
const MEMORY: [u64; 3] = [16, 32, 64];

/// A build that has all options that the harness knows.
fn program(server: &dyn Server) -> Program {
    let known = server.optimizations().iter().map(|o| o.option).chain(server.harms().iter().map(|h| h.option));
    // What a server does by itself depends on this one.
    Program { build: "1".into(), options: known.chain(["fit"]).map(|o| vec![o.to_string()]).collect(), ..Program::default() }
}

pub fn facts(server: &dyn Server, model: usize, card: u64, memory: u64) -> Facts {
    let (name, mb, layers, context, token, experts) = MODELS[model];
    let cards = if card == 0 { vec![] } else { vec![Card { name: "Card".into(), memory_mb: card * GB, driver: "1".into() }] };
    Facts {
        computer: Computer { cards: Some(cards), memory_mb: Some(memory * GB), cores: Some(8), threads: Some(16), fast_cores: None, system: "made up".into() },
        model: Model { name: name.into(), bytes: mb * 1_048_576, layers: Some(layers), context: Some(context), token_bytes: Some(token), experts, ..Model::default() },
        program: program(server),
    }
}

/// All of them, without a word of a real computer.
pub fn all_facts(server: &dyn Server) -> Vec<(String, Facts)> {
    let mut all = vec![];
    for (m, (name, ..)) in MODELS.iter().enumerate() {
        for card in CARDS {
            for memory in MEMORY {
                let card_said = if card == 0 { "no card".into() } else { format!("a card with {card} GB") };
                all.push((format!("{name}, {card_said}, {memory} GB of memory"), facts(server, m, card, memory)));
            }
        }
    }
    all.push(("nothing is known".into(), Facts { program: program(server), ..Facts::default() }));
    all
}

/// The files that have to be as this says, with their paths.
pub fn files() -> Vec<(PathBuf, String)> {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = vec![(here.join("../../docs/engine-settings.md"), page())];
    for server in servers::all() {
        let server = server.as_ref();
        let mut text = String::new();
        for (name, facts) in all_facts(server) {
            let nothing = Now::default();
            // What every setting that can change answers would be, if the user agreed to all of them.
            let also: Vec<_> = server.optimizations().iter().map(|o| o.option.to_string()).collect();
            let tries: Vec<_> = tries(server, &facts, &nothing, &also).all.iter().map(|t| {
                let with: String = t.with.iter().map(|(name, value)| format!(" with {}", shown(name, value))).collect();
                shown(&t.option, &t.value) + &with
            }).collect();
            let tries = if tries.is_empty() { "nothing".into() } else { tries.join(", ") };
            text += &format!("## {name}\n{}\nTuning could try: {tries}\n\n", plan(server, &facts, &nothing));
        }
        files.push((here.join(format!("tests/plans/{}.txt", server.name())), text));
    }
    files
}

fn page() -> String {
    let mut page = String::from(
        "# Settings of the model server\n\n\
        <!-- Made from the lists in plugins/engine/src/servers by: cargo run -p misan-plugin-engine --example accept -->\n\n\
        What `misan-engine` knows about the settings of each server. `misan-engine plan` says what it would do with them on your computer.\n\n\
        A plan only sets what can't change answers. Tuning tries the others only if you name them with `--also`.\n",
    );
    for server in servers::all() {
        page += &format!("\n## {}\n\n| Setting | What it is for | Can it change answers? | Evidence | Look again by |\n|---|---|---|---|---|\n", server.name());
        for o in server.optimizations() {
            let can = if o.answers == Answers::CanChange { "yes" } else { "no" };
            let evidence: Vec<_> = o.evidence.iter().map(|e| {
                let (file, heading) = e.split_once('#').unwrap_or((e, ""));
                format!("[{heading}](../plugins/engine/{file}#{})", heading.to_lowercase().replace(' ', "-"))
            }).collect();
            page += &format!("| `{}` | {} | {can} | {} | {} |\n", o.option, o.what, evidence.join(", "), o.review);
        }
        page += "\nNever set or tried:\n\n";
        for h in server.harms() {
            page += &format!("- `{}`: {}\n", format!("{} {}", h.option, h.values.join(" or ")).trim(), h.why);
        }
    }
    page
}
