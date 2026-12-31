"""Kill one Bucket owner immediately after a seeded Git push. Recover from private RustFS."""

import argparse
from collections import Counter
from functools import partial
import hashlib
import json
import os
from pathlib import Path
import random
import signal
import subprocess
import tempfile
import time

from hosted_git import hosted_round_trip, isolated_client
from run_serverless_git_rustfs import main as rustfs

MAIN = "refs/heads/main"
TOPIC = "refs/heads/topic"
TAG = "refs/tags/before-crash"
CASES = ("atomic", "fast-forward", "delete", "replace", "recreate")


def command(env, cwd, *args, data=None):
    result = subprocess.run(args, input=data, cwd=cwd, env=env, capture_output=True, timeout=180)
    if result.returncode:
        # Keep credentials and signed URLs out of qualification reports.
        raise RuntimeError(f"{args[0]} {args[1]} exited {result.returncode}")
    return result.stdout


def digest(payload):
    return hashlib.sha256(payload).hexdigest()


def generate(seed, case, writer, git, push):
    rng = random.Random(seed)
    history = {}

    def commit(number, size):
        payload = rng.randbytes(size)
        (writer / "payload").write_bytes(payload)
        git("add", "payload")
        git("commit", "-qm", f"seed {seed} change {number}")
        oid = git("rev-parse", "HEAD").decode().strip()
        history[oid] = {"sha256": digest(payload), "bytes": len(payload)}
        return oid

    base = commit(0, rng.randint(16, 1024))
    push({MAIN: base})
    second = commit(1, rng.randint(1024, 8192))
    push({MAIN: second, TOPIC: second if case == "replace" else base})
    if case == "delete":
        push({TOPIC: None}, final=True)
        return history
    if case == "recreate":
        push({TOPIC: None})
    if case == "replace":
        git("switch", "--detach", base)
    size = 1_100_000 if seed % 11 == 0 else rng.randint(64, 16384)
    last = commit(2, size)
    if case == "atomic":
        git("tag", "-a", "before-crash", "-m", f"seed {seed}")
        tag = git("rev-parse", TAG).decode().strip()
        changes = {f"refs/heads/witness-{seed}": last, TAG: tag, TOPIC: None}
    elif case == "fast-forward":
        changes = {MAIN: last}
    else:
        changes = {TOPIC: last}
    push(changes, final=True, force=case == "replace")
    return history


def verify(root, env, prefix, expected, history):
    home = root / "offline"
    home.mkdir()
    cold = dict(env, HOME=str(home), TMPDIR=str(home), GIT_CONFIG_GLOBAL=os.devnull)
    remote = f"crab://crab-test/repositories/{prefix}"
    command(cold, home, "crab", "clone", "--no-lazy", remote, "fresh")
    git = partial(command, cold, home / "fresh", "git")
    refs = git("ls-remote", "--refs", "origin").decode().splitlines()
    actual = {name: oid for oid, name in (line.split() for line in refs)}
    if actual != expected:
        raise AssertionError(f"expected {expected}, recovered {actual}")
    if git("symbolic-ref", "HEAD").decode().strip() != MAIN:
        raise AssertionError("unexpected default branch")
    if git("rev-parse", "HEAD").decode().strip() != expected[MAIN]:
        raise AssertionError("checkout does not match the acknowledged default branch")
    for name, oid in expected.items():
        local = name.replace("refs/heads/", "refs/remotes/origin/")
        if git("rev-parse", local).decode().strip() != oid:
            raise AssertionError(f"clone did not restore {name}")
    if TAG in expected:
        witness, = (oid for name, oid in expected.items() if name.startswith("refs/heads/witness-"))
        if git("rev-parse", TAG + "^{commit}").decode().strip() != witness:
            raise AssertionError("wrong annotated tag target")
    if set(git("rev-list", "--all").decode().splitlines()) != set(history):
        raise AssertionError("unexpected reachable commits")
    for oid, payload in history.items():
        if digest(git("show", f"{oid}:payload")) != payload["sha256"]:
            raise AssertionError(f"incorrect payload at {oid}")
    if digest((home / "fresh" / "payload").read_bytes()) != history[expected[MAIN]]["sha256"]:
        raise AssertionError("incorrect checked-out payload")
    git("fsck", "--strict")
    return sum(payload["bytes"] for payload in history.values())


