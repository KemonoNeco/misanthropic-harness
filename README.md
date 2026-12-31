# Misanthropic Harness

A barebones base harness in Rust, made to be built on. It has what any agent needs: a core loop that lets a language
model work with tools, such as files, commands, the web, MCP servers and sub-agents. What your agent is for, you add on top.

Before a tool runs, the call has to pass a rule check that is proven to follow [a formal spec](spec/tool_rules.rs).

- **A base to build on.** Add [tools, instructions, hooks and stricter rules](docs/plugins.md) without changing the base.
  Nothing that is added can loosen its rules.
- **Any model.** Claude through its own API, Ollama through its own, or any service with an OpenAI-style one, such as
  llama.cpp, vLLM or LM Studio.
- **It asks instead of refusing.** The rules are there for accidents and prompt injection. What is risky goes to the
  user, with the exact call.
- **Tools that models know.** Names and arguments follow Claude Code's.
- **Work that lasts.** Sessions are saved as they happen and go on after a crash. Long conversations are summed up without losing
  exact details, and replies that break off are asked for again.
- **Memory.** What an agent learns about you and the project is there in the next session, in [files that you can read and
  change](#memory).
- **History.** An agent can search its earlier sessions of a project, and what a summary left out.
- **Agents with a role.** Instructions, personality, tools and models for each agent lie in a [folder of its own](#agents).
- **An assistant that learns.** With optional crates on top, an agent [grows a character, skills and habits](#an-assistant-that-learns)
  from your conversations. The base knows nothing of them.

The base is a library without a window. A [window in the terminal](#in-the-terminal) is there for those who want one. All of it is
still changing.

## Where things are

| Folder | What it holds |
|---|---|
| [crates/gate](crates/gate) | The rule check, proven with [Verus](https://github.com/verus-lang/verus) |
| [crates/harness](crates/harness) | The base harness: core loop, guard, tools, model connections, record |
| [crates/database](crates/database) | PostgreSQL for the harness, with a private server that needs [nothing installed](docs/architecture.md#the-database) |
| [crates/apart](crates/apart) | Starts a program on Windows that gets none of the handles of the one that starts it, as the database server needs |
| [crates/import](crates/import) | How programs open their saved sessions, and the takeover of those that earlier versions saved with SQLite |
| [crates/testkit](crates/testkit) | Runs what you build in a real session with a scripted model and user, for tests |
| [crates/tui](crates/tui) | Optional: the window in the terminal |
| [plugins](plugins) | Features built on the base, one crate each. [plugins/example](plugins/example) is there to copy, [plugins/keyed-requests](plugins/keyed-requests) lets an agent use web services without getting their keys, and [plugins/phrase-check](plugins/phrase-check) holds back text such as "ignore previous instructions" until you agree. [plugins/scripts](plugins/scripts) lets an agent read and search a lot with one script and get only the answer, [plugins/own-tools](plugins/own-tools) lets it write tools for itself, [plugins/keep](plugins/keep) lets you look at those and at the MCP servers that it proposed, keep and remove them, and [plugins/terminal](plugins/terminal) gives it a shell that stays open, for programs that ask questions. [plugins/security](plugins/security) looks for weaknesses in what you list as yours, and is off until you turn it on with `/targets` |
| [programs/misan](programs/misan) | Optional: `misan`, a session in the terminal, with [goals](#goals) |
| [programs/assistant](programs/assistant) | Optional: a personal assistant in the terminal that [learns](#an-assistant-that-learns), put together from the plugins `growth`, `upkeep`, `outcomes` and `handover`. Its [host](programs/assistant/src/host) runs it for people who talk with it from elsewhere |
| [programs/discord](programs/discord) | Optional: a [Discord bot](programs/discord/README.md) as a way to talk with the assistant. Anyone in a channel can, and it trusts its owner alone |
| [programs/bridge](programs/bridge) | Optional: shows your goals to [Claude Code and Codex](#goals-in-claude-code-and-codex), which start it as an MCP server |
| [spec](spec) | The [rules](spec/tool_rules.rs), [what they cover](spec/COVERAGE.md), and [what is to be built next](spec/NEXT_PHASE.md) |
| [docs](docs) | [How it fits together](docs/architecture.md), [goals](docs/goals.md), and [how to build on the base](docs/plugins.md) |

## Using it

A program gives the session a model, a project folder and a way to ask the user:

```rust,no_run
use futures::future::BoxFuture;
use misan_harness::guard::{Answer, Approver, Question};
use misan_harness::model::http::{Api, Http};
use misan_harness::session::{self, Config};
use misan_harness::settings::Settings;
use std::path::Path;
use std::sync::Arc;

/// Asks on the command line.
struct Terminal;

impl Approver for Terminal {
    fn ask<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Answer> {
        Box::pin(async move {
            println!("Run {} with {}? (y/n)", q.tool, q.input);
            let mut line = String::new();
            match std::io::stdin().read_line(&mut line) {
                Ok(_) if line.trim() == "y" => Answer::Yes,
                _ => Answer::No,
            }
        })
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = Http::new(Api::Responses, "http://127.0.0.1:11434/v1", "your-model");
    let settings = Settings::new(Path::new("."))?.allow("Bash(cargo test *)")?;
    let mut config = Config::new(Arc::new(model), settings, Arc::new(Terminal));
    config.options.system = "You are a careful programmer.".into();
    // config.plugins.push(Arc::new(misan_plugin_example::Example));

    let mut agent = session::start(config).await?;
    agent.say("What does this project do?", &mut |text| print!("{text}")).await?;
    Ok(())
}
```

A few things that a program can set in its `Config`:

| Field | What for |
|---|---|
| `store`, `resume` | `Store::in_database(folder, place)` saves sessions in a [PostgreSQL database](docs/architecture.md#the-database), and lists, searches, branches and deletes them. Long output lies in the folder. `resume` goes on with one. With a store, the agent can also [search](#history) them. `misan_import::open` also starts the server and takes over old sessions |
| `memory` | The folder for what agents [remember](#memory) across sessions |
| `off` | [Parts](crates/harness/src/features.rs) that the session does without, such as `vec![Feature::Memory, Feature::Web]` |
| `agents`, `agent` | The folder with the user's agents, and which one this session is with |
| `models` | Models that the settings of an agent can name |
| `summaries`, `review`, `page_reader`, `judge` | Other models for side tasks, such as a local one |
| `loops` | When to step in if the agent repeats itself |
| `options.max_time`, `options.wrap_up` | How long a turn may take, and how many replies it gets at a limit to [save what it has](docs/architecture.md#at-a-limit). Without them, there is no limit of time, and a turn just ends at its limit of steps |
| `search` | A service behind the tool WebSearch, such as those of [plugins/search](plugins/search) |
| `reach`, `requests` | Whether only models on this computer may be used, and where requests to models are kept |
| `shapes_self` | Lets the agent change what it wrote about itself without asking, through a plugin such as `growth`. Off by default |
| `utc_offset` | The user's time zone in minutes, so that "today" and "tomorrow" are right |
| `wire` | Hears of each web request that the session makes itself, raw, with its keys. The plugin `traffic` uses it and takes those out |
| `options.events` | Hears when a reply starts over, a conversation was summed up, or saving failed |

For a service with an OpenAI-style API, say with `Http::window` how much the model can hold. llama.cpp says it itself: `Sizes`
asks for it. While a turn runs, `Agent::steer()`
hands the agent a message before its next step, keeps one for later, or stops it.

The tools of small MCP servers are there from the start. Those of large ones are loaded when the agent searches for them, which can
cost the service's cache of the conversation once. `Server::deferred` decides otherwise.

Commands don't get variables that look like they hold a key. If one needs it, say so: `settings.pass_env_to("gh", "GH_TOKEN")`.
Then the whole command has the key. To let an agent use a service without that, add the plugin `keyed-requests`:

```rust,ignore
// Optional: no question for requests that only read.
let settings = settings.allow("ApiRequest(github:GET)")?;
// ...
let github = Service::bearer("github", "https://api.github.com", "GH_TOKEN")?;
config.plugins.push(Arc::new(KeyedRequests::new([github])));
```

### In the terminal

The crate `misan-tui` puts a window around a session: the conversation, what the tools do, the questions of the guard, and a place to
type. The harness doesn't know of it, so an app that leaves the crate out stays headless and doesn't compile any of it. With
the crate, one line decides, for the same `Config`:

```rust,ignore
if window {
    misan_tui::run(config).await?; // takes the place of `config.approver`
} else {
    let agent = session::start(config).await?;
}
```

The program `misan` does this too. It opens the window, or does a single task without one if it gets `-p`:

```bash
cargo run -p misan -- --model your-model
cargo run -p misan -- --model your-model -p "What does this project do?"
```

In the window, `/` shows the commands and Tab completes them:

| Command | What it does |
|---|---|
| `/clear` | begins a new session with an empty conversation |
| `/compact [what to keep]` | sums up the conversation to make room |
| `/model [name]`, `/effort [level]` | another model, or how much it thinks. Without a name, there is a list to choose from |
| `/resume [id]`, `/branch`, `/rename name` | go on with a saved session, go on in a copy, name this one |
| `/folders [folder]` | in an app that tells which folders were granted: shows them, and takes one back, also while the agent works |
| `/decisions` | in `misan` and the assistant: [who decided about each call](#who-decided), to search and to export |
| `/tools`, `/tools show NAME [VERSION]` | the tools that agents wrote, and the whole text of one |
| `/tools keep NAME [VERSION]`, `/tools ask NAME`, `/tools remove NAME` | lets this exact text run without a question in later sessions, takes every yes to it back, takes the tool away |
| `/mcp`, `/mcp show NAME`, `/mcp keep NAME`, `/mcp remove NAME` | the MCP servers that an agent proposed. A kept one starts with each session, and its tools still ask |
| `/status`, `/copy` | the state of the session, and the last answer to the clipboard |
| `/continue`, `/undo`, `/help`, `/quit` | go on after an error, take a message back, all commands and keys, the end |

**Tools that an agent writes, and MCP servers that it proposes**, need your yes to their exact text, command or address. It holds for the session, and for the workers of the goals
that you begin there, until each ends. If a worker asks, your yes is for all workers of that goal, and the question says so. A worker in a container has the tools too, and what they run, runs in there, but it has no
servers, no browser and no terminals. A server that names something in the project, or that loads its
program without a fixed version, is not passed on. What a tool or the tools of a server do is asked about as always. To keep something for later sessions, type its command twice: the first
time shows all of it.

**A browser**: `--browser on` gives the agent one with a profile of its own, through the MCP server of Playwright. It needs Node.js and Chrome. You are asked about each step that does
something, and not about looks at the page that is open. If you sign in there, the agent can use that, so a rule that allows its tools covers your accounts there too. Each agent of a goal has an
empty profile for that time, without your sign-ins. Two conversations can't use the browser at once.

**Terminals**: the agent can open a shell that stays open, for programs that ask questions. You are asked about each line. Only you type passwords, in a prompt that shows nothing, and no model
gets them. `misan goal` and `misan-assistant goal` ask for one in the terminal too, but not on Windows. The agent never gets one over Discord.

Sessions are only saved with `--sessions DIR`. The first start with it fetches PostgreSQL once (about 30 MB) and sets it up in
`DIR-database`. After that it needs no network. `--database DIR` puts it elsewhere, for example if the program runs as root or if
PostgreSQL can't take the name of the folder, and that is remembered. Sessions of earlier versions are taken over at the first start.
The old `sessions.db` stays until you delete it. Without `--sessions`, no database is needed.

An app gets `/clear`, `/resume`, `/branch`, `/model` and `/effort` if it calls
`misan_tui::run_with` with its own `misan_tui::Program`, which says how it makes sessions and models.

`--record DIR` keeps a record of what was said and done, in a folder outside the project. Known keys are left out, but it holds
prompts and files, so treat it like the project itself. `--stats DIR` shows from it how fast each model read and wrote, how much
came from its cache, and what side tasks such as reviews and summaries used:

```bash
cargo run -p misan -- --model your-model --record ../misan-record
cargo run -p misan -- --stats ../misan-record
```

The speeds are those that the server measured, which llama.cpp sends along. What a service doesn't say is shown as not known, never
as 0. The assistant always keeps a record, and `misan-assistant stats` shows its figures.

### Goals

Say what is to be reached, and agents work on it until it is, in the window of `misan` (with `--sessions DIR`) or of the assistant:

```text
/goal bring this plan to completion and test it
/goal set Make the parser twice as fast
check: ./bench.sh
freeze: tests
/goal show 1
```

A planner splits the work into items, and workers do them. You are asked about their calls as always. The goal is only reached when each command that
you set passes and the planner names a fact that shows that the work is complete, or another agent, which looks for itself, finds it complete. It ends at 30 rounds, 2 million tokens or 2 hours unless you say
otherwise. A model that costs money needs a price and a limit for the goal. Several models can work side by side, with one that plans and checks what the
others hand in: see [several workers](docs/goals.md#several-workers). The same works without a window: `misan goal set "..." --check ./bench.sh`.
[docs/goals.md](docs/goals.md) says the rest.

`--help` lists the options, such as the address of the service. Without a window nobody is
asked, so calls that need a yes don't run unless `--allow` covers them. For Claude, build with `--features claude` and pass `--claude`.

### Settings that all programs share

`misan` and the assistant have all of these, and the [Discord bot](programs/discord/README.md) all but the last two. `--help` of each says the rest.

- **Ollama by its own interface:** `--api ollama`. Only then does `--window` set how much the model holds, and what you wait for goes before what
  the program does by itself. This tests the connection, and shows the real context, whether calling a tool works, the speed, and how much of the
  model is on the graphics card:
  ```bash
  cargo run -p misan -- --model your-model --api ollama --check
  cargo run -p misan-assistant -- check --model your-model --api ollama
  cargo run -p misan-discord -- --check --model your-model --api ollama
  ```
- **Searching the web:** put a `search.json` into `~/.misan` for `misan`, into the home of the assistant (`~/.misan-assistant`), or into the data folder of the
  bot. `{"service": "searxng", "url": "http://127.0.0.1:8888"}` is a [SearXNG](https://docs.searxng.org) server of your own, and
  `{"service": "brave", "key_env": "BRAVE_KEY"}` is Brave Search, with the variable that holds your key. You are asked before each search. Without
  the file there is no such tool, and without the key nothing is sent.
- **Local models only:** with `--local-only on`, no model, search service or MCP server elsewhere is asked, and nothing is handed to Claude Code.
  `--local-only box:8080` is the same with that computer allowed too. It is saved with the conversation, until you say `off`. Web pages still
  load, and programs that run here, such as commands, are not held to it.
- **Your own PostgreSQL server** in place of the one that comes along:
  `--database postgresql://me@localhost:5432/misan --database-password-env NAME`. It has to be on this computer. The password stays in the variable,
  which no command gets. The address and the name of the variable are remembered. Each home needs a database of its own.
- **Keeping requests to models** as they went out, to look at: `misan --requests DAYS`, or `misan-assistant requests on DAYS`. Off by default.
  Keys are left out, but all else is in there. The agent can't reach them, and they go when their time is over.
- **What was used:** `misan --stats DIR` and `misan-assistant stats` show the tokens of each role, and how often each tool ran and failed.
- **For the bot with `--work`**, both of these go through the assistant, since it uses the same home: `misan-assistant stats`.

### What was sent to the web

The plugin [traffic](plugins/traffic) records web requests, so that you can see later what was sent and what came back: those of the harness,
and those of the agent's commands. It is off until you turn it on, for as many days as you want to keep them:

```sh
misan --model NAME --sessions DIR --traffic 7
misan-assistant traffic on 7     # and later: misan-assistant traffic off
```

`/traffic` lists the newest, and `/traffic ID` shows one. `/traffic goal 3` lists those that a goal rests on, `/traffic session ID` those of a
session, and `/traffic before ID` goes further back. The Discord bot shows them to its owner alone, in direct messages. After the set time
all of it is deleted, except what a goal rests on. The agent can neither read what is recorded nor turn it on or off.

- **It is no protection.** Commands get a proxy on this computer through their environment. A program that ignores that is not recorded, and
  nothing says so. Nor is what runs in a terminal of the agent, in its browser, in containers, in MCP servers or in language servers, nor
  what the tools of [discord-server](plugins/discord-server) ask of Discord.
- **Keys, cookies and passwords** are taken out before anything is saved, but only where a name beside them says what they are. A secret
  that stands alone in a text can be saved.
- **If your variables name a proxy,** such as that of a company, commands go on using it and are not recorded. You are told.
- **Of requests to models,** only the address, the sizes and the times are kept.

[What it can't do](docs/plugins.md#recorded-web-requests) says more.

### Make a local model faster

`misan-engine` chooses the settings of the model server on your computer, says why, measures them and undoes what it changed. The server
does the work, so it has to be installed already: `llama-server` of llama.cpp, or Strata.

```bash
cargo install --path plugins/engine
misan-engine setup --program /path/to/llama-server --model /path/to/model.gguf
misan-engine plan          # what it would set, and why. Starts nothing
misan-engine apply plan    # asks you, starts the server once to see that it works, then saves
misan-engine tune --also ubatch-size --also spec-type   # measures what is faster here, for at most 20 minutes
misan-engine apply tune
misan-engine start
```

Your settings are in `~/.misan/engine/server.json`. You can edit them at any time, and what you set yourself is never replaced. `undo` puts the file
back to the byte. End your server before you measure, since both would need the memory.

- What can change the answers of the model is only tried if you name it with `--also`. If the whole model is on the graphics card, nothing else is left to
  try. [All settings](docs/engine-settings.md)
- `bench` measures once and names everything that the result depends on. `compare` refuses results from different set-ups.
- After an update of the server, the model or the driver, `recheck` measures whether your settings are still as good.
- No agent of `misan`, the assistant or the Discord bot can change these settings, the results, or the program that is started, also not with your yes. A
  script that an agent wrote and you let run is not held back, and nothing is if you keep all this in another folder with `--home`.

It was tried with a build of llama.cpp for the processor. On a graphics card, and with Strata, it was not run yet.

### Agents

Each agent has a folder in the one that `Config::agents` names. Every file may be missing:

| File | What it holds |
|---|---|
| `IDENTITY.md` | Name and a line about it |
| `SOUL.md` | Personality: tone, opinions, style |
| `AGENTS.md` | Its role: tasks, way of working, when to ask |
| `USER.md` | What you prefer. It counts before what the agent [learned](#memory) |
| `skills/` | Skills of its own |
| `agent.toml` | `model`, `reviewer`, `summaries`, `page_reader`, `judge`, `tools`, `max_steps`, `max_output`, `compact_at`, `off` |

The rules of the project come from its `AGENTS.md`, or else `CLAUDE.md`. No agent changes any of these files without asking you. Other
agents can start one by its name, and then it gets its role but not its personality.

### Memory

With a folder in `Config::memory`, the agent keeps what later sessions should know: what you prefer, how you corrected it,
decisions, and where things are. Each memory is a small Markdown file about one thing, for this project or for all. All
worktrees of a repository share theirs. Agents share them too, unless a program gives them folders of their own.

- A session starts with a list, one line for each memory. The agent reads the rest when it needs it.
- It saves on its own, without asking. You are asked when it copies text from the web, and before anything is deleted for good.
  Text copied from an MCP server and keys are not kept.
- Memories are the agent's notes, not your word, so they approve nothing.
- The memory `profile` is about you, for all projects. Every session starts with its text, up to 1,500 bytes. The agent is told to put
  in only what you said or confirmed. What you write in `USER.md` counts before it.
- You can change or delete the files yourself, and add fields of your own at their head. All earlier versions are in the folder `old`.
- If you move or rename a project, or make a repository around it, its next sessions offer to take over the old memories, and ask you first.

To do without it, leave the folder out, or switch it off with `off`, also for a single agent: `off = ["memory"]` in its `agent.toml`. With
`"memory-saving"` it can only read.

### History

In a session with a `store`, the agent can search what was said and what tools gave: in earlier sessions with the same agent in the
same project, and in this one before it was summed up. Archived sessions are left out, and so are lines that hold a key. What it
finds approves nothing. Output of tools is only found in sessions that were saved since this was added. To do without it:
`off = ["history"]`.

### Who decided

In a session with a `store`, each decision about a call is kept: whether you, a rule, a model or a time limit decided, why, and how long it took. `misan` and the
window of the assistant show it with `/decisions`, and the Discord bot shows it to its owner with `!decisions`, in direct messages only.

| Typed | What it gives |
|---|---|
| `/decisions` | the newest 20, and how to see earlier ones |
| `/decisions NUMBER` | all of one: the call, what the question said, whose call it was, the reason |
| `/decisions by:person was:refused tool:Bash days:7 words` | only those that fit. There are also `by:rule`, `by:model`, `by:time`, `by:nobody`, `was:allowed`, `session:ID` and `goal:NUMBER` |
| `/decisions check` | one of the calls that a model allowed, by chance, so that you can see whether you agree. Nothing waits for that |
| `/decisions right NUMBER`, `/decisions wrong NUMBER why` | notes what you think of a decision. You can say it again if you change your mind |
| `/decisions seen NUMBER` | what there was to see for it: your messages, the calls before it, and the files that it would use |
| `/decisions export FILE` | a new file with all of them, or with those that fit what you add. With `.csv` at its end it is a table, else each line is a JSON object |

It is a record: nothing in it allows a call again, and no agent can read it. Known keys are left out. It goes with its session. If the database is away, a call waits
for it. If the database can't save a decision, the session goes on, you are told, and each list and export says that the history has a gap there.

For what you decide yourself, the history also keeps what there was to see at that moment, and whether a model had warned you. Of the calls that a model allowed, such as in auto
mode, it keeps that for one in 50, picked by chance. A small model for this computer can later learn from both which calls are dangerous.

What you decide outside of a session is there too, and stays when sessions are deleted: `/tools` and `/mcp` with keep, ask and remove, the checks of a goal that you begin or go
on with, folders that you clear for a service or take back (`clear`, `unclear`), and auto mode. So is each change to a goal that [Claude Code or Codex](programs/bridge) wanted. If one of them is
refused the same again and again, that counts up on one line for an hour. What you say with options at the start of a program, such as `--allow`, is not noted by itself: the line of
each call that it lets pass names the rule.

### What you think of an answer

`/good` and `/bad` note what you think of the last answer, in `misan`, the window of the assistant and Discord (`!good` and `!bad` there). A thumb up or down on an answer in Discord does the same, also
on an older one, and taking the thumb off takes it back. Only yours count.

| Typed | What it notes |
|---|---|
| `/good why`, `/bad why` | that it was good or bad. The reason can be left out |
| `/bad style too long` | that you minded how it was said |
| `/bad content that is the wrong file` | that you minded what it said or did |
| `/bad refused` | that it refused what it should have done |
| `/good undo`, `/bad undo` | nothing any more |

The newest word counts, and taking a thumb off leaves what you typed. If the service of a model just refused, `/bad` is about that refusal. Nothing of it goes to a model by itself, and no agent can read it. It is there so that a model for this computer can later learn how you like it to talk. It goes with its
session. If the service of a model refuses, what the model had said until then is kept too, but the conversation goes on without it.

## An assistant that learns

`programs/assistant` is a personal assistant that starts without a character and finds one with you. It changes how it talks and
works through your conversations. You never have to edit a file.

```bash
cargo run -p misan-assistant -- --url http://127.0.0.1:8080/v1 --model your-model
```

It remembers these options. `--help` shows the others.

The first start fetches PostgreSQL once (about 30 MB) and sets it up in `sessions-database` in its home. After that it needs no
network. If the server can't run there, for example as root in a private folder, `--database DIR` puts it elsewhere, and that is
remembered. Conversations, counts and cleared folders of earlier versions are taken over at the first start, and the old files
stay as they are. Don't go on using an earlier version with the same home. On Windows, start the assistant once by hand before you
turn on `hourly`.

The database belongs to its home. It knows from which folders the assistant learned, which ones you cleared, and what was spent
this month. With another one, or an old copy, nothing starts, and the assistant says so. If the right one is gone for good, start
once with `--accept-database`, which makes a new one if there is none: then no folder is cleared for a service any more, also not
what the assistant knows, and the costs of the month are counted on from what is in that database. If you want to put a backup in
its place, close the assistant first.

| What it learns | From what | Where it lies, in the agent's folder |
|---|---|---|
| Who it is and how it talks | What you ask for, at once. What it only notices, after three conversations | `SELF.md` |
| How to do things | Your corrections, and failures that it solved | `learned/skills/` |
| What works on your computer | Its work | `learned/notes/` |
| You, other people, projects, tasks | What you say | the [memory](#memory) |

- **It is one assistant wherever you talk with it**, in its window or in [Discord](programs/discord), with one memory. Each thing that it learned says where, such as
  `window`, `discord:dm:YOUR_ID` or `discord:server:SERVER:PERSON`. In private it recalls all. Where others read, it recalls only what it learned there, until you
  ask it yourself for more. What it saves after that carries both labels, so it isn't told there unasked.
- **It tells you** of each change, with the reason. "Take that back" undoes it, and "always keep that" fixes a trait.
  `/learned` lists the changes, and `/undo-learned NUMBER` takes one back without the agent.
- **It asks once** about each task that is past its day.
- **After a conversation** it goes over it once, half an hour after the last message, and tidies up now and then. That costs at most
  400,000 tokens a day, and without a limit a day for a model on this computer. It happens while the window is open. `misan-assistant upkeep --hourly on` lets Windows do it once an hour
  while it is closed.
- **It works on long tasks by itself**, one step about once an hour, but not from 23 to 8 o'clock (`--quiet FROM-TO`). Only you can change a task, not others in a
  conversation. You agree to the goal, to the
  one folder where it may change files, and to web pages. Nobody is asked while you are away, so whatever else needs your yes is refused. A task
  with web pages gets no memory and can't read what the assistant keeps, so that no page can have it sent away. With a model on this computer, it also looks for something useful to do when
  no task is due, and now and then between tasks: it reads, changes files only in the project, and tells you of at most three such things a day.
- **The service of a model that is not on this computer** sees a folder only once you cleared it, by `--clear` or by a yes when it is needed.
  `--unclear` takes that back. What was learned in other folders counts too: clear those, or the conversation goes without it. This
  holds for every way to a model, but a command that reads a folder without naming it is not noticed.
- **It works in the project folder** without asking for each change, and asks for others, such as Downloads. `--folder` gives one for good.
  `/folders` in the window shows them, and takes one back at once.
- **What you allowed three times** can become a rule: you are asked once, and nothing is added without your yes. What always asks still does.
  A command is allowed as it stands, and in that project alone. If it runs a file, it also runs what the agent changed in there later.
  `misan-assistant rules` shows them, and `rules forget` takes one back.
- **Scripts run in a fence** on Windows: PowerShell and Python reach one folder, no network and no key files, so they need no question.
  Other commands ask as always.
- **Files can be put back** as they were before a message or a script, for 7 days. That does not cover what other commands changed.
  A folder that it makes itself gets Git with a first commit, if Git is installed. Folders of yours never do.
- **Other models can judge its calls**, once you set them in `reviewers.json` in its home, as [bounds.rs](programs/assistant/src/bounds.rs)
  shows. One decides about calls that no rule covers, and can leave what it is unsure about to a second one, such as a cloud model. [Auto mode](programs/discord/README.md#commands)
  in Discord needs the same file. Others only judge along, so that `misan-assistant report` can compare them.
- **Files with keys or passwords** are refused, unless you name one with `--key-file`.
- **What a model learns alone is a draft** until a trusted one or you agree. You hear of new ones at the next start, and say yes or no in the conversation. `--trust-reviews` says that yours is good enough. Your memory
  is saved either way, with your own words as proof for what is about you.
- **It can propose [goals](docs/goals.md#in-the-conversations-of-the-assistant)** that other agents work on beside your conversation. Each begins only with your yes. They can read what it learned, and it learns from them.
- **It can't approve anything.** What it wrote about itself stands in the prompt as its own words, and the guard doesn't read it. Text
  that is copied from the web is not taken over without asking. That check only knows copies of 8 words or more, so a
  change after a conversation with text by others is marked, and shown to you first.
- **One model does the work**, best a local one with reasoning. What it can't do, it can send on:
  - **To Claude Code**, with Sonnet or Opus, once you turned that on with `--handover on`. You need your own installation of it, with your own
    login. You see the text that goes out and are asked each time. It works in its auto mode, in a copy of your last commit, on a branch that you can
    merge if you want it. It is told to stay there, but nothing holds it there.
  - **To a model at a service**, if you set one in `cloud.json` in its home, as [cloud.rs](programs/assistant/src/cloud.rs) shows. It only gets something
    once you cleared the folders for that service. No more than $50 a month is spent on it and on goals together, or what you set there or with
    `--dollars-a-month`. `misan-assistant costs` shows the sum. This counts for one home. In `misan`, it counts for the goals in one database.
- **Its check for keys and private folders is a safety net.** It goes by what a command says. A program that opens such a file by itself, such as a
  Python script outside the fence, is not noticed, so what it read could later go to Claude or a service.
- **Each part can be off:** `--off character`, `skills`, `kinds` (of memory: people, projects and tasks), `reviews`, `outcomes`, `folders`, `undo`, `scripts`,
  `clearance`, `rules`, `git`, `tasks` (long ones) or `initiative`.

The parts are crates of their own, for use in other programs:

| Crate | What it does |
|---|---|
| [plugins/growth](plugins/growth) | Character, notes, learned skills, kinds of memory, undo, and the review of a conversation |
| [plugins/upkeep](plugins/upkeep) | Does such work on time, once, and within limits, also with several programs open |
| [plugins/heartbeat](plugins/heartbeat) | Works on long tasks while nobody is there, one step at a time, and looks for something useful to do |
| [plugins/outcomes](plugins/outcomes) | Keeps how tasks turned out, compares reviewers without any effect, and gives Claude Code [cases to grade](.claude/skills/evaluate-models) |
| [plugins/handover](plugins/handover) | Hands a task to the installed Claude Code, in a copy of the project |
| [plugins/folders](plugins/folders) | Lets the agent ask for more folders to work in |
| [plugins/fence](plugins/fence) | Runs scripts where they reach one folder and no network. Only on Windows so far |
| [plugins/terminal](plugins/terminal) | A shell that stays open, for programs that ask questions. Tried on Linux only |
| [plugins/undo](plugins/undo) | Keeps files as they were before a change, and puts them back. Can give new folders Git |
| [plugins/git-ai](plugins/git-ai) | Tells git-ai which model changed which file, so that it notes it with your commits. Nothing of what was said goes along |
| [plugins/habits](plugins/habits) | Offers once to make a rule of what you allowed several times |
| [plugins/clearance](plugins/clearance) | Keeps what is in a folder from services that you have not cleared for it |
| [plugins/engine](plugins/engine) | [`misan-engine`](#make-a-local-model-faster) for the settings of the model server, and a guard that keeps agents away from them |
| [plugins/search](plugins/search) | Searches the web with Brave Search or a SearXNG server |
| [plugins/containers](plugins/containers) | Runs the tool calls of a worker in a container of Docker or Podman |
| [plugins/failover](plugins/failover) | Asks the next model in an order of yours when one can't be asked |
| [plugins/goals](plugins/goals) | Works on a [goal](#goals) with a planner, workers and a judge until it is proven |
| [plugins/crew](plugins/crew) | Reads from one file who works on goals, with which limits and where, for all programs |
| [plugins/budget](plugins/budget) | Keeps a limit on what a model costs in a month |
| [plugins/gpu-pause](plugins/gpu-pause) | Has a local model give way while a game or the like needs the graphics card |
| [plugins/discord-server](plugins/discord-server) | Tools for moderating and looking after Discord servers, which the Discord bot has for its owner |

How well this works with real models is measured by [eval/growth](eval/growth). What was measured and what was not is in
[COVERAGE.md](spec/COVERAGE.md#agents-that-learn).

### Goals in Claude Code and Codex

`misan-bridge` shows them your goals, what was found and tried for each, and how much of the project was looked at. They start it themselves:

```sh
claude mcp add --scope user misan -- /path/to/misan-bridge --home /home/me/.misan-assistant --for claude
codex mcp add misan -- /path/to/misan-bridge --home /home/me/.misan-assistant --for codex
```

- **`--home`** is the home of the assistant. For the goals of `misan`, give `--sessions DIR` in its place, with the same folder as there.
- **Both are cloud services**, so they only see what came from folders that you cleared for them. If something is held back, the
  answer says so, and names the command that clears a folder: `misan-assistant clear Anthropic "/home/me/shop" --home "/home/me/.misan-assistant"`, or `OpenAI` for Codex.
  What was saved under `--local-only` stays hidden until you lift that.
- **It only reads.** To let them add hints and withdraw work items too, write `{"changes": true}` into `bridge/settings.json` in the home. They
  can never set or close a goal, and no agent of the harness can write that file. What they add counts as a text by others.
- **What agents found and nobody looked at yet** they get with `list_leads`, for goals that have not ended or for one that they name, and `read_coverage` says how far the map of a goal was gone through, counted as the harness does it.
  Only what they may see is in the lists and in the counts.
- **To follow a goal that is worked on**, `list_changes` gives what happened, and with the number that it names at its end only what came since.
- **What was asked and shown** is in the record in the home.

## Features of the crate

Features of the `misan-harness` crate, both off by default:

- `claude`: Claude through its own API
- `computer`: the real screen, mouse and keyboard, on Windows

## Building and testing

`tests/connections.rs` needs the `claude` feature, so tests run with it:

```bash
cargo test --workspace --features claude
```

To write less to the SSD, builds have no debug data, no PDB files and no incremental cache. A panic still says its file and line,
but a backtrace on Windows has no names or lines. To get them, or to use a debugger, build once with these set in PowerShell. Use a
folder of its own, or everything is built again when you change back:

```powershell
$env:RUSTFLAGS = "-Clink-arg=/DEBUG"; $env:CARGO_PROFILE_DEV_DEBUG = "line-tables-only"; $env:CARGO_TARGET_DIR = "target/debugging"
```

One of the tests, `tests/layers.rs`, fails if the base ever depends on a plugin. There is no CI, so run the tests before
merging, `scripts/base-alone.sh` to see that the base works without the crates for learning, and the proof below after a change to `crates/gate` or `spec/tool_rules.rs`.

The harness is developed on Windows. On Linux the tests pass too. `esc_stops_the_turn_and_a_message_steers_it` in `crates/tui` can fail there
at random while others run beside it.

The proof of the rule check needs Verus:

```bash
cargo verus verify -p misan-gate
```
