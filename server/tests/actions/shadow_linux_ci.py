"""Compare a GitHub capture with verified Crab first attempts without changing policy."""

import argparse
from collections import defaultdict
import json
import re
from pathlib import Path

from qualify_linux_ci import require


JOBS = {
    "changes[0]": "Workflow and change checks",
    "rust[0]": "Rust quality and tests",
    "vfs[0]": "VFS tests (FUSE and NFS)",
    "web[0]": "Web and documentation",
    "status[0]": "Required CI status",
    **{f"repository-ui[{n}]": f"Repository browser interactions ({n+1}/4)" for n in range(4)},
}


def comparison(event, base, head, tree):
    # Providers may create different merge commits for the same ordered
    # parents. The proposal SHA alone cannot identify what was tested.
    require(event in ("push", "pull_request"), "expected a push or pull request")
    require(all(re.fullmatch("[0-9a-f]{40}", value) for value in (base, head, tree)), "invalid Git identity")
    return event, base, head, tree


def p95(values):
    return sorted(values)[(95 * len(values) - 1) // 100] if values else None


def compare(capture, reports):
    expected = {}
    seen = set()
    for run in capture["runs"]:
        key = comparison(run["event"], run["base"], run["head"], run["tree"])
        require(run["event"] != "push" or run["tested"] == run["head"], "wrong GitHub push checkout")
        require(run["attempt"] == 1 and run["run"] not in seen and key not in expected,
                "ambiguous GitHub first attempt")
        # GitHub skips an unselected matrix before expanding its four jobs.
        placeholder = "Repository browser interactions (${{ matrix.shard }}/4)"
        if placeholder in run["jobs"]:
            jobs = run["jobs"].copy()
            require(jobs.pop(placeholder) == "skipped" and run["replayed_filter"]["rust"] == "false"
                    and len(jobs) == 5, "unexpected collapsed matrix")
            jobs.update({name: "skipped" for job, name in JOBS.items() if job.startswith("repository-ui[")})
            run = dict(run, jobs=jobs)
        require(set(run["jobs"]) == set(JOBS.values()) and run["conclusion"] in ("success", "failure")
                and run["jobs"][JOBS["status[0]"]] == run["conclusion"], "incomplete GitHub result")
        seen.add(run["run"])
        expected[key] = run
    require(expected, "empty GitHub capture")

    actual = defaultdict(list)
    seen = set()
    for report in reports:
        require(report["attempt"] == 1 and report["run"] not in seen,
                "expected distinct Crab first attempts")
        seen.add(report["run"])
        inputs = report["inputs"]
        head = inputs["tested"]
        if inputs["event"] == "pull_request":
            base, head = inputs["parents"]
            require(base == inputs["diff_base"], "wrong Crab merge base")
        key = comparison(inputs["event"], inputs["diff_base"], head, inputs["tree"])
        require(set(report["states"]) == set(JOBS) and report["status"] in ("success", "failure")
                and report["states"]["status[0]"] == report["status"]
                and report["tested"] == inputs["tested"], "incomplete Crab result")
        actual[key].append(report)

    pairs, missing, duplicates, false_greens = [], [], [], []
    for key, run in expected.items():
        matches = actual.pop(key, [])
        if not matches:
            missing.append(run["run"])
            continue
        if len(matches) > 1:
            duplicates.append(dict(github=run["run"], crab=[r["run"] for r in matches]))
            continue
        report, = matches
        flags = run["replayed_filter"]
        timing = report["timing"]
        require(all(type(n) is int and n >= 0 for n in (timing["first_start_ms"], timing["elapsed_ms"],
                                                       timing["queued_ms"], run["elapsed_seconds"]))
                and timing["first_start_ms"] <= timing["elapsed_ms"] and run["elapsed_seconds"] > 0,
                "invalid provider timing")
        differences = [job for job, name in JOBS.items() if run["jobs"][name] != report["states"][job]]
        if flags != report["inputs"]["outputs"]:
            differences.append("classifier")
        if report["status"] == "success" and run["conclusion"] == "failure":
            false_greens.append(report["run"])
        full = flags["rust"] == flags["web"] == "true" and "skipped" not in run["jobs"].values()
        pairs.append(dict(github=run["run"], crab=report["run"], github_tested=run["tested"],
                          crab_tested=report["tested"], full=full,
                          differences=differences, queued_ms=timing["queued_ms"],
                          first_start_ms=timing["first_start_ms"], github_ms=1000 * run["elapsed_seconds"],
                          crab_ms=timing["elapsed_ms"]))
    unmatched = [r["run"] for group in actual.values() for r in group]
    groups = {}
    for name, full in (("full", True), ("filtered", False)):
        sample = [p for p in pairs if p["full"] == full]
        groups[name] = dict(count=len(sample), **{
            "p95_" + field: p95([p[field] for p in sample])
            for field in ("first_start_ms", "github_ms", "crab_ms")
        })
    times = [p["queued_ms"] for p in pairs]
    blockers = []
    if missing or duplicates or unmatched or any(p["differences"] for p in pairs):
        blockers.append("coverage or outcome mismatch")
    if len(pairs) < 100 or groups["full"]["count"] < 20:
        blockers.append("insufficient comparisons")
    span = max(times) - min(times) if times else 0
    if span < 14 * 86400000:
        blockers.append("less than 14 days")
    if pairs and p95([p["first_start_ms"] for p in pairs]) >= 300000:
        blockers.append("first start p95")
    full = groups["full"]
    if full["count"] and 4 * full["p95_crab_ms"] > 5 * full["p95_github_ms"]:
        blockers.append("full duration p95")
    return dict(blockers=blockers, groups=groups, span_ms=span, missing=missing, duplicates=duplicates,
                unmatched=unmatched, false_greens=false_greens, pairs=pairs)


def check_inventory(result, capture, reports, snapshots):
    # The capture only admits completed references. Keep cancellations and
    # unverified attempts visible even when every supplied pair agrees.
    proof = {
        "github": {r["run"]: (r["event"], r["head"], r["conclusion"]) for r in capture["runs"]},
        "crab": {r["run"]: (r["inputs"]["event"], r["tested"], r["status"]) for r in reports},
    }
    gaps = {}
    for snapshot in snapshots:
        for name, sha in (("github", "head"), ("crab", "tested")):
            if name not in snapshot:
                continue
            require(name not in gaps, "use one inventory per provider")
            observed = {}
            for row in snapshot[name]["attempts"]:
                if row["attempt"] != 1 or row["event"] not in ("pull_request", "push"):
                    continue
                require(row["run"] not in observed, "repeated first attempt")
                observed[row["run"]] = (row["event"], row[sha], row["status"])
                if name == "crab" and (row["claims"] or row["reservations"] or row["unavailable"]
                                       or not row["enabled"] or row["finished_ms"] is None):
                    observed[row["run"]] = None
            gaps[name] = sorted(run for run in observed.keys() | proof[name].keys()
                                if run not in proof[name] or proof[name][run] != observed.get(run))
    require(gaps.keys() == proof.keys(), "inventory must cover both providers")
    result["inventory_gaps"] = gaps
    if any(gaps.values()):
        result["blockers"].append("first attempt inventory mismatch")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("capture", type=Path, help="capture_linux_ci.py JSON")
    parser.add_argument("reports", type=Path, nargs="*", help="verified attempt-one report.json files")
    parser.add_argument("--inventory", type=Path, action="append", help="collect_linux_ci.py snapshot")
    args = parser.parse_args()
    try:
        capture = json.loads(args.capture.read_bytes())
        reports = [json.loads(p.read_bytes()) for p in args.reports]
        result = compare(capture, reports)
        if args.inventory:
            check_inventory(result, capture, reports, [json.loads(p.read_bytes()) for p in args.inventory])
    except (KeyError, IndexError, OSError, TypeError, ValueError) as error:
        parser.error(str(error))
    print(json.dumps(result, indent=2))
    return int(bool(result["blockers"]))


if __name__ == "__main__":
    raise SystemExit(main())
