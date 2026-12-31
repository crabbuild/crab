"""Verify one retired Crab CI attempt. Keep raw logs and traces out of the JSON report."""

import argparse
import hashlib
import io
import json
from pathlib import Path
import re
import subprocess
from urllib.parse import quote, urlsplit
from uuid import UUID
import zipfile


CONTENT = 16 << 20
ARCHIVE = CONTENT + (128 << 10)


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def archive(record, body):
    require(record["sealed"] and record["bytes"] == len(body) <= ARCHIVE
            and hashlib.sha256(body).hexdigest() == record["sha256"], "artifact integrity failure")
    with zipfile.ZipFile(io.BytesIO(body)) as bundle:
        entries = bundle.infolist()
        require(0 < len(entries) <= 1024 and sum(f.file_size for f in entries) <= CONTENT
                and len({f.filename.casefold() for f in entries}) == len(entries), "invalid artifact inventory")
        # Read by member, never extract job-controlled paths on the operator's host.
        return {f.filename: bundle.read(f) for f in entries}


def traces(files):
    found = []
    for name, body in files.items():
        if name.split("/")[-1] != "trace.zip":
            continue
        with zipfile.ZipFile(io.BytesIO(body)) as trace:
            entries = trace.infolist()
            require(sum(f.file_size for f in entries) <= 128 << 20
                    and any(f.filename.endswith(".trace") and f.file_size for f in entries)
                    and trace.testzip() is None, "invalid browser trace")
        found.append(hashlib.sha256(body).hexdigest())
    require(found, "missing browser trace")
    return found


def steps(fetch, job, attempt):
    rows = []
    part = 0
    for cursor in range(64):
        url = f"/jobs/{quote(job, safe='')}/logs?attempt={attempt}&cursor={cursor}"
        page = json.loads(fetch(url))
        require(page["job"] == job and page["complete"] and page["cursor"] == cursor
                and page["next"] == cursor + 1, "incomplete job log")
        step = page["step"]
        require(step and step["index"] == len(rows) and step["part"] == part, "step page gap")
        part += 1
        if not step["partial"]:
            rows.append(dict(label=page["labels"][len(rows)], exit=step["exit"],
                             skipped=step["exit"] is None))
            part = 0
        if page["eof"]:
            require(not part, "missing final step page")
            return rows
    raise ValueError("job log exceeds page limit")


