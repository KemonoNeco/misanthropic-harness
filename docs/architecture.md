# How it fits together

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
| `agent` | The core loop, and summing up long conversations |
| `guard`, `effects`, `secrets` | Decide about calls, and find out what commands do |
| `settings` | The user's allow, ask and deny rules, and paths |
| `model` | Connections to services, and the message format they translate |
| `tools` | The tools, one file or folder each |
| `plugin` | The seam for everything else |
| `record` | A local log for measuring |

## Base or plugin?

A feature is a **plugin** if a session makes sense without it. It belongs in the **base** if it changes how the loop,
the guard or the record work for everyone.

If a plugin needs something the seam doesn't offer, extend `plugin.rs` by the smallest general piece. Don't name the
plugin in the base.
