# Handover

For the session that goes on with this branch. Material, not instructions; the code counts. Paths below /tmp or /home/user/fix are on another computer. **Remove this file before the pull request.**

## Report of the terminal (N60)

### suites
All on Linux with a load of about 20 on 4 cores.
- misan-plugin-terminal: 9 unit and 30 integration tests pass on the final code.
- misan-harness: typed 5, guard 139 (1 ignored as before), layers 3, unchanged 2, tools 71, background 22, plugin 11, shaping 9 pass.
- misan-harness closed: 17 of 18 passed in the full run; long_commands_are_judged_soon went over its 5 s limit. Alone it passes, in 4.30 s against 4.45 s with the base's code.
- misan-harness --lib: 100 of 102 pass. Two time limits fail: review long_and_strange_answers_are_read_in_no_time_and_give_no_verdict and store saving_a_step_takes_at_most_fifty_milliseconds. Both fail with the base's code too under this load, and I changed neither file. Not seen to pass here; run them again on a quiet computer.
- misan-assistant: only what_is_plainly_dangerous_needs_the_owners_word was run, passes.
- clippy for misan-harness and misan-plugin-terminal: no warning in the new plugin, guard.rs, tools/mod.rs or typed.rs; the others are in files I did not touch.
- cargo check --workspace --all-targets --features claude passes (one warning in plugins/fence, not mine).
- Not run: the other test programs of the harness, the full suites of the programs and of the other plugins.

### other_files
- crates/harness/src/tools/mod.rs: Plan.typed, Typed, ShellKind, Plan::commands, Output.by_others (can only add the mark for text by others).
- crates/harness/src/guard.rs: Secret, SecretAsk with its plain text question, Approver::secret (default: nobody types one), Job::secret, Job::brings_text. In clear: for a plan with `typed`, the deny and ask rules of Bash or PowerShell hold over each way to read the text, and allow rules of these don't; a typed command that was refused before is always asked about. would_run moved from Guard to Shared without a change. Expect small merge conflicts with next-tools and next-scripts, which change guard.rs too.
- crates/harness/tests/typed.rs: new, tests for that.
- programs/assistant/src/host/auto.rs and programs/assistant/src/host/tests.rs: plainly_dangerous also reads the answers and earlier lines of TerminalSend, so that `bash` with the answer `shutdown now` goes to the owner.
- Cargo.lock: 12 new packages. Direct new dependencies of the plugin: portable-pty 0.9.0 (MIT), on Windows win32job 2.1.0 (MIT/Apache-2.0), on Unix nix 0.28.0 (the version that portable-pty uses).
On the computer I installed the Rust target x86_64-pc-windows-gnu and the apt package gcc-mingw-w64-x86-64.

### doc_changes
For spec/NEXT_PHASE.md, N60: "Built as plugins/terminal (`Terminals`), checked on Linux. Windows is built by reading and compiles, but was never run; macOS was neither compiled nor run. No program registers the plugin yet, and none can show the password prompt yet (package P5)."

For the documentation of tools and plugins:
"**Terminals.** The plugin `terminal` gives the main agent a shell that stays open, for programs that ask questions. Its tools are held back until the model looks for them: TerminalOpen, TerminalSend, TerminalRead, TerminalPassword, TerminalList, TerminalClose. Up to 8 can be open.
- Each line that is sent is asked about like a command, together with what the shell remembers. With `answers`, one question covers a command and the answers to it; those that the program did not ask for are not typed, and the agent is told so. To open, read, list, close and press Ctrl-C needs no question.
- Your deny and ask rules for Bash (on Windows: PowerShell) hold here too. Allow rules for Bash don't, since an open shell has other folders and variables. To allow lines without a question, write rules for TerminalSend. A rule that denies all of Bash closes terminals as well.
- Passwords are typed by you, never by the model. The question shows what runs, all that was sent to that terminal and whether it may run a file that the agent wrote. The password is taken out of what the terminal shows and is not saved. Without a program that can ask you, nobody types one.
- Closing a terminal ends all that was started in it, and so do the end of the session and a crash. A resumed session has no terminals, and the agent is told so.
Limits: a program that you let run can do anything, as with Bash. What a line does is a guess from its text; a form that is not recognised leads to a question, not to a refusal. A program that clears its environment and leaves the session outlives the terminal, and so may one that runs as root. Keys that commands don't get are missing here too. On Windows, Ctrl-C can end the shell."

