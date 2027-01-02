"""Crash all three nodes after a Git ACK and check recovery with empty or retained disks."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import nullcontext
from functools import partial
import hashlib
import json
from pathlib import Path
import random
import subprocess
import tempfile
import threading
import time
from urllib.parse import urlsplit

from benchmark_hosted_git import counted_storage
from hosted_git import hosted_round_trip, isolated_client
from run_concurrent_push_smoke import RequestCountingProxy
from run_serverless_git_rustfs import main


class MissingHead(RequestCountingProxy):
    """Reject just one ref PUT before it reaches storage, including all retries."""
    ref = "refs/heads/blocked"
    suffix = f"/v2/refs/heads/{ref.encode().hex()}.json"

    def __init__(self, upstream):
        super().__init__(upstream, "repositories")
        self.blocked = threading.Event()
        self.released = threading.Event()

    def consume_ref_journal_fault(self, method, path, phase, *, status=None):
        if (method == "PUT" and phase == "before-upstream"
                and urlsplit(path).path.endswith(self.suffix) and not self.released.is_set()):
            self.blocked.set()
            return True
        return False


def qualify(root, env, binary, *, scenario, run_client, durability, keep_disks, gap=False, count_storage=False):
    fault = MissingHead(env["AWS_ENDPOINT_URL"]) if gap else None

    def exercise(root, env, browser, credential, restart):
        home, client = isolated_client(root, env)

        storage = dict(env)

        def run(*args, data=None, direct=False):
            result = subprocess.run(args, input=data, cwd=home, env=storage if direct else client,
                                    capture_output=True, timeout=120)
            if result.returncode:
                raise RuntimeError(f"{args[0]} {args[1]} failed with exit {result.returncode}")
            return result.stdout

        def cli(*args, data=None):
            return json.loads(run("crab", *args, "--json", data=data))["data"]

        cli("auth", "login", "--hostname", browser.host, "--with-token", data=credential["token"].encode())
        cli("auth", "setup-git")
        repo = "alice/recovery"
        url = cli("repo", "create", repo, "--private")["cloneUrl"]
        identity = browser.repository_id(repo)
        run("git", "init", "-b", "main", "writer")

        def commit(body):
            (home / "writer" / "payload").write_bytes(body)
            run("git", "-C", "writer", "add", "payload")
            run("git", "-C", "writer", "commit", "-m", "Change payload")
            return run("git", "-C", "writer", "rev-parse", "HEAD").decode().strip()

        base = commit(b"initial\n")
        run("git", "-C", "writer", "push", url, "main")
        prefix = f"repositories/browser-repositories/{identity}"
        remote = f"crab://crab-test/{prefix}"

        def keys(path):
            listing = run("aws", "--endpoint-url", env["AWS_ENDPOINT_URL"], "s3api", "list-objects-v2",
                          "--bucket", "crab-test", "--prefix", path, "--output", "json", direct=True)
            return {obj["Key"] for obj in json.loads(listing).get("Contents", [])}

        def origin():
            lines = run("git", "ls-remote", "--refs", remote, direct=True).decode().splitlines()
            return {name: oid for oid, name in (line.split() for line in lines)}

        notes = "refs/notes/builds"
        expected = {"refs/heads/main": base}
        bodies = {base: b"initial\n"}
        result = dict(durability=durability or "default", keep_disks=keep_disks, nodes=3, pushes=0, base=base)

        def offline():
            # Each crash gets a new CLI home. No server replay, hosted credentials
            # or cached objects from another snapshot can satisfy these checks.
            clone = f"direct-{result['pushes']}"
            fresh = root / f"{clone}-home"
            fresh.mkdir()
            storage["HOME"] = str(fresh)
            observed = origin()
            assert observed == expected, "Standalone helper missed an acknowledged ref"
            run("crab", "clone", "--no-lazy", remote, clone, direct=True)
            if notes in expected:
                # A normal clone only fetches heads and tags.
                run("git", "-C", clone, "fetch", "origin", f"{notes}:{notes}", direct=True)
                note = run("git", "-C", clone, "notes", "--ref=builds", "show", "HEAD", direct=True)
                assert note == b"verified build\n"
            run("git", "-C", clone, "fsck", "--strict", direct=True)
            for name, oid in expected.items():
                local = name.replace("refs/heads/", "refs/remotes/origin/")
                actual = run("git", "-C", clone, "rev-parse", local, direct=True)
                assert actual.decode().strip() == oid, name
            for oid, body in bodies.items():
                assert run("git", "-C", clone, "show", f"{oid}:payload", direct=True) == body
            if "refs/tags/verified" in expected:
                peeled = run("git", "-C", clone, "rev-parse", "verified^{}", direct=True)
                assert peeled.decode().strip() == expected["refs/heads/main"]
            assert (home / clone / "payload").read_bytes() == bodies[expected["refs/heads/main"]]
            result.update(offline_refs=observed, offline_fsck=True, verified_payloads=len(bodies))
            print(json.dumps(result), flush=True)
            if fault:
                fault.released.set()

        def recover(count=1):
            result["pushes"] += count
            result["acknowledged"] = expected["refs/heads/main"]
            result.pop("startup_ms", None)
            try:
                result["startup_ms"] = restart(binary, after_crash=offline, keep_disks=keep_disks)
            except RuntimeError as error:
                records = [key for key in keys("repositories/.crab/cellar/log/") if key.endswith(".loss.json")]
                result["loss_records"] = len(records)
                blocked = 0
                for key in records:
                    path = home / "loss.json"
                    run("aws", "--endpoint-url", env["AWS_ENDPOINT_URL"], "s3api", "get-object",
                        "--bucket", "crab-test", "--key", key, str(path), direct=True)
                    record = json.loads(path.read_bytes())
                    if record.get("recovery_blocked") is True and record.get("ensemble"):
                        blocked += 1
                result["blocked_fleet_epochs"] = blocked
                print(json.dumps(result), flush=True)
                if blocked:
                    raise RuntimeError(
                        "Cellule cannot verify the complete fleet log. Restore the original follower disks."
                    ) from error
                raise

        if fault:
            tree = run("git", "-C", "writer", "rev-parse", "HEAD^{tree}").strip().decode()
            fast = "refs/heads/independent"
            tips = {ref: run("git", "-C", "writer", "commit-tree", tree, "-p", base, "-m", ref).strip().decode()
                    for ref in (fault.ref, fast)}

            def push(ref):
                started = time.monotonic()
                run("git", "-C", "writer", "push", url, f"{tips[ref]}:{ref}")
                return round(1000 * (time.monotonic() - started), 3)

            expected[fast] = tips[fast]
            with ThreadPoolExecutor(2) as pool:
                slow = pool.submit(push, fault.ref)
                try:
                    assert fault.blocked.wait(30), "The slow push did not attempt its ref PUT"
                    later = pool.submit(push, fast)
                    try:
                        result["independent_ms"] = later.result(timeout=5)
                    except TimeoutError:
                        # Measure the batch barrier on the baseline and still check
                        # every success from the bucket before failing the regression.
                        fault.released.set()
                        result["independent_ms"] = later.result()
                        slow.result()
                        expected[fault.ref] = tips[fault.ref]
                        result["blocked_by_other_ref"] = True
                        recover(3)
                        raise AssertionError("Independent push waited for the blocked ref") from None
                    assert not slow.done(), "Blocked push ended before the crash"
                    result["blocked_by_other_ref"] = False
                    recover(2)
                finally:
                    fault.released.set()
                assert slow.exception() is not None, "Blocked push reported success"
            # The new owner must recover the unacknowledged decision without
            # replacing the already acknowledged branch or changing its history.
            run("git", "clone", "--mirror", url, "restored")
            run("git", "-C", "restored", "fsck", "--strict")
            restored = origin()
            assert restored == expected | tips
            for ref, oid in restored.items():
                assert run("git", "-C", "restored", "rev-parse", ref).strip().decode() == oid
            print(json.dumps(dict(restored_refs=restored, pending_replayed=True)), flush=True)
            return

        recover()
        issue = cli("issue", "create", "-R", repo, "-t", "Recovery evidence")
        generator = random.Random(42)
        # Check a pre-uploaded leaf, a small successor, a deletion and an annotated tag.
        for size in (2 * 1024 * 1024, 1024):
            body = generator.randbytes(size)
            head = commit(body)
            run("git", "-C", "writer", "push", url, "main")
            expected["refs/heads/main"] = head
            bodies[head] = body
            recover()
        run("git", "-C", "writer", "push", url, "HEAD:refs/heads/temporary")
        expected["refs/heads/temporary"] = head
        recover()

        # Each branch has a different commit. Compare client OIDs even if the
        # server grouped them, and keep the exact history across supersession.
        tree = run("git", "-C", "writer", "rev-parse", "HEAD^{tree}").decode().strip()

        def branch(number):
            ref = f"refs/heads/worker-{number}"
            oid = run("git", "-C", "writer", "commit-tree", tree, "-p", head, "-m", ref).decode().strip()
            run("git", "-C", "writer", "push", url, f"{oid}:{ref}")
            return ref, oid

        with ThreadPoolExecutor(4) as pool:
            expected.update(pool.map(branch, range(4)))
        recover(4)
        payload = generator.randbytes(65536)
        tip = commit(payload)
        bodies[tip] = payload
        run("git", "-C", "writer", "tag", "-a", "verified", "-m", "Atomic release")
        tag = run("git", "-C", "writer", "rev-parse", "verified").decode().strip()
        expected.update({"refs/heads/main": tip, "refs/tags/verified": tag})
        del expected["refs/heads/temporary"]
        run("git", "-C", "writer", "push", "--atomic", url, "main", "refs/tags/verified",
            ":refs/heads/temporary")
        recover()

        # The notes namespace goes through direct publication.
        run("git", "-C", "writer", "notes", "--ref=builds", "add", "-m", "verified build", "HEAD")
        expected[notes] = run("git", "-C", "writer", "rev-parse", notes).decode().strip()
        run("git", "-C", "writer", "push", url, notes)
        started = time.monotonic()
        recover()
        run("git", "clone", url, "restored")
        result["ack_to_clone_s"] = round(time.monotonic() - started, 3)
        assert cli("issue", "view", str(issue["number"]), "-R", repo)["title"] == "Recovery evidence"
        assert origin() == expected
        for name in ("restored", f"direct-{result['pushes']}"):
            run("git", "-C", name, "fsck", "--strict")
            for revision, oid in (("HEAD", tip), ("HEAD^", head), ("refs/tags/verified", tag)):
                assert run("git", "-C", name, "rev-parse", revision).decode().strip() == oid
            assert (home / name / "payload").read_bytes() == payload
        result.update(restored_refs=expected, issue_verified=True, fsck=["https", "crab"],
                      payload_sha256=hashlib.sha256(payload).hexdigest())
        print(json.dumps(result), flush=True)

    env["TOKIO_WORKER_THREADS"] = "2"
    if fault:
        fault.start()
        env.update(AWS_ENDPOINT_URL=fault.url, AWS_ENDPOINT_URL_S3=fault.url)
    try:
        with counted_storage(root, env) if count_storage else nullcontext() as traffic:
            hosted_round_trip(root, env, binary, benchmark=exercise, nodes=3, disk_gib=20, durability=durability,
                              observe=traffic.observe if traffic else None)
        if traffic:
            keys = ("GET", "RANGE", "HEAD", "LIST", "PUT", "POST", "DELETE", "in_bytes", "out_bytes")
            print(json.dumps(dict(recovery_traffic={key: traffic.counts[key] for key in keys})), flush=True)
    finally:
        if fault:
            fault.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--object-store", choices=("rustfs", "minio"), default="rustfs")
    parser.add_argument("--count-storage", action="store_true",
                        help="Route S3 through the benchmark counting proxy for the entire drill")
    parser.add_argument("--durability", choices=["bucket", "fleet"],
                        help="Fleet recovery may block if the only copies were on follower disks")
    parser.add_argument("--keep-disks", action="store_true",
                        help="Restart on the original disks to check recovery from retained follower logs")
    parser.add_argument("--gap", action="store_true",
                        help="Crash while an earlier ref is unavailable and verify the later push offline")
    args = parser.parse_args()
    if not __debug__:
        parser.error("This test requires assertions")
    probe = partial(qualify, durability=args.durability, keep_disks=args.keep_disks, gap=args.gap,
                    count_storage=args.count_storage)
    with tempfile.TemporaryDirectory() as folder:
        main(Path(folder), (args.bin / "crab").resolve(strict=True),
             (args.bin / "crab-server").resolve(strict=True), hosted=probe, object_store=args.object_store)
