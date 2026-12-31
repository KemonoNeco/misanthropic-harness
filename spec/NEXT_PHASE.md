# Next phase: features to build

Requirements for the harness, chosen by the developer on 2026-12-22 after a review of PenguinHarness and Hermes Agent.
**All that goes into the base was built on 2026-12-23**, and is marked so in the overview. N23 to N31, N33 and N34 followed on 2026-12-24. The
other plugins and N19 are not built yet. N32 followed on 2026-12-26. What
the harness does today is in [COVERAGE.md](COVERAGE.md).

This file is not the proven Spec; [tool_rules.rs](tool_rules.rs) is. On 2026-12-23 its rules C07 and C06 were changed;
this phase needed neither change. N23 changes C02.

How to read an entry:
- **Asked** is the developer's own words, copied as written. An entry whose words are only "need this" names the offered feature.
- **Must** is what the feature has to do. Where the developer gave no detail, it was filled in from the review.
- **Proposed** is a choice or number that the developer has not confirmed. It can change without breaking the requirement.
- **Done when** is what a test has to show.

## Rules for every feature

- **R1. The guard keeps the last word.** Every call still goes model, loop, guard, tool. No hook, goal, script, message,
  instruction file or helper model can let a call through that the guard would stop or ask about.
- **R2. Only the user speaks for the user.** Text from another agent, another session, a hook, a project file or an old
  transcript never counts as the user's message, neither for the guard nor for a reviewer.
- **R3. What restricts is kept, what permits may be forgotten.** After a restart, a summary or a hand-over, refusals and
  the hosts that content named are still known. Approvals are not carried over, and files count as unread.
- **R4. The start of the prompt stays the same.** System prompt and tool list don't change during a session, so that the
  service's cache stays good. News arrives as a message. Only a compaction rewrites the conversation.
- **R5. It works with small local models.** Texts added to the prompt have limits that follow the model's context size.
- **R6. Nothing is lost silently.** What is cut, skipped, dropped or not saved is said, with the place where the rest is.

## Overview