def verify(fetch, run_id, attempt, directory):
    view = json.loads(fetch(f"?attempt={attempt}"))
    run = view["run"]
    require(run["key"]["run"] == run_id and run["key"]["attempt"] == attempt
            and run["path"] == ".github/workflows/rust.yml" and view["execution_enabled"]
            and view["status"] in ("success", "failure", "cancelled") and not view["executor_jobs"]
            and not view["reserved_jobs"], "expected a retired Linux CI attempt")
    jobs = view["jobs"]
    shards = {f"repository-ui[{n-1}]": n for n in range(1, 5)}
    states = {job["id"]: job["state"] for job in jobs}
    require(len(jobs) == 9 and set(states) == set(shards) | {
        "changes[0]", "rust[0]", "vfs[0]", "web[0]", "status[0]"}, "unexpected CI graph")
    artifacts = {a["name"]: a for a in view["artifacts"]}
    require(len(artifacts) == len(view["artifacts"]), "duplicate artifact")
    require(all(job["matrix"].get("shard") == shards.get(job["id"]) for job in jobs), "matrix shard mismatch")
    report = dict(run=run_id, attempt=attempt, tested=run["commit"], plan=run["plan_digest"],
                  status=view["status"], states=states, artifacts={}, steps={}, tests={}, traces={})

    def source(job):
        original = view["reused_jobs"].get(job, attempt)
        require(type(original) is int and 1 <= original <= attempt, "invalid producing attempt")
        return original

    def download(name, job):
        item = artifacts[name]
        require(0 <= item["job"] < len(jobs) and jobs[item["job"]]["id"] == job
                and item.get("source_attempt", attempt) == source(job) <= attempt,
                "artifact producer mismatch")
        body = fetch(f"/artifacts/{UUID(item['id'])}?attempt={attempt}")
        files = archive(item, body)
        report["artifacts"][name] = dict(attempt=source(job), sha256=item["sha256"], bytes=len(body))
        (directory / (name + ".zip")).write_bytes(body)
        return files

    def identity(row, job):
        require(row["run"] == str(UUID(run_id).int) and row["attempt"] == source(job)
                and row["tested"] == run["commit"], "evidence belongs to another attempt")

    # Recover sealed evidence before enforcing completeness. A cancelled
    # sibling or a dead sandbox must not hide another shard's trace.
    producers = {"linux-ci-inputs": "changes[0]", "linux-ci-rust-preflight": "rust[0]"}
    for name in ("rust", "vfs", "web"):
        producers[f"linux-ci-tests-{name}"] = f"{name}[0]"
    for job, shard in shards.items():
        producers[f"linux-ci-tests-browser-{shard}"] = job
        producers[f"repository-browser-failures-{shard}"] = job
    recovered = {}
    try:
        for name, job in producers.items():
            if name in artifacts:
                recovered[name] = download(name, job)
        # A lease loss can retire a job before it publishes its first log page.
        # Recover complete siblings first and still propagate a missing log.
        for job in sorted(states, key=lambda job: states[job] == "cancelled"):
            if states[job] != "skipped":
                report["steps"][job] = steps(fetch, job, source(job))
    finally:
        (directory / "diagnostics.json").write_text(json.dumps(report, indent=2) + "\n")

    require(view["status"] != "cancelled", "cancelled run cannot qualify")

    def evidence(name):
        require(name in recovered, f"missing artifact {name}")
        return recovered[name]

    def check_step(job, label, ran=True):
        codes = [s["exit"] for s in report["steps"][job] if s["label"] == label]
        require(codes == ([0] if ran else [None]), f"unexpected step in {job}: {label}")

    failed = states["changes[0]"] != "success"
    selected = set()
    if not failed:
        inputs = json.loads(evidence("linux-ci-inputs")["inputs.json"])
        identity(inputs, "changes[0]")
        require(all(re.fullmatch("[0-9a-f]{40}", oid)
                    for oid in [inputs["tree"], inputs["baseline"], *inputs["parents"]]), "invalid Git identity")
        pull = run.get("pull")
        if pull:
            group = pull["activity"]
            require(pull["base_ref"] == "refs/heads/main", "unexpected target branch")
            if isinstance(group, dict):
                base = group["merge_group"]["publication"]["prefix"]
                require(inputs["event"] == "merge_group" and inputs["parents"][:1] == [base],
                        "wrong queue prefix")
            else:
                base = pull["base_oid"]
                require(inputs["event"] == "pull_request" and inputs["parents"] == [base, pull["head_oid"]],
                        "wrong test merge parents")
            require(inputs["baseline"] == base == inputs["diff_base"], "wrong candidate base")
        else:
            require(inputs["event"] == ("push" if run.get("push") else "workflow_dispatch"),
                    "unexpected main event")
            previous = (run.get("push") or {}).get("previous")
            base = previous or next(iter(inputs["parents"]), None)
            require(run["reference"] == "refs/heads/main" and inputs["baseline"] == run["commit"]
                    and inputs["diff_base"] == base, "wrong main comparison")
        report["inputs"] = inputs
        flags = inputs["outputs"]
        require(all(flags[k] in ("true", "false") for k in ("rust", "docs", "web", "repo_docs")),
                "invalid classifier outputs")
        if inputs["event"] in ("workflow_dispatch", "merge_group"):
            require(set(flags.values()) == {"true"}, "expected the full workflow")
        check_step("changes[0]", "Check repository documentation", flags["repo_docs"] == "true")
        if flags["rust"] == "true":
            selected.update([*shards, "rust[0]", "vfs[0]"])
        if "true" in (flags["web"], flags["docs"]):
            selected.add("web[0]")
    for job in states.keys() - {"changes[0]", "status[0]"}:
        if job not in selected:
            require(states[job] == "skipped", "unselected job ran")
            continue
        require(states[job] in ("success", "failure"), "selected job did not finish")
        failed |= states[job] == "failure"
        if job == "web[0]":
            full = flags["web"] == "true"
            if states[job] == "success":
                for label in ("Typecheck", "Lint", "Test", "Retain test counts"):
                    check_step(job, label, full)
                for label in ("Build", "Check documentation links"):
                    check_step(job, label)
            if not full:
                continue
        if job == "rust[0]" and states[job] == "success":
            check_step(job, "Reject breaking managed OpenAPI changes")
        shard = shards.get(job)
        if shard:
            check_step(job, "Install Chromium on GitHub", False)
            check_step(job, "Verify the locked Playwright browser")
            check_step(job, "Retain failed browser traces", states[job] == "failure")
        suite = f"browser-{shard}" if shard else job.split("[")[0]
        raw = evidence("linux-ci-tests-" + suite)["tests.jsonl"]
        results = [json.loads(line) for line in raw.splitlines()]
        if suite == "rust" and (states[job] == "success" or "linux-ci-rust-preflight" in recovered):
            prefix = evidence("linux-ci-rust-preflight")["tests.jsonl"].splitlines()
            require(len(prefix) == 4 and prefix == raw.splitlines()[:4], "Rust preflight count mismatch")
        expected = ["ui", "catalog", "probes", "collector", "http", "language", "workspace"] if suite == "rust" else [suite]
        if states[job] == "failure" and results and results[-1]["exit"]:
            expected = expected[:len(results)]
        require([r["suite"] for r in results] == expected, "test suite mismatch")
        for row in results:
            identity(row, job)
            counts = row["counts"]
            require(counts and all(type(n) is int and n >= 0 for n in counts.values())
                    and type(row["exit"]) is int, "invalid test counts")
            failures = sum(counts.get(key, 0) for key in ("failed", "fail", "errors", "failures"))
            require((row["exit"] == 0 and not failures) or
                    (row["exit"] != 0 and states[job] == "failure" and row is results[-1]),
                    "test result disagrees with exit")
        report["tests"][job] = results
        if shard and states[job] == "failure":
            require(results[0]["counts"].get("failed", 0) > 0, "missing failed browser test")
            report["traces"][job] = traces(evidence(f"repository-browser-failures-{shard}"))
    conclusion = "failure" if failed else "success"
    gate = report["steps"]["status[0]"]
    require(len(gate) == 2 and [s["exit"] for s in gate] == ([1, None] if failed else [None, 0]),
            "unexpected final gate execution")
    require(states["status[0]"] == view["status"] == conclusion, "final status disagrees with dependencies")
    if attempt == 1:
        # A selective retry reuses jobs from earlier attempts. Its time cannot
        # represent a cold first attempt in the shadow comparison.
        queued = run["queued_ms"]
        finished = view["finished_ms"]
        durations = {}
        first = finished
        for index, job in enumerate(jobs):
            if job["state"] == "skipped":
                continue
            timing = view["timings"][str(index)]
            start, end = timing["started_ms"], timing["finished_ms"]
            require(queued <= start <= end <= finished, "inconsistent job timing")
            first = min(first, start)
            durations[job["id"]] = end - start
        report["timing"] = dict(queued_ms=queued, elapsed_ms=finished - queued,
                                first_start_ms=first - queued, jobs_ms=durations)
    return report


