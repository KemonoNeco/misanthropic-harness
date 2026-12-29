//! `llama-server` of llama.cpp. What stands here about its options was read in its source and tried with a build of it, see
//! `evidence/llama-cpp.md`.

use super::*;

pub struct Llama;

/// What has to be left on a card besides the model and its conversations. `--fit` wants to see 1 GB free, and moves layers off the
/// card otherwise. It counts from what is free then, so what the desktop holds comes on top, and so does the memory for the work
/// itself. Each of those is taken to be about as much.
const BESIDES_MB: u64 = 3_072;
/// What the system and other programs need beside the cards.
const SYSTEM_MB: u64 = 4_096;
/// An agent hardly gets anything done with less.
const LEAST: u64 = 16_384;
/// The size where part of the model is not on a card, and each token takes longer to read.
const SLOW_MOST: u64 = 32_768;
/// The server keeps up to so many MB of earlier prompts, whatever the computer has.
const PROMPTS_MB: u64 = 8_192;

const MB: u64 = 1_048_576;

/// Whether this build of the server sees no card, whatever the computer has.
fn blind(f: &Facts) -> bool {
    f.program.devices.as_ref().is_some_and(Vec::is_empty)
}

/// Whether the server uses no card at all.
fn no_card(f: &Facts, o: &Options) -> bool {
    f.program.value("device", o) == Some("none") || blind(f)
}

/// The names of the cards in your settings, if they stand there, and whether the server takes only one of them.
fn wanted<'a>(f: &'a Facts, o: &'a Options) -> (Option<Vec<&'a str>>, bool) {
    let names = f.program.value("device", o).map(|all| all.split(',').map(str::trim).collect());
    (names, f.program.value("split-mode", o) == Some("none"))
}

/// Those of the cards that the server itself finds which it uses, by their number in its list. `None` if it does not list any.
fn chosen(f: &Facts, o: &Options) -> Option<Vec<usize>> {
    let devices = f.program.devices.as_ref()?;
    let (names, one) = wanted(f, o);
    let named = |name: &&str| devices.iter().position(|(n, _)| n == name);
    let mut some: Vec<usize> = names.map_or_else(|| (0..devices.len()).collect(), |names| names.iter().filter_map(named).collect());
    if one {
        let main = f.program.value("main-gpu", o).and_then(|v| v.parse().ok()).unwrap_or(0);
        some = some.get(main).copied().into_iter().collect();
    }
    Some(some)
}

/// The memory of each card that the server may use. `None` if it is not known.
fn cards(f: &Facts, o: &Options) -> Option<Vec<u64>> {
    if no_card(f, o) {
        return Some(vec![]);
    }
    let (names, one) = wanted(f, o);
    let all: Option<Vec<u64>> = f.computer.cards.as_ref().map(|all| all.iter().map(|c| c.memory_mb).collect());
    // A variable such as `CUDA_VISIBLE_DEVICES` can hide some from the server.
    let hides = f.program.devices.as_ref().zip(all.as_ref()).is_some_and(|(devices, all)| devices.len() < all.len());
    if names.is_none() && !one && !hides {
        return all;
    }
    // Only the server knows which card has which name. The driver can count them in another order.
    if let Some((devices, some)) = f.program.devices.as_ref().zip(chosen(f, o)) {
        return Some(some.into_iter().map(|i| devices[i].1).collect());
    }
    let mut all = all?;
    all.sort();
    all.truncate(if one { 1 } else { names.map_or(0, |n| n.len()) });
    Some(all)
}

fn cards_mb(f: &Facts, o: &Options) -> Option<u64> {
    Some(cards(f, o)?.iter().map(|mb| mb.saturating_sub(BESIDES_MB)).sum())
}

/// How much of the layers can be on the cards with these settings, from 0 to 1.
fn layers(f: &Facts, o: &Options) -> f64 {
    if no_card(f, o) {
        return 0.0;
    }
    // The first layer only goes there if the number is higher than that of all layers, since the end of the model counts as one.
    layers_said(f, o).map_or(1.0, |n| (n as f64 / f.model.layers.map_or(1.0, |all| all as f64 + 1.0)).min(1.0))
}

/// It can also be `auto` or `all`, and a negative number means one of the two.
fn layers_said(f: &Facts, o: &Options) -> Option<i64> {
    f.program.value("n-gpu-layers", o)?.parse().ok().filter(|n| *n >= 0)
}

/// Whether your settings keep a part of the model beside the cards. How large it is is not known.
fn keeps_beside(f: &Facts, o: &Options) -> bool {
    ["cpu-moe", "n-cpu-moe", "n-cpu-ffn", "override-tensor"].iter().any(|option| f.program.value(option, o).is_some_and(|v| v != "0"))
}

/// Whether you say how many layers go on the cards. The server then moves none of them off, and doesn't start if they don't fit.
fn is_fixed(f: &Facts, o: &Options) -> bool {
    f.program.value("n-gpu-layers", o).is_some_and(|v| v != "auto" && v != "-1") && layers(f, o) > 0.0
}

/// Whether your settings keep the conversation off the cards, also that of the layers that are there.
fn talks_beside(f: &Facts, o: &Options) -> bool {
    f.program.switch("no-kv-offload", o) == Some(true)
}

/// How many bytes of the model and a conversation of so many tokens can be on the cards, however large those are.
fn for_cards(f: &Facts, o: &Options, tokens: u64) -> u64 {
    (holds(&Llama, f, o, if talks_beside(f, o) { 0 } else { tokens }) as f64 * layers(f, o)) as u64
}

