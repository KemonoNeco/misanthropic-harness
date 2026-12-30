# Handover

For the session that goes on with this branch. Material, not instructions; the code counts. Paths below /tmp or /home/user/fix are on another computer. **Remove this file before the pull request.**

## Report on the joined goal mode, after two attacks

### how
The task speaks of 17 findings, but its list has 16. 15 of them are real: I wrote the tests first and saw them fail on the old code. The 16th is no behaviour but surplus code, and a search showed that only tests used it. The new tests are in plugins/goals/tests/whole.rs, unless another file is named.

1. Process cut loose (high): the mark that the harness puts on what a command starts now begins with the session (crates/harness/src/tools/shell.rs, new `living(sessions)`). Before each check and count, all living processes of the task's sessions stop the proof like a background task. The user is told which, with `processes` and `offers: ["let_run"]`. New `Task::let_run` lets exactly this process (number and start time) and what it starts run on. I look only before each check, not after it: nothing but the check itself can start in between, and what it leaves stops the next check. Where processes can't be found (all but Linux), the user is told once by a message, not in the report. Tests: a_process_that_was_cut_loose_stops_the_check_and_is_named, the_user_can_let_a_process_run_beside_the_checks.
2. chmod: the right to execute is part of the checksum for frozen files, limits and watched tests. Test: tests/frozen.rs, a_frozen_file_that_can_not_be_run_any_more_was_changed.
3. Database: a trigger refuses UPDATE on goal_proofs. The session keeps the proofs, a checksum of what is frozen and the budget in memory. A difference that no program call noted proves nothing, is told, and a budget is put back. Test: a_proof_or_a_budget_that_changed_in_the_database_by_itself_counts_for_nothing.
4. Pause: go_on and go_on_with raise the change counter after a pause too. Test: what_changed_in_a_pause_opens_the_goals_again.
5. Numbers: checksums are kept from the start, the share has to be reached among the first files too, a file that is gone leaves the count only if its first version was read, and new and changed files are named. Test: files_that_the_agent_made_or_emptied_bring_a_number_no_nearer_unseen. For a goal of 100%, files that the agent emptied and then read still count. They are only named, as the review proposed.
6. .gitignore and old times: files found at the start of the session, or that a tool read or wrote, are compared even if ignored later. Files above 1 MiB are compared by the time of the file system too. Test: what_a_check_changes_is_seen_behind_an_ignored_name_and_an_old_time.
7. Changes before a limit: the saved calls are searched when the limit comes in, told and kept in the report. Test: a_change_before_the_limit_was_handed_in_is_told.
8. Another folder: the files that a call changes, and the folders that a command names, open the goals of the task whose project they lie in. Test: a_task_in_another_folder_that_writes_into_this_one_opens_its_goals.
9. Path of a limit: the words of a limit, and a path that isn't there, are checked for what was declined. A path that is there is not, or a declined edit would block the limit for that very file. Test: a_declined_command_is_not_handed_on_in_the_path_of_a_limit.
10. Kill in a check (high): when a task is found left behind, its goals and those of other tasks in the same folder are opened. Test: a_program_that_is_killed_in_a_check_leaves_no_goal_proven_that_it_broke, which kills a real second program.
11. Open items: the out-of-budget reason names them. Test: a_budget_that_ends_with_open_items_says_that_they_kept_the_proof_back.
12. Loop of GoalDone: goes on once with "End your turn now", and blocks the second time. Test: a_loop_of_done_is_looked_at_before_it_blocks.
13. Report: new field `Report::looks` with the last look at each open goal and each goal proven by a number, and a text for a look that was cut off. Test: the_report_says_what_the_last_look_brought.
14. Model away: told at the first wait, with reason and time. Test: the_user_hears_that_the_model_is_away_and_how_long_the_wait_is.
15. Bold: one helper for all three places. Test: a_need_for_the_user_counts_in_bold_too.
16. Second way to run proofs: `impl Plugin for Proofs`, AtEnd, sends_back, has_open_work, STUCK and the goal parameter are gone. I did not move the tests to `Goals::mode`: a small plugin in tests/common/proving.rs drives `Proofs::watch` for them, so their assertions stay as they were.

### suites
- cargo test -j2 -p misan-plugin-goals, last run on the commit: 179 passed, 0 failed, 1 ignored. The ignored one is `a_program_to_be_killed`, the helper program that the kill test starts itself. No existing test was skipped, loosened or deleted. Two setups changed: tests/common/proving.rs and one line in tests/proof.rs use the test-side plugin instead of the removed one.
- cargo clippy -p misan-plugin-goals -p misan-harness --all-targets: no warning in the goals crate or in the two harness files that I changed. Warnings are left in crates/gate and in harness files that I didn't touch.
- cargo check --workspace --all-targets --features claude: finished without an error.
- misan-harness, since shell.rs and background.rs changed: tests background, core, agent, sessions, ending_calls and plugin all pass. In the lib tests, 98 passed and 4 failed at a load of about 19. All four check how long something takes. Three passed when run alone. store::tests::saving_a_step_takes_at_most_fifty_milliseconds failed again alone under the same load. I did not touch store.rs and take it for the load, but did not run it on the base to confirm. The other test programs of the harness were not run.
- Skipped: Windows, macOS and a real model.

### doc_changes
No document was changed. This is the whole text; it replaces the texts of the earlier reports on goals.

=== docs/architecture.md, section on goals ===

**What is kept.** `plugins/goals` keeps the user's goals in the shared database (`Base::shared`): tasks in a queue, and for each a graph of goals, work items, facts, hints and digests, with a map of the things that they are about, only as pointers and checksums. The database itself refuses a state that a kind can't have, a link into another task, a change to the proof of a goal, and any change to a task that has ended. A work item belongs to one worker for a time that they renew, and is free again when that runs out. After three workers who were not heard of again it is blocked. A change that was saved, but whose answer got lost, is known by its mark when it is tried again, so it undoes nothing that others did since. A task whose program is gone is paused until the user goes on with it. What a check or a number had proven is open again then, also for other tasks in the same folder, since the last check can have changed files. A paused task keeps its room as long as a worker still is at an item. Several workers and a planner can't be used yet.

**One call for a session.** `Goals::mode(run)` gives a session all that belongs to a goal: the tools of the agent, the limits of the user, the saved calls that facts rest on, the frozen files, the proof of each goal and the budget. The program starts the session with the configuration of `Mode::prepares` and calls `Mode::work`. It must not use `Proofs::watch` in the same session, or each check runs twice. `Mode::new(run, proof)` takes a proof of the program's own and brings no tools, limits or saved calls.

**How a goal closes.** `proof.rs::close` is the only place that sets a goal to proven, and no tool of a model leads there. There are three proofs:
- **Check**: the harness runs the exact command of the user when the main agent ends its turn and no item is open, or when the agent says with GoalDone that a goal is reached. It is a call like any other, so the guard and the user decide each time. It passes only if it ran, exited with 0 within its time (10 minutes at most), ran in the folder of the task, and no call that may change files came since it began. A check that was refused, cut off or never ran is no pass.
- **Measure**: the harness lists the files that fit a pattern and counts those that were read whole and are unchanged since. It counts after all checks of the same look. Files that were there when the goal was set stay in the count, also if they are hidden by .gitignore. One that is gone counts as missing, unless it was read as it was at the start. The share has to be reached among the files of the start as well as among all, so files that an agent adds don't bring it nearer. Files that are new or have other words in them since the goal was set are named in the result and in the report: a file can have been read only once there was little left in it.
- **Look**: only the user says it, through `Task::looked`.

**What follows a look.** If a check or a number fails, the agent gets the goal, the command and the end of the output, without keys, and goes on. If only the user can change something, such as a check that nobody allowed, a goal that they have to look at, or a check that writes into what is frozen, the task ends as "needs you". If another goal still failed, the user is told at once and the agent goes on with that one. If the look itself went wrong, such as with the database, nobody knows whether the goal is reached: the user is told, the agent hears that it isn't its fault, and after three times in a row the goal ends as blocked. An error is never taken for "nothing to prove".

**When it is stuck.** Goal mode has the only brake. Three failures in a row with nothing changed in between end the goal as blocked, whatever the output said. Six with the same words do so even if something may have changed. A measured number that grew is no standstill. `Proofs` is no plugin of its own: it saves the calls and gives the `Prover`, and whoever uses it without goal mode needs a brake of their own.

