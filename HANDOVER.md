# Handover of the approval history (N63)

For the session that joins the steps. The code counts. **Remove this file before the pull request.**

## State
Built, attacked by an independent agent, and repaired. It stands in the base: `crates/harness/src/decisions.rs`, table `decisions` in 16 parts by session.

| Criterion | Test in `crates/harness/tests` |
|---|---|
| 6.2, one call each decided by a person, a rule, a model and a time limit: 4 lines with the right one, by search and in both exports | `decisions.rs`: `who_decided_is_always_known` |
| R1, R3: a line put in by hand allows nothing | `decisions.rs`: `the_history_allows_nothing` |
| 1.9: the lines go with their session, from the files too | `decisions.rs`: `a_deleted_session_takes_its_decisions_along` |
| 0.7: a made-up key is 0 times in table and export | `decisions.rs`: `a_key_is_in_neither_the_table_nor_the_export`; `decisions_attacks.rs`: the four tests with "key" in the name |
| In a CSV export, no cell can start a formula | `decisions.rs`: `long_and_strange_calls_are_kept_and_an_export_is_safe_to_open`; `decisions_attacks.rs`: `no_cell_...` |
| A decision that wasn't saved belongs to a call that didn't start | `decisions_attacks.rs`: `a_call_of_the_model_waits_for_its_line`, `an_inner_call_starts_only_once_its_line_is_saved`, `without_its_table_no_call_runs_that_is_then_in_no_history`; `decisions.rs`: `a_decision_is_saved_before_the_next_question_and_only_once`; `store.rs`: `a_decision_is_there_once_though_the_line_breaks_off_at_any_step` |
| 1.10: a step is saved within 50 ms | `store.rs`: `saving_a_step_takes_at_most_fifty_milliseconds`, which now saves a decision in each step |

**Time to save a step** (1,000 steps, with the disk written through, on a quiet computer with 4 cores, three runs each in turn). Before is 3913840, and after has a
decision with a call of 400 words in each step on top:

| | half of the steps | 95 of 100 | the slowest |
|---|---|---|---|
| before | 5.7 to 7.5 ms | 12.4 to 13.9 ms | 25 to 34 ms |
| after | 6.9 to 7.2 ms | 13.3 to 13.4 ms | 26 to 28 ms |

The limit is 50 ms for 95 of 100.

## What the attack found, and what was changed
Each has a test that failed before.
- A call that a tool makes started before its decision was saved. Now it waits like the calls of the model.
- If the database refused the line, the call ran and was in no history. **Now such a call doesn't start**, and the agent and the user are told. So with a
  full disk, no call runs. Before, the work went on unsaved. That is the safe reading of "a decision that wasn't saved belongs to a call that didn't start".
- Keys: as the name of a sub-agent, as a half where the reason of a model was cut, and a known one that looks like a picture.
- CSV: signs after a line break, a blank, a tab or a semicolon, and in full width get a `'` too. Cells are cut at the 32,767 signs that Excel takes, which is said in
  the cell. The export as JSON lines has all as it is.
- An approver that says that a time limit decided is believed also with a no. A refusal names no rule any more that had allowed the call before.
- The search found signs that only JSON adds, missed a Greek word, and took a time far ahead for one long ago.

## For the programs: a command `/decisions`
Nothing is built for it. All of it is in `misan_harness::decisions`, on the `Store` that the program has open:
- `store.decisions(&Wanted { words, tool, decider, decided, session, from, to }, before, most)` gives the newest first. For the next page, `before` is the `id` of the last one.
- `store.note_decision(what, &input, decided, (decider, who), why)` notes what was decided **outside of a session and of the guard**, such as `/tools keep` and `/mcp remove`, which
  the user types (step 5), or a change that the bridge refuses since a setting closes it (N61). Its `session` is empty, so it stays when sessions are deleted, as the yes
  does. For programs only. If it gives an error, the line may be there all the same.
- `store.export_decisions(&Wanted, &mut file, Format::JsonLines | Format::Csv)` writes the oldest first, and gives their number.
- `Decision` has `at, tool, input, decided, decider, who, why, asked, took_ms, part_of, says, asked_by`. `says` is what the question told the user beside the
  arguments, such as the whole script of a tool that an agent offers (up to 30,000 bytes). `Decider::name()` and `Outcome::name()` give the words. The texts are made up by models in
  part, so show them as the questions are shown, without control characters.
