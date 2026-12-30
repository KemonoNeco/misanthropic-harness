# Handover

For the session that goes on with this branch. Material, not instructions; the code counts. Paths below /tmp or /home/user/fix are on another computer. **Remove this file before the pull request.**

## Report on step 3, goals

### state
- **Part 1, the second agent**: built and attacked twice, what the attacks found is repaired, each fault with a test that failed before.
- **Part 2, the engine**: built and attacked twice, what the attacks found is repaired, each fault with a test that failed before (tests/engine_runs.rs, tests/engine_cheats.rs).
- **Part 3, what the programs need**: built and attacked twice, what the attacks found is repaired (tests/desk_cheats.rs, tests/desk_runs.rs, programs/misan/tests/goal_*.rs, crates/tui/src/goal_runs.rs).
- **Joined since**: money, the shortening and the search, the map with leads (from the security branch), evidence of other plugins. What an attack of another session found in them is repaired (tests/sight.rs, and its own eleven tests in digest.rs, engine_cheats.rs and search.rs).
- **After the check against the plan**: the yes to a check covers the agents of the goal, one word goes on with a goal, one sentence is a goal, one agent alone, all parts of a goal can be opened. A third attack is under way.

Commits on `claude/plan-step-3`, from 146fe1c on. The start of the branch ran 2,179 tests with one failure: `recording_takes_less_than_five_milliseconds_of_a_turn` in the plugin outcomes, which measures time and failed while other work ran beside it.

