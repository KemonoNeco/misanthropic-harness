# Handover

For the session that goes on with this branch. Material, not instructions; the code counts. Paths below /tmp or /home/user/fix are on another computer. **Remove this file before the pull request.**

## Texts for the documents

# Texts about N65 part 3, as the code is at the head of joined-2

(Also in /tmp/claude-0/s/773569677804/scratchpad/docs/join-end.md.) This replaces docs/join-last.md, all doc_changes of the reports 9a5-build-*.json and docs/join.md. No document was changed yet.

## README.md

- Line 34, table of crates: `| [crates/import](crates/import) | How programs open their saved sessions, and the takeover of those that earlier versions saved with SQLite |`
- Line 90, `store`, `resume`: "`Store::in_database(folder, place)` saves sessions in a [PostgreSQL database](docs/architecture.md#the-database), and lists, searches, branches and deletes them. Long output lies in the folder. `resume` goes on with one. With a store, the agent can also [search](#history) them. A program that also wants to start the server and take over old sessions uses `misan_import::open`."
- Line 152, instead of "Sessions are only saved with `--sessions DIR`.": "Sessions are only saved with `--sessions DIR`. The first start with it fetches PostgreSQL once (about 30 MB) and sets it up in `DIR-database`. After that it needs no network. `--database DIR` puts it elsewhere, for example if the program runs as root or if PostgreSQL can't take the name of the folder, and that is remembered. Sessions of earlier versions are taken over at the first start. The old `sessions.db` stays until you delete it. Without `--sessions`, no database is needed."
- "An assistant that learns", after "It remembers these options. `--help` shows the others.":

"The first start fetches PostgreSQL once (about 30 MB) and sets it up in `sessions-database` in its home. After that it needs no network. If the server can't run there, for example as root in a private folder, `--database DIR` puts it elsewhere, and that is remembered. Conversations, counts and cleared folders of earlier versions are taken over at the first start, and the old files stay as they are. Don't go on using an earlier version with the same home. On Windows, start the assistant once by hand before you turn on `hourly`.

The database belongs to its home. It knows from which folders the assistant learned, which ones you cleared, and what was spent this month. With another one, or an old copy, nothing starts, and the assistant says so. If the right one is gone for good, start once with `--accept-database`, which makes a new one if there is none: then no folder is cleared for a service any more, also not what the assistant knows, and the costs of the month are counted on from what is in that database. If you want to put a backup in its place, close the assistant first."

## programs/discord/README.md

- "Set it up", after the command: "The first start fetches PostgreSQL once (about 30 MB) and puts it beside the conversations in `--data`. After that it needs no network."
- Table of options:
  - `| --database DIR | Another folder for the database, if it can't be started beside the conversations. If you moved the database, name the folder where it is now. It is remembered |`
  - `| --accept-database | Goes on with a database that is not the one that was there so far, and only does that. Then the service has to be cleared anew for what the assistant knows, with misan-assistant |`

## eval/growth/README.md

- After "Try it first": "**The first run fetches PostgreSQL once** (30 MB), into the folder `database` beside the program, or into the one that `--programs` names. Without a network, put the archive there yourself; the error names it. After that, no network is needed for it."
- "Safety", first point: "Each case has a temporary project, agent folder, memory, and store with a database server of its own. They are removed afterwards, and the server is stopped. If the program is killed, folders called `misan-measure-...` stay behind, and their servers go on. `e4` and `e7` need theirs to go on, and the next run stops the old server there."
- New point there: "If you run it as root, the servers run as another user, who has to be able to enter the folder in `--worlds`."

(Left out on purpose: "Delete the folder of a case, and its server should end by itself soon after". Nobody tried that.)

## docs/architecture.md

Line 54: `| `store` | Saved sessions, in a [PostgreSQL database](#the-database) |`

Section "The database", first paragraph (lines 99 and 100), replaced by:

