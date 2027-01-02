"""Take a read-only inventory of Linux CI attempts, including incomplete and failed runs."""

import argparse
from collections import Counter
from datetime import datetime
import json
import os
from pathlib import Path
import subprocess
import time
from urllib.parse import urlencode
from uuid import UUID
import zipfile

from qualify_linux_ci import archive, reader, require, traces
from shadow_linux_ci import p95


WORKFLOW = ".github/workflows/rust.yml"


def timestamp(value):
    return int(datetime.fromisoformat(value).timestamp() * 1000) if value else None


def github(path):
    return json.loads(subprocess.check_output(["gh", "api", "repos/crabbuild/crab/actions/" + path],
                                              timeout=120))


def github_history(run_id, fetch=github):
    path = f"runs/{run_id}"
    latest = fetch(path)
    count = latest["run_attempt"]
    require(1 <= count <= 20, "unexpected GitHub attempt count")
    for attempt in range(1, count + 1):
        url = f"{path}/attempts/{attempt}"
        run = latest if attempt == count else fetch(url)
        require(run["id"] == run_id and run["run_attempt"] == attempt and run["path"] == WORKFLOW
                and run["head_sha"] == latest["head_sha"] and run["event"] == latest["event"],
                "wrong GitHub attempt")
        page = fetch(url + "/jobs?per_page=100")
        jobs = page["jobs"]
        require(len(jobs) == page["total_count"] == len({j["name"] for j in jobs}),
                "incomplete GitHub job inventory")
        # Even a queued job can expose started_at equal to created_at. A cancelled
        # job without an assigned runner cannot measure time to first execution.
        executed = [j for j in jobs if j["status"] in ("in_progress", "completed")
                    and j["runner_id"] and j["started_at"] and j["conclusion"] != "skipped"]
        starts = [timestamp(j["started_at"]) for j in executed]
        durations = {j["name"]: timestamp(j["completed_at"]) - timestamp(j["started_at"])
                     for j in executed if j["completed_at"]}
        yield dict(run=run_id, attempt=attempt, event=run["event"], head=run["head_sha"],
                   status=run["conclusion"] or run["status"],
                   queued_ms=timestamp(run["created_at"] if attempt == 1 else run["run_started_at"]),
                   started_ms=min(starts, default=None),
                   finished_ms=timestamp(run["updated_at"]) if run["status"] == "completed" else None,
                   jobs_ms=durations, jobs={j["name"]: j["conclusion"] or j["status"] for j in jobs})


def crab_index(fetch):
    query = {"workflow": WORKFLOW, "limit": 20}
    seen = set()
    for _ in range(10):
        page = json.loads(fetch("/runs?" + urlencode(query)))
        for item in page["runs"]:
            run = str(UUID(item["id"]))
            require(item["path"] == WORKFLOW and run not in seen, "unexpected or repeated Crab run")
            seen.add(run)
            yield item
        if page["next"] is None:
            return
        # Authorization and workflow filters can leave an empty page before the last cursor.
        query["before"] = str(UUID(page["next"]))
    raise ValueError("Crab history exceeds 200 index entries")


def crab_history(item, fetch):
    run_id = str(UUID(item["id"]))
    path = "/runs/" + run_id
    count = item["attempt"]
    require(1 <= count <= 20, "unexpected Crab attempt count")
    for attempt in range(1, count + 1):
        query = f"?attempt={attempt}"
        view = json.loads(fetch(path + query))
        run = view["run"]
        require(run["key"]["run"] == run_id and run["key"]["attempt"] == attempt
                and run["commit"] == item["commit"] and run["path"] == WORKFLOW, "wrong Crab attempt")
        jobs = view.get("jobs", [])
        require(len(jobs) == len({job["id"] for job in jobs}), "duplicate Crab job")
        timings = view.get("timings", {})
        starts = [t["started_ms"] for t in timings.values()]
        durations = {jobs[int(i)]["id"]: t["finished_ms"] - t["started_ms"]
                     for i, t in timings.items() if t["finished_ms"] is not None}
        row = dict(run=run_id, attempt=attempt, event=item["trigger"], tested=run["commit"],
                   status=view["status"], queued_ms=run["queued_ms"], started_ms=min(starts, default=None),
                   finished_ms=view.get("finished_ms"), enabled=view["execution_enabled"],
                   jobs_ms=durations, jobs={j["id"]: j["state"] for j in jobs}, reused=view.get("reused_jobs", {}),
                   claims=view.get("executor_jobs"), reservations=view.get("reserved_jobs"),
                   traces={}, unavailable=[])
        # Fetch only the four known producer slots. A missing or expired trace
        # is evidence loss, and must not discard the failure or its later retry.
        archives = {a["name"]: a for a in view.get("artifacts", [])}
        require(len(archives) == len(view.get("artifacts", [])), "duplicate artifact")
        for shard in range(1, 5):
            name = f"repository-browser-failures-{shard}"
            producer = f"repository-ui[{shard-1}]"
            if row["jobs"].get(producer) != "failure":
                continue
            try:
                artifact = archives.get(name)
                require(artifact and 0 <= artifact["job"] < len(jobs)
                        and jobs[artifact["job"]]["id"] == producer and artifact["sealed"]
                        and artifact.get("source_attempt", attempt) == row["reused"].get(producer, attempt),
                        "incorrect trace producer")
                body = fetch(path + "/artifacts/" + str(UUID(artifact["id"])) + query)
                row["traces"][name] = traces(archive(artifact, body))
            except (ValueError, zipfile.BadZipFile, subprocess.SubprocessError):
                row["unavailable"].append(name)
        yield row