/// How many conversations are kept at once, and whether they share all the room.
fn slots(f: &Facts, o: &Options) -> (u64, bool) {
    match f.program.value("parallel", o).and_then(|v| v.parse().ok()).filter(|n| *n > 0) {
        Some(n) => (n, f.program.switch("kv-unified", o) == Some(true)),
        None => (4, true),
    }
}

/// How many tokens a layer keeps that looks back only over a window: for each conversation that long, and for what is read in one go.
fn within(f: &Facts, o: &Options, tokens: u64) -> u64 {
    if f.program.switch("swa-full", o) == Some(true) {
        return tokens;
    }
    let number = |option: &str| f.program.value(option, o).and_then(|v| v.parse::<u64>().ok()).filter(|n| *n > 0);
    let at_once = number("ubatch-size").unwrap_or(512).min(number("batch-size").unwrap_or(2_048));
    let (slots, shared) = slots(f, o);
    let (rooms, each) = if shared { (1, slots) } else { (slots, 1) };
    (tokens / rooms).min(f.model.window.saturating_mul(each).saturating_add(at_once).div_ceil(256).saturating_mul(256)) * rooms
}

/// How many tokens the conversation has that is reckoned with.
fn size(f: &Facts, o: &Options) -> u64 {
    tokens(&Llama, f, o).unwrap_or_else(|| Llama.unsaid(f, o).max(LEAST))
}

/// How many bytes of the model and a conversation of so many tokens are not on the cards.
fn beside(f: &Facts, o: &Options, tokens: u64) -> Option<u64> {
    // If you keep all of it off the cards, it does not matter how large they are.
    let room = if layers(f, o) == 0.0 { 0 } else { cards_mb(f, o)? * MB };
    // What you put there stays there. Only what you keep off makes room, and it is not known how much.
    let room = if is_fixed(f, o) && !keeps_beside(f, o) { u64::MAX } else { room };
    Some(holds(&Llama, f, o, tokens) - for_cards(f, o, tokens).min(room))
}

/// Whether the layers that you put on the cards have room there with a conversation of so many tokens.
fn has_room(f: &Facts, o: &Options, tokens: u64) -> bool {
    !is_fixed(f, o) || keeps_beside(f, o) || cards_mb(f, o).is_some_and(|mb| for_cards(f, o, tokens) <= mb * MB)
}

/// Whether the processor works on a part of the model.
fn on_processor(f: &Facts, o: &Options, tokens: u64) -> Option<bool> {
    if keeps_beside(f, o) { Some(true) } else { beside(f, o, tokens).map(|bytes| bytes > 0) }
}

/// The same for the model without its conversation, if that is kept beside the cards anyway.
fn model_on_processor(f: &Facts, o: &Options) -> Option<bool> {
    on_processor(f, o, if talks_beside(f, o) { 0 } else { size(f, o) })
}

fn context(f: &Facts, o: &Options) -> Choice {
    // Each conversation gets an equal part if they don't share the room. All else here is about how much one of them has.
    let parts = match slots(f, o) {
        (n, false) => n,
        _ => 1,
    };
    let least = LEAST.saturating_mul(parts);
    let (Some(most), Some(_)) = (f.model.context, f.model.token_bytes.filter(|b| *b > 0)) else {
        return Choice::leave("The model file does not say how much the model can hold.");
    };
    let (Some(slow), Some(_), Some(memory)) = (on_processor(f, o, least), beside(f, o, least), f.computer.memory_mb) else {
        return Choice::leave("How much memory this computer has could not be found out.");
    };
    let (room, limit) = if slow { (memory.saturating_sub(SYSTEM_MB) * MB, SLOW_MOST) } else { (0, u64::MAX) };
    let sizes = [262_144, 131_072, 65_536, SLOW_MOST, LEAST].into_iter().filter(|s| *s < most).chain([most]);
    let fits = |all: u64| has_room(f, o, all) && beside(f, o, all).is_some_and(|bytes| bytes <= room);
    let several = if parts > 1 { format!("{parts} conversations") } else { "a conversation".into() };
    let each = if parts > 1 { " each" } else { "" };
    match sizes.filter(|s| *s <= limit && fits(s.saturating_mul(parts))).max() {
        Some(one) => {
            let size = one * parts;
            let place = match slow {
                true if talks_beside(f, o) && model_on_processor(f, o) == Some(false) => "Your settings keep the conversation off the card, so more would be slow to read.",
                true => "Part of the model is not on a card, so more would be slow to read.",
                false => "This is the most that fits on the card beside the model.",
            };
            let without = match Llama.unsaid(f, o) {
                // What goes on a card is made to fit there.
                most if most > size && beside(f, o, most) > Some(0) => format!("makes room for {most} tokens and does not look at how much memory is free."),
                _ => "shrinks the conversation to as little as 4096 tokens if memory is short.".into(),
            };
            let shared = match parts {
                1 => String::new(),
                n => format!(" Your setting for parallel shares it out to {n} conversations, so each has room for {one} tokens."),
            };
            Choice::set(size, format!("{place}{shared} Without it, the server {without}"))
        }
        None if !has_room(f, o, LEAST.min(most) * parts) => Choice::leave(format!(
            "The layers that you put on the card don't fit there with {several} of {} tokens{each}. With fewer, or without n-gpu-layers, there is room for more.", LEAST.min(most),
        )),
        None => Choice::leave(format!("The model and {several} of {} tokens{each} don't fit into the memory of this computer.", LEAST.min(most))),
    }
}

