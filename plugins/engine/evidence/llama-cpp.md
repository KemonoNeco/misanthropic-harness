# llama.cpp

Read in the source at commit 4ce0974, December 2026. File names below are from that repository. What is marked with (tried) was also seen in a
build of it for the processor, with a small made-up model.

## Context size

`--fit` is on by default. If the memory of the card is short, it makes the context smaller first, down to `--fit-ctx`, which is 4096, and only then moves
layers off the card (`common/fit.cpp`). With `-c` given, the context stays as it is and only layers are moved. An agent needs far more than 4096
tokens: the system prompt and the tools of this harness alone can take that much. So a plan sets the largest size that fits beside the model.

What a token takes is the number of layers, times the heads for keys and values, times their length, times 2 bytes (`src/llama-kv-cache.cpp`). Models that
look back only a part of the way take less, so the estimate is never too low for them.

On each card, 3 GB are left. `--fit` wants 1 GB to stay free (`common/common.h`, `fit_params_target`), and counts from what is free at the start
(`common/fit.cpp`, `projected_free`). So what the desktop holds comes on top, for which 1 GB is taken, and 1 GB is for the work itself. Both are estimates. If they are
too low, `--fit` moves layers off the card, which costs far more speed than a shorter conversation.

Where part of the model runs on the processor, a plan sets at most 32768. That number is a judgement: reading is slower there, and nothing was measured.

## Prompt cache

`--cache-ram` keeps earlier prompts in memory, up to 8192 MB by default (`common/common.h`, `common/arg.cpp`). When another request takes
the slot, the state is saved there and brought back later. For a computer with 16 GB of memory that is half of it. A plan sets an eighth of the memory if
8192 MB are more than a quarter.

`--cache-reuse` moves parts of the cache to another place in the prompt. The parts were worked out in another context, so answers can change. It is
turned off for some models at load, and turns off the sharing of prompts between slots (`tools/server/server-context.cpp`). The harness keeps the start
of its requests the same to the byte, for which it is not needed.

`--cache-disk` writes the prompts to files, as numbers of tokens that anyone can turn into text again (`tools/server/README.md`). There is no limit on the
size by default. It is on the list of settings that do harm.

## Slots

Without `--parallel` the server makes four slots that share the whole context (tried: `n_slots = 4, kv_unified = 'true'`). With a number given, each slot
gets only its part of the context, unless `--kv-unified` is given too (`tools/server/server.cpp`, `src/llama-context.cpp`). So leaving it alone is better
for an agent with side tasks than any number.

## Fit

Without `--n-gpu-layers`, `--fit` works out how many layers go on the card, and moves the experts of a mixture off it before whole layers. If the user sets
`--n-gpu-layers`, `--tensor-split`, `--n-cpu-moe` or a tensor override, it leaves the layers alone and only warns (`common/fit.cpp`).

## Threads

`--threads` is for writing and `--threads-batch` for reading. By default both use the number of real cores (`common/common.cpp`, `common_cpu_get_num_math`). On
Linux, a processor of Intel with two kinds of cores is an exception: there only the fast ones count. Without `--threads-batch`, `--threads` is taken for reading
too (`common/common.cpp`, `postprocess_cpu_params`). So when tuning tries another number for writing, it sets the number of cores for reading along with
it, unless you set one.

They only matter for the part of a model that runs on the processor. There, writing mostly waits for memory, and fewer threads can be faster. Reading
mostly computes, and can gain from cores that work on two threads at once. So tuning tries as many as the processor has in all, if that is more than its cores.
Which it is depends on the processor, so a plan sets neither.

The threads share the same work, so the numbers that come out are meant to be the same.

## Batch size

`--ubatch-size` is how many tokens are computed at once, 512 by default. It is held to `--batch-size`, 2048 by default (`src/llama-context.cpp`). Larger ones
can make reading faster on a card, and take more of its memory. `tools/server/README.md` says about `cache_prompt` that the numbers are not
the same to the last bit for different batch sizes, so an answer can change.

## Guessing ahead

`--spec-type ngram-mod` guesses the next words from what is in the prompt and in earlier answers. The model checks many guesses at once, which is faster
than one after another if they are right (`docs/speculative.md`). That fits edits, where a model writes again what it read. The words are drawn from the numbers of the
model, not from the guesses, but checking many at once is another batch size, so an answer can change. It is off by default.

`draft-mtp` guesses with layers of the model that were made for it. The server does not start with it if the model has none, so it is only tried
if the header of the model names them (`nextn_predict_layers`).

## Experts

`--moe-cache-fit` keeps the experts that are used most on the card, if some are computed by the processor. It also chooses the threads and batch sizes that
were not given (`common/arg.cpp`, `tools/server/README.md`). Where an expert is computed can change the last bits of a number. It is off by default.

## Less exact conversations

`--cache-type-k` and `--cache-type-v` keep the conversation with fewer bits. `q8_0` takes 34 bytes for 32 numbers instead of 64. That is a loss, whose effect on
answers is not known here. Criterion Q31 asks for such a test before any setting of this kind may be suggested.

## Flash attention

`--flash-attn auto` is the default, and turns it on where the model and the card can (`common/common.h`, `src/llama-context.cpp`).
