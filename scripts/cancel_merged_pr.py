"""Retire active pull_request runs owned by merged PRs, including older revisions."""

import json
import os
from pathlib import Path
import subprocess
import time
from urllib.parse import urlencode


# Scan in lifecycle order so a queued run starting during the scan is still seen.
ACTIVE = ("requested", "waiting", "pending", "queued", "in_progress")


def pages(path, **filters):
    query = urlencode(dict(per_page=100, **filters))
    return json.loads(subprocess.check_output([
        "gh", "api", "--paginate", "--slurp", f"repos/{{owner}}/{{repo}}/{path}?{query}",
    ]))


def belongs_to(run, pr, pulls):
    head = pr["head"]
    created = run["created_at"]
    if (
        not pr["merged_at"]
        or not head["repo"]
        or run["event"] != "pull_request"
        or run["status"] not in ACTIVE
        or run["head_branch"] != head["ref"]
        or (run["head_repository"] or {}).get("id") != head["repo"]["id"]
        or not pr["created_at"] <= created <= pr["merged_at"]
    ):
        return False
    if run["pull_requests"]:
        return {p["number"] for p in run["pull_requests"]} == {pr["number"]}

    # GitHub clears PR links after merge. Match the lifetime of the source ref,
    # not the final SHA, and leave runs shared with another PR alone.
    return not any(
        p["number"] != pr["number"]
        and p["created_at"] <= created
        and (not p["closed_at"] or created <= p["closed_at"])
        for p in pulls
    )


def active_runs():
    for status in ACTIVE:
        for page in pages("actions/runs", event="pull_request", status=status):
            if page["total_count"] > 1000:
                raise RuntimeError("GitHub truncated the filtered workflow run list")
            yield from page["workflow_runs"]


def outstanding(repo):
    # A push can cover multiple merges. Look up each active source once per
    # scan, including after its branch was deleted.
    branches = {}
    targets = {}
    for run in active_runs():
        source = run["head_repository"]
        branch = run["head_branch"]
        if not source or not branch:
            continue
        if source["id"] == repo["id"] and branch in ("main", repo["default_branch"]):
            continue
        label = f"{source['owner']['login']}:{branch}"
        if label not in branches:
            branches[label] = [p for page in pages("pulls", state="all", head=label) for p in page]
        pulls = branches[label]
        for pr in pulls:
            if belongs_to(run, pr, pulls):
                targets[run["id"]] = pr["number"]
    return targets


def confirm_cancellations(pending, requested):
    # GitHub can take five minutes to terminate a job after accepting cancellation.
    # Allow one extra poll interval for propagation without issuing more writes.
    if pending <= requested.keys():
        deadline = max(requested[run_id] for run_id in pending) + 330
        while pending:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            time.sleep(min(30, remaining))
            pending.intersection_update(run["id"] for run in active_runs())
    if pending:
        raise RuntimeError(f"Runs still active after cancellation: {sorted(pending)}")


def cleanup(repo):
    # Cancellation is asynchronous. Rescan before escalating, including runs
    # that became visible late. Never force a run on its first observation.
    requested = {}
    forced = set()
    for attempt in range(4):
        active = outstanding(repo)
        if not active:
            print("No outstanding runs for merged PRs")
            return
        if attempt == 3:
            confirm_cancellations(set(active), requested)
            print("All outstanding cancellations confirmed")
            return
        for run_id, number in sorted(active.items()):
            if run_id in forced:
                continue
            action = "force-cancel" if run_id in requested else "cancel"
            print(f"PR #{number} {action} run {run_id}", flush=True)
            # Runs can complete between listing and POST. Verify on the next
            # scan and keep processing the rest even if one request conflicts.
            result = subprocess.run([
                "gh", "api", "--silent", "--method", "POST",
                f"repos/{{owner}}/{{repo}}/actions/runs/{run_id}/{action}",
            ])
            if result.returncode == 0:
                requested.setdefault(run_id, time.monotonic())
                if action == "force-cancel":
                    forced.add(run_id)
        time.sleep(30)


if __name__ == "__main__":
    cleanup(json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())["repository"])
