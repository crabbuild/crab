#!/usr/bin/env python3
"""Forward a local port to the trial's object store and count the requests by method and key prefix.

Usage: count.py <listen port> <target port> <output file> [trace file [delay in ms]].
The totals are cumulative and written twice per second. The trace holds one line per request.
The delay stands for a store that is farther away and applies once to each request.
"""
import asyncio, collections, json, re, sys, time

LINE = re.compile(rb"(GET|HEAD|PUT|POST|DELETE) (/\S*) HTTP/1\.1\r\n")
listen, target, output = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
trace = open(sys.argv[4], "a", buffering=1) if len(sys.argv) > 4 else None
delay = float(sys.argv[5]) / 1000 if len(sys.argv) > 5 else 0
counts = collections.Counter()
sent = collections.Counter()


def kind(method, path):
    path, _, query = path.decode().partition("?")
    # Leave out the bucket and the root of this trial.
    parts = path.strip("/").split("/")[2:]
    if method == b"GET" and ("list-type" in query or len(parts) == 0):
        prefix = re.search(r"prefix=([^&]*)", query)
        parts = (prefix.group(1) if prefix else "").replace("%2F", "/").split("/")[1:]
        method = b"LIST"
    if method == b"POST" and "delete" in query:
        return "DELETE", "(batch)"
    # Keep the parts that name a kind of object and drop identities.
    kept = []
    for part in parts:
        kept.append("*" if re.search(r"[0-9a-f]{8}|\d{3}|:|%", part) else part)
    return method.decode(), "/".join(kept[:7]) or "(root)"


async def pump(reader, writer, count):
    tail = b""
    try:
        while data := await reader.read(65536):
            if count:
                window = tail + data
                for match in LINE.finditer(window):
                    if match.end() > len(tail):
                        found = kind(*match.groups())
                        counts[found] += 1
                        if trace:
                            trace.write(f"{time.time():.3f} {found[0]} {found[1]}\n")
                        if delay:
                            await asyncio.sleep(delay)
                tail = window[-2048:]
                sent["bytes"] += len(data)
            else:
                sent["received"] += len(data)
            writer.write(data)
            await writer.drain()
    except (ConnectionError, asyncio.CancelledError):
        pass
    finally:
        writer.close()


async def serve(reader, writer):
    try:
        upstream = await asyncio.open_connection("127.0.0.1", target)
    except OSError:
        writer.close()
        return
    await asyncio.gather(pump(reader, upstream[1], True), pump(upstream[0], writer, False))


async def main():
    server = await asyncio.start_server(serve, "127.0.0.1", listen)
    async with server:
        while True:
            methods = collections.Counter()
            for (method, _), n in counts.items():
                methods[method] += n
            rows = {f"{method} {prefix}": n for (method, prefix), n in counts.most_common()}
            with open(output + ".new", "w") as file:
                json.dump({"at": time.time(), "methods": methods, "bytes": sent, "requests": rows}, file, indent=1)
            __import__("os").replace(output + ".new", output)
            await asyncio.sleep(0.5)


asyncio.run(main())