def summarize(rows, now):
    first = [r for r in rows if r["attempt"] == 1]
    failures = {r["run"]: r for r in first if r["status"] in ("failure", "timed_out")
                and r["finished_ms"] is not None}
    recovered = {}
    for row in rows:
        run = row["run"]
        if (run in failures and row["status"] == "success" and row["finished_ms"] is not None
                and not row.get("claims") and not row.get("reservations")):
            elapsed = row["finished_ms"] - failures[run]["finished_ms"]
            require(elapsed >= 0, "recovery predates failure")
            recovered.setdefault(run, elapsed)
    waits = [r["started_ms"] - r["queued_ms"] for r in first if r["started_ms"] is not None]
    durations = [r["finished_ms"] - r["queued_ms"] for r in first if r["finished_ms"] is not None]
    require(all(n >= 0 for n in waits + durations), "invalid provider clock")
    return dict(first_attempts=len(first), outcomes=Counter(r["status"] for r in first),
                retries=len(rows) - len(first), failed_first_attempts=len(failures), recovery_ms=recovered,
                started=len(waits), terminal=len(durations),
                p95_first_start_ms=p95(waits), p95_terminal_ms=p95(durations),
                oldest_unstarted_ms=max((now - r["queued_ms"] for r in first
                                         if r["started_ms"] is None and r["finished_ms"] is None), default=None))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--github-run", type=int, action="append", default=[])
    parser.add_argument("--crab-url", help="Crab repository API URL ending in /actions")
    parser.add_argument("--cookies", type=Path)
    parser.add_argument("--output", required=True, type=Path, help="new private snapshot file")
    args = parser.parse_args()
    if not (args.github_run or args.crab_url) or len(set(args.github_run)) != len(args.github_run):
        parser.error("supply distinct GitHub run IDs or a Crab Actions URL")
    if args.output.exists():
        parser.error("choose a new snapshot file")
    os.umask(0o077)
    snapshot = {}
    if args.github_run:
        rows = [row for run in args.github_run for row in github_history(run)]
        snapshot["github"] = dict(attempts=rows)
    if args.crab_url:
        fetch = reader(args.crab_url.rstrip("/"), args.cookies)
        rows = [row for item in crab_index(fetch) for row in crab_history(item, fetch)]
        skipped = json.loads(fetch("/skipped"))["events"]
        snapshot["crab"] = dict(attempts=rows, skipped=[{k: e[k] for k in ("id", "trigger", "commit", "code")}
                                                       for e in skipped if e["path"] == WORKFLOW])
    now = time.time_ns() // 1_000_000
    for name, provider in snapshot.items():
        attempts = provider["attempts"]
        provider["metrics"] = summarize(attempts, now)
        if name != "crab":
            continue
        provider["metrics"].update(
            verified_traces=sum(len(digests) for r in attempts for digests in r["traces"].values()),
            missing_trace_archives=sum(len(r["unavailable"]) for r in attempts),
            residual_allocations=sum(len(set(r["claims"]) | set(r["reservations"]))
                                     for r in attempts if r["finished_ms"] is not None),
        )
    with args.output.open("x") as output:
        json.dump(dict(observed_ms=now, **snapshot), output, indent=2)
        output.write("\n")


if __name__ == "__main__":
    main()
