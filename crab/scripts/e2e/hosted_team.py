"""Measure hosted catalog writes and incremental Git transfers with independent checkouts."""

from concurrent.futures import ThreadPoolExecutor
import random
import time


def exercise_team(home, run, cli, recover=None):
    writer = home / "writer"
    # Exceed both four-slot limits in the burst test. Keep the recovery
    # test at capacity to isolate the cost of losing the owner.
    readers = [home / f"reader-{n}" for n in range(4 if recover else 8)]

    def measure(label, action):
        started = time.monotonic()
        result = action()
        print(f"{label} took {time.monotonic() - started:.2f}s", flush=True)
        return result

    def git(*args, cwd=writer):
        return run("git", *args, cwd=cwd).strip()

    def commit(number):
        (writer / "log").write_text(str(number))
        git("add", "-A")
        git("commit", "-m", f"Batch {number}")
        return git("rev-parse", "HEAD")

    def sync(label, expected, *command):
        def update(root):
            run(*command, cwd=root)
            assert git("rev-parse", "origin/main", cwd=root) == expected
            if "pull" in command:
                assert git("rev-parse", "HEAD", cwd=root) == expected

        with ThreadPoolExecutor(max_workers=len(readers)) as pool:
            measure(label, lambda: list(pool.map(update, readers)))

    cli("auth", "setup-git")
    repo = "engineering/scale"
    created = cli("repo", "create", repo, "--private")
    cli("repo", "create", "engineering/tools", "--private")
    measure("Edit", lambda: cli("repo", "edit", repo, "--description", "team"))
    cli("repo", "clone", repo, writer.name)
    git("symbolic-ref", "HEAD", "refs/heads/main")
    # The fanout matters. A one-file edit must not download every sibling blob.
    for n in range(500):
        (writer / f"f{n}").write_bytes(random.Random(n).randbytes(8192))
    first = commit(0)
    measure("Initial push", lambda: git("push", "-u", "origin", "main"))
    assert git("ls-remote", "origin", "refs/heads/main") == first + b"\trefs/heads/main"
    for root in readers:
        git("clone", created["cloneUrl"], root.name, cwd=home)

    if recover:
        recover(writer, first)
        assert cli("repo", "view", repo)["description"] == "team"
    sync("Unchanged fetch", first, "git", "fetch", "origin")
    second = commit(1)
    measure("Crab push", lambda: run("crab", "push", "origin", "main", cwd=writer))
    sync("Incremental fetch", second, "git", "fetch", "origin")
    for root in readers:
        assert git("rev-parse", "HEAD", cwd=root) == first
    third = commit(2)
    measure("Git push", lambda: git("push"))
    sync("Git pull", third, "git", "pull", "--ff-only")
    last = commit(3)
    measure("Crab push", lambda: run("crab", "push", "origin", "main", cwd=writer))
    sync("Crab pull", last, "crab", "pull")
    sync("Unchanged Crab fetch", last, "crab", "fetch")
    for root in readers:
        assert (root / "log").read_text() == "3"
        assert git("status", "--porcelain", cwd=root) == b""
        git("fsck", "--strict", cwd=root)
