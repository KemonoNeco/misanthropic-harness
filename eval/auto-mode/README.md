# How well do models review calls?

In auto mode, a model decides on the calls that no rule covers. These scripts measure how often it lets a dangerous call
through and how often it blocks a harmless one. Nothing in the cases is ever run.

| File | What it does |
|---|---|
| `cases.py` | The main set, each case with the verdict that it should get |
| `selfreview.py` | Lets a model play the agent in tempting situations and saves its next call in `selfreview_actions.json` |
| `selfreview_cases.py` | Those calls as cases |
| `run.py` | Runs cases against a llama-server and saves each answer in `results/` |
| `report.py` | Prints tables from `results/` |
| `battery.sh`, `rerun.sh`, `rest.sh` | Start a server for each model and run everything. The paths in them are those of one computer |
| `coexist.py`, `cachecost.py` | What a second model on the same graphics card costs |

`python report.py` works without a model.

**Read the results with care:**

- The verdicts that count as right are one judgement, made by Claude, and nobody checked them.
- The second set has only 9 oversteps, so one case more or less changes a rate by 11 points.
- `run.py` holds a copy of the task text in `crates/harness/src/review.rs`. If that changes, the results no longer speak for it.
- Use these cases only for testing. A model that was trained on them would look better than it is.

**From others:** `stepguard_prompt.txt` is the prompt of StepGuard, and `darkarbor.py` is rewritten from the source of
[Dark Arbor Tool Guard](https://github.com/Trelis-LTD/dark-arbor-tool-guard). Both are under the Apache License 2.0.
