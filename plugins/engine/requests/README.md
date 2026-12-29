# The test requests

`misan-engine` sends these to a server to measure it. They play a short piece of an agent's work, see [bench.rs](../src/bench.rs):

1. a long prompt: [system.txt](system.txt), then a question with the file [code.txt](code.txt)
2. a follow-up question
3. an edit, for which the model writes a part of the file again
4. a side task with a system prompt of its own, [side.txt](side.txt)
5. a last question in the first conversation

`code.txt` is a copy of a file from this repository. It is only text here, and does not have to follow the original.

Each result holds a hash over all of this, and results with different ones are not compared. So a change here makes earlier results
useless for comparing. Raise the number in `bench::NAME` with it.