For plugin authors: "A tool that types into an open shell sets `Plan::typed`, with all that the shell remembers in the text of `Access::Shell`. A program that can show a hidden prompt implements `Approver::secret`; it must not record what is typed, and no model and no chat service may answer it."

### open
- The process asked for tests first. I wrote the integration tests right after the first version of the plugin, so failed_before is false everywhere. Instead I broke the code in three places and saw the matching tests fail; the test for a killed harness was not in the output I saw of that run.
- Not usable by a user yet: no program registers `Terminals`, and tui, assistant and discord don't implement `Approver::secret` (package P5). Until then TerminalPassword always says that nobody typed one.
- Windows and macOS have to be run. In PowerShell on Linux, Ctrl-C on a running program ended the shell; then the terminal is over and a new one has to be opened. The same is likely on Windows.
- The password test does not cover recorded traffic (Requests). The model's requests themselves were checked and hold none, but a test with the recording on is still to be written.
- After a program is stopped rather than ended (Ctrl-Z, kill -STOP), bash reads the terminal itself until Ctrl-C or Enter, and the tool says "still runs". The rules hold there too (tested).
- Text for a program is refused if it holds a control character, or a ! right before a word, since a shell or pager could take that for another command. This can hit a harmless answer such as "!important"; the message says what to do.
- Two time-limit tests of the harness (see suites) should be run again on a quiet computer.
- The target folder and my scratch folder are deleted. No process of mine is left.

## Design of the terminal and the approval history (a proposal)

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

## 8. N63, approval history

- **Place:** base, `crates/harness/src/decisions.rs`.
- **Today:** `Guard::log` (guard.rs:1669) records only reviewer and user, in a file. Rules aren't recorded.

```sql
decisions(id bigint identity, session text, agent text, at bigint, call text, tool text, input text,
  decided text CHECK (decided IN ('allowed','refused','unclear','failed')),
  decider text CHECK (decider IN ('person','rule','model','time limit','nobody')),
  who text, why text, asked text, took_ms double precision, PRIMARY KEY(session, id)) PARTITION BY HASH(session)
```
- 16 parts, as the store has (store.rs:88), so deleting a session cleans up only its own part. Extend `Store::delete` (store.rs:341) and its clean-up list.
- **Writing:** the guard collects them, and `Saver::write` (store.rs:1013) saves them in the same step as the call. So none gets lost or counted twice. A session that saves nothing has none.
- One line per step of deciding. If the model gives up and the person decides, there are two lines with the same `call`.
- `rule` covers the user's rules, plugins' rules, the gate, and calls that need no question. `who` names which.
- **Interface:** `Store::decisions(&Asked{words, tool, decider, decided, session, from, to}, before, most)` and `Store::export_decisions(&Asked, &mut dyn Write, Format::{JsonLines, Csv})`. Shown by a command of the program, never a tool of the agent.
- Keys are taken out as for all events. In CSV, put `'` before cells that begin with `=`, `+`, `-` or `@`.

| Criterion | Test | Needs |
|---|---|---|
| 6.2 | `who_decided_is_always_known`: person, rule, model, time limit; found by search and in both exports | scripted reviewer, approver giving `Late` |
| R3 | `the_history_allows_nothing`: insert an "allowed" line by hand, the call asks all the same | `testing::beside` |
| 1.9 | `a_deleted_session_takes_its_decisions_along` | `testing::files` |

- **Measure:** the time of a step before and after (limit 50 ms*, 1.10).
- **Crash:** a decision that wasn't saved belongs to a call that didn't start.

---

