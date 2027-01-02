"""Measure capsule reads across process restarts and direct Git visibility after SIGKILL."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from functools import partial
import json
from pathlib import Path
import random
import subprocess
import tempfile
import time
from urllib.parse import urlsplit

from benchmark_hosted_git import counted_storage
from hosted_git import hosted_round_trip, isolated_client
from run_serverless_git_rustfs import main


class Origin:
    def __init__(self):
        self.counts = Counter()
        self.ref_puts = []
        self.spans = []

    def http(self, event):
        if event["request"]["uri"].endswith("/git-upload-pack"):
            self.counts["upload_pack"] += 1

    def storage(self, event, method):
        path = urlsplit(event["request"]["uri"]).path
        if "/v2/capsules/" in path and method in ("GET", "RANGE"):
            self.counts["capsule_bytes"] += event["size"]
            self.counts["capsule_" + method] += 1
            if event["status"] in (200, 206):
                # Response lengths account for a range clipped at the end of a capsule.
                span = event["resp_headers"].get("Content-Range", ["bytes 0-"])[0]
                start = int(span.split()[1].split("-")[0])
                self.spans.append((hash(path), start, start + event["size"]))
        if method == "PUT":
            if "/v2/refs/" in path and 200 <= event["status"] < 300:
                self.ref_puts.append(time.monotonic())
            if "/generated-packs/" in path:
                self.counts["generated_bytes"] += event["bytes_read"]
            if "git-read-admission" in path:
                self.counts["admission_puts"] += 1

    def repeated_bytes(self, offset):
        ends = Counter()
        repeated = 0
        for capsule, start, end in sorted(self.spans[offset:]):
            repeated += max(0, min(ends[capsule], end) - start)
            ends[capsule] = max(ends[capsule], end)
        return repeated


def hosted(root, env, binary, *, scenario, run_client, require_published, push_rounds):
    trace = Origin()
    env["TOKIO_WORKER_THREADS"] = "2"

    def exercise(root, env, browser, credential, restart):
        home, client = isolated_client(root, env)

        def run(*args, direct=False, data=None):
            result = run_client(args, input=data, capture_output=True, timeout=120,
                                env=env if direct else client, cwd=root if direct else home)
            if result.returncode:
                raise RuntimeError(f"{args[0]} {args[1]} failed with exit {result.returncode}")
            return result.stdout.decode().strip()

        def measure(name, count, action):
            before, extra = traffic.counts.copy(), trace.counts.copy()
            offset = len(trace.spans)
            start = time.monotonic()
            action()
            elapsed = round(1000 * (time.monotonic() - start))
            # Proxy records arrive asynchronously. Count concurrent maintenance as well.
            time.sleep(0.1)
            delta = traffic.counts - before
            fields = ("GET", "RANGE", "LIST", "HEAD", "PUT", "POST", "DELETE", "in_bytes", "out_bytes")
            print(json.dumps(dict(phase=name, clients=count, wall_ms=elapsed,
                                  repeated_capsule_bytes=trace.repeated_bytes(offset),
                                  **{key: delta[key] for key in fields}, **(trace.counts - extra))), flush=True)

        run("crab", "auth", "login", "--hostname", browser.host, "--with-token", data=credential["token"].encode())
        run("crab", "auth", "setup-git")
        repo = "alice/origin-cost"
        url = json.loads(run("crab", "repo", "create", repo, "--private", "--json"))["data"]["cloneUrl"]
        remote = f"crab://crab-test/repositories/browser-repositories/{browser.repository_id(repo)}"
        run("git", "init", "-b", "main", "writer")
        writer = home / "writer"

        def commit(text):
            (writer / "file").write_text(text)
            run("git", "-C", writer, "add", ".")
            run("git", "-C", writer, "commit", "-m", text)
            return run("git", "-C", writer, "rev-parse", "HEAD")

        def publish():
            run("git", "-C", writer, "push", url, "main")

        def direct_tip():
            return run("git", "ls-remote", remote, "refs/heads/main", direct=True)

        def await_origin(tip):
            deadline = time.monotonic() + 60
            while direct_tip() != f"{tip}\trefs/heads/main":
                if time.monotonic() > deadline:
                    raise AssertionError("Direct remote did not catch up")
                time.sleep(0.2)

        def check(directory, direct=False):
            run("git", "-C", directory, "fsck", "--strict", direct=direct)
            return run("git", "-C", directory, "rev-parse", "refs/heads/main", direct=direct)

        seed = commit("seed")
        publish()
        await_origin(seed)
        generator = random.Random(1729)
        for i in range(128):
            (writer / f"part-{i:03d}").write_bytes(generator.randbytes(128 * 1024))
        base = commit("16 MiB")
        publish()
        await_origin(base)
        for trial, count in enumerate((1, 4, 4, 1)):
            measure("restart", 0, lambda: restart(binary))
            time.sleep(1)
            for name, options in (("full", []), ("repeat", []), ("depth", ["--depth=1"])):
                targets = [f"{trial}-{name}-{i}.git" for i in range(count)]

                def clone(target):
                    run("git", "clone", "--bare", *options, url, target)

                with ThreadPoolExecutor(count) as pool:
                    measure(name, count, lambda: list(pool.map(clone, targets)))
                for target in targets:
                    assert check(target) == base
                    assert (home / target / "shallow").exists() == bool(options)

        tip = commit("small update")

        def offline():
            observed = set()
            for name in ("direct", "direct-repeat"):
                measure(name, 1, lambda: run("git", "clone", "--mirror", remote, name, direct=True))
                actual = check(name, direct=True)
                assert actual in (base, tip)
                observed.add(actual)
                print(json.dumps(dict(phase=name, acknowledged_tip_visible=actual == tip)), flush=True)
            if require_published:
                assert observed == {tip}, "ACK missing without server replay"
            assert len(observed) == 1, "Direct mirrors disagreed while all publishers were down"

        publish()
        restart(binary, after_crash=offline)
        run("git", "clone", "--mirror", url, "restored")
        assert check("restored") == tip
        await_origin(tip)
        print(json.dumps(dict(recovered=True)))

        for i in range(push_rounds):
            previous = tip
            tip = commit(f"update-{i}")
            offset = len(trace.ref_puts)
            start = time.monotonic()
            publish()
            ack = time.monotonic()
            assert run("git", "ls-remote", url, "refs/heads/main") == f"{tip}\trefs/heads/main"
            first = direct_tip()
            assert first in (f"{previous}\trefs/heads/main", f"{tip}\trefs/heads/main")
            if require_published:
                assert first.startswith(tip), "ACK preceded standalone visibility"
            await_origin(tip)
            # Use the successful conditional write as a timing proxy. The direct
            # OID check above is the proof. Proxy log ingestion can lag Git exit.
            time.sleep(0.1)
            writes = trace.ref_puts[offset:]
            assert len(writes) == 1, "Expected one isolated main head publication"
            print(json.dumps(dict(phase="push", wall_ms=round(1000 * (ack - start)),
                                  first_direct_current=first.startswith(tip),
                                  ref_put_ms=round(1000 * (writes[0] - start)),
                                  ref_put_after_exit_ms=[round(1000 * (writes[0] - ack))])), flush=True)

    with counted_storage(root, env, trace) as traffic:
        # Prove the counting proxy is listening before the first storage probe.
        probe = ["aws", "--endpoint-url", env["AWS_ENDPOINT_URL"], "s3api", "list-buckets"]
        deadline = time.monotonic() + 30
        while subprocess.run(probe, env=env, cwd=root, capture_output=True, timeout=10).returncode:
            if time.monotonic() > deadline:
                raise RuntimeError("RustFS did not answer through the counting proxy")
            time.sleep(0.2)
        hosted_round_trip(root, env, binary, benchmark=exercise, observe=traffic.observe, durability="bucket")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--require-published", action="store_true")
    parser.add_argument("--push-rounds", type=int, default=3)
    args = parser.parse_args()
    if not __debug__ or args.push_rounds < 1:
        parser.error("Require assertions and positive push rounds")
    probe = partial(hosted, require_published=args.require_published, push_rounds=args.push_rounds)
    with tempfile.TemporaryDirectory() as folder:
        main(Path(folder), (args.bin / "crab").resolve(strict=True),
             (args.bin / "crab-server").resolve(strict=True), hosted=probe)
