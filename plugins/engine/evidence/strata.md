# Strata

Read in the [source](https://github.com/niko1221/strata) at commit 464a7bd, December 2026. **It was not run**, since it needs a graphics card. File names
below are from that repository.

## The run config

The setup writes how the engine starts into a file for each model, `strata-<model>.json`. Its `args` go to the engine, with `--pack` for the folder that Strata
made from the model, and `--native` or `--model` for the file with the weights (`terminal/setup.py`).

What a person set there stands in `user_args`, which win over `args`, or was changed in `args` since the setup kept a copy of them in `args_written`. An option that is
in that copy but no longer in `args` was taken out by hand (`terminal/strata_control/user_args.py`, `capture`). The calibration of the setup writes into `args` too
(`terminal/setup.py`, `calibrate_config`). Another one also brings the copy up to date and notes what it chose in `calibrated`
(`terminal/strata_control/arg_layers.py`, `record_calibration`). A plan and a tune leave all of that as it is, and the plan shows it. What stands in
`server.json` wins over it. `--native`, `--model` and `--pack` only say where the model is, so they are no settings.

A start gets a copy of the run config. What was set there stands in the `user_args` of the copy, before what `server.json` sets, and `args_written` is left out.
With it, Strata would look for changes in `args` once more, and these would win over `server.json`.

What only the setup wrote into `args` is not taken for a wish of yours, so a plan or a tune may change it. But it is what the engine gets. So it counts for the
memory that a start needs, and for the context that a result names.

## Memory

Some models bring a table with one row for each token, in the second part of their file or in one of its own that `--ple-gguf` names (`docs/MODELS.md`). The engine leaves it
on the disk and reads the rows that it needs, unless `--ple-io` is `ram` or `anon`. So it does not count for the memory. A result still depends on it, so its hash is
part of the result.

For the ready NVFP4 models, `--native` is a small file without experts. The table is a file of its own, and the experts lie in `experts.bin` in the folder of `--pack`
(`terminal/setup.py`, `NVFP4_REPOS`). Both belong to the size of the model then. If the file of the model has experts itself, `experts.bin` is a copy and is not counted
(`docs/DETAILS.md`). The file of `--embd-gguf` with 1.3 GB and the folder of `--mtp` with about 1 GB are not counted. The number is too low by that.

On a computer with little memory, the setup also lets the engine read experts from the disk (`terminal/setup.py`). With `--resident-budget-gib` or `--ram-experts-gb`, only as
many gigabytes as that count, and the table if it is held. With `--mmap-experts`, `--ssd-experts` or `--resident-experts`, how much is held is not known, so nothing but such a table counts. The number is
too low then, but nothing is refused that would run. Strata can also choose such a mode by itself at a start, which the harness does not see.

`--kv` says how exactly a conversation is kept. `int8` and what is like it takes half of the memory, and the smaller kinds about a quarter.

If the system ends the engine because memory ran out, Strata itself goes on. It says "killed by signal 9" then (`terminal/serve/server_parts/engines.py`).

## The engine

In normal use, `exe` in the run config is no path but `component:strata-engine`, or the name of another component for a model with an engine of its own
(`terminal/setup.py`, `engine_exe`). At a start, Strata looks for the newest installed package that fits the computer, the `backend` of the run config and its cards
(`terminal/strata_control/engine_component.py`, `expand`). `strata serve --plan` only repeats what stands in the run config. `strata components engine` shows what is
installed, but it does not know the run config. So the harness asks `strata doctor --profile`, which looks with the run config as a start does. If no engine fits, nothing
starts, and the message says how to get one.

The build in a result names the engine by its program and the libraries beside it, and the run config without its keys and its port. After an update of Strata, the
same run config is another build. This has two limits:

- A start also checks each file of the package, and takes an older one if one is damaged. `doctor` does not check that, so the build would name the damaged one.
- Libraries in other folders, which the package or `lib_dirs` can name, are not part of the build. Only the names of the folders in the run config are.

Strata moved the models of the old `strata-q4-lite` to its main engine. For a run config that still names it, a start writes a new run config first
(`terminal/serve/qwen4_kind.py`, `move_before_start`). The harness does not do that unasked. It says which command does it.

## Keys

Requests carry the first key of `api_key` (`terminal/serve/server_parts/http_api.py`, `key_list`), or else of `api_keys` (`terminal/serve/server.py`).

## Context size

The setup of Strata works out the context for the card and writes it into the run config, as `--max-context`. A plan leaves that alone. The engines for some models call
it `--max-ctx`, `--ctx` or `--context` (`models.py`, `context_flags`). In `server.json` each of these names will do, and the engine gets the one that stands in the run config.

## Conversations on disk

When memory is short, Strata moves earlier conversations to disk. `--conversation-spill-mib 0` turns that off. Files stay after the end only
with `--conversation-spill-persist`, but a crash can leave them behind too. They hold what was said, with any keys in it. For some models, the server adds a
folder for them by itself. The harness can't see that from the settings, so look at its output if that matters to you.

## Reading in larger parts

`--prefill auto:32768` reads long prompts in larger parts. The tuner of Strata tries it on cards with 24 GB or more and counts 4096 MB of extra memory
for it (`terminal/strata_control/tune_knobs.py`, `prefill_32k`). Strata lists it as exact. It is treated as one that can change answers here,
since that was not checked.

## Guessing ahead

`--spec` is how many words are guessed ahead. The tuner of Strata allows 3 and 4, and lists 2 as 4% to 11% and 6 as 4% to 16% slower
(`tune_knobs.py`, `BOUNDS` and `NEVER`). It says that answers can change with it. The same list is the source for what does harm here:
`--lookup-chain`, and `--expert-cache 0`.