**Nothing runs beside a proof.** No check runs and nothing is counted while this session has something running in the background, such as a server or a sub-agent, since nobody sees what that changes. The agent is told to wait for it or stop it, and the user is told once which it is. A check that needs a server has to start it itself. The same goes for a process that a command cut loose, such as with `setsid`, in any session of the task: what the harness starts for Bash, PowerShell or Monitor carries the session in its environment (`MISAN_RUN_ID`), and all living processes with it are looked for before each check and each count. The user can let one run that is meant to stay, such as a program that keeps keys (`Task::let_run`, with a value from `processes` of the message). That is for this one process and what it starts, and one that is started later in its place is asked about anew. A process that a check left behind, such as a build server, stops the next check too. Not found are a process that cleared its environment, one of another user or in a container, and all of them on systems other than Linux. There the user is told once that the harness can't see this.

**Whether a proof is still fresh** goes by a counter, `goal_tasks.changes`, and not by clocks. Each call that may change files raises it, before and after it runs, also a harmless command such as `ls`, and opens the goals again that a check or a measure had proven. It does so for all tasks that have not ended and whose project is the same folder, or one above or below it, and for a task elsewhere if the call changes a file in its project or a command names a folder there. A task that goes on after its end or after a pause, also with another budget, has its checks and numbers looked at again too. What the user does outside of the harness while a task runs is not seen.

A check can change files itself, such as a formatter. If another goal could rest on them, the files of the project are compared before and after it: by content up to 1 MiB, larger ones by size, by time, and on Unix also by the time that the file system keeps, which nobody can set back. If they differ, the other goals are open again and are looked at once more in the same look, which asks again. So a check runs twice at most in one look. If two checks keep changing files, one goal stays open and the user hears which files it was. Files that git ignores or that the user's rules close are not compared. But a file that a search found when the session began, or that the agent read or wrote with a tool, stays among them, also if a new line in .gitignore hides it. One that a command made and hid at once is not seen. `goal_tasks.by_checks` counts these changes apart, since nobody did something about a failure with them.

**Frozen files.** Edit and Write on them are refused by a deny rule of the user. A command could still change them, so their checksums from when the task was set are compared before and after each check, with who may run them: a test without the right to be started was changed. A new, changed or missing file makes the check fail and is named. What a frozen link leads to is compared too, and named as `tests/run.sh -> real/run.sh`, but Edit and Write there are not refused. A link to a folder in which the frozen one lies is not followed. A pattern or a path with `~` is refused when the task is set. The `added` event of the task says what is frozen but isn't there yet, and which links are not followed. A new file in a frozen folder counts as a change, also if the check itself wrote it, such as `__pycache__`. Then the task ends as "needs you", and the message says how to set the goal so that it doesn't happen: with a command that writes such files elsewhere or not at all (for Python, `PYTHONDONTWRITEBYTECODE=1` before it), with only the files frozen that matter, or with the folder frozen again as it is now (`Task::freeze`). The report names other changed files that look like tests (`Report::tests`).

**The database itself.** A command that the user allowed can get at the database. So the session keeps in its memory what the user set: the proofs, a checksum of what is frozen, and the budget. The proof of a goal never changes, what is frozen changes only through `Task::freeze`, and the budget only through `Task::set_budget` and `Task::go_on_with`, and both are noted as events. If something differs without such an event, nothing is proven by it, a budget is put back, and the user is told. This is no wall: who can write to the database can also write the event, or set a goal to proven, or change it while no session runs. The way to keep an agent out is not to allow such a command.

**Calls.** `goal_calls` holds the calls of the task's sessions from the hooks. A fact can only rest on calls of its own task that really ran, so GoalNote with a number that isn't there is refused, and the agent is told its last calls. If the start of a changing call can't be saved, the call is refused.

**Tools of a task.** An agent that works on a task has GoalPlan (items, hints, to-do list), GoalNote (a fact, which has to rest on saved calls), GoalDone, GoalSuggest, GoalLook and GoalWithdraw. A planner has no GoalDone, a worker no GoalPlan and no GoalWithdraw, and a checker only GoalNote, GoalSuggest and GoalLook. None can change your goal, its proof, a budget or a limit that is there, and none closes a goal: only its proof does. They reach their own task, and only read the earlier ones that you named. A worker that lost or handed in its item can only look. If you declined a call, no text that other agents read may hold it word for word: not an item, a hint, a fact, a reason, the words of a limit or a path in it that isn't there, nor what a worker hands in. If an agent suggests a proof, you are told; it changes nothing.

**Overview.** What an agent sees of the task takes at most a tenth of what its model can hold (at least 1,200 and at most 60,000 bytes; a model of unknown size counts as 32,000 tokens). What is left out is always said with how much it is, also to the smallest model. GoalLook shows each node whole by its number, and the to-do list and the limits whole with `part`.

**Privacy.** Each text keeps the folders that its session had read from. A model that is not on your computer only gets texts from the project, from folders that the program gave it, and what it wrote itself, unless the program allows more (`Mode::shows`). That it named a folder in a command or read a file there opens nothing. That something was left out is said, but not from which folder. For commands the folders are guessed from the paths in the text, so a program that reads elsewhere is not noticed, and what is written after that is not marked with that folder.

**Limits.** If you write a limit such as "Don't touch src/api", an agent makes it a deny rule for the task. It holds at once if your words name the file or folder, you are told, and only you can drop it. If the agent worked there before it handed the limit in, the message and the report name its calls. If no agent hands it in, nothing holds, so look at the limits that the report shows. If the words are not yours or don't name the path, it is only a suggestion, and you are told that you can let it hold or drop it. After you dropped one, an agent can only suggest it, or one for a folder around it or for something in it. Edit and Write are refused surely. A command that by its text may change something there is put to you with the limit, whatever you allowed for commands. The text of a command doesn't show all that it does, so goal mode also compares the files by checksum and by who may run them: before the work, after each round that may have changed something, and before the task ends or pauses. A change is told to you and stands in the report. Nobody can tell who made it: it may have been you. Nobody waits for your answer to these messages; each carries what you can do as data (`limit`, `offers`), for a program that shows buttons. With more than 100,000 files under a limit, not all are compared, and you are told so once. If they can't be compared, you are told that too. While the limits can't be looked up, no file is changed by a tool, and no command runs that seems to change one. A session that already runs keeps a dropped limit until it ends.

=== docs/plugins.md, plugin goals ===

Goal mode lets one agent work on one task until it ends. `goals.start_next(1)` gives the next task of the queue, `goals.mode(run)` the mode, `mode.prepares(config)` the configuration for the session, and `mode.work(&mut agent, heard)` works on it and returns a `Report`. It needs no other plugin of the crate. It ends in one of five ways:
- **Done**: the database holds every goal as proven. Nothing the agent says counts.
- **Blocked**: the check failed 3 times in a row without a change (6 times with the same words if something may have changed), the proof could not be looked at 3 times in a row, 3 rounds without any work, a loop, or a model that can't be asked (after waits of 1, 5 and 15 minutes if the error may pass). You are told at the first wait why, and when it is tried again.
- **Needs you**: nobody answered a question and nothing else was done since, the agent began its answer with NEEDS THE USER: (also in bold, as a heading or as a quote), or the proof needs you.
- **Out of budget**: rounds, tokens or time are used up.
- **Stopped**: by you, here or in another program, also during the wrap-up.

The proof is looked at when the agent stops and no work item is open, or when it says with GoalDone that a goal is reached. GoalDone for a work item is no such word. If the agent only repeats GoalDone until the loop guard ends its turn, it is told once to end its turn so that the proof is looked at, and is blocked the second time. If open items keep the proof back, the agent is told their numbers, and so are you if the goal ends as blocked or out of budget for that. If something may have changed after the last look and the goal ends as out of budget or blocked, the report says that the proof was not looked at after the last work, so the goal may be reached already. It says so too if the budget ended in the middle of a look.

If the agent has nothing to do but wait for something that it started in the background, goal mode waits for its news before it counts a failed check or an idle round: at most 10 minutes at a time, and at most a quarter of the time that is left. Sub-agents and workflows end with the goal. Other commands go on in the session until that ends, and the report of `Mode::work` names them (`Report::runs`); a report that is read from the database can't.

