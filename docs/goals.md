# Goals

You set a goal, and agents work on it until it is really reached, a limit ends the work, or they need you. The plugin is
[plugins/goals](../plugins/goals), and `misan` and the assistant bring it.

In the window of `misan` (with `--sessions`) or of the assistant:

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

## Several workers

Without this, one model plans, works and judges, one item at a time. A file says who does it instead. For `misan`, name it with `--crew FILE`. The assistant
reads `crew.json` in its home when it starts.

```json
{
  "models": {
    "small": { "model": "qwen3-8b", "url": "http://127.0.0.1:8080/v1", "window": 32000 },
    "strong": { "model": "big-1", "url": "https://api.example.com/v1", "key_env": "EXAMPLE_KEY", "window": 200000,
                "dollars": { "input": 3, "cached": 0.3, "output": 15 } }
  },
  "workers": ["own", "small", ["strong", "small"]],
  "manager": "strong",
  "at_once": 3,
  "local_at_once": 2,
  "containers": { "image": "alpine:3" }
}
```

Each part can be left out.

| Part | What it says | Without it |
|---|---|---|
| `models` | Models by names of your own. Without `url` it is Claude through its own API, if the program was built with that. `key_env` names the variable with the key, never the key. `max_output` is the longest reply (default: 8,192 tokens) | only `own`, the model of the program, and in the assistant `cloud` if you set one in `cloud.json` |
| `workers` | One for each name. The same name twice is two workers. A list is an order: the next one takes over while one can't be asked | `own` |
| `manager` | This model plans, and looks at each result before it counts. What it turns down goes back with the reason, three times at most. Then the plan has to change | nobody looks at a single result |
| `planner` | This model only plans. There is a planner or a manager, not both | `own` |
| `judge` | This model says at the end whether the goal is reached | whoever plans |
| `at_once` | How many work at the same time | all workers |
| `local_at_once` | How many models on this computer are asked at the same time. The others wait for a place | what the server says that it has room for, as llama.cpp does, or else 1 |
| `containers` | The workers and the checks run commands in containers with this image, which you fetch yourself, such as with `docker pull alpine:3`. `"network": true` gives a network to all of them | their commands ask, as they always do |

**Models at a service** get what the goal needs of the project, so each of these comes first:
- its service is cleared for the project: `misan clear api.example.com DIR --sessions DIR`, or `misan-assistant clear api.example.com DIR`. An agent can't
  do that. Whoever then reads in a folder that isn't cleared asks this service nothing more, and doesn't see what others read there
- its price in `dollars` for a million tokens, and a limit for the goal, such as `--money 5`. All models of a goal draw from that one limit. A computer
  that you name with `--local-only` costs nothing
- your yes, after you saw who gets something

**One worker** is reached by its number, which `/goal show 1` has: `/goal pause 1 worker 2`, and `go` and `stop` the same way. The others go on. That
works in the program that works on the goal. If a question to you waits, only that one item waits.

**For one goal** you can say more in lines of their own, or as options such as `--network`: `network` gives its containers a network, and then their
commands ask, and `outside` lets its workers do without containers, such as for programs of Windows, since containers run Linux.

**Limits.**
- All workers share the folder of the project. Commands in containers take turns there, so several workers with long commands are hardly faster.
- `--crew` has to be named again after a restart, and a worker that you paused or stopped is so only until the program ends.
- What a container sends over a network is not recorded.
- All containers of your programs share three quarters of the memory that Docker has. Programs of another user don't know of them.
- One agent alone (`alone`) works outside of containers and has no order of models.

## How it works

**What is kept.** `plugins/goals` keeps the user's goals in the shared database (`Base::shared`): tasks in a queue, and for each a graph of goals, work items, facts, hints and digests, with a map of the things that they are about, only as pointers and checksums. The database itself refuses a state that a kind can't have, a link into another task, a change to the proof of a goal, and any change to a task that has ended. A work item belongs to one worker for a time that they renew, and is free again when that runs out. After three workers who were not heard of again it is blocked. A change that was saved, but whose answer got lost, is known by its mark when it is tried again, so it undoes nothing that others did since. A task whose program is gone is paused until the user goes on with it. What a check, a number or the other agent had proven is open again then, also for other tasks in the same folder, since the last check can have changed files. A paused task keeps its room as long as a worker still is at an item.

**One call for a session.** `Goals::mode(run)` gives a session all that belongs to a goal: the tools of the agent, the limits of the user, the saved calls that facts rest on, the frozen files, the proof of each goal and the budget. The program starts the session with the configuration of `Mode::prepares` and calls `Mode::work`. It must not use `Proofs::watch` in the same session, or each check runs twice. `Mode::new(run, proof)` takes a proof of the program's own and brings no tools, limits or saved calls.

