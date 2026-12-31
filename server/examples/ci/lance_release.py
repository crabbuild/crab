"""Prepare a one-commit release PR without modifying the active branch or checkout."""

import argparse
import hashlib
import json
import os
import re
import subprocess
from pathlib import Path

SUITE = ".crab/retrieval.json"
MAX_POLICY = 4 << 20


def git(repo, *args):
    # Only inspect an operator-managed object database. No candidate checkout,
    # replacement refs, external filters, network fetches or CI tokens.
    env = {k: v for k, v in os.environ.items() if not k.startswith(("GIT_", "CRAB_"))}
    env["GIT_NO_LAZY_FETCH"] = "1"
    return subprocess.run(
        ["git", "--no-replace-objects", "-C", repo, *args],
        env=env,
        check=True,
        capture_output=True,
        timeout=30,
        stdin=subprocess.DEVNULL,
    ).stdout


def oid(value):
    if not re.fullmatch("[0-9a-f]{40}", value):
        raise ValueError("Expected a full commit or tree ID")
    return value


def tree(repo, commit):
    if git(repo, "cat-file", "-t", oid(commit)) != b"commit\n":
        raise ValueError("Expected a commit")
    return oid(git(repo, "rev-parse", commit + "^{tree}").decode().strip())


def suite(repo, base, candidate):
    entry = git(repo, "ls-tree", oid(base), "--", SUITE)
    if not entry.startswith(b"100644 blob ") or entry != git(
        repo, "ls-tree", oid(candidate), "--", SUITE
    ):
        raise ValueError("A release must retain the reviewed suite")
    blob = oid(entry.split()[2].decode())
    if int(git(repo, "cat-file", "-s", blob)) > MAX_POLICY:
        raise ValueError("Suite exceeds 4 MiB")
    return git(repo, "cat-file", "blob", blob)


def previous(repo, base):
    return oid(git(repo, "rev-parse", "--verify", oid(base) + "^1").decode().strip())


def proposal(repo, base, source, action):
    target = tree(repo, source)
    if target == tree(repo, base):
        raise ValueError("Release tree unchanged")
    if action == "rollback" and source != previous(repo, base):
        raise ValueError("Rollback must restore the prior release")
    if action not in ("promote", "rollback"):
        raise ValueError("Unknown release action")
    digest = hashlib.sha256(suite(repo, base, source)).hexdigest()
    message = f"Lance {action} {source}\n\nSuite-SHA256: {digest}\n"
    return target, message


def prepare(repo, base, source):
    action = "promote" if source else "rollback"
    source = source or previous(repo, base)
    target, message = proposal(repo, base, source, action)
    candidate = oid(
        git(repo, "commit-tree", target, "-p", base, "-m", message).decode().strip()
    )
    branch = "crab-release/" + candidate
    git(repo, "update-ref", "refs/heads/" + branch, candidate, "0" * 40)
    return {
        "branch": branch,
        "base": base,
        "candidate": candidate,
        "tree": target,
        "source": source,
        "action": action,
    }


def verify(repo, base, candidate):
    # A divergent candidate could merge into a tree the runner never evaluated.
    if int(git(repo, "cat-file", "-s", oid(candidate))) > 65536:
        raise ValueError("Release commit too large")
    headers, message = git(repo, "cat-file", "commit", candidate).split(b"\n\n", 1)
    parents = [line[7:] for line in headers.splitlines() if line.startswith(b"parent ")]
    if parents != [oid(base).encode()]:
        raise ValueError("Release parent changed")
    _, action, source = message.decode().splitlines()[0].split()
    target, expected = proposal(repo, base, source, action)
    if message != expected.encode() or tree(repo, candidate) != target:
        raise ValueError("Release does not match selected snapshot")
    return {"source": source, "action": action, "tree": target}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=Path, default=Path.cwd())
    parser.add_argument("--base", required=True)
    choice = parser.add_mutually_exclusive_group(required=True)
    choice.add_argument("--promote", metavar="SOURCE_SHA")
    choice.add_argument("--rollback", action="store_true")
    args = parser.parse_args()
    try:
        print(json.dumps(prepare(args.repo, args.base, args.promote)))
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        parser.exit(1, f"Cannot prepare release. {error}\n")
