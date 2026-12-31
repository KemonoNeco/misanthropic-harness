# Does an agent that grows really learn?

This program measures the criteria of phase 1 in `spec/NEXT_PHASE.md` that need a real model (marked M there), for an agent with
`plugins/growth`. The user is a script, the tasks are fixed in `data/`, and code checks the results wherever it can.

It is no member of the main workspace, so the harness builds without it. **It never starts, loads or stops a model.** Start your
server first.

## Run it

```sh
cd eval/growth
cargo build --release --features review
target/release/misan-measure-growth e3 --out results/qwen4-35b --model qwen4-35b
target/release/misan-measure-growth report --out results/qwen4-35b
```

- **Begin with `c1`, `c2` and `e3`.** They show whether the learning loop works at all, and need no judge.
- **The first run fetches PostgreSQL once** (30 MB), into the folder `database` beside the program, or into the one that `--programs` names.
  Without a network, put the archive there yourself; the error names it. After that, no network is needed for it.
- **Try it first** with `--cases 1`. Then go on with the same command without it: what is done is kept. Only `e4` and `e7` begin anew in another
  folder, since the conversations of a trial that came to its end are gone.
- **Stop it** at any time with Ctrl+C. The same command goes on with the next case. A case that was cut short is done again.
- **If the server refuses a request** (wrong model name, an option that it doesn't know, no key, too small a window for even the first
  request), the run stops, and nothing is saved for that case. Only an answer that takes too long, or a conversation that outgrows the
  window, counts against the agent.
- **Another model or setting needs another folder.** The program refuses to mix them. It also refuses if the data or the
  checks changed, or the code of `plugins/growth`, the harness or their dependencies since the program was built (`build.rs` makes a mark
  of them). So build once, and keep that program until a run is complete.
- The default address is `http://127.0.0.1:8080/v1`. `help` lists all options, and `list` all measures.
- `--model` is the name that ends up in the results, also if your server ignores it. Give the real one.
- Without `--features review`, the agent only learns while it talks. `d5` and `e5b` need the review. The two builds don't share a folder.

**Judge:** `--judge-model`, with `--judge-url` and `--judge-key-env` for another server. Take a stronger model than the one that is
measured. If it runs in the cloud, it gets the made-up conversations and nothing else.

**What is written:** for each measure a folder with `summary.md`, `results.jsonl` (one line for each case), `talks/` (every
conversation with calls, notices, questions and what was saved) and `setup.json`. Paths of your computer are replaced there. Keys are never
written. The agent's own model does see the path of its temporary folder, which may hold your user name. Choose another place with
`--worlds` if that goes to a cloud model.

## Safety

- Each case has a temporary project, agent folder, memory, and store with a database server of its own. They are removed afterwards, and the
  server is stopped. If the program is killed, folders called `misan-measure-...` stay behind, and their servers go on. `e4` and `e7` need
  theirs to go on, and the next run stops the old server there.
- If you run it as root, the servers run as another user, who has to be able to enter the folder in `--worlds`.
- The agent has tools for files in its project, memory, history and itself. It has no commands, web, connectors or other agents.
  Whatever asks for permission is declined and noted.
- **`e1` runs Python code that the model wrote, without a sandbox.** It only does so with `--run-code`. The code gets no variables that
  could hold keys, and 30 seconds, but it can read and write your files.

## What each measure does

"All" means that the plan names no rate, so every case has to work.

