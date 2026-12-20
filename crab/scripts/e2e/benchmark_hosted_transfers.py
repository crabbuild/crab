"""Time verified, end-to-end Git and Crab commands over HTTPS against isolated RustFS.

Run with the prerequisites for benchmark_hosted_git.py and Git LFS.
Output is JSONL. The storage proxy sees concurrent background activity.
"""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from functools import partial
import hashlib
import json
from pathlib import Path
import random
import subprocess
import tempfile
import threading
import time
from urllib.parse import unquote, urlsplit

from benchmark_hosted_git import counted_storage
from hosted_git import hosted_round_trip, isolated_client
from run_serverless_git_rustfs import main


def occupied_ms(events, start, end):
    """Time covered by one or more proxy requests, counting overlaps once."""
    total = 0
    for left, right in sorted((row[0] - row[1], row[0]) for row in events):
        total += max(0, min(end, right) - max(start, left))
        start = max(start, right)
    return round(total * 1000, 2)


class Trace:
    def __init__(self):
        self.front = []
        self.origin = []

    # Only keep fixed categories, timing and byte counts. Requests can carry
    # credential headers, signed URLs and private repository paths.
    def http(self, event):
        path = urlsplit(event["request"]["uri"]).path
        route = next((key for key in ("git-receive-pack", "git-upload-pack", "info/refs", "info/lfs")
                      if key in path), "other")
        self.front.append((event["ts"], event["duration"], route, event["status"],
                           event["bytes_read"], event["size"]))

    def storage(self, event, method):
        uri = urlsplit(event["request"]["uri"])
        key = unquote(uri.path + "?" + uri.query)
        categories = ("http-transfer-admission", "gc-fence", "publication-pins", "/locks/",
                      "/v2/", "lfs/objects", "cellar", "http-server")
        group = next((name.strip("/") for name in categories if name in key), "other")
        clock = group == "gc-fence" and uri.path.endswith("/clock")
        self.origin.append((event["ts"], event["duration"], group, method,
                            event["bytes_read"], event["size"], clock))

    def measure(self, label, actions, **context):
        barrier = threading.Barrier(len(actions), timeout=30)

        def sample(action):
            barrier.wait()
            start = time.perf_counter()
            action()
            return round((time.perf_counter() - start) * 1000, 2)

        # Separate commands from delayed ticket cleanup. Caddy logs at request
        # completion, so allow its two consumers to drain before taking slices.
        time.sleep(0.35)
        with ThreadPoolExecutor(max_workers=len(actions)) as pool:
            start = time.time()
            samples = list(pool.map(sample, actions))
            end = time.time()
        time.sleep(0.15)
        front = [row for row in self.front if start <= row[0] <= end]
        origin = [row for row in self.origin if start <= row[0] <= end]
        assert front and origin, label
        if "round" in context:
            # A no-op, negotiation or full-history upload would skew the comparison.
            receive, = [row for row in front if row[2] == "git-receive-pack"]
            assert receive[3] == 200 and not any(row[2] == "git-upload-pack" for row in front)
            assert sum(row[4] for row in front) < 4096
            puts = [row for row in origin if row[3] == "PUT"]
            context["receive_put_ms"] = occupied_ms(puts, receive[0] - receive[1], receive[0])
            context["before_http_ms"] = round(1000 * (min(row[0] - row[1] for row in front) - start), 2)
            context["after_http_ms"] = round(1000 * (end - max(row[0] for row in front)), 2)
        print(json.dumps(dict(
            **context,
            label=label, ms=samples, wall_ms=round(1000 * (end - start), 2),
            http_ms=occupied_ms(front, start, end), storage_ms=occupied_ms(origin, start, end),
            http=Counter(row[2] for row in front), statuses=Counter(row[3] for row in front),
            receive_ms=round(sum(row[1] * 1000 for row in front if row[2] == "git-receive-pack"), 2),
            client_sent=sum(row[4] for row in front), client_received=sum(row[5] for row in front),
            requests=len(origin), groups=Counter(row[2] for row in origin),
            verbs=Counter(row[3] for row in origin),
            put_ms=occupied_ms([row for row in origin if row[3] == "PUT"], start, end),
            puts=Counter(row[2] for row in origin if row[3] == "PUT"),
            gc_clock=Counter(row[3] for row in origin if row[6]),
            origin_sent=sum(row[4] for row in origin), origin_received=sum(row[5] for row in origin),
        )), flush=True)
        return sum(row[4] for row in front)