fn prompts(f: &Facts, o: &Options) -> Choice {
    let Some(mb) = f.computer.memory_mb else { return Choice::leave("How much memory this computer has could not be found out.") };
    // At most an eighth, in whole gigabytes. What the system keeps for itself is missing from the total.
    let most = if mb / 4 < PROMPTS_MB { ((mb + 4096) / 8192).max(1) * 1024 } else { PROMPTS_MB };
    // They grow after the start, so nothing would notice before that they don't fit beside what is not on a card.
    let left = beside(f, o, size(f, o)).map_or(most, |bytes| mb.saturating_sub(SYSTEM_MB + bytes.div_ceil(MB)));
    match most.min(left / 1024 * 1024) {
        PROMPTS_MB => Choice::leave(format!("The {PROMPTS_MB} MB for earlier prompts are fine here. They bring a conversation back after a side task.")),
        n if n == most => Choice::set(n, format!("The server would keep up to {PROMPTS_MB} MB of earlier prompts, which is too much for a computer with {mb} MB.")),
        0 => Choice::set(0, format!("The server would keep up to {PROMPTS_MB} MB of earlier prompts, but the model, a conversation and the system leave less than 1024 MB of the {mb} MB of this computer. So after a side task, the server may need to read the conversation again.")),
        n => Choice::set(n, format!("The server would keep up to {PROMPTS_MB} MB of earlier prompts, but the model, a conversation and the system leave only {left} MB of the {mb} MB of this computer.")),
    }
}

fn none(_: &Facts, _: &Options) -> Vec<String> {
    vec![]
}

fn some(all: &[&str]) -> Vec<String> {
    all.iter().map(|v| v.to_string()).collect()
}

/// How many threads the server uses by itself. Where some cores are slower, it leaves those out.
fn usual(f: &Facts) -> Option<u64> {
    f.computer.fast_cores.or(f.computer.cores)
}

/// Only where the processor works on the model. `values` gets how many threads the server uses, and how many the processor can work on
/// at once.
fn if_processor(f: &Facts, o: &Options, values: impl FnOnce(u64, u64) -> Vec<u64>) -> Vec<String> {
    match (on_processor(f, o, size(f, o)), usual(f)) {
        (Some(true), Some(cores)) => {
            let all = values(cores, f.computer.threads.unwrap_or(cores));
            all.into_iter().filter(|n| *n > 0).map(|n| n.to_string()).collect()
        }
        _ => vec![],
    }
}

fn threads(f: &Facts, o: &Options) -> Choice {
    if on_processor(f, o, size(f, o)) == Some(false) { Choice::leave("The whole model is on the card, so the processor has little to do.") } else { Choice::Measure }
}

const REVIEW: &str = "2027-06-30";

