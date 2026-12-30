# Handover

For the session that goes on with this branch. Material, not instructions; the code counts. Paths below /tmp or /home/user/fix are on another computer. **Remove this file before the pull request.**

## Design (a proposal)

## 1. Seams the base lacks

| Seam | Why today's code is not enough | Interface |
|---|---|---|
| **Shelf** (N57, N58) | An agent's tools are fixed: `Agent::tool()` agent.rs:1464, loading at 1699, `resume` at 563. ToolSearch gets a fixed list and prints it in its description (tools/talk.rs:164), so changing that breaks R4 | New `tools/shelf.rs`: `Shelf::put(Arc<dyn Tool>) -> Result<(), String>`, `Shelf::take(name)`. `Registry::shelf()` for plugins |
| **Origin of inner results** (N14) | `Answered` (plugin/calls.rs:15) doesn't say whether text came from outside. `Cleared::run` (guard.rs:675) decides that from the plan alone | `Answered::by: Option<XOrigin>`, `Output::by: Option<XOrigin>`. It can only add a mark, never remove one |
| **Which shell reads a line** (N60) | The guard decides by tool name: `name == "PowerShell"` at guard.rs:1190 and 1226, `Reader::of` settings.rs:1686, `covers` settings.rs:378 (only Monitor follows `Bash(..)` rules) | `Plan::runs: Option<Runs>`, with `Runs::{Bash, PowerShell}`. Deny and ask rules of that shell hold too. Its **allow** rules don't, since an open shell has other folders and variables. Also at 1192 and 1627 |
| **Secret from the user** (N60) | `Approver::choose` returns text that gets recorded | `Approver::secret(&self, &SecretAsk) -> BoxFuture<Option<Secret>>`, default `None`. `Secret` has no Debug or Serialize. Pass it through `OneAtATime` (guard.rs:145) |
| **Late is not Nobody** (N63) | Discord's time limit returns `Answer::Nobody` (programs/discord/src/ask.rs:160) | `Answer::Late`: acts like `Nobody` everywhere, recorded as "time limit" |
| **Variables for commands** (N62) | `Env` only removes (env.rs, used in shell.rs `Program::start`) | `Registry::command_env(name, value)`, for commands and terminals only |
| **Hearing web requests** (N62) | Clients are built at model/http.rs:114, tools/web.rs:310, mcp.rs:368 | `wire.rs`: `trait Wire { fn went(&self, Exchange) }`, and `Config::wire` |

**Rules for the shelf**
- Every tool on it counts as deferred, so `Rule::NotLoaded` holds.
- ToolSearch looks in the shelf when called. Its spec never changes. New tools are announced with a notice.
- `put` refuses names that are taken or in `RESERVED` (plugin.rs:376). It also refuses what `Config::tools` or the role leaves out (`only`, session.rs:282), and `mcp__` names from plugins.
- **R4 trap:** if a loaded tool changes its schema, the list in the middle of a conversation would change. So a new schema gets a new name (`own_count_2`). New code with the same schema keeps its name.
- Main agent only. Sub-agents may lack ToolSearch.
- ToolSearch is only made if something is held back (session.rs:250). If a program allows shelf tools, always make it.

**Database access:** as in part 3 of N65, plugins depend on `misan-database` and the program passes in a `Database`. Each plugin has its own part name for `migrate` (crates/database/src/lib.rs:311).

---

## 2. N14, scripts that call tools (comes first)

