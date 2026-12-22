"""Exercise format-2 linked heads and deferred compaction on a private RustFS."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import fcntl
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time

from run_concurrent_push_smoke import RequestCountingProxy
from run_serverless_git_rustfs import main


def qualify(root, env):
    prefix = "repositories/team/linked"
    meter = RequestCountingProxy(env["AWS_ENDPOINT_URL"], f"crab-test/{prefix}")
    meter.trace_paths = True
    meter.start()
    try:
        env.update(AWS_ENDPOINT_URL=meter.url, AWS_ENDPOINT_URL_S3=meter.url)
        exercise(root, prefix, meter, env)
    finally:
        meter.close()


def exercise(root, prefix, meter, env):
    writer = root / "writer"
    remote = f"crab://crab-test/{prefix}"

    def run(*args, cwd=writer, reject=False):
        result = subprocess.run(args, cwd=cwd, env=env, capture_output=True, timeout=180)
        if result.returncode < 0 or bool(result.returncode) != reject:
            message = result.stderr.decode(errors="replace")
            for key in ("AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"):
                message = message.replace(env[key], "[redacted]")
            raise RuntimeError(f"{args[:3]} exited {result.returncode} {message}")
        return result.stdout.strip()

    def edit(message):
        (writer / "note").write_text(message)
        run("git", "add", "note")
        run("git", "commit", "-m", message)
        return run("git", "rev-parse", "HEAD")

    def tip():
        return run("git", "ls-remote", "origin", "refs/heads/main").split()[0]

    def handoff(reverse=False, generation=None):
        source = ("s3://crab-test", prefix)
        destination = ("s3://crab-test/repositories", prefix.removeprefix("repositories/"))
        if reverse:
            source, destination = destination, source
        phase = ["activate", "--generation", generation] if generation else ["prepare"]
        result = run("crab", "storage", "copy-content", "--from-root", source[0],
                     "--from-prefix", source[1], "--to-root", destination[0],
                     "--to-prefix", destination[1], "--live", *phase, "--json")
        report = json.loads(result)["data"]
        assert report["lfs_objects"] == sum(name.endswith(".lfs") for name in files)
        assert report["lfs_uploaded"] == 0 and report["xet_objects"] > 0
        if not reverse:
            assert report["xet_created"] > 0
        expected = "repositories/.crab" if reverse != bool(generation) else ".crab"
        assert report["active_root"] == expected and report["generation"] != generation
        return report["generation"]

    run("aws", "--endpoint-url", meter.url, "s3api", "create-bucket", "--bucket", "crab-test", cwd=root)
    run("git", "init", "-b", "main", "writer", cwd=root)
    run("crab", "configure", remote, "--provider", "s3", "--track", "*.bin")
    run("git", "config", "--local", "crab.directRefGrants", "true")
    run("git", "lfs", "install", "--local", "--skip-repo")
    run("git", "lfs", "track", "*.lfs")
    files = {}
    push = ["crab", "push", "origin", "main"]

    def publish_files(label):
        for ext, tool, marker in (("bin", "crab", b"https://crab.build"),
                                  ("lfs", "git", b"https://git-lfs")):
            name = f"{label}.{ext}"
            files[name] = os.urandom(2 << 20)
            (writer / name).write_bytes(files[name])
            run(tool, "add", name)
            assert run("git", "show", f":{name}").startswith(b"version " + marker)
        oid = edit(label)
        run(*push)
        return oid

    run("git", "add", "crab.toml", ".gitattributes")
    seed = publish_files("seed")

    upgrade = ["crab", "recover", "history", "upgrade-format", "--json"]
    # A read replica must not be stranded by a primary-only format change.
    project = writer / "crab.toml"
    original = project.read_text()
    project.write_text(original + f"""