const OPTIMIZATIONS: &[Optimization] = &[
    Optimization {
        option: "ctx-size",
        what: "How many tokens a conversation can have.",
        answers: Answers::Same,
        aim: Aim::Nothing,
        evidence: &["evidence/llama-cpp.md#Context size"],
        review: REVIEW,
        blocked_by: &[],
        choose: context,
        tries: none,
    },
    Optimization {
        option: "cache-ram",
        what: "How much memory is used to keep earlier prompts, so that they need not be read again.",
        answers: Answers::Same,
        aim: Aim::Nothing,
        evidence: &["evidence/llama-cpp.md#Prompt cache"],
        review: REVIEW,
        blocked_by: &["no-cache-prompt"],
        choose: prompts,
        tries: none,
    },
    Optimization {
        option: "parallel",
        what: "How many conversations are kept at once.",
        answers: Answers::Same,
        aim: Aim::Nothing,
        evidence: &["evidence/llama-cpp.md#Slots"],
        review: REVIEW,
        blocked_by: &[],
        choose: |_, _| Choice::leave("By itself, the server keeps four that share all the room, so a side task does not push out the main one."),
        tries: none,
    },
    Optimization {
        option: "n-gpu-layers",
        what: "How many layers of the model are on the card.",
        answers: Answers::CanChange,
        aim: Aim::Nothing,
        evidence: &["evidence/llama-cpp.md#Fit"],
        review: REVIEW,
        blocked_by: &[],
        choose: |_, _| Choice::leave("By itself, the server puts as many on the card as fit, and moves the experts of a mixture first."),
        tries: none,
    },
    Optimization {
        option: "threads",
        what: "How many threads of the processor write. Without threads-batch, as many read.",
        answers: Answers::Same,
        aim: Aim::Write,
        evidence: &["evidence/llama-cpp.md#Threads"],
        review: REVIEW,
        blocked_by: &[],
        choose: threads,
        tries: |f, o| if_processor(f, o, |usual, _| vec![usual * 3 / 4, usual / 2]),
    },
    Optimization {
        option: "threads-batch",
        what: "How many threads of the processor read.",
        answers: Answers::Same,
        aim: Aim::Read,
        evidence: &["evidence/llama-cpp.md#Threads"],
        review: REVIEW,
        blocked_by: &[],
        choose: threads,
        // Only where a core works on two at once, or some are slower, are there more than the server uses by itself.
        tries: |f, o| if_processor(f, o, |usual, threads| if threads > usual { vec![threads] } else { vec![] }),
    },
    Optimization {
        option: "ubatch-size",
        what: "How many tokens of a prompt are read in one go. It takes more memory on the card.",
        answers: Answers::CanChange,
        aim: Aim::Read,
        evidence: &["evidence/llama-cpp.md#Batch size"],
        review: REVIEW,
        blocked_by: &["batch-size"],
        choose: |_, _| Choice::Measure,
        // The server takes no more than `batch-size`, which is 2048.
        tries: |_, _| some(&["1024", "2048"]),
    },
    Optimization {
        option: "spec-type",
        what: "Guesses the next words and checks many at once. It helps most where a model repeats what it read, as in edits.",
        answers: Answers::CanChange,
        aim: Aim::Write,
        evidence: &["evidence/llama-cpp.md#Guessing ahead"],
        review: REVIEW,
        blocked_by: &[],
        choose: |_, _| Choice::Measure,
        // A model without layers for it does not start with `draft-mtp`.
        tries: |f, _| if f.model.guesses { some(&["ngram-mod", "draft-mtp"]) } else { some(&["ngram-mod"]) },
    },
    Optimization {
        option: "moe-cache-fit",
        what: "Keeps the experts that are used most on the card, where not all fit.",
        answers: Answers::CanChange,
        aim: Aim::Write,
        evidence: &["evidence/llama-cpp.md#Experts"],
        review: REVIEW,
        blocked_by: &["n-cpu-moe", "cpu-moe", "override-tensor"],
        choose: |f, o| match (f.model.experts, model_on_processor(f, o)) {
            (false, _) => Choice::leave("The model is not a mixture of experts."),
            (true, Some(false)) => Choice::leave("All experts fit on the card."),
            _ if blind(f) => Choice::leave("This build of the server finds no graphics card."),
            _ if layers(f, o) == 0.0 => Choice::leave("Your settings keep all of the model off the card."),
            _ => Choice::Measure,
        },
        tries: |f, o| {
            let part = model_on_processor(f, o) == Some(true) && layers(f, o) > 0.0 && cards_mb(f, o) > Some(0);
            if f.model.experts && part { some(&[""]) } else { vec![] }
        },
    },
    Optimization {
        option: "cache-type-k",
        what: "How exactly a conversation is kept in memory.",
        answers: Answers::CanChange,
        aim: Aim::Nothing,
        evidence: &["evidence/llama-cpp.md#Less exact conversations"],
        review: REVIEW,
        blocked_by: &[],
        choose: |_, _| Choice::leave("Half the memory for a conversation, but it is kept less exactly. Set it yourself, with cache-type-v, if you need the room."),
        tries: none,
    },
    Optimization {
        option: "cache-reuse",
        what: "Uses parts of an earlier prompt again that stand at another place now.",
        answers: Answers::CanChange,
        aim: Aim::Nothing,
        evidence: &["evidence/llama-cpp.md#Prompt cache"],
        review: REVIEW,
        blocked_by: &["no-cache-prompt"],
        choose: |_, _| Choice::leave("The harness keeps the start of a prompt the same to the byte, so there is little to gain. It also turns off sharing between conversations."),
        tries: none,
    },
    Optimization {
        option: "flash-attn",
        what: "A faster way to work out attention.",
        answers: Answers::CanChange,
        aim: Aim::Nothing,
        evidence: &["evidence/llama-cpp.md#Flash attention"],
        review: REVIEW,
        blocked_by: &[],
        choose: |_, _| Choice::leave("By itself, the server uses it wherever it works."),
        tries: none,
    },
];

const OPENS: &str = "It lets the server act on this computer, past the guard of the harness.";
const SAVES: &str = "It writes what was said to disk, with any keys in it.";

const HARMS: &[Harm] = &[
    Harm { option: "cache-disk", values: &[], why: SAVES },
    Harm { option: "slot-save-path", values: &[], why: SAVES },
    Harm { option: "log-prompts-dir", values: &[], why: SAVES },
    Harm { option: "context-shift", values: &[], why: "It drops the middle of a long conversation without a word." },
    Harm { option: "no-cache-prompt", values: &[], why: "Every request would read the whole conversation again." },
    Harm { option: "prio", values: &["3"], why: "It can take the processor from everything else, so that the computer stops responding." },
    Harm { option: "tools", values: &[], why: OPENS },
    Harm { option: "agent", values: &[], why: OPENS },
    Harm { option: "mcp-servers-config", values: &[], why: OPENS },
    Harm { option: "mcp-servers-json", values: &[], why: OPENS },
    Harm { option: "connect", values: &[], why: "It opens the server to other computers." },
    Harm { option: "spec-synth-len", values: &[], why: "It is only for measuring, and its answers are wrong." },
    Harm { option: "spec-synth-rates", values: &[], why: "It is only for measuring, and its answers are wrong." },
];

/// The names in the lines of `--help` that begin an option, such as `-c,    --ctx-size N   size of the prompt context`. They
/// keep their dashes.
fn names_in(help: &str) -> Vec<Vec<String>> {
    let mut all: Vec<Vec<String>> = vec![];
    let lines: Vec<&str> = help.lines().collect();
    for (i, line) in lines.iter().enumerate().filter(|(_, l)| l.starts_with('-') && !l.starts_with("-----")) {
        // The text stands on the same line or on the next one.
        let gone = "the argument has been removed";
        if line.contains(gone) || (!line.contains("  the ") && lines.get(i + 1).is_some_and(|l| l.trim_start().starts_with(gone))) {
            continue;
        }
        let mut names = vec![];
        for word in line.split_whitespace() {
            let name = word.trim_end_matches(',');
            if !word.starts_with('-') || without_dashes(name).is_empty() {
                break;
            }
            names.push(name.to_string());
            if !word.ends_with(',') {
                break;
            }
        }
        all.push(names);
    }
    all
}