**Criteria.** A goal can hold a list of them, each with a proof of its own: what has to be so for the goal to be reached, in your words or in ones that you agreed to. All of them have to be proven for the goal. `suggest_criteria` has a model suggest some, with commands or numbers where possible. That is only data for the program: nothing counts until you agreed to its exact words and the program puts it into the new task. No agent can add, change or drop one later. A goal without any works too.

**How a goal closes.** `proof.rs::close` is the only place that sets a goal to proven, and no tool of a model leads there. A goal needs two things: its own proof with that of each criterion, and that another agent judges it to be reached. Neither stands in for the other. There are four proofs:
- **Check**: the harness runs the exact command of the user when the main agent ends its turn and no item is open, or when the agent says with GoalDone that a goal is reached. Your setting the goal is your yes to these runs (see below); what a rule refuses or always asks about, it still does. It passes only if it ran, exited with 0 within its time (10 minutes at most), ran in the folder of the task, and no call that may change files came since it began. A check that was refused, cut off or never ran is no pass.
- **Measure**: the harness lists the files that fit a pattern and counts those that were read whole and are unchanged since. It counts after all checks of the same look. Files that were there when the goal was set stay in the count, also if they are hidden by .gitignore. One that is gone counts as missing, unless it was read as it was at the start. The share has to be reached among the files of the start as well as among all, so files that an agent adds don't bring it nearer. Files that are new or have other words in them since the goal was set are named in the result and in the report: a file can have been read only once there was little left in it.
- **Look**: only the user says it, through `Task::looked`. Their yes makes the judgement of the other agent needless, for this goal and any other. Their no holds against that agent until something was changed.
- **Judged**: no test or number shows it, so only the other agent judges it. The report, the graph and the overview say so.

**The other agent** (`assess.rs`). It is asked once all checks and numbers of a look are fine, never before. It is a session of its own that begins with nothing but your words, what the checks brought, the work items with the reason for each that was dropped or came to no end, what was found and nobody followed, the last runs of tests as the harness saw them (whether they failed, still ran, or are older than the last change), what was changed, the facts with their calls, and what the working agent says, marked as a claim. If your goal names a plan in the project, it reads that and judges by its points. What a test printed has a mark before each line, so that none looks like a word of the harness. It can look for itself with Read, Glob, Grep and GoalLook, and can't change or start anything or ask you (`Onlooker` in the base: the rules, closed folders, plugins, the record and the budget hold for it as for any helper, and it counts under the role `judge`). It answers in a fixed form with a code that is made anew each time, met or not met with a reason for each criterion and goal. A text that was there before can't hold that code, so none in a file or by the working agent passes for an answer. An answer that is unclear, contradicts itself or leaves something out is asked for once more, and then counts as none. None is no yes: the goal stays open and you are told why. If it says "not met", the reasons go to the agent that works. A change to the files after its yes opens the goal again, as for checks. Its model is that of the session unless the program sets another (`Config::judge`).

**Your yes to a check** (`Goals::agree`). Setting a goal in person is your yes to exactly the text of its checks, with that tool and in the folder of the task, until the goal ends or the program does. It covers the runs of the harness and the same call by the agents of the goal, in the foreground. If one character or the folder is another, or if it is to run in the background, you are asked as ever. A rule that refuses or asks, a closed file, something that you declined before and a deed that always asks still win. If the check runs a file that an agent of this goal wrote with a tool, also one that works beside it, or by way of your own script, and something that you declined stands in there, or it is a script for a shell with a deed that always asks, you are asked. What a program in another language does isn't seen, nor a file that a command wrote. The yes is kept in no file and no table. After a restart it holds again once you go on with the goal.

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
- **An item that came to no end** (blocked, out of steps, stopped) keeps the goal open until the planner opens it again, puts another in its place or drops it with a reason. If it does none of that, you are asked. Only your own word that you looked and it is reached counts more.
- **Several workers** (`pool.rs`) take open items as soon as they are free, and none goes to two of them. Who asks a model on this computer needs one of the places
  for that. It gives its place away while a question to you takes longer than 10 seconds.
- **A manager** (`manager.rs`) looks at each item that was handed in, in a session of its own with a coded answer as that of the judge. Only then it counts. An
  answer that is not clear is no yes, and after a restart it looks anew. Its looks are no rounds of the budget, but cost tokens, time and money as all else.
- **An order of models** (`plugins/failover`) asks the next one while the first can't be asked, and never one that may not see what was read. You are told once.
  If none is left, the work waits. A refusal, such as by a limit in money, is not passed on.
