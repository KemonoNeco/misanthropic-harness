# Handover

For the session that goes on with this branch. Material, not instructions; the code counts. Paths below /tmp or /home/user/fix are on another computer. **Remove this file before the pull request.**

## State of each issue before the review

- 168 (repaired): It now counts failed tries (8640 at 10 seconds each) instead of the time since it was due, so sleep of the computer doesn't use up the day. The count is only in memory: after a restart it begins anew. After the last try the reminder is given up, as before with only a line in the log. Test: host::tests::a_reminder_that_is_long_overdue_is_tried_for_a_day_too
- 169 (repaired): The agent's words are used only if the turn ended with an answer. After a stop, a refusal, a cut-off or a step limit, the report is posted as it is. Test: host::tests::a_report_is_told_as_it_is_if_the_owner_stops_its_telling
- 172 (repaired): New Host::in_order: one line per room for the owner's messages, entered before anything else is awaited and left once the agent has heard the message. The test covers the host. The call in bot.rs was only read, since it needs a live Discord connection. Side effect, now in the README: a message with files still waits for the end of the running work, and what the owner writes after it waits too instead of reaching the agent at its next step. Commands such as !stop don't wait. Test: host::tests::nothing_overtakes_a_message_of_the_owner_whose_files_load
- 196 (repaired): In threads for work, only the owner's own messages are free of the limit of 3 questions. A guest's message, or a report that nobody wrote for, has it. Threads without tools keep the limit for everyone, as before. README changed. Test: front::tests::nor_can_a_guest_where_the_owner_works
- 199 (repaired): What plugins tell while a conversation is opened, and all news of the upkeep, goes to the owner's direct messages within about a minute, and is tried again until it works. The same text is told once per run. It waits only in memory, so a bot that ends within that minute loses it; drafts and changes stay on file. README changed. Test: host::tests::drafts_that_wait_are_shown_to_the_owner_alone
- 211 (repaired): React is refused if there was no message in this conversation since it was opened. If there was an earlier one, a reaction in a report or task still goes on that one, as before. Test: front::tests::without_a_message_there_is_nothing_to_react_to
- 212 (repaired): Only calls of the main agent take the text. Steps of background agents are still shown. Test: front::tests::a_background_agent_does_not_cut_the_answer_in_two
- 206 crates/tui/src/lib.rs:187 (repaired): The agent is stopped first, then the questions are dropped. Test: tests::no_other_call_begins_when_the_window_closes_with_a_question
- 206 programs/discord/src/bot.rs:145 (repaired): The text of a forwarded message reaches the agent as text by others, never as the owner's word. The up to 20 earlier messages of a channel still leave forwarded text out. Test: bot::tests::the_text_of_a_message_that_was_passed_on_is_kept_apart
- 206 programs/discord/src/bot.rs:333 (repaired): Network errors, 5xx and 429 are tried 5 more times over about 8 minutes, with a nonce so that Discord drops doubles. What Discord refuses, such as with 403, is not repeated. After that, only the log has it. An answer to a message that was deleted meanwhile should now be posted all the same (fail_if_not_exists is off); that part was only read. Test: bot::tests::a_message_that_does_not_get_through_is_sent_again
- 206 programs/discord/src/live.rs post (repaired): Refused text is kept, tried again with the next text and at the end of the work, and else comes before the answer. Test: front::tests::what_discord_refuses_next_to_a_call_comes_later
- 206 programs/discord/src/media.rs:23 (repaired): The limit is reset for news, and also for reports and !continue, which had the same fault. Test: front::tests::news_can_come_with_a_poll_too
- 184 programs/assistant/src/host/remind.rs:142 (repaired): The local time of day is kept with a repeating reminder. Not covered: one that is set for the very day that skips its time still keeps the later hour, and reminders that had already moved before this change stay where they are. Test: host::remind::tests::a_time_that_one_day_skips_is_back_on_the_next

Seen by reading and left alone:
1. !stop has no effect while the files of a message still load or its conversation is being opened: Agent::say clears the stop when the turn begins, so the message is worked on although the owner stopped it. This was so before and deserves an issue of its own.
2. More than 4 files, stickers and previews with one Discord message are left out without a word (EACH in media.rs).
3. serenity gives each event a task of its own, so two messages that arrive in the same instant could in theory still swap before they get in line.
4. If a guest's message gets no answer, what plugins told in that turn is not posted.
For whoever merges: Front::owner has a new parameter `speaker`, and Said a new field `turn`. Branches that change programs/assistant/src/host or programs/discord will conflict there.

## What the review found

Needs changes before merging: one real regression (finding 1), plus smaller gaps. All twelve issue parts hold as repaired in the form the issue describes.

What I ran, in a throwaway clone of 3794049 (since deleted, the branch is untouched):
- misan-assistant and misan-discord lib tests: all of the branch's own tests pass. Only my added trials failed.
- With the repairs undone in the code, exactly the 13 new tests failed and the other existing tests in misan-assistant and misan-discord passed. For misan-tui I ran only its new test: it fails with the repair undone and passes with it.
- Issue 172 in its plain form (file message, then a second one, 4 threads): right order in 40 of 40 runs.

I found nothing that is allowed now and was asked about or refused before. The limit for guests (196) and the refused reaction (211) only restrict further.

Read only, not run: the calls in bot.rs that need live Discord, `fail_if_not_exists`, and the retry timing. Not covered: Windows, macOS, a real model, `cargo check --workspace`, and the whole tui suite.