fn without_dashes(name: &str) -> String {
    name.trim_start_matches('-').into()
}

fn options_in(help: &str) -> Vec<Vec<String>> {
    names_in(help).iter().map(|all| all.iter().map(|name| without_dashes(name)).collect()).collect()
}

/// The server takes no name with other dashes than those that stand there, and has some with either.
fn short_in(help: &str) -> BTreeSet<String> {
    let (long, short): (BTreeSet<String>, BTreeSet<String>) = names_in(help).into_iter().flatten().partition(|name| name.starts_with("--"));
    let short = short.iter().map(|name| without_dashes(name));
    short.filter(|name| !long.contains(&format!("--{name}"))).collect()
}

/// The cards in what `--list-devices` prints, such as `  CUDA0: NVIDIA GeForce RTX 4090 (24080 MiB, 23000 MiB free)`. One without
/// memory is no card but a library for the processor.
fn devices_in(text: &str) -> Option<Vec<(String, u64)>> {
    let lines = text.lines().skip_while(|l| l.trim() != "Available devices:").skip(1);
    let device = |line: &str| {
        let (name, rest) = line.strip_prefix("  ")?.split_once(": ")?;
        let mb = rest.rsplit_once(" (")?.1.split_once(" MiB, ")?.0.parse().ok()?;
        Some((name.to_string(), mb))
    };
    text.contains("Available devices:").then(|| lines.filter_map(device).filter(|(_, mb)| *mb > 0).collect())
}

