"""Push unique branches through three Crab endpoints and verify all three views.

Use only dedicated qualification repositories. Each run leaves the test refs
available for independent verification. Git obtains credentials from its helper.
"""

import argparse
import json
import math
import os
import secrets
import subprocess
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from urllib.parse import urlsplit


def percentiles(samples):
    values = sorted(samples)
    return {
        f"p{p}": round(values[math.ceil(p * len(values) / 100) - 1], 2)
        for p in (50, 95, 99)
    }


def measure(remotes, directory, writers, rounds, env):
    if len(set(remotes)) != 3 or not 1 <= writers <= 64 or not 1 <= rounds <= 1000:
        raise ValueError("expected three ingress URLs, 1–64 writers and 1–1000 rounds")
    prefix = "refs/heads/qualification-" + secrets.token_hex(8)

    def git(*args):
        result = subprocess.run(
            ["git", *args],
            cwd=directory,
            env=env,
            capture_output=True,
            check=False,
            timeout=120,
        )
        if result.returncode:
            raise RuntimeError(f"git {args[0]} failed with exit {result.returncode}")
        return result.stdout.decode().strip()

    git("init", "-b", "main")
    git("config", "user.name", "Crab qualification")
    git("config", "user.email", "test@example.invalid")
    git("fetch", "--no-tags", remotes[0], "refs/heads/main")
    parent = git("rev-parse", "FETCH_HEAD")
    tree = git("rev-parse", "FETCH_HEAD^{tree}")
    updates = []
    expected = {}
    for i in range(writers * rounds):
        ref = f"{prefix}/{i}"
        oid = git("commit-tree", tree, "-p", parent, "-m", ref)
        expected[ref] = oid
        updates.append((remotes[i % 3], f"{oid}:{ref}"))

    def push(update):
        start = time.monotonic_ns()
        git("push", "--quiet", *update)
        return (time.monotonic_ns() - start) / 1e6

    with ThreadPoolExecutor(max_workers=writers) as pool:
        start = time.monotonic()
        latency = list(pool.map(push, updates))
        elapsed = time.monotonic() - start

    for remote in remotes:
        lines = git("ls-remote", "--heads", remote, f"{prefix}/*").splitlines()
        observed = {ref: oid for oid, ref in (line.split() for line in lines)}
        if observed != expected:
            raise RuntimeError("a replica did not advertise the acknowledged refs")
    return {
        "writers": writers,
        "verified_pushes": len(expected),
        "pushes_per_second": round(len(expected) / elapsed, 2),
        "latency_ms": percentiles(latency),
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--writers", type=int, default=8)
    parser.add_argument("--rounds", type=int, default=16)
    parser.add_argument(
        "deployments", type=Path, help="JSON mapping mode to three Git URLs"
    )
    args = parser.parse_args()
    deployments = json.loads(args.deployments.read_text())
    if set(deployments) != {"fleet", "quorum", "bucket"}:
        parser.error("provide all three durability modes")
    for urls in deployments.values():
        endpoints = [urlsplit(url) for url in urls]
        if (
            len(endpoints) != 3
            or len({u.hostname for u in endpoints}) != 3
            or any(
                u.scheme != "https"
                or not u.hostname
                or u.username
                or u.query
                or u.fragment
                for u in endpoints
            )
            or len({u.path for u in endpoints}) != 1
        ):
            parser.error("each mode needs three HTTPS hosts for the same repository")
    for mode, remotes in deployments.items():
        with tempfile.TemporaryDirectory() as scratch:
            metrics = measure(
                remotes,
                scratch,
                args.writers,
                args.rounds,
                dict(os.environ, GIT_TERMINAL_PROMPT="0"),
            )
            print(json.dumps({"declared_mode": mode, **metrics}), flush=True)
