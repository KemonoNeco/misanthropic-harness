# Misanthropic Harness

A Rust library that lets any language model work with tools: files, commands, the web, MCP servers, sub-agents and
more. Before a tool runs, the call has to pass a rule check that is proven to follow [a formal spec](spec/tool_rules.rs).

- **Any model.** Claude through its own API, or any service with an OpenAI-style one, such as Ollama, llama.cpp, vLLM
  or LM Studio.
- **It asks instead of refusing.** The rules are there for accidents and prompt injection. What is risky goes to the
  user, with the exact call.
- **Tools that models know.** Names and arguments follow Claude Code's.
- **A base to build on.** New features are [plugins](docs/plugins.md): crates of their own that add tools,
  instructions and stricter rules, and can't loosen any.

It is a library without a program or window of its own, and still changing.

## Where things are

| Folder | What it holds |
|---|---|
| [crates/gate](crates/gate) | The rule check, proven with [Verus](https://github.com/verus-lang/verus) |
| [crates/harness](crates/harness) | The base harness: core loop, guard, tools, model connections, record |
| [crates/testkit](crates/testkit) | Runs a plugin in a real session with a scripted model and user, for tests |
| [plugins](plugins) | Features built on the base, one crate each. [plugins/example](plugins/example) is there to copy |
| [spec](spec) | The [rules](spec/tool_rules.rs), [what they cover](spec/COVERAGE.md), and [what is to be built next](spec/NEXT_PHASE.md) |
| [docs](docs) | [How it fits together](docs/architecture.md), and [how to write a plugin](docs/plugins.md) |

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

Features of the `misan-harness` crate, both off by default:

- `claude`: Claude through its own API
- `computer`: the real screen, mouse and keyboard, on Windows

## Building and testing

`tests/connections.rs` needs the `claude` feature, so tests run with it:

```bash
cargo test --workspace --features claude
```

One of the tests, `tests/layers.rs`, fails if the base ever depends on a plugin. There is no CI, so run the tests before
merging, and the proof below after a change to `crates/gate` or `spec/tool_rules.rs`.

The harness is developed on Windows. On Linux it builds and most tests pass, but 13 tests in `guard.rs` and `tools.rs`
fail there: most need PowerShell or Windows paths.

The proof of the rule check needs Verus:

```bash
cargo verus verify -p misan-gate
```
