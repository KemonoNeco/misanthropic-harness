# Security tests

Agents look for weaknesses in what you list as yours to test, and in nothing else. It is off until you turn it on. Only test what is yours, or
what its owner allowed you to test.

In the window of `misan` or the assistant:

```
/targets on
/targets add *.example.com
/targets except *.pay.example.com
/targets test Look for weaknesses in my shop
```

The last line sets a goal, which `/goal` shows, pauses and stops like any other. It asks you once, with the whole list. After that it runs by
itself, and only asks before something that can change a target.

Agents can begin tests too: ask your assistant for one, also in a chat, and it proposes it as a goal. Only you change the list, at your
computer. `/targets help` shows the rest.

## What holds

- **The list is a wall, not a request.** Each request of the harness and of a command goes through one gate that knows the list. Commands run
  in a container without a network, whose only way out is that gate.
- **An area** is a domain with all below it, or a range of addresses (at most a /16, or a /32 for IPv6). What is found in it is tested without
  another question. A name in it may lead to any public address, but never into a private network that you didn't name. Exceptions go first.
- **What is found outside** is noted and left alone. `/targets offers 3` shows what goal 3 found there.
- **Your yes** is for the list as it is, and holds for later tests of it. It asks again if the list, an address or the limit of requests
  changed, or after testing was off. The limit counts for each test.
- **A finding** counts once the harness itself sent its request and saw it. The evidence is kept with a checksum.
- **A proxy** in your variables is not used, since nobody could then say which address a request went to. The question says so.

## Assets from a scanner

If you have a scanner with an MCP server, such as ScopeSentry, its list can go into the map of a test:

```
/targets import https://scanner.example.com/mcp list_assets
```

Name only tools that read. No other tool of it runs in a test, and each reading asks you. If it needs a key, put that into the variable
`MISAN_SCANNER_KEY`; it is sent as `Authorization: Bearer`, by https or to this computer only. What the list names is noted, and tested only if
it is on yours. It was tried with a stand-in, not with ScopeSentry itself.

## Limits

| | Without a setting | |
|---|---|---|
| `/targets most` | 2,000 | requests that a test sends in all |
| `/targets pace` | 5 | requests in a second |
| `/targets scan` | 200 | connections of commands to ports in a second |

Each takes a number, or `none`. All agents of a test share them. The list takes 100 servers, 100 hosts with ports, 100 areas and 100 exceptions.
A request may take 30 seconds, and 5 MB of its answer are read.

## Good to know

- `tests/practice.rs` runs a whole test in a network of containers. The tests that need Docker say SKIPPED without it, and then count as passed.
- Commands need Docker or Podman, and an image that you build: `docker build -t misan-security plugins/security/image`. Without it, all else works.
- With `raw`, a command can send anything to a listed port, and nobody reads it. So each such command asks.
- SYN scans, UDP and ping don't work in there.
- A server can also change something for a plain GET. Nobody can tell that beforehand.
- The planner hears of what a worker found once the worker is done with its item.