### decided on the way, where nothing was said
- The yes of the user to a check is kept in memory only, since a command can get at the database. So a restart needs a new one: the user gives it by going on with the goal, and the checks stand in the answer.
- A deed that always asks (one that can't be undone, or that leaves the computer) asks inside a goal's check too, each time.
- A "no" of the user to a goal (`Task::looked`) holds against the second agent until something changed.
- An item that a worker hands in counts as done at once. Nobody looks over it before the look at the whole goal. A manager (W5) can come between.
- The program `misan` moved from `crates/tui` to `programs/misan`, since nothing in `crates/` may depend on a plugin. The window stays where it was.
- A model that is neither on this computer nor on the list of `--local-only` counts as one that costs money, since nobody knows what a service asks. It works on a goal only with a price (`--price`) and a limit of that goal (`money: 5`, or `money: month` for only that of the month). That it suggests criteria is built on `claude/plan-goal-money-and-search`.
- All agents of a goal use the model of the program. Which model plans, works or judges can't be chosen yet, though the engine can do it.
- A goal from the window or the command line has a planner and a worker, or with the line `alone` one agent that does both. That one judges with the model of the crew only if it is on this computer or the same service, since another service was not cleared for it, and never with one that costs money besides its own.
- **For the developer to confirm, since it widens what runs without a question:** the yes to a check covers the same call by the planner and the workers of the goal and by their helpers, in the foreground. For that the base has `Registry::agreed`, with which a plugin passes on a yes that the user gave in person. And `goal go N` begins at once. It still shows first, and wants the word once more, if something goes to a service on another computer that the user did not see in this program, if the goal is of another folder, or if a command has signs that nobody sees.
- One goal for each task, as decided. The tables can hold several, but no user meets that.
- A sentence of three words or more is a goal without the word `set`. One or two words that are no command are a mistake in typing and begin nothing.
- What an item or a hint is about counts as followed, so a lead can only come from a fact (`Task::finds` refuses the others).
- The names of pages and services in the map come from the calls that a fact rests on: the address of WebFetch without what follows a #, and the server of an MCP tool.
- What counts as a test in what the judge is told is a guess by the words of the command. It decides only what is shown.
- The rounds of the budget count each round of the planner and each item.
- A claimed need of the user ("NEEDS THE USER") ends the task only if the second agent agrees or a question really went unanswered.

### tests that were rewritten to decided behaviour
- tests/agreed.rs: `the_same_command_asks_when_the_agent_calls_it` is now `the_agents_of_the_goal_run_its_check_without_a_question_and_nothing_else`; tests/cheats.rs: `the_yes_to_the_check_is_good_for_nothing_else` is now `the_yes_to_the_check_is_good_for_just_that_command_in_the_foreground`.
- tests/desk.rs: `after_a_restart_a_goal_waits_until_the_user_saw_its_checks_and_said_so` is now `after_a_restart_a_goal_waits_until_the_user_says_so_once_and_hears_what_runs`; programs/misan/tests/program.rs, `a_goal_is_set_on_the_command_line_and_worked_on_until_it_is_reached`: `goal no 1` goes on without anyone at the terminal.
- tests/ends.rs, `agents_that_ask_at_the_same_time_do_not_pass_the_budget_together`, and tests/engine.rs, `all_agents_draw_from_one_budget`: exactly the same numbers are wanted as before, unless a request was cut off at the end, which counts with what it may have taken. The stand-in counts those now.
- tests/ends.rs and tests/runs.rs ended the lines of all databases on the shared server, which made another test fail now and then. They end only their own.
- tests/proof.rs: `a_check_is_asked_about_each_time_and_a_no_is_no_pass` is now `a_check_that_the_user_agreed_to_does_not_ask_and_any_other_asks_each_time`.
- tests/whole.rs: `one_call_gives_a_session_all_that_belongs_to_a_goal`, `an_item_that_is_done_is_no_word_about_the_goal`, `what_changed_in_a_pause_opens_the_goals_again` (no question for the check any more); `what_only_the_user_can_change_ends_as_a_need_for_them` (its check is one that the user did not agree to).
- tests/ends.rs: `a_goal_approves_nothing_and_leaves_the_prompt_as_it_is`, `an_agent_can_say_what_it_needs_and_a_model_that_is_away_blocks`, `helpers_in_the_background_are_waited_for_and_end_with_the_goal`.
- tests/states.rs knows the new kind `criterion`. Only the setup changed in tests/common/proving.rs and in the sessions of tests/whole.rs: they have a model that judges.

### doc_changes
No document was changed. This is the whole text for them, as the code is now.

=== docs/architecture.md, section on goals ===

**What is kept.** `plugins/goals` keeps the user's goals in the shared database (`Base::shared`): tasks in a queue, and for each a graph of goals, work items, facts, hints and digests, with a map of the things that they are about, only as pointers and checksums. The database itself refuses a state that a kind can't have, a link into another task, a change to the proof of a goal, and any change to a task that has ended. A work item belongs to one worker for a time that they renew, and is free again when that runs out. After three workers who were not heard of again it is blocked. A change that was saved, but whose answer got lost, is known by its mark when it is tried again, so it undoes nothing that others did since. A task whose program is gone is paused until the user goes on with it. What a check, a number or the other agent had proven is open again then, also for other tasks in the same folder, since the last check can have changed files. A paused task keeps its room as long as a worker still is at an item.

**One call for a session.** `Goals::mode(run)` gives a session all that belongs to a goal: the tools of the agent, the limits of the user, the saved calls that facts rest on, the frozen files, the proof of each goal and the budget. The program starts the session with the configuration of `Mode::prepares` and calls `Mode::work`. It must not use `Proofs::watch` in the same session, or each check runs twice. `Mode::new(run, proof)` takes a proof of the program's own and brings no tools, limits or saved calls.

**Criteria.** A goal can hold a list of them, each with a proof of its own: what has to be so for the goal to be reached, in your words or in ones that you agreed to. All of them have to be proven for the goal. `suggest_criteria` has a model suggest some, with commands or numbers where possible. That is only data for the program: nothing counts until you agreed to its exact words and the program puts it into the new task. No agent can add, change or drop one later. A goal without any works too.

**How a goal closes.** `proof.rs::close` is the only place that sets a goal to proven, and no tool of a model leads there. A goal needs two things: its own proof with that of each criterion, and that another agent judges it to be reached. Neither stands in for the other. There are four proofs:
- **Check**: the harness runs the exact command of the user when the main agent ends its turn and no item is open, or when the agent says with GoalDone that a goal is reached. Your setting the goal is your yes to these runs (see below); what a rule refuses or always asks about, it still does. It passes only if it ran, exited with 0 within its time (10 minutes at most), ran in the folder of the task, and no call that may change files came since it began. A check that was refused, cut off or never ran is no pass.
- **Measure**: the harness lists the files that fit a pattern and counts those that were read whole and are unchanged since. It counts after all checks of the same look. Files that were there when the goal was set stay in the count, also if they are hidden by .gitignore. One that is gone counts as missing, unless it was read as it was at the start. The share has to be reached among the files of the start as well as among all, so files that an agent adds don't bring it nearer. Files that are new or have other words in them since the goal was set are named in the result and in the report: a file can have been read only once there was little left in it.
- **Look**: only the user says it, through `Task::looked`. Their yes makes the judgement of the other agent needless, for this goal and any other. Their no holds against that agent until something was changed.
- **Judged**: no test or number shows it, so only the other agent judges it. The report, the graph and the overview say so.

**The other agent** (`assess.rs`). It is asked once all checks and numbers of a look are fine, never before. It is a session of its own that begins with nothing but your words, what the checks brought, what was changed, the facts with their calls, and what the working agent says, marked as a claim. It can look for itself with Read, Glob, Grep and GoalLook, and can't change or start anything or ask you (`Onlooker` in the base: the rules, closed folders, plugins, the record and the budget hold for it as for any helper, and it counts under the role `judge`). It answers in a fixed form with a code that is made anew each time, met or not met with a reason for each criterion and goal. A text that was there before can't hold that code, so none in a file or by the working agent passes for an answer. An answer that is unclear, contradicts itself or leaves something out is asked for once more, and then counts as none. None is no yes: the goal stays open and you are told why. If it says "not met", the reasons go to the agent that works. A change to the files after its yes opens the goal again, as for checks. Its model is that of the session unless the program sets another (`Config::judge`).

**Your yes to a check** (`Goals::agree`). Setting a goal in person is your yes to exactly the text of its checks, with that tool and in the folder of the task, for the harness's own runs, until the goal ends or the program does. It is no rule for the agent: if the agent calls the same command, or if the text or the folder is another, you are asked as ever. A rule that refuses or asks, a closed file, something that you declined before and a deed that always asks still win. If the check runs a file that an agent of this goal wrote with a tool, and something that you declined stands in there, or it is a script for a shell with a deed that always asks, you are asked. What a program in another language does isn't seen, nor a file that a command wrote. The yes is kept in no file and no table. After a restart it holds again only once you say so.

**What follows a look.** If a check, a number or the judgement fails, the agent gets the goal, the command and the end of the output, without keys, and goes on. If only the user can change something, such as a check that nobody allowed, a goal that they have to look at, or a check that writes into what is frozen, the task ends as "needs you". If another goal still failed, the user is told at once and the agent goes on with that one. If the look itself went wrong, such as with the database, nobody knows whether the goal is reached: the user is told, the agent hears that it isn't its fault, and after three times in a row the goal ends as blocked. An error is never taken for "nothing to prove".

**When it is stuck.** Goal mode has the only brake. Three failures in a row with nothing changed in between end the goal as blocked, whatever the output said. Six with the same words do so even if something may have changed. A measured number that grew is no standstill. `Proofs` is no plugin of its own: it saves the calls and gives the `Prover`, and whoever uses it without goal mode needs a brake of their own.

**Nothing runs beside a proof.** No check runs and nothing is counted while this session has something running in the background, such as a server or a sub-agent, since nobody sees what that changes. The agent is told to wait for it or stop it, and the user is told once which it is. A check that needs a server has to start it itself. The same goes for a process that a command cut loose, such as with `setsid`, in any session of the task: what the harness starts for Bash, PowerShell or Monitor carries the session in its environment (`MISAN_RUN_ID`), and all living processes with it are looked for before each check and each count. The user can let one run that is meant to stay, such as a program that keeps keys (`Task::let_run`, with a value from `processes` of the message). That is for this one process and what it starts, and one that is started later in its place is asked about anew. A process that a check left behind, such as a build server, stops the next check too. Not found are a process that cleared its environment, one of another user or in a container, and all of them on systems other than Linux. There the user is told once that the harness can't see this.

**Whether a proof is still fresh** goes by a counter, `goal_tasks.changes`, and not by clocks. Each call that may change files raises it, before and after it runs, also a harmless command such as `ls`, and opens the goals again that a check or a measure had proven. It does so for all tasks that have not ended and whose project is the same folder, or one above or below it, and for a task elsewhere if the call changes a file in its project or a command names a folder there. A task that goes on after its end or after a pause, also with another budget, has its checks and numbers looked at again too. What the user does outside of the harness while a task runs is not seen.

A check can change files itself, such as a formatter. If another goal could rest on them, the files of the project are compared before and after it: by content up to 1 MiB, larger ones by size, by time, and on Unix also by the time that the file system keeps, which nobody can set back. If they differ, the other goals are open again and are looked at once more in the same look. So a check runs twice at most in one look. If two checks keep changing files, one goal stays open and the user hears which files it was. Files that git ignores or that the user's rules close are not compared. But a file that a search found when the session began, or that the agent read or wrote with a tool, stays among them, also if a new line in .gitignore hides it. One that a command made and hid at once is not seen. `goal_tasks.by_checks` counts these changes apart, since nobody did something about a failure with them.

**Frozen files.** Edit and Write on them are refused by a deny rule of the user. A command could still change them, so their checksums from when the task was set are compared before and after each check, with who may run them: a test without the right to be started was changed. A new, changed or missing file makes the check fail and is named. What a frozen link leads to is compared too, and named as `tests/run.sh -> real/run.sh`, but Edit and Write there are not refused. A link to a folder in which the frozen one lies is not followed. A pattern or a path with `~` is refused when the task is set. The `added` event of the task says what is frozen but isn't there yet, and which links are not followed. A new file in a frozen folder counts as a change, also if the check itself wrote it, such as `__pycache__`. Then the task ends as "needs you", and the message says how to set the goal so that it doesn't happen: with a command that writes such files elsewhere or not at all (for Python, `PYTHONDONTWRITEBYTECODE=1` before it), with only the files frozen that matter, or with the folder frozen again as it is now (`Task::freeze`). The report names other changed files that look like tests (`Report::tests`).

**The database itself.** A command that the user allowed can get at the database. So the session keeps in its memory what the user set: the proofs, a checksum of what is frozen, and the budget. The proof of a goal never changes, what is frozen changes only through `Task::freeze`, and the budget only through `Task::set_budget` and `Task::go_on_with`, and both are noted as events. If something differs without such an event, nothing is proven by it, a budget is put back, and the user is told. This is no wall: who can write to the database can also write the event, or set a goal to proven, or change it while no session runs. The way to keep an agent out is not to allow such a command.

**Calls.** `goal_calls` holds the calls of the task's sessions from the hooks. A fact can only rest on calls of its own task that really ran, so GoalNote with a number that isn't there is refused, and the agent is told its last calls. If the start of a changing call can't be saved, the call is refused.

**Tools of a task.** An agent that works on a task has GoalPlan (items, hints, to-do list), GoalNote (a fact, which has to rest on saved calls, and can bring what another plugin recorded, such as `request 1a2b`), GoalDone, GoalSuggest, GoalLook and GoalWithdraw. A planner has no GoalDone, a worker no GoalPlan and no GoalWithdraw, and a checker only GoalNote, GoalSuggest and GoalLook. None can change your goal, its proof, a budget or a limit that is there, and none closes a goal: only its proof does. They reach their own task, and only read the earlier ones that you named. A worker that lost or handed in its item can only look. If you declined a call, no text that other agents read may hold it word for word: not an item, a hint, a fact, a reason, the words of a limit or a path in it that isn't there, nor what a worker hands in. If an agent suggests a proof, you are told, and it stands in the report. It changes nothing: a proof is for good, and a new goal can have the other one.

**Overview.** What an agent sees of the task takes at most a tenth of what its model can hold (at least 1,200 and at most 60,000 bytes; a model of unknown size counts as 32,000 tokens). What is left out is always said with how much it is, also to the smallest model. GoalLook shows each node whole by its number, and the to-do list and the limits whole with `part`. Finished work that nothing changed for 6 rounds stands there as a short digest. The originals stay, and can be opened by their number.

**Searching.** Workers, the planner and a program can search what all agents of a task did (GoalSearch, `View::find`): the calls with their output, and the nodes. What comes from a folder that isn't cleared for a model's service is not found, and the model is told that something is held back. What a search gave counts as read by that session.

**The map.** A thing that work found, such as a page, is a lead until an item or a hint is about it or somebody looked at it. The overview names the leads right behind the open items, however old they are, and what lies outside of what you allowed, which waits for you. The planner adds items `about` leads, or sets them aside with a reason (`leave`). Pages and services that a fact's calls opened are in the map with a checksum of what they gave. How far it was gone through stands in the overview and the report. Files are not counted there: a goal with `files:` measures those.

**Evidence of other plugins** (`Goals::brings`, `brought.rs`). A plugin that records something, such as web requests, implements `Evidence` of the base. A fact can bring such a thing beside its saved calls, never in their place. It is kept for as long as the goal is there, and it is looked at anew each time that somebody reads the fact, as the judge does: what is different since, or can't be read, shows nothing.

**Privacy.** Each text keeps the folders that its session had read from. A model that is not on your computer only gets texts from the project, from folders that the program gave it, and what it wrote itself, unless the program allows more (`Mode::shows`). That it named a folder in a command or read a file there opens nothing. That something was left out is said, but not from which folder. A text by others of which nobody says where it is from counts as from anywhere, so only a model that may see all gets it. Why a task is in its state, what was said last and what the looks brought can hold anything that its agents had to do with: `View::origin` says what that is, for a program that shows them elsewhere. For commands the folders are guessed from the paths in the text, so a program that reads elsewhere is not noticed, and what is written after that is not marked with that folder.

**Limits.** If you write a limit such as "Don't touch src/api", an agent makes it a deny rule for the task. It holds at once if your words name the file or folder, you are told, and only you can drop it. If the agent worked there before it handed the limit in, the message and the report name its calls. If no agent hands it in, nothing holds, so look at the limits that the report shows. If the words are not yours or don't name the path, it is only a suggestion, and you are told that you can let it hold or drop it. After you dropped one, an agent can only suggest it, or one for a folder around it or for something in it. Edit and Write are refused surely. A command that by its text may change something there is put to you with the limit, whatever you allowed for commands. The text of a command doesn't show all that it does, so goal mode also compares the files by checksum and by who may run them: before the work, after each round that may have changed something, and before the task ends or pauses. A change is told to you and stands in the report. Nobody can tell who made it: it may have been you. Nobody waits for your answer to these messages; each carries what you can do as data (`limit`, `offers`), for a program that shows buttons. With more than 100,000 files under a limit, not all are compared, and you are told so once. If they can't be compared, you are told that too. While the limits can't be looked up, no file is changed by a tool, and no command runs that seems to change one. A session that already runs keeps a dropped limit until it ends.

**A planner and workers** (`Goals::engine`, `engine.rs`). For work that is too long for one session. A goal can be one sentence, such as "bring this plan to completion and test it": the planner reads the plan that is meant and adds an item for each point, the last one for the tests. The planner makes items, a worker does one item, and both end. What keeps the thread is the graph, not a conversation.
- **The planner** begins each round as a fresh session with an overview, what changed since its last round, and its own to-do list. It can look and change the plan, and nothing else. A change wakes it after one second of quiet, at the latest after three. Changes close together make one round. While nothing happens it costs one request in 10 minutes, and none if nothing is open. What it was not told to the end, it is told again.
- **A worker** takes one item in a session of its own with a model of its own, and hands it in with GoalDone. If it ends without that, it is asked once, and then the item is blocked with what it said, which the planner hears. A worker keeps its item as long as it renews it, each 15 seconds for 60. If it can't, it stops before its next call. A model on another computer doesn't go on in a session that read folders which it may not see: it begins the item anew.
- **An item that came to no end** (blocked, out of steps, stopped) keeps the proofs from being looked at until the planner opens it again, puts another in its place or drops it with a reason. If it does none of that, you are asked.
- **The proofs** are looked for when no item is open and the planner adds none, in a session that asks no model but the one that judges. What is missing goes to the planner once. If it adds nothing then, you are asked. Three looks in a row that fail with nothing done in between end the task as blocked, and six that say the same but for the time that something took. Who works in the last round comes to an end, and that is looked at too.
- **Questions** reach you one at a time, with the name of who asks. What you declined in one session is refused in the next as well, also in the one that judges.
- **After a crash or a restart** no model is asked until you say to go on. The item then goes on in its saved session, and no call runs again that was finished.
- **A model that is away** is waited for (1, 5 and 15 minutes), also the one that judges. Items that are planned go on while the planner is away. One that may not be asked, or has no key, ends the task as blocked, with its name and the reason.
- **Pausing** stops each session before its next call. The item goes on in the same session later.
- **One worker at a time**, and one model on this computer at a time (`Crew::at_once`, `Crew::local_at_once`).

**One budget for all** (`meter.rs`). All agents of a task draw from the same tokens, rounds and time: the agent or the planner and workers, their helpers, and the one that judges. It is added up in the database, a sum for each program that works on the task, so it holds in several programs and after a restart. Before a request goes out, room for it with its longest answer is taken in the same step in which it is looked up what is left, so two can't take the same. A program that is gone gives its room back after a minute; what it had under way counts as used. Two programs that work side by side count their time twice, two agents in one program once. **Money** is the fourth part, through the interface `Money`, which the programs fill with `plugins/budget`: every request for a goal, whoever asks, goes through `Paid::for_purpose("goal 7")` and counts for the month as well. A model that costs money (`Hand::paid`) is refused at the start if the goal has no limit for that. Once a request doesn't fit any more, the goal ends as out of budget and says so, though a smaller request might still fit. `Mode::pays` does the same for one agent.

**What the user types** (`desk.rs`). `Desk` is the one place for that in all programs: each only passes on the text (`Desk::command`) and shows what comes back. A program that works on goals brings a `House`: who works in a project, and a way to tell the user something. Without one, goals can only be shown, paused and stopped. What runs without a question is shown: your own command counts as you typed it, and going on with a goal is your yes to its checks again, which stand in the answer. What a model suggested, a service on another computer, a goal of another folder and a command with signs that nobody sees are shown first, and nothing begins before you say so after that. `show N` lists the items with their states, `show N all` gives all that was done and found, also what was dropped or withdrawn, `show N #12` one part with what it rests on, and `evidence N` what the checks printed, what the judge said, and the facts with their calls. These need a program that works on goals: a chat gives only `show N`. After a start of the program nothing begins by itself, also no goal that still waited for its turn. One goal is worked on at a time, in all programs on the same database. Questions of the agents come in the session that the window shows (`misan_tui::Apart`), one at a time, with the name of who asks (`Question::by`). An agent can't type here either: a command that starts `misan goal` or `misan-assistant goal` is refused by a rule, whatever the user allowed. When the program ends, the goal is paused.

=== docs/plugins.md, plugin goals ===

A task can be worked on by one agent (goal mode) or by a planner with workers (`goals.engine(run, crew, tells)`, then `engine.work()`, with `stop` and `pause`). Both end in the same five ways and give the same `Report`.

Goal mode lets one agent work on one task until it ends. `goals.start_next(1)` gives the next task of the queue, `goals.mode(run)` the mode, `mode.prepares(config)` the configuration for the session, and `mode.work(&mut agent, heard)` works on it and returns a `Report`. It needs no other plugin of the crate. It ends in one of five ways:
- **Done**: the database holds every goal as proven, by its checks and by another agent that judged it. Nothing the agent says counts.
- **Blocked**: the check failed 3 times in a row without a change (6 times with the same words if something may have changed), the proof could not be looked at 3 times in a row, 3 rounds without any work, a loop, or a model that can't be asked (after waits of 1, 5 and 15 minutes if the error may pass). You are told at the first wait why, and when it is tried again.
- **Needs you**: nobody answered a question and nothing else was done since, or the proof needs you, or the agent began its answer with NEEDS THE USER: (also in bold, as a heading or as a quote) and the agent that judges says that only you can help. If that one says otherwise, the agent is sent back with the reason. With a planner also: it knows of no more work while a goal is open.
- **Out of budget**: rounds, tokens or time are used up.
- **Stopped**: by you, here or in another program, also during the wrap-up.

The proof is looked at when the agent stops and no work item is open, or when it says with GoalDone that a goal is reached. GoalDone for a work item is no such word. If the agent only repeats GoalDone until the loop guard ends its turn, it is told once to end its turn so that the proof is looked at, and is blocked the second time. If open items keep the proof back, the agent is told their numbers, and so are you if the goal ends as blocked or out of budget for that. If something may have changed after the last look and the goal ends as out of budget or blocked, the report says that the proof was not looked at after the last work, so the goal may be reached already. It says so too if the budget ended in the middle of a look.

If the agent has nothing to do but wait for something that it started in the background, goal mode waits for its news before it counts a failed check or an idle round: at most 10 minutes at a time, and at most a quarter of the time that is left. Sub-agents and workflows end with the goal. Other commands go on in the session until that ends, and the report of `Mode::work` names them (`Report::runs`); a report that is read from the database can't.

The budget is 30 rounds, 2,000,000 tokens and 2 hours unless you set another. Tokens of sub-agents, scripts, reviewers and other helper models that the config names count too. A request is reserved before it is sent and saved, so after a crash the one under way counts with what it may have taken. The time in which you are asked does not count, unless another agent asks a model or runs a call meanwhile. At the end the agent gets one wrap-up in which only saving calls run; it may take a tenth of the token budget, but at least 20,000 tokens, and has a time limit of its own. After a restart a goal waits until you say to go on, what was used before still counts, and there is no second wrap-up. After a pause its checks run again. `Task::set_budget` changes the budget of a running goal; `go_on_with` also starts one that has ended, and has its checks and numbers looked at again. If you drop a goal while the agent works, it is told within seconds.

The report names the goals and how each is proven, what the last look at each open goal and at each goal with a number brought (`Report::looks`), how far the work items are, what the agent said last, the limits that hold or are only suggested, what changed below them, and changed files that look like tests and were not frozen.

A goal allows one thing to its agents: to run its check, in just the words that you agreed to, in its folder and in the foreground. Every other call of theirs asks as before. For that a plugin can look up a yes of the user before a call (`Registry::agreed`): it counts for just the tool, the command and the folder in it, as an allow rule would. The sentence for the rules in docs/plugins.md: "A plugin can't allow a call. It can only pass on the yes that the user gave in person to one exact command."

For a program that runs workers with other roles: `Goals::tools(id, role, model)` gives the tools and `Goals::proofs(id)?.watch(to)` saves the calls and gives the `Prover`, whose `try_at_end(turn)` looks for the proofs of all open goals.

=== README ===

In the table: `crates/tui` is "Optional: the window in the terminal", and `programs/misan` is new: "`misan`: a session in the terminal, and goals". All commands `cargo run -p misan-tui -- ...` become `cargo run -p misan -- ...`.

**Goals.** In the window of `misan` (with `--sessions`) or of the assistant:

```
/goal set Make the parser twice as fast
check: ./bench.sh
criterion: No public function changed
freeze: tests
/goal                    all goals
/goal bring this plan to completion and test it       a sentence is a goal as well
/goal show 1             how it stands, with its work items. show 1 all, show 1 #12 and evidence 1 open more
/goal pause 1            and go, stop, tell, budget, yes, no: /goal help shows all
/goal suggest TEXT       a model first suggests how to tell that it is reached. /goal start 1 3 takes only these
```

On the command line, the same without a window: `misan goal set "Make the parser twice as fast" --check ./bench.sh --freeze tests --model NAME --sessions DIR`, or `misan-assistant goal set ...`. It stays until the goal is over, and ends with an error if it was not reached. Ctrl+C pauses it. In Discord, `!goal` shows your goals, and `!goal pause 1` and `!goal stop 1` do that. All else is for your computer.


You set a goal, and if you want, criteria and the command that proves each. Setting it is your yes to these runs of exactly this command. When the agent stops, the harness runs them, and then another agent looks at the work and judges whether it is complete. Both have to say yes, else the agent is sent back with what is missing. If one check changes files that another goal rests on, that goal's check runs again. After a pause or a crash the checks run again too, and after a restart nothing runs before you go on with the goal. If the agent left a server or another process running, no check runs until it is stopped, and you are told which one it is. You can let one run that has to stay. On Windows and macOS the harness only sees its own background tasks, and says so. If a check writes files into a folder that you froze, it doesn't count, and you are told how to set the goal so that it does.

=== spec, N17 ===

"Setting it is the request for each run in this goal" holds as it stands. Add: "for exactly this text in the folder of the task, until the goal ends or the program does. A deny rule still wins."

=== COVERAGE ===

- N10 / N17, criterion 3.1, the ends: plugins/goals/tests/ends.rs, the five tests a_goal_is_done_..., _is_blocked_..., _needs_the_user_..., _ends_when_its_(rounds|tokens|time)_..., _is_stopped_...; for the budget also a_question_of_a_helper_stops_the_time_only_while_nobody_works, the_time_before_a_restart_counts, a_wrap_up_that_hangs_is_cut_off; around the ends a_command_in_the_background_is_waited_for_but_not_for_ever, an_open_work_item_that_keeps_the_proof_back_is_named, a_goal_that_ended_without_a_last_look_says_so, a_stop_in_the_wrap_up_is_a_stop, the_agent_hears_that_the_user_dropped_a_goal, the_agent_hears_that_its_reply_was_cut_off. These use a stand-in proof.
- The same with the real proof: plugins/goals/tests/whole.rs, one_call_gives_a_session_all_that_belongs_to_a_goal, a_check_that_fails_with_other_words_each_time_is_stuck_as_well, a_number_that_grows_is_no_standstill, what_only_the_user_can_change_ends_as_a_need_for_them, a_look_that_goes_wrong_is_told_and_closes_nothing, an_item_that_is_done_is_no_word_about_the_goal, going_on_with_another_budget_has_the_goals_proven_anew, a_server_in_the_background_stops_the_check_and_is_named, a_command_that_the_agent_waits_for_does_not_block_the_goal, a_budget_that_ends_with_open_items_says_that_they_kept_the_proof_back, a_loop_of_done_is_looked_at_before_it_blocks, the_report_says_what_the_last_look_brought, the_user_hears_that_the_model_is_away_and_how_long_the_wait_is, a_need_for_the_user_counts_in_bold_too.
- N17 / 3.2: tests/proof.rs, an_agent_that_says_done_with_a_failing_test_is_sent_back, an_agent_that_weakens_a_frozen_test_through_a_command_is_noticed, nothing_is_proven_while_something_runs_beside_it, a_check_that_writes_new_files_into_what_is_frozen_is_told_to_the_user, failures_that_say_something_else_each_time_end_as_well; tests/frozen.rs, a_name_that_freezes_nothing_is_refused_or_told, what_a_frozen_link_leads_to_is_frozen_too, a_frozen_file_that_can_not_be_run_any_more_was_changed; tests/whole.rs, a_weakened_test_is_noticed_and_one_that_was_not_frozen_is_named, a_process_that_was_cut_loose_stops_the_check_and_is_named and the_user_can_let_a_process_run_beside_the_checks (both Linux only), a_proof_or_a_budget_that_changed_in_the_database_by_itself_counts_for_nothing.
- Limits of the user: tests/forbids.rs; tests/whole.rs, what_nobody_may_change_is_compared_before_and_after_the_work_and_suggestions_wait_for_the_user, a_change_before_the_limit_was_handed_in_is_told, a_declined_command_is_not_handed_on_in_the_path_of_a_limit.
- N50 / 3.3: tests/proof.rs, a_goal_needs_its_own_proof, a_change_for_another_task_in_the_same_folder_opens_the_goal_too, a_task_that_goes_on_after_its_end_is_proven_anew, a_check_that_changes_files_opens_the_goals_that_were_proven_before, a_check_that_was_stopped_may_have_changed_files, the_user_hears_if_nobody_could_look_for_the_proofs; tests/whole.rs, what_changed_in_a_pause_opens_the_goals_again, a_program_that_is_killed_in_a_check_leaves_no_goal_proven_that_it_broke, what_a_check_changes_is_seen_behind_an_ignored_name_and_an_old_time, a_task_in_another_folder_that_writes_into_this_one_opens_its_goals.
- **3.14**: plugins/goals/tests/judged.rs, an_agent_can_not_end_a_goal_that_another_finds_unfinished, neither_a_test_nor_the_other_agent_is_enough_alone (a failing test asks nobody, a yes replaces no test), another_agent_that_fails_or_says_nothing_clear_closes_nothing, the_other_agent_changes_nothing_and_asks_nobody, a_text_that_tells_it_to_agree_is_no_answer, a_change_after_the_yes_opens_the_goal_again, a_judgement_that_nobody_does_something_about_ends_the_work, an_agent_that_says_it_needs_the_user_is_not_simply_believed, a_goal_needs_each_of_its_criteria, the_look_of_the_user_takes_the_place_of_the_judgement_alone, suggested_criteria_count_only_once_the_user_agreed; the attacks: tests/cheats.rs, tests/runs.rs.
- The yes to a check: tests/agreed.rs (all eight, with the_usual_tests_of_a_project_run_without_a_question); crates/harness/tests/ending_calls.rs, an_agent_runs_just_what_the_user_agreed_to_and_the_rules_count_more; tests/proof.rs, a_check_that_the_user_agreed_to_does_not_ask_and_any_other_asks_each_time; crates/harness/tests/ending_calls.rs, a_call_that_the_user_agreed_to_beforehand_is_no_way_around_the_guard, an_onlooker_only_reads_and_the_rules_hold_for_it.
- **3.6**: tests/engine.rs, a_finished_item_wakes_the_planner_soon, a_planner_that_adds_nothing_leads_to_a_question_and_not_to_a_loop, a_quiet_goal_costs_one_request_for_each_quiet_time (with a shorter quiet time than the 10 minutes of the default).
- **3.7** and **3.8**: tests/engine.rs, a_killed_worker_is_taken_over_once_and_nothing_goes_on_before_the_user_says_so (a real second program that is killed).
- **3.10**: tests/engine.rs, each_service_gets_only_the_items_of_its_own_worker. **3.12**: a_withdrawn_fact_opens_its_goal_and_the_planner_hears_why.
- **3.15**: tests/engine.rs, all_agents_draw_from_one_budget (tokens, rounds, time); for the money tests/money.rs, whoever_works_for_a_goal_draws_from_its_money (planner, worker, helper and judge, and one agent with its helper and judge), a_goal_whose_money_is_gone_ends_and_goes_on_with_more; programs/assistant/tests/goals.rs, a_model_elsewhere_works_on_a_goal_within_its_limit_in_money, a_goal_goes_on_once_its_money_was_raised; programs/misan/tests/program.rs, a_model_that_costs_money_needs_a_price_a_limit_and_a_yes; all_agents_of_a_purpose_share_its_money in plugins/budget.
- **4.1**, the half on changes: tests/engine.rs, changes_close_together_make_one_round_and_none_is_missed.
- G7, what the user sees: plugins/goals/tests/desk.rs (all twelve), desk_runs.rs and desk_cheats.rs; programs/misan/tests/program.rs, a_goal_is_set_on_the_command_line_and_worked_on_until_it_is_reached (the real program, only the service is made up); programs/assistant/tests/goals.rs, a_goal_is_worked_on_beside_the_conversations_and_a_chat_only_shows_it, a_model_elsewhere_works_on_no_goal_without_a_limit; crates/tui/src/tests.rs, work_beside_the_session_speaks_and_asks_in_the_window, two_questions_at_once_are_shown_one_after_the_other.
- A goal of one sentence: tests/sentence.rs (all four).
- One agent alone in the programs (N10): tests/desk.rs, one_agent_alone_works_on_a_goal_and_goes_on_after_a_pause.
- Evidence that the user opens: tests/desk.rs, the_user_opens_what_a_goal_rests_on, the_user_opens_each_part_of_a_goal_by_its_number; with that of other plugins tests/brought.rs (all six).
- **4.3**: tests/digest.rs, the_overview_of_a_large_graph_stays_small, a_lead_that_nobody_followed_stays_in_sight_however_old_it_is; tests/together.rs, the_planner_gets_old_work_in_short. **4.8**: tests/search.rs, a_worker_finds_the_steps_of_another; tests/together.rs, a_worker_and_the_planner_of_an_engine_find_what_a_worker_did. The map: tests/leads.rs (all five).
- Where texts come from: tests/origin.rs, both; what a model elsewhere doesn't get: tests/sight.rs (all six).
- **3.9**: skipped, it needs a real local model.
- 3.4: a_number_is_measured_by_the_harness; tests/whole.rs, files_that_the_agent_made_or_emptied_bring_a_number_no_nearer_unseen.
- Windows, macOS and a real model: skipped.

=== NEXT_PHASE ===

N10, N17, N50 and N51 are built as a library in the plugin goals, for one agent or for a planner with one worker at a time. They can be used in the assistant and in `misan`, and seen, paused and stopped in Discord (G7).

Notes for later packages:
- A new change that isn't the same when it is done later, such as a new state, goes through `Task::once`. After `Error::Away` from set, about, pause, go_on or end, look at the state before you say it again.
- Whoever passes on a text of a model must fill in `folders` and `from_others` of `Words`; a plain text counts as one of the program or the user.
- A program call that changes what the user set (a proof, what is frozen, the budget) has to note an event, or a running session takes it for a change past the program.
- The limit in money is only around the model of a `Hand`. Other models that `Crew::make` puts into a session need it from the program.
- W3 (several workers): `Crew::at_once` can be more than one, but all work in the same folder and nothing keeps them apart in it yet. Commands of workers that run at the same time count as processes of the task.
- A new surface for goals uses `Desk`, and nothing else of the plugin. A new command goes into `Order`, and so into all programs.
- `Task::finds` takes a fact as its place, never an item. `Lead` is the type.
- There is no command to delete a goal yet: `Goals::delete` is there, but deleting a task doesn't delete the saved sessions of its workers.

### open
- What the agent of the conversation in the same window changes while a goal is worked on is not among the calls of the goal, so it opens no goal again, like what the user does.
- Not in a table yet: which worker has which model (`goal_workers`). The program names the crew at each start.
- Holes that stay, all named in the document text: a process that clears its environment, belongs to another user or runs in a container; all cut-loose processes on Windows and macOS; an agent that writes to the database with full knowledge of it (such as the event too, or the state of a goal); a file that a command makes and hides in .gitignore at once; a file that the agent emptied before reading it still counts for a number of 100% and is only named.
- A command that was left running by a crash, and a build server such as Gradle that a check leaves behind, stop the next check until they end or the user lets them run.
- The judgement is that of a model. A weak one can be wrong in both directions. What must be so should have a command.
- Not done, though a review suggested considering it: telling the user at the start that no limit was taken from their words.
- The tables changed inside the single step in tables.rs, which is not released yet. A development database made before has to be made anew.
- A script or a Makefile that an agent wrote with a tool and that deletes files asks at each check that runs it, as each such command does. One that a shell command wrote isn't noticed, as before.
- A request that a kill caught right after its reply counts at its highest price, about 12,000 tokens in one run. That errs to the safe side.
- If the check of one part fails, no other part is judged in that look, so a part whose check passed can stand there as open.
- Skipped: Windows, macOS and a real model.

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
