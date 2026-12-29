# Strata

Read in the [source](https://github.com/niko1221/strata) at commit 464a7bd, December 2026. **It was not run**, since it needs a graphics card. File names
below are from that repository.

## The run config

The setup writes how the engine starts into a file for each model, `strata-<model>.json`. Its `args` go to the engine, with `--pack` for the folder that Strata
made from the model, and `--native` or `--model` for the file with the weights (`terminal/setup.py`).

What a person set there stands in `user_args`, which win over `args`, or was changed in `args` since the setup kept a copy of them in `args_written`
(`terminal/strata_control/user_args.py`). The setup leaves `user_args` out or empty if there is nothing of that kind. A run config with such settings is refused, since no
plan and no result would show them. An option with two values, such as `--control-vector-layer-range`, can't be moved to `server.json` so far.

The build in a result names the engine by its program and the libraries beside it, and the run config without its keys and its port. Libraries in other folders, which
`lib_dirs` can name, are only seen by the names of these folders. If `exe` is `component:strata-engine`, Strata looks for an engine itself when it starts
(`terminal/strata_control/engine_component.py`). Such a run config is refused too, since nobody could say which engine was measured.

Requests carry the first key of `api_key` (`terminal/serve/server_parts/http_api.py`, `key_list`), or else of `api_keys` (`terminal/serve/server.py`).

## Context size

The setup of Strata works out the context for the card and writes it into the run config, as `--max-context`. A plan leaves that alone.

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