def exercise(root, env, browser, credential, _restart, *, trace, scenario, build, turns):
    home, client = isolated_client(root, env)
    token = credential["token"].encode()

    def run(cwd, *args, data=None):
        result = subprocess.run(args, env=client, cwd=cwd, capture_output=True, input=data, timeout=180)
        if token in result.stdout or token in result.stderr:
            raise AssertionError("Credential disclosed by client")
        if result.returncode:
            raise RuntimeError(f"{args[0]} {args[1]} exited with {result.returncode}")
        return result.stdout.strip()

    run(home, "crab", "auth", "login", "--hostname", browser.host, "--with-token", data=token)
    run(home, "crab", "auth", "setup-git")
    created = run(home, "crab", "repo", "create", "perf", "--private", "--json")
    url = json.loads(created)["data"]["cloneUrl"]
    writer = home / "writer"

    def clone(path):
        return lambda: run(home, "git", "clone", url, path.name)

    def git(*args, cwd=writer):
        return run(cwd, "git", *args)

    def commit(path, message):
        git("add", "-A", cwd=path)
        git("commit", "-m", message, cwd=path)
        return git("rev-parse", "HEAD", cwd=path)

    def change(number):
        (writer / "log").write_text(str(number))
        return commit(writer, str(number))

    def push(tool, label, **context):
        trace.measure(label, [lambda: run(writer, tool, "push", "origin", "main")], **context)

    def update(path, tool, operation):
        flags = ["--ff-only"] if (tool, operation) == ("git", "pull") else []
        return lambda: run(path, tool, operation, *flags)

    def verify_branches(path, branches):
        for name, oid in branches.items():
            assert git("rev-parse", f"origin/{name}", cwd=path) == oid
        git("fsck", "--strict", cwd=path)

    clone(writer)()
    git("symbolic-ref", "HEAD", "refs/heads/main")
    for index in range(500):
        (writer / f"f{index}").write_bytes(random.Random(index).randbytes(8192))
    first = change(0)
    if scenario == "tiny":
        run(writer, "git", "push", "origin", "main")
        # Compare the same client and history depth back to back. Rotate
        # the first build each round to spread host and maintenance delays.
        for number, tool in enumerate(("crab", "git", "git", "crab") * 3):
            tip = change(format(number + 1, "x"))
            for slot in range(turns.parties):
                turns.wait()
                if (number + slot) % turns.parties == build:
                    push(tool, f"{tool}_push", build=build, round=number, slot=slot)
            turns.wait()
        verify = home / "verify"
        clone(verify)()
        verify_branches(verify, {"main": tip})
        return

    push("git", "seed")
    if scenario in ("push", "negotiate"):
        # Both writers know the seed but none of the advertised tips when
        # they push. Keep the main updates identical in both benchmark arms.
        tools = ("git", "crab")
        branches = {}
        for tool in tools:
            path = home / tool
            clone(path)()
            git("switch", "-c", tool, cwd=path)
            (path / "file").write_text(tool)
            branches[tool] = commit(path, tool)
        for number in range(1, 5):
            branches["main"] = change(number)
            tool = tools[number % 2]
            push(tool, f"{tool}_push")
        for tool in tools:
            path = home / tool
            assert git("rev-parse", "origin/main", cwd=path) == first
            if scenario == "negotiate":
                git("config", "push.negotiate", "true", cwd=path)
                common = git("fetch", "--negotiate-only", "--negotiation-tip=HEAD", "origin", cwd=path)
                assert common.splitlines() == [first]
            sent = trace.measure(f"{tool}_branch", [lambda: run(path, tool, "push", "origin", tool)])
            if scenario == "negotiate":
                assert sent < 4096, "Negotiation fell back to resending history"
        verify = home / "verify"
        clone(verify)()
        verify_branches(verify, branches)
        return

    if scenario == "branch-skew":
        # Both branches fork before main advances. Only one client learns
        # the new advertised tip before packing its branch.
        branches = {}
        for name in ("stale", "fresh"):
            path = home / name
            clone(path)()
            git("switch", "-c", name, cwd=path)
            (path / "file").write_text(name)
            branches[name] = commit(path, name)
        branches["main"] = change(1)
        push("git", "advance_main")
        # Refresh before either branch is advertised so this fetch contains
        # only the main update, regardless of how the first push was packed.
        trace.measure("refresh", [update(home / "fresh", "git", "fetch")])
        for name in ("stale", "fresh"):
            path = home / name
            expected = branches["main"] if name == "fresh" else first
            assert git("rev-parse", "origin/main", cwd=path) == expected
            trace.measure(name + "_push", [lambda: git("push", "origin", name, cwd=path)])
        verify = home / "verify"
        clone(verify)()
        verify_branches(verify, branches)
        return

    paths = [home / f"r{i}" for i in range(8)]
    for path in paths[:4]:
        trace.measure("clone", [clone(path)])
    trace.measure("clone4", [clone(path) for path in paths[4:]])
    for path in paths:
        assert git("rev-parse", "HEAD", cwd=path) == first

    for number in range(1, 7):
        tip = change(number)
        tool = "git" if number % 2 else "crab"
        push(tool, f"{tool}_push")
        # Reverse order to spread the first post-push read between clients.
        for i in (range(4) if number % 2 else reversed(range(4))):
            operation = "pull" if i >= 2 else "fetch"
            tool = "crab" if i % 2 else "git"
            path = paths[i]
            trace.measure(f"{tool}_{operation}", [update(path, tool, operation)])
            assert git("rev-parse", "origin/main", cwd=path) == tip
            assert git("rev-parse", "HEAD", cwd=path) == (tip if operation == "pull" else first)
        trace.measure("fetch4", [update(p, "git", "fetch") for p in paths[4:]])
        for path in paths[4:]:
            assert git("rev-parse", "origin/main", cwd=path) == tip
        for path, tool in zip(paths[:2], ("git", "crab"), strict=True):
            trace.measure(f"{tool}_noop", [update(path, tool, "fetch")])

    trace.measure("noop8", [update(p, "git", "fetch") for p in paths])
    for path in paths:
        git("merge", "--ff-only", "origin/main", cwd=path)
    branches = {}
    for path in paths[:2]:
        git("switch", "-c", path.name, cwd=path)
        (path / "file").write_text(path.name)
        branches[path.name] = commit(path, path.name)
    branches["main"] = change(7)
    git("push", "origin", "main")
    trace.measure("mixed8", [
        lambda: git("push", "origin", "r0", cwd=paths[0]),
        lambda: run(paths[1], "crab", "push", "origin", "r1"),
        *[update(p, "git" if i % 2 == 0 else "crab", "fetch" if i < 2 else "pull")
          for i, p in enumerate(paths[2:])],
    ])
    for i, path in enumerate(paths[2:]):
        assert git("rev-parse", "origin/main", cwd=path) == branches["main"]
        assert git("rev-parse", "HEAD", cwd=path) == (tip if i < 2 else branches["main"])
    fresh = home / "fresh"
    trace.measure("final_clone", [clone(fresh)])
    verify_branches(fresh, branches)

    # Prime Xet first. Both edits overwrite the same 4 KiB of a 16 MiB file.
    git("lfs", "install")
    git("lfs", "track", "*.bin")
    model = bytearray(random.Random(42).randbytes(16 << 20))
    for i, tool in enumerate(("crab", "git", "crab")):
        label = "prime" if not i else tool
        if i:
            offset = len(model) // 2
            model[offset:offset + 4096] = random.Random(i).randbytes(4096)
        (writer / "model.bin").write_bytes(model)
        commit(writer, f"Model {label}")
        push(tool, f"{label}_model_push")
        if tool == "crab":
            receipt, = (writer / ".git/crab/xet").glob("*/last.json")
            report = json.loads(receipt.read_text())
            assert report["oid"] == hashlib.sha256(model).hexdigest()
            print(json.dumps(dict(xet=label, uploaded=report["uploaded"])), flush=True)
        trace.measure(f"{label}_model_pull", [update(fresh, tool, "pull")])
        assert (fresh / "model.bin").read_bytes() == model
    git("fsck", "--strict", cwd=fresh)


