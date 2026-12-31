"""Retire only pull_request runs owned by this merge, including older revisions."""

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
        run["event"] != "pull_request"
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


def outstanding(pr, pulls):
    ids = set()
    for status in ACTIVE:
        for page in pages("actions/runs", event="pull_request", branch=pr["head"]["ref"], status=status):
            if page["total_count"] > 1000:
                raise RuntimeError("GitHub truncated the filtered workflow run list")
            for run in page["workflow_runs"]:
                if belongs_to(run, pr, pulls):
                    ids.add(run["id"])
    return ids


def cleanup(event):
    pr = event["pull_request"]
    if event["action"] != "closed" or not pr["merged"]:
        return
    head = pr["head"]
    repo = event["repository"]
    if not head["repo"]:
        return
    if head["repo"]["id"] == repo["id"] and head["ref"] in ("main", repo["default_branch"]):
        return

    pulls = [p for page in pages("pulls", state="all", head=head["label"]) for p in page]
    if not any(p["number"] == pr["number"] and p["merged_at"] for p in pulls):
        raise RuntimeError("Could not confirm the merge for this source branch")

    # Cancellation is asynchronous. Rescan before escalating, including runs
    # that became visible late. Never force a run on its first observation.
    requested = set()
    for attempt in range(4):
        active = outstanding(pr, pulls)
        if not active:
            print(f"No outstanding runs for PR #{pr['number']}")
            return
        if attempt == 3:
            raise RuntimeError(f"Runs still active after cancellation: {sorted(active)}")
        for run_id in sorted(active):
            action = "force-cancel" if run_id in requested else "cancel"
            print(f"PR #{pr['number']} {action} run {run_id}", flush=True)
            # Runs can complete between listing and POST. Verify on the next
            # scan and keep processing the rest even if one request conflicts.
            result = subprocess.run([
                "gh", "api", "--method", "POST",
                f"repos/{{owner}}/{{repo}}/actions/runs/{run_id}/{action}",
            ])
            if result.returncode == 0:
                requested.add(run_id)
        time.sleep(30)


if __name__ == "__main__":
    cleanup(json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text()))
