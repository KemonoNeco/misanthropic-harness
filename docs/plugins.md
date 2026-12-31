# Building on the base

The base harness works by itself, and its core loop, guard and tools are not plugins. To add a feature without changing the
base, write a crate that implements the `Plugin` trait. This page calls such a crate a plugin. It is compiled into your
program, not loaded while that runs, and it can't replace the proven check.

## Start

1. Copy `plugins/example` to `plugins/<name>`, and name the crate `misan-plugin-<name>`. The workspace finds it by itself.
2. Implement `Plugin`:

   ```rust,ignore
   impl Plugin for Example {
       fn name(&self) -> &str {
           "example"
       }
       fn register(&self, to: &mut Registry) -> io::Result<()> {
           to.tool(CountLines::new());
           to.rule(no_lock_files);
           to.instructions("To learn how long a file is, use CountLines instead of reading it.");
           Ok(())
       }
   }
   ```

3. Turn it on in the program: `config.plugins.push(Arc::new(Example));`

Settings of a plugin are fields of its struct. Take programs to run and folders to use only from the user, never from a
project.

## What a plugin can add

| Call | Adds |
|---|---|
| `tool` | A tool for every agent, also for Explore and Plan agents, which should not change files |
| `main_tool` | A tool for the main agent alone |
| `rule` | A check of every call by every agent, which can refuse it with a reason |
| `asks` | A check of every call that can have the user asked first, whatever they allowed. `Look::leaves` says whether something may go to another computer |
| `asks_more` | Like `asks`, for a question whose yes can hold beyond the one call. `Asked::lasts` says so, and then only the user can give it, no model |
| `settings().folders()` | Folders besides the project in which files are changed without a question. Take them only from the user, and check them with `may_grant`. `settings().keys_below` looks for files with keys further down |
| `settings().allow_now(rule)` | A rule that allows calls from now on, until the session ends. Only for one that the user agreed to in person, never for what an agent or a text says. What always asks still does |
| `agreed` | A look whether the user agreed in person to just this command, before an agent runs it. The yes counts for the tool, the words and the folder in it, as an allow rule would. Ask and deny rules, closed files, what always asks and a later no count more |
| `screen` | A look at text by others, such as web pages and results of MCP servers. The user decides whether the agent gets a text that it has something against |
| `hooks` | Work before a call runs, after it, and when a turn ends |
| `instructions` | Text at the end of the system prompt |
| `saves(tool)` | Names a tool of the plugin that also runs when a turn is at its [limit](architecture.md#at-a-limit), since it saves what the agent has. The guard decides about it as always |
| `offers()` | A way to offer the user something, such as a rule. It takes turns with the questions of the session and goes away for any other |
| `notices()` | A way to tell the main agent something later, also with text by others, which is marked as such |
| `jobs()` | Background tasks that stop with the session |
| `settings()` | The session's settings, to read |
| `guard(path)` | A file or folder that no agent changes without asking, such as the settings of the plugin |
| `close(file)` | The settings of a program that the user starts beside the harness, as JSON. No agent changes its folder, the files that it names, or the libraries beside those, also not with a yes |
| `hide(folder)` | A folder that searches and fenced scripts leave out when they work in one above it. For calls that name it, add a rule |
| `deny(rule)` | Calls that are refused, written as the user's own rules: `Bash(some-program *)` |
| `command_env(name, value)` | A variable for each command of an agent, in place of the user's own. MCP and language servers don't get it. A password in it is hidden from the model |
| `lock_away(folder)` | A folder that no tool of an agent reads, whatever the user allows, and that it changes only after asking, such as for a password |
| `shelf()` | A handle for tools that come and go while the session runs: `put` and `take`. The agent hears of each change by a notice, and loads the tool with ToolSearch. `Shelf::servers` and `Shelf::end_server` are for a program that shows its user the MCP servers that an agent added |
| `state()` | A JSON value that is saved with the session and there again when it goes on |
| `judge()` | The model that the user chose for judging whether something is done |
| `address()` | Where other sessions can write to this one |
| `section` | A part of the system prompt that is read again, for what an agent keeps between sessions |
| `skills` | A folder of skills with a heading and room of its own in the list, so that they push out none of the user's |
| `memory_kind` | A kind of memory with fields, and how it stands in the list at the start |
| `memories()` | The memories of a kind as they are now, to read |
| `events()` | A way to tell the program something, without the model's help. `tell` is for news, and `note` for what need not disturb the user |
| `agent_folder()`, `session()`, `utc_offset()` | The folder of the agent, the id of the session, and the user's time zone |

A plugin can also hear what the user answers, if the program puts it around its `Approver`. `Question::why` says why they were asked, and
`Question::heard_others` whether text by others was there before, which the call may come from. See [again.rs](../plugins/example/src/again.rs).
To offer them something, take `Registry::offers` and make the offer in a task of its own, so that no work waits for it. It gives `PutOff` if
something else had to ask first. An answer can also be `Answer::YesBy`: a model said yes in the user's place. That is not the user's word. `Choice::may_skip` is for one that nobody has to answer: Esc then closes it,
and does not stop the turn.

A tool can also call other tools while it runs, with `Job::caller`.

A plugin that records something, such as web requests, can let goals rest on it: implement `Evidence` (`misan_harness::evidence`), and the program
hands it to [the goals](goals.md) with `Goals::brings`.

A tool that most conversations never need should return true from `Tool::deferred`. The model then gets its schema only
through ToolSearch, which keeps requests small. But with most models, loading it costs the service's cache of the conversation
once, so leave a small tool in.

## What lasts between sessions

A plugin can let an agent keep something and give it back later. [motto](../plugins/example/src/motto.rs) and
[diary](../plugins/example/src/diary.rs) in the example show each part, and [plugins/growth](../plugins/growth) is built on them.

- **A section** is read when a session starts, and again each time the conversation is summed up. In between, the prompt stays the
  same to the byte, so the service's cache holds. It has a limit in characters, and the harness marks it as not the user's word.
  `for_all` gives it to sub-agents too. `in_place_of` leaves out a file of the agent's folder as long as the section holds
  something. If the plugin is gone, so is its section, and the file counts again from the next session or summary on.
- **Changing itself.** A tool that changes such a text reports it in `Plan::shapes_self`. The user is asked, unless the program
  set `Config::shapes_self`. Even then, text that is copied from the web, a connector, a sub-agent's reading or another session asks, and
  known keys are refused. Only 8 or more words in a row are recognised as copied, so show the user what
  changed, and whether there was text by others before it (`Job::heard_others`).
- **What the user said.** `Job::talk` gives the conversation: the user's words, the agent's answers and its calls, without what
  tools returned. `Talk::user_said` finds a quote and after what it came, so a model can't make one up. Why the user declined a call and
  what they answered to a question count too. `Store::talk` gives the same for a saved session. Those two are only saved
  as the user's words if the session had a plugin, since without one nothing asks for them.
- **Going over a saved session.** `Config::over` starts a session that is not saved and takes over from another one what the
  user said, what was refused, and which text came from others. Give it its task with `Agent::hears_first`, since `say`
  would count as the user's word, and few tools with `Config::tools`.
- **Memory.** All whole memories, the profile and the list share the 8,000 bytes that come through a summary. A whole one that does not
  fit is cut, and the model is told.

## Hooks

Implement `Hooks` and register it with `to.hooks(..)`. Every method can be left out.

| Method | When | Can |
|---|---|---|
| `user_message` | The user sent a message, and the model has not seen it | Add a note, or keep it back with `Then::EndTurn` |
| `before_run` | The guard and the user agreed, and the call is about to run | Save something first, or stop the call |
| `after_call` | A call is over, or was refused | `Then::Note` tells the model something, `Then::EndTurn` ends the turn |
| `turn_ending` | The agent answered and would stop | Send it back to work with a text |
| `carries` | The conversation is being summed up | Bring a text of up to 8,000 bytes through it |

- **Rule or hook?** A rule decides before the user is asked and must be quick. `before_run` comes after the yes and may take
  a while. To forbid something, use a rule, so that nobody is asked in vain.
- **Limits.** A hook gets 10 seconds, or what `time_limit` says. It is stopped where it awaits something, so put blocking work
  on a thread with `tokio::task::spawn_blocking`.
- **Failure.** If a hook panics or takes too long, the work goes on, and the model is told, or the record at the end of a
  turn. If `required` returns true, a call does not run when its `before_run` failed.
- **Calls that tools make.** `after_call` sees them only once the tool that made them is done, so `Then::EndTurn` can't stop
  a script midway.
- **Sending back.** `turn_ending` can do that 5 times between two messages, or as often as `most_rounds` says. The
  session's `max_steps` holds as well.
- **Summing up early.** `sums_up` can ask for a summary before a request goes out, though there is still room, such as when another model
  goes on. See [short.rs](../plugins/example/src/short.rs).
- **Agents.** Hooks hold for every agent of the session. Keep what belongs to one agent under its `Who::id`, since names can
  be used again.
- **State.** What has to outlive the program goes into `state()`. It is data, and never counts as an approval by the user. A value of an
  earlier version of the plugin can turn up there.
- A turn that a plugin ended returns `Ended::EndedBy` to the program, and waits for the user.

## Reviewers

A reviewer is no part of a plugin: the program sets it in `Config::reviewer`. To let several models judge a call, write one that asks them.
What it decides is in the record, under a number that stays the same for each try of a call, so a block that the user later took back can be
found. [second.rs](../plugins/example/src/second.rs) shows both. To compare a second reviewer without letting it decide, see
[plugins/outcomes](../plugins/outcomes).

## Text by others

`to.screen(|text| ..)` sees text before an agent does: web pages, searches, results of MCP servers and of plugins' tools that reach
outside, the output of commands that get something from another computer (such as curl, `gh`, `git pull` and `npm view`), kept output
files that hold such text, and what an MCP tool says about itself. If it returns a reason, the user is asked with that reason. Without a yes the text is held back, and
the model only hears that. The call itself has run by then. An MCP tool whose own description was held back is not in the session.

A tool that types into an open shell sets `Plan::typed`, with all that the shell remembers in the text of `Access::Shell`. A program that can show a hidden prompt implements `Approver::secret`; it must not record what is typed, and no model and no chat service may answer it.

`Access::Within` is for a tool that runs something in a fence. It needs no question in folders where files may be changed without one, so
it has to make sure that nothing else is reached, no key file either.

What a plugin's tool brings from outside (`Access::Web` or `Access::Outside`, and also `Access::Within`) is marked for the model as text that is not the user's.
An agent that wants to copy it into the memory has to ask, as with a web page.

Not covered: files of the project, notices with the output of a background task, programs that nobody knows to load something, and messages from other sessions.
[plugins/phrase-check](../plugins/phrase-check/src/lib.rs) is an example.

## Tools that call tools

`Job::caller` gives a tool a `Caller`, for example to run a script that makes many calls:

```rust,ignore
let Some(caller) = job.caller() else { return Output::error("This can't be called by another tool.") };
let found = caller.call("Grep", json!({"pattern": "TODO"})).await;
```

- Each call goes through the agent's own guard: the same rules, questions, hooks and record. A refusal comes back as an error.
- It can call what the agent itself has, but tools that are called this way can't call others.
- Files that are read this way don't count as read by the model, so it can't edit them before it has looked itself.
- Dropping the call stops it. The number of calls and the time they take are for the plugin to limit.
- Once the user sends a message for now, calls that have not started come back as an error that says so.

[plugins/scripts](../plugins/scripts/src/lib.rs) does this. `Job::holds_key` tells whether a text holds a key or password.

A tool that types into an open shell sets `Plan::typed`, with all that the shell remembers in the text of `Access::Shell`. A program that can show a hidden prompt implements
`Approver::secret`. It must not record what is typed, and no model and no chat service may answer it. Whoever stands between the agent and the user passes it on.

## Recorded web requests

[plugins/traffic](../plugins/traffic) keeps web requests in the database and deletes them after a set time. `Recording` is what a program needs:
it opens what is there, and `offer` adds it to the configuration of each session, also of workers. The harness tells of its own requests
through `Config::wire`. Commands get a proxy that belongs to their session, listens on this computer only and wants a password. It
checks the certificate of a server like any program would, before it passes anything on.

What it can't do:

- **It is no protection.** A program that ignores the proxy is not recorded, and nothing says so. Not recorded either are terminals, the browser,
  containers, MCP and language servers, what `discord-server` asks of Discord, and what `upkeep` asks on this computer.
- **Secrets are found by the names beside them.** One without a name is saved, as is one in a column of a table, in base64 under a
  harmless name, in lines such as `ENV TOKEN x` or `| password | x |`, and in some pages a password without a digit. Nor is one found
  whose name only stands in a label before its field, in a field of its own as in `name=password&value=x`, or in XML that is written as text in
  other XML. Sometimes more is hidden than needed.
- **Commands are not recorded if your own variables name a proxy.** They go on using that one, and you are told. A session with a gate for
  requests doesn't start then, since the gate would see nothing.
- **HTTP/1.1 only.** WebSockets pass without being read, and other upgrades, such as that of `docker attach`, fail. Servers that only know old
  kinds of TLS can't be reached while it records, and you are told.
- **A host passes unread** if a program doesn't trust the proxy's certificate and the host's own is good. Somebody on the way who shows the good one
  first can put another in its place later. Then only the check of the program itself counts, so `curl -k` is open to them.
- **One broken certificate** in a file of your own costs all in that file, and you are told.

It is off by default, keeps for 7 days if a program names no time, puts bodies over 64 KB into files, and reads at most 10 MB of one. `Limits` changes the
time and the sizes.

### Evidence

What one plugin keeps can be what a goal rests on: the trait `Evidence` in [evidence.rs](../crates/harness/src/evidence.rs). The recorded requests
have it. Something that is evidence stays after its time until it is let go, and its SHA-256 shows whether it is still the same. The program
brings both plugins together, and neither knows the other: `Goals::open(&db)?.brings(recording.evidence())`. An agent then names a request beside the
calls that show a fact, and once the goal is deleted, the request goes when its time is over. A request says which session it is from. Goals know what their
sessions had read by then, so a model elsewhere that judges gets only those whose folders it may see.

## Messages to other sessions

`Address::deliver` hands the text of a call to another session. The tool must report that text in `Plan::hands_over`, since
only then does the guard of the sender check it: what was declined or blocked there can't be passed on. The harness fills in the sender.
The message is content for whoever gets it, never the user's word. It also makes `Agent::notice` return there, so a program that
waits for that wakes the agent. Whether one agent may wake another, and how often two may answer each other without the user, is for
the plugin to ask and to limit.

## What holds for every plugin

- **A plugin can't allow a call.** It can only pass on the yes that the user gave in person to one exact command (`agreed`). Its tools are checked and asked about like any other. Its rules and hooks only refuse. This is the
  `extra` part of the spec, for which `extension_only_restricts` proves that an added rule never permits a new call.
- **Its tools must tell the truth.** The guard only knows what `Tool::plan` reports. Report every file, command and
  address, and take paths from `Job::paths`, not from the arguments. A plugin is trusted code: nothing stops one that
  reads a file it did not report.
- **Its words are not the user's.** Notes from hooks reach the model as notices, and never count as a yes.
- **Its rules are quick.** They run before every call, so they should not wait for anything.
- **Names are unique.** A session does not start if a plugin's tool has the name of another tool.
- **Errors stop the start.** If `register` fails, so does `session::start`, since a missing rule would go unnoticed.

## Tests

[misan-testkit](../crates/testkit) runs a plugin in a real session, with a scripted model and user and the real guard:

```rust,ignore
let kit = Kit::new(|| Arc::new(Example));
kit.file("a.txt", "one\n");
let run = kit.run([calls(&[("CountLines", json!({"file_path": "a.txt"}))])], []).await;
assert_eq!(run.results[0].text, "1");
```

**Every tool that acts on something needs this test.** It checks that the user is asked, that nothing in the project
changes after a no, that the no lasts, and that a deny rule holds:

```rust,ignore
kit.asks_and_respects_no("MyTool", json!({"target": "x"})).await;
```

It sees only the project folder. If the tool acts elsewhere, check that place too. See
[plugins/example/tests](../plugins/example/tests/example.rs).