- **Containers** (`plugins/containers`) take the place of the tools for files and commands. The checks run there too, as `Bash`, also on Windows.
- **The proofs** are looked for when no item is open and the planner adds none, in a session that asks no model but the one that judges. What is missing goes to the planner once. If it adds nothing then, you are asked. Three looks in a row that fail with nothing done in between end the task as blocked, and six that say the same but for the time that something took. Who works in the last round comes to an end, and that is looked at too.
- **Questions** reach you one at a time, with the name of who asks. What you declined in one session is refused in the next as well, also in the one that judges.
- **After a crash or a restart** no model is asked until you say to go on. The item then goes on in its saved session, and no call runs again that was finished.
- **A model that is away** is waited for (1, 5 and 15 minutes), also the one that judges. Items that are planned go on while the planner is away. One that may not be asked, or has no key, ends the task as blocked, with its name and the reason.
- **Pausing** stops each session before its next call. The item goes on in the same session later.
- **One worker at a time**, and one model on this computer at a time (`Crew::at_once`, `Crew::local_at_once`).

**One budget for all** (`meter.rs`). All agents of a task draw from the same tokens, rounds and time: the agent or the planner and workers, their helpers, and the one that judges. It is added up in the database, a sum for each program that works on the task, so it holds in several programs and after a restart. Before a request goes out, room for it with its longest answer is taken in the same step in which it is looked up what is left, so two can't take the same. A program that is gone gives its room back after a minute; what it had under way counts as used. Two programs that work side by side count their time twice, two agents in one program once. **Money** is the fourth part, through the interface `Money`, which the programs fill with `plugins/budget`: every request for a goal, whoever asks, goes through `Paid::for_purpose("goal 7")` and counts for the month as well. A model that costs money (`Hand::paid`) is refused at the start if the goal has no limit for that. Once a request doesn't fit any more, the goal ends as out of budget and says so, though a smaller request might still fit. `Mode::pays` does the same for one agent.

**What the user types** (`desk.rs`). `Desk` is the one place for that in all programs: each only passes on the text (`Desk::command`) and shows what comes back. A program that works on goals brings a `House`: who works in a project, and a way to tell the user something. Without one, goals can only be shown, paused and stopped. What runs without a question is shown: your own command counts as you typed it, and going on with a goal is your yes to its checks again, which stand in the answer. What a model suggested, a service on another computer, a goal of another folder and a command with signs that nobody sees are shown first, and nothing begins before you say so after that. `show N` lists the items with their states, `show N all` gives all that was done and found, also what was dropped or withdrawn, `show N #12` one part with what it rests on, and `evidence N` what the checks printed, what the judge said, and the facts with their calls. These need a program that works on goals: a chat gives only `show N`. After a start of the program nothing begins by itself, also no goal that still waited for its turn. One goal is worked on at a time, in all programs on the same database. Questions of the agents come in the session that the window shows (`misan_tui::Apart`), one at a time, with the name of who asks (`Question::by`). An agent can't type here either: a command that starts `misan goal` or `misan-assistant goal` is refused by a rule, whatever the user allowed. When the program ends, the goal is paused.

## For programs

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

### What to know when you change it

- A new change that isn't the same when it is done later, such as a new state, goes through `Task::once`. After `Error::Away` from set, about, pause, go_on or end, look at the state before you say it again.
- Whoever passes on a text of a model must fill in `folders` and `from_others` of `Words`; a plain text counts as one of the program or the user.
- A program call that changes what the user set (a proof, what is frozen, the budget) has to note an event, or a running session takes it for a change past the program.
- The limit in money is only around the model of a `Hand`. Other models that `Crew::make` puts into a session need it from the program.
- A new surface for goals uses `Desk`, and nothing else of the plugin. A new command goes into `Order`, and so into all programs.
- `Task::finds` takes a fact as its place, never an item. `Lead` is the type.
- There is no command to delete a goal yet: `Goals::delete` is there, but deleting a task doesn't delete the saved sessions of its workers.

## What it can't do

- What the agent of the conversation in the same window changes while a goal is worked on is not among the calls of the goal, so it opens no goal again, like what the user does.
- Holes that stay: a process that clears its environment, belongs to another user or runs in a container; all cut-loose processes on Windows and macOS; an agent that writes to the database with full knowledge of it (such as the event too, or the state of a goal); a file that a command makes and hides in .gitignore at once; a file that the agent emptied before reading it still counts for a number of 100% and is only named.
- A command that was left running by a crash, and a build server such as Gradle that a check leaves behind, stop the next check until they end or the user lets them run.
- The judgement is that of a model. A weak one can be wrong in both directions. What must be so should have a command.
- A script or a Makefile that an agent wrote with a tool and that deletes files asks at each check that runs it, as each such command does. One that a shell command wrote isn't noticed, as before.
- A request that a kill caught right after its reply counts at its highest price, about 12,000 tokens in one run. That errs to the safe side.
- If the check of one part fails, no other part is judged in that look, so a part whose check passed can stand there as open.