Sessions are saved in PostgreSQL ([N65](../spec/NEXT_PHASE.md#n65-postgresql)). `Store::in_database` is the only way to open them. SQLite is only left in `crates/import`, which reads what earlier versions saved. Programs open their sessions with `misan_import::open`, once per program. It starts the server, opens the store and takes over the old sessions. The server of the sessions in `DIR` lies in the folder `DIR-database` beside it, or where the user says. It can't lie in the folder of the sessions: that one is private, so the server of a program that runs as root could not get into it. The file `database` in the folder of the sessions says where the database is. If both lie side by side, it holds only the name, so they can be moved together. If the database isn't there any more, the start says so and makes no empty one, since that would look as if all sessions were lost. If the folders were moved or copied, the old `sessions.db` has another path, but nothing arrives twice and the user hears nothing of it.

The assistant and Discord keep the counts, the lists of cleared folders and what is due in the same database as the conversations. In Discord with a folder for work, each owner has a database of their own. `--database` there names the folder around it, or the database itself if it was moved. The program `outcomes` finds the database beside the folder of the sessions, in `<folder>-database`, or where `--database` says. It only opens what is there.

**What needs no database.** `--help`, `stats`, `rules`, `finish` and `hourly` start none, and neither does `try` with a model on this computer. `report`, `costs` and `clear` only start one if it, or something of an earlier version, is there. If an option changes which folders are cleared, or for which service, that can start one too. `stats`, `rules`, `finish` and `hourly` also work while the database is missing, unless their options change that. `upkeep --due` never sets one up, since nobody would see it.

End of the paragraph "The server.": The program files can also lie in another folder that several servers share (`Server::start_with_programs`). The programs of the user don't use that. The measure in eval/growth does. The last program that uses a server stops it. A thread can have the last copy of the database when a program ends, so misan, the assistant and Discord wait up to 5 seconds for that at their end (`all_let_go`). On Linux and macOS, the windows and Discord also end in good order if they get SIGTERM or their terminal is closed. After `nohup`, a closed terminal ends nothing. If a program is killed, or gets such a signal before its window is there, its server goes on until the next program ends. So does that of `upkeep --due` and of the other commands of the assistant.

After "The connection.", new paragraphs:

**Shared state.** What several programs count or decide together is a text in the database with a name (`Database::shared`). A program changes it while no other can, and gets an answer. Each change has a random number that is saved with it, together with the answer, for a day. So if the line breaks off after a change was saved, the second try finds the number and doesn't count it twice. Only if the database can't be reached any more, it isn't known whether the change was saved, and the program is told that. A change can also depend on a name that the program holds: if another program took that over, nothing is changed. `held_elsewhere` says whether another program that is alive holds a name that begins in a certain way. A program that was killed doesn't count.

**A look that may not take long.** Some code can't wait for a slow database, such as a question on an async thread. `look_within` stops the waiting after a time, but not the look, which runs to its end on a thread of its own. To break it off would cost the line, and with it all locks that are held on it. Only one such look runs at a time, and whoever waits for the next one never gets the answer of the one before. If the server gives no answer at all for 75 seconds, the line is given up as with any other step, and the locks are taken back on the next one. If a program ends while such a look still waits for a database that hangs, it waits up to 5 seconds, and then can't stop its server. That goes on until the next program ends.

**What programs share: money and cleared folders.** The count of what paid models cost and the lists of cleared folders are each one such text. The limit itself stays in `cloud.json`. The lists are read anew for each request, so a folder that one program closes is closed in the others at their next call. `choices.json` only has a copy of the cleared folders. Once the database has the lists, only those count, so a folder that was taken back does not come back from the file. A start changes only what its own user cleared or took back, so what another program changes at the same moment stays. If the database can't be asked, nothing goes to a paid model or to a service, and no call runs that would have to be noted. A request whose cost can't be written down counts at its highest price. A plugin that keeps such things locks the folder of the server away (`Registry::lock_away`), so this also holds for a session that saves nothing.

**What programs share: upkeep and long tasks.** The counts and locks of `upkeep` and the state of `heartbeat` are such texts too. One program at a time does the upkeep, and one at a time a round of a long task. While the user waits for an answer, their program holds a name in the database. A job in another program looks for such names twice a second and stops if there is one. It also stops if the database doesn't say so within 5 seconds, or if another program took over the work. None of that counts as a failure. If the server was killed and another program works first, the run of the first one looks like a crash. It counts as one until that program stops and corrects it. If that program ends before it can, the run stays counted as a crash. Until the correction, the user can be told that something was set aside after its third failure. It is tried again all the same. If a program is killed, its names are free at once. A message never waits for this name. So for a moment, another program can still begin a job, and stops it at its next look. The tasks themselves stay files that the user can read and change. If the database is away when a round ends, what came of it lies in `heartbeat/unsaved.json` until the database is back.

**A home and its database belong together.** Memories, characters and outcomes are files in the home. From which folders they come, which folders are cleared for which service, and what was spent this month is in the database. With another database, memories would go to a service without a question, and the month's limit would begin again. So both have the same id: the file `database-id` in the home, and the shared text of that name in the database. Each start in which no other program uses the home gives both a new one, so an old copy of the database is noticed too. A program holds `database.lock` in the home as long as it runs. It also looks at the id on each new line to the database (`Place::stays`). So if the server is gone and the user puts an old copy in its place, a program that is open does nothing with that: no request goes to a service or a paid model, nothing is saved, and it asks to be closed.

If the two don't fit, nothing starts, nothing is changed, and no new database is made. That also holds for `report`, `costs` and `clear`. The user brings the right one back, names its folder with `--database`, or starts once with `--accept-database`. Alone, that takes the folder where the database was last, and makes a new one there if none is left. That needs all other programs of the home closed, says what it means, and ends. Then no folder is cleared for any service, and the home itself counts as read, so what was learned goes to no service until the user clears the home for it. The month is counted on from what this database has, which is $0.00 in a new one, and the state of upkeep and long tasks is the one that it has. What files of an earlier version hold is taken over into a new database once more, so conversations that were deleted since come back if the old `sessions.db` is still there. Don't delete the database or `sessions/database` to begin anew: that does not get around the question.

A home that never had a database, but has memories or files of an agent and no `clearance/book.json`, counts as read from the start, since nothing says where that came from.

Not noticed: a copy that was made since the last start of the home, a home whose `database-id` was deleted together with its database, and two new homes that meet the same new database at the same moment. `misan --sessions` keeps no memories, counts or lists of its own, so it has no such id: two of its folders that name the same `--database` share it.

"What is deleted.":
- First sentence: "PostgreSQL doesn't overwrite deleted text as SQLite did in earlier versions."
- New point: "Reports of rounds that were told, and reasons for failures, are replaced in the database. Their old text can stay in its files until PostgreSQL uses the space again."
- New point: "The id of a deleted session stays, in the table `deleted`, so that what is kept about it elsewhere goes too."

"Old sessions.", at the end: "If not one old session can be read, the user is told at each start, and the program goes on. If an earlier version is still open at the first start, the program ends and asks to close it."

After "Old sessions.", new paragraphs:

**Other old files.** They are taken over once, at the first start, and stay as they are.
- `budget.json`: if an earlier version goes on using it, neither count is whole any more. So no paid request goes out until the user has moved the file away, and `misan-assistant costs` says so too, with the amount. Each such look notes what the file has, and once it is gone, that is added to the count. So what an earlier version spends between the last look and the move is missing. One that can't be read stops paid requests in the same way. If that is so at the first start, the count begins at $0.00 without the file.
- `clearance/book.json` and the list in `choices.json`: the database notes that it took them over. What an earlier version clears later is not taken over, so the user is asked again, and a folder that was taken back stays so. What it read later counts here too, and what the user closed there is closed here. A `book.json` that can't be read stops requests to services until it is repaired or moved away. That is noted in the database, since the list of what was read is lost, but not the memories. So after that, the whole home counts as read, and what was learned goes to no service until the user clears the home for it. If the file is gone, no folder is cleared any more either.
- `upkeep.json` and the `state.json` of `heartbeat`: if one can't be read, it stays too, a copy goes to `upkeep.broken.json` or `state.broken.json`, and the state begins anew. While an earlier version is doing its upkeep, the new one doesn't start and says so.

Don't use both versions side by side: they don't see each other's locks, counts or lists, so jobs and rounds could be done twice.

**Outcomes** lie in `outcomes/conversations` and `outcomes/case-keys`. Those of earlier versions in `sessions` and `keys` are read and not written, so an earlier version can't delete new ones. They are deleted only with a session that the table `deleted` names, never because a session is missing in the database. As long as a `sessions.db` waits to be taken over, none are deleted.

(Must not go in: "Whoever wants to begin with an empty one deletes that file" from 9a5-build-import-misan.json, and "Otherwise they would go as if the user had deleted those sessions" from 9a5-build-tests-outcomes.json. Both are wrong now.)

## spec/NEXT_PHASE.md

- Line 107, table: N65a to N65d are built, not yet run on Windows and macOS.
- N01, line 164, after "It adds a dependency (`rusqlite`).": "Since N65 it is PostgreSQL."
- N65c: "**Built** for all programs: misan, the assistant, Discord, `outcomes` and eval/growth. The tasks of `heartbeat`, the limit in `cloud.json` and the choices stay files."
- "Then SQLite goes, and only the import still knows it": add "Built."
- New point under "Must" of N65c: "A home only goes with its own database. With another one or an old copy nothing starts until the user says `--accept-database`, and then nothing counts as cleared. A program that is open does nothing with a copy that takes its place."

## spec/COVERAGE.md

N65b (line 294):
- Replace "`sessions.rs` and `history.rs` run on PostgreSQL, and `sessions_sqlite.rs` and `history_sqlite.rs` run the same on SQLite" with "`sessions.rs` and `history.rs` run on PostgreSQL. Until SQLite went, the same tests also ran with it".
- Replace "Both databases find the same" with "The search finds what SQLite found, by a list that was noted while it was there", and the test `both_databases_find_the_same` with `what_the_database_before_found_is_found`.
- Add `a_locked_session_holds_up_a_step_only_until_it_is_free` and `what_a_session_leaves_behind_is_as_before_on_every_system`.

N65d (line 295): replace "No program takes over old sessions yet, that comes with the rest of N65" with "The programs do it at their first start". Add `the_first_start_takes_over_what_the_old_version_saved_and_the_next_says_nothing` and `sessions_are_saved_and_go_on_with_a_database_beside_them`.

New row N65c, "shared state". What it says: "Programs of one home share the count of costs, the cleared folders and what is due. No change is lost or counts twice, also if the server is killed. Without an answer of the database, no paid request and no private text goes out. A home only goes with its own database, and what is only missing in one counts as neither read, cleared nor deleted. Only run on Linux." Tests:
- crates/database/tests/shared.rs: `a_change_that_was_saved_while_its_answer_got_lost_counts_once`, `of_two_programs_no_change_is_lost_or_counts_twice_while_the_server_is_killed`, `what_others_hold_is_known_by_the_beginning_of_the_name_and_a_killed_program_holds_nothing`, `a_slow_look_that_nobody_waits_for_any_more_costs_no_lock`
- plugins/budget: `two_programs_share_one_budget`, `what_an_earlier_version_counted_afterwards_is_added_once_its_file_is_gone`
- plugins/clearance: `a_folder_that_another_program_closes_is_closed_at_the_next_call`, `without_the_database_nothing_goes_out_and_no_call_runs`, `once_an_old_list_that_can_not_be_read_is_gone_all_that_was_learned_is_withheld`
- crates/import: `after_a_move_nothing_is_said_to_be_taken_over_again`
- plugins/upkeep: `a_program_that_lost_the_right_to_work_stops_and_counts_nothing`, `a_run_that_counted_as_a_crash_counts_as_its_program_says_if_that_was_alive`, `a_line_that_breaks_while_the_old_state_is_taken_over_blocks_nobody`
- plugins/outcomes: `neither_another_database_nor_an_earlier_version_deletes_what_is_kept`
- programs/assistant/tests/shared.rs: `two_programs_share_clearance_and_upkeep`, `of_programs_that_look_at_once_each_due_round_is_done_by_one`, `after_the_server_was_killed_the_work_of_a_living_program_is_no_failure` (Unix only), `with_another_database_nothing_starts_until_the_user_said_what_holds`, `an_old_copy_of_the_database_is_not_taken_for_the_right_one` (Unix only), `a_folder_that_was_taken_back_does_not_come_back_from_what_an_earlier_version_writes`, `what_another_program_changes_while_one_starts_stays`, `the_first_start_takes_over_all_that_the_version_before_kept_and_leaves_its_files`, `the_server_gets_no_key` (Linux only), `a_program_that_is_open_does_not_go_on_with_an_old_copy_that_takes_the_place_of_the_database` (Unix only), `a_home_that_knows_something_without_a_list_of_where_from_gives_it_to_no_service_unasked`, `if_the_database_is_gone_for_good_accepting_a_new_one_is_enough_and_the_message_says_so`, `without_its_database_all_that_needs_none_still_works`, `a_program_that_ends_right_after_a_message_leaves_no_server`, `a_window_that_is_closed_or_told_to_end_leaves_no_server` (Linux only)
- programs/assistant, host: `another_database_begins_only_once_the_owner_said_so`

Criteria of N65 (all on Linux; Windows, macOS, real models and Discord with a real account: skipped):
- 1.3: `only_the_import_uses_sqlite`. It reads which packages name SQLite and, in the lock files, whether the harness, the database, the gate, the testkit or eval/growth get to it in any way, tests and other systems included. Reached.
- 1.7: `two_programs_share_one_budget`, also with the server killed meanwhile. Only the budget.
- 1.8: `an_old_store_is_taken_over`, and through the programs `the_first_start_takes_over_what_the_old_version_saved_and_the_next_says_nothing`, `sessions_are_saved_and_go_on_with_a_database_beside_them` and `the_first_start_takes_over_all_that_the_version_before_kept_and_leaves_its_files`.
- 1.11: `two_programs_share_clearance_and_upkeep` (clearance) and `of_programs_that_look_at_once_each_due_round_is_done_by_one` (upkeep and heartbeat). For the killed server, `after_the_server_was_killed_the_work_of_a_living_program_is_no_failure`.
- 1.12: the time of the whole suite was not measured.
- "A session that saves nothing still needs no database": `what_saves_nothing_needs_no_database` in crates/tui, programs/assistant and programs/discord.

Lines 400 and 401: keep the times with SQLite, since 1.10 asks for them. Add: "SQLite can't be measured again, since it is gone."

## Pull request

- New options: `--database DIR` for misan, misan-assistant and misan-discord, `--accept-database` for misan-assistant and misan-discord, `outcomes --database FOLDER`, and `misan-measure-growth --programs FOLDER`.
- Public changes: `Store::open` is gone (use `Store::in_database` or `misan_import::open`), `Store::was_deleted`, `Store::has_room_for`, `Place::stays` and `misan_database::all_let_go` are new. `Budget::open`, `Clearance::open`, `Upkeep::open` and `Heartbeat::open` take a `Database`. `Assistant::open`, `Host::open` and `Rooms::open` take a `Base`.
- Tests that ended with SQLite: `sessions_sqlite.rs`, `history_sqlite.rs` and the SQLite half of store.rs. The same tests run on PostgreSQL. Renamed: `both_databases_find_the_same` (now `what_the_database_before_found_is_found`) and `what_is_long_is_saved_and_found_in_both` (now `what_is_long_is_saved_and_found`). Replaced: `a_locked_file_holds_up_a_step_once_for_each_save` by `a_locked_session_holds_up_a_step_only_until_it_is_free`, since the turn now waits. Expected files 6, 7, 12 and 13 in crates/harness/tests/before: the list of tables, with `deleted`, and no files in `store/`.


## The guard, from the review of 155

# Text for spec/COVERAGE.md, from guard

Row C19, right after "`$HOME`, `%HOME%`, `~name` and the like count for the home folder, and also for a folder of that name where the shell may leave them as they are.", add:

> Of these, `%USERPROFILE%` and `$env:USERPROFILE` only stand for the home folder alone if the program that surely gets the word knows such names: cmd.exe the first and PowerShell the second, also behind `sudo`, `env`, `timeout` and the like. An argument that is called like such a program doesn't count. A comment ends with its line, also behind a backslash, so the next line is a command of its own. Where the program isn't sure, both ways to read the name count. Outside Windows, a lone backslash counts as the root of the disk beside PowerShell or a program ending in `.exe`, but not where Bash takes it itself, as in find's `\;` or at the end of a line that goes on.

Same row, to the list of tests, add:

> `a_backslash_before_a_sign_or_at_the_end_of_a_line_is_not_the_root_of_the_disk`, `only_the_program_that_runs_can_know_a_name_for_the_home_folder`, `quotes_that_add_nothing_to_a_path_do_not_hide_where_it_leads`, `a_folder_too_many_for_the_second_look_leads_to_a_question`, `many_names_for_the_home_folder_far_into_a_command_are_read_in_no_time`

Where the row says "Not seen:", add:

> a lone backslash as the root in a script that PowerShell gets through `<<`


## Last report before the merge of 153

### suites
Run on the final code with --no-fail-fast: misan-database, clearance, budget, import, upkeep, handover, misan-tui, misan-assistant, misan-discord, outcomes, heartbeat and misan-harness. Together 1,422 passed, 2 failed, 14 ignored. The two failures are time limits of 5 ms, at a load of about 14 to 16: the_harness_adds_at_most_5_ms_to_a_request (harness, prefix.rs) and recording_takes_less_than_five_milliseconds_of_a_turn (outcomes, signals.rs). Repeated alone at a load of 18 to 21, both failed again each time (5 and 3 runs), so neither has passed on this head.

cargo check -j2 --workspace --all-targets --features claude: passes, with one warning in plugins/fence/src/lib.rs (a field that is only read on Windows), which is older than these repairs. clippy with the same options: no errors, and no warnings in the lines changed here; it has older ones in crates/gate, crates/harness, fence, folders, growth, handover, undo, example and programs/assistant/tests/assistant.rs.

Not run: the whole workspace's tests, scripts/base-alone.sh, eval/growth, anything on Windows or macOS (skipped), Discord with a real account (skipped).

One test was changed besides those extended: what_is_due_happens_by_itself_and_waits_while_the_model_is_off (host tests) failed in 2 of the first 7 runs, since it looked whether a report was noted as told right after it was posted. It now waits for that and checks the same as before. It still fails now and then under load (1 of 28 runs of the host tests, and some of 175 runs with five copies at once). The outputs I read showed that its paused clock runs out while it waits for the real database ("it doesn't answer"), or that a parallel copy removed the test's database.

target/debug of the worktree was deleted.

### open
1. On a quiet computer, before the pull request: run scripts/base-alone.sh once, and the two 5 ms tests (the_harness_adds_at_most_5_ms_to_a_request, recording_takes_less_than_five_milliseconds_of_a_turn). Neither passed here on this head, at a load of 14 to 21. If they still fail there, compare with the state before part 3.
2. The host test what_is_due_happens_by_itself_and_waits_while_the_model_is_off can still fail under load, since its paused clock runs out while the real database works. That is a weakness of the test, and I saw no fault of the program behind it.
3. Limits that stay, all named in the text for the documents but the last: a copy of the database made since the last start is not noticed; what an old version spends between the last look and the moment its budget.json is moved is missing; `upkeep --due`, the other commands, and a signal before the window is there leave the server running; `outcomes` in a moved home refuses until the program was started there once.
4. New behaviour the user will see: a home of an old version that has memories but no clearance/book.json asks once before a service gets what was learned. For the Discord bot, that means clearing the home with misan-assistant.
5. Closing misan's own window or ending it by a signal has no test of its own; it is the same code as the assistant's window.