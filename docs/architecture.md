# How it fits together

This is a barebones base harness, made to be built on. The base is complete without anything added. Your program uses it as a
library, and can add to it through one small interface, the `Plugin` trait.

```
        your program          model, settings, a way to ask the user, plugins
             |
   +---------v----------------------------------------------+
   |  session   puts the parts together                     |
   |                                                        |
   |  agent     asks the model, runs its calls, repeats     |   crates/harness
   |    |                                                   |   (the base)
   |  guard     user's rules > plugins' rules > question    |
   |            > plugins' work before the call             |
   |    |                                                   |
   +----|---------------------------------------------------+
        |  Monitor::admit: the proven rule check                 crates/gate
        v
      tool      only runs with a job, which only the guard makes
```

## The path of a call

1. The **model** asks for a tool.
2. The **tool** says in a `Plan` what the call would touch, without doing any of it.
3. The **guard** applies the user's rules, then those of plugins. A call that needs a yes goes to the user, or to a
   reviewer if one is set and the call needs no yes from the user in person.
4. Hooks of plugins do what has to come first, such as saving a file's old state. Then the guard looks once more whether
   the files are still what they were.
5. The **gate** has the last word. It returns a permit exactly when the spec allows the call.
6. The **tool** runs with a `Job` that holds the permit, once.
7. The guard notes what happened, such as which files were read, since later answers depend on it.
8. Hooks of plugins look at the result. They can add a note or end the turn.

A tool can call other tools while it runs, for example from a script. Each of these calls starts at step 2, with the same
guard and history.

Code outside the guard can't make a `Job`, so no other path compiles. What is proven and what is only tested is in
[COVERAGE.md](../spec/COVERAGE.md).

## The base

The base is `crates/gate`, `crates/database` with `crates/apart`, and `crates/harness`: what a session needs whatever it is used for. It never depends on a
plugin, which `crates/harness/tests/layers.rs` checks.

