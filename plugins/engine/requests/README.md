# The test requests

`misan-engine` sends these to a server to measure it. They play a short piece of an agent's work, see [bench.rs](../src/bench.rs):

1. a long prompt: [system.txt](system.txt), then a question with the file [code.txt](code.txt)
2. a follow-up question
3. an edit, for which the model writes a part of the file again
4. a side task with a system prompt of its own, [side.txt](side.txt)
5. a last question in the first conversation

All of it is sent three times in one start. Each pass asks other questions, has other lines of the file written again and judges another
command, with the same limits for the answers and prompts of the same length but for a few words. A server can guess the next words from all that it
wrote since its start (`--spec-type ngram-mod` of llama.cpp). If a pass asked for the same answers again, such a server would find them there and look
faster than it is in real work.

This was tried with llama.cpp at commit 4ce0974 on a processor, with a small made-up model, by counting the right guesses among the 448 tokens of a
pass. When a pass was sent twice, they went from 25 to 347, and writing from about 400 to 930 tokens in a second. With the three passes as they are now,
there are 25, 210 and 171. These numbers are the same for a pass that comes first after a start, in the middle or last, so nothing is carried over from one to
the next. They differ between the passes since that model soon repeats itself, in some answers more than in others.

`code.txt` is a copy of a file from this repository. It is only text here, and does not have to follow the original.

Each result holds a hash over all of this, and results with different ones are not compared. So a change here makes earlier results
useless for comparing. Raise the number in `bench::NAME` with it. In `agent-1`, all passes asked the same.
