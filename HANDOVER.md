# Handover of the approval history (N63)

For the session that joins the steps. The code counts. **Remove this file before the pull request.**

## State
Built, with `/decisions` in misan, the assistant and Discord. Attacked twice by independent agents, and repaired. Steps 3 (12d7b70) and 5 (5e7f208) are merged in. The record is in the
base: `crates/harness/src/decisions.rs`, table `decisions` in 16 parts by session. The command is `decisions/command.rs`.

| Criterion | Test in `crates/harness/tests` |
|---|---|
| 6.2, one call each decided by a person, a rule, a model and a time limit: 4 lines with the right one, by search and in both exports | `decisions.rs`: `who_decided_is_always_known` |
| 6.2 in misan: found and exported through its window | `programs/misan/tests/window.rs`: `the_user_sees_who_decided_in_the_window_and_exports_it` |
| 6.2 in the assistant: the same through its window | `programs/assistant/src/main.rs`: `the_window_shows_and_exports_who_decided` |
| 6.2 in Discord: the same for the owner, in private only | `programs/discord/src/front/tests.rs`: `the_owner_sees_in_private_who_decided_and_exports_it` |
| All of a goal is found by the goal, with who asked | `plugins/goals/tests/engine.rs`: `the_history_finds_all_workers_of_one_goal_and_none_of_another` |
| An earlier yes counts as the user's and is told from one just now | `plugins/goals/tests/proof.rs`: `the_history_tells_an_earlier_yes_...`; `plugins/keep/tests/keep.rs`: `the_history_says_which_yes_...` |
| R1, R3: a line put in by hand allows nothing | `decisions.rs`: `the_history_allows_nothing` |
| 1.9: the lines go with their session, from the files too | `decisions.rs`: `a_deleted_session_takes_its_decisions_along` |
| 0.7: a made-up key is 0 times in table and export | `decisions.rs`: `a_key_is_in_neither_the_table_nor_the_export`; `decisions_attacks.rs`: the four tests with "key" in the name |
| In a CSV export, no cell can start a formula | `decisions.rs`: `long_and_strange_calls_are_kept_and_an_export_is_safe_to_open`; `decisions_attacks.rs`: `no_cell_...` |
| A call waits for its line while the database is away | `decisions_attacks.rs`: `a_call_of_the_model_waits_for_its_line`, `an_inner_call_starts_only_once_its_line_is_saved`; `decisions.rs`: `a_decision_is_saved_before_the_next_question_and_only_once`; `store.rs`: `a_decision_is_there_once_though_the_line_breaks_off_at_any_step` |
| N01: if the database refuses the line, the session goes on, the user is told once, and list and export say that there is a gap | `decisions_attacks.rs`: `without_its_table_a_call_runs_and_the_history_says_that_it_has_a_gap`; `decisions_second.rs`: `a_call_whose_line_is_refused_runs_and_has_its_line_later`, the same for an inner call, `a_gap_stays_when_the_session_goes_on_in_another_run` |
| 1.10: a step is saved within 50 ms | `store.rs`: `saving_a_step_takes_at_most_fifty_milliseconds`, which now saves a decision in each step |

**Time to save a step** (1,000 steps, with the disk written through, on a quiet computer with 4 cores, three runs each in turn). Before is 3913840, and after has a
decision with a call of 400 words in each step on top:

| | half of the steps | 95 of 100 | the slowest |
|---|---|---|---|
| before | 5.5 to 5.7 ms | 11.8 to 12.3 ms | 24 to 25 ms |
| after | 6.5 ms | 12.8 to 13.1 ms | 26 ms |

The limit is 50 ms for 95 of 100.

## What the attack found, and what was changed
Each has a test that failed before.
- A call that a tool makes started before its decision was saved. Now it waits like the calls of the model.
- If the database refused the line, the call ran and nobody could see that the history lacked it. For a while such a call didn't start, which was more than anybody asked for and
  against N01 ("The session goes on, marked as not saved"). **Now it runs, and the gap is marked.** The first tests of that were changed with it.
- Keys: as the name of a sub-agent, as a half where the reason of a model was cut, and a known one that looks like a picture.
- CSV: signs after a line break, a blank, a tab or a semicolon, and in full width get a `'` too. Cells are cut at the 32,767 signs that Excel takes, which is said in
  the cell. The export as JSON lines has all as it is.
- An approver that says that a time limit decided is believed also with a no. A refusal names no rule any more that had allowed the call before.
- The search found signs that only JSON adds, missed a Greek word, and took a time far ahead for one long ago.

