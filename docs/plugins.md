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
| `screen` | A look at text by others, such as web pages and results of MCP servers. The user decides whether the agent gets a text that it has something against |
| `hooks` | Work before a call runs, after it, and when a turn ends |
| `instructions` | Text at the end of the system prompt |
| `notices()` | A way to tell the main agent something later |
| `jobs()` | Background tasks that stop with the session |
| `settings()` | The session's settings, to read |
| `guard(path)` | A file or folder that no agent changes without asking, such as the settings of the plugin |
| `state()` | A JSON value that is saved with the session and there again when it goes on |
| `judge()` | The model that the user chose for judging whether something is done |
| `address()` | Where other sessions can write to this one |

A tool can also call other tools while it runs, with `Job::caller`.

A tool that most conversations never need should return true from `Tool::deferred`. The model then gets its schema only
through ToolSearch, which keeps requests small. But with most models, loading it costs the service's cache of the conversation
once, so leave a small tool in.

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
- **Agents.** Hooks hold for every agent of the session. Keep what belongs to one agent under its `Who::id`, since names can
  be used again.
- **State.** What has to outlive the program goes into `state()`. It is data, and never counts as an approval by the user. A value of an
  earlier version of the plugin can turn up there.
- A turn that a plugin ended returns `Ended::EndedBy` to the program, and waits for the user.

## Text by others

`to.screen(|text| ..)` sees text before an agent does: web pages, searches, results of MCP servers and of plugins' tools that reach
outside, the output of commands that get something from another computer (such as curl, `gh`, `git pull` and `npm view`), kept output
files that hold such text, and what an MCP tool says about itself. If it returns a reason, the user is asked with that reason. Without a yes the text is held back, and
the model only hears that. The call itself has run by then. An MCP tool whose own description was held back is not in the session.

What a plugin's tool brings from outside (`Access::Web` or `Access::Outside`) is marked for the model as text that is not the user's.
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

## Messages to other sessions

`Address::deliver` hands the text of a call to another session. The tool must report that text in `Plan::hands_over`, since
only then does the guard of the sender check it: what was declined or blocked there can't be passed on. The harness fills in the sender.
The message is content for whoever gets it, never the user's word. It also makes `Agent::notice` return there, so a program that
waits for that wakes the agent. Whether one agent may wake another, and how often two may answer each other without the user, is for
the plugin to ask and to limit.

## What holds for every plugin

- **It can't allow anything.** Its tools are checked and asked about like any other. Its rules and hooks only refuse. This is the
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
