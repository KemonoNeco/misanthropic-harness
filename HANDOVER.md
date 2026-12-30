# Handover of the terminal (N60)

For the session that joins the steps. The code counts. **Remove this file before the pull request.** The design of the approval history is
on the branch `claude/plan-n63-approvals` now.

## State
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

## The processes `sleep 71001`, `71003` and `71005`
A way out that still existed. The helper that ends everything was a child of the harness. Whoever killed the harness with all its
children, as a runner does that cuts off a test, killed the helper too, and what had cut itself loose from the shell went on. A test shows
it: the version before leaves three of six programs behind. Now the helper is no child of the harness. That the three came about in just this
way on the other computer can't be proven any more. The tests now also end what they started if they fail, their programs end by themselves
after some minutes, and each run knows its own.

## What the attack found, and what was changed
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

## For the programs
- Register `misan_plugin_terminal::Terminals`.
- Implement `Approver::secret` where a person sits at the screen. Show the `SecretAsk` by its `Display`, type without an echo, record nothing. `None` if
  they don't want to. Never by a model, and never over a chat service: leave the default there (Discord).
- `Judged` in `programs/assistant/src/host/auto.rs` stands before the owner and has no `secret` yet, so nobody can type one behind it. It has to pass it
  on to `owner` as it is.

## Changes outside of the plugin
- `crates/harness/src/tools/mod.rs`: `Plan.typed`, `Typed`, `ShellKind`, `Plan::commands`, `Output.by_others` (can only add the mark for text by others).
- `crates/harness/src/guard.rs`: `Secret`, `SecretAsk`, `Approver::secret` (default: nobody types one), `Job::secret`, `Job::brings_text`. In `clear`, for a plan with
  `typed`: the deny and ask rules of the shell hold over each way to read the text, and its allow rules don't. `would_run` moved from `Guard` to `Shared`.
- `programs/assistant/src/host/auto.rs`: `plainly_dangerous` also reads the answers and earlier lines of TerminalSend.
- New dependencies of the plugin: portable-pty 0.9.0 (MIT), on Windows win32job 2.1.0 (MIT/Apache-2.0), on Unix nix 0.28.0 (the version that portable-pty uses).

## Text for spec/NEXT_PHASE.md, N60
"Built as plugins/terminal (`Terminals`), checked on Linux. Windows and macOS were never run. No program registers the plugin yet, and none can show
the password prompt yet."

## Lines for spec/COVERAGE.md
"N60, 5.5: plugins/terminal/tests/terminal.rs `a_program_with_questions_runs_to_its_end`, `a_forbidden_command_runs_in_no_way`,
`a_typed_password_is_in_no_record`, `a_typed_password_is_in_no_kept_request`, `nothing_is_left_after_the_harness_was_killed`; attacks.rs; crates/harness/tests/typed.rs.
Not covered: Windows and macOS."

## Text for the documentation of tools and plugins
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

## Known limits beside these
- A short password that is the name of a folder can stand in what a reviewer or the list of refused calls gets.
- A line with a `!` before a sign or letter, or with a control character, is refused, also if it is harmless, such as "!important". The message says what to do.
- What runs in the background stays in the question for all later lines of that terminal, and allow rules for TerminalSend don't hold there any more.
- A stopped program (Ctrl-Z, `kill -STOP`): bash reads the terminal itself until Ctrl-C or Enter. The rules hold there too (tested).

## Beside ScopeWeaver
Compared with `third_party/norma/tool/shell_session.go` at 83a1303, by reading. Against the words of the plan (open, send, read, list, close, on Windows too, each line
checked, passwords typed by the user), nothing is missing here but a run on Windows. Theirs has no terminal on Windows, and in that file neither a check of each
line nor anything for passwords. What theirs has and the plan doesn't ask for, so it was not built:
- Named keys such as arrows, Esc and Tab, and the screen as it looks, for programs that fill it (vim, top). Here such a program can only be stopped. A key would
  have to be checked too: Tab and the arrows can change what a shell runs.
- Waiting for a text that the agent names, and a notice when one shows up. Here, TerminalRead waits until the program is quiet.
- A terminal that nobody uses is closed after 30 minutes. Here it stays until the end of the session, up to 8 at once.

## A failure that is not from here
Four tests of `misan-assistant` (`the_line_that_windows_starts_each_hour_does_what_is_due` and three in `tests/shared.rs`) fail if Cargo made the folder `target` inside of a
checkout: their home then lies in the project, and the memory refuses that. They fail in the same way at 3913840, and pass with `CARGO_TARGET_DIR` outside of it.
