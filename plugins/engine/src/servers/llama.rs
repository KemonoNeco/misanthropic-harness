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

/// Whether the processor works on a part of the model.
fn on_processor(f: &Facts) -> Option<bool> {
    let least = LEAST * f.model.token_bytes.unwrap_or(0);
    cards_mb(f).map(|mb| (f.model.bytes + least) / MB > mb)
}

fn context(f: &Facts) -> Choice {
    let (Some(most), Some(token)) = (f.model.context, f.model.token_bytes.filter(|b| *b > 0)) else {
        return Choice::leave("The model file does not say how much the model can hold.");
    };
    let (Some(cards), Some(memory)) = (cards_mb(f), f.computer.memory_mb) else {
        return Choice::leave("How much memory this computer has could not be found out.");
    };
    let slow = on_processor(f).unwrap_or(true);
    let (room, limit) = if slow { (cards + memory.saturating_sub(SYSTEM_MB), SLOW_MOST) } else { (cards, u64::MAX) };
    let left = (room * MB).saturating_sub(f.model.bytes) / token;
    let sizes = [262_144, 131_072, 65_536, SLOW_MOST, LEAST].into_iter().filter(|s| *s < most).chain([most]);
    match sizes.filter(|s| *s <= left.min(limit).min(most)).max() {
        Some(size) => {
            let place = if slow { "Part of the model is not on a card, so more would be slow to read." } else { "This is the most that fits on the card beside the model." };
            Choice::set(size, format!("{place} Without it, the server shrinks the conversation to as little as 4096 tokens if memory is short."))
        }
        None => Choice::leave(format!("The model and a conversation of {} tokens don't fit into the memory of this computer.", LEAST.min(most))),
    }
}

fn prompts(f: &Facts) -> Choice {
    match f.computer.memory_mb {
        Some(mb) if mb / 4 < PROMPTS_MB => {
            // An eighth, in whole gigabytes. What the system keeps for itself is missing from the total.
            Choice::set(((mb + 4096) / 8192).max(1) * 1024, format!("The server would keep up to {PROMPTS_MB} MB of earlier prompts, which is too much for a computer with {mb} MB."))
        }
        Some(_) => Choice::leave(format!("The {PROMPTS_MB} MB for earlier prompts are fine here. They bring a conversation back after a side task.")),
        None => Choice::leave("How much memory this computer has could not be found out."),
    }
}

const TUNE: &str = "What it brings depends on the computer. Tuning can try it.";

fn none(_: &Facts) -> Vec<String> {
    vec![]
}

fn some(all: &[&str]) -> Vec<String> {
    all.iter().map(|v| v.to_string()).collect()
}

/// Only where the processor works on the model. `values` gets the cores, and the threads that they can work on at once.
fn if_processor(f: &Facts, values: impl FnOnce(u64, u64) -> Vec<u64>) -> Vec<String> {
    match (on_processor(f), f.computer.cores) {
        (Some(true), Some(cores)) => {
            let all = values(cores, f.computer.threads.unwrap_or(cores));
            all.into_iter().filter(|n| *n > 0).map(|n| n.to_string()).collect()
        }
        _ => vec![],
    }
}

fn threads(f: &Facts) -> Choice {
    Choice::leave(if on_processor(f) == Some(false) { "The whole model is on the card, so the processor has little to do." } else { TUNE })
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
        choose: |_| Choice::leave("By itself, the server keeps four that share all the room, so a side task does not push out the main one."),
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
        choose: |_| Choice::leave("By itself, the server puts as many on the card as fit, and moves the experts of a mixture first."),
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
        tries: |f| if_processor(f, |cores, _| vec![cores * 3 / 4, cores / 2]),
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
        // Only where a core works on two at once are there more than the server uses by itself.
        tries: |f| if_processor(f, |cores, threads| if threads > cores { vec![threads] } else { vec![] }),
    },
    Optimization {
        option: "ubatch-size",
        what: "How many tokens of a prompt are read in one go. It takes more memory on the card.",
        answers: Answers::CanChange,
        aim: Aim::Read,
        evidence: &["evidence/llama-cpp.md#Batch size"],
        review: REVIEW,
        blocked_by: &["batch-size"],
        choose: |_| Choice::leave(TUNE),
        // The server takes no more than `batch-size`, which is 2048.
        tries: |_| some(&["1024", "2048"]),
    },
    Optimization {
        option: "spec-type",
        what: "Guesses the next words and checks many at once. It helps most where a model repeats what it read, as in edits.",
        answers: Answers::CanChange,
        aim: Aim::Write,
        evidence: &["evidence/llama-cpp.md#Guessing ahead"],
        review: REVIEW,
        blocked_by: &[],
        choose: |_| Choice::leave(TUNE),
        // A model without layers for it does not start with `draft-mtp`.
        tries: |f| if f.model.guesses { some(&["ngram-mod", "draft-mtp"]) } else { some(&["ngram-mod"]) },
    },
    Optimization {
        option: "moe-cache-fit",
        what: "Keeps the experts that are used most on the card, where not all fit.",
        answers: Answers::CanChange,
        aim: Aim::Write,
        evidence: &["evidence/llama-cpp.md#Experts"],
        review: REVIEW,
        blocked_by: &["n-cpu-moe", "cpu-moe", "override-tensor"],
        choose: |f| Choice::leave(match (f.model.experts, on_processor(f)) {
            (false, _) => "The model is not a mixture of experts.",
            (true, Some(false)) => "All experts fit on the card.",
            _ => TUNE,
        }),
        tries: |f| if f.model.experts && on_processor(f) == Some(true) && cards_mb(f) > Some(0) { some(&[""]) } else { vec![] },
    },
    Optimization {
        option: "cache-type-k",
        what: "How exactly a conversation is kept in memory.",
        answers: Answers::CanChange,
        aim: Aim::Nothing,
        evidence: &["evidence/llama-cpp.md#Less exact conversations"],
        review: REVIEW,
        blocked_by: &[],
        choose: |_| Choice::leave("Half the memory for a conversation, but it is kept less exactly. Set it yourself, with cache-type-v, if you need the room."),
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
        choose: |_| Choice::leave("The harness keeps the start of a prompt the same to the byte, so there is little to gain. It also turns off sharing between conversations."),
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
        choose: |_| Choice::leave("By itself, the server uses it wherever it works."),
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
        // `--threads` alone also says how many read, which is the number of cores otherwise.
        let cores = facts.computer.cores.filter(|_| option == "threads");
        cores.map(|n| ("threads-batch".into(), n.to_string())).into_iter().collect()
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

    fn share(&self, options: &Options) -> f64 {
        // With what comes along for each block of 32 numbers.
        let of = |long: &str, short: &str| match options.get(long).or_else(|| options.get(short)).map(String::as_str) {
            Some("f32") => 2.0,
            Some("q8_0") => 34.0 / 64.0,
            Some("q5_0" | "q5_1") => 24.0 / 64.0,
            Some("q4_0" | "q4_1" | "iq4_nl") => 20.0 / 64.0,
            _ => 1.0,
        };
        (of("cache-type-k", "ctk") + of("cache-type-v", "ctv")) / 2.0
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
