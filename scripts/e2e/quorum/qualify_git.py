"""Exercise bounded Git transactions and retained-disk recovery on real Raft voters."""

import argparse
import base64
import os
import shlex
import subprocess
import sys
from pathlib import Path

from compare import NODES, check, cluster, request, wait_until


def git(repo, *args, data=None, env=None):
    return subprocess.run(
        ["git", "-C", repo, *args],
        input=data,
        env=env,
        check=True,
        capture_output=True,
        timeout=45,
    ).stdout


def append(grant, push):
    return {
        "op": "append",
        "epoch": grant["epoch"],
        "authority": grant["authority"],
        "push": push,
    }


def pre_receive():
    # Git makes quarantined objects visible to the hook. Keep that environment
    # for pack-objects and leave this throwaway receiver local to the trial.
    edits = {}
    revs = []
    for line in sys.stdin:
        old, new, name = line.split()
        check(new != "0" * 40, "fixture does not delete refs")
        edits[name] = {"old": None if old == "0" * 40 else old, "new": new}
        revs.append(new)
        if old != "0" * 40:
            revs.append("^" + old)
    pack = git(
        ".",
        "pack-objects",
        "--stdout",
        "--revs",
        data=("\n".join(revs) + "\n").encode(),
    )
    check(0 < len(pack) <= 8192, "push exceeds inline qualification budget")
    port = int(os.environ["CRAB_LAB_PORT"])
    token = os.environ["CRAB_LAB_TOKEN"]
    grant = request(port, token, "git", {"op": "open"})
    push = {
        "sequence": grant["last"] + 1,
        "edits": edits,
        "pack": base64.b64encode(pack).decode(),
    }
    outcome = request(port, token, "git", append(grant, push))
    check(outcome == "applied", f"ref commit failed ({outcome})")


def restore(root, receipts, expected, contents):
    bare = root / "recovered.git"
    git(root, "init", "-q", "--bare", "--initial-branch=main", bare)
    for receipt in receipts:
        pack = base64.b64decode(receipt["pack"], validate=True)
        git(bare, "index-pack", "--stdin", "--strict", data=pack)
        commands = []
        for ref, edit in receipt["edits"].items():
            old = edit["old"] or "0" * 40
            commands.append(f"update {ref} {edit['new']} {old}\n")
        git(bare, "update-ref", "--stdin", data="".join(commands).encode())
    git(bare, "fsck", "--strict")
    check(git(bare, "show-ref") == expected, "restored branch or tag differs")
    clone = root / "clone"
    git(root, "clone", "--no-local", "-q", bare, clone)
    git(clone, "fsck", "--strict")
    check((clone / "data.bin").read_bytes() == contents, "checkout changed bytes")
    check(git(clone, "show", "v1:data.bin") == b"first\x00version", "tag changed bytes")


