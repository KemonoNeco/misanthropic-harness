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

The base is `crates/gate`, `crates/database` and `crates/harness`: what a session needs whatever it is used for. It never depends on a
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
| `store` | Saved sessions, in a [PostgreSQL database](#the-database) or, as before, in one SQLite file |
| `layers` | The system prompt, from the files of an agent and of the project |
| `memory` | What agents know from one session to the next |
| `history` | Searches the saved sessions for the agent |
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
| `record` | A local log for measuring, with the speed of each reply as the server measured it, what the request was for, and each decision of the reviewer and the user. The same call has the same number, so a call that the reviewer blocked and the user later allowed can be found |

## The window

`crates/tui` stands beside your program in the picture above, not inside the base. The program `misan` in `programs/misan` is a small one that uses it. It uses only what every program can use: it is
the `Approver`, it hears `Options::events`, a small plugin tells it about messages and calls, and it reaches the agent
through `Steer`. The agent runs in a task of its own, so the window never waits for it.

How sessions and models are made is the program's matter, so the commands that need another one ask it through the `Program` trait.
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
everywhere: for this switch, the clearance, the budget and reviews. If a name hides that and Ollama says so, the request is refused.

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

Sessions are moving from SQLite to PostgreSQL ([N65](../spec/NEXT_PHASE.md#n65-postgresql)). `Store::in_database` uses PostgreSQL. The
programs still open their sessions with `Store::open`, which is SQLite, until the rest of N65 is built.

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
is killed, the server goes on until the next one ends. Instead, the user can
name a server that they run, with `--database postgresql://me@localhost:5432/misan`. It has to be on this computer, since the line isn't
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

**What is deleted.** PostgreSQL doesn't overwrite deleted text as SQLite did here. So after each deletion the text around it is written
anew, and the old files are emptied. The tables with text are split into 16 parts by session, and only the parts of this session are written.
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

## What keeps the work in bounds

These are plugins too, on top of the guard, which stays the one that decides:

- **`folders`** has the user asked for more folders to work in. The base knows which are granted (`Settings::folders`) and refuses some always.
- **`undo`** keeps files before a tool or script changes them. Small ones are copied, large ones get a second name. If the program wants
  it, a folder that an agent makes itself gets Git.
- **`habits`** stands between the user and the agent, and counts what they allow. After three times it asks them, and not the model, whether to
  make a rule of it.
- **`fence`** runs a script in an AppContainer of Windows that reaches one folder and nothing else, so it needs no question
  (`Access::Within`). It gives each file the right that it needs, writes that down first, and takes it back after.
- **`clearance`** goes around every model of a session. It notes from which folders the session read, and lets no request out to a service
  that may not see one of them.
- **`budget`** goes around a model that costs money. It takes the highest price of a request from the month's limit before anything is
  sent, and puts it right after.

## Base or plugin?

A feature is a **plugin** if a session makes sense without it. It belongs in the **base** if it changes how the loop,
the guard or the record work for everyone.

A part of the base that a session can do without gets a switch in `features`, so that a program or an `agent.toml` can turn it
off. The guard and the saving of sessions have none.

If a plugin needs something the seam doesn't offer, extend `plugin.rs` by the smallest general piece. Don't name the
plugin in the base.
