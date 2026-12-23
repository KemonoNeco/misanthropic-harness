# Writing a script for Workflow

A script is JavaScript that leads several agents. Use one only when the user asked for it. Each agent starts fresh: it
knows nothing but its prompt, so put everything it needs there, with full file paths.

The script starts with `meta`, which holds plain values only, nothing computed. The code after it may use `await` and
`return` at the top level. What it returns comes back to you in a notice.

```js
export const meta = {
  name: 'review-files',
  description: 'Reviews files and checks what was found',
}
phase('Review')
const FOUND = {
  type: 'object',
  properties: { problems: { type: 'array', items: { type: 'string' } } },
  required: ['problems'],
}
const results = await pipeline(
  args.files,
  file => agent(`Review ${file} for bugs. Do not change it.`, { label: `review ${file}`, schema: FOUND }),
  (found, file) => found && agent(`Check in ${file} which of these are real bugs:\n${found.problems.join('\n')}`),
)
log(`${results.filter(Boolean).length} of ${results.length} files done`)
return results
```

Call it with `script` as above and `args` such as `{"files": ["src/a.rs", "src/b.rs"]}`, or put the script in a file and
give its path as `scriptPath`.

## Functions

- `await agent(prompt, {label, schema, agentType})` runs an agent and gives its report as text. It throws if the agent fails or,
  without `schema`, ends without a report.
  `label` is a short name. With `schema`, a JSON Schema of an object, it gives the object, or null if the agent gave
  none that has the required properties. `agentType` is a role, as in the tool Agent.
- `await parallel([() => agent('...'), () => agent('...')])` runs functions at the same time and gives their results in
  order. Pass functions, not promises. One that throws gives null.
- `await pipeline(items, stage1, stage2, ...)` takes each item through all stages, without waiting for the other items.
  A stage gets `(previous, item, index)`; for the first, `previous` is the item. If a stage throws, the item gives null.
- `phase(title)` and `log(text)` add a line to the log that you get with the result.
- `args` is the value from the call, or undefined.

Results can be null, so use `.filter(Boolean)` before you work with them.

## Which to use

Take `pipeline` when each item goes through several steps. Take `parallel` when the next step needs all results at once.

Agents share the project folder. Don't let two of them change the same file at the same time.

## Limits

- At most 8 agents work at once, and 200 in all. More wait their turn; the 201st throws.
- A prompt of `agent` may have 200,000 bytes, a label 1,000 and a schema 20,000. Let agents read long texts from files.
- There are no files, network, timers, modules, `Proxy`, `eval` or `Function`. Let an agent do such work.
- Array functions take real arrays of at most 10,000,000 places. Built-ins that would run too long throw.
- `Date.now()`, `new Date()` without arguments and `Math.random()` throw. Pass such values in `args`.
- A script that computes for more than 3 seconds without waiting for an agent, or that needs more than 64 MB, ends
  with an error.
- Results over 50,000 bytes are cut, log lines over 500 and errors over 2,000, also in the log line about a function
  that failed. After 10,000 bytes the log takes no more lines. Return what matters, or let an agent write the rest to a file.
- When the script ends, agents that still work are stopped, so `await` them all.

TaskStop with the task number stops the script and its agents.