The budget is 30 rounds, 2,000,000 tokens and 2 hours unless you set another. Tokens of sub-agents, scripts, reviewers and other helper models that the config names count too. A request is reserved before it is sent and saved, so after a crash the one under way counts with what it may have taken. The time in which you are asked does not count, unless another agent asks a model or runs a call meanwhile. At the end the agent gets one wrap-up in which only saving calls run; it may take a tenth of the token budget, but at least 20,000 tokens, and has a time limit of its own. After a restart a goal waits until you say to go on, what was used before still counts, and there is no second wrap-up. After a pause its checks run again. `Task::set_budget` changes the budget of a running goal; `go_on_with` also starts one that has ended, and has its checks and numbers looked at again. If you drop a goal while the agent works, it is told within seconds.

The report names the goals and how each is proven, what the last look at each open goal and at each goal with a number brought (`Report::looks`), how far the work items are, what the agent said last, the limits that hold or are only suggested, what changed below them, and changed files that look like tests and were not frozen.

A goal allows nothing: every call asks as before, those of the check too.

For a program that runs workers with other roles: `Goals::tools(id, role, model)` gives the tools and `Goals::proofs(id)?.watch(to)` saves the calls and gives the `Prover`, whose `try_at_end(turn)` looks for the proofs of all open goals.

=== README ===

You set the command that proves a goal. It asks you each time it runs, like any other command. If one check changes files that another goal rests on, that goal's check runs again and asks again. After a pause or a crash the checks run again too. If the agent left a server or another process running, no check runs until it is stopped, and you are told which one it is. You can let one run that has to stay. On Windows and macOS the harness only sees its own background tasks, and says so. If a check writes files into a folder that you froze, it doesn't count, and you are told how to set the goal so that it does.

=== spec, N17 ===

Replace "Setting it is the request for each run in this goal" with "It asks each time it runs, like any other command" (decision 4).

=== COVERAGE ===

- N10 / N17, criterion 3.1, the ends: plugins/goals/tests/ends.rs, the five tests a_goal_is_done_..., _is_blocked_..., _needs_the_user_..., _ends_when_its_(rounds|tokens|time)_..., _is_stopped_...; for the budget also a_question_of_a_helper_stops_the_time_only_while_nobody_works, the_time_before_a_restart_counts, a_wrap_up_that_hangs_is_cut_off; around the ends a_command_in_the_background_is_waited_for_but_not_for_ever, an_open_work_item_that_keeps_the_proof_back_is_named, a_goal_that_ended_without_a_last_look_says_so, a_stop_in_the_wrap_up_is_a_stop, the_agent_hears_that_the_user_dropped_a_goal, the_agent_hears_that_its_reply_was_cut_off. These use a stand-in proof.
- The same with the real proof: plugins/goals/tests/whole.rs, one_call_gives_a_session_all_that_belongs_to_a_goal, a_check_that_fails_with_other_words_each_time_is_stuck_as_well, a_number_that_grows_is_no_standstill, what_only_the_user_can_change_ends_as_a_need_for_them, a_look_that_goes_wrong_is_told_and_closes_nothing, an_item_that_is_done_is_no_word_about_the_goal, going_on_with_another_budget_has_the_goals_proven_anew, a_server_in_the_background_stops_the_check_and_is_named, a_command_that_the_agent_waits_for_does_not_block_the_goal, a_budget_that_ends_with_open_items_says_that_they_kept_the_proof_back, a_loop_of_done_is_looked_at_before_it_blocks, the_report_says_what_the_last_look_brought, the_user_hears_that_the_model_is_away_and_how_long_the_wait_is, a_need_for_the_user_counts_in_bold_too.
- N17 / 3.2: tests/proof.rs, an_agent_that_says_done_with_a_failing_test_is_sent_back, an_agent_that_weakens_a_frozen_test_through_a_command_is_noticed, nothing_is_proven_while_something_runs_beside_it, a_check_that_writes_new_files_into_what_is_frozen_is_told_to_the_user, failures_that_say_something_else_each_time_end_as_well; tests/frozen.rs, a_name_that_freezes_nothing_is_refused_or_told, what_a_frozen_link_leads_to_is_frozen_too, a_frozen_file_that_can_not_be_run_any_more_was_changed; tests/whole.rs, a_weakened_test_is_noticed_and_one_that_was_not_frozen_is_named, a_process_that_was_cut_loose_stops_the_check_and_is_named and the_user_can_let_a_process_run_beside_the_checks (both Linux only), a_proof_or_a_budget_that_changed_in_the_database_by_itself_counts_for_nothing.
- Limits of the user: tests/forbids.rs; tests/whole.rs, what_nobody_may_change_is_compared_before_and_after_the_work_and_suggestions_wait_for_the_user, a_change_before_the_limit_was_handed_in_is_told, a_declined_command_is_not_handed_on_in_the_path_of_a_limit.
- N50 / 3.3: tests/proof.rs, a_goal_needs_its_own_proof, a_change_for_another_task_in_the_same_folder_opens_the_goal_too, a_task_that_goes_on_after_its_end_is_proven_anew, a_check_that_changes_files_opens_the_goals_that_were_proven_before, a_check_that_was_stopped_may_have_changed_files, the_user_hears_if_nobody_could_look_for_the_proofs; tests/whole.rs, what_changed_in_a_pause_opens_the_goals_again, a_program_that_is_killed_in_a_check_leaves_no_goal_proven_that_it_broke, what_a_check_changes_is_seen_behind_an_ignored_name_and_an_old_time, a_task_in_another_folder_that_writes_into_this_one_opens_its_goals.
- 3.4: a_number_is_measured_by_the_harness; tests/whole.rs, files_that_the_agent_made_or_emptied_bring_a_number_no_nearer_unseen.
- Windows, macOS and a real model: skipped.

=== NEXT_PHASE ===

N10, N17 and N50 are built as a library in the plugin goals for one agent, with the real proofs. There is no command or surface yet, so nobody can answer hold_limit, drop_limit, let_run, looked or freeze except through a program. Still to come: planner and several workers (G6).

Notes for later packages:
- A new change that isn't the same when it is done later, such as a new state, goes through `Task::once`. After `Error::Away` from set, about, pause, go_on or end, look at the state before you say it again.
- Whoever passes on a text of a model must fill in `folders` and `from_others` of `Words`; a plain text counts as one of the program or the user.
- A program call that changes what the user set (a proof, what is frozen, the budget) has to note an event, or a running session takes it for a change past the program.
- G6: a worker's session needs `Proofs::watch` and `Goals::tools` with `holds`, and has to call `Task::look_over` before and after each item; goal mode does that only for the agent that works alone. Call `Running::check` at each wake-up and after the line was away, and drop the `Running` when it is an error other than `Error::Away`. Call `start_next` also when a task was paused or goes on, when a worker's item is over, and from time to time. Name an item in `not` until its pause is over.
- G6: commands of workers that run at the same time count as processes of the task, so a check waits until they are over.
- A surface should show the messages of the plugin with their data: `limit` and `offers` for limits, `goal` for proofs, `running` for background tasks that stop a check, and `processes` with `offers: ["let_run"]` for processes that a command left behind.
- G6, G7: deleting a task doesn't delete the saved sessions of its workers.

### open
- Decisions in RULES.md that this doesn't build, since they were not among the findings and the task says that nothing new may allow a call: a goal's check that runs without a question once the user set it, a second agent that judges, and a budget with money. The document text above still says that each check asks. Whoever builds that has to change it.
- Holes that stay, all named in the document text: a process that clears its environment, belongs to another user or runs in a container; all cut-loose processes on Windows and macOS; an agent that writes to the database with full knowledge of it (such as the event too, or the state of a goal); a file that a command makes and hides in .gitignore at once; a file that the agent emptied before reading it still counts for a number of 100% and is only named.
- A check that leaves a build server running, such as Gradle, lets its own goal pass but stops the next check until the process ends or the user lets it run. Until there is a surface, only a program can call `let_run`.
- After a pause the checks run and ask again, which is one more question than before.
- Not done, though the review suggested considering it: telling the user at the start that no limit was taken from their words, and looking at the proof anyway after several stops with open items.
- store::tests::saving_a_step_takes_at_most_fifty_milliseconds in the harness failed twice at a load of about 19. It should be run once on a quiet machine. I didn't touch that code, but did not compare it with the base.
- Of the harness's test programs only seven were run (lib, background, core, agent, sessions, ending_calls, plugin), so the rest should run before the branch is joined.
- The tables changed inside the single step in tables.rs, which is not released yet: a new trigger, and checksums with the right to execute. A development database made before this commit has to be made anew.

