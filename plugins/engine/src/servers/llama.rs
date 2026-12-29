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

fn cards_mb(f: &Facts) -> Option<u64> {
    Some(f.computer.cards.as_ref()?.iter().map(|c| c.memory_mb.saturating_sub(BESIDES_MB)).sum())
}

/// How many tokens the conversation has that is reckoned with.
fn size(f: &Facts, o: &Options) -> u64 {
    tokens(&Llama, f, o).unwrap_or(LEAST)
}

/// How many bytes of the model and a conversation of so many tokens are not on the cards.
fn beside(f: &Facts, o: &Options, tokens: u64) -> Option<u64> {
    let (all, share) = (holds(&Llama, f, o, tokens), Llama.on_cards(f, o));
    // If you keep all of it off the cards, it does not matter how large they are.
    let room = if share == 0.0 { 0 } else { cards_mb(f)? * MB };
    Some(all - ((all as f64 * share) as u64).min(room))
}

/// Whether the processor works on a part of the model.
fn on_processor(f: &Facts, o: &Options, tokens: u64) -> Option<bool> {
    // With these you keep a part there yourself. How large it is is not known.
    let kept = ["cpu-moe", "n-cpu-moe", "n-cpu-ffn", "override-tensor"].iter().any(|option| f.program.value(option, o).is_some_and(|v| v != "0"));
    if kept { Some(true) } else { beside(f, o, tokens).map(|bytes| bytes > 0) }
}

fn context(f: &Facts, o: &Options) -> Choice {
    let (Some(most), Some(_)) = (f.model.context, f.model.token_bytes.filter(|b| *b > 0)) else {
        return Choice::leave("The model file does not say how much the model can hold.");
    };
    let (Some(slow), Some(memory)) = (on_processor(f, o, LEAST), f.computer.memory_mb) else {
        return Choice::leave("How much memory this computer has could not be found out.");
    };
    let (room, limit) = if slow { (memory.saturating_sub(SYSTEM_MB) * MB, SLOW_MOST) } else { (0, u64::MAX) };
    let sizes = [262_144, 131_072, 65_536, SLOW_MOST, LEAST].into_iter().filter(|s| *s < most).chain([most]);
    match sizes.filter(|s| *s <= limit && beside(f, o, *s).is_some_and(|bytes| bytes <= room)).max() {
        Some(size) => {
            let place = if slow { "Part of the model is not on a card, so more would be slow to read." } else { "This is the most that fits on the card beside the model." };
            Choice::set(size, format!("{place} Without it, the server shrinks the conversation to as little as 4096 tokens if memory is short."))
        }
        None => Choice::leave(format!("The model and a conversation of {} tokens don't fit into the memory of this computer.", LEAST.min(most))),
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
        0 => Choice::set(0, format!("The server would keep up to {PROMPTS_MB} MB of earlier prompts, but the model, a conversation and the system leave less than 1024 MB of the {mb} MB of this computer. After a side task, the server can have to read the conversation again then.")),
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
        choose: |f, o| match (f.model.experts, on_processor(f, o, size(f, o))) {
            (false, _) => Choice::leave("The model is not a mixture of experts."),
            (true, Some(false)) => Choice::leave("All experts fit on the card."),
            _ if Llama.on_cards(f, o) == 0.0 => Choice::leave("Your settings keep all of the model off the card."),
            _ => Choice::Measure,
        },
        tries: |f, o| {
            let part = on_processor(f, o, size(f, o)) == Some(true) && Llama.on_cards(f, o) > 0.0 && cards_mb(f) > Some(0);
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

/// The names in the lines of `--help` that begin an option, such as `-c,    --ctx-size N   size of the prompt context`.
fn options_in(help: &str) -> Vec<Vec<String>> {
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
            let name = word.trim_end_matches(',').trim_start_matches('-');
            if !word.starts_with('-') || name.is_empty() {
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
            let options = options_in(&printed(self, program, &["--help"], &[]).await?);
            if !options.iter().flatten().any(|n| n == "ctx-size") {
                return Err("The server did not say which options it has. Is this llama-server?".into());
            }
            Ok(Program { build, options, ..Program::default() })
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
        all.extend(written(start.options));
        Ok(all)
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
        if facts.program.value("device", options) == Some("none") {
            return 0.0;
        }
        // It can also be `auto` or `all`, and a negative number means one of the two.
        let layers = facts.program.value("n-gpu-layers", options).and_then(|v| v.parse::<i64>().ok()).filter(|n| *n >= 0);
        // The first layer only goes there if the number is higher than that of all layers, since the end of the model counts as one.
        layers.map_or(1.0, |n| (n as f64 / facts.model.layers.map_or(1.0, |all| all as f64 + 1.0)).min(1.0))
    }

    fn share(&self, facts: &Facts, options: &Options) -> f64 {
        // With what comes along for each block of 32 numbers.
        let of = |option: &str| match facts.program.value(option, options) {
            Some("f32") => 2.0,
            Some("q8_0") => 34.0 / 64.0,
            Some("q5_0" | "q5_1") => 24.0 / 64.0,
            Some("q4_0" | "q4_1" | "iq4_nl") => 20.0 / 64.0,
            _ => 1.0,
        };
        (of("cache-type-k") + of("cache-type-v")) / 2.0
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
