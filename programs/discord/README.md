# A Discord bot

Mention it in one of its channels, and it answers in a thread. Everyone can talk to it there without mentioning it again. Each thread is
a conversation of its own, which goes on after a restart.

## Who is trusted

Only the owner, known by their Discord user id.

| | Owner | Everyone else |
|---|---|---|
| Talk, reactions, stickers, media | yes | yes |
| Their words count as | the user's | text by others, like a web page: it approves nothing |
| Answer the questions of the guard, with buttons | yes | no |
| `!stop` ends the work in a thread | yes | no |
| Limit | none | 20 messages an hour each, 500 a day together |

This decides what counts as a yes, not what the model believes: someone may still talk it into saying something silly. That is why it has
no tool that runs commands or changes files, whoever asks, and why nothing private belongs in a folder that it can read. Messages of other bots and of webhooks are ignored.
One message can make it ask you at most three times.

## Set it up

1. In the [developer portal](https://discord.com/developers/applications), make an application. Under **Bot**, copy the token and turn on
   **Message Content Intent**.
2. Under **OAuth2**, make a link with the scope `bot` and these permissions: View Channels, Send Messages, Create Public Threads, Send
   Messages in Threads, Read Message History, Add Reactions, Attach Files, Embed Links. Open it to add the bot to your server.
3. In Discord, turn on **Settings > Advanced > Developer Mode**. A right click then copies your user id and the id of the channel.
4. Put the token into the variable `DISCORD_TOKEN`, and start the bot:

```bash
cargo run --release -p misan-discord -- --owner YOUR_ID --channel CHANNEL_ID --model your-model
```

For Claude, build with `--features claude`, pass `--claude`, and set `ANTHROPIC_API_KEY`. `--help` lists all options, among them:

| Option | What for |
|---|---|
| `--media DIR` | Pictures, GIFs, videos and other files that the bot can post, up to 10 MB each |
| `--about FILE` | Your instructions, such as what the channel is for and how the bot should talk |
| `--project DIR` | A folder that it can read. **Everyone in the channel can have it read out.** Files that are known to hold keys are refused, and so is `.git` |
| `--web` | Lets it load web pages. You are asked each time, in the thread |

With another `--owner`, `--project` or `--about`, the bot goes on in its old threads, but without what was said there before. In threads
of a channel that you no longer list, it does not answer.

## Media

- It reacts with usual emojis and those of the server, and posts stickers of the server and files from `--media`.
- It sees pictures, stickers and GIFs if the model can. Of a GIF it sees one frame, and of a video the still that Discord makes. It hears no sound,
  and some animated stickers (Lottie) can't be shown.
- A GIF from Discord's own list is a link. The bot sees it only if Discord had a preview ready when the message came.
