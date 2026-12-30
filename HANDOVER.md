# Handover

For the session that goes on with this branch. Material, not instructions; the code counts. Paths below /tmp or /home/user/fix are on another computer. **Remove this file before the pull request.**

## Texts for the documents

# Text for the docs (issues 156 to 160, 184 to 187)

docs/plugins.md, in the table of what a `Registry` has:

| `asks_more` | Like `asks`, for a question whose yes can hold beyond the one call. `Asked::lasts` says so, and then only the user can give it, no model |
| `offers()` | A way to offer the user something, such as a rule. It takes turns with the questions of the session and goes away for any other |

docs/plugins.md, in place of "It can put a question of its own to them with `Approver::choose`.":

To offer them something, take `Registry::offers` and make the offer in a task of its own, so that no work waits for it. It gives `PutOff` if
something else had to ask first. An answer can also be `Answer::YesBy`: a model said yes in the user's place. That is not the user's word.

docs/architecture.md, about auto mode:

A judge answers for the user only what holds for one call. Which service may see a folder and what a changed MCP server says about its tool go
to the user. The judge sees the scripts that a command would run and the calls that the user declined. Its yes stands in the record with the
name of its model. If the files don't fit into one request, a reviewer gets several, and each has to allow the call.


# Text for the documents, from branch next-issues-b

## Clearance (issues 177, 178, 184)
- The name of a folder or file in a command counts whole, also if it has spaces in it. So a cleared folder `Tax` says nothing
  about `Tax 2025`.
- Before you were asked, nothing on another computer is opened to find out where a name leads. That holds for a link too, and on
  Windows for a share (`\\server\share`, `//server/share`).
- A request that the clearance held back leaves the conversation as it was. It is no longer taken for one that was too long.

## Models that Ollama passes on (issue 166)
- A model whose name ends in `:cloud` or `-cloud` runs on ollama.com, although your own Ollama answers. It counts as a service
  everywhere: for the clearance, the budget, the limits for a day, reviews, and in `cloud.json`, with or without the switch for local
  models. For the clearance its name is `ollama.com`.
- A name of your own for such a model hides that. If Ollama says that the model runs elsewhere, the request is refused, and the
  message says which kind of name to use instead.
- An Ollama on another computer of yours is named by that computer, also for a cloud model.

## Servers on this computer (issue 161)
- An MCP server on this computer is asked directly, never through the proxy of the environment. A model already was.

## Replies and keys (issues 164, 184)
- A reply that ended for a reason that the harness does not know counts as cut off, and no call in it runs.
- Spaces and line breaks around a key are ignored. A line break inside one gives a clear error.

## Long conversations (issue 175)
- If a service finds the conversation too long, what takes its place is sized by what was rejected, not by 256,000 tokens. If that is
  too long as well, smaller ones are tried, down to about 1,500 bytes. One takes the place of the last only once it was accepted.
  If the user's own last message is what is too long, nothing changes, and it can be taken back.

## Long tasks (issues 165, 170, 184)
- Only a message of the owner lets the agent change a long task. In a conversation with others, a change during someone else's turn
  is refused.
- A next step that was written in such a conversation is marked as one that others may have had a say in.
- When you stop a task, its round ends before the next request or call. What it had not told you yet goes into the log.
- A clock that was once ahead no longer holds rounds up.

## The assistant (issues 167, 171)
- A round that may read web pages reads nothing in the folder where the bot keeps its data.
- What the bot does by itself uses the key for your local model server too.