## What the second attack found
11 faults, each with a test in `crates/harness/tests/decisions_second.rs`. All are repaired but for one part of the first, see the limits.
- Halves of keys, and keys with blanks in them, in what a question said and in the name of the work. A work with a long name or a key in it wasn't found by its name.
- An allow rule that let a call pass was put down to an earlier yes of the user. Now the rule stands there.
- A call that a tool makes could start after a stop, could wait for the lines of others, and could wait forever if its tool tried again after a short time.
- A decision could get the name of the goal that began while the user was being asked.
- `note_decision` waited without an end for a table that another program holds. Now 5 seconds, like all else that saves.

## The command `/decisions`
| Typed | Gives |
|---|---|
| `/decisions` | the newest 20, and how to get earlier ones |
| `/decisions NUMBER` | all of one: the call, what the question said, who asked, the reason |
| `by:person`, `rule`, `model`, `time`, `nobody` | who decided |
| `was:allowed`, `refused`, `passed`, `no` | what was decided |
| `tool:NAME` `session:ID` `goal:NUMBER` `days:NUMBER` | the rest of the filters; other words are searched for in the call, the reason and who decided |
| `/decisions export FILE [filters]` | a new file, `.csv` as a table, else one JSON object in each line. Quotes for a name with blanks |

An export never writes over a file, is for the user's account alone, and is deleted if it breaks off. In Discord, only the owner gets an answer, only in private, and a file goes
into the folder `exports` of the program under a plain name. All of it is in `Store::decisions_command`, so that the three programs do the same.

For whoever builds on it:
- `store.decisions(&Wanted, before, most)` gives the newest first. For the next page, `before` is the `id` of the last one. `store.export_decisions` writes the oldest first.
- `store.note_decision(what, &input, decided, (decider, who), why)` notes what was decided **outside of a session and of the guard**. **Nothing calls it yet.** It is meant for `/tools keep`,
  `/tools ask` and `/mcp remove`, which the user types (step 5), and for a change that the bridge refuses (N61).
- All of them block, so call them in `spawn_blocking`. It is for the user alone: never make it a tool of an agent.
- Whoever answers in the user's place, in `Approver::ask` or `Reviewer::review`, calls `guard::decided_by(Decider::Model or Rule, name)` in the same task, or it counts as a person.
  A model that passes a call on calls `guard::passed_on_by`. An approver whose time runs out gives `Answer::Late`.

**Gaps:** `Store::gaps(&Wanted)` gives them. While decisions of a run are not saved, a small file in the folder `gaps` of the store has the session, the agent, from when to when, and how
many are missing. It goes once all is saved after all, and stays if the program ends before. It goes with its session too. `/decisions` says it above each list, whatever else is looked for,
and an export has it as its first line, with "not saved" as what was decided and the number 0.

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
decided.

`Config::part_of` and `Registry::part_of` name the larger work, such as "goal 7". Each decision has what stood there when it was made, also those of sub-agents.
`Wanted::part_of` finds them in all sessions.

## Joining with the other steps
**Done here** for steps 3 and 5: the guard's `agreed` for a check of the goal, `part_of` in goal mode and for each agent of a goal, `decided_by` for a budget that is used up, `Plan::agreed` for kept
and agreed tools, and `asked_by`, which `PartOf::new(work, name)` fills. `Question::by` is set after the guard, so it can't be taken from there.

**To do by hand where this is joined with more:**
- `agent.rs`: the loop for calls of tools has to be the one from here. A call waits in `cleared_ones` until its line is saved, and `back` lives across the rounds.
- `guard.rs`: `clear_agreed` is the outer function with the notes, and passes `agreed` on to `clear_it`.
- A new `Approver` or `Reviewer` has to be put into the list of `whoever_can_answer_for_the_user_is_known`, and a new way to pass needs a `Passes`.
- Several workers in containers (step 4): nothing if their calls have `Access::Within`.
- Security test: if a call runs since the user agreed to the test, set `Plan::agreed` to the name of the test.
- `/traffic` (N62) and `/decisions` stand beside each other in the lists of commands. Take both.

**Tests still to add,** by whoever joins the part:
1. `/tools keep` and `/tools ask` each leave a line without a session, and the bridge one for a change that it refuses.
2. The security test: a call within an agreed test, and one beside it.

**Open:** the onlooker of step 3 judges with an agent that is not saved, so what is decided about its calls has no line. It can only read.

