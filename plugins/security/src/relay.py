# Runs in the container, which has no network. Takes connections on the container's own 127.0.0.1 and passes them to the harness over
# its output and input, as frames: number of the connection, kind, length, data. It decides nothing: all rules are at the other end.
import asyncio, os, struct, sys

OPEN, DATA, END, GONE = range(4)
PORT = int(sys.argv[1])


async def main():
    loop = asyncio.get_running_loop()
    came = asyncio.StreamReader()
    await loop.connect_read_pipe(lambda: asyncio.StreamReaderProtocol(came), sys.stdin.buffer)
    out, lines, last = sys.stdout.buffer, {}, 0

    def send(number, kind, data=b""):
        out.write(struct.pack(">IBI", number, kind, len(data)) + data)
        out.flush()

    async def serve(reader, writer):
        nonlocal last
        last += 1
        number = last
        lines[number] = writer
        send(number, OPEN)
        try:
            while data := await reader.read(32768):
                send(number, DATA, data)
            send(number, END)
        except OSError:
            send(number, GONE)
            lines.pop(number, None)

    await asyncio.start_server(serve, "127.0.0.1", PORT)
    send(0, OPEN)
    while True:
        try:
            number, kind, length = struct.unpack(">IBI", await came.readexactly(9))
            data = await came.readexactly(length)
        except asyncio.IncompleteReadError:
            # The harness is done with this command.
            os._exit(0)
        writer = lines.get(number)
        if writer is None:
            continue
        if kind == DATA:
            writer.write(data)
        else:
            lines.pop(number, None)
            writer.close()


asyncio.run(main())
