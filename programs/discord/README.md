# A Discord bot

It talks in a Discord server like one of its members: it hears every message, and answers in the channel if it has something to say. For its owner,
it is the whole harness, in the channels and in direct messages. Conversations go on after a restart.

This program is only the way to Discord. The agent, with what it learns, its reminders and its long tasks, is the
[assistant](../assistant), which knows nothing of Discord: see [how they fit together](../../docs/architecture.md#talking-with-the-assistant-from-elsewhere).

## Who is trusted

Only the owner, known by their Discord user id.

| | Owner | Everyone else |
|---|---|---|
| Talk, reactions, stickers, media, reminders | yes | yes |
| Their words count as | the user's | text by others, like a web page |
| Have it run commands, change files and start sub-agents, with `--work` | yes | **no, but only since its instructions say so** |
| Have it [look after the server](#looking-after-servers), with `--work` | yes | no |
| Answer the questions of the guard, with buttons | yes | no |
| [Commands](#commands), direct messages | yes | no |
| Limit | none, but without `--work` also 3 questions for each message | 20 messages an hour each, 500 a day together, and 3 questions to the owner for each message. The answer to a fourth is no, and the bot says so |

With `--work DIR`, all in a channel talk to the same agent, which has all tools of the harness. It is told your Discord user id, and to
trust nobody else. **That is an instruction and no lock:** someone may talk the model into using a tool for them. Then only the guard is left. It asks
you about what no rule covers, but not about files in the work folder, and in [auto mode](#commands) another model decides instead of you. So
only let people in the channel whom you would let near your computer, or leave out `--work`: then it has no tool that runs commands or changes files.

- **As in the terminal, it changes files in that folder without asking.** For other places, and for commands that no rule covers, it asks. So
  give it a folder of its own.
- **Everyone in a channel can read what it answers you there.** For private things, write to it directly.
- Messages of other bots and of webhooks are ignored. Without `--channel`, it only talks in servers that you are in.

## It learns

With `--work`, it is the [assistant that learns](../../README.md#an-assistant-that-learns): it has a character, skills and a memory, and goes over each conversation
once it rested for half an hour. That holds for all conversations. A review reads all that was said, also by others and in messages that the bot fetched with a tool of an MCP server, so
that the bot can learn how people talk there. What others wrote never counts as your word: with it, changes to its character and skills are drafts until
you agree, which it shows you in your direct messages, unless you start it with `--trust-reviews`: then they count at once, `!learned` lists them and `!undo-learned NUMBER` takes one back. Memories need your own words as proof. If you said nothing there, nothing goes to memory. `--off PART` leaves out a part, such as `reviews`.

### One memory, with labels

It is the same assistant as in the window of `misan-assistant`, with the same home (`~/.misan-assistant`, or `--home DIR`). What you tell it in one place, it knows in the others.
Each memory, note, skill and conversation says where it comes from:

| Label | Where |
|---|---|
| `discord:dm:PERSON` | your direct messages |
| `discord:server:SERVER:PERSON` | a server, and who spoke |
| `window` | the window of the assistant |
| `discord:before` | Discord, from before there were labels |

- **In your direct messages it recalls all.** The label says where each thing is from.
- **In a server it recalls only what it learned in that server.** If you ask it there yourself, it can look up the rest, also from your direct messages. Others can read that answer.
  What it saves after that carries both labels, so it isn't told there unasked. Nobody else can have it look.
- All channels of a server count as one place, so what was said in a private channel of it can come up in another one. The character of the assistant is the same everywhere.
- `!learned`, `!tasks`, `!tools` and `!mcp` answer only in your direct messages, since they show what is from everywhere. `!tasks stop NAME` works in a channel too.

**If you used the bot before,** the first start copies what it learned in `~/.misan-discord/assistant-YOUR_ID` to the shared home: conversations, memories, notes, skills and open long tasks.
The old folder stays as it was. Drafts that waited for you, tools that it wrote and rules that you agreed to are only there. If both have a character, that of the shared home stays.
One home has one owner. For a second bot with another `--owner`, name another folder with `--home`.

## It works by itself

Tell it about something that takes days, and it offers to make a long task of it. You agree with a button to the goal, the folder and web pages, also in auto mode. About once
an hour, but not from 23 to 8 o'clock (`--quiet FROM-TO`), it does one step of a task. If none is due and its model is on this computer, it looks for something useful to
do for you, and changes files only in the folder for work. Security audits wait until you ask for them. What comes of it is told in your direct messages alone. A message to the bot goes first: the round stops,
and is done again later. `!tasks` lists the tasks, `!tasks stop NAME` ends one, and `--off tasks` or `--off initiative` leaves that out.

## Set it up

1. In the [developer portal](https://discord.com/developers/applications), make an application. Under **Bot**, copy the token and turn on
   **Message Content Intent**.
2. Under **OAuth2**, make a link with the scopes `bot` and `applications.commands`, and these permissions: View Channels, Send Messages, Create Public Threads, Send
   Messages in Threads, Read Message History, Add Reactions, Attach Files, Embed Links. Open it to add the bot to your server.
3. In Discord, turn on **Settings > Advanced > Developer Mode**. A right click then copies your user id and the id of the channel.
4. Put the token into the variable `DISCORD_TOKEN`, and start the bot:

```bash
cargo run --release -p misan-discord -- --owner YOUR_ID --model your-model --work FOLDER
```

The first start fetches PostgreSQL once (about 30 MB) and puts it beside the conversations: in the home of the assistant, or without `--work` in `--data`. After that it needs no network.

For Claude, build with `--features claude`, pass `--claude`, and set `ANTHROPIC_API_KEY`. `--help` lists all options, among them:

| Option | What for |
|---|---|
| `--channel ID` | Only talks in this channel. Can be repeated. `!channels` changes it later |
| `--only-mentions` | Only answers if it is mentioned |
| `--threads` | Begins a thread for each message that it answers. |
| `--work DIR` | The folder in which it works for you, see [above](#who-is-trusted) |
| `--price IN,CACHED,OUT` | What a million tokens of the model cost in dollars. A model at a service only works on goals if this is known |
| `--allow RULE` | What may run there without asking, such as `Bash(git status)` |
| `--no-server-tools` | Leaves out the [tools for your servers](#looking-after-servers) |
| `--mcp FILE` | MCP servers whose tools it gets at work, in the usual form with `mcpServers` |
| `--media DIR` | Pictures, GIFs, videos and other files that the bot can post, up to 10 MB each |
| `--about FILE` | Your instructions, such as what the channel is for and how the bot should talk |
| `--project DIR` | A folder that it can read. **Everyone in the channel can have it read out.** Files that are known to hold keys are refused, and so is `.git` |
| `--home DIR` | The home of the assistant, see [one memory](#one-memory-with-labels). Default: `~/.misan-assistant`. A model for single tasks, a search service and who works on goals are set there too, in `cloud.json`, `search.json` and `crew.json` |
| `--switch FILE` | Lets you write `!off` and `!on` in a channel or thread of the bot, to free the memory of a local model. The file is there while it is off: whatever runs the model has to look at it, and stop or start the model. The bot stays connected |
| `--gpu-pause FILE` | The model gives way while another program, such as a game, needs the graphics card, see [below](#while-you-play). The file is there meanwhile: whatever runs the model has to look at it, and stop or start the model |
| `--picked FILE`, `--choice NAME` | Lets you write `!model` to see the models that you named with `--choice`, and `!model NAME` to change. The file holds the name of the one in use. What runs the models has to follow it, and let each answer to the name in `--model` |
| `--database DIR` | Another folder for the database, if it can't be started beside the conversations. If you moved the database, name the folder where it is now. It is remembered |
| `--accept-database` | Goes on with a database that is not the one that was there so far, and only does that. Then the service has to be cleared anew for what the assistant knows, with `misan-assistant` |
| `--web` | Lets it load web pages, and search the web if you set a service. You are asked each time. At work it always can |
| `--api ollama`, `--local-only`, `--database ADDRESS` | Ollama's own interface, local models only, and a PostgreSQL server of your own: see [settings that all programs share](../../README.md#settings-that-all-programs-share), also for the search |

With another `--owner`, `--project` or `--about`, the bot goes on in its old threads, but without what was said there before. In threads
of a channel that you no longer list, it does not answer.

## Commands

They have the names of the [window in the terminal](../../README.md#in-the-terminal). Each works as a slash command of Discord, and as a message with `!`, such as `!off`.

| Command | What it does |
|---|---|
| `!stop` | ends the work in a thread |
| `!clear` | begins anew in the thread. `!resume` finds the conversation from before |
| `!compact [what to keep]` | sums up the conversation to make room |
| `!model [name]` | shows the models, or changes to another one for all threads. Needs `--picked` |
| `!effort [level]` | how much the model thinks in this thread. Needs `--effort` |
| `!resume [id]`, `!branch`, `!rename name` | go on with a saved conversation, go on in a copy, name this one |
| `!status` | the model, the conversation and how full it is |
| `!decisions` | [who decided about each call](../../README.md#who-decided). Only for you, in direct messages. `!decisions export NAME` writes a file into the folder `exports` of the bot |
| `!continue`, `!undo` | go on after an error, take the last message back if nothing answered it |
| `!channels [all or this]` | where it talks: in the whole server, or only in this channel |
| `!good [why]`, `!bad [style, content or refused, and why]` | notes [what you think](../../README.md#what-you-think-of-an-answer) of the last answer. A thumb up or down on any of its answers does the same |
| `!auto [on or off]` | auto mode: you are only asked about what a judge takes for dangerous and you did not allow. The judge is a model of its own, which you name as `first` in `reviewers.json` in the home of the assistant, as [bounds.rs](../assistant/src/bounds.rs) shows. A second one, `cloud`, gets what the first is unsure about, if you name one. Without a judge you are still asked about each call, since the model that talks never judges itself. If you told it that it may do something, that holds until you take it back. Shutting down or wiping a drive needs your plain word, and for money and weakened protection you are always asked. All else runs, also deleting, sending and installing things. For what someone else's message led to, you are still asked if the harness wants a yes. The judge can be wrong. `!decisions check` shows you some of what it allowed. Off at first |
| `!learned`, `!undo-learned NUMBER` | what it learned lately, and taking one of these back |
| `!traffic [id]` | the newest web requests, or one of them, if you [recorded](../../README.md#what-was-sent-to-the-web) them. For the owner, in direct messages |
| `!off`, `!on` | unload the model and load it again. Needs `--switch` |
| `!help` | all of them |

`/copy`, `/quit` and `/folders` of the window have no use here.

## While you play

With `--gpu-pause`, the bot looks every few seconds at what else uses the graphics card.

- The card counts as busy when one other program holds 1.5 GB of its memory, or all others together have it work at 40 percent, for about ten seconds. The model is
  then unloaded, and does not load until the card was free for about a minute.
- Work stops where it is and goes on by itself afterwards. Messages wait too, and the bot says so. What others say in a
  channel without meaning the bot is not answered later. If the bot or the computer is restarted meanwhile, what waited is dropped, also a task
  that had begun: send it again, or use `!continue` for your last message. Reminders still come, but tasks, reviews and news of background work wait.
- `!status` says that it waits. Which program needs the card it only says in your direct messages.
- What the bot started itself does not count, such as a program that makes pictures.
- It works on Windows with an NVIDIA card. If the use of the card can't be read, nothing waits.

## Looking after servers

With `--work`, it has tools for the servers that you are in, from [plugins/discord-server](../../plugins/discord-server):

| Tool | What it does |
|---|---|
| `DiscordRead` | the server, its channels, roles, members, messages, pins, bans, audit log, invites and threads |
| `DiscordMember` | timeout, kick, ban, unban, nickname, roles |
| `DiscordMessage` | send to another channel, delete, purge, pin |
| `DiscordChannel` | make, change and delete channels, threads and invites, and who may do what in a channel |
| `DiscordRole` | make, change and delete roles |
| `DiscordApi` | any other call about a server or channel, such as emojis, events or automod |

- **Only while it answers you.** For a message of anyone else, they refuse. This is no matter of what the model was told.
- They leave servers alone that you are not in, and direct messages.
- Looking needs no yes. Changes are up to the [guard](#who-is-trusted), and in auto mode to the judge. You are always asked about changes of
  permissions, such as who has which role, and about changes with `DiscordApi`.
- The bot needs the Discord permissions for them, such as Ban Members or Manage Channels, and its role must be above the roles of those it moderates.
  To list all members, turn on **Server Members Intent** for it in the developer portal.
- `--no-server-tools` leaves them out.

## While it works

- In a channel, it shows its steps only when it works for you with tools. If it takes longer than ten seconds without a word, it says so there too. If others wrote meanwhile, its answer says which message it is for. In threads and direct
  messages, it puts 👀 on a message until that is answered, and shows the text so far.
- What it says between its steps is posted right away. If a message does not get through, it is sent again for about eight minutes. If Discord refuses one for good, the answer says so.
- While the model still loads, it waits for up to ten minutes instead of giving up.
- A message that you write while it works for you reaches it at its next step (📨). One with something that has to load waits for the end of the
  work: files, stickers, previews of links and messages that you pass on. What you write after it still reaches the work at once, and is told to it again
  after that one, so that your newest word stays the newest.
- For the limit of questions, it counts who caused the work and not who wrote last. Each message begins the count anew, also one by you, so what you write in the
  middle of the work of someone else brings three more. If both you and someone else had it begin something in the
  background, it can't tell whose news there is, and then the limit holds.
- It gets up to 20 messages from the channel that it did not hear yet, as text by others.
- When a background task ends, it goes on by itself.
- Text files that people post are read, up to 30,000 characters. So are messages that they pass on, as text by others.
- It can ask the owner a question with buttons, and the owner can answer in their own words. A no can have a reason, too.
- It can post polls.
- It sets reminders, also daily or weekly ones, and pings whoever asked. While the bot is not running they wait, and come once it is back. One that can't be posted is tried for a day. A reminder posts
  its text. With `--work`, it can also set itself a task for a time, such as each morning, and then works on it. Only you can have it do that. Tasks
  wait while the model is off. A reminder or task can be cancelled by whoever asked for it, and by you.

## Media

- It reacts with usual emojis and those of the server, and posts stickers of the server and files from `--media`.
- It sees pictures, stickers and GIFs if the model can. Of a GIF it sees one frame, and of a video the still that Discord makes. It hears no sound,
  and some animated stickers (Lottie) can't be shown.
- A GIF from Discord's own list is a link. The bot sees it only if Discord had a preview ready when the message came.