def crash(seed, emit, root, env, browser, credential, app):
    home, client = isolated_client(root, env)
    case = CASES[seed % len(CASES)]
    date = f"{1700000000 + seed} +0000"
    client.update(GIT_AUTHOR_DATE=date, GIT_COMMITTER_DATE=date)
    cli = partial(command, client, home, "crab")
    cli("auth", "login", "--hostname", browser.host, "--with-token", data=credential["token"].encode())
    cli("auth", "setup-git")
    created = json.loads(cli("repo", "create", "trial", "--private", "--json"))["data"]
    if case == "replace":
        browser.allow_rewrites("alice/trial", ["topic"])
    repo, = (r for r in browser.request("/api/repos")["repositories"]
             if r["owner"] == "alice" and r["name"] == "trial")
    prefix = f"browser-repositories/{repo['id']}"
    writer = home / "writer"
    command(client, home, "git", "init", "-q", "-b", "main", "writer")
    git = partial(command, client, writer, "git")
    git("remote", "add", "origin", created["cloneUrl"])
    expected = {}
    acknowledgments = 0
    killed = None

    def push(changes, final=False, force=False):
        nonlocal killed, acknowledgments
        specs = [f"{oid or ''}:{ref}" for ref, oid in changes.items()]
        flags = ["--force"] if force else []
        old = {ref: expected.get(ref) for ref in changes}
        emit("attempt", old=old, new=changes, final=final)
        git("push", "--atomic", *flags, "origin", *specs)
        if final:
            # No intervening server read, log drain or process cleanup.
            acknowledged = time.monotonic_ns()
            app.kill()
            killed = time.monotonic_ns()
            if app.wait(timeout=30) != -signal.SIGKILL:
                raise AssertionError("server did not die from SIGKILL")
            emit("crash", ack_to_signal_us=(killed - acknowledged) // 1000)
        for ref, oid in changes.items():
            if oid is None:
                del expected[ref]
            else:
                expected[ref] = oid
        acknowledgments += 1
        emit("ack", refs=expected)

    history = generate(seed, case, writer, git, push)
    # Quarantine the only server disk. The direct CLI has a new HOME and no
    # hosted login. Nothing reopens the Cell, adopts the repo or copies refs.
    (root / "cells").rename(root / "lost-disk")
    emit("recover", prefix=prefix, history=history)
    size = verify(root, env, prefix, expected, history)
    emit("pass", pushes=acknowledgments, verified_refs=expected, payload_bytes=size,
         recovery_ms=(time.monotonic_ns() - killed) // 1_000_000)


def summarize(records, first, runs):
    """Reject a missing, duplicated or incomplete trial before reporting totals."""
    seeds = list(range(first, first + runs))
    rows = {seed: [] for seed in seeds}
    for record in records:
        rows[record["seed"]].append(record)
    totals = Counter()
    for seed, events in rows.items():
        case = CASES[seed % len(CASES)]
        pushes = 4 if case == "recreate" else 3
        expected = (["start"] + ["attempt", "ack"] * (pushes - 1)
                    + ["attempt", "crash", "ack", "recover", "pass"])
        if [event["event"] for event in events] != expected:
            raise ValueError(f"seed {seed} incomplete or repeated")
        if any(event["case"] != case for event in events) or events[-1]["pushes"] != pushes:
            raise ValueError(f"seed {seed} workload mismatch")
        refs = {}
        for event in events:
            if event["event"] == "attempt":
                updates = event["new"]
                if event["old"] != {name: refs.get(name) for name in updates}:
                    raise ValueError(f"seed {seed} inconsistent predecessor")
                refs.update(updates)
                refs = {name: oid for name, oid in refs.items() if oid is not None}
            if event["event"] == "ack" and event["refs"] != refs:
                raise ValueError(f"seed {seed} inconsistent acknowledgment")
        if events[-1]["verified_refs"] != refs:
            raise ValueError(f"seed {seed} lost acknowledged refs")
        totals["acknowledged_pushes"] += pushes
        totals["payload_bytes"] += events[-1]["payload_bytes"]
        totals["recovery_ms"] += events[-1]["recovery_ms"]
    return dict(totals, first=first, crashes=runs, last=seeds[-1])


def qualify(cli, server, first, runs, output):
    def fingerprint(path):
        with path.open("rb") as binary:
            return hashlib.file_digest(binary, "sha256").hexdigest()

    builds = dict(crab_sha256=fingerprint(cli), server_sha256=fingerprint(server))
    with output.open("x", encoding="utf-8") as log:
        for seed in range(first, first + runs):
            def emit(event, **fields):
                record = dict(seed=seed, case=CASES[seed % len(CASES)], event=event, **fields)
                print(json.dumps(record, sort_keys=True), file=log, flush=True)

            emit("start", **builds)
            try:
                with tempfile.TemporaryDirectory() as directory:
                    hosted = partial(hosted_round_trip, recovery=partial(crash, seed, emit))
                    rustfs(Path(directory), cli, server, hosted=hosted)
            except Exception as error:
                emit("fail", error=type(error).__name__)
                raise
            print(f"seed {seed} passed", flush=True)
    with output.open(encoding="utf-8") as log:
        totals = summarize(map(json.loads, log), first, runs)
    print(json.dumps(dict(totals, **builds), sort_keys=True))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("crab", type=Path)
    parser.add_argument("server", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--first", type=int, default=0)
    parser.add_argument("--runs", type=int, default=100)
    args = parser.parse_args()
    if args.runs < 1 or args.first < 0:
        parser.error("require positive run count and nonnegative first seed")
    qualify(args.crab.resolve(strict=True), args.server.resolve(strict=True),
            args.first, args.runs, args.output)