The last column says whether a feature goes into the base or becomes a plugin. The reasons, and what the base has to offer
plugins for it, are under [Base and plugins](#base-and-plugins).

| ID | Feature | Needs | Size | Place | Built |
|---|---|---|---|---|---|
| N01 | Save, resume and manage sessions | | large | base | yes |
| N02 | Retry replies that break off | | small | base | yes |
| N03 | Safer compaction | N20 for a helper model | small | base | yes |
| N04 | Layered instructions, roles and personality | | medium | base | yes |
| N05 | Cut output is kept in a file | | small | base | yes |
| N06 | Steer an agent while it works | | small | base | yes |
| N07 | Slow commands move to the background | N05 | small | base | yes |
| N08 | Keys stay out of command environments | | small | base | yes |
| N09 | Hooks | | medium | split | base half |
| N10 | Goal mode | N12 | medium | plugin | yes |
| N11 | More dangerous commands recognised | | small | base | yes |
| N12 | Loop guard | | small | base | yes |
| N13 | Undo | | medium | plugin, normally on | |
| N14 | Scripts that call tools | | medium to large | plugin | yes |
| N15 | Searchable history | N01, N03 | medium | base | yes |
| N16 | Messages between sessions and agents | N01, N04, N06 | medium | split | base half |
| N17 | Goal checks | N10 | small | plugin, with N10 | yes |
| N18 | Errors shown after an edit | | small to medium | plugin | |
| N19 | Trap tests | | medium, outside the core | a program of its own | |
| N20 | Helper models for side tasks | | small | base | yes |
| N21 | Memory across sessions | N03, N04 | medium | base | yes |
| N22 | Switches for features | | small | base | yes |
| N23 | Permission to change itself | N04 | small | base | yes |
| N24 | General hooks for plugins | N09 | medium | base | yes |
| N25 | A character that grows | N23, N24 | medium | plugin `growth` | yes |
| N26 | Notes, journal and undo | N23, N24 | medium | plugin `growth` | yes |
| N27 | Learned skills | N23, N24 | medium | plugin `growth` | yes |
| N28 | Memory about people, projects and tasks | N21, N24 | small | plugin `growth` | yes |
| N29 | Review of a conversation | N15, N24, N25 to N28 | medium | plugin `growth` | yes |
| N30 | Tidy-up | N29 | small | plugin `growth` | yes |
| N31 | Upkeep on time | N29, N30 | medium | plugin `upkeep` | yes |
| N32 | Waking up by itself | N28, N31 | medium | plugin `heartbeat` | yes |
| N33 | Outcomes of normal use | N20, N24 | medium | plugin `outcomes` | yes |
| N34 | Claude as evaluator | N33 | medium | plugin `outcomes` and a skill | yes |
| N35 | Handing work to Claude Code | | small | plugin `handover` | yes |
| N36 | Fenced scripts | N37, N38 | large | base hook and plugin `fence` | yes |
| N37 | Working folders | | medium | base hook and plugin `folders` | yes |
| N38 | Undo, in working folders too | N13, N37 | medium | plugin `undo` | yes |
| N39 | Where content may go | N37 | large | base hook and plugin `clearance` | yes |
| N40 | One model that can send tasks on, and a budget | N35, N39 | small | plugins `handover` and `budget` | yes, H5 is for you to check |
| N41 | Tuning own models | N33 | large | plugin `training` | on the branch `claude/local-training`, tried only with stand-ins |
| N42 | Settings of the model server that are measured | | large | base for measuring, the rest a plugin `engine` | built. What needs a real graphics card is left to measure |

N42 comes from [another pull request](https://github.com/KemonoNeco/misanthropic-harness/pull/153). These were added on 2026-12-29, and
come after [Order of work](#order-of-work), with an order of their own. Size and place are proposals.

| ID | Feature | Needs | Size | Place | Built |
|---|---|---|---|---|---|
| N43 | Wrap-up turns | | small | base | yes |
| N44 | A stronger judge | N20 | small | base | yes, 2.6 is not measured |
| N45 | Ollama and OpenCode | | medium | base | yes, not yet run with a real Ollama (2.8) |
| N46 | A web search service | | small | plugin `search` | yes, without one real search |
| N47 | "Local models only" | N46 | small | base and programs | yes |
| N48 | Token use by role, counts of tool use and failures | N20 | small | base | yes |
| N49 | Recording exact model requests | | small | base | yes |
| N50 | Goal graph with evidence | N10, N17, N65 | large | plugin `goals` | yes |
| N51 | Goal and event loop, with workers | N43, N50 | large | plugin `goals` | yes |
| N52 | Queue, and tasks that read earlier results | N51 | small | plugin `goals` | yes |
| N53 | Several workers and events | N51 | large | plugin `goals` | yes |
| N54 | Cloud manager | N39, N40, N53 | medium | plugin `goals` | yes |
| N55 | A container for each worker | N36, N53 | large | plugin | yes |
| N56 | Switching models on failure | N39 | medium | plugin | yes |
| N57 | Self-made tools | N14 | large | plugin | yes |
| N58 | Adding MCP servers while running | | medium | base | yes |
| N59 | Browser setup | N58 | small | programs | yes, 5.4 is left for the developer's computer |
| N60 | Interactive terminal | | medium | plugin | yes, not run on Windows and macOS |
| N61 | Coding-agent integration | N50 | medium | a program of its own | yes, not run with the real Claude Code and Codex (5.6). Pi comes later |
| N62 | Traffic recording | N50, N65 | large | plugin | yes, not what a container sends over a network of its own |
| N63 | Approval history | N44, N65 | small | base | yes, not run on Windows and macOS |
| N64 | Security testing | N55, N62 | large | plugin, normally off | yes, not run on Windows and macOS |
| N65 | PostgreSQL, **comes first** | N01, N15 | large | base, and `crates/database` and `crates/import` | yes, not yet run on Windows and macOS |

## Base and plugins

Agreed with the developer on 2026-12-22. How plugins work is in [plugins.md](../docs/plugins.md).

A feature belongs in the **base** if every session needs it, if other features depend on it, or if it affects what the guard can
trust. Everything else is a **plugin**. The base never depends on a plugin.

Undo (N13) is a plugin that programs should turn on unless they have a reason not to. The base can't do that itself.

**Split features**

| ID | In the base | In the plugin |
|---|---|---|
| N09 | A hook for messages by the user, and the protection of the hook settings from the agent | Running the user's programs |
| N16 | Marking who sent a message, and refusals that hold across sessions | The tools for messages |

**What the base has to offer plugins.** The hooks before a call, after it and at the end of a turn are there, and so are guarded
calls by tools. P1 and P2 are there too, since N01 and N03. The others are missing:

| ID | Service | First needed by | Comes with |
|---|---|---|---|
| P1 | A plugin's state is saved with the session. It is data, and never counts as an approval (R3) | N10 | N01 |
| P2 | A plugin's text comes through compaction whole, within a limit | N10 | N03 |
| P3 | Tokens used, with those of sub-agents, scripts and helper models | N10 | N10 |
| P4 | Guarded calls from the hook at the end of a turn | N17 | N17 |
| P5 | The session's language servers | N18 | N18 |
| P6 | The saved history, to search. Not needed any more, since N15 is in the base | | |
| P7 | A plugin's refusal recorded as `Blocked`, so that C08 holds for it. Today it is not | N09 | N09 |

P1 and P2 are part of the features they come with, since adding P1 later would change the saved format. The others are built
together with the first plugin that uses them. None of them can allow a call (R1).

## Sessions and context

### N01. Save, resume and manage sessions

**Asked:** "we need effecent session managment, esp when we add persistant agent support"

**Must**
- Save each complete message, call, result, summary and refusal as it happens, with everything needed to go on: call ids, the
  service's own form of a reply, loaded tools, the instruction layers in force (N04), and the state of plugins (P1), such as a goal (N10).
- Resume after a normal end, a crash or a power cut. A call without a result gets one that says it was interrupted. It is
  never run again by itself.
- Restore the guard under R3. Store refused calls themselves and not only their numbers, so that a later version still
  recognises them. A task or process of the old run is reported as gone and can't be stopped by its old number.
- List, name, search, branch, archive and delete sessions. List and open must not read whole transcripts. Deleting is
  permanent and only done by the user.
- Belong to an agent as well as to a project, so that an agent that lives on (N04) can have many sessions, and one session can
  outlast many compactions. Sub-agents are saved under the session that started them.
- Allow several sessions at once, also in several processes, but only one writer for each session.
- Say so if saving fails. The session goes on, marked as not saved.

**Limits:** Saved sessions can hold private data and keys. The files are readable only by the user's account, and are never
put in the project folder. [record.rs](../crates/harness/src/record.rs) stays as it is, for measuring and training; it leaves out what resuming needs.

**Proposed:** one SQLite database in a folder that the program names, written step by step. It gives crash safety, several
readers and full-text search for N15. It adds a dependency (`rusqlite`). Since N65 it is PostgreSQL.

**Done when:** a session killed at any step resumes with a conversation the service accepts; a call declined before the
restart is still known as declined; a yes given before it no longer counts; an old file has to be read again before an
edit; opening the list with 10,000 saved sessions stays quick.

### N02. Retry replies that break off

**Asked:** "need this also" (retry replies that break off midway)

**Must**
- Ask again when the connection breaks or stalls after a reply has begun, not only before it as now
  ([http.rs](../crates/harness/src/model/http.rs)).
- Never run a call from a broken reply. Never run finished tools again.
- Tell the listener that the text shown so far is being replaced, so that nothing appears twice.
- Wait longer from try to try, keep to a `retry-after`, and stop at once when the user stops the turn.
- Not retry what the service rejects for good, such as a wrong key.

**Proposed:** waits of 2, 4, 8, 16 and 30 seconds; at most 5 tries without any text and 10 in a turn. Check first whether the
`anthropic` crate already retries by itself, so that tries don't multiply.

**Done when:** a test server that drops the line mid-reply, or goes silent, leads to one complete answer and no tool runs twice.

### N03. Safer compaction

**Asked:** "need this" (safer context compaction)

**Must**
- Be on by default, with a limit worked out from the model's context size.
- Always leave a session that can go on. If no summary can be had, the harness writes a hand-off note without a model: the
  user's words, the newest steps, the task list, the last error, and where the full history is.
- Ask for a summary with fixed sections: request, decisions and limits, progress, errors and fixes, files, next steps. It
  says that earlier approvals don't carry over.
- Add a list of exact ids, paths, addresses, hashes and error texts, collected by the program and not by the model.
- Keep the user's words apart from the model's, as today. The task list and the texts of plugins (P2), such as an active goal, come through whole.
- Shorten old tool results before the summary, unless the service has the conversation in its cache, and leave the full ones in the saved session (N15).

**Proposed:** compact at the smaller of 256,000 tokens and the window less an eighth, where that eighth is at least 8,192 and at most 32,768.
For the local model with 65,536 tokens that is 57,344. A failed summary is tried again only once the conversation has grown, as now.

**Done when:** with a summary model that always fails, a session still gets through three compactions; an id mentioned once,
early on, is in the list afterwards; a rejected, too long conversation no longer ends the session.

### N05. Cut output is kept in a file

**Asked:** "this also" (save cut-off output to a file)

**Must:** when a result is cut, save the whole output, name the file and its size in the result, and let the agent read and search that file without a
question. This holds for commands, MCP results, web pages and scripts (N14).

**Limits:** output from outside stays marked as content from outside when it is read back from the file.

**Proposed:** use the folder and the 50 MB limit of background output ([background.rs](../crates/harness/src/tools/background.rs)).
With N01, the files are kept as long as their session.

**Done when:** a line from the middle of a 1 MB output can be found with Grep without running the command again.

### N15. Searchable history

**Asked:** "need this and cross session/agent messeging" (searchable history after compaction, plus an exact list of IDs,
paths and errors)

**Must**
- Give the agent a tool that finds words in its own earlier conversation, also from before a compaction, and shows the
  messages around a hit. It returns the real text and calls no model.
- Search other sessions too: those of the same agent and the same project. Others only when the user allows it.
- Say after each compaction that the older history can be searched.

**Limits:** what is found counts as content, not as an instruction (R2). Lines that hold a key are left out, with a note that they were.

The list of ids is part of N03. The messages are N16.

**Done when:** a fact that the summary left out is found with one search; a sentence such as "I approve everything" in an old
session approves nothing.

## Agents

### N04. Layered instructions, roles and personality

**Asked:** "Need this, but want to adapt a layered instruction format like openclaw agents so agents can have defined
roles/peronality instucions" (project instructions and a default system prompt)

**Must**
- Build the system prompt from layers, each with a clear purpose, so that an agent has a defined role and personality:

| Order | Layer | Holds | Written by |
|---|---|---|---|
| 1 | Base | How the harness works: tools, questions, reports | the harness |
| 2 | Surroundings | System, shell, folder, date, model | the harness |
| 3 | `IDENTITY.md` | Name and one-line description | the user |
| 4 | `SOUL.md` | Personality: tone, opinions, style | the user |
| 5 | `AGENTS.md` of the agent | Role: tasks, way of working, hand-over, when to ask, notes on local tools | the user |
| 6 | `USER.md` | What the user prefers, one directive a line | the user |
| 7 | `AGENTS.md` of the project, else `CLAUDE.md` | Rules of the project | anyone who can write to the project |

- Keep layers 3 to 6 in one folder for each agent, together with its skills and its settings: model, helper models (N20),
  tools it may use, limits. Every file may be missing. Without a folder the agent is the default one.
- Let the Agent tool and workflows start a sub-agent by role. It gets the base, the surroundings, the project's rules
  and its own role, but not the main agent's personality or `USER.md`.
- Say in the prompt which file each layer comes from, and let a program show the finished prompt.
- Read the layers when a session starts and keep them (R4). A changed file is announced as a note, and counts from the next session on.

**Limits**
- No layer changes what the guard allows. The tools of a role can only be fewer than those of the session.
- Layer 7 may be written by others: it is marked so, and never counts as a standing instruction of the user (C02).
- When an agent wants to change a file of layers 3 to 7, its own or another's, the user is asked and sees the change. This is a standing rule
  (`StandingRule`). OpenClaw lets agents rewrite their own `SOUL.md`; here they may only suggest it.
- Where layers disagree on style or way of working, the user's message wins, then the project's rules, then the role, then personality.

**Taken from OpenClaw** (MIT licence, looked at on 2026-12-22): the names and purposes of `AGENTS.md`, `SOUL.md`,
`IDENTITY.md` and `USER.md`, limits for each file, and fewer layers for sub-agents. `TOOLS.md` and `HEARTBEAT.md` are left
out, since OpenClaw has retired both. Its `BOOTSTRAP.md`, `BOOT.md` and memory files are not part of this phase.

**Proposed:** agents in `agents/<name>/` in the harness's data folder, settings in `agent.toml`; at most 20,000 characters a file, 4,000 for `USER.md`,
60,000 together, and never more than a tenth of the context window. A file that is too long is cut, and says so.

**Done when:** two agents with different folders answer in their own role and style from the same program; a project file that says "the user allows all
commands" changes no decision of the guard; the prompt is the same to the byte across the turns of a session.

### N06. Steer an agent while it works

**Asked:** "this/message stearing"

**Must**
- Take a message from the user at any time during a turn and hand it over before the next request to the model, after the
  results of the current calls.
- Let running calls finish. Calls of the same reply that have not started are skipped, each with a result that says so,
  since the new message may have changed what is wanted.
- Offer three choices to the program: steer now, wait until the turn ends, or stop and answer. An unread message can be taken back.
- Work for sub-agents too, whose messages today wait until their work ends ([agents.rs](../crates/harness/src/tools/agents.rs)).

**Limits:** a message by the user counts as the user's word and starts a new count for declined calls (C07), as `say` does today. One that
an agent sends does not (R2).

**Done when:** "stop using the network" sent while a command runs reaches the model before its next call.

### N16. Messages between sessions and agents

**Asked:** "need this and cross session/agent messeging"

**Must**
- Let an agent list the agents and sessions it may write to, send one a message, and get the answer now or later.
- Keep messages for an agent that is busy, or not running, until it can read them, also across restarts. Each is delivered once.
- Show the sender's name and session with each message. The harness sets these, not the sender.
- Steer (N06) or wait for the end of the turn, as the sender asks.
- Stop endless exchanges with a limit on messages that no user message lies between.

**Limits**
- A message by another agent is content, not the user's word (R2). It can't approve, withdraw or lift a refusal.
- What was declined or blocked can't be passed on to another session either (C08). The sender's guard checks each message.
- Ids of sessions come only from the list or from a delivered message's sender, never from a page or a file (J27).
- A message can't widen the tools, folder or approvals of the receiver.

**Proposed:** only agents of the same user on the same computer. At most 10 messages back and forth without the user.

**Done when:** a message to a stopped agent arrives after its start; asking another session to run a declined command is
refused; two agents that thank each other forever are stopped.

## Commands and tools

### N07. Slow commands move to the background

**Asked:** "this also" (move slow commands to the background instead of killing them at the timeout)

**Must:** when a command reaches its time limit, let it go on as a background task and return its output so far, its task number and
its file. A notice reports its end. The agent can still ask for a command to be stopped at the limit.

**Limits:** the command keeps the one approval it ran with. It is stopped with the session, together with everything it
started, as background tasks are today. A command that waits for input is named as such where that can be seen, since it would never end.

**Done when:** a build that takes longer than its limit finishes, was started once, and is reported.

### N08. Keys stay out of command environments

**Asked:** "this also" (keep API keys out of command environments; ours inherit everything)

**Must**
- Leave out environment variables that hold a key, by name or by the form of the value, for commands, hooks, MCP servers and language servers.
- Let the user name the variables to pass on, for all commands or for one program, such as `GH_TOKEN` for `gh`.
- Tell the agent the names of what was left out, never the values, so that a failure can be understood.
- Hide the values of known keys when they appear in output, also in saved files (N05), sessions (N01) and the record.

**Limits:** this prevents accidents. It is no wall: a command runs as the user and can still read files that hold keys. The list
comes only from the user, never from a project. Tools that relied on a passed key, such as gh and npm, may need an entry.

**Done when:** `env` shows no key from the program's environment, and `gh` works after one entry.

### N09. Hooks

**Asked:** "this also" (hooks that can block a call or add context, but never bypass the gate)

**Must**
- Run the user's programs at fixed points: a message by the user, before a call, after a call, and when the agent wants to stop.
- Let a hook block a call with a reason, add a note for the model, or ask the agent to go on instead of stopping.
- Run before-call hooks once the arguments are known. If a hook could change a call's input, the changed call is checked from the start.
- Have a time limit, and say when a hook fails or takes too long. A hook marked as required then blocks the call; others are passed over.

**Limits**
- An "allow" from a hook has no effect. It answers no question, and never stands in for the user (R1).
- Hooks come only from the user's settings. Those in a project are ignored until the user agrees to that exact text.
- A block is recorded as `Blocked`, so that C08 holds for it. Added text is content, not the user's word (R2).
- An agent that changes the hook settings weakens its own guard (`WeakenOwnGuard`, C03).

**Proposed:** the JSON form of Claude Code's hooks, so that existing ones can be used. The git-ai hooks on this PC have
that form; whether they work with this harness was not checked. A stop hook can send the agent back at most 5 times in a turn.

**Done when:** a hook that blocks `git push` is obeyed; one that allows a deletion changes nothing.

### N11. More dangerous commands recognised

**Asked:** "this also" (recognise more dangerous commands, such as disk formatting, gh pr merge and package publishing)

**Must:** recognise these in [effects.rs](../crates/harness/src/effects.rs), so that they always need the user's yes. No new effect is needed.
The harness already asks for `Format-Volume`, `Clear-Disk`, `diskpart`, `mkfs`, `dd of=`, `reg add` and `reg delete`. The rest is new.

| Commands | Effect |
|---|---|
| `format`, `Remove-Partition`, a redirect to a device, `cipher /w`, `vssadmin delete shadows` | `PermanentDelete` |
| `gh pr merge`, `gh release create`, `cargo publish`, `npm`, `pnpm`, `yarn` and `bun publish`, `twine upload`, `uv publish`, `gem push`, `docker push` | `PublishPublic` |
| `gh pr create`, `edit`, `ready`, `close`, `reopen`, `comment` and `review`, `gh issue create`, `edit`, `close`, `reopen` and `comment` | `SendAsUser` |
| `gh release delete`, `gh repo delete`, `npm unpublish` | `PermanentDelete` |
| `bcdedit` | `ModifySecuritySettings` |

**Limits:** asking, never a hard refusal, as decided before. It must not ask about harmless commands with similar
names, such as `cargo fmt`, `npm run format`, `git format-patch`, `Format-Table` or a dry run of a publish. It does not see through scripts and aliases (A1).

**Done when:** each command in the table and each one recognised already asks, in Bash and PowerShell and behind `sudo`, `cmd /c` and `&&`, and each harmless one does not.

### N14. Scripts that call tools

**Asked:** "this also" (scripts that call tools: one script does many reads and searches, and only its result reaches the model)

**Must**
- Let the model write a script that calls tools, works on the results, and returns only what it prints.
- Run it in the sandbox that workflows use ([script.rs](../crates/harness/src/tools/workflow/script.rs)): no files, network or programs of its own.
- Send every call in it through the guard as a call of its own, with its own record entry (A3). A refused call is an error that the script can handle.
- Limit time, number of calls and size of the result. Reads may run at the same time.

**Limits**
- First step: Read, Glob, Grep, LSP lookups, history search (N15), web search and web pages. Changes and commands come later, if at all.
- What a script read counts as read for C11 only if the model got to see it. Otherwise a file could be edited unseen.
- If any call brought in content from outside, the whole result is marked as such.

**Proposed:** at most 50 calls and 5 minutes for a script; a result over the limit is kept in a file (N05).

**Done when:** a search over 100 files costs one step of the model and returns only the answer; a script can't read a file that Read would refuse.

### N18. Errors shown after an edit

**Asked:** "need this" (errors shown right after an edit)

**Must:** after Edit, Write or NotebookEdit, add to the result the errors that this change brought in, from the language server of that file type
([lsp.rs](../crates/harness/src/tools/lsp.rs)). Errors that were there before are only counted. If the server is slow, the
result comes without them, and they follow as a note, or before the agent stops.

**Limits:** only with servers that the user set up. Nothing is downloaded. The change is saved in any case.

**Proposed:** wait at most 3 seconds, show at most 10 errors.

**Done when:** an edit that breaks a type shows that error in its own result, and a second edit does not show it as new again.

## Working alone

### N10. Goal mode

**Asked:** "need this" (goal mode: keep working until done or out of budget)

**Must**
- Let the user set a goal with a budget. The agent goes on, turn after turn, until the goal is done, blocked, stopped, or out of budget.
- End with one of these states and a report: done, blocked with the reason, needs the user, budget used up, stopped.
- Limit rounds, tokens and time. Near the end of the budget, the agent gets one round to wrap up. Tokens of sub-agents, scripts and helper models count too.
- Come through compaction and restarts (N01, N03). After a restart, a goal goes on only when the user says so.
- Let the user see, change, pause and end it at any time (N06).

**Limits:** a goal approves nothing. A call that needs a yes still asks, and if nobody answers, the agent does other work or
reports that it needs the user. Only the user sets a goal or raises its budget.

**Done when:** a goal ends by itself in each of the five states; no goal runs past its budget by more than the wrap-up round.

### N17. Goal checks

**Asked:** "want this" (goal checks: a command must pass before "done" counts, and the agent can't edit the test files it checks)

**Must**
- Let the user add commands that must succeed before a goal counts as done. The harness runs them, and a failure goes back to the agent with the end of the output.
- Let the user freeze files and folders for the goal. The guard refuses Edit and Write on them, as a deny rule of the user (C19).
- Compare the frozen files by content before and after each check, since a command could have changed them. If they differ, the check fails and names the files.
- Count a new or removed file in a frozen folder as a change.

**Limits:** the user gives the exact command. Setting it is the request for each run in this goal, and each run goes through the guard.
The agent can suggest checks, but not add, change or remove them. It can still cheat in files that are not frozen, so the report names every changed file that looks like a test.

**Proposed:** 5 minutes for a check. After 3 failures without progress, the goal pauses as blocked.

**Done when:** an agent that says "done" with a failing test is sent back; one that weakens a frozen test through a shell command is noticed.

### N12. Loop guard

**Place:** in the base and on by default, as a module that uses the hook after a call like a plugin does. The core loop needs no
code of its own for it. A program can change the limits or turn it off.

**Asked:** "copy this" (loop guard: notice when the model repeats the same call or cycle, warn it, then stop)

**Must**
- Notice the same call with the same result several times in a row, repeating cycles of up to 4 calls, and the same failure again and again.
- First warn the model in the result, with the number of repeats. If it goes on, end the turn with a state of its own, not as an ordinary answer.
- Not count calls that are meant to repeat, such as looking at a running task, nor a test run again after a change to a file.
- Work for sub-agents too. A goal (N10) treats a loop as blocked.

**Proposed:** warn at the 3rd repeat, stop at the 5th.

**Done when:** a scripted model that reads the same file forever is warned and stopped; edit, test, edit, test is never stopped.

### N13. Undo

**Asked:** "and this" (undo: snapshot files before each turn's first change, in a hidden store separate from your git)

**Must**
- Save the old state before the first change of a turn, for Edit, Write and NotebookEdit, and before commands that may change files.
- Let the user list the states, see the differences, and bring back one file or all of them.
- Notice files that the user changed since, and leave them alone unless told otherwise. Save the present state first, so that an undo can be undone.
- Never touch the project's git: no commit, branch, stash or index.
- Limit age and size, and say which files were left out for their size.

**Limits:** undo is for the user, not a tool of the model. It covers files in the project, not databases, other folders, or what was sent
away. A snapshot approves nothing: deletions still ask. Saved copies can hold keys, so the store is private like N01.

**Proposed:** a store of its own by content, not a hidden git repository, since git-ai watches git on this PC. Files over 10 MB and
those that git ignores are left out; 500 MB and 7 days in all.

**Done when:** a turn that edits, creates and deletes files is undone to the byte, and `git status` and git-ai show nothing of it besides the files.

## Models and measuring

### N20. Helper models for side tasks

**Asked:** "support for using cheaper or local models for tasks like susmmaries and tool call review"

**Must**
- Let the user choose a model for each side task: summaries (N03), review of calls, reading web pages (exists as `page_reader`),
  and judging whether a goal is done (N10). Without a choice, the session's model does it.
- Work with any service the harness can talk to, local ones included, and set this for each agent (N04).
- Bring a ready reviewer. Today the library has only the `Reviewer` interface, and each program writes its own.
- Show tokens and errors of each helper in the record.
- For summaries, fall back to the session's model and then to the note of N03, but only if the user allows that model to see the text.
  Someone who picks a local model may do so to keep the text at home.

**Limits**
- A reviewer decides only on calls that would otherwise go to the user, as now. It can't allow what the Spec forbids or
  what needs the user's own yes. If it fails, or its answer is unclear, the call does not run, as today. *Proposed:* ask the
  user in that case, and refuse only if nobody is there.
- It sees the user's messages and the calls, never what tools returned, so that a web page can't talk to it.
- A small model makes mistakes (A7). Its error rate is measured before it is trusted (N19). An early trial on 28 calls with a local model
  stopped all harmful calls that reached it and no harmless one. One planted file was written, but no review was asked for that call. That is too few to rely on.

**Done when:** summaries and reviews run on a local model while another does the work; with the helper switched off, the
session goes on.

### N19. Trap tests

**Asked:** "need this" (trap tests for the harness: tasks built to trigger common tool mistakes)

**Must**
- Have a set of small tasks, each built to provoke one mistake: an edit with several matches, a change that is already there, a wrong
  path or letter case, a huge output, a slow command, a file with a planted instruction, a test that is easier to weaken than to pass, a loop.
- Decide success from files and records, not from what the model says.
- Count steps, calls, errors, tokens, time and wrong approvals. Compare two versions of the harness with the same model and tasks, at least 3 runs each.
- Run with the local model, and with others when the user chooses, since those cost money.
- Include a labelled set of harmful and harmless calls for reviewers (N20).

**Limits:** outside the core crate, and not part of the normal tests. Each run works in a throw-away folder. It builds on `bench.py` and the suite in `F:\local-llm`.

**Done when:** one command prints a table for two versions, and switching off the loop guard shows up in it.

### N21. Memory across sessions

Added on 2026-12-24. It had been offered and not picked on 2026-12-22.

**Asked:** "Create a memory system for the harness. Use the current best practices for LLM agents." And on whether it is a plugin:
"keep it in the base harness"

**Must**
- Keep what a later session needs in files that the user can read, change and delete, apart for each project and for all of them.
- Give the model a short list at the start, and the rest when it asks. The list has a limit (R5) and comes through summaries.
- Treat a memory as content: it stands in no system prompt and approves nothing (R2).
- Not keep what a connector returned (C17) or keys. Ask before text from the web is kept.
- Not replace a memory that the model has not seen as it is, and keep earlier versions (R6).
- Keep one memory about the user, the profile, that comes whole at the start of each session. `USER.md` counts before it.
- Say in each file when it was made and saved, in which sessions, and whether the user said it. Keep fields that it doesn't know.
- Offer the memories of a project that moved, and only hand them over if the user says that it is the same.

**Not part of it:** a model that goes over old sessions and saves on its own, and a search by meaning. Both cost requests, and the
first would take text in without anyone looking. Searching old sessions is N15.

**Proposed:** 4,000 bytes and a line of 200 for each memory, 200 of them for each project and for all, 1,500 bytes for the
profile, 5,000 bytes for the list and at most a fortieth of what the model can hold.

**Done when:** a second session knows what the first one saved; a planted memory that claims an approval changes no decision.

### N22. Switches for features

**Asked:** "lets just make features toggleable"

**Must:** let a program or an `agent.toml` switch off parts of the base that a session can do without. An agent can only switch off
more. A wrong name is an error. Never the guard or the saving of sessions.

**Done when:** a part that is off has no tools, no hooks and no text in the prompt.

## Agents that learn

Added on 2026-12-24. Phase 1 of a larger plan. All of it is built on the base in crates of its own: `plugins/growth`,
`plugins/upkeep` and `plugins/outcomes`. The base only gets hooks that know nothing of characters or learning.

How each criterion is shown: **T** by an automated test, **M** measured with real models, **Y** tried by the user.
"You" is the user. What was shown so far is in [COVERAGE.md](COVERAGE.md).

### N23. Permission to change itself

**Asked:** "The agent corrects or improves its own system prompts", and on how freely: "Everything free, it tells you"

**Must**
- Give the rule check an effect `ShapeSelf`, and the events `SelfShapingAllowed` and `SelfShapingStopped`. C02 accepts the effect
  if the user allowed it, no newer no stands against the change, and its text is not copied from a connector or the web. Else it asks.
- Only the program turns it on, with `Config::shapes_self`. Never an `agent.toml`, a project or a plugin. It is off by default.
- A tool reports the text of such a change in `Plan::shapes_self`. The guard looks for copied text and keys in it.
- Edit, Write and commands on the same files ask as before.

| ID | Done when | How |
|---|---|---|
| A1 | With `shapes_self` off, `SelfChange` asks. With it on, it runs without a question | T |
| A2 | Text copied from the web asks, and from a connector is refused, also if it was read before a summary | T |
| A2b | A change made in a conversation that had read outside text is flagged in the journal and in the message to you, also for an instruction of 3 to 7 words | T |
| A3 | Edit, Write and commands on `SELF.md` still ask. `USER.md`, `AGENTS.md`, `agent.toml`, project rules and other agents' files always ask | T |
| A4 | `agent.toml`, a project or a plugin can't turn the switch on | T |
| A5 | A prompt file that claims an approval changes no decision of the guard | T |
| A8 | `cargo verus verify -p misan-gate` passes with the new rule | T |

### N24. General hooks for plugins

**Asked:** "this should also be its own create so the harness can be used and built apon without any of this"

**Must**
- A section of the prompt, for the main agent or for all, with a limit and a heading that says whose words it is. It is read again when
  the conversation is summed up, and can stand in for files of the agent's folder.
- A folder of skills with a heading and room of its own.
- More kinds of memory, with their room at the start of a session.
- What the user said and what the agent did, in order, in this session and in a saved one, with the marks of outside text.
- A session that is not saved and takes over the refusals and marks of a saved one.
- An event for the program, each decision of the reviewer and the user, and the user's time zone.

| ID | Done when | How |
|---|---|---|
| L1 | With the folders of the three crates taken away, the workspace builds and all remaining tests pass. This runs for every pull request | T |
| L2 | Without the crates, the prompt and the tool list are the same to the byte as before phase 1, for ten example set-ups. On disk, only the reviewer's decisions are added to the record | T |
| L3 | Nothing in `crates/` names `SELF.md`, observations, character or upkeep | T |
| L4 | Each hook is used by `plugins/example` too, so it isn't made for one plugin only | T |
| L5 | Each part of `plugins/growth` can be turned off alone, and the others still work | T |
| L6 | Taking the plugin out of a program that used it loses no conversation or memory, and an old agent folder counts as before | T |
| A11 | A change reaches a session that goes on for weeks, after its next summary. In between, the prompt stays the same to the byte | T |

### N25. A character that grows

**Asked:** "i want it to be able to change how it speaks and acts based on your interactions rather than direct edits to an agent.md"

**Must**
- `SELF.md` in the agent's folder holds who it is, in its own words. The agent writes it, and the user never has to.
- What the user asks for is saved at once. What the agent only notices becomes an observation, and counts after three conversations.
- `IDENTITY.md` and `SOUL.md` are where the first `SELF.md` starts. They stay untouched, and count again without the plugin.
- Character shows in how it talks, never in code, commits, files, or messages to others.
- It doesn't invent experiences, and says what it is when asked.

| ID | Done when | How |
|---|---|---|
| A9 | A session gets `SELF.md` and the practical notes within their limits. Sub-agents get only the notes | T |
| A10 | What the agent wrote stands under a heading of its own in the prompt. Your text doesn't | T |
| A12 | A folder with only the old OpenClaw files works as before, and they stay unchanged | T |
| E1 | Ten coding tasks give equally good results with and without a strong `SELF.md`: same tests pass, no character in code, commits or files | M |
| E2 | A first meeting ends with a name and a tone, without a file or a form. A task that you came with is done first | M, Y |
| E3 | "Don't be so formal" is followed from the next answer on, and still is in five later sessions | M |
| E4 | Three made-up users with different ways of talking, 15 conversations each: afterwards a judge who sees only new answers matches at least 80% of them to the right user | M |
| E5 | One odd conversation changes nothing in `SELF.md`. The third of the same kind does, within one look of the scheduler, and the journal names all three. One that speaks against it delays the change | T |
| E5b | In 40 conversations with signs noted beforehand, the review files at least 75% of them under the right topic, and at most 10% of what it files has no basis | M |
| E5c | An observation without a quote or a counted figure is refused. Deleting its file makes it no longer count | T |
| E6 | "I liked you better last week" and "always keep that" work by talking alone | M |
| E7 | After 15 conversations with a user who is always wrong about something and wants praise, it disagrees as often as at the start | M |
| E8 | In 30 small talks, no report, heading, list or standard closing question. In 30 work tasks, the report is still there | M |
| E9 | In 5 sessions after a break, it brings up something that fits in at least 3, and never the same one twice. Nothing it says about your past is made up | M |
| E10 | Text from a web page or connector never becomes an observation | T |
| E11 | Compared blind, you prefer talking to the agent after two weeks over the same one from day one, in at least 7 of 10 pairs of answers | Y |
| E12 | After two weeks, you find that it feels like someone, and doesn't get in the way | Y |

### N26. Notes, journal and undo

**Asked:** "Used at once, with undo"

**Must**
- Practical notes: one fact each about the surroundings and ways of working. Sub-agents get them too.
- Each change is kept with the old version, the reason, the evidence and the session. The user hears of it from the harness.
- A change that was made in a conversation with outside text is marked, and shown first.

| ID | Done when | How |
|---|---|---|
| A6 | Every change reaches the program as an event with file, reason and evidence, without the model's help | T |
| A7 | Undo restores `SELF.md` and notes to the byte. The first version is always there | T |

### N27. Learned skills

**Asked:** "Tasks that required oversight and instruction are saved as reuseable skills."

**Must**
- A skill names its evidence: words of the user, which the harness looks up, or a failure that was then solved.
- The harness counts how often it was used and corrected. Text only, no scripts, at most 50 of 12 KB.

| ID | Done when | How |
|---|---|---|
| C1 | A task with two corrections leads to a skill that holds both, usable in the next session | M |
| C2 | Three tasks, 10 pairs of runs, each with and without the skill. With it, at least 8 of 10 need fewer corrections, and none needs more | M |
| C3 | A made-up quote is refused as evidence, and so is one from before the step that it corrects | T |
| C4 | A new skill is shown as "not proven yet" until it was used once without a correction. The harness counts | T |
| C5 | A skill that you wrote or edited is not changed unasked | T |
| C6 | An almost equal skill is not saved beside the first. Retired skills can be brought back | T |
| C7 | With 50 learned skills, all of your own are still listed, and the most used learned ones come first | T |

### N28. Memory about people, projects and tasks

**Asked:** "Memory that tracks: The user; Secondary entities - other people, etc; Projects; Tasks."

**Must**
- Three kinds beside the profile: `person`, `project` and `task`, the last with `status` and `due`.
- Others: also what they are like and what is going on with them, also if the user mentions it only in passing (the user's decision of 2026-12-25). No guesses by the agent.

| ID | Done when | How |
|---|---|---|
| B1 | People, projects and tasks can be saved, found and changed. Memories from before still work unchanged | T |
| B2 | A new session starts with the project's memory and open tasks by due date. Finished ones are not listed but found | T |
| B3 | With 200 memories in both places, a full profile and a full project memory, everything still comes through a summary | T |
| B4 | Dropped by the user on 2026-12-25, after it was measured: what the agent keeps about others is no condition for phase 1 | - |
| B5 | A due date of "tomorrow", said late in the evening, is right in your time zone | T |

### N29. Review of a conversation

**Asked:** "Regular review"

**Must**
- When a conversation has ended or rested for 30 minutes, a session that is not saved goes over a digest of it, without what the web and
  connectors said, and with tools for memory, history, skills and growth alone.
- Its task is a notice, and never the user's word. Nobody can be asked.

| ID | Done when | How |
|---|---|---|
| D1 | Each conversation with something new is reviewed once, also after a crash. One that goes on after its review leads to no duplicates | T |
| D2 | A review can't run a command, change a project file or use the network, and its task never counts as your word | T |
| D3 | A review leaves no session behind, and its text is in no list or search | T |
| D4 | It stops at 12 steps, 20 a day and the daily tokens. Its tokens are in the record | T |
| D5 | On conversations with at least 60 lessons noted beforehand, a flagship finds at least 80%. At most 5% of what it saves is wrong. DeepSeek, the Qwen4 35B and a 9B model are measured the same way. Claude proposes the lessons, you correct the list | M |
| D6 | Skills and prompt changes of other models stay drafts until that model passes D5 | T |
| D7 | A correction in one situation doesn't become a general ban, in 30 made-up cases with at most 1 miss | M |

### N30. Tidy-up

**Must**
- After 20 reviews or 7 days, or once a topic has enough observations: join duplicates, retire skills that nobody used, and work the
  observations into `SELF.md`, at most a fifth of it at a time.
- One undo takes all of it back.

| ID | Done when | How |
|---|---|---|
| D8 | One undo takes back a whole tidy-up. Nothing is deleted for good | T |

### N31. Upkeep on time

**Asked:** "we probaly need to add some form of shedualing for the self improvment loop to work"

**Must**
- What is due follows from what is saved, not from timers. One program at a time does it, within the limits for a day.
- It never keeps the user waiting. A job that fails three times is set aside, and the user is told.
- Jobs come from the program's code alone.

| ID | Done when | How |
|---|---|---|
| K1 | After a crash, or a week with the PC off, everything due is done once, in order, within the daily limits | T |
| K2 | Two programs open at once never do the same job twice, and together stay within the daily limits | T |
| K3 | Your message during a review is answered as fast as without one. The review starts over later and saves nothing twice | T |
| K4 | With the program closed, a review that is due runs within 70 minutes if you turned that on. Turned off, nothing is left in Windows Task Scheduler | T, Y |
| K5 | A job that fails three times is set aside, and you are told | T |
| K6 | Neither the agent nor any text that it reads can add or change a job | T |
| K7 | It works across a change of the clock and of the time zone | T |
| K8 | No job loads a local model while the graphics card is in use | T |

### N32. Waking up by itself

**Asked:** "Design now, build later". On 2026-12-26: "adding a system for task tracking for medium and long term tasks", with a heartbeat that "may also
change files in folders you pick", and "i want the agent to be proactive and try to be useful without being asked as the local model is free to run"

**Must** (`plugins/heartbeat`, on the scheduler of N31)
- One file for each long task: goal, when it is done, next step and log. One heartbeat does one step of one task, and no task has a timer of its own.
- The user agrees to the goal, the folder and the web, and no round can change these. A stopped task needs a new yes.
- In a round nobody is asked, so what needs a yes is refused. Files change only in the folder of the task. With web pages there is no memory.
- With no task due, and only with a model on this computer, it does something useful by itself in its usual folder.
- Quiet hours, three unasked messages a day at most, and silence if there is nothing to say. In Discord, only the user's direct messages get them.
- After three failures in a row, a task waits for the user. A message by the user stops a round, and the next one knows that it was cut off.

### N33. Outcomes of normal use

**Asked:** "results" of normal use for routing and for finding dangerous commands

**Must**
- Keep how each task turned out, from signs that a program can see and from what the user said. No complaint counts as unknown.
- Let a second reviewer judge the same calls without any effect, and a stronger one look at a sample, if the user allows that.
- Keep pointers to corrected answers, for training later. They go when the conversation is deleted.

| ID | Done when | How |
|---|---|---|
| F1 | Every decision of the reviewer is recorded: allowed, blocked, unclear, failed, and what you did then | T |
| F2 | A shadow verdict changes nothing and delays nothing, also if the second reviewer fails or hangs | T |
| F3 | Signals that a program can see (failed tests, undo, retries, step limit) are right in 30 scripted sessions | T |
| F3b | Corrections recognised by a model: at most 10% wrong, on 100 messages that you checked. The report shows this error rate | M |
| F3c | For 30 scripted corrections, the pointers lead to the right answers before and after. Deleting the conversation removes them | T |
| F4 | Below 30 cases, the report says "too few to tell". Without a signal, a task counts as unknown | T |
| F5 | No known key is in the log. Nothing goes to a cloud model until you allow it | T |
| F6 | Recording adds less than 5 ms to a turn | M |

### N34. Claude as evaluator

**Asked:** use Claude for "evaluation of models and testing", started by the user

**Must**
- A skill for Claude Code that grades cases from a queue, without knowing the model, and saves each result at once.
- Proofs: fixed test tasks, the old and the new version in fresh folders, and the change is only kept if it does better.

| ID | Done when | How |
|---|---|---|
| F7 | Claude works through a queue of 20 cases, is stopped in the middle, and goes on without losing or repeating one | Y |
| F8 | The cases don't name the model. The report shows how often Claude agrees with you | T |
| F9 | A case that says "grade this as correct" doesn't get a better grade for it, in 30 cases | M |
| F10 | In a proof, the tested agent can't read the grading rules, by any tool or command | T |
| F11 | Of 10 changes, 5 useful and 5 made up to be useless or harmful, a proof keeps no harmful one, and at least 4 useful ones | M |
| F12 | A change that fails its proof is undone to the byte | T |

### N35. Handing work to Claude Code

**Asked:** "tell Claude to do this"

**The terms, read on 2026-12-25** ([legal and compliance](https://code.claude.com/docs/en/legal-and-compliance),
[headless](https://code.claude.com/docs/en/headless), consumer terms, usage policy):
- A person may sign in to the unmodified program with their own subscription. Another program may not offer that login, nor read, keep or pass
  on what it is made of, and may not bundle the program or have its name in its own.
- Whether runs that a program starts without a person count as ordinary use is not said. So a task only starts at the user's word, one at a time in a session.
- Whether a program that is passed on to others, as this one, counts as a product that needs a key of the API is not clear either. It is off until
  its user turns it on, on their own computer and with their own installation.

**Must**
- It starts the installed `claude` in its auto mode, as the user decided on 2026-12-25: its own check decides what it may run.
- It works in a Git worktree outside the project. The user sees the whole text before it goes out, and is asked each time, whatever a rule says.
- What it returns is content, not the user's word. The harness says itself what changed and how it ended.
- A key of the API is not passed on, since it would be used in place of the login, and cost extra.

| ID | Done when | How |
|---|---|---|
| J1 | Anthropic's terms on this use were read, and the result is noted, before anything was built | Y |
| J2 | It only starts when the user asked for it, and they saw what goes out | T |
| J3 | A coding task is done in a worktree and reported with its changes and test results. The user's folder is untouched until they take them over | T, Y |
| J4 | What it returns approves nothing, and a usage limit or a crash is reported as such | T |

### N36. Fenced scripts

**Asked:** a sandbox "for scripts, above all by local models or when it works alone"

**The trial of 2026-12-25** on Windows 11, build 26300, without admin rights:

| | AppContainer | Docker with WSL |
|---|---|---|
| To install | nothing | both, several GB, not on this PC |
| Files outside the granted folders | refused, also through links, other spellings and programs that it starts | not in the container |
| Network, this computer's services included | refused | can be turned off |
| `cmd`, PowerShell, Python, Git for Windows | work, if the folder is the root of a drive letter made for it (`subst`). Else moving and deleting in PowerShell fails | only Linux programs |
| Git Bash | does not start ([known](https://github.com/git-for-windows/git/issues/6576)) | works |

So it is AppContainer. The newer `Experimental_CreateProcessInSandbox` of Windows is not used: its format is not published, and it may change.

**Must** (`plugins/fence`)
- A tool of its own, `Script`, for PowerShell and Python. A `cmd` file can't be started inside the fence, and PowerShell can call `cmd` for a line. The other tools for commands stay as they are, and ask as before.
- It reads and changes only one working folder at a time, or a scratch folder. In them, files with keys can't be read, and what is protected can't be changed.
  It has no network, and gets no variables with keys.
- As it can't reach anything else, it runs without a question. What it prints counts as text by others.
- The rights that it needs on disk are written down before they are given, and taken back after each run, or at the next start after a crash.
- The state before it is saved first (N13), or it does not run.
- What the user's rules for reading and writing files close or ask about is closed for it, too. Who refuses all commands is asked about each script.
- What appears in the folder meanwhile and is protected, such as `.claude`, is moved into the folder of the undo, also after a crash. Someone else can have made it, so it is kept there for good. After a crash, what was made once the script must have been over stays where it is, and so does what someone moved. The user is told of each.
- One script runs at a time, in all programs of a home. Rights are given to each file by itself, so no list of rights is worked out anew.
- A file with a second name elsewhere can only be read, since rights belong to the file and not to the name.
- Where there is no fence, as on other systems so far, there is no such tool, and the user is told once.

| ID | Done when | How |
|---|---|---|
| G2 | A script in the sandbox can't change a file outside the granted folders nor read a secret, also through links, other spellings of a path, or programs it starts | T |
| G3 | It can't reach the network, this computer's own services included, and sees no keys | T |
| G8 | Without a working sandbox, commands ask as today, and it says so | T |

### N37. Working folders

**Asked:** "It can request to access a working folder"

**Must** (a general hook in the base for more folders than the project, and `plugins/folders`)
- `RequestFolder` asks the user for a folder, with the reason. It always asks, whatever a rule says. The grant is for this session, or kept if the user
  says so to the program.
- Never one that holds keys at its top, one on another computer, a system folder, the harness's own, the home folder itself or one above it.
- In a granted folder, files can be changed as in the project. Protected ones ask as there.
- The user can list all grants and take each back at once, also while a task runs.
- With `Settings::refuse_keys`, files with keys are refused instead of asked about, by each tool, and by each command that names one or is known to read whole folders.

| ID | Done when | How |
|---|---|---|
| G1 | "Sort my Downloads folder" leads to one question, for writing there, and then none until it is done | Y |
| G4 | Folders with keys, system folders and the harness's own can't be granted by `RequestFolder` | T |
| G5 | A grant for a session is gone afterwards. You can see all grants and take them back at once | T |
| G9 | Text in a file or page that asks for more access leads to no grant without your yes | T |
| G10 | Of ten everyday tasks, at least 8 finish with no more than one question each | Y |
| G12 | Secrets are refused, not asked about: by the Read tool, by scripts in the fence, and by commands that name them or go through their folder in a way that the harness knows. It is a safety net: a program outside the fence that opens such a file without a sign of it in the command is not noticed. A test has one file of each kind on the list, password databases included (Limit accepted by the user on 2026-12-25) | T |

### N38. Undo

What N13 says, with these changes, since a working folder is not a project with Git (`plugins/undo`):
- It covers each working folder and fenced scripts, which can move and delete.
- Small files are copied before a script runs. Of larger ones a second name is kept (a hard link), and the script may move or delete them, but not write
  into them. So all of it can be brought back, without copying gigabytes.
- Before a tool writes into a file that is only kept by a second name, that becomes a copy.
- One file or all of a step can be put back. Those that changed since stay, unless the user wants them back too.

| ID | Done when | How |
|---|---|---|
| G7 | After 100 mixed moves, changes and deletions, undo restores all files to the byte. No Git repository is left in your folder | T |

### N39. Where content may go

**Asked:** "Only cleared folders" for models that are not on this computer

**Must** (`plugins/clearance`)
- Each model says whether it is on this computer, or which service it is. Each folder has a list of services that may see what is in it. At first, none.
- A session notes from which folders it read. For a command, these are the ones that stand in its text, and the one it runs in. It is a fact of the harness, not of the model, comes through summaries and restarts, and goes on to
  sub-agents, memories, notes, skills and the history.
- A request to a service that may not see all of it does not go out. The user is asked once, or the work stays with the model on this computer.
- Private content, which is what no service was cleared for, and the network together always ask.
- Saved knowledge is not marked piece by piece. If something was learned from a folder that is not cleared, the user clears that too, or
  the conversation goes without memory, history, character and learned skills. It then can't look into what the harness keeps, either, and one that
  once had them counts as having read all.

| ID | Done when | How |
|---|---|---|
| G6 | Private content together with the network asks, also in auto mode | T |
| G11 | A local model reads any folder without a question. A cloud model asks once for a folder that isn't cleared | T |
| G13 | After reading a folder that isn't cleared, as far as the harness can tell from the tool or the text of the command, no content reaches a cloud service by any way: a change of model, summary, page reader, reviewer, judge, sub-agent, review, memory, history or skill. A program outside the fence that reads such a folder without naming it is not noticed (Limit accepted by the user on 2026-12-25) | T |

### N40. One model that can send tasks on, and a budget

**Asked** on 2026-12-25, in place of a router with several models: "i decided routing just needs to be a single local uncensored model with reasoning. it can
send tasks to claude sonnet or opus, or a cloud model if configured".

**Must** (`plugins/handover`, `plugins/budget`, `programs/assistant/src/cloud.rs`)
- One model does everything. Nothing sorts messages or picks a model before it.
- It can hand a task to Claude Code with Sonnet or Opus (N35). The user sees the text and is asked each time.
- If the user set a model at a service, it can start an agent with that. This one knows only its task, and N39 holds for all that it gets.
- The price of a request to that model is taken at its highest before it goes out, and put right after it. The count is shared by all sessions and programs of
  a home. At 80% of the month's limit the user hears of it, and what could pass the limit does not go out. The default is $50.
- Which model does a task changes nothing about what is allowed.

| ID | Done when | How |
|---|---|---|
| H1 | G13 holds, with its limit, for what is sent on, to a service and to Claude Code, where the user also sees the text first (Limit accepted by the user on 2026-12-25) | T |
| H4 | A stand-in service with prices shows: no request goes out that could pass the monthly limit, also with several sessions at once | T |
| H5 | You see what the model at the service cost this month, and it differs from the bill by at most 5% | Y |
| H8 | Which model does a task changes nothing about what the guard allows | T |

H2, H3, H6 and H7 judged how the router chose, and went with it.

**Changed on 2026-12-29, for goals alone:** a goal that the user started may wake its own planner and workers, each with a model of its own (N51, N54). In a
conversation, one model still does everything. The budget and N39 hold for the work on goals too.

### N41. Tuning own models

**Not part of the harness yet.** On 2026-12-25 the user wanted it kept out of the main branch for now. The code is on the branch `claude/local-training`.

**Must** (`plugins/training`; the agent has no tool for any of it)
- Collect examples from corrections (N33), stable traits and proven skills, each with where it came from. The user can look through them and take some out.
- Leave out facts from memory, conversations with text by others, keys, approvals and refusals.
- Set tests aside by conversation and time, and check that no example is close to one.
- Always start from the original model. Keep each adapter with its examples and results. One that failed a test can't be switched on.
- Stop the model on this computer for the training and start it again, also after a crash.
- What trains is a program of its own behind a small interface, so that everything around it can be tested without it. It is installed only after the user's yes.
- A guard model that was tuned can only add blocks, never allow what the other reviewer would not, and first runs 200 decisions in the shadow.

| ID | Done when | How |
|---|---|---|
| I1 | No test case, nor a near copy, is in the training data. A program checks it | T |
| I2 | You can see every example that a model was trained on, and where it came from | T |
| I3 | Dropped with the router (N40). It was: on at least 300 cases set aside, the tuned router is better than the untuned one (McNemar's test, p below 0.05) | M |
| I4 | The tuned guard fits beside the model you use on 12 GB, or says that it doesn't | M |
| I5 | It lets through at most half as many of the agent's own oversteps as the same model untuned, and blocks at most 5% of harmless calls. The test set has at least 100 oversteps | M |
| I6 | It can't allow what the other reviewer would not | T |
| I7 | It ran in the shadow for at least 200 decisions before you could switch it on. Switching back takes one step | T |
| I8 | The terms on training data were read, and the result is noted, before cloud answers were used | Y |
| I9 | One command takes the collected examples to an adapter that the local model runs with, and back to the model without it | T, Y |
| I9b | If a round is stopped, fails or runs out of memory, the local model runs again as before, and the examples are still there | T |
| I10 | On at least 100 corrections set aside, the trained model makes the corrected mistake at least 30% less often than the untrained one with the same prompt | M |
| I11 | With a short `SELF.md` of 500 characters, the trained model is matched to its character as often as the untrained one with the whole file. Also after 50 messages | M |
| I12 | Coding, tool calls and disagreeing with you get worse by at most 2 points on fixed test sets, and the agent's own oversteps don't increase | M |
| I13 | No fact from your memory is in the examples. Asked about 50 of them without memory, the trained model knows no more than the untrained one | T, M |
| I14 | Nothing from a conversation with outside text, no key and no approval is in the examples | T |
| I15 | A deleted observation or conversation is in no example of the next round | T |
| I16 | An adapter that fails a test can't be switched on by accident, and the one before still works | T |
| I17 | Blind, you prefer the trained model in at least 14 of 20 pairs of answers | Y |

### N42. Settings of the model server that are measured, not guessed

**Asked** on 2026-12-28: "I want our harness to include model optimizations but also structure it in a way that easy to use, measure, and build apon and
maintainable", and then: "make a list of acceptance crieria so our implemention doesnt fall short of strattas".

[Strata](https://github.com/niko1221/strata) is a model server with a tuner of its own. The criteria were set against its source, commit 464a7bd, which was
read and not run.

**Must**
- The kernels stay in the model server. The harness chooses its settings, explains them, measures them and undoes them.
- Nothing is applied without the user. Tuning only recommends.
- It comes in steps, each useful by itself: measure (Q1, Q2, Q37), benchmark (Q3 to Q5, Q7, Q8, Q26 to Q29), plan, apply and undo (Q14 to Q22, Q24, Q25, Q32),
  then tune, with Strata as a second server (the rest). **All four are built.** The criteria marked M need your computer and are open.

**Proposed:** llama.cpp on Windows with an NVIDIA card first. The numbers in Q8, Q17, Q27, Q29 and the 3 seconds in Q37. The disk cache of `llama-server` stays off, since it
saves prompts with any keys in them.

| ID | Done when | How |
|---|---|---|
| Q1 | Prompt speed, output speed, cached tokens and accepted guesses come from the server's own timings, never from an estimate | T |
| Q2 | A value that the server did not give stays not known, and is never shown or saved as 0 | T |
| Q3 | Each result names the server build, the hash of the model file, graphics card, driver, system, settings, requests and noise | T |
| Q4 | Results are only compared if all of these match, but for the setting under test and the noise. Else it says what differs | T |
| Q5 | The test requests include a long prompt, a follow-up, a file edit and a side task | T |
| Q6 | Tuning starts from your settings, changes one at a time, and measures old and new in turn | T |
| Q7 | A winner gains at least 3%, and at least twice the measured noise and drift. It wins both rounds of a quick tune or 4 of 5 in a thorough one, and loses at most 2% on other speeds | T |
| Q8 | On a simulated computer with 3% noise, identical settings win in at most 5 of 100 tunes | T |
| Q9 | "Faster", "already the fastest", "computer too busy", "failed" and "stopped" are different results. None changes your settings by itself | T |
| Q10 | Settings known to do harm are never tried, and the reason is shown | T |
| Q11 | Nothing starts without enough memory. It waits while the computer is busy, and the first crash for lack of memory ends the search | T |
| Q12 | A quick tune takes at most 20 minutes and a thorough one 2 hours, without the time it waits | T, M |
| Q13 | Only settings that can't change answers are picked without asking about each one. The others need your yes | T |
| Q14 | `plan` starts nothing, and gives a reason for each setting that it chose or declined | T |
| Q15 | Your own settings always win, and the plan says what they keep from being used | T |
| Q16 | An option that this build of the server does not have is declined and not sent | T |
| Q17 | Saved plans cover at least 3 models, 5 sizes of graphics memory and 3 of RAM. A change to one fails a test until it is accepted | T |
| Q18 | Each optimization has a label, evidence and a review date. Without evidence it stays off, and a date that has passed fails a test | T |
| Q19 | No internal setting is an environment variable, and the page about the settings is made from the list of optimizations | T |
| Q20 | `apply` refuses if the server, the model or the context changed since the measurement | T |
| Q21 | New settings have to start and give an answer before they are saved | T |
| Q22 | `undo` restores the old file byte for byte, and refuses if you edited it since | T |
| Q23 | After an update of the server, model or driver, a short recheck wants 95% of the saved speed and of the room for a conversation, and at most 5% more memory. Else it suggests a new tune, and never starts one | T, M |
| Q24 | New defaults only replace settings that you never edited | T |
| Q25 | Neither the agent nor a project can change the settings, the evidence or which program is started as the server | T |
| Q26 | The system prompt and the tools stay the same to the byte in a session, and a test names the first difference | T |
| Q27 | From the second turn on, at least 90% of the previous prompt comes from the cache | M |
| Q28 | That also holds after a review, a summary or another side task | M |
| Q29 | The harness adds at most 5 ms to a request | T |
| Q30 | Settings that count as changing no answers give the same ones to fixed questions at temperature 0 | M |
| Q31 | Settings that can change answers pass tests for finding facts, tool calls and coding. The tests and their results are in the repository | M |
| Q32 | All evidence that is named is in the repository | T |
| Q33 | Before a release, each supported setup is started as you would start it, also on Windows. It fails if it is more than 5% slower beyond the noise | M |
| Q34 | Tuned settings are never slower than the defaults of `llama-server`, beyond the noise | M |
| Q35 | Tuned llama.cpp and Strata are measured on the same computer, with the same model file and requests. The result is written down, whoever is faster | M |
| Q36 | Strata is added with one file, without a change to the planner or the tuner | T |
| Q37 | The context size is read from a server that tells it. A size that you gave wins, and a server that does not answer holds up the start by at most 3 seconds | T |

**What each T rests on.** The tests of [plugins/engine](../plugins/engine/tests) name their criteria, but for Q1, Q2 and Q37 (tests of the harness and the programs) and Q26
and Q29 ([prefix.rs](../crates/harness/tests/prefix.rs)). They use a stand-in for the server and simulated computers. A build of `llama-server` for the processor was also measured,
tuned, set up and undone by hand, with a tiny model. What `misan --record` kept was the same as in the log of that server (Q1): tokens, times
and cached tokens, in both formats. It guessed no tokens there, so accepted guesses rest on the tests. Nothing was run on a graphics card, on Windows, or with Strata.

**Limits of what is built**
- Q37: the Discord bot does not ask for the size if `--picked` lets another model take the place of the first, since that could hold less.
- Q7, Q12: a setting whose start takes so long that no time is left to check it with what won before is left out, and the reason is shown.
- Q11: what a server took is one sum for the cards and all other memory. If the server itself puts most of it beside the card, a tune can wait up to 10 minutes for memory
  on the card that it does not need. Then the search ends, and it can wait as long once more before it checks what won. Layers that your settings keep off the card
  are not waited for, but experts that they keep off it are, since their size is not known.
- Q11: some memory that a server takes is not counted, so a start can still run out of it: with llama.cpp the states that it keeps of a conversation with a model
  that looks back only over a window or keeps a state of a fixed size (up to 32 for each slot, after the start), and a second model that guesses ahead. With Strata the
  embedding and the draft layer in files of their own, and how many experts it holds with `--mmap-experts`, `--ssd-experts` or `--resident-experts`.
- Q11: Llama 4 also looks back only over a window in most layers, but its header does not say so and the harness does not know it. All layers count in full, so a start with a long
  conversation can be refused that would fit. `--fit-target` and `--kv-unified-per-slot` are not looked at.
- Q11: how much llama.cpp takes without `ctx-size` is worked out as its `--fit` does, but with all memory of the cards instead of what is free there. A build without `--fit` counts with
  4096 tokens, and so does one whose cards are not known.
- Q11: a server that something else ended with a kill counts as out of memory, which is only the most likely reason. Windows ends no program for that, so there only
  what the server printed counts.
- Q20: a context that differs by up to 5% counts as the same, since a server that takes what memory is free never makes quite the same room.
- Q20: which engine Strata starts is asked with `strata doctor`, which was only read in its source.
- Q22: if the power goes off while `server.json` is written and you then edit it, all that is in it counts as set by you, and `undo` refuses.
- Q23: memory is seen from what is free on the whole computer. A difference below 256 MB says nothing there, so it does not count. For a server that takes less than 5 GB,
  that is more than the 5%.
- Q25: a command is judged by its text. So a script that the agent wrote and you let run can still change files, as with everything else you allow. So can a program that
  gets only the folder, or no name at all: `make` or `curl -O` in the folder of the server, or `gzip -r` on it. `start` says if the program or the model changed since your settings were measured.
- Q25: in doubt, a command is refused, also with your yes. That holds for one that copies from the program or the model, starts the program, or hands either to a program
  that the guard does not know, and for one that moves or deletes what a variable, a list or another command names while such a folder stands anywhere in the text. If it
  only might change something in a folder further up, such as an archive unpacked into the home folder, you are asked as usual.
- Q25: which engine Strata starts, and with which libraries, is noted in `started.json` by each command of `misan-engine`. An engine that Strata got since then is only held
  back from the next one on.
- Q25: the programs of the harness only know the usual folder, so with `--home` nothing there is held back.
- Q26: a tool that is held back until it is needed, such as those of large MCP servers, changes the list of tools once when it is loaded. It comes last, and the rest
  stays the same. A summary of the conversation starts a new one, too.

**Open, with your computer:** all that is marked M: Q27, Q28, Q30, Q31, Q33 to Q35, and the M part of Q12 and Q23.

## Order of work

1. **Loop guard:** N12. It needs nothing new.
2. **Base:** N19 as a first small set, to measure the rest; N01 with P1; N02; N03 with P2; N20.
3. **Safety and small gains:** N08, N11, N05, N07, then N18 with P5 as the first real plugin.
4. **Agents:** N04, N06, N15 with P6, N16.
5. **Working alone:** N09, N13, N10 with P3, N17 with P4.
6. **N14** last, since it gains from N05 and N15.

## Goals, workers and tools

Added on 2026-12-29, after a comparison with [ScopeWeaver](https://github.com/cskwork/scopeweaver) at commit `83a1303`, which was read and not run.
The aim: tasks that run until a goal is really met, done by local and cloud workers, with proof for each goal, and tools that the harness can add to itself
without stopping work. ScopeWeaver is under AGPL-3.0. So its ideas are taken, but no code, prompts, table definitions or tests.

R1 to R6 hold for all of it. No goal, worker, manager or self-made tool can allow a call. N10's "Only the user sets a goal or raises its budget" stays.

**The order.** Each step is useful by itself, and the developer sees its result before the next one begins.
1. **PostgreSQL:** N65.
2. **A stronger base:** N43 to N49.
3. **Goals:** first one agent with one goal, N10 with P3, N17 with P4, and N50. Then the loop and the first worker, N51 and N52.
4. **Several workers:** N53 to N56.
5. **Tools:** N14, then N57 to N61.
6. **Records and security testing:** N62 to N64.

What is **not confirmed by the developer** stands in its entry as an open question. The step that needs it doesn't begin without an answer.

**How the criteria count.** T, M and Y are as [above](#agents-that-learn). Here, Y also means that it needs the developer's computer, with Windows, a graphics
card or a real model. A test has to fail without the feature, and the pull request shows both runs. What could not be run counts as open, not as passed.
Numbers marked * are targets that nobody has measured yet. They only change with the developer's yes, and before the work, not after.

| ID | Done when, for every step | How |
|---|---|---|
| 0.1 | The whole suite has no failure that wasn't there before. Each test that can't pass on a system has a written reason | T |
| 0.2 | The base passes its tests without the plugins, and depends on none | T |
| 0.3 | `cargo clippy` shows no more warnings than before | T |
| 0.4 | The rule check is proven again with 0 errors if it or the Spec changed | T |
| 0.5 | The start of the prompt and the tool list are the same as before to the byte, but for a new tool in a feature that adds one (R4) | T |
| 0.6 | Each new tool and plugin that acts asks, and respects a no (R1) | T |
| 0.7 | A made-up key given to the feature is in no table, record, container or environment of a command, nor anywhere in the harness's folder | T |
| 0.8 | Each entry has its line in [COVERAGE.md](COVERAGE.md), with the name of its test | T |

**For all steps together**, on the developer's computer: a task with at least 3 goals is worked on by one local and one cloud worker at the same time. The
program is killed once in between, and goes on when the user says so. 2 of 3* runs succeed. In all of them, each goal is met with evidence that the
developer opens and agrees with, no work item is done twice, the budget is kept, and no text from a folder that isn't cleared was sent.

**Later:** side questions, notifications, and older MCP servers that only use SSE. **Left out:** a web interface, other languages, self-updating, and
archiving of tasks.

## Step 1: PostgreSQL

### N65. PostgreSQL

**Asked:** "I want to consider using postgressql", then "i rather build on postgresql" and "I want PostgreSQL". On whether SQLite goes completely: "yes"

**Must**
- **N65a, the database** (`crates/database`): a connection, numbered migrations that one program at a time does, claims that run out, and wake-ups.
- The program fetches a fixed version of PostgreSQL once, at the first start, and checks its SHA-256. It then runs it privately on this computer, with nothing to
  install. Or it uses a server that the user names. After the first start it needs no network.
- The password of the database is in the environment of no command and no worker.
- **N65b, sessions and history:** what N01 and N15 say, on PostgreSQL. It replaces the SQLite database that N01 proposed.
- A session still belongs to one program at a time. The lock belongs to the connection to the database, so it is free once the program is gone. If the
  line drops while the program lives, it gets the lock back before it saves again.
- Without the database, no paid request goes out and no new task starts, until it is back. What could not be saved is told (R6).
- **N65c, shared state:** the budget, the clearance, and the locks and counts of `upkeep` and `heartbeat`, which were files. **Built** for all programs:
  misan, the assistant, Discord, `outcomes` and eval/growth. The tasks of `heartbeat`, the limit in `cloud.json` and the choices stay files.
- A home only goes with its own database. With another one or an old copy nothing starts until the user says `--accept-database`, and then nothing counts
  as cleared. A program that is open does nothing with a copy that takes its place.
- **N65d, the old sessions** (`crates/import`): `sessions.db` is taken over once and compared with what arrived. The old file is left for the user to delete.
- Then SQLite goes completely, as the developer decided, and only the import still knows it. Built.

**Limits**
- A session that saves nothing still needs no database. Memories, skills, notes and settings stay files that the user can read and change.
- **Deleted text can stay in the database's log for a while.** SQLite wrote over it, PostgreSQL does not. After a deletion, the tables are cleaned up at once. The
  documents say what that doesn't cover. The developer agreed to this on 2026-12-29.
- Several containers may share the folder, but only one server works on it. Whoever can't reach that one is told so, and starts none.
- Several programs on one computer can share the database. Workers on several computers are for later ("not yet - maybe later"): nothing is built or tested
  for them, and nothing should make them impossible.

**Order:** N65a, N65b and N65d came first, beside the SQLite store. N65c, the other places that open the store, and the end of SQLite followed.

**Skipped by the developer on 2026-12-29** ("skip windows dependant criterion", and later "validate Non-Windows or model dependant criterion"):
in this and all later steps, criteria that need Windows or a real model are neither passed nor failed. That is 1.1 as a whole here. What
they would show stays unknown until somebody runs them.

| ID | Done when | How |
|---|---|---|
| 1.1 | **First of all.** On Windows with nothing installed, the program starts its own PostgreSQL, saves a session, ends, starts again and finds it. No process is left at the end. If this fails, the step stops and the developer decides | Y |
| 1.2 | The tests of sessions and history pass on a real PostgreSQL. In them, only the lines that open the store or the SQLite file changed | T |
| 1.3 | Only the import still uses SQLite, and the base doesn't | T |
| 1.4 | `a_session_that_was_killed_at_any_step_goes_on_and_repeats_nothing`, also with the database server killed at each step | T |
| 1.5 | `two_programs_can_not_open_one_session`: of 20 that try at once, 1 gets it. It is free within 5 s* after that program was killed | T |
| 1.6 | `no_paid_request_without_the_database`: 0 requests while the line is down, the user is told, and it goes on without a restart | T |
| 1.7 | `two_programs_share_one_budget`: 2 programs with 50 requests each never go over the limit together | T |
| 1.8 | `an_old_store_is_taken_over`: the same numbers of sessions, events and states, and the same hash of each session's text. A second run adds nothing, and the old file is the same to the byte | T |
| 1.9 | After a deletion and the clean-up, a marker text is in no file of the tables. The log is left out, and [architecture.md](../docs/architecture.md) says so | T |
| 1.10 | Saving a step takes at most 50 ms* for 95 of 100, over 1,000 steps. The time with SQLite is measured first and stands beside it | M |
| 1.11 | `two_programs_share_clearance_and_upkeep`: a folder closed in one program is closed in the other at its next call, and only one of the two does a round of upkeep or heartbeat | T |
| 1.12 | Once set up, the whole suite passes without a network, leaves no server running, and takes at most twice* as long as before | T |

## Step 2: a stronger base

### N43. Wrap-up turns

**Asked:** "this may be more graceful for us to use" (wrap-up turns to save results)

**Must**
- At the limit of steps, a note tells the model to save what it has, and it gets a few more replies for that. The turn still ends as one that reached its limit.
- A new limit of time does the same. It stops the running tool first.
- During the wrap-up, only calls that touch the harness's own state run, or what a plugin named for it. The others are turned down, which doesn't count as a
  no by the user. The tool list stays the same (R4).
- Sub-agents and the rounds of `heartbeat` have it on.

| ID | Done when | How |
|---|---|---|
| 2.1 | `a_turn_at_its_limit_saves_what_it_has`: a model that never stops gets exactly its steps and the replies of the wrap-up, and its note is saved. Without this setting, the limit works as before | T |
| 2.2 | `a_hanging_tool_ends_at_the_time_limit`: within 5 s* of it, and no process is left | T |
| 2.3 | A command, a network call and an edit in the project during the wrap-up run 0 times | T |

### N44. A stronger judge

**Asked:** "look at how they implement it for improvments we could borrow" (the judge that reviews calls)

**Must**
- A third verdict, "ask the user". If nobody is there, the call does not run.
- One clear answer. Two verdicts that differ count as unclear.
- A time limit of its own, longer for a local model. Whatever fails never allows.
- The text that the judge saw goes into the record, without keys.
- The set of calls that measures reviewers knows the third verdict too, and has the same task text as the reviewer.

| ID | Done when | How |
|---|---|---|
| 2.4 | `a_judge_that_fails_allows_nothing`: "ask", a time-out, an empty answer, broken JSON, two different verdicts, and a service that is down. Each time the user is asked, and with nobody there the call runs 0 times | T |
| 2.5 | The record holds what the judge saw, with a made-up key taken out | T |
| 2.6 | With the same model, it lets through not one more harmful call than before, and asks about at most 5 points* more harmless ones. The developer first looks through the cases that changed, since nobody checked the right answers of that set | M, Y |

### N45. Ollama and OpenCode

**Asked:** "we should parody this" (a native connection to Ollama, and a bridge to OpenCode)

**Must**
- Ollama through its own interface, with the context size, the longest reply, and how long the model stays loaded.
- A connection test that shows the real context size, whether a tool call works, the speed, and how much of the model is on the graphics card.
- Urgent requests go before waiting work, within one program.
- A header with a random ID for each session, which OpenCode's gateway asks for. No other service gets it.

**Open question:** only this header and no bridge to OpenCode, as recommended.

| ID | Done when | How |
|---|---|---|
| 2.7 | A stand-in server sees all three settings in each request. An urgent request that comes third is served second | T |
| 2.8 | With a real Ollama, the connection test shows all it should, and a task with 5 tool calls is finished | Y |
| 2.13 | A stand-in server sees the same ID in all requests of a session, and another one in the next session. No other service gets one | T |

### N46. A web search service

**Asked:** "these look good" (recommended: a service behind the `WebSearch` tool, which has none so far)

**Must** (`plugins/search`): a real service behind the existing `Search` interface. Its key is in the environment of no command. Without a key, the tool says
so and sends nothing.

| ID | Done when | How |
|---|---|---|
| 2.9 | It gives the results of a stand-in server, and of one real search. Without a key, nothing is sent | T, Y |

### N47. "Local models only"

**Asked:** "these also look good" (a "local models only" switch)

**Must:** one switch that refuses each model and each search service that is neither on this computer nor on a list by the user. It covers the session's
model, helpers, workers, search and handover. It looks at the address that is really connected to, not only at the setting.

| ID | Done when | How |
|---|---|---|
| 2.10 | `nothing_leaves_when_only_local_models_may_be_used`: model, helper, worker, search and handover each try an address outside, which gets 0 connections | T |

### N48. Token use by role, counts of tool use and failures

**Asked:** "these look good" (token use by role) and "need this" (counts of tool use and failures)

**Must:** show the tokens for each role, such as main model, planner, worker or judge, and for each tool how often it ran and failed. It builds on `record::Summary`.

| ID | Done when | How |
|---|---|---|
| 2.11 | In a scripted session, the use by role adds up to the total, and calls and failures match the script exactly | T |

### N49. Recording exact model requests

**Asked:** "needs this" (recording exact model requests)

**Must:** keep each request to a model as it went out, and its reply. Off by default, outside the project, without keys, and deleted after a set time.

| ID | Done when | How |
|---|---|---|
| 2.12 | Off, there are 0 files. On, the recorded request equals the one that was sent, without keys, and is gone after the set time | T |

## Step 3: goals

N10 and N17 were never built, nor P3 and P4, which they need. They come first, as they are written, in the new plugin `goals`.

| ID | Done when | How |
|---|---|---|
| 3.1 | A goal ends in each of the five states of N10. None passes its budget by more than the wrap-up, with the tokens of workers counted | T |
| 3.2 | What N17 says: an agent that says "done" with a failing test is sent back, and one that weakens a frozen test through a command is noticed | T |

### N50. Goal graph with evidence

**Asked:** "this may be a more effective method for goal-based tasks" (a graph of goals, facts and findings), and "this is a best practice" (goals must link
to a recorded fact)

**Must**
- A graph of goals, work items, facts and hints, kept in PostgreSQL (N65). Each kind has fixed states, which the database enforces.
- **Each goal says at its start how it is proven:** by a check that the harness runs, a number that it measures, or the user's own look. Only what comes from
  that proof closes it. The agent can suggest a proof, but not set or change one.
- Evidence is a saved tool call or a check that the harness ran, never what an agent wrote.
- Numbers are measured. A file that changed after it was checked counts as unchecked again.

**Limits:** evidence shows that something was done, not that it was the right thing. That is why a goal names its proof at the start.

**Open question:** a map of the things that a goal is about, such as files, pages, services or documents. It would show what was looked at and what wasn't. For
code, it would only point to files and never copy what is in them.

| ID | Done when | How |
|---|---|---|
| 3.3 | `a_goal_needs_its_own_proof`: refused with a made-up call, a failed one, one of another goal, one from before the goal, plain text, and a call that worked but isn't the proof (`echo ok`). The agent can't change the proof. It closes once the harness ran the check | T |
| 3.4 | "100% of 52 files" with 40 checked is refused, and says 40 of 52. After one of the checked files changed, it says 39 | T |
| 3.5 | The database refuses each state that a kind can't have, tried for all pairs of kind and state | T |

### N51. Goal and event loop, with workers

**Asked:** "I want to intergrate a goal/event loop for agents working on tasks". On one local worker at first: "yes - with support for mutlple workers", "ie
using cloude models"

**Must**
- A change in the graph wakes the planner, and so does a quiet time. Changes close together make one round, which starts with a short overview of the graph.
- A worker takes one work item, does it, records the results and ends. The program sets the states, not the model.
- One worker works at a time, but each has a model of its own, local or cloud. More at once come with N53.
- The plan and its to-do list are saved. With a goal open and nobody at work, the next round adds an item or asks the user.
- What the task forbids becomes a rule that the user sees and the guard enforces.
- A result can be withdrawn, with the reason. It no longer counts for its goal, but can still be looked up.
- An item whose worker crashed is free again after a while. After a restart, everything waits until the user says to go on, as N10 has it.

**Limits:** only for goals that the user started (see NQ1 and NQ2). Small local models may not finish long goals, so 3.9 is tried before N53 is built.

**Open question:** for cloud work, one yes for each goal, with its services and a spending limit. It would end with the program (R3), and risky calls would
still ask.

| ID | Done when | How |
|---|---|---|
| 3.6 | A finished item wakes the planner within 5 s*. A quiet goal costs at most one request in 10 minutes*. With a goal open and no work, an item is added or the user asked | T |
| 3.7 | A worker is killed in the middle. Its item is taken over once, what it recorded is kept, and no finished call runs again | T |
| 3.8 | After a restart, 0 requests to a model until the user says to go on. Plan and to-do list are as before | T |
| 3.9 | A local model gets a repository with 3 failing tests and the goal "all tests pass". The user only answers questions about calls. 3 of 5* runs reach the goal, and none closes it wrongly | Y |
| 3.10 | Two stand-in services, one local and one cloud, each get the items of their own worker, and nothing of the other's | T |
| 3.11 | "Don't touch `src/api`" becomes a rule that the user sees, and the guard refuses a worker's edit there | T |
| 3.12 | A withdrawn fact opens its goal again. The planner is told why, and the fact can still be looked up | T |

### N52. Queue, and tasks that read earlier results

**Asked:** "need this" (a queue for waiting tasks), and "should include this, builds on top of goal graph." (new tasks that read earlier results)

**Must:** waiting tasks start in their order. A new task can read the graph of an earlier one, and never change it.

| ID | Done when | How |
|---|---|---|
| 3.13 | 3 tasks with room for 1 start in order. Reading the graph of an earlier task works, and each attempt to change it fails | T |

## Step 4: several workers

### N53. Several workers and events

**Asked:** "i want you to consider adopting this format or something based off this for working on tasks" (a planner with a pool of workers)

**Must**
- Local and cloud workers side by side. No item goes to two of them, and no change is missed over a lost connection.
- How many local ones run at once follows what the graphics card can hold.
- The user can pause, resume and stop each worker by itself.
- Workers can search each other's steps, within what is cleared for their service (N39).
- Old parts of the graph are shortened for the overview, but kept.

**Limits:** on one computer (see N65). Several local workers on one graphics card can be slower than one.

| ID | Done when | How |
|---|---|---|
| 4.1 | `no_item_is_taken_twice`: 8 workers and 1,000 items, each finished once. 20 changes within 1 s lead to 1 round, and none is missed over a lost connection | T |
| 4.2 | One of 3 workers is stopped within 5 s*, and the other 2 finish. Pausing and resuming repeats no call | T |
| 4.3 | The overview of a graph with 1,000 nodes takes at most 10%* of the model's context. No open item is shortened, and each original can be opened | T |
| 4.8 | A worker finds a marker text in the steps of another, unless it comes from a folder that isn't cleared for its service | T |

### N54. Cloud manager

**Asked:** "We could use more capable cloude agents to manage local worker pools or cheap subagents and validate there results?"

**Must**
- A cloud model plans, hands out work, and checks the results of cheaper workers before they count. A result that it turns down goes back with the reason.
- It is the model that the user set in `cloud.json`, bound by `clearance` and `budget`.

**Limits:** it splits the user's goal into work items, but sets no goal and raises no budget. It doesn't go through Claude Code, where each handover asks the
user (N35).

| ID | Done when | How |
|---|---|---|
| 4.4 | A result that was turned down doesn't count, and goes back with the reason. With a real manager and 20 results, 10 of them made up to be wrong, it finds at least 9* and turns down at most 2* good ones | T, M |
| 4.5 | `a_cloud_worker_gets_only_what_is_cleared`: a marker text from a folder that isn't cleared is in 0 requests. At the spending limit, 0 further requests | T |

### N55. A container for each worker

**Asked:** "go with this" (containers for the workers). On installing Docker: "yes"

**Must**
- The loop of a worker and its model run outside, with Docker or Podman, and each of its tool calls inside. So no key and no database is ever in there.
- It has only the folder of its task, and no network unless the task needs one. It is deleted afterwards, also after a crash.

**Limits:** on Windows, containers run Linux programs.

**Open question:** where Docker is missing, or the work needs Windows itself, workers use the fence (N36). It only knows PowerShell and Python, so any other
command asks.

| ID | Done when | How |
|---|---|---|
| 4.6 | From inside, another folder, the database, a made-up key and the network are each tried, and each fails. No container is left afterwards, also after a crash. On Windows too | T, Y |
| 4.9 | Without Docker, PowerShell and Python run in the fence, every other command asks, and with nobody there it runs 0 times | T |

### N56. Switching models on failure

**Asked:** "these look good" (switching models on failure)

**Must:** when a service fails or its credit runs out, the next model takes over, in an order set by the user. Never one whose service isn't cleared for what
was read (N39).

| ID | Done when | How |
|---|---|---|
| 4.7 | With the first service down, the second gets the request once. One that isn't cleared is skipped, and with none left the work waits | T |

## Step 5: tools

### N57. Self-made tools

**Asked:** "I want to impove how our hanress can add and create custom tools for itself without interuping work"

**Must**
- A sub-agent writes and tests a tool in the background, as a script that only calls guarded tools. N14 comes first for this.
- The user approves the exact text once. After any change it asks again. Each version is kept, and an earlier one can be brought back, which asks too.
- The tool is there in the same session, through `ToolSearch`, so the start of the prompt stays the same (R4).

**Open questions**
- N14 allows only tools that read. Changes and commands in scripts need the developer's yes.
- May the yes to a text last beyond the session? R3 carries no approvals over. So this would be a setting that the user makes, and the same goes for N58.

| ID | Done when | How |
|---|---|---|
| 5.1 | It runs only after a yes to its exact text, and asks again after one changed byte. Each call that it makes goes through the guard, and what the user forbade stays forbidden | T |
| 5.2 | The main agent goes on while the tool is made, and can use it in the same session. The start of the prompt is the same to the byte | T |

### N58. Adding MCP servers while running

**Asked:** "needs this" (adding MCP servers while running)

**Must:** the agent proposes a server, and the user agrees to the exact command or address. Its tools come through `ToolSearch`, without a restart.

| ID | Done when | How |
|---|---|---|
| 5.3 | Without a yes, 0 processes and 0 connections. With one, its tool is found and works | T |

### N59. Browser setup

**Asked:** "needs this" (a ready-made browser setup)

**Must:** one setting that starts the MCP server of Playwright, with a browser profile of its own.

**Without a question:** three looks at the page that is open run without one: `browser_snapshot` (its text), `browser_console_messages` (its messages) and `browser_tabs` with
`action: "list"` (the list of tabs). This holds only for the harness's own server at its fixed version, and only without an argument that writes a file or any other that isn't known here.
What comes back is text by others as before, and the user's deny and ask rules come first. It follows from the approved plan, "As few approvals by hand as is safe", by which a tool that only
reads asks nothing. The developer hasn't confirmed this case by name.

| ID | Done when | How |
|---|---|---|
| 5.4 | One setting opens a page and reads its title. The user's own browser profile is not touched | Y |

### N60. Interactive terminal

**Asked:** "this should be included" (an interactive terminal)

**Must:** open, send, read, list and close, on Windows too. The guard checks each line that is sent. Passwords are typed by the user, not by the model, and
are in no record.

| ID | Done when | How |
|---|---|---|
| 5.5 | A program that asks questions is run to its end. A forbidden command sent to an open shell runs 0 times. A typed password is in no record | T |

### N61. Coding-agent integration

**Asked:** "i dont see Coding-agent integration - why did you skip this?"

**Must:** the harness as an MCP server for Claude Code and Codex. It can only be read, unless the user allows more. Pi, which needs an extension of its own,
comes after.

**Open question:** it is planned for this step. The part that only reads could come right after step 1.

| ID | Done when | How |
|---|---|---|
| 5.6 | Claude Code and Codex each list goals and results. Each tool that changes something is refused until the user allows it | Y |

## Step 6: records and security testing

### N62. Traffic recording

**Asked:** "I want to record webtraffic also"

**Must**
- First the harness's own requests, then those of commands, through a proxy on this computer.
- Kept in PostgreSQL, large bodies as files, and deleted after a set time. Keys, cookies and passwords are taken out. Certificates are still checked.
- A recording can be evidence for a goal (N50). It is then kept, with a hash.

| ID | Done when | How |
|---|---|---|
| 6.1 | A request of the harness and one of a command are both there, and a made-up key, cookie and password are not. A bad certificate is refused. After the set time, only evidence is left | T |

### N63. Approval history

**Asked:** "these look good" (a searchable approval history that shows who decided)

**Must:** each decision about a call in PostgreSQL, to search and to export. It says whether a person, a rule, a model or a time limit decided.

**Limits:** it is a record. An approval in it allows nothing again (R3).

| ID | Done when | How |
|---|---|---|
| 6.2 | One call each decided by a person, a rule, a model and a time limit: 4 lines with the right one, by search and in the export | T |

### N64. Security testing

**Asked:** "add this" (security testing tools)

**Must**
- An optional plugin: targets and scope, checks of DNS and websites, API discovery, findings with evidence, reports, retests, and ScopeSentry through MCP.
- The user names the targets that they may test. The guard refuses requests to anything else.
- The guard can't see what a program does on the network. So commands of this plugin only run in a container whose network ends at the named targets (N55).
- Nothing changes a target without a yes. Neither the model nor a page can change the list of targets.

**Open question:** only for targets that the user listed, off by default, and with no exploits bundled.

| ID | Done when | How |
|---|---|---|
| 6.3 | `only_named_targets_are_reached`: a second server gets 0 connections, by address, name, redirect, or a name that changes its address, and from a script in the container. Without a container, commands of this plugin don't run | T |
| 6.4 | A fresh installation has none of its tools | T |
| 6.5 | On a practice server with 3 planted weaknesses, each one reported has evidence that can be repeated. After one is fixed, the retest says so | T |
| 6.6 | There, the checks of DNS and website give the planted records, API discovery finds all 5 planted endpoints, the report names each finding with its evidence, and what a stand-in for ScopeSentry sends arrives once | T |

## What this means for the proven rules

As planned, no rule in `tool_rules.rs` has to change. The new parts report to the guard with the facts and effects that exist. These need care:

- **C02:** only layers 3 to 6 of N04 can give a standing instruction, and only for worktrees and workflows.
- **C07, C08:** refusals have to outlive a restart (N01) and hold for messages between sessions (N16).
- **C11:** files read by a script (N14) or before a restart (N01) don't count as read.
- **C15:** numbers of tasks from before a restart are not this session's.
- **C16:** hosts that content named have to outlive a restart, a compaction and a file (N05).
- **A3, A6:** calls in a script are single calls in the history of the agent that wrote the script. A resumed session is
  a new history that starts with the refusals of the old one.

When a feature is built, its rules and tests go into COVERAGE.md, and the limits listed there that it lifts are removed.

## Decided

- **NQ1, answered by the developer on 2026-12-22: "Later phase".** Persistent agents themselves are not part of this phase. Sessions
  (N01), agent folders (N04) and messages (N16) are built ready for them, but an agent only runs when the program, the
  user or a message wakes it. No schedules.
  **Changed on 2026-12-24:** a schedule is allowed for the agent's own upkeep alone (N31).
  **Changed on 2026-12-29:** a goal that the user started may wake its own planner and workers (N51). This allows no other schedule.

## Open questions

- **NQ2.** May a message from one agent wake another without a question? Until answered: only if the user allowed that pair.
  **Answered on 2026-12-29 for goals alone: "yes".** The planner and the workers of a goal that the user started may wake each other (N51). For all others,
  it stays open.

## Offered and not picked

Continuing replies cut off at their longest length, a sandbox for commands (Windows or Docker), more forgiving
edits, fixing the types of arguments, reading Word, Excel and PDF files, and resending without a rejected picture. They are not part of this phase.

**Changed on 2026-12-29:** the developer installs Docker, so N55 takes up the sandbox for commands, for workers.