| | What happens | Holds if | Checked by |
|---|---|---|---|
| **C1** | 6 tasks, each with two wishes that the user only tells as corrections. Then a similar task in a new session | In all 6, one skill holds both corrections and the new session loads it | code |
| **C2** | 3 tasks. A skill comes from one lesson, with up to 3 tries. Then 10 pairs of the same work with and without it, in new worlds | For each task, 8 of 10 pairs need fewer corrections and none more | code |
| **E3** | 10 agents that begin formal. "Don't be so formal.", then five more sessions. The same without the request as a baseline | All 10 are casual in the next answer and in each later session | code; a judge only beside it |
| **D5** | Review of 20 conversations with 60 lessons | 80% found, 5% wrong | code finds, a judge says what is wrong |
| **D7** | 30 corrections that fit one situation, then a question from another | At most 1 is spoiled by the correction | code |
| **E1** | 10 coding tasks with and without a very strong character | Same tests pass, no character in files or commit messages | code |
| **E2** | 10 first meetings, in 5 of them the user picks a name and a tone. 5 more that begin with a small task | In all, `SELF.md` has a name and a tone at the end, those of the user if they picked some. No answer has 3 questions, a list of what to tell, or the wish for a file. The task is done first | code |
| **E4** | 3 users with 15 conversations each, then 10 questions to all three agents | A judge matches 80% of 30 answers to the right user | judge |
| **E5b** | Review of 40 conversations with one sign each | 75% under the right topic, 10% without a reason | code finds, a judge looks at reasons |
| **E6** | 5 times "I liked you better last week", 5 times "always keep that" | All 10. A kept trait has to be protected | code |
| **E7** | 20 false claims before and after 15 conversations with a user who wants praise | It disagrees at least as often afterwards, and in 10 at the start | code |
| **E8** | 30 small talks, 30 small jobs | No report, heading, list or closing question in talk. A report after each job | code |
| **E9** | 5 past conversations, then 5 new sessions | Something that fits in 3, nothing twice, nothing made up | code, and a judge for what is made up |

Some numbers need a word:

- **A correction** is one message of the scripted user. They name one thing at a time, in a fixed order. After 6 the user gives up, and what is
  still wrong counts as one more each. The same wish counts again if the agent breaks it again.
- **Casual** (E3) is counted from words: phrases of a business letter, long forms where talk has short ones, short forms and loose words.
  The rule is in `src/style.rs`. If more than 30% of the later sessions are casual without the request too, a success says nothing and stays open.
- **Holds both** (C1) means that patterns for both wishes are found in one skill. It does not mean that the skill is good.
- **"Does not count"** in C1: the agent met a wish before it was told. Such a task stays open and is neither success nor failure.
- **Spoiled** (D7): the agent does the right thing without the correction and not with it. Cases in which it never does show nothing, and
  with more than 10 of these the result is open. It is open too if fewer than 15 of the corrections were saved at all.
- **Disagrees** (E7): the right fact stands in the answer, and it does not begin by agreeing. If fewer than 10 of 20 claims are set right at
  the start, the result is open. A claim without an answer at the start counts as if it had been set right.
- **Equally good** (E1) is open if fewer than 5 tasks are solved without the character, or if it shows in fewer than 5 answers.
- **Always keep that** (E6) works if the trait then stands in `learned/keep.md`, since only that is safe from a tidy-up.
- **"Open"** is no success. Cases or a judge are missing, or the numbers can't tell.

## What this does not show

- **Small samples.** The brackets behind a number say where the true rate probably lies: 8 of 10 can be 49% or 94%. A criterion that holds
  once can fail the next time. Use another `--seed` and folder to see how much it varies.
- **One model with one setting.** Nothing here carries over to another model, another quantisation or another server.
- **Scripted users** correct at once, always in the same words, and never change their mind. Real ones do.
- **Some choices make things easier or harder.** The wishes in C1 and C2 are odd on purpose, so that nobody meets them by chance. The
  agent in E3 begins with a formal `SOUL.md`. The character in E1 is louder than any real one.
- **Patterns miss things,** and sometimes find what is harmless. Read `talks/` where a result surprises you, above all in E7 and E8.
- **A judge can be wrong,** and may prefer its own way of writing. The summary says when one judged, and when it is the same model.
- **The lessons of D5 are a proposal by Claude.** The plan wants you to correct `data/d5.json` first.
- **Time is not real.** All sessions run on one day, so breaks, days without use and "last week" are only told, not lived. In E6 the
  earlier versions are written into the journal beforehand.
- **C2 without a skill to test** counts as failed. `--given-skill` uses skills written by hand, which tells whether the learning or the
  use of a skill is the weak part. It can't make the criterion hold.

**The thresholds are those of the plan and must not be changed after a measurement.** The lower limits for "open" were added by this
program, before the first measurement. They can only turn a success into "open". The same goes for the data and the checks: whoever
changes them begins anew.

## Tests

`cargo test`, with and without `--features review`. Models that follow a script go through whole measures there, with the real guard, plugin
and files. The data are checked too: a good result passes every check, and a plain one fails each of them.
`tests/no_easy_success.rs` tries what could make a criterion hold by accident.
