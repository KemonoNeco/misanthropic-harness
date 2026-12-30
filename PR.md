<!-- Draft of the text for the pull request. This file goes away before it is opened. -->

Step 5 of the plan: scripts and self-made tools (N14, N57), MCP servers that come while an agent works (N58), a browser (N59), a terminal (N60), and goals in Claude Code and Codex (N61). It stands on step 4.

**What you can do now**
- Agents can write tools for themselves. Each needs your yes to its exact text, and one changed byte asks again. `/tools` shows them, keeps a yes for later sessions, takes it back, or removes one.
- Agents can propose MCP servers. You see the exact program or address first. `/mcp` shows, keeps and removes them.
- `--browser on` gives the agent a browser with a profile of its own.
- Agents can open terminals for programs that ask questions. Only you type passwords, and nothing shows them.
- `misan-bridge` shows your goals to Claude Code and Codex. It can change nothing until you allow it.
- What you agree to in a session also holds for the workers of the goals that you begin there, until each ends. In a container, what a worker's own tools run, runs in there.

**New without a question.** Three looks at the page that is open in the harness's own browser: its text, its messages and the list of tabs. They write no file, and what they give counts as text by others.

**Defaults that nobody has confirmed yet**
- Those three looks.
- A server that names something in the project, or that loads its program without a fixed version, is not passed on to a goal's workers.
- "Blocked", "out of budget" and "needs you" also end a yes that covers a goal's workers.
- In the assistant, agents of goals have no self-made tools while something was learned in a folder that their model's service may not see.

**What doesn't work, or is open**
- On Windows nobody can type a password without a window.
- Two conversations can't use the browser at the same time.
- Pi isn't built. The plan has it for later.

| | Result on Linux |
|---|---|
| 5.1 A self-made tool gains no rights | passed |
| 5.2 Work goes on while a tool is made | passed |
| 5.3 A server only after a yes | passed |
| 5.4 The browser on your computer | **skipped**, see below |
| 5.5 A program with questions runs to its end | passed |
| 5.6 Goals in Claude Code and Codex | the automated tests passed; with the real programs **skipped** |

RUNS: none yet on the merged state. At e2b3f7a the tests of `misan-bridge` don't compile, so the whole run stopped before any test.

Skipped: Windows, macOS and a real model.

**To try 5.4 on Windows** (it needs Node.js and Chrome):
1. Close Chrome. In PowerShell, note when your own profile was last changed:
   `(Get-Item "$env:LOCALAPPDATA\Google\Chrome\User Data\Default\Preferences").LastWriteTime`
2. `cargo run -p misan -- --model YOUR-MODEL --browser on`, with `--url` if your model server is not the usual one.
3. Type: `Open https://example.com in the browser and tell me the title of the page.` Say yes to the question. A new Chrome window opens in which you are signed in nowhere, and the answer should be "Example Domain".
4. `/quit`, then the command of step 1 again: the time should be the same. The harness's own profile lies in `%USERPROFILE%\.misan\browser\profile`.

The documents and `spec/COVERAGE.md` are part of this.

🤖 Generated with [Claude Code](https://claude.com/claude-code)

https://claude.ai/code/session_01JtGcURN9SXeKsQjzQ6jsQc