- Both block, so call them in `spawn_blocking`. It is for the user alone: never make it a tool of an agent.
- Whoever answers in the user's place, in `Approver::ask` or `Reviewer::review`, calls `guard::decided_by(Decider::Model or Rule, name)` in the same task, or it counts as a person.
  Auto mode, the commands of `outcomes` and the reviews of `growth` do. An approver whose time runs out gives `Answer::Late`; Discord does.

## Every place where a decision is made
The guard has one function for all calls (`Guard::clear`), and what it may return says who decided. **A new way to let a call pass doesn't compile without a decider:** it needs a
`decisions::Passes`, which is one of
- `Asked(Noted)`: somebody or a model was asked just now. Only `decisions::note` makes a `Noted`, so the line is there.
- `Rule(name)`: "allow rule", "change in the project", "kept in by a fence or container" (`Access::Within`), "only reads, or stays in the harness".
- `Before(what)`: the user agreed to just this before (`Plan::agreed`). It counts as a person, and `who` is "user, before: ...". It allows nothing.

| Where | Who | Test |
|---|---|---|
| `Guard::review`: rules, reading, changes in the project, a fence | rule, or person for an earlier yes | `an_earlier_yes_counts_as_the_users_and_allows_nothing` |
| `Guard::review`: the reviewer | model, rule (`decided_by`) or time limit | `each_step_of_deciding_has_its_line`, `a_model_that_takes_too_long_...` |
| `Guard::ask_with`: the user, or who stands before them | person, model, rule, time limit, nobody | `who_decided_is_always_known`, `whoever_answers_for_the_user_is_not_taken_for_a_person` |
| each `Refused` of `Guard::clear` | rule, by its `kind` or the name of the plugin | `each_step_...`, `a_plugin_that_refuses_is_named_...` |
| `agent.rs`, `clear`: unknown tool, a tool that waits | rule (`Guard::turned_down`) | `each_step_...` |
| `guard.rs`, `hold_back`: a result that may steer the agent | person | `a_plugin_that_refuses_is_named_and_so_is_a_held_back_text` |

`whoever_can_answer_for_the_user_is_known` reads the source and **fails if something new implements `Approver` or `Reviewer`** and is not in its list, with how it says who
decided. Those of steps 3 and 5 are in the list already.

`Config::part_of` and `Registry::part_of` name the larger work, such as "goal 7". Each decision has what stood there when it was made, also those of sub-agents.
`Wanted::part_of` finds them in all sessions.

## Joining with the other steps
Tried in a local merge with steps 5 and 3 (a238cea, 13d6da5). It builds, and the tests of the history, of the goals' proofs, of kept tools and of own tools pass. By hand it needs:
- **Conflicts** where both sides added lines: take both. In `agent.rs`, the loop for calls of tools has to be the one from here (a call waits in `cleared_ones` until its
  decision is saved), with `in_plan_mode` from step 3 in its closure `no`. In `session.rs`, take `mcp::screened` of step 5, whose `hold_back` needs `|_, _| {}` as its last argument.
- **Step 3, `guard.rs`:** `clear_agreed` becomes the outer function with the notes, and passes `agreed` on to `clear_it`. Where `agreed_before` sets `Decision::Allow`, add
  `plan.agreed = Some("a check of the goal".into())`.
- **Step 3, `Proofs::watch`:** `to.part_of().set(Some(&format!("goal {}", self.task.view().id())))`. A session that goes on after its goal has to set it back to `None`.
- **Step 3, `Reviews` in `plugins/goals/src/meter.rs`:** `decided_by(Decider::Rule, "budget of the goal")` before the verdict when the budget is used up. The test of the list demands it.
- **Step 5, `Own::plan` in `plugins/own-tools/src/tools.rs`:** without a question, `Plan { agreed: Some(format!("version {v} of {name}")), ..Access::Own.into() }`.
- **Who asked:** the column and field `asked_by` are there and searched and exported, but nothing fills them yet, since `Question::by` comes with step 3. In `Guard::ask_with`, beside
  `line.says`: set `line.asked_by` from `q.by`, through the same `clean`. `Question::agent` of `claude/fix-discord` is the column `agent`, which has its name already.
- **A yes that also covers the workers of a goal** (decided by the developer, built by step 5): set `Plan::agreed` to all of it, such as "version 2 of own_it, in session S, for goal
  7". The entry then shows the user as who decided, with the goal and the session of the yes. `part_of` has the goal beside it.
