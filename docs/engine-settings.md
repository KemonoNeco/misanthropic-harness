# Settings of the model server

<!-- Made from the lists in plugins/engine/src/servers by: cargo run -p misan-plugin-engine --example accept -->

What `misan-engine` knows about the settings of each server. `misan-engine plan` says what it would do with them on your computer.

A plan only sets what can't change answers. Tuning tries the others only if you name them with `--also`.

## llama.cpp

| Setting | What it is for | Can it change answers? | Evidence | Look again by |
|---|---|---|---|---|
| `ctx-size` | How many tokens a conversation can have. | no | [Context size](../plugins/engine/evidence/llama-cpp.md#context-size) | 2027-06-30 |
| `cache-ram` | How much memory is used to keep earlier prompts, so that they need not be read again. | no | [Prompt cache](../plugins/engine/evidence/llama-cpp.md#prompt-cache) | 2027-06-30 |
| `parallel` | How many conversations are kept at once. | no | [Slots](../plugins/engine/evidence/llama-cpp.md#slots) | 2027-06-30 |
| `n-gpu-layers` | How many layers of the model are on the card. | yes | [Fit](../plugins/engine/evidence/llama-cpp.md#fit) | 2027-06-30 |
| `threads` | How many threads of the processor write. Without threads-batch, as many read. | no | [Threads](../plugins/engine/evidence/llama-cpp.md#threads) | 2027-06-30 |
| `threads-batch` | How many threads of the processor read. | no | [Threads](../plugins/engine/evidence/llama-cpp.md#threads) | 2027-06-30 |
| `ubatch-size` | How many tokens of a prompt are read in one go. It takes more memory on the card. | yes | [Batch size](../plugins/engine/evidence/llama-cpp.md#batch-size) | 2027-06-30 |
| `spec-type` | Guesses the next words and checks many at once. It helps most where a model repeats what it read, as in edits. | yes | [Guessing ahead](../plugins/engine/evidence/llama-cpp.md#guessing-ahead) | 2027-06-30 |
| `moe-cache-fit` | Keeps the experts that are used most on the card, where not all fit. | yes | [Experts](../plugins/engine/evidence/llama-cpp.md#experts) | 2027-06-30 |
| `cache-type-k` | How exactly a conversation is kept in memory. | yes | [Less exact conversations](../plugins/engine/evidence/llama-cpp.md#less-exact-conversations) | 2027-06-30 |
| `cache-reuse` | Uses parts of an earlier prompt again that stand at another place now. | yes | [Prompt cache](../plugins/engine/evidence/llama-cpp.md#prompt-cache) | 2027-06-30 |
| `flash-attn` | A faster way to work out attention. | yes | [Flash attention](../plugins/engine/evidence/llama-cpp.md#flash-attention) | 2027-06-30 |

Never set or tried:

- `cache-disk`: It writes what was said to disk, with any keys in it.
- `slot-save-path`: It writes what was said to disk, with any keys in it.
- `log-prompts-dir`: It writes what was said to disk, with any keys in it.
- `context-shift`: It drops the middle of a long conversation without a word.
- `no-cache-prompt`: Every request would read the whole conversation again.
- `prio 3`: It can take the processor from everything else, so that the computer stops responding.
- `tools`: It lets the server act on this computer, past the guard of the harness.
- `agent`: It lets the server act on this computer, past the guard of the harness.
- `mcp-servers-config`: It lets the server act on this computer, past the guard of the harness.
- `mcp-servers-json`: It lets the server act on this computer, past the guard of the harness.
- `connect`: It opens the server to other computers.
- `spec-synth-len`: It is only for measuring, and its answers are wrong.
- `spec-synth-rates`: It is only for measuring, and its answers are wrong.

## strata

| Setting | What it is for | Can it change answers? | Evidence | Look again by |
|---|---|---|---|---|
| `max-context` | How many tokens a conversation can have. | no | [Context size](../plugins/engine/evidence/strata.md#context-size) | 2027-06-30 |
| `conversation-spill-mib` | How much of earlier conversations is moved to disk when memory is short. | no | [Conversations on disk](../plugins/engine/evidence/strata.md#conversations-on-disk) | 2027-06-30 |
| `prefill` | How many tokens of a prompt are read in one go. It takes about 4 GB more memory. | yes | [Reading in larger parts](../plugins/engine/evidence/strata.md#reading-in-larger-parts) | 2027-06-30 |
| `spec` | How many words are guessed ahead. | yes | [Guessing ahead](../plugins/engine/evidence/strata.md#guessing-ahead) | 2027-06-30 |

Never set or tried:

- `conversation-spill-persist`: It writes what was said to disk, with any keys in it.
- `conversation-cache-dir`: It writes what was said to disk, with any keys in it.
- `lookup-chain`: Strata's own measurements found it 3% to 8.5% slower.
- `expert-cache 0`: Without experts on the card, it is much slower.
- `expert-skip`: It leaves out parts of the model, so that some words differ.