- **Place:** `plugins/scripts`. The engine moves from the private `tools/workflow/script.rs` to a public `crates/harness/src/script/`.
- **Engine:** keep its limits: 64 MB, 3 s of computing, no files, network, timers or clock. Add `Event::Call{id, tool, input}` beside `Event::Agent`, and a second set of functions, `await tool(name, input)` and `parallel`. `agent` isn't there in tool scripts. All existing workflow tests pass unchanged.
- **Interface:** `Scripts::new()` as plugin, tool `RunScript{script, args}`, plan `Access::Own`. For N57: `pub async fn run(script, args, &Caller, Limits, Allowed) -> Output`.
- **Uses:** `Job::caller` (guard.rs:614) and `Caller::call`. Every inner call already goes through `Guard::clear` as its own call, with its own record.
- **Limits:** 50 calls, 5 minutes (the spec's proposal). Longer results go to a file through `Job::keeper`.
- **Allowed at first:** Read, Glob, Grep, LSP, HistorySearch, HistoryRead, WebSearch, WebFetch.
- **Tables:** none.

| Test | Needs |
|---|---|
| `a_search_over_100_files_is_one_step` | testkit |
| `a_script_reads_nothing_that_read_refuses` | testkit, key file, deny rule |
| `what_a_script_read_can_not_be_edited_unseen` | testkit |
| `one_outside_text_marks_the_whole_result` | stand-in web page |
| `a_script_that_read_files_can_not_go_to_the_web` | testkit |

**What could go wrong**
- **A way out that is new:** a script can encode what it read, and then `has_secret` finds nothing in the address. So the plugin refuses the web tools once a script has read a file or the history. The other order is fine.
- **Small model:** endless loops end by clock and count. Errors name the line, as today.
- **Crash:** nothing is kept. Inner calls stop when the outer future is dropped.

---

## 3. N57, self-made tools

- **Place:** `plugins/own-tools`, building on `plugins/scripts`.
- **No new way to start agents.** The Agent tool already works in the background (tools/agents.rs:301).

| Tool | Who | Does | Plan |
|---|---|---|---|
| `ToolDraft{name, about, schema, script}` | all | Checks and keeps a draft | `Own` |
| `ToolTry{draft, args}` | all | Runs a draft; each inner call is guarded as the caller's own | `Own` |
| `ToolOffer{draft}` | main | Puts the exact text to the user; a yes saves a version and puts it on the shelf | `always_ask`, `says` = whole text, name, schema |
| `ToolVersions{name}` | main | Lists versions | `Own` |
| `ToolBack{name, version}` | main | Goes back to a version | `always_ask` |
| `own_<name>` | main | The tool | See below |

- **Asking:** `own_<name>` is `Own` if the SHA-256 of script, schema and description, **read again from disk**, is among this session's yeses. Otherwise `always_ask` with the text. Take over the pattern of `McpTool` (`Changed`, mcp.rs:702 and 792). `run` uses the bytes that `plan` hashed, not a second read.
- **Files, no tables**, since the user should be able to read them: `<home>/tools/<name>/<n>.js` and `<n>.json`. Written to a temporary file, then renamed. Protect the folder with `Registry::guard`.
- **At the next start**, saved tools are registered as deferred tools and ask at first use (R3).
- **What it can call:** the list of N14 until decision D1.

| Criterion | Test | Needs |
|---|---|---|
| 5.1 | `a_tool_of_its_own_gains_no_rights`: asks once, asks after one changed byte, inner call against a deny rule fails, a declined inner call isn't repeated, `ToolBack` asks. Plus `asks_and_respects_no` for ToolOffer and ToolBack | testkit |
| 5.2 | `work_goes_on_while_a_tool_is_made`: the background agent is held by a channel while the main agent takes 2 steps. Then compare system prompt, first tools and earlier messages byte by byte | scripted model that keeps its raw requests |
| 5.1 | `a_tool_that_was_loaded_never_changes_its_schema` | testkit |

**What could go wrong**
- **Attacker:** a page gets a tool written that looks harmless. The yes only covers the text; acts are still asked about. The question says whether text by others was there (`heard_others`).
- **Attacker:** hidden characters in the script. Show control and direction characters as codes. Refuse a script too long to show.
- **Misleading description:** it goes to the model as "written by an agent", never as an instruction.
- **Auto mode:** `is_for_judge` (host/auto.rs:85) passes `AlwaysAsks` only for listed tools. Don't add these. Test it.
- **Crash between file and yes:** the file is there and the yes isn't, so it asks. Safe.

---

## 4. N58, adding MCP servers while running

- **Place:** base. New `tools/mcp_add.rs`; mcp.rs gets a public form of `connect_with` (mcp.rs:530). `Config::mcp_add: bool`, default false, so `tests/unchanged.rs` stays.
- **Tool** `McpAdd{name, command, args, env_names}` or `{name, url}`, held back.
- **Plan:** for a program `Access::Shell(quoted command line)`, for an address `Access::Web(url)`, both with `always_ask`. So deny rules, key files, `close` and clearance hold.
- **`says`** shows the program's resolved path, all arguments, and the **names** of variables with keys. It adds a line if this fetches code (`npx`, `uvx`, `docker run`).
- **After the yes:** connect, compare descriptions (`changes`, mcp.rs:719), pass the plugins' `screen`, note the texts as by others (`Shared::saw`, `has_connectors`), then put them on the shelf. The screening loop in session.rs (after `connect_with`) becomes a function that both use.
- **Tables:** none. The store keeps descriptions already.
- **Left out and said so (R6):** resource tools of a late server, if they are there already. Keys that the user hasn't set up.

| Criterion | Test | Needs |
|---|---|---|
| 5.3 | `a_server_is_only_added_after_a_yes`: no → 0 processes (marker file), 0 connections (counting listener). Yes → found by ToolSearch and works. For program and address | `examples/mcp_server.rs`, an HTTP stand-in |
| 5.3 | `a_denied_program_can_not_come_in_as_a_server` | `Bash(x *)` denied |
| A6 | `asks_and_respects_no` in `crates/testkit/tests/kit.rs` | the harness may not depend on testkit |

**What could go wrong**
- **Attacker:** a page proposes a server. That's a question in person, never for the judge.
- **Same command, other code:** `npx thing` can fetch something new each time. Say so in the question and recommend a fixed version.
- **Name tricks:** `Server::check` (mcp.rs:116) has to compare with all servers of the session.
- **Crash:** `Process` ends its program on drop. After a restart the server is gone, so a note must say so, and that a loaded tool is missing.

---

## 5. N59, browser setup

- **Place:** `programs/assistant` only: `Choices::browser: bool`, set with `--browser on|off`.
- It adds `Server::command("browser", "npx", ["-y", "@playwright/mcp@<fixed version>", "--user-data-dir", <home>/browser])`. Look up version and options when building; I didn't check them.
- Protect the profile folder with `Settings::guard`. It will hold cookies.
- **Bypass to close:** the browser tools can upload files and run code. The guard sees their texts but doesn't treat them as file reads. So deny file upload and code running at first, and check that `file://` pages are refused.
- **Tests:** `the_browser_gets_a_profile_of_its_own` checks the arguments and that no usual profile folder is named. A trial on Linux may work here (Node is there).
- **Open:** 5.4 as written is [dev].

---

## 6. N60, interactive terminal

- **Place:** `plugins/terminal`. **New dependency:** `portable-pty` 0.9 (Unix terminals and ConPTY). Our own crates forbid unsafe code, and I see no other way for Windows. Check its licence before adding.
- **Tools, main agent only, held back:** `TerminalOpen`, `TerminalSend{terminal, command}`, `TerminalKey{terminal, key: ctrl_c|ctrl_d|enter}`, `TerminalRead`, `TerminalPassword{terminal, what}`, `TerminalList`, `TerminalClose`. The field must be called `command`: `plainly_dangerous` (host/auto.rs:60) and the display (guard.rs:1934) read it.
- **Open** only starts a plain shell (`bash --noprofile --norc`, or PowerShell without a profile), stripped as in shell.rs `Program::start`. No question, since every line asks.
- **Tables:** none.

**What the guard sees with each line.** One line alone isn't enough, so the plan is `Access::Shell(definitions + unfinished text + line)`, with `runs` set:
- *Definitions:* earlier lines that set variables, aliases, functions, folders or sources.
- *Unfinished:* all lines since the last prompt. The prompt holds a random mark in a shell variable that isn't exported. If no prompt was seen, everything since then counts.
- Refused in the text: tab, escape sequences, control characters, more than one line. Completion and history would change what runs. Turn off `!` history.
- It never assumes that a line only goes to a harmless program. A line is always checked as a command as well.
- `plan` must not fail on an unknown terminal number, else `asks_and_respects_no` can't work.

**Passwords**
- `Hidden::add` skips values under 8 characters (env.rs `SHORTEST`), so it isn't enough. The terminal removes the exact text itself, however short.
- On Unix, refuse to type if echo is on.
- **Phishing:** the model could start its own program that asks for a password and saves it. So the question shows every line sent since opening, and warns if a file that an agent wrote runs there. It is never for a judge and never goes over Discord.

| Criterion | Test | Needs |
|---|---|---|
| 5.5 | `a_program_with_questions_runs_to_its_end` | small shell script |
| 5.5 | `a_forbidden_command_runs_in_no_way`: whole, over two lines, with `\`, by alias, variable, here-text, inside a second shell. Each 0 runs | marker file |
| 5.5 | `a_typed_password_is_in_no_record`: record, tables, events, requests; also 4 characters long | scripted `secret` |
| | `no_terminal_outlives_the_session` | |

- **Limit to write down:** as with Bash, a program that the user allowed can do anything. The text check is a guess.
- **Crash:** on Windows a job object, on Unix the process group. After a kill of the harness, closing the terminal ends the shell; test that.
- **Open [dev]:** everything on Windows.

---



## 12. Decisions for the developer

### From the plan's table

| # | Undecided | I recommend | Depends on it | Doesn't |
|---|---|---|---|---|
| **D1** | May scripts change files and run commands? (N14 allows reading only) | Yes, but only in a **saved tool whose text the user approved**, and each such call is still asked about. Free scripts stay read-only | One list in S and T | The rest: build with reading only and leave the list as a setting |
| **D2** | A yes that lasts for a self-made tool or an MCP server | Yes, as a setting the user makes in the window (`/tools keep`, `/mcp keep`), tied to the hash or the exact command. Never offered by the agent, never made with an ordinary yes. For `npx` without a fixed version: no | Part of P5 | T, M |
| **D3** | N61 in step 5, or its reading part earlier | Step 5. Its criterion lists goals, which come with step 3. After step 3 it can go ahead of the rest | Time of C | All others |
| **D4** | N64: only listed targets, off by default, no exploits | Yes, all three | G1, G2, G3 | N62, N63 |

### Further ones I found

| # | Undecided | I recommend | Needed by |
|---|---|---|---|
| S1 | Patterns such as `*.example.com` | No. Newly found names are shown to the user, who adds them | G1 |
| S2 | What else runs during a security test | A session of its own with few tools, as in part 10 | G1 |
| S3 | Are DNS questions to the user's resolver "requests to something else"? | Allowed, for listed names only. No outside directories | G2 |
| S4 | A listed name gets a new address during a test | Refuse until the user starts anew | G1 |
| S5 | Retests of requests that change something | Ask each time | G3 |
| T1 | How long traffic is kept | 7 days. Recording off by default, since it holds what the user reads on the web | R1 |
| T2 | Requests to models in the traffic too | Only their figures, text stays with N49 | R2 |
| H1 | Do approvals go when their session is deleted? | Yes, else deleted text stays | A |
| H2 | Record calls that need no question too | Yes, as "rule". If too slow, only counted | A |
| I1 | New dependencies `portable-pty` and `rcgen` | Yes, both | I, R3 |
| I2 | Passwords by Discord | No | P5 |
| B1' | Browser: upload and running code | Denied at first | P5 |
| C1' | Which service Claude Code and Codex count as | "Anthropic" and "OpenAI", cleared by the user like any other | C |

Only **D4 with S1 to S4** block a package completely (G1 to G3). T1, H1, C1' and I1 should be answered before their package. For the others the recommendation can be built and changed later.

---



## Report on adding MCP servers while running (N58)

### suites
mcp_add 25 passed, and again after the last small edits. mcp 43, agent 48 and guard 139 passed (1 in guard is marked ignored). Library tests: 106 passed, 1 failed: store::tests::saving_a_step_takes_at_most_fifty_milliseconds. It failed again when run alone, with a load of about 15 on 4 cores. It is a timing test of the store, which this commit does not touch, but I did not see it pass here. Clippy for misan-harness ends without errors. It warned about two places in the new tests, which are repaired. The other warnings are in files that this commit does not touch. cargo check --workspace --all-targets --features claude passed before the last small edits to a comment and two test lines. Not run: the rest of the suite, among it workflow, scripts, background, roles and the plugins' own tests. Nothing ran on Windows or macOS (skipped).

### other_files
/home/user/fix/tools/crates/harness/src/tools/mcp_add.rs (the question: rules, where a link leads, files of the project), /home/user/fix/tools/crates/harness/src/settings.rs (may_serve, allowing_server; clean is visible in the crate), /home/user/fix/tools/crates/harness/src/session.rs (hands the settings to McpAdd), /home/user/fix/tools/crates/harness/src/tools/mcp.rs (mark on failure notes), and the tests mcp_add.rs and mcp.rs in /home/user/fix/tools/crates/harness/tests. The target folder and my scratch folder are deleted.

### doc_changes
**docs/architecture.md, tools:** "Tools can come while a session runs. They come to a shelf (tools/shelf.rs) where ToolSearch looks each time it is called. The system prompt, the list of tools at the start and what ToolSearch says about itself stay the same. Only the main agent has these tools, each is held back until ToolSearch loads it, the guard decides about each call as always, and they go with the session. A name that stood for one tool can only come back with the same description and arguments, since the model may still have it. A tool that was loaded and is gone after a restart is named to the agent. What an MCP server says as it fails to start is marked as text by others, whether it is one of the settings or was added."

**docs/plugins.md:** "`Registry::shelf()` gives a handle to add tools for the main agent while the session runs: `put(tool)` and `take(name)`. `put` refuses names that are taken, reserved, that begin with `mcp__`, that model services don't take, or that the program or the agent's settings leave out, and it fails before the session has begun and after it ended. The agent hears of each change by a notice. A plugin can only take away what it added."

**README or the documents on MCP:** "With `Config::mcp_add` (off by default) the main agent can propose an MCP server with the tool McpAdd: a program with its arguments, or an address. The user is asked in person each time, whatever their rules allow, and sees the path of the program that will be started, where it leads if it is a link, every argument, or the address. The question also says if part of it is a file or a link of the project, if the program is loaded from somewhere else first, if the connection is not encrypted, and which of the user's allow rules can let the server's tools run without a question. If the program, where its link leads, or one of these rules changed while the question was open, nothing starts. A changed content of a file is not noticed, nor a link among the arguments that changed. Until the yes nothing starts and nothing is connected to. What the user denies for commands, web pages or MCP servers is denied here too. The server is called `added-NAME` and its tools `mcp__added-NAME__tool`. Allow rules for other servers, also `mcp__*`, don't cover them, and neither does one that only goes by its name, since the agent picks that. One that names the exact program with its arguments, or the address, does: `mcp__added-NAME(/usr/bin/thing --flag)`. The question shows the rule as it would have to be. To ask or to deny, the name is enough. It gets no keys from the environment, not even those that the user passes on to programs, so a server that needs a key has to be set up in the settings. It ends with the session, and after a restart the agent is told that it is gone. Sub-agents don't get its tools, and its resources can't be read. With local models only, an address on another computer is refused without a question. A program that is added runs with the user's rights and is not held by the guard or by a container; the switch for local models can't see what it connects to. `Agent::added_servers()` gives the program the exact servers, so that it can offer its user to make one a setting."

**spec/NEXT_PHASE.md, N58:** built; criterion 5.3 is proved by `a_server_is_only_added_after_a_yes`. N14 is merged, with the same limits for workflows and scripts.

### open
1. Settled since: an allow rule for an added server has to name the exact program or address, see "Report on what lasts" below.
2. A script in the project, or a link among the arguments, can change between the question and the start. The question only warns that it is a file of the project.
3. store::tests::saving_a_step_takes_at_most_fifty_milliseconds has to be run once on a quiet computer.
4. For an added server by address, a failure carries two marks in a row (outside, then connector) and counts as text from outside, as before.

## Report on scripts (N14)

### suites
All on Linux. Passed: misan-plugin-scripts --test scripts 23 of 23, four times in a row on the final code. misan-harness: lib 84, agent 48, background 22, core 38, guard 135 (1 ignored, not by me), hooks 21, mcp 42, memory 25, plugin 11, shaping 9, steer 15, tools 71, web 32, workflow 52.

Failures on the way:
- workflow memory_is_limited failed once at a load of about 16 (it hit the 3 seconds of computing), then passed alone and with the whole program.
- a_script_that_fails_says_where_and_what_it_had failed once: its Glob could end before the script did. I made the test independent of timing with a search that never answers; it expects the same text as before.
- Some builds broke because the shared build folder was emptied, or held another worktree's build of the base. I rebuilt from this worktree and ran again.

Clippy: no warning in the changed files; the older ones in crates/gate, crates/harness (reads.rs, layers.rs, memory.rs, model/mod.rs, plugin/adds.rs) and tests/adds.rs are still there.

Not run: the whole suite, and crates/harness/tests/database.rs, which also has tools that call others. Of phrase-check I only saw that no test failed, in a run whose log I did not read closely.

### other_files
Changed outside plugins/scripts:
- crates/harness/src/guard.rs: Guard::finished also counts a marked result as text by others; new pub fn Job::holds_key.
- crates/harness/src/agent.rs: calls made by tools are skipped once a message for now is waiting.
- crates/harness/src/tools/output.rs: Keeper::keep_printed, and Folder::keep can say why a file is not the whole. The sentence for web pages is unchanged.
- crates/harness/src/tools/workflow/script.rs: shared log, Ran::lost, pub const PRINT_BYTES, and Whose::keep takes the number of lost bytes.

No document was changed. The text for them is in doc_changes.

### doc_changes
spec/NEXT_PHASE.md, N14: built, in plugins/scripts. Decided there: 50 calls, 5 minutes, 30,000 bytes shown and the rest in a file, about 5 MB printed. Once a script has used Read, Glob, Grep, LSP or the history, it can't call WebSearch or WebFetch any more. A script that holds a key or password, in its text or its args, can't call them at all. Once the user sends a message for now, a script starts no more calls.

spec/COVERAGE.md, new lines:
- A3: each call in a script is a call of its own for the guard, hooks and record. Tests: `a_deny_rule_holds_for_the_script_and_an_ask_rule_for_each_call`, `a_script_reads_nothing_that_read_refuses`.
- A7: a script can't send what it read, or a key that it was given, to the web in a form that nobody recognises. Tests: `a_script_that_read_files_can_not_go_to_the_web`, `a_script_that_holds_a_key_can_not_go_to_the_web`.
- C11: files read by a script don't count as read. Test: `what_a_script_read_can_not_be_edited_unseen`.
- R2: once a call of a script brought text by others, all that it gives back is marked and counts as theirs, at once and in a saved session. A copy of it in a memory leads to a question. Tests: `one_outside_text_marks_the_whole_result`, `text_by_others_that_a_script_changed_is_not_kept_without_a_question`, `a_saved_session_still_knows_that_a_script_brought_text_by_others`.
- R6: if a script prints more than is kept, the result says how many bytes are lost and does not call the file the whole. What it printed is also kept if it is stopped or stuck. Tests: `a_file_that_lacks_a_part_of_what_was_printed_is_not_called_the_whole`, `a_script_that_is_stuck_in_a_built_in_function_keeps_what_it_printed`, `a_script_that_takes_too_long_keeps_what_it_printed`.
- Messages while the agent works: calls that a tool makes and that have not started are skipped once a message for now is there, as those of a reply are. Test: `a_script_makes_no_more_calls_once_the_user_sent_a_message`.
- Limits: what a script gives back is known as text by others, but if the model then puts it in other words itself, a copy in a memory is not recognised, as with any text by others. What a script prints from files can still be sent by the agent itself, as with Read. A key is only noticed by its known form or if it is one of the environment, so a script that puts one together from pieces is not stopped. Time in which a question waits for the user counts toward the 5 minutes. Text by others that a script found in the history counts as a connector's, since the history does not say whose it is.

docs/architecture.md: The engine in tools/workflow/script.rs runs two kinds of scripts. Those of a workflow have `agent`, `parallel`, `pipeline`, `phase` and `log`. Those of a plugin have `call`, `print` and `console.log`. A plugin runs one with `run_calls`, which asks nobody, so it has to make each call with `Job::caller`. `Whose` notes whether a call brought text by others, and puts the mark before the result. The guard reads this mark on the result of any tool, so the text counts as by others at once. `Ran::lost` says how many bytes of what a script printed were not kept.

docs/plugins.md: [plugins/scripts](../plugins/scripts/src/lib.rs) is an example of a tool that calls others. Once the user sends a message for now, calls that such a tool makes and that have not started come back as an error that says so. `Job::holds_key` tells whether a text holds a key or password.

README.md, plugins row: [plugins/scripts](plugins/scripts) lets an agent read and search a lot with one script and get only the answer.

### open
Nothing is open from the six findings.

- Limit that stays: a script that puts a key together from pieces can still send it to the web unnoticed. The check knows only whole keys, as the guard's own check does.
- For N57: skipping calls after a message sits in the base, so it will also hold for changes and commands made by scripts.
- For the merge: run crates/harness/tests/database.rs, which I did not run. The shared build folder can mix builds of several worktrees, so touch crates/harness/src/lib.rs before trusting a run there.

## Report on self-made tools (N57)

Built in `plugins/own-tools` (the tools `ToolDraft`, `ToolTry`, `ToolOffer`, `ToolVersions`, `ToolBack` and `own_NAME`), on `plugins/scripts`.

| Criterion | Tests in `plugins/own-tools/tests/own_tools.rs` | Result |
|---|---|---|
| 5.1 | `a_tool_of_its_own_gains_no_rights`, `an_offer_and_going_back_ask_and_respect_a_no`, `a_text_that_changes_while_the_user_is_asked_does_not_run` | passed |
| 5.2 | `work_goes_on_while_a_tool_is_made`, `a_tool_that_was_loaded_never_changes_its_schema` | passed |

Decided (D1): a self-made tool can also use Edit, Write, NotebookEdit, Bash and PowerShell, if its text says so. Each such call is asked about
as if the agent made it. Free scripts and trials only read. A trial can pretend what such a call gives.

## Report on the browser (N59) and issue 194

| What | Tests | Result |
|---|---|---|
| Issue 194 | `crates/harness/tests/mcp.rs` `a_schema_that_is_odd_further_down_does_not_make_requests_fail`, `a_schema_that_is_right_stays_as_it_is`, and for a server that comes while the session runs `tests/mcp_add.rs` `an_odd_schema_of_an_added_server_is_repaired_too` | passed |
| The part of 5.4 without a browser | `crates/harness/tests/browser.rs`, 9 tests, with a script in the place of `npx` | passed on Linux. The tests are for Unix only |
| 5.4 on the developer's computer, Windows and macOS | | skipped |

Beside the tests, the real `@playwright/mcp@0.0.88` was run once through the harness on Linux with a Chromium: it opened a page of a local
server, its title and text came back marked as text by others, each step asked, and only its own profile was written to.

**Left out of the browser: only `browser_run_code_unsafe`**, since it gets past rules that hold elsewhere. Tried on the real server: its code read a
private file with `setInputFiles` and with `page.goto('file://...')`, and wrote a file outside of the folder of the server. A rule such as `Read(secret/**)`
or the one for files with keys would not stop that, as the guard can't tell it from the text of the code. Upload, drop and `browser_evaluate` ask like any
other call. The same trial showed that the server refuses files for an upload from outside its folder, and that code in a page reaches no `file://`.
So the user has to put a file into `browser/files` in the home before it can be uploaded.
No agent can read the folder of the browser with other tools. What a page wrote there would come without the mark of text by others, which R2 needs. So
downloads are for the user alone.

## Report on what lasts, and on the programs

| What | Tests | Result |
|---|---|---|
| Rules for a proposed server | `crates/harness/tests/mcp_add.rs` `a_rule_that_lasts_is_for_one_exact_server_and_not_for_its_name`, `the_question_names_the_rules_that_let_the_tools_of_the_server_run` | passed |
| Lasting yes for a tool | `plugins/keep/tests/keep.rs` `a_yes_that_lasts_is_for_the_exact_text_that_the_user_was_shown`, `what_the_user_takes_back_counts_at_once`, `no_agent_makes_a_yes_that_lasts` | passed |
| Kept servers | `plugins/keep/tests/keep.rs` `a_kept_server_starts_as_it_was_agreed_to_and_its_tools_still_ask`, `a_kept_server_that_became_another_or_is_denied_does_not_start`, `what_an_agent_could_change_or_what_is_another_each_time_can_not_be_kept` | passed |
| The programs | `programs/assistant/tests/assistant.rs` `a_conversation_has_a_browser_and_proposed_servers_as_the_user_chose`, `a_tool_of_its_own_is_kept_by_the_user_in_the_window_and_by_no_agent`; `programs/misan` `a_browser_is_there_only_if_the_user_says_so_and_what_agents_bring_has_its_commands`, `it_works_in_the_folder_of_the_user_without_tools_by_agents`; `programs/discord/src/front/tests.rs` `a_tool_of_its_own_needs_the_owners_yes_to_its_whole_text` | passed |

**Three tests were changed**. In `programs/assistant/src/main.rs`, `the_window_shows_what_was_learned_and_takes_it_back` lists the new commands `tools` and `mcp`
beside the others. The other two, since the behaviour that they held changed: in `mcp_add.rs`, `the_question_names_the_rules_that_let_the_tools_of_the_server_run`
and `a_server_that_changed_what_it_says_since_another_session_asks_though_a_rule_allows_it` had rules that went by the name of a proposed server. They
have the exact program or address now, and the first also checks that the name alone does not count.

**The program `misan` moved** from `crates/tui` to `programs/misan`, with its tests, as a package `misan`. It needs a plugin now, and `tests/layers.rs`
lets nothing in `crates/` depend on one. Git follows the files as renamed, so changes to `crates/tui/src/main.rs` on other branches merge into
`programs/misan/src/main.rs`. `crates/tui` lost its feature `claude`, and `scripts/base-alone.sh` no longer builds `misan`.

### Choices that the developer may want to change
- The program `misan` and the assistant also have the tool `ToolScript` (N14) now. In the assistant, `--off tools` turns it, self-made tools and proposed
  servers off.
- In Discord, the conversations of the owner have all of this too, with `--browser on` and the commands `!tools` and `!mcp`. A text that Discord would cut
  or show in another way comes as a file, since the owner can agree to it for later sessions.
- A kept server starts in a folder of its own (`servers/NAME` in the home) and not in the project, where an agent could put files that change
  what `npx` or `python -m` start. So a kept server needs whole paths.
- A server can't be kept if it names something in the project or a granted folder, wherever in its command, if it loads its program without a fixed version, if
  it hands a shell or an interpreter a text (`sh -c`, `node -e`), if an interpreter gets a folder, or by an address without encryption on another computer. Of
  what loads a program, only `npx`, `bunx` and `uvx` with the package right at the start can be kept. Which programs load others is a list, so one that is
  not on it can be kept.
- What an agent writes after it read a tool that text by others may have shaped counts as shaped by it too, also under another name.
- `misan` in the user's own folder as the project has no self-made tools and no proposed servers, since `.misan` lies in the project then.

### What the independent attack found
17 faults, each shown by a failing test first and repaired. The gravest: a kept server could run a file of the project that was named inside a longer argument, a
folder, or a line for a shell; and a file that the browser tools wrote to `node_modules/.bin` could be a program of the browser's next start.

### Suites, on Linux, compared with `cbc88c3`
All tests of the workspace pass but four, which fail on `cbc88c3` in the same way here: `output_that_arrives_in_pieces_stays_readable`, and, since the folder for test
databases lies in the repository when the tests run as root in a clone there, `the_line_that_windows_starts_each_hour_does_what_is_due`,
`of_programs_that_look_at_once_each_due_round_is_done_by_one` and `the_server_gets_no_key`. No test of `cbc88c3` is missing. Windows, macOS and a real model: skipped.

### Limits
- Whoever reads the files of a tool with Read, and not with `ToolVersions`, gets them without the note on text by others. `NAME.json` has it.
- A letter of another alphabet that looks like one from a to z is allowed in a script. The question names all such letters.
- What a kept program loads by itself, such as other files of a script or the packages that a package needs, is not looked at.
- `browser.rs` names what the harness can't see of the browser: where links, forms, scripts of a page and redirects lead.
- Two programs with the same home can't use the browser at the same time, since a profile belongs to one browser.
- The tools of one home are there for all of its conversations, so a service gets to see their descriptions and texts wherever they were written.
- A yes that the user takes back with `/tools ask` still holds in an open session in which they also said yes to the tool itself.

### doc_changes
**README.md**, programs: `cargo run -p misan-tui -- ...` becomes `cargo run -p misan -- ...`. In the table of folders, `crates/tui` is only "the window in
the terminal", and there is a new row: "[programs/misan](programs/misan) | The program `misan`: a session in the window, or one task without it". In the plugins:
"[plugins/own-tools](plugins/own-tools) lets an agent write tools for itself, and [plugins/keep](plugins/keep) lets the user look at them, keep and remove them, and the same
for MCP servers that an agent proposed."

**README.md**, commands of the window:
| `/tools`, `/tools show NAME [VERSION]` | the tools that agents wrote, and the whole text of one |
| `/tools keep NAME [VERSION]`, `/tools ask NAME`, `/tools remove NAME` | lets this exact text run without a question in later sessions, takes that back, takes the tool away |
| `/mcp`, `/mcp show NAME`, `/mcp keep NAME`, `/mcp remove NAME` | the same for MCP servers that an agent proposed. A kept one starts with each session, and its tools still ask |

"Keeping shows all of it first, and counts once the same is typed again. `--browser on` gives the agent a browser with a profile of its own. It needs Node.js and
Chrome. You are asked about each step. If you sign in there, the agent can use that, so a rule that allows its tools covers your accounts there too."

**docs/architecture.md**, "What keeps the work in bounds": "**`own-tools`** lets an agent write tools as scripts that can only call other tools. The user says yes to the exact
text. The files are read again before each use, and what was read is what runs. The yes ends with the session. **`keep`** holds what the user wants to last: the
fingerprints of such texts, and proposed MCP servers with their exact program and a hash of each file that they name. Only its commands write that, the files are closed to all
agents (`Settings::close`), and nothing about it is offered by a tool."
And for the browser: "`tools/browser.rs` sets up the MCP server of Playwright at a fixed version. It runs in a folder of its own, gets no `PLAYWRIGHT_MCP_` variable
that leads elsewhere, and `Plan::opens` has the guard hold each address that a call names to the user's rules for WebFetch. No agent reads its folder."
And for MCP: "A server that an agent proposed carries `Server::proposed`. Its calls have it in `Plan::server` exactly as it was agreed to, and the guard only takes an allow rule that names just that. Schemas
of all MCP servers are made valid for JSON Schema 2020-12 at every depth (`tools/mcp_schema.rs`). What can't be said in a valid way is told in words where it stood."

**docs/plugins.md**: "`Shelf::servers` and `Shelf::end_server` let a program show its user the servers that were added, and take one away."

**spec/NEXT_PHASE.md**: N57, N58 and N59 built. 5.1, 5.2, 5.3 proved. 5.4 is left for the developer's computer. Decided there: self-made tools can change things, each
time with the guard; a yes that lasts is a setting that the user makes with `/tools keep` and `/mcp keep`.

**spec/COVERAGE.md**, new lines:
- A6: a self-made tool runs only with a yes to its exact text, and going back to an earlier version asks. Tests: `a_tool_of_its_own_gains_no_rights`, `an_offer_and_going_back_ask_and_respect_a_no`,
  `a_text_that_changes_while_the_user_is_asked_does_not_run`.
- A3: each call of such a tool is one for the guard, with the refusals of the session. Tests: `a_tool_of_its_own_gains_no_rights`, `a_deny_rule_for_a_tool_holds_under_its_later_names`.
- A7: what a tool read leaves the computer only with a yes, also by a command that a rule allows. No key comes into a tool. Tests: `what_a_tool_read_leaves_the_computer_only_with_a_yes`, `no_key_comes_into_a_tool`.
- R2: the question says that an agent wrote it and whether there was text by others. Test: `the_question_says_that_an_agent_wrote_it_and_whether_it_had_text_by_others`.
- R3: a yes doesn't go into the next session, unless the user keeps it. Tests: `a_yes_ends_with_the_session_unless_the_user_keeps_it_for_the_exact_text`, `a_yes_that_lasts_is_for_the_exact_text_that_the_user_was_shown`, `no_agent_makes_a_yes_that_lasts`.
- R4: Tests: `work_goes_on_while_a_tool_is_made`, `a_tool_that_was_loaded_never_changes_its_schema`.
- R6: files that are damaged, half written or changed by hand are told. Tests: `what_a_crash_or_a_hand_left_there_stops_no_session_and_is_told`, `two_sessions_that_save_at_once_lose_no_version`.
- MCP: Tests: `a_rule_that_lasts_is_for_one_exact_server_and_not_for_its_name`, `a_kept_server_starts_as_it_was_agreed_to_and_its_tools_still_ask`, `a_kept_server_that_became_another_or_is_denied_does_not_start`,
  `a_schema_that_is_odd_further_down_does_not_make_requests_fail`.
- Browser: Tests: `the_browser_gets_a_profile_of_its_own`, `an_address_that_webfetch_would_not_load_does_not_reach_the_browser`, `what_the_rules_close_for_webfetch_is_closed_for_the_browser_too`,
  `what_the_browser_reads_counts_as_text_by_others`, `no_agent_reads_the_profile_or_changes_what_the_browser_starts_with`, `without_node_the_message_says_so_in_one_sentence`.


## Report on joining the terminal

`claude/plan-n60-terminal` (b5303d5) is merged, with the repairs of step 1 that it stood on. In `guard.rs`, both sides are kept: what was declined for a shell is declined
for `McpAdd` and for a terminal, and the question for a password shows the signs that can't be seen by the same, longer list as all others.

| What | Tests | Result |
|---|---|---|
| Through the program `misan`, in a real terminal | `programs/misan/tests/window.rs` `a_password_that_the_user_types_in_the_window_reaches_the_program_and_no_record`: opens a terminal, answers a question, types a password with keys, closes it. The password is in no table, record, kept or sent request, nor on the screen | passed |
| The hidden prompt in the window | `crates/tui/src/tests.rs` `a_password_is_typed_unseen_and_only_once_the_question_was_read` | passed |
| `Judged` passes it on | `programs/assistant/src/host/tests.rs` `in_auto_mode_the_user_types_a_password_and_no_model_hears_of_it` | passed |
| No password over Discord | `programs/discord/src/front/tests.rs` `nobody_types_a_password_over_discord_and_the_owner_is_told_why` | passed |
| A terminal is no way to what the user keeps, or to the browser's profile | `plugins/keep/tests/keep.rs` `a_terminal_changes_nothing_that_the_user_keeps_and_reads_no_profile` | passed |

**An agent that didn't write it attacked the joined state** and found five faults, each repaired with a test that failed before:
- Another session could take the place of the one in the window while the user typed a password, and the rest of it went to the model as a message
  (`a_password_is_not_sent_to_the_model_when_another_session_takes_over`). Now the other session waits for that, and once the prompt closes, keys go nowhere until none came
  for half a second (`the_rest_of_a_password_goes_nowhere_when_the_question_closes_by_itself`, `an_enter_too_many_after_a_password_sends_no_half_written_message`).
- A password pasted with its line break never reached the program (`a_pasted_password_ends_at_its_line_break_as_terminals_send_it`, and through `misan` itself).
- Letters typed too early were dropped without a word (`the_user_sees_that_the_first_letters_of_a_password_were_not_taken`).
- A command with line breaks could speak for the harness in the question (`a_command_can_not_speak_for_the_harness_in_the_question_for_a_password`).
Whoever was writing a message as the prompt opens has to press Enter before they can type a password. **Open, and older than this step:** in the questions about calls,
line breaks of a command are shown as they are, so there a text can look like words of the harness too.

`misan` always has terminals. In the assistant, `--off terminal` turns them off. What the report below says of the programs as missing is built.

## Handover of the terminal (N60)

For the session that joins the steps. The code counts. **Remove this file before the pull request.** The design of the approval history is
on the branch `claude/plan-n63-approvals` now.

### State
Built, attacked by an independent agent, and repaired. Linux only. **Skipped by the developer:** Windows (it compiles for
`x86_64-pc-windows-gnu`, but never ran) and macOS (neither compiled nor run).

| Criterion | Tests in `plugins/terminal/tests` |
|---|---|
| 5.5, a program with questions is run to its end | `terminal.rs`: `a_program_with_questions_runs_to_its_end`, `answers_that_are_known_need_one_question` |
| 5.5, a forbidden command runs 0 times | `terminal.rs`: `a_forbidden_command_runs_in_no_way`, `a_shell_that_reads_the_terminal_itself_is_checked_as_well_and_comes_back`; `attacks.rs`: the part "Rules" |
| 5.5, a typed password is in no record | `terminal.rs`: `a_typed_password_is_in_no_record` (table, events, requests, files), `a_typed_password_is_in_no_kept_request` (N49, and what went over the line); `attacks.rs`: the part "Passwords" |
| No process is left | `terminal.rs`: `nothing_is_left_after_close`, `close_ends_what_hides_from_it_and_works_though_its_helper_was_killed`, `nothing_is_left_after_the_shell_itself_ended`, `no_terminal_outlives_the_session`, `nothing_is_left_after_the_harness_was_killed`; `attacks.rs`: `the_watcher_is_killed_and_the_session_ends` |
| No endless wait | `attacks.rs`: the part "Waits" |
| R1, 0.6 | `terminal.rs`: `a_no_lasts_whatever_stands_before_the_line`, `an_effect_is_asked_about_though_a_rule_allows_the_tool`; `crates/harness/tests/typed.rs` |
| R4, 0.5 | `terminal.rs`: `the_tools_are_held_back_and_nobody_is_asked_to_open_or_look` |

### The processes `sleep 71001`, `71003` and `71005`
A way out that still existed. The helper that ends everything was a child of the harness. Whoever killed the harness with all its
children, as a runner does that cuts off a test, killed the helper too, and what had cut itself loose from the shell went on. A test shows
it: the version before leaves three of six programs behind. Now the helper is no child of the harness. That the three came about in just this
way on the other computer can't be proven any more. The tests now also end what they started if they fail, their programs end by themselves
after some minutes, and each run knows its own.

### What the attack found, and what was changed
Each has a test that failed before.
- **Commands:** a shell that was stopped and called back (`fg`) was forgotten, with its folder. So was what `jobs -x` and a background `&` leave.
  `cd -` could lead to an unknown folder. History signs before other signs than letters, `histchars`, a terminal that drops Enter, and
  `declare -l` on the variable of the driver let a text through that the guard had not seen. Lines that a program had not read went to the next one.
- **Ctrl-C** got stuck behind long lines that nobody read. Now no more than 4050 bytes can wait for a program, and the agent is told.
- **Passwords** showed in part where the start of long output was dropped, where one came in two pieces after the program, where one begins
  with another, with a space at the end, in another terminal, and in the name of a folder.
- **Warnings:** the question for a password now also names files in the project, and those that changed since the session began, if what runs
  names them. Before, it only knew what the tools for files had written.
- **`Approver::secret`** did not get through `habits`, the clock of `outcomes` and the example, which stand before the user. Now it does. Known
  keys are taken out of the question.
- **Results:** `$?`, `break`, `set -x`, `TMOUT`, a title without an end, junk in the pipe of the driver, and a wait for noise from the background.

### For the programs
- Register `misan_plugin_terminal::Terminals`.
- Implement `Approver::secret` where a person sits at the screen. Show the `SecretAsk` by its `Display`, type without an echo, record nothing. `None` if
  they don't want to. Never by a model, and never over a chat service: leave the default there (Discord).
- `Judged` in `programs/assistant/src/host/auto.rs` stands before the owner and has no `secret` yet, so nobody can type one behind it. It has to pass it
  on to `owner` as it is.

### Changes outside of the plugin
- `crates/harness/src/tools/mod.rs`: `Plan.typed`, `Typed`, `ShellKind`, `Plan::commands`, `Output.by_others` (can only add the mark for text by others).
- `crates/harness/src/guard.rs`: `Secret`, `SecretAsk`, `Approver::secret` (default: nobody types one), `Job::secret`, `Job::brings_text`. In `clear`, for a plan with
  `typed`: the deny and ask rules of the shell hold over each way to read the text, and its allow rules don't. `would_run` moved from `Guard` to `Shared`.
- `programs/assistant/src/host/auto.rs`: `plainly_dangerous` also reads the answers and earlier lines of TerminalSend.
- New dependencies of the plugin: portable-pty 0.9.0 (MIT), on Windows win32job 2.1.0 (MIT/Apache-2.0), on Unix nix 0.28.0 (the version that portable-pty uses).

### Text for spec/NEXT_PHASE.md, N60
"Built as plugins/terminal (`Terminals`), checked on Linux. Windows and macOS were never run. No program registers the plugin yet, and none can show
the password prompt yet."

### Lines for spec/COVERAGE.md
"N60, 5.5: plugins/terminal/tests/terminal.rs `a_program_with_questions_runs_to_its_end`, `a_forbidden_command_runs_in_no_way`,
`a_typed_password_is_in_no_record`, `a_typed_password_is_in_no_kept_request`, `nothing_is_left_after_the_harness_was_killed`; attacks.rs; crates/harness/tests/typed.rs.
Not covered: Windows and macOS."

### Text for the documentation of tools and plugins
"**Terminals.** The plugin `terminal` gives the main agent a shell that stays open, for programs that ask questions. Its tools are held back until the model looks for them: TerminalOpen, TerminalSend, TerminalRead, TerminalPassword, TerminalList, TerminalClose. Up to 8 can be open.
- Each line that is sent is asked about like a command, together with what the shell remembers. With `answers`, one question covers a command and the answers to it; those that the program did not ask for are not typed, and the agent is told so. To open, read, list, close and press Ctrl-C needs no question.
- Your deny and ask rules for Bash (on Windows: PowerShell) hold here too. Allow rules for Bash don't, since an open shell has other folders and variables. To allow lines without a question, write rules for TerminalSend. A rule that denies all of Bash closes terminals as well.
- Passwords are typed by you, never by the model. The question shows what runs, all that was sent to that terminal and which files it may run that the agent wrote or could have written. The password is taken out of what the terminal shows and is not saved. Without a program that can ask you, nobody types one.
- Closing a terminal ends all that was started in it, and so do the end of the session and a crash. A resumed session has no terminals, and the agent is told so.
Limits:
- A program that you let run can do anything, as with Bash. What a line does is a guess from its text. A command that is put together in ways that the guard doesn't
  follow, such as from pieces that `read` took in, leads to a question like all others, but a deny rule may not see it.
- A program outlives the terminal if it leaves the session, and clears its environment or writes over it, and has no parent in the terminal any more. So
  may one that runs as root. If the harness still runs, it must also have let go of the terminal.
- A password of less than 8 characters is only hidden in the terminals. Any password that a program changes, for example by encoding it, is shown.
- No more than 4050 bytes can wait for a program that doesn't read (macOS: 1010).
- Keys that commands don't get are missing here too. On Windows, Ctrl-C can end the shell."

For plugin authors: "A tool that types into an open shell sets `Plan::typed`, with all that the shell remembers in the text of `Access::Shell`. A program that can show a hidden prompt implements `Approver::secret`; it must not record what is typed, and no model and no chat service may answer it."

### Known limits beside these
- A short password that is the name of a folder can stand in what a reviewer or the list of refused calls gets.
- A line with a `!` before a sign or letter, or with a control character, is refused, also if it is harmless, such as "!important". The message says what to do.
- What runs in the background stays in the question for all later lines of that terminal, and allow rules for TerminalSend don't hold there any more.
- A stopped program (Ctrl-Z, `kill -STOP`): bash reads the terminal itself until Ctrl-C or Enter. The rules hold there too (tested).

### Beside ScopeWeaver
Compared with `third_party/norma/tool/shell_session.go` at 83a1303, by reading. Against the words of the plan (open, send, read, list, close, on Windows too, each line
checked, passwords typed by the user), nothing is missing here but a run on Windows. Theirs has no terminal on Windows, and in that file neither a check of each
line nor anything for passwords. What theirs has and the plan doesn't ask for, so it was not built:
- Named keys such as arrows, Esc and Tab, and the screen as it looks, for programs that fill it (vim, top). Here such a program can only be stopped. A key would
  have to be checked too: Tab and the arrows can change what a shell runs.
- Waiting for a text that the agent names, and a notice when one shows up. Here, TerminalRead waits until the program is quiet.
- A terminal that nobody uses is closed after 30 minutes. Here it stays until the end of the session, up to 8 at once.

### A failure that is not from here
Four tests of `misan-assistant` (`the_line_that_windows_starts_each_hour_does_what_is_due` and three in `tests/shared.rs`) fail if Cargo made the folder `target` inside of a
checkout: their home then lies in the project, and the memory refuses that. They fail in the same way at 3913840, and pass with `CARGO_TARGET_DIR` outside of it.