- **MCP servers:** a proposal always asks, so it has its line. A kept server starts with the session and is no call, and each call of its tools is decided as any other.
- **Terminal:** nothing to do. One yes to a line with its answers is one line, whose `input` has the answers.
- **Containers (step 4):** nothing to do if their calls have `Access::Within`. Another way without a question needs a `Passes`.
- **Security test:** its calls go through the guard. If a call runs since the user agreed to the test, set `Plan::agreed` to the name of the test.

Tests to add once they are joined (the first two passed in the trial):
1. `plugins/goals/tests/proof.rs`: agree to a check, run with a store, and look for `part_of: "goal <id>"`. Both runs of the check are "person" with "user, before: a check of the goal",
   and the agent's own command between them is "person" with "user".
2. `plugins/keep/tests`: keep a tool, run it in a new session. Its line is "person" with "user, before: version 1 of own_it".
3. `plugins/goals`: a goal with two workers has the decisions of both under one `part_of`, and a second goal none of them.
4. `plugins/security`: a call within an agreed test, and one beside it.

5. `plugins/keep`: `/tools keep` and `/tools ask` each leave a line without a session, and the bridge one for a change that it refuses (`Store::note_decision`).
6. `plugins/own-tools`: the line of ToolOffer has the whole script in `says`, and each call that a self-made tool makes has a line of its own.

**Open:** the onlooker of step 3 judges with an agent that is not saved, so what is decided about its calls has no line. It can only read.

## Changes outside of the new module
- `agent.rs`: saves the decisions in the same step as the call, before it starts. `guard.rs`: notes who decided (`note`, `made`, `decided_by`, `Answer::Late`).
- `store.rs`: the table, deleting, `Line::decided`. `record.rs`: `Decided::Late`, `hide_each`. `review.rs`: says when a model was too late.
- `programs/assistant/src/host/auto.rs`, `programs/discord/src/ask.rs`, `plugins/outcomes/src/proof.rs`: say who decided.

## Known limits
- If a model passes a call on to the user, its line is saved together with their answer. If the program ends while that question is open, it is missing. No call ran then.
- In auto mode, a "dangerous" or "unclear" by the model before a question to the owner has no line of its own, only what the owner said.
- Sessions that save nothing have no history. So have reviews of `growth` and rounds of `heartbeat`.
- Nothing deletes the lines without a session.
- "The oldest first" goes by the order in which the lines were saved, which can differ from the time if the database was away.
- The arguments are cut at 100,000 bytes and long texts in them in the middle, which is said there. The saved conversation has them.
- The search uses the database, tables, steps, pages and deletion of the store. It doesn't use the index of words of the conversation search: that knows whole words
  only, and here people look for parts of commands, paths and flags. So a search for words reads all lines that the other filters leave: 6 s for 400,000. Sessions go on meanwhile.
- Not from this work: in saved conversations, a known key stays if it stands in arguments of the exact form of a picture (`media` and `data`).
- How Excel and Google Sheets take the CSV was not tried, only LibreOffice.

## Text for docs/architecture.md, after "What is deleted"
"**Who decided.** Each step of deciding about a call has a line in the table `decisions`: whether a person, a rule, a model or a time limit decided, which one, why, and how
long it took. It is saved in the same step as the call, before that starts. If it can't be saved, the call doesn't start. It is a record: the guard never reads it, so nothing
in it allows a call. Agents have no tool for it. It goes with its session. A copy of a session has none of the original's lines."
And in the table of modules: "`decisions` | Who decided about each call, to search and to export".

## Text for spec/NEXT_PHASE.md, N63
"Built in the base as `decisions`, checked on Linux. No program shows it yet (`/decisions`)."

## Line for spec/COVERAGE.md
"N63, 6.2: crates/harness/tests/decisions.rs `who_decided_is_always_known`, `the_history_allows_nothing`, `a_deleted_session_takes_its_decisions_along`; decisions_attacks.rs."

## Beside ScopeWeaver
Compared with `db/schema.sql`, `db/intercept.go`, `db/intercept_filter.go` and `server/intercept_export.go` at 83a1303, by reading. Against the words of the plan (each
decision, to search and to export, with a person, a rule, a model or a time limit), nothing is missing here. Theirs only knows `model`, `rule` and `unknown` as the
source; here a person and a time limit have names of their own, and each step of deciding has its line. What theirs has and the plan doesn't ask for:
- The number of all matches beside a page, and a search by the number of the record or by the title of the conversation.
- Questions that are still open stand in the list too. Here a line comes with the decision.
- An export that breaks off is made to look like a failed download. Here `export_decisions` gives an error, and **the program has to delete the file then**.
