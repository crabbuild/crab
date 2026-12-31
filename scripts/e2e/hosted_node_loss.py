"""Push, fetch and clone while nodes die, stop and freeze. Then look for every acknowledged commit."""

from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import json
import re
import signal
import subprocess
import threading
import time

WRITERS = 6
READERS = 2
# Covers a frozen owner, the expiry of its lease and the replay of its log.
RECOVERY_SECONDS = 120


def cause(stderr):
    """Name why Git gave up, without the address or any reply text that could hold a credential."""
    assert b"did not send all necessary objects" not in stderr, "A fetch lacks objects"
    if status := re.search(rb"(?:returned error: |HTTP )(\d{3})", stderr):
        return f"HTTP {status[1].decode()}"
    if rejected := re.search(rb"\[(?:remote )?rejected\][^(]*\(([^)]*)\)", stderr):
        return f"rejected: {rejected[1].decode()}"
    return "connection"


def survive_node_loss(home, client, cli, nodes, node, rejoin):
    """`node(n)` is the process of a node, and `rejoin(n)` starts it again on its own disk.

    An acknowledged push can lie on the disks of the nodes alone. So the last loss takes
    all of them at once, while the clients push.
    """
    cli("auth", "setup-git")
    url = cli("repo", "create", "nodes", "--private")["cloneUrl"]
    lock = threading.Lock()
    done = threading.Event()
    acknowledged = {}
    pushed = [time.monotonic()]
    failures, reads = Counter(), Counter()

    def git(*args, cwd=home):
        return subprocess.run(["git", *args], cwd=cwd, env=client, capture_output=True,
                              check=True, timeout=180).stdout.decode()

    def ask(*args, cwd=home):
        """Repeat a request until the server answers it, as a person or a pipeline would."""
        deadline = time.monotonic() + RECOVERY_SECONDS
        while True:
            try:
                return git(*args, cwd=cwd)
            except subprocess.CalledProcessError as error:
                failures[f"{args[0]}: {cause(error.stderr)}"] += 1
                assert time.monotonic() < deadline, (args[0], error.stderr[-300:])
                time.sleep(0.2)

    def commit(root, number, count):
        (root / f"file-{count % 50}").write_text(f"{number} {count}\n" * 20)
        git("add", "--all", cwd=root)
        git("commit", "--quiet", "--message", f"{number} {count}", cwd=root)
        return git("rev-parse", "HEAD", cwd=root).strip()

    def write(number):
        root = home / f"writer-{number}"
        ask("clone", "--quiet", url, root.name)
        branch, count = root.name, 0
        while not done.is_set():
            count += 1
            oid = commit(root, number, count)
            # Some pushes also start a branch at the commit that they add.
            names = [branch, f"{branch}-topic-{count}"] if count % 5 == 0 else [branch]
            ask("push", "--quiet", "origin", *(f"HEAD:refs/heads/{name}" for name in names), cwd=root)
            with lock:
                pushed.append(time.monotonic())
                for name in names:
                    acknowledged.setdefault(name, []).append(oid)

    def advertised(root):
        lines = git("for-each-ref", "--format=%(refname:lstrip=2) %(objectname)", "refs/heads", cwd=root)
        return dict(line.split() for line in lines.splitlines())

    def read(number):
        root = home / f"reader-{number}.git"
        ask("clone", "--quiet", "--mirror", url, root.name)
        while not done.is_set():
            with lock:
                expected = {name: commits[-1] for name, commits in acknowledged.items()}
            ask("fetch", "--quiet", "origin", cwd=root)
            # A push that was acknowledged before a fetch started belongs to its answer.
            tips = advertised(root)
            for name, oid in expected.items():
                if tips.get(name) != oid:
                    git("merge-base", "--is-ancestor", oid, tips[name], cwd=root)
            reads["fetches"] += 1
            if reads["fetches"] % 10 == 0:
                copy = home / f"clone-{number}-{reads['fetches']}"
                ask("clone", "--quiet", "--depth", "1", url, copy.name)
                git("fsck", "--strict", cwd=copy)
                reads["clones"] += 1

    def verify(name):
        root = home / name
        ask("clone", "--quiet", "--mirror", url, name)
        git("fsck", "--strict", cwd=root)
        tips = advertised(root)
        assert tips.keys() == {"main", *acknowledged}
        for branch, commits in acknowledged.items():
            assert tips[branch] == commits[-1], branch
            assert set(git("rev-list", branch, cwd=root).split()).issuperset(commits), branch

    def keep_running(number):
        """Start a node again whenever it ends, as a deployment does."""
        while not done.is_set():
            if node(number).poll() is not None:
                rejoin(number)
            time.sleep(0.2)

    def lose(numbers, how):
        victims = [node(number) for number in numbers]
        for victim in victims:
            victim.send_signal(dict(killed=signal.SIGKILL, stopped=signal.SIGTERM, frozen=signal.SIGSTOP)[how])
        if how == "frozen":
            # Longer than a lease. The node has to find out that others own its data now, and end.
            time.sleep(15)
            for victim in victims:
                victim.send_signal(signal.SIGCONT)
        for victim in victims:
            victim.wait(timeout=60)

    seed = home / "seed"
    git("init", "--quiet", "--initial-branch", "main", seed.name)
    commit(seed, "seed", 0)
    ask("push", "--quiet", url, "main", cwd=seed)

    every = tuple(range(nodes))
    losses = [((number,), how) for how in ("killed", "stopped", "frozen") for number in every]
    losses += [(every, "killed")] * 2
    with ThreadPoolExecutor(WRITERS + READERS + nodes) as pool:
        work = [pool.submit(write, n) for n in range(WRITERS)] + [pool.submit(read, n) for n in range(READERS)]
        work += [pool.submit(keep_running, number) for number in every]
        try:
            for numbers, how in losses:
                time.sleep(3)
                started = time.monotonic()
                lose(numbers, how)
                # Every node is back and every client works again before the next loss.
                ready = time.monotonic()
                while any(node(number).poll() is not None for number in every) or not any(
                    moment > ready for moment in pushed[-WRITERS:]
                ):
                    if failed := [task for task in work if task.done()]:
                        failed[0].result()
                    assert time.monotonic() < ready + RECOVERY_SECONDS, (how, numbers)
                    time.sleep(0.05)
                moments = [started, *(moment for moment in pushed if moment > started)]
                gap = max(after - before for before, after in zip(moments, moments[1:]))
                print(json.dumps(dict(nodes=numbers, how=how, longest_wait_s=round(gap, 1))), flush=True)
        finally:
            done.set()
        for task in work:
            task.result()

    verify("mirror.git")
    print(json.dumps(dict(pushes=len(pushed) - 1, branches=len(acknowledged), **reads, repeated=failures)),
          flush=True)
