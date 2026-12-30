# Why each setting is there

Each optimization in [src/servers](../src/servers) names a heading in one of these files. A test fails if the file or the heading is missing, or if
the date for looking at it again has passed.

What is written here comes from reading the source of the servers, and from trying some of it with a build for the processor. **Nothing here was
measured on a graphics card yet.** So a plan only sets what follows from the source, such as how much memory something takes. What makes a model
faster on your computer is found by `misan-engine tune`, on your computer.

To add a setting: write down here what it does and how you know, then add it to the list of its server with this heading and a date.
