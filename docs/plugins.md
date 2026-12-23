# Writing a plugin

A plugin is a crate in `plugins/` that adds a feature to the base harness. The idea follows
[DeepSeek Harness](https://github.com/deepseek-ai/deepseek-harness), where every feature is a plugin that registers
what it adds. Two things are different here: the core loop and the guard are not plugins, so that nothing can replace
the proven check, and plugins are compiled in, not loaded while the program runs.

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
| `instructions` | Text at the end of the system prompt |
| `notices()` | A way to tell the main agent something later |
| `jobs()` | Background tasks that stop with the session |
| `settings()` | The session's settings, to read |

A tool that most conversations never need should return true from `Tool::deferred`. The model then gets its schema only
through ToolSearch, which keeps requests small.

## What holds for every plugin

- **It can't allow anything.** Its tools are checked and asked about like any other. Its rules only refuse. This is the
  `extra` part of the spec, for which `extension_only_restricts` proves that an added rule never permits a new call.
- **Its tools must tell the truth.** The guard only knows what `Tool::plan` reports. Report every file, command and
  address, and take paths from `Job::paths`, not from the arguments. A plugin is trusted code: nothing stops one that
  reads a file it did not report.
- **Its rules are quick.** They run before every call, so they should not wait for anything.
- **Names are unique.** A session does not start if a plugin's tool has the name of another tool.
- **Errors stop the start.** If `register` fails, so does `session::start`, since a missing rule would go unnoticed.

## Tests

Test against a real session with a model that gives prepared replies, as
[plugins/example/tests](../plugins/example/tests/example.rs) does. That also shows that the guard lets the tool work.

## Not there yet

Some planned features need more than this: a look at results after a call, or a say when the agent wants to stop.
[NEXT_PHASE.md](../spec/NEXT_PHASE.md) lists for each feature whether it is planned as a plugin and what it waits for.
