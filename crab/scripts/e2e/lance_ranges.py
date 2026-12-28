"""Serve bounded, verified ranges to the isolated qualification reader on macOS."""

import json
import shutil
import struct
import subprocess
import tempfile
from pathlib import Path
from threading import Timer

import pyarrow as pa


def scan(files, fetch, version, page=False):
    binary = Path(shutil.which("crab-lance-reader")).resolve()
    with tempfile.TemporaryDirectory() as tmp:
        parent = Path(tmp).resolve()
        scratch = parent / "work"
        scratch.mkdir(mode=0o700)
        policy = f"""
        (version 1)
        (deny default)
        (import "dyld-support.sb")
        (allow process-exec (literal {json.dumps(str(binary))}))
        (allow sysctl-read)
        (allow file-read* (literal "/dev/urandom")
                          (literal {json.dumps(str(binary))}))
        (allow file-read* file-write* (subpath {json.dumps(str(scratch))}))
        """
        args = [
            "/bin/sh",
            "-ec",
            'ulimit -t 15 && ulimit -f 16384 && ulimit -n 128 && exec "$@"',
            "limits",
            "/usr/bin/sandbox-exec",
            "-p",
            policy,
            str(binary),
            str(version),
            "0",
            "25",
        ]
        if page:
            args.extend(["1", "2", "3"])
        with subprocess.Popen(
            args,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            cwd=scratch,
            env={"TMPDIR": str(scratch), "RAYON_NUM_THREADS": "2"},
        ) as child:
            deadline = Timer(30, child.kill)
            deadline.start()
            try:
                return serve(child, files, fetch)
            finally:
                deadline.cancel()
                if child.poll() is None:
                    child.kill()


def serve(child, files, fetch):
    trace = []
    total = 0
    # The worker can only name entries in the parent's pinned inventory. Never
    # resolve a worker string as a filesystem path or accept a URL from it.
    for _ in range(128):
        line = child.stdout.readline(512)
        if not line or not line.endswith(b"\n"):
            raise RuntimeError(
                f"Reader failed before sending an Arrow batch ({child.poll()})"
            )
        action, key, *bounds = json.loads(line)
        if action == "ipc":
            if not 0 < key <= 1 << 20 or len(bounds) != 1:
                raise ValueError("Invalid Arrow frame")
            data = child.stdout.read(key)
            if len(data) != key or child.stdout.read(1) or child.wait():
                raise RuntimeError("Incomplete reader result")
            return pa.ipc.open_stream(data).read_all(), trace
        if action == "size" and not bounds:
            reply = struct.pack("<Q", files.get(key, 0))
        elif action == "read" and key in files:
            start, end = bounds
            total += end - start
            if (
                not 0 <= start < end <= files[key]
                or end - start > 4 << 20
                or total > 16 << 20
            ):
                raise ValueError("Invalid or excessive range")
            reply = fetch(key, start, end)
            if len(reply) != end - start:
                raise ValueError("Truncated Crab range")
            trace.append([key, start, end])
        else:
            raise ValueError("Unknown reader request")
        child.stdin.write(reply)
        child.stdin.flush()
    raise ValueError("Excessive requests")


def pinned_reader(session, api, revision, fixture, root, sizes, version, page=False):
    http = []
    tails = {}

    def fetch(key, start, end):
        # A single scan often reads the footer followed by nearby column pages.
        # Keep the suffix private to this scan and never fetch a whole large shard.
        size = sizes[key]
        tail = max(0, size - ((128 if key.endswith(".manifest") else 64) << 10))
        if start < tail:
            return download(key, start, end)
        if key not in tails:
            tails[key] = download(key, tail, size)
        return tails[key][start - tail : end - tail]

    def download(key, start, end):
        path = fixture / root / key.removeprefix("table/")
        http.append([key, start, end])
        if sum(b - a for _, a, b in http) > 16 << 20:
            raise ValueError("Crab transfer budget exhausted")
        params = {
            "rev": revision,
            "path_hex": str(path.relative_to(fixture)).encode().hex(),
        }
        with session.get(
            api + "/lfs-content",
            params=params,
            headers={"Range": f"bytes={start}-{end - 1}"},
            allow_redirects=False,
            timeout=15,
            stream=True,
        ) as response:
            expected = f"bytes {start}-{end - 1}/{sizes[key]}"
            response.raise_for_status()
            if (
                response.status_code != 206
                or response.headers.get("Content-Range") != expected
            ):
                raise ValueError(
                    f"Expected pinned Crab range, got {response.status_code}"
                )
            data = response.raw.read(end - start + 1)
        # Independent fixture oracle, in addition to Crab's own LFS verification.
        with path.open("rb") as source:
            source.seek(start)
            if data != source.read(end - start):
                raise ValueError("Crab range differs from the source")
        return data

    table, trace = scan(sizes, fetch, version, page)
    return table, {"native": trace, "http": http}