def qualify(lab, binary, root):
    with cluster(lab, binary, "raft-quorum", root) as (
        nodes,
        call,
        active,
        resume,
        hook_env,
    ):
        repo = root / "client"
        bare = root / "receive.git"
        git(root, "init", "-q", "--initial-branch=main", repo)
        git(root, "init", "-q", "--bare", "--initial-branch=main", bare)
        git(repo, "config", "user.name", "Quorum test")
        git(repo, "config", "user.email", "test@example.invalid")
        hook = bare / "hooks/pre-receive"
        hook.write_text(
            "#!/bin/sh\nexec "
            + shlex.join([sys.executable, str(Path(__file__).resolve()), "--hook"])
            + "\n"
        )
        hook.chmod(0o700)

        def publish(node, contents, tag=False):
            (repo / "data.bin").write_bytes(contents)
            git(repo, "add", "data.bin")
            git(repo, "commit", "-q", "-m", "change")
            if tag:
                git(repo, "tag", "-a", "v1", "-m", "first release")
            git(
                repo,
                "push",
                "-q",
                "--atomic",
                bare,
                "main",
                "--tags",
                env={**os.environ, **hook_env(node)},
            )

        def read(node, sequence):
            return call(node, "git", {"op": "load", "sequence": sequence})

        def open_repo(node):
            return call(node, "git", {"op": "open"})

        check(
            call(1, "git", {"op": "initialize"}) == "initialized",
            "repository bootstrap",
        )
        old = open_repo(1)
        check(open_repo(3)["epoch"] == old["epoch"], "epoch changed without a handoff")
        check(old["last"] == 0, "expected empty history")
        leader = active()
        publish(2, b"first\x00version", tag=True)
        nodes[leader].kill()
        nodes[leader].wait()
        live = [n for n in NODES if n != leader]
        wait_until(
            lambda: all(
                call(n, "convergence")["groups"][0]["leader"] in live for n in live
            ),
            "leader replacement",
        )
        first = read(live[0], 1)
        check(set(first["edits"]) == {"refs/heads/main", "refs/tags/v1"}, "atomic push")
        current = open_repo(live[0])
        check(current["epoch"] > old["epoch"], "old activation survived")
        print(
            "leader replaced, routing epochs",
            old["route"],
            current["route"],
            "owner epochs",
            old["epoch"],
            current["epoch"],
            flush=True,
        )
        check(call(live[0], "git", append(old, first)) == "replay", "lost reply")
        check(
            call(live[0], "git", append(old, dict(first, pack="different")))
            == "collision",
            "receipt identity",
        )
        # The first comparison passes. The second (existing tag) must fail
        # without changing main, otherwise the next real push cannot succeed.
        branch = "refs/heads/main"
        edits = dict(first["edits"])
        edits[branch] = {"old": edits[branch]["new"], "new": "1" * 40}
        stale = dict(first, sequence=2, edits=edits)
        check(
            call(live[1], "git", append(old, stale)) == "stale_owner",
            "old leader accepted",
        )
        check(
            call(live[1], "git", append(open_repo(live[0]), stale)) == "stale_ref",
            "stale compare",
        )
        foreign = open_repo(live[0])
        foreign["authority"]["issuer"][0] ^= 1
        check(
            call(live[1], "git", append(foreign, stale)) == "expired",
            "foreign deadline",
        )
        check(read(live[0], 2) is None, "rejected update committed")
        contents = b"second\x00version\xff"
        publish(live[1], contents)
        for node in live:
            nodes[node].kill()
        for node in live:
            nodes[node].wait()
        resume()
        expected = git(repo, "show-ref")
        second = read(1, 2)
        check(
            second["edits"]["refs/heads/main"]["old"]
            == first["edits"]["refs/heads/main"]["new"],
            "branch continuity",
        )
        for node in NODES:
            restored = open_repo(node)
            check(
                restored["last"] == 2 and restored["epoch"] > current["epoch"],
                "restart fence",
            )
            check(
                [read(node, i) for i in (1, 2)] == [first, second],
                "lost acknowledged receipt",
            )
        check(
            call(1, "git", append(current, dict(second, sequence=3))) == "stale_owner",
            "pre-restart activation accepted",
        )
        print("retained restart owner epoch", restored["epoch"], flush=True)
        restore(root, [read(2, i) for i in (1, 2)], expected, contents)
        publish(3, b"after restart")
        check(open_repo(1)["last"] == 3, "new push after restart")
        # Leave the current leader reachable. A ready HTTP listener cannot
        # authorize or acknowledge a new Git transaction without a majority.
        leader = active()
        before = git(bare, "show-ref")
        for n in NODES:
            if n != leader:
                nodes[n].kill()
                nodes[n].wait()
        try:
            publish(leader, b"minority")
        except subprocess.CalledProcessError as error:
            check(
                error.cmd[3] == "push" and b"quorum request failed" in error.stderr,
                "push failed outside the quorum call",
            )
        else:
            raise RuntimeError("one voter acknowledged a push")
        check(call(leader, "ready")["entities"] == 1, "last voter unreachable")
        check(git(bare, "show-ref") == before, "failed push changed receiver refs")
    check(nodes[leader].returncode == 0, "unclean shutdown")
    print(
        "PASS: atomic push, leader loss, stale fences, retained restart, clone and fsck, next push, minority refusal"
    )


if __name__ == "__main__":
    if sys.argv[1:] == ["--hook"]:
        try:
            pre_receive()
        except (TimeoutError, ConnectionError) as exc:
            sys.exit(f"quorum request failed: {exc}")
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("lab", type=Path)
        parser.add_argument("output", type=Path)
        parser.add_argument("--binary", type=Path)
        args = parser.parse_args()
        lab = args.lab.resolve()
        binary = (
            args.binary.resolve()
            if args.binary
            else lab / "target/lab/cellule-perf-raft"
        )
        root = args.output.resolve()
        os.environ.update(
            GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull, TMPDIR=str(root)
        )
        try:
            qualify(lab, binary, root)
        except subprocess.CalledProcessError as error:
            if error.stderr:
                sys.stderr.buffer.write(error.stderr)
            raise
