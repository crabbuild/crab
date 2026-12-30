"""Freeze the comparison used by both full checkouts of Linux CI."""

import json
import os
from pathlib import Path
import subprocess


def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()


def inputs(env):
    tested = env["GITHUB_SHA"]
    if git("rev-parse", "HEAD") != tested or git("rev-parse", "--is-shallow-repository") != "false":
        raise ValueError("expected the complete history of the tested commit")
    tree, *parents = git("show", "-s", "--format=%T %P", tested).split()
    event = env["GITHUB_EVENT_NAME"]
    if event == "pull_request":
        base = baseline = env["BASE_SHA"]
    elif event == "merge_group":
        base = baseline = env["GROUP_BASE_SHA"]
    else:
        base = env["EVENT_BEFORE"]
        if not base or base == "0" * 40:
            base = parents[0] if parents else None
        # A new checkout of main can already point at a later publication.
        baseline = tested if env["GITHUB_REF"] == "refs/heads/main" else git(
            "rev-parse", "--verify", "refs/remotes/origin/main^{commit}")
    for oid in (base, baseline):
        if oid is not None and git("rev-parse", "--verify", oid + "^{commit}") != oid:
            raise ValueError("missing comparison commit")
    flags = {name: env[name.upper() + "_SELECTED"] for name in ("rust", "web", "docs", "repo_docs")}
    if not all(value in ("true", "false") for value in flags.values()):
        raise ValueError("incomplete Linux CI filter outputs")
    return dict(run=env["GITHUB_RUN_ID"], attempt=int(env["GITHUB_RUN_ATTEMPT"]), event=event,
                tested=tested, tree=tree, parents=parents, diff_base=base, baseline=baseline, outputs=flags)


if __name__ == "__main__":
    record = inputs(os.environ)
    (Path(os.environ["RUNNER_TEMP"]) / "inputs.json").write_text(json.dumps(record) + "\n")
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        print("diff_base=" + (record["diff_base"] or ""), file=output)
        print("baseline=" + record["baseline"], file=output)
