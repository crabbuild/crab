#!/usr/bin/env python3
"""Read CI first attempts with gh and replay the trusted local rust.yml classifier."""

import argparse
from datetime import datetime
import json
from pathlib import Path
import re
import subprocess
import tempfile

WORKFLOW = ".github/workflows/rust.yml"
ROOT = Path(__file__).resolve().parents[3]


def github(path):
    return subprocess.check_output(["gh", "api", f"repos/crabbuild/crab/{path}"])


def seconds(start, end):
    return int((datetime.fromisoformat(end) - datetime.fromisoformat(start)).total_seconds())


def changed_files(root, base, tested, comparison):
    if comparison["merge_base_commit"]["sha"] != base:
        raise ValueError("comparison is not based on the recorded diff base")
    if len(comparison["files"]) < 300:
        return [item["filename"] for item in comparison["files"]]
    # Compare caps the file list at 300 even with pagination. Reproduce
    # the workflow's two-tree diff from the logged SHAs, never moving refs.
    try:
        paths = subprocess.check_output(
            ["git", "--no-replace-objects", "diff", "--no-ext-diff", "--no-textconv",
             "--name-only", base, tested, "--"], cwd=root, text=True, stderr=subprocess.PIPE,
        )
    except subprocess.CalledProcessError as error:
        raise ValueError(f"need local Git history for {base} and {tested} to verify large comparison") from error
    return paths.splitlines()


def classify(script, event, base, tested, files):
    # Supply paths as data. Only run the reviewed local step, never fetched code.
    if not files or any("\n" in name for name in files):
        raise ValueError("expected a complete, line-oriented GitHub comparison")
    with tempfile.TemporaryDirectory() as scratch:
        output = Path(scratch) / "outputs"
        env = {
            "GITHUB_OUTPUT": str(output), "EVENT_NAME": event, "HEAD_SHA": tested,
            "BASE_SHA": base if event == "pull_request" else "",
            "EVENT_BEFORE": base if event == "push" else "",
        }
        diff = 'git() { [[ "$*" == "diff --name-only ${BASE_SHA:-$EVENT_BEFORE} $HEAD_SHA" ]] && cat; }\n'
        subprocess.run(["bash", "-c", diff + script], input="\n".join(files) + "\n",
                       text=True, cwd=scratch, env=env, check=True, stdout=subprocess.DEVNULL)
        flags = dict(line.split("=", 1) for line in output.read_text().splitlines())
    if flags.keys() != {"rust", "web", "docs", "repo_docs"} or set(flags.values()) - {"true", "false"}:
        raise ValueError("unexpected classifier outputs")
    return flags


def capture(run_id, blob, script):
    path = f"actions/runs/{run_id}/attempts/1"
    run = json.loads(github(path))
    if (run["path"] != WORKFLOW or run["run_attempt"] != 1
            or run["event"] not in ("push", "pull_request")
            or run["conclusion"] not in ("success", "failure")):
        raise ValueError(f"{run_id}: expected a completed CI push or pull request")
    page = json.loads(github(f"{path}/jobs?per_page=100"))
    jobs = {job["name"]: job for job in page["jobs"]}
    if len(jobs) != page["total_count"]:
        raise ValueError(f"{run_id}: missing or duplicate jobs")

    # The API's head_sha on a PR identifies the proposal, not the tested merge.
    changes = jobs["Workflow and change checks"]
    if changes["conclusion"] != "success":
        raise ValueError(f"{run_id}: classifier job did not succeed")
    log = github(f"actions/jobs/{changes['id']}/logs").decode(errors="replace")
    pull = run["event"] == "pull_request"
    facts = {}
    for name in ("HEAD_SHA", "BASE_SHA" if pull else "EVENT_BEFORE"):
        values = set(re.findall(rf"\b{name}: ([a-f0-9]{{40}})\s*$", log, re.MULTILINE))
        if len(values) != 1:
            raise ValueError(f"{run_id}: expected one {name} in classifier log")
        facts[name] = values.pop()
    tested = facts["HEAD_SHA"]
    base = facts["BASE_SHA" if pull else "EVENT_BEFORE"]
    commit = json.loads(github(f"git/commits/{tested}"))
    parents = [p["sha"] for p in commit["parents"]]
    if (pull and parents != [base, run["head_sha"]]) or (not pull and tested != run["head_sha"]):
        raise ValueError(f"{run_id}: checkout does not match run")
    if json.loads(github(f"contents/{WORKFLOW}?ref={tested}"))["sha"] != blob:
        raise ValueError(f"{run_id}: workflow differs from checkout")
    comparison = json.loads(github(f"compare/{base}...{tested}"))
    files = changed_files(ROOT, base, tested, comparison)

    result = {
        "run": run_id, "attempt": 1, "event": run["event"], "conclusion": run["conclusion"],
        "head": run["head_sha"], "base": base, "tested": tested, "tree": commit["tree"]["sha"],
        "replayed_filter": classify(script, run["event"], base, tested, files),
        "elapsed_seconds": seconds(run["created_at"], run["updated_at"]),
        "jobs": {}, "seconds": {}, "failed_steps": {}, "skipped_steps": {},
    }
    for name, job in sorted(jobs.items()):
        result["jobs"][name] = job["conclusion"]
        if job["conclusion"] == "skipped":
            continue
        result["seconds"][name] = seconds(job["started_at"], job["completed_at"])
        for conclusion, field in (("failure", "failed_steps"), ("skipped", "skipped_steps")):
            steps = [s["name"] for s in job["steps"] if s["conclusion"] == conclusion]
            if steps:
                result[field][name] = steps
    return result


def classifier(source):
    import yaml
    from qualify_corpus import Source

    steps = yaml.load(source, Loader=Source)["jobs"]["changes"]["steps"]
    step, = [step for step in steps if step.get("id") == "filter"]
    return step


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--replay", action="store_true", help="recapture the recorded first attempts")
    parser.add_argument("runs", type=int, nargs="*")
    args = parser.parse_args()
    if args.replay == bool(args.runs):
        parser.error("supply run IDs or --replay")
    source = (ROOT / WORKFLOW).read_bytes().replace(b"\r\n", b"\n")
    step = classifier(source)
    if args.replay:
        reference = json.loads(Path(__file__).with_name("linux-ci.json").read_text())
        blob = reference["workflow_blob"]
        if not re.fullmatch("[a-f0-9]{40}", blob):
            parser.error("invalid reference workflow blob")
        previous = subprocess.check_output(["git", "cat-file", "blob", blob], cwd=ROOT)
        if step != classifier(previous):
            parser.error("the local classifier differs from the recorded workflow")
        ids = [run["run"] for run in reference["runs"]]
    else:
        blob = subprocess.check_output(["git", "hash-object", "--stdin"], cwd=ROOT, input=source).decode().strip()
        ids = args.runs
    runs = [capture(r, blob, step["run"]) for r in ids]
    print(json.dumps({"workflow_blob": blob, "runs": runs}, indent=2))