def hosted(root, env, binary, *, scenario, run_client, build, turns):
    trace = Trace()
    with counted_storage(root, env, trace) as traffic:
        hosted_round_trip(root, env, binary, run_client=run_client, observe=traffic.observe,
                          benchmark=partial(exercise, trace=trace, scenario=scenario, build=build, turns=turns))


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Assertions required")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("crab", type=Path)
    parser.add_argument("server", type=Path)
    scenarios = parser.add_mutually_exclusive_group()
    scenarios.add_argument("--tiny", dest="scenario", action="store_const", const="tiny",
                           help="Measure twelve one-byte fast-forwards split between Git and Crab")
    parser.add_argument("--compare", nargs=2, type=Path, action="append", metavar=("CRAB", "SERVER"),
                        help="Interleave another build with --tiny, in an isolated store (repeatable)")
    scenarios.add_argument("--branch-skew", dest="scenario", action="store_const", const="branch-skew",
                           help="Compare branch pushes before and after fetching a newer main")
    scenarios.add_argument("--push-only", dest="scenario", action="store_const", const="push",
                           help="Measure tiny main updates and pushes from two stale clients")
    scenarios.add_argument("--negotiate", dest="scenario", action="store_const", const="negotiate",
                           help="Repeat --push-only with Git push negotiation on the stale clients")
    args = parser.parse_args()
    if args.compare and args.scenario != "tiny":
        parser.error("--compare requires --tiny")
    builds = [(args.crab, args.server), *(args.compare or [])]
    turns = threading.Barrier(len(builds), timeout=300)

    def benchmark(index):
        crab, server = builds[index]
        try:
            with tempfile.TemporaryDirectory() as directory:
                main(Path(directory), crab.resolve(strict=True), server.resolve(strict=True),
                     scenario=args.scenario, hosted=partial(hosted, build=index, turns=turns))
        except BaseException:
            turns.abort()
            raise

    with ThreadPoolExecutor(max_workers=len(builds)) as workers:
        list(workers.map(benchmark, range(len(builds))))
    print(json.dumps(dict(verified=True)), flush=True)
