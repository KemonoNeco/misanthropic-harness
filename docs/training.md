# Training models from the harness

The Train tools let an agent make LoRA adapters, finetune models and weaken single behaviours of a model ("ablation"),
from a normal conversation: "train a LoRA of Qwen3.5 2B on my past sessions and tell me if it got better".

The harness does the parts around the training: data, approvals, long runs, reports. The training itself is done by two
programs of others, which it installs and starts as separate processes:

| For | Program | Version |
| --- | --- | --- |
| LoRA, QLoRA, full finetuning, export, comparison | [Unsloth](https://unsloth.ai) | 2026.12.14 |
| Ablation | [Heretic](https://github.com/p-e-w/heretic) (AGPL, no longer developed) | 2.1.0 |

## Turning it on

The tools are only there if the program that starts the session names a training folder. Python 3.11 to 3.13 must be
installed, and training needs an NVIDIA graphics card.

```rust
use misan_harness::tools::train::{Lab, LocalModel, Patient};

let mut lab = Lab::new(Path::new("F:/training"))?; // engines, models and runs: plan for 50 GB or more
lab.records = Some("F:/records".into());           // the folder given to Recorder::to, to learn from past sessions
lab.local_model = Some(LocalModel {                // only if a model server uses the same graphics card
    stop: ["taskkill", "/F", "/IM", "llama-server.exe"].map(String::from).into(),
    start: ["powershell", "-ExecutionPolicy", "Bypass", "-File", "F:/local-llm/start-model.ps1"].map(String::from).into(),
    ready: "http://127.0.0.1:8080/health".into(),
});
let lab = Arc::new(lab);
config.model = Arc::new(Patient::new(config.model, lab.clone())); // only if the agent itself uses that local model
config.training = Some(lab);
```

Take these settings from the user, never from a project, since they name programs to run. Models go to `HF_HOME` if that
is set, and into the training folder otherwise.

## The tools

| Tool | What it does | Asks first |
| --- | --- | --- |
| TrainCheck | Shows graphics card, memory, disk, engines, datasets and runs | no |
| TrainSetup | Installs `unsloth` or `heretic`, each several gigabytes | always |
| TrainData | Makes a dataset from files or past sessions, and sets some examples aside for testing | as Read does |
| TrainStart | Trains, or goes on with a stopped run | yes, always if a model must be downloaded |
| TrainAblate | Weakens refusals, slop, humor, sycophancy or length, or what a settings file of your own describes | always |
| TrainCompare | Loss and answers of the model before and after, on the examples set aside | yes |
| TrainExport | Writes a GGUF adapter for llama.cpp's `--lora`, a merged GGUF, or a merged model | yes, always for GGUF |
| TrainStatus | Progress, numbers and the end of the log | no |
| TrainStop | Stops a run. Training saves its state first | only for runs of other sessions |

"Yes" goes through the session's normal approval, so a reviewer may answer it. "Always" needs the user.

A run is a process of its own. It goes on when the session or the harness ends, and the next session can see it, stop it or
go on with it. One run at a time uses the graphics card. When a run ends, the agent gets a notice.

## Choosing a method

- **lora** (default): a small adapter, trained at 16 bits.
- **qlora**: the same at 4 bits. Needs less memory. Unsloth advises against it for Qwen3.5.
- **gguf**: trains an adapter on a GGUF file and keeps layers in main memory if the card is too small. This is Unsloth's
  way to train models such as Qwen4 35B-A3B on small cards.
- **full**: changes every weight. Only for small models.

Out of memory? Lower `max_length` first, then take a smaller method or model. Begin with 10 to 30 steps to see whether it
works at all.

## Data

`.jsonl` or `.json` with one of these in each entry: `messages` (or `conversations`), `prompt` and `completion`,
`instruction`, `input` and `output`, or `text`. `.txt` and `.md` files are learned as plain text. In conversations, the
model learns only from the assistant's replies, never from the user's messages or from tool results.

With `records`, past sessions become examples of how to work with the harness's tools. Only conversations that reached an
answer are used, up to the point where they were summed up. The harness records the system prompt and tools since this
feature was added, so older records can't be used. **A session that ended with an answer is not always one that did well:**
look through `data/<name>/train.jsonl` before a long run. Examples with something that looks like a key or password are
left out, but other private content is not.

## Where things are

```
envs/<engine>/   the installed program            data/<name>/     train.jsonl and test.jsonl
hf/              models from Hugging Face         runs/<name>/     job.json, state.json, log.txt, out/
```

Delete a run or dataset by deleting its folder. An engine is reinstalled by deleting `envs/<engine>` and calling TrainSetup.

## How it is tested

`tests/train.rs` runs the real supervisor and worker with a stand-in for Unsloth, so it shows that the harness's side
works, not that a certain model trains well.