/// From a line such as `version: 1.2.0-dev (build 9210, commit 4ce0974)`.
fn build_in(text: &str) -> Option<String> {
    text.lines().find_map(|l| l.trim().strip_prefix("version:")).map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

impl Server for Llama {
    fn name(&self) -> &'static str {
        "llama.cpp"
    }

    fn ask<'a>(&'a self, program: &'a Path, _: &'a Path) -> BoxFuture<'a, Result<Program, String>> {
        Box::pin(async move {
            let version = printed(self, program, &["--version"], &[]).await?;
            if let Some(file) = self.read_too(&version) {
                return Err(also_reads(&file));
            }
            let build = build_in(&version).ok_or("The server did not say which version it is.")?;
            let help = printed(self, program, &["--help"], &[]).await?;
            let (options, short) = (options_in(&help), short_in(&help));
            if !options.iter().flatten().any(|n| n == "ctx-size") {
                return Err("The server did not say which options it has. Is this llama-server?".into());
            }
            let mut p = Program { build, options, short, ..Program::default() };
            if p.has("list-devices") {
                // Without an answer, the driver still says which cards there are.
                p.devices = printed(self, program, &["--list-devices"], &[]).await.ok().and_then(|text| devices_in(&text));
            }
            Ok(p)
        })
    }

    fn context(&self) -> &'static str {
        "ctx-size"
    }

    fn optimizations(&self) -> &'static [Optimization] {
        OPTIMIZATIONS
    }

    fn harms(&self) -> &'static [Harm] {
        HARMS
    }

    fn along(&self, option: &str, facts: &Facts) -> Options {
        // `--threads` alone also says how many read, which is what the server uses by itself otherwise.
        let usual = usual(facts).filter(|_| option == "threads");
        usual.map(|n| ("threads-batch".into(), n.to_string())).into_iter().collect()
    }

    fn arguments(&self, start: &Start) -> Result<Vec<OsString>, String> {
        let mut all: Vec<OsString> = vec!["--model".into(), start.model.into(), "--port".into(), start.port.to_string().into()];
        all.extend(written(start.options, start.short));
        Ok(all)
    }

    fn for_tests(&self, options: &Options) -> Result<Options, String> {
        if options.contains_key("port") {
            return Err("The port stands in server.json beside the options, and the test requests go there. Take port out of the options.".into());
        }
        if let Some(name) = ["api-prefix", "ssl-key-file", "ssl-cert-file"].iter().find(|n| options.contains_key(**n)) {
            return Err(format!("With {name}, the server answers at an address that the test requests don't know. Take it out to measure."));
        }
        // For whom else it answers makes it no faster or slower.
        Ok(options.iter().filter(|(name, _)| *name != "host").map(|(n, v)| (n.clone(), v.clone())).collect())
    }

    fn unused(&self, facts: &Facts, options: &Options) -> Vec<usize> {
        let Some(cards) = &facts.computer.cards else { return vec![] };
        if no_card(facts, options) {
            return (0..cards.len()).collect();
        }
        let (Some(devices), Some(used)) = (&facts.program.devices, chosen(facts, options)) else { return vec![] };
        // The server and the driver name a card in different ways, and give it nearly the same size.
        let alike = |a: u64, b: u64| a.abs_diff(b) * 20 <= a.max(b);
        let known = |i: &usize| cards.iter().any(|c| alike(c.memory_mb, devices[*i].1));
        // It lists a card twice if two of its libraries can use that, such as CUDA0 and Vulkan0.
        let library = |i: usize| devices[i].0.trim_end_matches(|c: char| c.is_ascii_digit());
        let Some(first) = used.first().map(|i| library(*i)) else { return vec![] };
        if !used.iter().all(|i| known(i) && library(*i) == first) {
            return vec![];
        }
        let is_unused = |at: usize| {
            let mb = cards[at].memory_mb;
            let same: Vec<usize> = (0..devices.len()).filter(|i| library(*i) == first && alike(mb, devices[*i].1)).collect();
            let twins: Vec<usize> = (0..cards.len()).filter(|i| alike(mb, cards[*i].memory_mb)).collect();
            match twins.iter().position(|i| *i == at) {
                // Cards of one size stand in the same order in both lists.
                Some(nth) if same.len() == twins.len() => !used.contains(&same[nth]),
                // Else nobody knows which of them is hidden.
                _ => !same.iter().any(|i| used.contains(i)),
            }
        };
        (0..cards.len()).filter(|at| is_unused(*at)).collect()
    }

    fn is_setting(&self, variable: &str) -> bool {
        variable.starts_with("LLAMA_ARG_") || variable == "LLAMA_API_KEY"
    }

    fn ready(&self, port: u16) -> BoxFuture<'_, bool> {
        // It answers with 503 while it loads.
        Box::pin(async move { answers(&format!("http://127.0.0.1:{port}/health"), |t| t.contains("ok")).await })
    }

    fn read_too(&self, printed: &str) -> Option<String> {
        printed.lines().find_map(|l| l.split_once("using config file: ")).map(|(_, file)| file.trim().into())
    }

    fn key(&self, _: &Path, options: &Options) -> Result<Option<String>, String> {
        // It can name several, and each of them will do.
        if let Some(key) = options.get("api-key").and_then(|all| all.split(',').find(|k| !k.is_empty())) {
            return Ok(Some(key.into()));
        }
        let Some(file) = options.get("api-key-file") else { return Ok(None) };
        let text = std::fs::read_to_string(file).map_err(|e| format!("The file with the key for the server can't be read: {e}."))?;
        Ok(text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).map(String::from))
    }

    fn held(&self, facts: &Facts, options: &Options) -> u64 {
        // It reads single rows of a table from the disk if that is large. A build without this option can't.
        const LARGE: u64 = 4 << 30;
        let table = facts.model.table_bytes;
        let left = match facts.program.value("lazy-mode", options) {
            Some("on") => true,
            Some("off") => false,
            _ => table > LARGE && facts.program.has("lazy-mode"),
        };
        facts.model.bytes - if left { table } else { 0 }
    }

    fn on_cards(&self, facts: &Facts, options: &Options) -> f64 {
        let (layers, tokens) = (layers(facts, options), room(self, facts, options));
        let all = holds(self, facts, options, tokens).max(1) as f64;
        let part = if talks_beside(facts, options) { layers * self.held(facts, options) as f64 / all } else { layers };
        // What is free on cards that your settings leave out is of no use.
        let sum = |cards: Vec<u64>| cards.iter().sum::<u64>();
        let has = facts.computer.cards.iter().flatten().map(|c| c.memory_mb).sum();
        match cards(facts, options).map(sum) {
            Some(some) if some < has => part.min((some * MB) as f64 / all),
            _ => part,
        }
    }

    fn conversation(&self, facts: &Facts, options: &Options, tokens: u64) -> u64 {
        // With what comes along for each block of 32 numbers.
        let of = |option: &str| match facts.program.value(option, options) {
            Some("f32") => 2.0,
            Some("f8_e4m3") => 0.5,
            Some("q8_0") => 34.0 / 64.0,
            Some("q5_0" | "q5_1") => 24.0 / 64.0,
            Some("q4_0" | "q4_1" | "iq4_nl") => 20.0 / 64.0,
            _ => 1.0,
        };
        let share = (of("cache-type-k") + of("cache-type-v")) / 2.0;
        let (all, some) = (facts.model.token_bytes.unwrap_or(0), facts.model.window_bytes);
        let bytes = all.saturating_sub(some) as f64 * tokens as f64 + some as f64 * within(facts, options, tokens) as f64;
        (bytes * share) as u64
    }

    /// `--fit` begins with all that the model was made for, and only takes less if that is too much for the cards. Without a card, it
    /// compares with all memory of the computer, however much of that is free (`common/fit.cpp`).
    fn unsaid(&self, facts: &Facts, options: &Options) -> u64 {
        let value = |option: &str| facts.program.value(option, options);
        let Some(made_for) = facts.model.context else { return LITTLE };
        // This says that you want all of it, and nothing is taken off then.
        let all = value(self.context()) == Some("0");
        if !facts.program.has("fit") {
            // What such a build does by itself is not known.
            return if all { made_for } else { LITTLE };
        }
        if matches!(value("fit"), Some("off" | "disabled" | "false" | "0")) || value("split-mode") == Some("tensor") {
            return made_for;
        }
        let (slots, shared) = slots(facts, options);
        let rooms = if shared { 1 } else { slots };
        let full = made_for.saturating_mul(rooms);
        if all {
            return full;
        }
        let least = value("fit-ctx").and_then(|v| v.parse().ok()).unwrap_or(LITTLE).saturating_mul(rooms).min(full);
        let no_card = no_card(facts, options) || (facts.computer.cards.as_ref().is_some_and(Vec::is_empty) && facts.program.devices.is_none());
        let (left, used): (_, &dyn Fn(u64) -> u64) = if no_card {
            // It leaves 1 GB of it, and the work takes some too.
            let Some(memory) = facts.computer.memory_mb else { return full };
            (memory.saturating_sub(1_024 + WORK_MB), &|tokens| holds(self, facts, options, tokens))
        } else if is_fixed(facts, options) || layers(facts, options) == 0.0 || talks_beside(facts, options) {
            // It only looks at what goes on the cards, so what you keep beside them is not made smaller.
            let Some(left) = cards_mb(facts, options) else { return least };
            (left, &|tokens| for_cards(facts, options, tokens))
        } else {
            return least;
        };
        let (left, low, high) = (left * MB, used(least), used(full));
        if high <= left {
            full
        } else if low >= left {
            least
        } else {
            // It takes the memory to grow evenly between the two.
            let more = (full - least) as f64 * (left - low) as f64 / (high - low) as f64;
            (least + more as u64) / (256 * rooms) * (256 * rooms)
        }
    }

    fn no_memory(&self, printed: &str) -> bool {
        let lower = printed.to_lowercase();
        let signs = [
            "out of memory", "cudamalloc failed", "device memory allocation of size", "insufficient memory", "failed to allocate buffer",
            "unable to allocate", "failed to allocate compute", "bad_alloc", "erroroutofdevicememory",
        ];
        // It goes on without pinned memory, and tries again without working on several cards at once.
        lower.lines().any(|l| signs.iter().any(|s| l.contains(s)) && !l.contains("pinned") && !l.contains("retrying"))
    }

    fn fields(&self) -> Vec<(&'static str, Value)> {
        vec![("temperature", 0.into()), ("ignore_eos", true.into()), ("chat_template_kwargs", serde_json::json!({"enable_thinking": false}))]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_options_of_a_build_are_read_from_its_help() {
        // As build 4ce0974 prints it.
        let help = "----- common params -----\n\n-h,    --help, --usage                  print usage and exit\n\
            -kvo,  --kv-offload, -nkvo, --no-kv-offload\n                                        whether to enable KV cache offloading (default: enabled)\n\
            -ot,   --override-tensor <tensor name pattern>=<buffer type>,...\n                                        override tensor buffer type\n\
            -c,    --ctx-size N                     size of the prompt context\n                                        --other-option is not one\n\
            --cpu-strict <0|1>                      use strict CPU placement\n\
            --spec-type none,draft-simple,ngram-mod\n                                        comma-separated list\n\
            --draft, --draft-n, --draft-max N       the argument has been removed. use --spec-draft-n-max or\n\
            --spec-ngram-size-n-and-a-long-name-of-it N\n                                        the argument has been removed. use the respective\n\
            --context-shift, --no-context-shift     whether to use context shift\n";
        let p = Program { options: options_in(help), ..Program::default() };
        let names: Vec<_> = p.options.iter().map(|n| n.join(" ")).collect();
        assert_eq!(names, ["h help usage", "kvo kv-offload nkvo no-kv-offload", "ot override-tensor", "c ctx-size", "cpu-strict", "spec-type", "context-shift no-context-shift"]);
        assert!(p.has("ctx-size") && p.same("c", "ctx-size") && !p.has("draft-max") && !p.has("other-option"));
        assert_eq!(build_in("warn: x\nversion: 1.2.0-dev (build 1, commit 4ce0974)\nbuilt with GNU").as_deref(), Some("1.2.0-dev (build 1, commit 4ce0974)"));
    }

    /// Q15: this server takes `-c` and `--ctx-size`, but not `--c`.
    #[test]
    fn each_name_is_sent_with_the_dashes_that_the_help_gives_it() {
        let help = "-c,    --ctx-size N                     size of the prompt context\n\
            -ngl,  --gpu-layers, --n-gpu-layers N   how many layers\n\
            -fit,  --fit [on|off]                   whether to adjust\n\
            -kvo,  --kv-offload, -nkvo, --no-kv-offload\n                                        whether to enable KV cache offloading\n";
        let short = short_in(help);
        assert_eq!(short.iter().collect::<Vec<_>>(), ["c", "kvo", "ngl", "nkvo"]);
        let options = [("c", "4096"), ("ngl", "20"), ("fit", "off"), ("nkvo", ""), ("n-gpu-layers", "3")].map(|(n, v)| (n.to_string(), v.to_string())).into();
        let all = Llama.arguments(&Start { model: Path::new("m.gguf"), port: 1, options: &options, short: &short, scratch: Path::new("s") }).unwrap();
        assert_eq!(all, ["--model", "m.gguf", "--port", "1", "-c", "4096", "--fit", "off", "--n-gpu-layers", "3", "-ngl", "20", "-nkvo"]);
        // A short name can turn off what another one turns on.
        let p = Program { options: options_in(help), ..Program::default() };
        assert!(p.means("nkvo", "no-kv-offload") && p.means("kvo", "kv-offload") && !p.means("nkvo", "kvo") && p.means("ngl", "n-gpu-layers"));
    }

    #[test]
    fn the_cards_of_a_build_are_read_from_its_list() {
        let list = "ggml: loaded\nAvailable devices:\n  CUDA0: NVIDIA GeForce RTX 4090 (24080 MiB, 23000 MiB free)\n  Vulkan1: AMD: a (b) (8176 MiB, 1 MiB free)\n  BLAS: OpenBLAS (0 MiB, 0 MiB free)\n";
        assert_eq!(devices_in(list), Some(vec![("CUDA0".into(), 24_080), ("Vulkan1".into(), 8_176)]));
        assert_eq!(devices_in("Available devices:\n  (none)\n"), Some(vec![]));
        assert_eq!(devices_in("error"), None);
    }

    /// Which of its cards a server uses with these settings, where the driver knows these and the server these.
    fn with_cards(cards: &[u64], devices: &[(&str, u64)], options: &[(&str, &str)]) -> (Vec<usize>, Option<Vec<u64>>) {
        let card = |mb: &u64| crate::computer::Card { name: "Card".into(), memory_mb: *mb, driver: "1".into() };
        let names = ["device", "split-mode", "main-gpu"].map(|n| vec![n.to_string()]).to_vec();
        let facts = Facts {
            computer: Computer { cards: Some(cards.iter().map(card).collect()), ..Computer::default() },
            program: Program { options: names, devices: Some(devices.iter().map(|(n, mb)| (n.to_string(), *mb)).collect()), ..Program::default() },
            ..Facts::default()
        };
        let options = options.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect();
        (Llama.unused(&facts, &options), super::cards(&facts, &options))
    }

    /// Q11 and Q14.
    #[test]
    fn a_card_that_the_server_leaves_alone_or_can_not_see_does_not_count() {
        let (two, both) = ([24_564, 8_192], [("CUDA0", 24_080), ("CUDA1", 8_176)]);
        assert_eq!(with_cards(&two, &both, &[]), (vec![], Some(vec![24_564, 8_192])));
        assert_eq!(with_cards(&two, &both, &[("device", "CUDA0")]), (vec![1], Some(vec![24_080])));
        assert_eq!(with_cards(&two, &both, &[("split-mode", "none"), ("main-gpu", "1")]), (vec![0], Some(vec![8_176])));
        assert_eq!(with_cards(&two, &both, &[("device", "none")]), (vec![0, 1], Some(vec![])));
        // A variable hides one from the server.
        assert_eq!(with_cards(&two, &[("CUDA0", 8_176)], &[]), (vec![0], Some(vec![8_176])));
        // Of two that are alike, the order tells which is which, unless one is hidden.
        let twins = [("CUDA0", 24_080), ("CUDA1", 24_080)];
        assert_eq!(with_cards(&[24_564, 24_564], &twins, &[("device", "CUDA1")]).0, [0]);
        assert_eq!(with_cards(&[24_564, 24_564], &twins[..1], &[]), (vec![], Some(vec![24_080])));
        // The same card by two libraries.
        let twice = [("CUDA0", 24_080), ("CUDA1", 8_176), ("Vulkan0", 24_080), ("Vulkan1", 8_176)];
        assert_eq!(with_cards(&two, &twice, &[("device", "Vulkan1")]).0, [0]);
        // One that can't be matched could be any.
        assert_eq!(with_cards(&two, &[("CUDA0", 16_000)], &[]).0, Vec::<usize>::new());
    }

    /// The test requests go to one address, and waiting there for a server at another takes half an hour.
    #[test]
    fn a_start_for_the_tests_answers_where_they_go() {
        let with = |all: &[(&str, &str)]| Llama.for_tests(&all.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect());
        assert_eq!(with(&[("host", "192.168.0.2"), ("threads", "4")]).unwrap().into_keys().collect::<Vec<_>>(), ["threads"]);
        for name in ["port", "api-prefix", "ssl-key-file"] {
            assert!(with(&[(name, "1")]).unwrap_err().contains(name), "{name}");
        }
    }

    #[test]
    fn a_lack_of_memory_is_told_from_other_messages() {
        for yes in [
            "0.01 E ggml_backend_cuda_buffer_type_alloc_buffer: allocating 9000.00 MiB on device 0: cudaMalloc failed: out of memory",
            "ggml_vulkan: Device memory allocation of size 9 failed.",
            "ggml_aligned_malloc: insufficient memory (attempted to allocate 90000.00 MB)",
            "E failed to allocate buffer for kv cache",
        ] {
            assert!(Llama.no_memory(yes), "{yes}");
        }
        for no in ["ggml_vulkan: Failed to allocate pinned memory", "error: invalid argument: --nope", "compute buffer allocation failed, retrying without pipeline parallelism"] {
            assert!(!Llama.no_memory(no), "{no}");
        }
    }

    #[test]
    fn requests_carry_a_key_that_the_server_takes() {
        let key = |all: &[(&str, &str)]| Llama.key(Path::new("m.gguf"), &all.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("keys");
        std::fs::write(&file, "# mine\n\nfrom-file\nanother\n").unwrap();
        let file = file.to_str().unwrap();
        assert_eq!(key(&[("api-key", ",one,two")]).unwrap().as_deref(), Some("one"));
        assert_eq!(key(&[("api-key-file", file)]).unwrap().as_deref(), Some("from-file"));
        assert_eq!(key(&[("api-key", "one"), ("api-key-file", file)]).unwrap().as_deref(), Some("one"));
        assert_eq!(key(&[("api-key", ""), ("api-key-file", file)]).unwrap().as_deref(), Some("from-file"));
        assert_eq!(key(&[]).unwrap(), None);
        assert!(key(&[("api-key-file", "/nowhere/keys")]).is_err());
    }

    #[test]
    fn a_file_with_more_settings_is_noticed() {
        assert_eq!(Llama.read_too("0.00 I cmn  x: using config file: /home/me/.config/llama/config.ini\nmore").as_deref(), Some("/home/me/.config/llama/config.ini"));
        assert_eq!(Llama.read_too("loading model"), None);
    }
}