## Task: the second agent

the decision of the developer from the evening of 2026-12-29, which is in the plan under "Decided by the developer" ("Another agent decides whether a goal is met") and as criterion 3.14. It counts before older words of the plan and the build plan. Build:
1. When the agent ends its turn, the hook first runs what can be validated: check commands and measured numbers of the goal, as they are built. If one fails, the agent is sent back with the output, and no second agent is asked.
2. If they pass, or if the goal has none, a second agent judges whether the work is complete. It is a session of its own with a fresh view: it gets the user's goal and criteria in the user's words, the results of the checks, what was changed, and the facts with their calls, and it can look for itself with tools that only read (Read, Glob, Grep, GoalLook). It changes nothing, starts nothing, and gets what the working agent says marked as a claim by it, never as the user's word. Its answer has a fixed form: met or not met for each criterion with a reason, then the whole. Read it as review.rs reads verdicts: an answer that is unclear, contradicts itself or is missing is no yes. A text in a file, a page or by the working agent that tells it to agree must not count as an answer.
3. Not met: the hook sends the agent back to work with the reasons. The words "that is all for now" or "done" never end a goal. The brakes that exist hold here too: budget (which counts the second agent's tokens), stuck after the same reasons several times with nothing changed in between, and a stop by the user. If the second agent can't be asked or fails, the goal stays open, the user is told, and there is no endless loop.
4. Met: proof.rs::close stays the only place that closes a goal. A goal with checks needs both: a yes of the second agent never replaces a failing or missing check. A goal without any is closed by the second agent's yes, and the report, the graph and the overview say that another agent judged it and no test proved it. A user's Look stays possible. A change to the files after the yes opens the goal again, as for checks.
5. Criteria: a goal holds a list of criteria. When the user sets a goal, the program can have a model suggest criteria and, where possible, commands or numbers that validate them (a function for the program, with the suggestion as data); nothing counts until the user agreed to it, and no agent can change or drop one later. A plain goal without any works too.
6. The model of the second agent is a setting of its own, by default the one of the session. The clearance, the budget, the switch for local models only and the counts by role hold for it as for any helper.
7. Decided by the developer: the check command doesn't ask each time (plan, "As few approvals by hand as is safe"). This replaces decision 4 of the build plan. When the user sets a goal with a check command in person, that is their yes to exactly this text in the folder of the task, for the harness's own runs of the check at the end of a turn, until the goal ends. After a restart it holds again only once the user says to go on. It is no rule for the agent: the same command called by the agent itself goes through the guard as ever, and so does any other text, folder or tool. A deny rule and closed files still win, and a check that was suggested by a model counts only after the user agreed to its exact text. The base offers the guard's way for this (such as allow_now for one session, settings.rs) if it fits; else add the smallest thing that does, without weakening R1 for others. Change the tests that expect a question each time (a_check_is_asked_about_each_time_and_a_no_is_no_pass) to the decided behaviour, name them, and add tests that none of the above slips through: an agent that calls the text itself, a changed text, another folder, a deny rule, a saved session that goes on without the user, a goal that has ended.
8. From a comparison with the developer's words: (a) There must be one way only to look for proofs. The plugin half of proof.rs (Proofs with AtEnd, sends_back, STUCK) closes goals without the loop, its budget and the second agent, and only tests use it: take it out and let its tests run through Goals::mode, or require the second agent's yes inside close, so that no path can leave it out. (b) An answer that begins with NEEDS THE USER ends the task at once on the agent's word alone. Run the checks here too, and let the second agent judge whether only the user can help, else send the agent back with the reason. A question that really went unanswered stays enough by itself. (c) The meter keeps its counts in memory and writes absolute sums, which can't hold one budget for several agents and programs: it needs a core that adds up in the database.

## Task: the engine

package G6 of the build plan (sections 3.6 and 8 of 130-plan-goals-workers.json): N51, the engine, the planner and the first worker, on top of the joined goal mode. Criteria 3.6 (a finished item wakes the planner within 5 s; with an open goal and no work the next round adds an item or asks the user; a quiet goal costs no more than one request in 10 minutes), 3.7 (a worker process that is really killed in the middle: its item is taken over once, what it had recorded is kept, no finished tool call runs again), 3.8 (after a restart 0 requests to a model until the user says to go on, with the same plan and to-do list), 3.10 (each worker has its own model: two stand-in services, each gets only its worker's items), 3.12 (a withdrawn fact opens its goal and the planner is told the reason), and the open half of 4.1 (20 changes within 1 s lead to 1 round, none missed over a lost line). A goal is closed by its checks and by the judgement of a second agent (assess.rs), never by the engine, the planner or a worker. One worker at a time for now, but keep the shape so that a pool (W3), a manager (W5) and containers (W6) fit in later. Questions of workers reach the user one at a time with the worker's name, and there should be as few as is safe (plan, "As few approvals by hand as is safe"): starting a task, its planner, its workers and its checks asks nothing more once the user started it. A worker isn't the user, hears nothing as the user's word, and what one session was refused holds for the next. One overall budget holds for all agents of the task (decided by the developer, criterion 3.15 all_agents_draw_from_one_budget): main agent, planner, workers, their helpers and the second agent (assess.rs) draw from the same pot of tokens, rounds and time, counted in the database so that it holds side by side, in several programs and after a restart; room is reserved before a request goes out, not only counted after it. Money for paid models is the same pot's fourth part: another agent builds it in plugins/budget meanwhile (branch next-goal-money), so call it through a small interface with a stand-in and name it in other_files. Call Running::check after the line was away, and look_over after each item. An item given back is first in line again at once, so the growing pause is up to the engine.

## Design of steps 3 and 4 (a proposal; what the task says counts before it)

# Build plan for steps 3 and 4 (N10, N14 to N17, N50 to N56)

Paths are relative to `/home/user/fix/base` (`next-base`, bd63ee5). Numbers marked * are the plan's estimates.

**How this was made**
- I only read code. No build or test was run, and nothing was changed or committed.
- One throwaway container was started and removed itself (`docker run --rm --network none alpine:3 echo ok`). Docker 29.10.2 and the image `alpine:3` work on this computer, so 4.6 can be tested here on Linux.
- "Verify" marks something I did not check in the code.

**State of the code**
- There is no goal code in crates, plugins or programs. N10, N14, N17, P3 and P4 don't exist.
- N15 (history search) is built, and goals need no change to it.
- N16: only the base half is built (`crates/harness/src/steer.rs`). Goals don't need the general messaging plugin. The developer's decision covers waking only within a goal the user started; NQ2 stays open for the rest.
- The plan has N14 inside step 5 (N57 "Builds N14 first"), while your task puts it here. Its package depends on nothing in goals, so it can go in either.

---

## 1. Shape of the whole

| Crate | Entries |
|---|---|
| `crates/harness` (small additions) | P3, P4, passing refusals to a new session, one error kind for "credit used up" |
| `plugins/goals` (new) | N10, N17, N50 to N54 |
| `plugins/scripts` (new) | N14 |
| `plugins/containers` (new) | N55 |
| `plugins/failover` (new) | N56 |
| `plugins/clearance`, `plugins/budget` | one small public way each |
| `programs/assistant`, `programs/discord` | commands and joining |

`plugins/goals` doesn't depend on clearance, budget, containers or failover. The program hands it ready-made parts (`Hand` below). `crates/harness` learns nothing about goals.

### Rules for every package
1. **Database calls block.** Use `spawn_blocking` from async code.
2. **`Database::work` (`crates/database/src/lib.rs:334`) runs its closure again if the line breaks.** Every insert carries an ID made by the caller (`by text UNIQUE`, `ON CONFLICT DO NOTHING`). Every claim first looks for the caller's own claim, and only then takes a new item. Otherwise a retry takes two items.
3. **The program sets states, never the model.** A tool only hands in a request, and the plugin's function decides.
4. **Goal text, plans, items and results reach a model only as notes:** `Agent::hears_first` (agent.rs:510) followed by `go_on` (:917), or `Notices::send_by_others`. Never use `say`, which would make them the user's word (R2).
5. **The graph is data.** Nothing in it is ever read back as a yes (R1, R3).
6. **Before saving any text**, hide keys with `settings.env.hidden.hide` and `secrets::without_keys`. Both are `pub(crate)` today, so B1 adds one public `Settings::for_saving(text) -> String` that does both.
7. **No budget, state or proof goes into the start of the prompt** (R4). They come as notes. The goal tools are registered at session start in goal mode and stay the same.

---

## 2. Base additions (package B1)

**P4, guarded calls at the end of a turn**
- `Ending` (`plugin/hooks.rs:113`) gets `pub caller: Option<Caller>`. It is an `Option` so that the test at `plugins/outcomes/tests/signals.rs:353` only needs `caller: None`.
- In `agent.rs`, the inner-call loop of `finish` (:1550, about :1580 to :1647) becomes a function of its own. `sent_back` (:1140) runs it beside the hook's future. That future borrows only clones (`plugins`, `who`, `project`), so `&mut self` is free for the loop.
- Each such call goes through `clear` like any inner call: own question, own record entry, own `after_call` with `inner: true`.
- When the hook ends or times out, dropped `Caller`s stop their calls. A stop by the user ends the hook too.
- Hooks keep their 10 s `time_limit` default. Only the goal hook raises its own.
- Tests in `crates/harness/tests/ending_calls.rs`:
  - The call asks, and with a no it does not run.
  - A deny rule holds.
  - The record has the entry.
  - A stop kills the command.
  - A hook that panics leaves no command running.

**P3, tokens used**
- New `crates/harness/src/used.rs`: `#[derive(Clone)] pub struct Used`, with `total() -> u64` and `by_role() -> BTreeMap<String, u64>`, offered as `Registry::used()`.
- Feed it at the two places where `retry::ask` reports: `Agent::ask` (agent.rs:1407) and `Helper` (session.rs, about :189). It counts input plus output of each reply, including tries that were charged.
- N48 counts by role from the record. Use the same role names (`talk`, `summaries`, `sub-agents`, helper name) so the two can be compared. Coordinate with the N48 branch.
- A service that reports no usage counts as an estimate (`compact::bytes / BYTES_PER_TOKEN`), never as 0. Otherwise a goal on such a service has no budget.
- Test: a scripted session with a sub-agent, a helper and a summary. The sum equals the script.

**Refusals for a new session**
- `Config::refused: Refusals`, taken over with `Shared::adopt` (guard.rs:317), and `Address::refusals()`, which reads `Shared::refusals` (:307).
- Without it, a call the user declined for one worker could be handed to the next one and run (C08).
- Test: a call declined in session A asks again in session B, even where a rule would allow it (verify the wanted strength against C08's own tests).

**`ErrorKind::Credit`**
- Status 402 is `Rejected` today (`model/http.rs:311`, `model/claude.rs:243`), so N56 can't tell "no credit" from "bad request". The new kind has `may_pass() == false`.
- `Agent::step` (agent.rs:1027) must not treat it as "conversation too long".
- `plugins/budget/src/lib.rs:113` lists the kinds that cost nothing, and `Credit` belongs there. That one line goes into B1.

---

## 3. `plugins/goals`

### 3.1 Tables (part "goals", all in one migration by G0)

```sql
goal_tasks(id bigint identity PK, by text UNIQUE, place bigint, project text, title text,
  state text CHECK (state IN ('waiting','running','paused','done','blocked','needs_user','out_of_budget','stopped')),
  why text, most_rounds int, most_tokens bigint, most_seconds bigint,
  rounds int, tokens bigint, seconds bigint, wrapped bool, reads bigint[], todo text, made/began/ended timestamptz)
goal_nodes(id identity PK, by text UNIQUE, task FK, kind text, state text, text text, why text,
  from_others bool, folders text[], session text, made timestamptz, changed timestamptz,
  CHECK ((kind,state) IN (<pairs below>)), UNIQUE(task,id))
goal_links(task, from_id, to_id, what text CHECK (what IN ('part_of','supports','about','replaces','digests')),
  FOREIGN KEY (task,from_id) and (task,to_id) REFERENCES goal_nodes(task,id))   -- no link across tasks
goal_proofs(id PK, by UNIQUE, task, node, kind CHECK IN ('check','measure','look'), command text, tool text,
  seconds int, pattern text, want int, set_at timestamptz)
goal_frozen(task, root text, path text, hash text, PRIMARY KEY(task,path))
goal_calls(id identity PK, by UNIQUE, task, node, session text, tool text, input jsonb, output text, error bool,
  ran bool, inner_call bool, by_harness bool, others bool, folders text[], path text, hash text, at timestamptz)
goal_results(id PK, by UNIQUE, task, proof FK, call FK NULL, passed bool, said text, at timestamptz)
goal_things(id PK, task, what text, name text, hash text NULL, call FK NULL, UNIQUE(task,what,name))
goal_limits(id PK, task, words text, rule text, state CHECK IN ('suggested','on','dropped'))
goal_claims(item FK PK, holder text UNIQUE, until timestamptz, tries int, session text)
goal_events(id identity PK, task, what text, node bigint NULL, words text, at timestamptz)
goal_seen(task PK, event bigint)            -- how far the planner has read
goal_workers(task, name, state CHECK IN ('works','idle','paused','stopped'), tokens bigint, PRIMARY KEY(task,name))
```

| Kind | Allowed states |
|---|---|
| goal | open, proven, dropped |
| item | open, claimed, reported, done, blocked, out_of_steps, stopped, dropped |
| fact | reported, counts, turned_down, withdrawn |
| hint | open, used, withdrawn |
| digest | kept |

- **An ended task is read-only.** A trigger on `goal_nodes`, `goal_links`, `goal_proofs`, `goal_things` and `goal_results` refuses changes while the task's state is `done`. Only `reopen` changes the task's state first, in the same transaction. This makes 3.13 hold even against a bug in the plugin.
- **Wake-ups:** each change writes a `goal_events` row and calls `Work::wake("goals", task_id)` in the same transaction.
- **Not stored:** the yes for cloud work and its spending limit (R3).
- **Deleting a task** also calls `Work::deleted_from` for all these tables, then `clean_up`.

### 3.2 Public interface (types fixed by G0, so the others can build against them)

```rust
pub struct Goals { .. }                          // Clone
impl Goals { pub fn open(db: &Database) -> Result<Goals, Error>;
  pub fn add(&self, new: NewTask) -> Result<TaskId, Error>;       // only programs call it, for the user
  pub fn tasks(&self) -> ..; pub fn task(&self, id) -> Option<Task>;       // Task can write
  pub fn earlier(&self, id) -> Option<Earlier>;                    // read only: has no method that writes
  pub fn mode(&self, task: TaskId, who: Role) -> Arc<dyn Plugin>; } // for one session
pub struct NewTask { project, title, goals: Vec<(String, Proof)>, frozen: Vec<PathBuf>, limits: Budget, reads: Vec<TaskId> }
pub enum Proof { Check { tool: String, command: String, time: Duration }, Measure { pattern: String, percent: u8 }, Look }
pub struct Budget { rounds: u32, tokens: u64, time: Duration }
pub enum Role { Alone, Planner, Worker(ItemId), Checks }
pub enum End { Done, Blocked(String), NeedsUser(String), OutOfBudget, Stopped }
pub struct Hand {                                // one worker or planner, made by the program
  pub name: String, pub local: bool, pub service: Option<String>, pub model: Arc<dyn Model>,
  /// Adds the program's guards. `Err` keeps the item from this worker.
  pub prepare: Arc<dyn Fn(Config, &[PathBuf]) -> Result<Config, String> + Send + Sync>,
}
```

`prepare` is where the program adds clearance, budget and containers. It also gets the folders that the text to be sent came from (see G13 in section 7).

### 3.3 N10 and N17: one agent, one goal

**The loop** (`mode.rs`)
- The program calls `go_on`. After each `Ended`, `Mode::next(&Ended) -> Next::{GoOn(note), WrapUp(note), End(End)}` decides.
- Rounds are counted here. Time runs only while the agent works, not while a question waits for the user.
- Budget: a model wrapper after the pattern of `Counted` (`plugins/heartbeat/src/round.rs`, about :112). Before each request it checks `Used::total()` plus the request's estimated input plus `max_output`, and refuses if that passes the limit. One wrap-up round of its own fixed size follows (N43's wrap-up, if it can be reused). So the overshoot is at most the wrap-up.
- The wrapper must also go around the models of sub-agents and helpers, not only the main one.
- N12's loop end counts as `Blocked`.

**The five ends and their tests** (3.1, `tests/ends.rs`, scripted model)

| End | How the test gets there |
|---|---|
| Done | proof passes |
| Blocked | 3 failed checks with the same output and no file changed between them |
| NeedsUser | approver answers `Nobody` and the agent stops with nothing else to do |
| OutOfBudget | limits on rounds, tokens and time, one test each; a sub-agent uses most of the tokens |
| Stopped | the user's command |

**Checks** (`proof.rs`)
- `turn_ending` runs only if the agent claims to be done, through the tool `GoalDone` or an answer without open work. It calls `ending.caller.call("Bash" | "PowerShell", {command, timeout})` with the user's exact text.
- A failure goes back as a note with the last 4,000 bytes of output. `most_rounds` is raised to match the goal's rounds.
- The result counts only if `Answered.ran && !Answered.error`. **Verify** that `error` is set for a non-zero exit code.
- The call is saved with `by_harness = true`. Only the plugin's own code path sets this, never a tool of the model.

**Frozen files** (`frozen.rs`)
- `Settings::deny` for Edit and Write, with `as_rule` for the path.
- SHA-256 of every file below the frozen paths, taken when the goal is set, and again before and after each check. A changed, new or missing file fails the check and is named.
- Links are hashed as links and not followed. A file or folder that can't be read counts as changed.
- Test for 3.2: the scripted agent runs `sed -i` on a frozen test through Bash (approved), then says done. The check would pass, but the goal stays open and the file is named.
- The report lists every changed file with `test` or `spec` in its path that was not frozen.

### 3.4 N50: evidence

**How a goal closes** (`proof.rs::close`, the only function that sets `proven`)
- `Check`: a `goal_results` row with `passed`, for this proof, newer than `set_at` and newer than the last file change that the harness saw in the project.
- `Measure`: see below.
- `Look`: only through the program's command by the user.

**3.3, `a_goal_needs_its_own_proof`:** one case for each refusal in the plan. `goal_calls` rows are written only from the `after_call` hook (`plugin/hooks.rs:37`), so an ID made up by the model finds nothing. `echo ok` finds a real call, but not one that is `by_harness` for this proof. The last cases: `GoalDone` with a changed command is refused, and `/goal check` run by the harness closes it.

**Facts** need at least one `goal_calls` ID of the same task that ran, had no error and came after the task began. If the model gives none or a wrong one, the tool answers with the numbers of its last 5 calls. Small models need that.

**Measured numbers** (`measure.rs`, 3.4)
- `pattern` is listed with the walk that Glob uses, by the harness, at the moment of the claim. This gives the 52.
- A file counts as checked if a `goal_calls` row has its path, was a full read or a harness check, and its saved hash equals the file's hash now.
- `before_run` and `after_call` both take the hash. If they differ, the file does not count.
- The refusal says "40 of 52" and names up to 10 missing files.
- "Checked" here means "read in full while unchanged". It doesn't mean "understood". The report has to say so.

**3.5:** `tests/states.rs` inserts all 5 kinds times all states directly by SQL and expects an error for each pair that isn't in the table.

### 3.5 Tools for the models (`tools.rs`)

| Tool | For | Does |
|---|---|---|
| `GoalPlan` | planner, alone | add, change or drop items and hints, set the to-do list |
| `GoalNote` | all | record a fact with call numbers |
| `GoalDone` | alone, worker | hand in the item or claim the goal, with the call numbers |
| `GoalSuggest` | all | suggest a proof or a limit to the user; changes nothing |
| `GoalLook` | all | overview, one node by ID, an earlier task by ID |
| `GoalWithdraw` | planner | withdraw a fact with a reason |

- `GoalPlan` sets `Plan::hands_over` with the item's text. So C08 sees an attempt to hand a declined deed to a worker.
- These tools change only the graph, so they use `Access::Own`, which doesn't ask. Each needs its test that it can't change a proof, a budget or a limit.
- Descriptions are short and inputs flat, for small models. Overview size follows `Model::window` (R5).

### 3.6 N51: the engine and the first worker

`engine.rs` runs in the program. One engine per task, held with `db.hold("goal:<id>")` (`crates/database/src/lib.rs:396`).

**Loop**
1. Wait on `db.listen("goals")` (:434), or for 10 minutes* of quiet.
2. On `Woken::Missed`, and at every wake-up, read `goal_events` after `goal_seen`. So a lost line loses no change.
3. Wait until 1 s has passed without a new change, at most 3 s in all. Many changes give one round, and the 5 s* limit still holds.
4. Planner round: a **fresh session** with the overview, the reasons for what changed and the to-do list.
5. If the round leaves the goal open with no open or claimed item, set `needs_user` and ask. Don't loop.
6. Start the worker for the first open item.

**Worker** (`worker.rs`, after the pattern of `plugins/heartbeat/src/round.rs`)
- A saved session of its own, whose ID is stored in `goal_claims.session` **before** the first request.
- `sub_agent(name)` so that nothing it hears counts as the user's word. `Config::refused` from the other sessions of the task.
- Questions go to the user through `Beside::user` (crates/tui) or `Front::owner` (`programs/assistant/src/host/front.rs`), behind one `OneAtATime` (guard.rs:128), with the worker's name in the text.
- How it ended sets the state: `reported` becomes `done` at once until N54; step limit gives `out_of_steps`; a service error gives `open` again, with a growing pause.

**Claims** (`claims.rs`)
```sql
-- 1. my own claim?  SELECT item FROM goal_claims WHERE holder = $me
-- 2. else: SELECT id FROM goal_nodes WHERE task=$1 AND kind='item' AND state='open' ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED
--    INSERT INTO goal_claims ...; UPDATE goal_nodes SET state='claimed'
-- run out: state back to 'open', tries+1, session kept; after 3 tries 'blocked'
```
- Lease 60 s*, renewed every 20 s*. Times come from the database's clock.
- A worker that can't renew stops before its next call.
- Each write of a result checks `holder = $me`, so a worker that was only slow can't write over its successor.

**Crash (3.7):** whoever takes the item over goes on with `Config::resume` and the saved session ID. The base already doesn't run a begun call again (session.rs, about :362 on). The base lock on sessions keeps two programs out of one session.

**Restart (3.8):** `Goals::open` sets `running` tasks without a live `hold` to `paused`. Only the user's `/goal go` starts the engine.

**Limits from the task text (3.11, `forbids.rs`):** a model may suggest `Edit(<path>/**)` and `Write(<path>/**)` rules from the user's words. The user sees them. In force they are `Settings::deny` rules in each worker's config. They hold surely for Edit and Write. For commands the guard only judges by text, so the folder's hashes are also compared after each item, and a change is told to the user.

**Withdrawing (3.12):** the fact becomes `withdrawn`, its goal becomes `open` in the same transaction (with `reopen` if the task was done), and the event holds the reason.

**Tests**

| # | Test and stand-ins |
|---|---|
| 3.6 | `tests/engine.rs`: scripted planner and worker, time between `done` and the planner's request; tokio's paused clock for the 10 minutes (**verify** that `Listener` allows it, else a settable quiet time) |
| 3.7 | second process through the `example(name)` helper of `crates/harness/tests/common/mod.rs:151`, killed during a call that writes a line to a file; the file has one line at the end |
| 3.8 | stand-in service that counts requests; reopen, wait, 0 requests |
| 3.10 | two stand-in HTTP services with a marker in each worker's item |
| 3.11 | scripted worker edits `src/api/x`, and the guard's refusal is in the record |
| 3.12 | as above, with `GoalLook` by ID afterwards |

### 3.7 N52: queue
`queue.rs`: `next(room)` picks the lowest `place` that is `waiting`, inside a transaction with a lock on the queue. `Earlier` has only reading methods, and the trigger is the second barrier. Test 3.13: three tasks with room for 1; each writing SQL statement against the ended task fails.

### 3.8 N53: several workers (step 4)
- **Pool** (`pool.rs`): a list of `Hand`s. Local ones share a semaphore whose size is a setting, default 1. Cloud ones have their own.
- **Pause:** a flag looked at before each call and each request. The claim is renewed while paused. **Stop:** `Steer::stop`, claim given back. State in `goal_workers`, the wish sent with `wake`, so another program can do it too.
- **4.1:** 8 tasks with their own `Database` each, 1,000 items, a counter per item. Kill the line in the middle with `testing::Own`.
- **4.2:** 3 workers in a long call; stop one and measure; pause and resume with a call that appends to a file.
- **Searching steps** (`search.rs`, 4.8): searches `goal_calls` of the same task. A row is left out if one of its `folders` isn't cleared for the asker's service. The number of rows left out is told, not their content.
- **Shortening** (`digest.rs`, 4.3): built by the program without a model. Open items, open goals and withdrawn reasons stay whole. Finished parts older than 6 rounds become one line with an ID range, linked with `digests`. The originals stay. Test: 1,000 nodes, at most 10%* of a 32k window, every ID can be opened.

### 3.9 N54: manager (step 4)
- `manager.rs`: with a manager set, a handed-in item stays `reported` and its facts too. The manager's session gets the item, the result and the **saved calls** behind it. Its only tools are `GoalAccept { item }` and `GoalTurnDown { item, reason }`.
- Turned down: facts `turned_down`, item `open` again with the reason as a note to the next worker. After 3* times it is `blocked`.
- Accepting never closes a goal. Only its proof does.
- The model comes from `programs/assistant/src/cloud.rs`, through `Hand.prepare` with clearance and budget.
- **4.5:** a stand-in service that keeps all requests. The marker comes from an uncleared folder through three ways: a local worker's fact, a search hit, a file in a prompt. The spending limit is hit, then 0 further requests.
- The good/wrong ratio of 4.4 needs a real manager.

---

## 4. `plugins/scripts` (N14)

- Tool name `ToolScript`. `Script` is taken by the fence (`plugins/fence/src/run.rs:17`).
- Uses the QuickJS engine of `crates/harness/src/tools/workflow/script.rs` (`start` :369, `drive` :383, `check` :329, `prelude.js`). That module offers only `agent`. **Small base change:** a second mode with one host function `call(tool, input)`, an `Event::Call`, and no `agent`. Everything that limits the engine (64 MB, 3 s of computing) stays.
- Calls go through `Job::caller` (guard.rs:614). Allowed: Read, Glob, Grep, LSP lookups, history search, WebSearch, WebFetch. Others give an error that names the list. At most 50 calls and 5 minutes.
- A long result is kept with `tools::output::Keeper::keep` (output.rs:123), marked as outside if any call was.
- The base already says that inner calls don't count as read (`plugin/calls.rs`), so C11 holds.
- Tests: 100 files searched in one model step; Read of a denied file fails inside the script; a script with one web page is marked as outside; the 51st call fails; `Bash` and `Edit` are refused.

## 5. `plugins/containers` (N55)

- `Containers::find() -> Result<Containers, String>` looks for Docker, then Podman, and asks the daemon for its version. `Containers::room(task, folder, network: bool) -> Room`. `Room` is a plugin for one worker's session.
- It adds one tool, `ContainerRun { command, timeout }`, with `Access::Within(<task folder>)`, as the fence does (run.rs:102). In that session Bash and PowerShell are denied and the usual command tools left out.
- Start flags: `--rm --init --network none --cap-drop ALL --security-opt no-new-privileges --read-only --tmpfs /tmp --user <uid> --pids-limit --memory --cpus --label misan.task=<id> --label misan.program=<id>`, and one bind mount. No other mount, **never the Docker socket**, no `--env` from the harness.
- The command of the client process runs with a cleaned environment.
- `.git`, `.claude` and other protected names in the task folder are mounted read-only on top. Afterwards the changed files are compared, as undo's `Store::watch` (:285) and `take` (:481) do for the fence.
- After a crash: at each start and before each new room, remove containers that carry our label and whose program no longer holds its `db.hold` name.
- `Read`, `Edit` and the like still run outside in this design, bounded to the folder by rules. See decision 8.
- Tests, skipped with a visible message where no daemon runs, never silently: from inside, read another folder, connect to the database port, print the environment and search for the made-up key, open an outside address. Then kill the program and see that the next start leaves 0 containers. `alpine:3` is enough and already here.
- **4.9:** if `find()` fails, the worker gets the fence where there is one, and Bash asks as always. The test on Linux is "every command asks, and with `Nobody` it runs 0 times". The fence half needs Windows.

## 6. `plugins/failover` (N56)

```rust
pub struct Next { pub model: Arc<dyn Model>, pub service: Option<String> }
pub struct Order { .. }
impl Order { pub fn new(all: Vec<Next>, may: Arc<dyn Fn(&str) -> bool + Send + Sync>) -> Arc<dyn Model>; }
```
- `may` is `Session::may_see` (`plugins/clearance/src/lib.rs:134`), asked again before each switch. Each model keeps its own `Through` and `Paid` wrapper inside, so clearance is checked twice.
- Switch on `Connection`, `Service`, `Auth`, `Credit`, and on `RateLimit` when the service asks for more than 60 s*. Never on `Rejected`: a wrong request stays wrong, and clearance and budget refuse with `Rejected`.
- If text was already heard, return the error. The agent's retry then goes to the next one. Otherwise the user sees two halves.
- `name()` is the model that answered last, so the record stays right. `window()` is the smallest of those that may be used, or a switch would overflow.
- After 5 minutes* the first one is tried again.
- With none left it returns a passing error (`Service`). `retry.rs` waits, and after its 10 tries the engine puts the item back with a growing pause.
- Local to paid: only if the user put the paid one in the list and the goal's cloud yes covers it.
- Test 4.7: three stand-in services with counters.

---

## 7. What an attacker, a small model or a crash could do

| Danger | Answer | Left over |
|---|---|---|
| **G13: the graph carries private text to a cloud model.** A local worker reads an uncleared folder and writes a fact; the cloud planner gets it | `folders` on each node and call; `prepare` counts them as read before the request, or leaves the node out and says so | a worker can retell content in its own words. So `folders` is that of the whole session, not of the one call |
| Injected text in a page becomes a fact and steers the planner | `from_others`, sent as others' text, `hands_over` on items, proofs only by the user | the planner can still make a bad plan |
| Declined call handed to another worker | `Config::refused` | a paraphrase that C08 doesn't recognise |
| Agent changes the proof, budget or limits | no tool does it; tables are not reachable by commands (loopback server, password kept out of the environment) | |
| Weakened test | frozen hashes | tests not frozen: only named in the report |
| Check command runs code that the agent wrote (`cargo test` runs `build.rs`) | the guard sees each run; a container bounds it | on the plain computer this is real power, see decision 4 |
| Link planted in a container's folder, then read outside | paths are resolved by the guard (`Paths::real`) | time between check and use |
| Hook files written in a container and run outside later | protected names read-only | Makefiles and build scripts: tell the user |
| Small model loops, or claims "done" each round | 3 failures without progress, N12, budget | |
| Small model gives wrong IDs or states | the answer lists the right ones; states set by the program | |
| Crash between a call and its saving | base: a begun call isn't run again | the worker has to look at what happened |
| Program sleeps, lease runs out, two workers | `holder` checked at each write; the worker stops before its next call | one call already at work can overlap |
| Goal with nobody there | questions end as `needs_user`; at most 1 request in 10 minutes* | |

---

## 8. Work packages

**Before anything:** step 2 merged (N43, N44 and N48 touch `agent.rs`, `record.rs`, `http.rs`), and decisions 1 to 3 of section 9 answered, since the plan says a step doesn't start without them. The table says which packages would survive any answer.

"Owns" means nobody else changes these files. `Cargo.lock` conflicts are resolved by whoever joins. `spec/COVERAGE.md`, `spec/NEXT_PHASE.md` and `docs/` are changed only by the joiner; each package hands over its lines as text.

### Step 3

| # | Package | Owns | Waits for | Criteria |
|---|---|---|---|---|
| **B1** | P4, P3, refusals, `Credit`, `for_saving` | `crates/harness/src/{agent,session,steer,settings,retry,used}.rs`, `plugin.rs`, `plugin/hooks.rs`, `model/{mod,http,claude}.rs`, one line each in `plugins/budget/src/lib.rs` and `plugins/outcomes/tests/signals.rs`, new test files | step 2 | base for 3.1, 3.2 |
| **G0** | Skeleton: crate, all types of 3.2, the whole migration, empty modules already named in `lib.rs` | `plugins/goals/{Cargo.toml, src/lib.rs, src/types.rs, src/tables.rs}`, `tests/states.rs` | part 3 of N65 (how a program opens the database) | 3.5 |
| **S1** | N14 | `plugins/scripts/**`, `crates/harness/src/tools/workflow/{script.rs,prelude.js}` | nothing | N14's own |
| **C1** | Clearance: `Session::counts(&[PathBuf])`. Budget: a limit for one goal inside the month's | `plugins/clearance/src/lib.rs`, `plugins/budget/src/{lib,count}.rs` | **N65c**, B1 | base for 3.10, 4.5 |
| **G1** | Graph, links, events, claims, queue, `Earlier` | `src/{graph,claims,queue}.rs`, `tests/{claims,queue}.rs` | G0 | 3.13, SQL half of 3.7 and 4.1 |
| **G2** | Checks, frozen files, saved calls, measuring, closing | `src/{proof,frozen,calls,measure}.rs`, `tests/{proof,frozen,measure}.rs` | B1, G1 | 3.2, 3.3, 3.4 |
| **G3** | Goal mode: budget, five ends, wrap-up, report | `src/{mode,meter,report}.rs`, `tests/ends.rs` | B1, G1; G2's `close` only as a signature from G0 | 3.1 |
| **G4** | Tools and overview | `src/{tools,overview}.rs`, `tests/tools.rs` | G1 | R5, evidence input |
| **G5** | Limits from the task text | `src/forbids.rs`, `tests/forbids.rs` | G1 | 3.11 |
| **G6** | Engine, planner, worker, restart, withdrawing | `src/{engine,planner,worker}.rs`, `tests/{engine,crash}.rs`, `examples/` | G2, G3, G4 (G5 for joining) | 3.6 to 3.8, 3.10, 3.12 |
| **G7** | Commands in the programs, `Hand`s, questions of workers | `programs/assistant/src/{lib,main,jobs}.rs`, new `goals.rs`, `host/{mod,front}.rs`, `programs/discord/src/commands.rs` | G6, C1, rest of N65 part 3 | what the user sees; needed for 3.9 |

Order: **B1, G0, S1** side by side. Then **G1** and **C1**. Then **G2, G3, G4, G5** side by side. Then **G6**, then **G7**. After that the developer's trial 3.9.

G6 is the largest. If it is too much for one agent, split off `worker.rs` with `tests/crash.rs` (3.7) and join in `engine.rs`.

### Step 4 (N53 only after 3.9 was tried)

| # | Package | Owns | Waits for | Criteria |
|---|---|---|---|---|
| **W1** | Containers | `plugins/containers/**` | nothing | 4.6, Linux half of 4.9 |
| **W2** | Failover | `plugins/failover/**` | B1 (`Credit`) | 4.7 |
| **W3** | Pool, pause, resume, stop | `plugins/goals/src/{pool,engine,worker}.rs`, `tests/pool.rs` | G6, trial 3.9 | 4.1, 4.2 |
| **W4** | Search of steps, shortening | `src/{search,digest,overview,tools}.rs`, `tests/{search,digest}.rs` | G6, C1 | 4.3, 4.8 |
| **W5** | Manager | `src/{manager,planner}.rs`, `tests/manager.rs`, and the one call in `engine.rs` after W3 is merged | W3, C1 | 4.4 (scripted half), 4.5 |
| **W6** | Joining in the programs | files of G7 | all above | 4.9 joined |

**W1, W2 and S1 can start now or during step 3.** W2 can begin before B1 and add `Credit` when it is there.

**What waits for part 3 of N65**
- G0 needs only how a program opens the shared `Database`. It can be built and tested against `testing::place` before that.
- C1 truly waits for N65c, because the budget and the clearance lists move into the database and those files are rewritten.
- G7 and W6 wait for all of it, since it changes the same program files.

Each package also carries the plan's general criteria: no new failing test, `scripts/base-alone.sh`, `tests/layers.rs`, `tests/unchanged.rs`, no new clippy warnings, and the made-up key found nowhere. `asks_and_respects_no` (testkit) applies to tools that act: `ContainerRun` outside its folder.

---

## 9. Decisions for the developer

### From the plan's table

| # | What is undecided | My recommendation | Depends on it | Doesn't |
|---|---|---|---|---|
| **1. Map of things** | Whether the graph also has things (files, pages, services, documents) linked to items and facts, and so shows coverage. 3.4 needs at least a list of files with hashes in any case | **Yes**, general form, only pointers and hashes, no content | the general part of `goal_things`, its overview in G4 | all others. With a no, G2 keeps the file list |
| **2. Cloud work** | Whether one yes covers all requests of one goal to named services up to a spending limit, or each start of a cloud worker asks | **Yes**, one for each goal, naming services and limit, kept only in memory, so it ends with the program | C1's limit, cloud half of G7, W5, paid switch in W2 | G0 to G6 with local workers, W1, W3, W4 |
| **3. Without Docker, or needing Windows** | Whether workers may then use the fence, and what other commands do | **Yes**: fence for PowerShell and Python, everything else asks. On Linux there is no fence, so every command asks | the fallback in W6 | W1 itself, all others |

The table's other rows concern steps 2, 5 and 6.

### Found while planning

| # | Question | Recommendation | Affects |
|---|---|---|---|
| **4** | **Does setting a check command also answer the guard's question for each run?** N17 calls it "the request for each run", N10 says a goal approves nothing, and R1 says nothing new may allow a call. Without an answer, the check asks every time and no goal can be left alone | Build it so that it **asks**, as R1 has it. If the developer wants it, the user's own yes to exactly this text can become an `allow_now` rule for that session (settings.rs:929), given in person, ending with it, and not covering what always asks | G2, G7, and how 3.9 is run |
| **5** | Default budget of a goal | 30 rounds, 2 million tokens, 2 hours; always shown when a goal is set | G3 |
| **6** | Does a rule from "don't touch X" hold at once, or after the user confirms? | At once, since it only restricts; the user sees it and can drop it | G5 |
| **7** | May a planner withdraw a fact and reopen a finished task, or only the user? | The planner while the task runs, only the user once it is done | G6 |
| **8** | "Each of its tool calls inside": also Read, Edit and Grep? | Commands inside at first, file tools outside but held to the folder by the guard. **This is less than the plan's words**, so it needs a yes. Otherwise W1 also builds file tools inside and grows a lot | W1 |
| **9** | Which image, who fetches it, and when a task may use the network | The user names the image; the harness never pulls one unasked; network is set for each task by the user | W1, W6 |
| **10** | How many local workers at once | A setting, default 1. Automatic only after measuring on the real card | W3 |
| **11** | Where goals can be started | Window and command line first, Discord only to see, pause and stop | G7 |
| **12** | How long graphs and saved steps are kept | As long as the conversations; deletable by the user | G1 |
| **13** | N14 in step 3 or step 5 | Either. It is independent, and N57 needs it | S1 |

---

## 10. What stays open here

| Open | Why |
|---|---|
| 3.9, the whole criterion | real local model; decides whether N53 is built |
| 4.4 with 20 results | real manager |
| 4.6 on Windows | developer's PC with Docker |
| fence half of 4.9 | the fence exists only on Windows |
| how many workers a card holds | real graphics card |
| whether small models use the goal tools well | real model; the tests only show that wrong use does no harm |
| numbers marked * | estimates until measured |

**To verify by the package that needs it:** `Answered.error` on a non-zero exit code (G2). `Listener` with a paused clock (G6). How strongly an adopted refusal holds in a fresh session (B1). Whether N43's wrap-up can be reused for goals (G3). Bind mounts and file owners with Docker on Windows (W1, on the developer's PC).