[replication]
primary = "{remote}"
[[replication.replicas]]
name = "west"
provider = "s3"
url = "s3://replica-bucket/team/linked"
region = "us-west-2"
""")
    before = meter.snapshot()["requests"]
    for flags in ([], ["--apply"]):
        error = json.loads(run(*upgrade, *flags, reject=True))["error"]
        assert error["code"] == "CRAB-E0050" and "upgrade-format" in error["message"]
    assert meter.snapshot()["requests"] == before
    project.write_text(original)
    preview = json.loads(run(*upgrade))["data"]
    assert (preview["format"], preview["target_format"]) == (2, 2)
    applied = json.loads(run(*upgrade, "--apply"))["data"]
    assert applied["format"] == 2 and preview["repository_id"] == applied["repository_id"]
    assert preview["ref_epoch"] == applied["ref_epoch"] and tip() == seed
    print("Verified format 2 and idempotent upgrade with Xet and LFS")

    generation = handoff()
    # Activation must catch up the large objects added after preparation.
    publish_files("during")
    edit("register")
    run(*push)
    # Start the burst at the checkpoint boundary, after the grant and file uploads.
    run("crab", "repack", "--json")
    sizes = []
    burst = meter.snapshot(include_paths=False)
    # Cross the old fold and frontier limits, then trigger a background pass.
    for i in range(128):
        last = edit(f"update {i}")
        before = meter.snapshot(include_paths=False)
        run(*push)
        delta = meter.delta(before, meter.snapshot(include_paths=False))
        assert delta["classes"] == {"v2/root:get": 1, "v2/refs:get": 1,
                                    "v2/capsules:put": 1, "v2/refs:put": 1}, delta
        sizes.append(delta["class_request_body_bytes"]["v2/refs:put"])
    assert 0 < min(sizes) <= max(sizes) <= 4096
    print(f"{len(sizes)} one-shot pushes used four calls each, largest head {max(sizes)} bytes")

    # Observe the worker through the proxy. Polling storage here changes
    # the request budget and can interfere with reader admission.
    idle = meter.snapshot(include_paths=False)
    deadline = time.monotonic() + 180
    while time.monotonic() < deadline:
        time.sleep(0.5)
        if not any(call["category"] == "v2/root" and call["operation"] == "put"
                   and call["status"] == 200 for call in meter.paths_since(idle["path_count"])):
            continue
        # The worker holds this lock through the last lease release. Counting
        # only through the root PUT would miss storage calls during cleanup.
        with (writer / ".git/crab-repack.lock").open("rb") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                continue
    else:
        raise RuntimeError("No completed background checkpoint after the push burst")
    for name, start, end in (("Foreground", burst, idle),
                             ("Background", idle, meter.snapshot(include_paths=False))):
        cost = meter.delta(start, end)
        print(name, cost["operations"], "bytes sent/received",
              cost["request_body_bytes"], cost["response_body_bytes"])
    plan = json.loads(run("crab", "maintenance", "plan", "--json"))["data"]
    assert plan["pending_upper_bound"] == 0 and tip() == last
    print("Automatic checkpoint preserved the tip")

    def race(command, action):
        # Hold the immutable upload response so the stale writer has read
        # the exact old head but cannot yet issue its conditional replacement.
        meter.arm_ref_journal_gate("prepared-head")
        with ThreadPoolExecutor(max_workers=1) as pool:
            paused = pool.submit(run, *command, reject=True)
            try:
                assert meter.wait_for_ref_journal_gate(30)
                action()
                assert not paused.done()
                cursor = meter.snapshot(include_paths=False)["path_count"]
            finally:
                meter.release_ref_journal_gate()
            paused.result()
            assert any(call["category"] == "v2/refs" and call["operation"] == "put"
                       and call["status"] == 412 for call in meter.paths_since(cursor))

    losing = run("git", "commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "competing").decode()
    winning = edit("winner")
    race(["crab", "push", "origin", f"{losing}:refs/heads/main"], lambda: run(*push))
    assert tip() == winning
    gc = ["crab", "gc", "--scope", "repo", "--force", "--yes"]
    updated = edit("after sweep")
    race(push, lambda: run(*gc))
    assert tip() == winning
    run(*push)
    assert tip() == updated
    print("Competing publication and GC rejected stale writers, retry succeeded")

    final = edit("after reverse handoff")
    race(push, lambda: handoff(generation=generation))
    run(*push, reject=True)
    handoff(reverse=True, generation=handoff(reverse=True))
    assert tip() == updated
    run(*push)
    repack = json.loads(run("crab", "repack", "--json"))["data"]
    assert repack["packs_after"] < repack["packs_before"], repack
    run(*gc)
    assert tip() == final
    assert not meter.snapshot(include_paths=False)["proxy_errors"]
    print("Verified forward and reverse storage handoff, explicit checkpoint and repository GC")

    shutil.rmtree(writer)
    home = root / "fresh-home"
    home.mkdir()
    env["HOME"] = str(home)
    reader = root / "reader"
    run("crab", "clone", "--no-lazy", "--branch", "main", remote, "reader", cwd=root)
    if any((reader / path).read_bytes() != data for path, data in files.items() if path.endswith(".lfs")):
        run("crab", "lfs", "pull", cwd=reader)
    for path, data in files.items():
        assert (reader / path).read_bytes() == data, path
    assert run("git", "rev-parse", "HEAD", cwd=reader) == final
    run("git", "fsck", "--strict", "--full", cwd=reader)
    print("Cold recovery verified Git, native Xet and Git LFS")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("This test requires Python assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("crab", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        main(Path(directory), args.crab.resolve(strict=True), standalone=qualify)
