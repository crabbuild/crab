"""Crash all three nodes after a Git ACK and check recovery with empty or retained disks."""

import argparse
from functools import partial
import hashlib
import json
from pathlib import Path
import random
import subprocess
import tempfile
import time

from hosted_git import hosted_round_trip, isolated_client
from run_serverless_git_rustfs import main


def qualify(root, env, binary, *, scenario, run_client, durability, keep_disks):
    def exercise(root, env, browser, credential, restart):
        home, client = isolated_client(root, env)

        def run(*args, data=None, direct=False):
            result = subprocess.run(args, input=data, cwd=home, env=env if direct else client,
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

        initial = {"refs/heads/main": base}
        deadline = time.monotonic() + 30
        while origin() != initial:
            if time.monotonic() > deadline:
                raise AssertionError("The seed never reached the direct remote")
            time.sleep(0.2)

        issue = cli("issue", "create", "-R", repo, "-t", "Recovery evidence")
        capsules = keys(f"{prefix}/v2/capsules/")
        assert capsules
        payload = random.Random(42).randbytes(65536)
        tip = commit(payload)
        expected = {"refs/heads/main": tip, "refs/tags/verified": tip}
        result = dict(durability=durability or "default", keep_disks=keep_disks, nodes=3,
                      base=base, acknowledged=tip)

        def offline():
            # A ref that reached storage before SIGKILL cannot prove log replay.
            observed = origin()
            assert observed == initial, "Missed the interval before Git publication"
            result["offline_refs"] = observed
            result["new_capsules"] = len(keys(f"{prefix}/v2/capsules/") - capsules)
            assert result["new_capsules"] == 0, "Git payload reached the origin before the crash"
            print(json.dumps(result), flush=True)

        run("git", "-C", "writer", "push", "--atomic", url, "main", "HEAD:refs/tags/verified")
        started = time.monotonic()
        try:
            result["startup_ms"] = restart(binary, after_crash=offline, keep_disks=keep_disks)
            run("git", "clone", url, "restored")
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
        result["ack_to_clone_s"] = round(time.monotonic() - started, 3)
        assert cli("issue", "view", str(issue["number"]), "-R", repo)["title"] == "Recovery evidence"
        assert origin() == expected
        run("crab", "clone", "--no-lazy", remote, "direct", direct=True)
        for name in ("restored", "direct"):
            run("git", "-C", name, "fsck", "--strict")
            for revision, oid in (("HEAD", tip), ("HEAD^", base), ("refs/tags/verified", tip)):
                assert run("git", "-C", name, "rev-parse", revision).decode().strip() == oid
            assert (home / name / "payload").read_bytes() == payload
        result.update(restored_refs=expected, issue_verified=True, fsck=["https", "crab"],
                      payload_sha256=hashlib.sha256(payload).hexdigest())
        print(json.dumps(result), flush=True)

    env["TOKIO_WORKER_THREADS"] = "2"
    hosted_round_trip(root, env, binary, benchmark=exercise, nodes=3, disk_gib=20, durability=durability)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--durability", choices=["bucket", "fleet"],
                        help="Fleet recovery may block if the only copies were on follower disks")
    parser.add_argument("--keep-disks", action="store_true",
                        help="Restart on the original disks to check recovery from retained follower logs")
    args = parser.parse_args()
    if not __debug__:
        parser.error("This test requires assertions")
    probe = partial(qualify, durability=args.durability, keep_disks=args.keep_disks)
    with tempfile.TemporaryDirectory() as folder:
        main(Path(folder), (args.bin / "crab").resolve(strict=True),
             (args.bin / "crab-server").resolve(strict=True), hosted=probe)