| Module | What it does |
|---|---|
| `session` | Puts a session together from a `Config` |
| `agent` | The core loop |
| `steer` | Reaching an agent while it works, from the user or another session |
| `compact`, `facts` | Summing up long conversations, and the exact details that must outlive that |
| `retry` | Asking again when a reply breaks off |
| `local` | The switch for local models only |
| `requests` | Keeps requests to models as they went out, if the user wants that |
| `store` | Saved sessions, in a [PostgreSQL database](#the-database) |
| `layers` | The system prompt, from the files of an agent and of the project |
| `memory` | What agents know from one session to the next |
| `history` | Searches the saved sessions for the agent |
| `decisions` | Who decided about each call, to search and to export |
| `seen` | What there was to see at some of the decisions, and what the user says of them later |
| `feedback` | What the user says of single replies |
| `choices` | Notes which model got a piece of work, with whom else it could have been, with what chance, and how it ended. Only names and numbers, for training a router later. Goals fill it. No program shows it yet |
| `origin` | Notices text that was copied from connectors and the web, before it gets into the memory |
| `features` | Switches for parts of the harness |
| `review` | A ready reviewer that is a model |
| `loops` | Notices an agent that goes in circles |
| `env` | Keeps keys away from commands, and out of what is shown and saved |
| `secrets` | Knows keys by their form. The store and the record leave these out too, though the model saw them |
| `guard`, `effects` | Decide about calls, and find out what commands do |
| `settings` | The user's allow, ask and deny rules, and paths |
| `model` | Connections to services, and the message format they translate |
| `tools` | The tools, one file or folder each |
| `plugin` | The interface for what is built on the base, with sections of the prompt, skills and kinds of memory that plugins add |
| `talk` | What was said in a conversation and by whom, in this session or a saved one |
| `record` | A local log for measuring, with the speed of each reply as the server measured it, what the request was for, and each decision of the reviewer and the user. Each session begins with a line that names it, and each reply says which model gave it, at which service. With a store, the files are deleted with their session. The same call has the same number, so a call that the reviewer blocked and the user later allowed can be found |

## The window

`crates/tui` stands beside your program in the picture above, not inside the base. It uses only what every program can use: it is
the `Approver`, it hears `Options::events`, a small plugin tells it about messages and calls, and it reaches the agent
through `Steer`. The agent runs in a task of its own, so the window never waits for it.

The program `misan` in `programs/misan` is a small one with this window. How sessions and models are made is the program's matter, so the commands that need another one ask it through the `Program` trait.
With its `Beside`, a program can go along with one session: it can stand between the agent and the user, and hears how each turn
ended.
A new session starts beside the old one, which ends only once the new one is there. If that fails, the old one goes on.

Two things protect the user's yes. A question takes no keys until none was pressed for half a second, since it can come up in the
middle of typing. And a call that doesn't fit on the screen can only be allowed once all of it was shown.

## At a limit

A turn has a limit of steps, and a program can set one of time (`Options::max_time`). With `Options::wrap_up`, a note then tells the model to save
what it has, and it gets that many more replies. What still ran is stopped first. In these replies only calls run that change something in the
harness itself, such as a memory or a task, or what a plugin [named for it](plugins.md#what-a-plugin-can-add). The others are turned down, which is no "no" of the user, and
the tool list stays the same. Sub-agents and the rounds of `heartbeat` always have it. The programs set neither for the conversation with the user.

## Who judges a call

If a reviewer is set, it answers in the place of the user: allow, block, or leave it to the user. Only one clear answer counts. No answer, a
broken one, two that differ, a service that is down and too long a wait all mean that the user is asked, and if nobody is there, the call doesn't
run. The time limit is longer for a model on this computer. What the reviewer saw is in the record, without keys. If the files don't fit into one
request, it gets several, and each has to allow the call.

A judge answers only what holds for one call. Which service may see a folder, and what a changed MCP server says about its tool, go to the user. It
sees the scripts that a command would run, and the calls that the user declined. Its yes stands in the record with the name of its model.

`review::InTurn` puts a second judge behind the first one. It only gets what the first is unsure about or has no clear answer to, and what it doesn't allow goes to the
user. So a small model on this computer can decide most calls. What it wrongly allows never gets to the second one. The sample in `/decisions check` is there to find that.

Auto mode (`host/auto.rs`) asks those same two, with instructions of its own. The model that talks is never one of them, or one that no longer refuses would guard itself. If nobody is
set in `reviewers.json`, auto mode says so and asks the user.

## What the guard knows of commands

- A deny or ask rule can name a program as it is written, such as `Bash(./deploy.sh *)`. It then holds for `bash ./deploy.sh x` and
  `X=1 ./deploy.sh` too, but not for the same file by another path. It also holds for what `find -exec`, `fd -x`, `trap` and the like start.
- Git commands that can lose work ask, such as `worktree remove --force`, `branch -f`, `switch -C`, `checkout -f`, `gc --prune` and `filter-branch`.
  `git checkout -b x`, `git stash list` and `git stash show` don't.
- An allow rule for `grep` or `rg` also covers signs such as `|` within single quotes.
- If a wildcard stands for too much to look through and could stand for a file with keys, the user is asked.
- On Linux and macOS a command has no terminal, so a program that asks for a password fails at once. If a signal ended a command, its output says so.

## Where content comes from

- Text that was copied from others is also recognised behind JSON escapes. In Chinese, Japanese, Thai, Lao, Burmese and Khmer, 16 characters
  count like 8 words.
- For the clearance, the name of a folder in a command counts whole, also with spaces. Before the user was asked, nothing on another computer is
  opened to find out where a name leads. It also asks about the folder of a script that a workflow is read from.
- Keys that an MCP server gets are hidden in its results. A server on this computer is asked directly, and never through a proxy.
- A reply that ended for a reason that nobody knows counts as cut off, and no call in it runs.

## Ollama, and who goes first

`model::ollama` uses Ollama's own interface, since the other one has no place for the size of the context. Each request says that size, the
longest reply (16,384 tokens) and how long the model stays loaded (30 minutes). By default the context is 32,768 tokens, or what the model can have. A
conversation that is too long is an error there and not cut in silence.

All requests of one program to the same server wait in one line, by whatever name or connection. One that somebody waits for goes first: a turn
of the user, and in Discord of a guest too, with its sub-agents, reviewers and summaries. What the program does by itself waits. If somebody writes to an
agent whose turn began by itself, that turn counts as awaited from then on, also a request that stands in the line already. Two programs know
nothing of each other's lines.

OpenCode's gateway gets a header with a random number for each session, which it asks for. No other service gets it.

## Local models only

The switch holds where a connection is made: the address counts that is really connected to, no proxy stands in between, and no redirect is
followed. So it covers the model, helpers, reviewers, sub-agents, the search, MCP servers and the handover to Claude Code. A connection that can't say where
it leads is refused. It is saved with the session, and only the user lifts it.

A model of Ollama whose name ends in `:cloud` or `-cloud` runs at ollama.com although the user's own Ollama answers. It counts as a service
everywhere: for this switch, the clearance, the budget and reviews. A name can hide that. If Ollama says so, the assistant and the bot refuse the
request, since nobody was asked about that service. `misan` has a clearance only for the
models that work on goals, and refuses it for the conversation only with the switch.

Programs on this computer are not held to it, such as commands or an MCP server that is started as one. Nor are web pages.

## What is saved, and what counts after a restart

Each message, the start and the end of each call, and each summary is written before the next step begins. Beside them lies what the
session knows: refusals, addresses that content named, the task list, the system prompt and the state of plugins. A sub-agent
saves what it adds to this as it happens, like the main agent. When a session goes on, **what restricts is still known, and what
permits is not**: approvals are gone, and files have to be read again. A call that had begun gets a result that says it was
interrupted, and is not run again.

The store also remembers, for each project, what the tools of MCP servers say about themselves. If one changed since an earlier
session, the user is asked at its next call, whatever the rules allow, and a yes accepts the change.

## The database

Sessions are saved in PostgreSQL ([N65](../spec/NEXT_PHASE.md#n65-postgresql)). `Store::in_database` is the only way to open them.
SQLite is only left in `crates/import`, which reads what earlier versions saved. Programs open their sessions with `misan_import::open`,
once per program. It starts the server, opens the store and takes over the old sessions. The server of the sessions in `DIR` lies in the
folder `DIR-database` beside it, or where the user says. It can't lie in the folder of the sessions: that one is private, so the server
of a program that runs as root could not get into it. The file `database` in the folder of the sessions says where the database is. If
both lie side by side, it holds only the name, so they can be moved together. If the database isn't there any more, the start says so
and makes no empty one, since that would look as if all sessions were lost. If the folders were moved or copied, the old `sessions.db`
has another path, but nothing arrives twice and the user hears nothing of it.

The assistant and Discord keep the counts, the lists of cleared folders and what is due in the same database as the conversations. In
Discord with a folder for work, each owner has a database of their own. `--database` there names the folder around it, or the database
itself if it was moved. The program `outcomes` finds the database beside the folder of the sessions, in `<folder>-database`, or where
`--database` says. It only opens what is there.

**What needs no database.** `--help`, `stats`, `rules`, `finish` and `hourly` start none, and neither does `try` with a model on this
computer. `report`, `costs` and `clear` only start one if it, or something of an earlier version, is there. If an option changes which
folders are cleared, or for which service, that can start one too. `stats`, `rules`, `finish` and `hourly` also work while the database
is missing, unless their options change that. `upkeep --due` never sets one up, since nobody would see it.

`crates/database` knows nothing of sessions. It brings a connection, table changes in numbered steps, locks, claims that run out, and
wake-ups.

**The server.** The user has nothing to install. At its first start, a program fetches a fixed version of PostgreSQL from GitHub (30 MB on
Linux) and checks it against a sum that is in the source. Someone without a network can put the same archive into the folder. After that,
no network is needed. The server belongs to this folder and this user. It only listens on this computer, on another port each time, and
asks for a password that is made at random and lies in the folder. Before each connection, a program reads the port from the server's own
file, and it only goes on if the other side can check the password without being told it. So whoever listens on the port of a server that is
gone learns nothing. A copy of the folder names the same port and has the same password. So a program also gives the server's file
`postmaster.pid` a random time, and only goes on if the server sees that time. A copy gets a server of its own. If another PostgreSQL has the
old port after a crash, a new server is started on another one. The programs of the server get only the few variables of the environment that
they need. The first program starts the server, others join, and the last one stops it, also if its own start failed. If a program
is killed, the server goes on until the next one ends. On Windows it is started with none of the program's handles (`crates/apart`), so
it keeps no file open that the program's output went to, and a supervisor can move that log and start the program again. The program files can also lie in another folder
that several servers share (`Server::start_with_programs`). The programs of the user don't use that. The measure in eval/growth does. The last program that uses a server stops it. A thread can have the last copy of the
database when a program ends, so misan, the assistant and Discord wait up to 5 seconds for that at their end (`all_let_go`). On Linux
and macOS, the windows and Discord also end in good order if they get SIGTERM or their terminal is closed. After `nohup`, a closed
terminal ends nothing. If a program is killed, or gets such a signal before its window is there, its server goes on until the next
program ends. So does that of `upkeep --due` and of the other commands of the assistant.

**A server of the user.** Instead, the user can name a server that they run, with `--database postgresql://me@localhost:5432/misan`. It has to be on this computer, since the line isn't
encrypted. The password comes from the variable named with `--database-password-env`, which no command gets. The address and the name of the
variable are remembered with the sessions, the password never is. It is only sent if the server asks by SCRAM or MD5, and never through a socket.
With MD5, whoever listens on the port while the server is down gets a sum that they can guess against, so SCRAM is better. Each home of the
assistant needs a database of its own, and the check for a wrong database holds there too.

**One server for the data.** Two containers that share the folder see neither each other's processes nor ports, and two servers on the same
data would destroy them. So the server holds a lock on the file `runs` as long as one of its processes lives, which all containers on the same
Linux system see. If it is taken and the server can't be reached, the start waits 10 seconds and then says so. For another system, the file
`started-on` says where the server was started last. After a crash, a program starts it again by itself on the same system, or on the same
computer after a restart. In any other case it refuses, and says which file to delete if the server surely doesn't run any more. A container
that is made anew with another name needs that after a crash of the whole computer. With a fixed name (`--hostname`) it starts by itself.

**What the agent can't reach.** The folder of our own server holds a password that opens all sessions. So a call that names something in it to
read is refused, whatever else is allowed. A command that reads all below a folder further up, such as `grep -r`, asks. A change asks or is
refused, and the folder can't lie in the project. As with files that hold keys, a command only counts by its text: braces that split the
name, or a script that the user lets run, still get there. The folder of a server that the user named isn't guarded, since the program
doesn't know where it is.

Where it can fail, and says so:
- On Windows it needs Microsoft's Visual C++ Redistributable, which many programs bring along. The error says where to get it.
- On Windows, letters in the name of the folder that the system's code page lacks can keep it from starting. Then another folder helps.
- PostgreSQL refuses to run as root. So for root, it runs as the owner of the folder, or as `postgres` or `nobody`. That user has to be able
  to enter the folder above it, so a folder below `/root` doesn't work. The folders that a program makes above it as root can be entered by
  everyone, but not listed.
- The tools of PostgreSQL start its server through a shell. So a folder with `$`, a backquote, `"`, a backslash or a line break in its name is
  refused, and on Windows one with `%`.
- The locks lie beside the folder `data`. So a `data` that is a link is refused, since two folders could lead to the same data. To keep the
  data on another disk, move the whole folder and name it there, or leave a link to it.
- On Windows, a server that was killed isn't started again as long as another PostgreSQL has the number that its process had, unless that is
  the server of the folder that this one was copied from.
- On Windows, if the password doesn't fit while the server runs, the start can take about half a minute to say so.

**The connection.** Each step is written through to the disk before the next, as before. On Windows, PostgreSQL's own default can leave what
was saved in the cache of the disk, so `wal_sync_method` is set to `fsync` there. The lock of a session belongs to the connection,
so it is free as soon as the program is gone, however it ended. If the server or the line breaks off, the line is made again and the
lock taken back, before anything is saved. A step that was saved while the answer got lost is not saved twice. Meanwhile, no request goes to
a model, be it for a turn, a summary, a review or a helper, and no call runs: the agent waits, tells the user so once, and goes on by itself.
Calls that are at work already go on. Saving always runs in a thread of its own, one step after the other, and the agent waits up to 0.3
seconds for it. If the database is slower than that, other work goes on meanwhile and a stop is heard. A slow step is never cut short, since
the line would go with it, and with that the lock. After ten seconds without an answer, the user is told. If the agent goes away before its
last step is saved, the session stays open until then, and the same program waits for that when it opens it again. The end of a program waits
for it too, for at most ten seconds, and then says what isn't saved. What the user writes meanwhile counts
as written before the next call, so that one doesn't run.
The user can stop the turn while it waits. If another program took over the session, the turn ends instead, since nothing more could be saved.

**Shared state.** What several programs count or decide together is a text in the database with a name (`Database::shared`). A program
changes it while no other can, and gets an answer. Each change has a random number that is saved with it, together with the answer, for
a day. So if the line breaks off after a change was saved, the second try finds the number and doesn't count it twice. Only if the
database can't be reached any more, it isn't known whether the change was saved, and the program is told that. A change can also depend
on a name that the program holds: if another program took that over, nothing is changed. `held_elsewhere` says whether another program
that is alive holds a name that begins in a certain way. A program that was killed doesn't count.

**A look that may not take long.** Some code can't wait for a slow database, such as a question on an async thread. `look_within` stops
the waiting after a time, but not the look, which runs to its end on a thread of its own. To break it off would cost the line, and with
it all locks that are held on it. Only one such look runs at a time, and whoever waits for the next one never gets the answer of the one
before. If the server gives no answer at all for 75 seconds, the line is given up as with any other step, and the locks are taken back
on the next one. If a program ends while such a look still waits for a database that hangs, it waits up to 5 seconds, and then can't
stop its server. That goes on until the next program ends.

**What programs share: money and cleared folders.** The count of what paid models cost and the lists of cleared folders are each one
such text. The limit itself stays in `cloud.json`. The lists are read anew for each request, so a folder that one program closes is
closed in the others at their next call. `choices.json` only has a copy of the cleared folders. Once the database has the lists, only
those count, so a folder that was taken back does not come back from the file. A start changes only what its own user cleared or took
back, so what another program changes at the same moment stays. If the database can't be asked, nothing goes to a paid model or to a
service, and no call runs that would have to be noted. A request whose cost can't be written down counts at its highest price. A plugin
that keeps such things locks the folder of the server away (`Registry::lock_away`), so this also holds for a session that saves nothing.

**What programs share: upkeep and long tasks.** The counts and locks of `upkeep` and the state of `heartbeat` are such texts too. One
program at a time does the upkeep, and one at a time a round of a long task. While the user waits for an answer, their program holds a
name in the database. A job in another program looks for such names twice a second and stops if there is one. It also stops if the
database doesn't say so within 5 seconds, or if another program took over the work. None of that counts as a failure. If the server was
killed and another program works first, the run of the first one looks like a crash. It counts as one until that program stops and
corrects it. If that program ends before it can, the run stays counted as a crash. Until the correction, the user can be told that
something was set aside after its third failure. It is tried again all the same. If a program is killed, its names are free at once. A
message never waits for this name. So for a moment, another program can still begin a job, and stops it at its next look. The tasks
themselves stay files that the user can read and change. If the database is away when a round ends, what came of it lies in
`heartbeat/unsaved.json` until the database is back.

**A home and its database belong together.** Memories, characters and outcomes are files in the home. From which folders they come,
which folders are cleared for which service, and what was spent this month is in the database. With another database, memories would go
to a service without a question, and the month's limit would begin again. So both have the same id: the file `database-id` in the home,
and the shared text of that name in the database. Each start in which no other program uses the home gives both a new one, so an old
copy of the database is noticed too. A program holds `database.lock` in the home as long as it runs. It also looks at the id on each new
line to the database (`Place::stays`). So if the server is gone and the user puts an old copy in its place, a program that is open does
nothing with that: no request goes to a service or a paid model, nothing is saved, and it asks to be closed.

If the two don't fit, nothing starts, nothing is changed, and no new database is made. That also holds for `report`, `costs` and
`clear`. The user brings the right one back, names its folder with `--database`, or starts once with `--accept-database`. Alone, that
takes the folder where the database was last, and makes a new one there if none is left. That needs all other programs of the home
closed, says what it means, and ends. Then no folder is cleared for any service, and the home itself counts as read, so what was learned
goes to no service until the user clears the home for it. The month is counted on from what this database has, which is $0.00 in a new
one, and the state of upkeep and long tasks is the one that it has. What files of an earlier version hold is taken over into a new
database once more, so conversations that were deleted since come back if the old `sessions.db` is still there. Don't delete the
database or `sessions/database` to begin anew: that does not get around the question.

A home that never had a database, but has memories or files of an agent and no `clearance/book.json`, counts as read from the start,
since nothing says where that came from.

Not noticed: a copy that was made since the last start of the home, a home whose `database-id` was deleted together with its database,
and two new homes that meet the same new database at the same moment. `misan --sessions` keeps no memories, counts or lists of its own,
so it has no such id: two of its folders that name the same `--database` share it.

**What is deleted.** PostgreSQL doesn't overwrite deleted text as SQLite did in earlier versions. So after each deletion the text
around it is written anew, and the old files are emptied. The tables with text are split into 16 parts by session, and only the parts of this session are written.
Whoever needs one of them waits meanwhile, and all other sessions go on. A copy of a session lies in the same parts as the original, so what a
copy that broke off left there goes with it. The long output of a session lies in files, in the folder of the program that ran it. The
database notes these folders, so it goes with the session whichever program deletes that. If a folder can't be reached then, it goes when
that program starts next. This is what stays:
- The log of the database (`pg_wal`) can hold the text for a while. Our own server is told to delete the finished parts of its log at
  once. With a server that the user named, its settings decide.
- As with any file that is deleted, the disk can still hold the bytes until something else is written there.
- Rows are kept as long as another program is in the middle of something that it began before the deletion. The clean-up waits for that,
  for up to an hour. If it can't be done, or the program ends before, it is noted and done at the next start.
- If the clean-up fails, for example because the disk is full, that is noted too, and nobody is told.
- Reports of rounds that were told, and reasons for failures, are replaced in the database. Their old text can stay in its files until
  PostgreSQL uses the space again.
- The id of a deleted session stays, in the table `deleted`, so that what is kept about it elsewhere goes too.
- The old `sessions.db`, and `sessions.db-wal` and `sessions.db-shm` if they are there, keep all of their text until the user deletes them.

**Old sessions.** `crates/import` takes over a `sessions.db` once. Each session is read back and compared before it counts as arrived. One that
can't be read is named with the reason, and the others arrive all the same. A session that was deleted since doesn't come back. The old file is
only read. If it is damaged:
- Only what is on the damaged pages is lost. A session whose search text can't be read comes without it, and the user is told which ones.
- A session whose saved states can't be read stays out, since they hold what the user refused.
- If both the events and their index are damaged, a session comes only if all messages of its main agent are there. It can lack a summary or
  the work of sub-agents then. Nobody can say any more which session that is, so the user is told that it can be so.
- If not one session arrives, `take_over` gives an error of the kind `InvalidData`, and the next start tries it again until the old file is
  moved away. A program can go on without them.

Each old store counted its messages from 1. If a second one comes into the same database, its messages get other numbers. Results of history
searches in saved conversations are changed to match, and plugins still get the old numbers, so what they noted stays right. A number that
an agent wrote in its own words is not changed, and the program says so once.

If an earlier version of the program goes on saving to the old file, the next start notices it. A session that went on only there gets the rest.
SQLite gives the numbers of deleted messages again, so new ones get other numbers here if theirs are in use. If the earlier version is still
open then, the user is told, and the rest comes at a later start.
One that also changed in the database, is open or was deleted there is only named, and deleted text doesn't come back.
If not one old session can be read, the user is told at each start, and the program goes on. If an earlier version is still open at the
first start, the program ends and asks to close it.

**Other old files.** They are taken over once, at the first start, and stay as they are.
- `budget.json`: if an earlier version goes on using it, neither count is whole any more. So no paid request goes out until the user has
  moved the file away, and `misan-assistant costs` says so too, with the amount. Each such look notes what the file has, and once it is
  gone, that is added to the count. So what an earlier version spends between the last look and the move is missing. One that can't be
  read stops paid requests in the same way. If that is so at the first start, the count begins at $0.00 without the file.
- `clearance/book.json` and the list in `choices.json`: the database notes that it took them over. What an earlier version clears later
  is not taken over, so the user is asked again, and a folder that was taken back stays so. What it read later counts here too, and what
  the user closed there is closed here. A `book.json` that can't be read stops requests to services until it is repaired or moved away.
  That is noted in the database, since the list of what was read is lost, but not the memories. So after that, the whole home counts as
  read, and what was learned goes to no service until the user clears the home for it. If the file is gone, no folder is cleared any
  more either.
- `upkeep.json` and the `state.json` of `heartbeat`: if one can't be read, it stays too, a copy goes to `upkeep.broken.json` or
  `state.broken.json`, and the state begins anew. While an earlier version is doing its upkeep, the new one doesn't start and says so.

Don't use both versions side by side: they don't see each other's locks, counts or lists, so jobs and rounds could be done twice.

**Outcomes** lie in `outcomes/conversations` and `outcomes/case-keys`. Those of earlier versions in `sessions` and `keys` are read and
not written, so an earlier version can't delete new ones. They are deleted only with a session that the table `deleted` names, never
because a session is missing in the database. As long as a `sessions.db` waits to be taken over, none are deleted.

## Who decided

Each step of deciding about a call has a line in the table `decisions`: whether a person, a rule, a model or a time limit decided, which one, why, and how long it took. A
call that a model passed on to the user has two lines with the same `call`. The line is saved in the same step as the call, before that starts. It is a record: the guard
writes it and never reads it, so nothing in it allows a call, and agents have no tool for it. It goes with its session. A copy of a session has none of the original's lines.

- **No call passes without saying who decided.** What lets one pass inside of the guard needs a `decisions::Passes`, so a new way that names nobody doesn't compile. If the
  user agreed to just this before, such as to the check of a goal or to a tool that an agent made, the line says "user, before: ..." with what they agreed to.
- **Whoever answers in the user's place** calls `guard::decided_by` in `Approver::ask` or `Reviewer::review`, or it counts as a person. A test reads the source for new ones.
- **The larger work.** `Config::part_of` names it, such as "goal 7", and which agent of it a session is. So all decisions of a goal are found together.
- **Gaps.** While the database is away, calls wait. If it refuses a line, the session goes on, marked as not saved, and a small file in the folder `gaps` of the store says which
  session lacks how many decisions, and from when to when. It goes once they are saved after all, and stays if the program ends before. Each list and export says so.

- **Outside of a session**, whoever does what the user says calls `Store::note_decision` with an `Outside`, or `decisions::note_beside` if it has the database and not the store.
  Such a line has no session. The bridge, `keep`, `goals`, `clearance` and the assistant do that. What a program can cause as often as it likes sets `counts_up`, or the table
  would grow without end. If the yes to the checks of a goal can't be noted, it doesn't count, and each run of a check asks.

- **What there was to see** is in the table `seen`, for each call that the user decided and for a sample by chance of those that a model allowed (`Config::sample`, one in 50). It is
  the text that `review` makes for a judge, taken before the question, since a file can change after it. The guard does that, so each channel has it, also when auto mode answers in
  the user's place. `chance` says how many of a million such calls are kept, so that who counts mistakes can weigh them. `warned` has what a model said that left the call to the
  user. A verdict of the model alone is no label: only what the user decided, or said in `checked`, is.

`Store::decisions_command` is the command `/decisions` for all programs. It is for the user alone: never make it a tool of an agent.

## Feedback and refusals

`feedback.rs` keeps what the user says of a reply in the table `feedback`, by the number of its event. `Store::feedback_command` does `/good` and `/bad` for all programs. `Store::rate_posted` is for a
sign on a message that was posted elsewhere, such as a thumb in Discord: it finds the reply by its text, its place and its time, so nobody has to keep which message was which reply. A copy of a session has
none of the original's. Both are for the user alone: never make them a tool of an agent.

`Store::refusals` gives the replies in which a model refused, and how that is known:

- **The service said so.** The conversation leaves such a reply out, so it is an event of its own, `refused`. No model gets it. If the user takes the message back, it goes too.
- **The user said so**, with `/bad refused`.
- **It reads like one.** That is a guess by the words at its beginning, made anew at each look and kept nowhere, so a better one also holds for old replies.

## Memory

The files are all there is: no index beside them that could get out of step, no database and no other model. The list that
the model gets is made from them. It arrives as a note, never in the system prompt, so a planted memory has no more
authority than any other content. Like the texts of plugins, it comes through each summary.

A memory that changed since the model saw it is not replaced. The model gets it as it is now and has to join both. Searching goes
by words (BM25), since a few hundred short notes need no embeddings.

A file says at its head what `kind` it is, whether it is `from` the user or the agent, when it was `created` and `saved`, and in
which `sessions`. Fields that the harness doesn't know stay as they are, so later versions and users can add some. A project's folder
holds a `project.txt` with the path. Nothing in the project itself says which memory is its own, since a project that someone sent
could then claim that of another. So the user decides whether a project has moved. A repository
that holds the user's whole home folder makes no project of what lies in it.

## History

Saved sessions are too much to go through each time, so the words of their messages are in a full-text index, in the same
database. A search first looks for messages with all of the words, then for some of them. What it returns is marked as a record. If a
connector or the web gave it back then, `origin` hears that again, so it can't get into the memory by this way.

## Learning

All of it is built on the base, in crates that the base doesn't know:

```
  programs/assistant    puts it together: which folders, which model, what is off
       |        \            \
  plugins/growth  plugins/upkeep  plugins/outcomes
       |        what is due, once   how tasks turned out
       v
  crates/harness: section, skills, memory_kind, talk, Config::over, Plan::shapes_self
```

- **During a conversation**, the plugin `growth` gives the agent tools to change its character, notes and skills. The guard decides on
  each such change by an effect of its own, `ShapeSelf`, which the proven rules only accept if the program allowed it, no newer "no" by the user
  stands against it, and the text is not copied from others.
- **What counts as evidence is looked up, not believed.** `talk` knows the user's words, so a quote that the model made up is refused.
  How often a skill was used, or something was noticed, is counted by the harness.
- **After a conversation**, `upkeep` works out from the saved sessions which were not reviewed yet. Nothing has to be running at the
  right moment. A review is a session that is not saved. It gets a digest of the talk without what tools returned, has a few tools
  and nobody to ask.
- **Goals** connect to this in both directions. Their agents get the notes, skills and memory to read only (`Growth::shares`, `crew::Parts::knows`), and a
  goal that has ended is gone over like a conversation, but only for drafts, since nothing in its record is the user's word (`growth::learn`).
- **The prompt stays the same to the byte** within a session, since the service's cache depends on it. Changes come in with the next
  session or summary.
- **Nothing is deleted.** Each change keeps the version before it in `learned/`, so one step takes it back.

## Talking with the assistant from elsewhere

```
  programs/discord      a way to talk: messages, buttons, media, tools for servers
       |  implements Front
       v
  programs/assistant    host: conversations, trust, auto mode, reminders and tasks, reviews, long tasks, reports
```

`programs/assistant` does all the work, whoever brings the messages. `host::Host` keeps the conversations, says whose word is the user's, and does
by itself what is due (`Host::run`). It names no chat service. What it needs of one is the trait `host::Front`: to post, to ask the owner, and to add tools
and instructions of its own. `host::Stage` is the side of the front in one open conversation, such as what came with a message and how progress is shown.

So another way to talk is a program with a `Front` of its own. `programs/discord/tests/layers.rs` fails if the assistant needs Discord, or if the bot takes
in the plugins that learn. Both run in one process.

What the assistant can do belongs into `host`, so that each way to talk has it at once. Goals are there too: the work on one asks and tells where only the
owner reads (`Front::direct`), and the two tools for goals only work for a message of the owner.

**One home for all places.** The window and each `Front` share the home of the assistant, with its memory and database. `Place` in the harness (`place.rs`) says where a
conversation is and whether others read there. The harness, `growth` and `heartbeat` keep to it: what is saved gets its label, and a shared place gets only what has a label of that place.
Only a message of the owner opens the rest (`Place::may_look_elsewhere`), and then all that is saved later in that conversation carries those labels too. The files of the memory, of notes
and of skills from elsewhere are locked away there, so no other tool gets at them. `programs/assistant/src/places.rs` makes the labels: a `Front` only gives the name of its service
(`Front::service`) and says for each thread in which server it is (`Host::keep`). A label that it doesn't know counts as one that others read. A saved conversation keeps its label, so one from a
server is a shared place in the window too, and in private it can't go on. `places.json` in the home says who the user is at each service, and another owner is refused.

`bring.rs` copies an earlier home of a single front into the shared one, once. The folders that were read there and those that were cleared come first, so nothing goes to a service that
may not see it. Conversations that were gone over there aren't gone over again.

Messages keep the order in which they came, though the files of one may still load. `Host::line_up` gives each its place. `stop` also holds for a
message whose files still load: the agent hears of it later, as one that asks for nothing. In auto mode, the judge answers nothing for a background
agent that someone else caused. The owner is asked.

Only a message of the owner changes a long task. A next step that was written in a conversation with others is marked as one that they may have
had a say in. When a task is stopped, its round ends before the next request or call. A round that may read web pages reads nothing in the folder
where the bot keeps its data.

## Tools that come later

Tools can come while a session runs. They come to a shelf (`tools/shelf.rs`), where ToolSearch looks each time it is called. The system prompt, the list of tools at
the start and what ToolSearch says about itself stay the same. Only the main agent has these tools, and they go with the session. A name that stood for one tool can only come back
with the same description and arguments, since the model may still have it.

With `Config::mcp_add` the main agent can propose an MCP server with the tool McpAdd: a program with its arguments, or an address. The user is asked each time and sees all of it.
Until the yes nothing starts. The server is called `added-NAME`, gets no keys, and ends with the session. It carries `Server::proposed`, and an allow rule only covers its tools
if it names exactly that server: `mcp__added-NAME(/usr/bin/thing --flag)`. Such a program runs with the user's rights and is not held by the guard.

The schemas of all MCP servers are made valid for JSON Schema 2020-12 at every depth (`tools/mcp_schema.rs`), since a service that refuses one tool refuses the whole request.
What can't be said in a valid way is told in words where it stood.

`tools/browser.rs` sets up the MCP server of Playwright at a fixed version. It runs in a folder of its own, which no agent reads, and gets no variable that leads elsewhere.
`Plan::opens` has the guard hold each address that a call names to the user's rules for WebFetch. Where links, forms and redirects of a page lead, the harness can't see. Only looks
at the open page ask nobody (`browser::only_looks`), and they count as text by others like all that it gives.

The engine in `tools/workflow/script.rs` runs two kinds of scripts. Those of a workflow have `agent`, `parallel`, `pipeline`, `phase` and `log`. Those of a plugin have `call`,
`print` and `console.log`, and the plugin has to make each call with `Job::caller`. If one call brought text by others, all that the script gives back is marked as theirs.

**`programs/bridge`** shows goals to Claude Code and Codex over MCP, on its standard input and output. It joins the database of the home, asks no
model and starts no work. What it says of leads and coverage is counted by `Graph::leads` and `Graph::coverage` of the goals, over a copy of the map that
only has what the client may see. For each text, it asks the clearance about the folders that this came from, and once more right before the answer goes
out. A text of unknown origin is held back. Which service it is says the command line, never the client. A hint from there is saved as a text by
others, from the folder `bridge/from-claude` or `bridge/from-codex` in the home, so no other service gets it unless you clear that folder. It lets
go of the database two seconds after a call, since Claude Code kills its servers half a second after it asks them to end.

## Goals

The plugin `goals` keeps what the user wants to have reached, and the graph of the work for it, in the shared database. A planner makes work items,
workers do them, each in a session of its own, and the harness looks for the proof: it runs the commands that the user set, and another agent judges
the whole. No agent can close a goal, change its proof or its budget. All calls go through the guard as ever. `misan` and the assistant work on
goals, and a chat can show, pause and stop them. `plugins/crew` reads who works on them from one file, the same for both, and puts the parts
together: the models with their limits and clearances (`goals`, `budget`, `clearance`), who takes over (`failover`), and `containers`. How it works, and what it can't do, is in [goals.md](goals.md).

## What keeps the work in bounds

These are plugins too, on top of the guard, which stays the one that decides:

- **`folders`** has the user asked for more folders to work in. The base knows which are granted (`Settings::folders`) and refuses some always.
- **`undo`** keeps files before a tool or script changes them. Small ones are copied, large ones get a second name. If the program wants
  it, a folder that an agent makes itself gets Git.
- **`habits`** stands between the user and the agent, and counts what they allow. After three times it asks them, and not the model, whether to
  make a rule of it.
- **`fence`** runs a script in an AppContainer of Windows that reaches one folder and nothing else, so it needs no question
  (`Access::Within`). It gives each file the right that it needs, writes that down first, and takes it back after. Folders in `PATH`, an
  active virtual environment and the library of a Python in `PATH` can only be read, since what is in there runs outside the fence.
- **`clearance`** goes around every model of a session. It notes from which folders the session read, and lets no request out to a service
  that may not see one of them. What a command names is looked up on the disk. That only spares a question if the command is so plain that nothing
  in it can mean something else (`named::plain`). Any other one is asked about for all that it could mean.
- **`scripts`** runs a script of the agent that can do nothing but call tools that read. Once it has read a file, or if it holds a key, it can't go to the web any more.
- **`own-tools`** lets an agent write tools as scripts that can only call other tools. The user says yes to the exact text. The files are read again before
  each use, and what was read is what runs. The yes ends with the session.
- **`keep`** holds what the user wants to last: the fingerprints of such texts, and proposed MCP servers with their exact program and a hash of each file that
  they name. Only the user's commands write that, the files are closed to all agents (`Settings::close`), and no tool offers it. While a goal runs, it also
  knows what the user agreed to in the session in which they began it (`Keep::begins`), and what they answered its workers. The session of a worker
  (`Keep::joins_goal`) has those tools without a question, and those servers from its start (`Config::mcp_agreed`), as if its agent had just proposed them.
  The end of the goal (`Keep::is_over`) or of the program ends it.
- **`terminal`** gives the main agent shells that stay open. Each line counts as a command, together with what the shell remembers, for the user's rules and
  questions. Closing one ends what was started in it, and so do the end of the session and a crash. A password goes from the user to the program, and is taken
  out of all that the shell shows.
- **`budget`** goes around a model that costs money. It takes the highest price of a request from the month's limit before anything is
  sent, and puts it right after.

## Terminals

The plugin `terminal` gives the main agent a shell that stays open, for programs that ask questions. Its tools are held back until the model looks for them: TerminalOpen, TerminalSend, TerminalRead, TerminalPassword, TerminalList, TerminalClose. Up to 8 can be open.
- Each line that is sent is asked about like a command, together with what the shell remembers. With `answers`, one question covers a command and the answers to it; those that the program did not ask for are not typed, and the agent is told so. To open, read, list, close and press Ctrl-C needs no question.
- Your deny and ask rules for Bash (on Windows: PowerShell) hold here too. Allow rules for Bash don't, since an open shell has other folders and variables. To allow lines without a question, write rules for TerminalSend. A rule that denies all of Bash closes terminals as well.
- Passwords are typed by you, never by the model. The question shows what runs, all that was sent to that terminal and which files it may run that the agent wrote or could have written. The password is taken out of what the terminal shows and is not saved. Without a program that can ask you, nobody types one.
- Closing a terminal ends all that was started in it, and so do the end of the session and a crash. A resumed session has no terminals, and the agent is told so.

**Limits:**
- A program that you let run can do anything, as with Bash. What a line does is a guess from its text. A command that is put together in ways that the guard doesn't
  follow, such as from pieces that `read` took in, leads to a question like all others, but a deny rule may not see it.
- A program outlives the terminal if it leaves the session, and clears its environment or writes over it, and has no parent in the terminal any more. So
  may one that runs as root. If the harness still runs, it must also have let go of the terminal.
- A password of less than 8 characters is only hidden in the terminals. Any password that a program changes, for example by encoding it, is shown.
- No more than 4050 bytes can wait for a program that doesn't read (macOS: 1010).
- Keys that commands don't get are missing here too. On Windows, Ctrl-C can end the shell.

## Base or plugin?

A feature is a **plugin** if a session makes sense without it. It belongs in the **base** if it changes how the loop,
the guard or the record work for everyone.

A part of the base that a session can do without gets a switch in `features`, so that a program or an `agent.toml` can turn it
off. The guard and the saving of sessions have none.

If a plugin needs something the seam doesn't offer, extend `plugin.rs` by the smallest general piece. Don't name the
plugin in the base.