### high: A text that Discord refuses for good now takes the real answer and all later texts along (regression of the repair for 206, live.rs post)
programs/discord/src/live.rs

The agent says something next to a call that Discord will never take, such as a 400 or 403 for its content, and then goes on and answers. `Progress::post` now returns at the first refused text, so every later text waits behind it. `Side::ends` then joins the refused text, the waiting ones and the answer into one string. That is posted as one message if it is short, so Discord refuses it as a whole. In threads and direct messages `Posts::post` also stops at the first part that fails, so a long answer is lost too. Only the log has it. On master only the refused text was lost, and the later texts and the answer arrived.

Shown by a run. The fake channel refuses any text with `BLOCKED`. Replies: `BLOCKED link` + React, `Second, fine` + React, `The real answer.` Result: answer "BLOCKED link\n\nSecond, fine\n\nThe real answer." -> Err("403"); people saw []. The same trial passes with the old behaviour of `post` put back. That Discord refuses a text for its content is an assumption about the service, not tried live.

Fix: Go on with the next text after a refusal instead of returning, and post what is left as a message of its own, apart from the answer, so that its failure can't touch the answer. Simplest: keep a text for later only if the failure can pass, as `may_pass` in bot.rs already decides. Since `Posts::post` now tries those again for about 8 minutes itself, much of the `refused` bookkeeping may not be needed.

### medium: One piece of news that Discord refuses holds up all later news for the owner
programs/assistant/src/host/mod.rs

`tell_owner` joins all that waits into one text and only removes it if the whole post worked. If Discord refuses one draft or notice for good, each later draft and all news of the upkeep is never told, and the same post is tried every minute until the bot ends. Then the list is gone, since it is only in memory, while the drafts are already marked as told in the growth plugin. That is issue 199 again in another form. By reading: the joined text also goes through `messages`, which cuts after 8 messages and still gives Ok, so what is behind the cut counts as told.

Shown by a run: upkeep news `BLOCKED one`, `tell_owner`, then `good two`, then `tell_owner` 5 times, with a front that refuses texts holding `BLOCKED`. Posted: []. `good two` never came.

Fix: Post each waiting text by itself and remove each one that got through, going on with the next after a failure.

### low: 172 still happens if an earlier message of the owner is unread: the place in line is given up for the wrong message
programs/assistant/src/host/auto.rs

`Hears::user_message` drops `known.turn` for any message of the owner. `Agent::say` first hears all messages that are still waiting from `Steer`, and only then the new text. If one (S) is left over when the message with a file (F) is handed over, the hook for S already lets the next message (T) go. T is steered and read in the same loop, before F. So `No, don't delete anything` again comes before `Delete what is on this list`, and the order to delete is the newest word.

Shown by a run with 4 worker threads: with S put in the steer queue of the idle agent, the users' messages came as ["Hello", "S", "T", "F"] in 39 of 40 rounds. Limits: I placed S in the queue directly. The route over steer and then `!stop` did not leave one behind (40 of 40 in order), so it needs S to arrive just as a turn ends, or in one that ends with an error of the model. The latter is by reading only.

Fix: Keep the text next to the turn, and drop the turn in `user_message` only if `told.text` is that text. The end of `hear` clears it anyway.

### low: 172: when a message begins a thread, the next one in that thread can still overtake it
programs/discord/src/bot.rs

With threads, the first message holds the line of the channel. Once the thread exists, `turn = None` is set, and then the 👀 reaction is awaited over the network before `hear` takes a place in the line of the new thread. A message that the owner writes in the new thread meanwhile gets in line first. The time is short, but longer if Discord slows down reactions.

By reading only: `turn = None;` stands before `m.react(...).await`, and `Host::hear` calls `in_order(thread)` only afterwards, since `said.turn` is None.

Fix: Take the place in the new line at once: `turn = Some(self.rooms.in_order(thread).await)` instead of `turn = None`.

### low: A passed-on message with text and four pictures now loses its fourth picture without a word
programs/discord/src/bot.rs

The text of a forwarded message is put first in the same list that `take(EACH)` cuts to 4. A forward with a text and 4 pictures therefore hands over the text and 3 pictures. On master all 4 pictures arrived.

Shown by a run of `media_of`: ["message that was passed on", "image \"1.png\", 1 KB", "image \"2.png\", 1 KB", "image \"3.png\", 1 KB"]. The same trial passes with the texts taken out of the chain, as on master.

Fix: Apply the limit to the media only: `texts.chain(files.chain(stickers).chain(links).take(EACH))`.

### low: If the telling of a report is stopped, what plugins told in that turn is dropped
programs/assistant/src/host/mod.rs

`report_text` calls `answer(...)` also for a turn that was stopped. Through `Stage::ends` that empties the list of what plugins told and of texts that Discord had refused. The result is then thrown away by `said.filter(|_| is_answer)`. The owner gets the report, but not a line such as that the agent changed something about itself, which on master stood below `Stopped.`

The loss of a refused text is shown by a run: the agent said `I also need your tax number.` next to a question, Discord refused it once, and the owner stopped the turn. Posted: only ["## own initiative\nThe notes are sorted, see all.md."]. That text was lost on master too. The loss of the plugins' lines, which is new, is by reading only.

Fix: Call `answer` only for `Ended::Answer`, and else give the report through `stage.ends(text)`, so that what waits is added to it. `Beside::ended` still has to be told how the turn ended.