def reader(base, cookies):
    url = urlsplit(base)
    require(not url.query and not url.fragment and url.username is None and url.hostname
            and (url.scheme == "https" or (url.scheme == "http" and url.hostname == "127.0.0.1")),
            "use HTTPS or a loopback server")
    command = ["curl", "--disable", "--globoff", "--fail", "--silent", "--show-error",
               "--max-time", "120", "--max-filesize", str(ARCHIVE)]
    if cookies:
        command.extend(["--cookie", str(cookies.resolve(strict=True))])

    def fetch(path):
        return subprocess.check_output([*command, base + path])

    return fetch


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("url", help="Crab API run detail URL without a query")
    parser.add_argument("--attempt", type=int, required=True)
    parser.add_argument("--output", required=True, type=Path, help="new private evidence directory")
    parser.add_argument("--cookies", type=Path, help="writer's curl cookie file")
    args = parser.parse_args()
    require(args.attempt >= 1, "expected a positive attempt")
    run_id = str(UUID(args.url.split("/")[-1]))
    fetch = reader(args.url, args.cookies)
    args.output.mkdir(mode=0o700)
    report = verify(fetch, run_id, args.attempt, args.output)
    (args.output / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    print(report["status"], args.output / "report.json")
    return int(report["status"] != "success")


if __name__ == "__main__":
    raise SystemExit(main())