## Changes outside of the new module
- `agent.rs`: saves the decisions in the same step as the call, before it starts. `guard.rs`: notes who decided (`note`, `made`, `decided_by`, `Answer::Late`).
- `store.rs`: the table, deleting, `Line::decided`. `record.rs`: `Decided::Late`, `hide_each`. `review.rs`: says when a model was too late.
- `programs/assistant/src/host/auto.rs`, `programs/discord/src/ask.rs`, `plugins/outcomes/src/proof.rs`: say who decided.

## Known limits
- If a model passes a call on to the user, its line is saved together with their answer. If the program ends while that question is open, it is missing. No call ran then.
- In auto mode, what the model said before a question to the owner has a line of its own, "passed on", with the same `call` as the line of the owner. The owner's line doesn't repeat it.
- Sessions that save nothing have no history. So have reviews of `growth` and rounds of `heartbeat`.
- Lines without a session come only from `note_decision`, so today there are none. Nothing deletes them. With what a user types they grow slowly. If the bridge notes each change that
  it refuses, a program could make them grow without end, so that needs a limit first.
- A gap is marked in the folder of the store of that program. Another program with a folder of its own on the same database doesn't see it. If the file can't be written either, such
  as on a full disk, only the user is told, once.
- If the computer goes off in the moment between a decision and the first try to save it, nothing marks that. The call didn't run then.
- If a key that only the settings know stands in the name of a goal, that goal isn't found by the original name, only by the one with the key hidden.
- "The oldest first" goes by the order in which the lines were saved, which can differ from the time if the database was away.
- The arguments are cut at 100,000 bytes and long texts in them in the middle, which is said there. The saved conversation has them.
- The search uses the database, tables, steps, pages and deletion of the store. It doesn't use the index of words of the conversation search: that knows whole words
  only, and here people look for parts of commands, paths and flags. So a search for words reads all lines that the other filters leave: 6 s for 400,000. Sessions go on meanwhile.
- Not from this work: in saved conversations, a known key stays if it stands in arguments of the exact form of a picture (`media` and `data`).
- How Excel and Google Sheets take the CSV was not tried, only LibreOffice.

## Defaults that the developer has not confirmed
- The limits: 20 lines on a page, 100,000 bytes of arguments, 30,000 bytes of what a question said, 5 seconds of waiting for the table.
- Lines go with their session, and there is no other age at which they go.
- In Discord, a file goes to the computer of the owner and is not sent.

## Text for docs/architecture.md, after "What is deleted"
"**Who decided.** Each step of deciding about a call has a line in the table `decisions`: whether a person, a rule, a model or a time limit decided, which one, why, and how
long it took. It is saved in the same step as the call, before that starts. While the database is away, the call waits. If it refuses the line, the session goes on, the user is told, and list and export say that there is a gap. It is a record: the guard never reads it, so nothing
in it allows a call. Agents have no tool for it. It goes with its session. A copy of a session has none of the original's lines."
And in the table of modules: "`decisions` | Who decided about each call, to search and to export".

## Text for spec/NEXT_PHASE.md, N63
"Built in the base as `decisions`, and shown and exported with `/decisions` in misan, the assistant and Discord. Checked on Linux."

## Line for spec/COVERAGE.md
"N63, 6.2: crates/harness/tests/decisions.rs `who_decided_is_always_known`, `the_history_allows_nothing`, `a_deleted_session_takes_its_decisions_along`; decisions_attacks.rs; decisions_second.rs; programs/misan/tests/window.rs `the_user_sees_who_decided_in_the_window_and_exports_it`;
programs/assistant/src/main.rs `the_window_shows_and_exports_who_decided`; programs/discord/src/front/tests.rs `the_owner_sees_in_private_who_decided_and_exports_it`."

## Beside ScopeWeaver
Compared with `db/schema.sql`, `db/intercept.go`, `db/intercept_filter.go` and `server/intercept_export.go` at 83a1303, by reading. Against the words of the plan (each
decision, to search and to export, with a person, a rule, a model or a time limit), nothing is missing here. Theirs only knows `model`, `rule` and `unknown` as the
source; here a person and a time limit have names of their own, and each step of deciding has its line. What theirs has and the plan doesn't ask for:
- The number of all matches beside a page, and a search by the number of the record or by the title of the conversation.
- Questions that are still open stand in the list too. Here a line comes with the decision.
- An export that breaks off is made to look like a failed download. Here `export_decisions` gives an error, and the command deletes the file then.
