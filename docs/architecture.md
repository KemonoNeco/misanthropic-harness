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

The base is `crates/gate` and `crates/harness`: what a session needs whatever it is used for. It never depends on a plugin,
which `crates/harness/tests/layers.rs` checks.

| Module | What it does |
|---|---|
| `session` | Puts a session together from a `Config` |
| `agent` | The core loop |
| `steer` | Reaching an agent while it works, from the user or another session |
| `compact`, `facts` | Summing up long conversations, and the exact details that must outlive that |
| `retry` | Asking again when a reply breaks off |
| `store` | Saved sessions, in one SQLite database |
| `layers` | The system prompt, from the files of an agent and of the project |
| `review` | A ready reviewer that is a model |
| `loops` | Notices an agent that goes in circles |
| `env` | Keeps keys away from commands, and out of what is shown and saved |
| `guard`, `effects`, `secrets` | Decide about calls, and find out what commands do |
| `settings` | The user's allow, ask and deny rules, and paths |
| `model` | Connections to services, and the message format they translate |
| `tools` | The tools, one file or folder each |
| `plugin` | The interface for what is built on the base |
| `record` | A local log for measuring |

## The window

`crates/tui` stands beside your program in the picture above, not inside the base. It uses only what every program can use: it is
the `Approver`, it hears `Options::events`, a small plugin tells it about messages and calls, and it reaches the agent
through `Steer`. The agent runs in a task of its own, so the window never waits for it.

How sessions and models are made is the program's matter, so the commands that need another one ask it through the `Program` trait.
A new session starts beside the old one, which ends only once the new one is there. If that fails, the old one goes on.

Two things protect the user's yes. A question takes no keys until none was pressed for half a second, since it can come up in the
middle of typing. And a call that doesn't fit on the screen can only be allowed once all of it was shown.

## What is saved, and what counts after a restart

Each message, the start and the end of each call, and each summary is written before the next step begins. Beside them lies what the
session knows: refusals, addresses that content named, the task list, the system prompt and the state of plugins. A sub-agent
saves what it adds to this as it happens, like the main agent. When a session goes on, **what restricts is still known, and what
permits is not**: approvals are gone, and files have to be read again. A call that had begun gets a result that says it was
interrupted, and is not run again.

## Base or plugin?

A feature is a **plugin** if a session makes sense without it. It belongs in the **base** if it changes how the loop,
the guard or the record work for everyone.

If a plugin needs something the seam doesn't offer, extend `plugin.rs` by the smallest general piece. Don't name the
plugin in the base.
