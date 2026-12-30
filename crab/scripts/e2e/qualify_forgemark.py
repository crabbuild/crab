"""Compare three Crab nodes with both Git and Enroute configurations in alternating order."""

import argparse
from functools import partial
import hashlib
import json
import math
import mmap
import os
from pathlib import Path
import platform
import subprocess
import sys
import time

from benchmark_forgemark import SESSION_CHANGES, node_options, successful_level


CONTROLS = ("git", "git-fsync", "enroute", "enroute-fleet")
REQUESTS = (1, 2, 4, 8)
SWEEP = [(number, limit) for number in (1, 2, 3)
         for limit in (reversed(REQUESTS) if number == 2 else REQUESTS)]
SWEEP_WRITERS = [1, 4, 16, 64]
LATENCIES = ("p50_ms", "p95_ms", "p99_ms")
READ_ROUNDS = 100
SEED_FILES = 256
SEED_BYTES = 4096


def measure(binary, target, writers, seconds, round_number, requests=None, *, strategy="branch",
            node_workers, cellar_disk_gib):
    command = [sys.executable, "-B", str(Path(__file__).with_name("benchmark_forgemark.py")),
               "--bin", str(binary), "--targets", target, "--nodes", "3",
               "--writers", *map(str, writers), "--cellar-disk-gib", str(cellar_disk_gib)]
    if node_workers is not None:
        command.extend(["--node-workers", str(node_workers)])
    run = dict(target=target, round=round_number, started=time.time(), load_at_start=os.getloadavg(),
               writers=writers, results=[])
    if seconds is None and strategy == "branch":
        command.extend(["--strategy", "stock"])
    elif strategy in ("fetch", "pull"):
        command.extend(["--read-rounds", str(READ_ROUNDS)])
        run.update(read_rounds=READ_ROUNDS, warmup_rounds=1)
    elif seconds is not None:
        command.extend(["--seconds", str(seconds), "--warmup", "5"])
        run.update(seconds=seconds, warmup_seconds=5)
    if strategy != "branch":
        command.extend(["--strategy", strategy, "--seed-files", str(SEED_FILES),
                        "--seed-bytes", str(SEED_BYTES), "--clone-depth", "0"])
        run.update(strategy=strategy, seed_files=SEED_FILES, seed_bytes=SEED_BYTES, clone_depth=0)
    if requests is not None:
        run["append_requests"] = requests
        command.extend(["--append-requests", str(requests)])
    # Keep completed levels even if a later level, restart or mirror check fails.
    result = subprocess.run(command, stdout=subprocess.PIPE, text=True)
    run["status"] = result.returncode
    for line in result.stdout.splitlines():
        if line.startswith("{"):
            row = json.loads(line)
            if row.get("target") == target:
                run["results"].append(row)
    return run


def metrics(strategy):
    if strategy == "session":
        return (*LATENCIES, *("clone_" + k for k in LATENCIES)), ("ops_per_sec", "clones_per_sec")
    return LATENCIES, ("ops_per_sec",)


def verified_levels(runs, strategy="branch"):
    latencies, rates = metrics(strategy)
    levels = {}
    failures = []
    for run in runs:
        target = run.get("append_requests", run["target"])
        samples = [r for r in run["results"] if "concurrency" in r]
        mirrors = [r["verified_branches"] for r in run["results"] if "verified_branches" in r]
        expected = 1 + sum(run["writers"]) if strategy == "branch" else 1
        if (run["status"] or mirrors != [expected]
                or [r["concurrency"] for r in samples] != list(run["writers"])
                or any(r.get("strategy", "branch") != strategy or not successful_level(r)
                       or ("seconds" in run and r.get("window_sec") != run["seconds"])
                       or (strategy in ("fetch", "pull") and r["reads"] != r["concurrency"] * READ_ROUNDS)
                       or any(not math.isfinite(r.get(k, 0)) or r.get(k, 0) <= 0 for k in (*latencies, *rates))
                       for r in samples)):
            failures.append(f'{target} failed at writer levels {run["writers"]}')
            continue
        for row in samples:
            levels[target, row["concurrency"]] = row
    return levels, failures


def missed(candidate, control, strategy="branch"):
    latencies, rates = metrics(strategy)
    return ([key for key in latencies if candidate[key] >= control[key]]
            + [key for key in rates if candidate[key] <= control[key]])


def evaluate(runs, writers, *, stress, strategy="branch"):
    """Require a verified mirror and a strict win against each control in this round."""
    expected = [(target, writers) for target in (*CONTROLS, "crab")]
    if stress:
        expected.append(("crab", [64]))
    if sorted((r["target"], r["writers"]) for r in runs) != sorted(expected):
        return ["Missing, duplicated or unexpected target or writer levels"]
    levels, failures = verified_levels(runs, strategy)
    if failures:
        return failures
    for target in CONTROLS:
        for count in writers:
            misses = missed(levels["crab", count], levels[target, count], strategy)
            if misses:
                failures.append(f'{count} writer(s) vs {target} missed {", ".join(misses)}')
    return failures


def evaluate_sweep(runs):
    """Compare each limit with four in every paired round on the same measuring build."""
    if ([(r["round"], r["append_requests"]) for r in runs] != SWEEP
            or any(r["target"] != "crab" or r["writers"] != SWEEP_WRITERS for r in runs)):
        return [], ["Incomplete or out-of-order append sweep"]
    winners = set(REQUESTS) - {4}
    failures = []
    for number in (1, 2, 3):
        levels, errors = verified_levels(r for r in runs if r["round"] == number)
        if errors:
            return [], [f"Round {number} {error}" for error in errors]
        for limit in REQUESTS:
            if limit == 4:
                continue
            for writers in SWEEP_WRITERS:
                misses = missed(levels[limit, writers], levels[4, writers])
                if misses:
                    winners.discard(limit)
                    failures.append(f'Round {number} limit {limit} at {writers} writer(s) missed {", ".join(misses)}')
    return sorted(winners), failures


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--append-sweep", action="store_true",
                        help="Compare append limits using the handoff measuring build only")
    parser.add_argument("--strategy", choices=["branch", "clone", "fetch", "pull", "session", "sustained"],
                        default="branch", help="sustained runs four branch writers for 90s on a fresh repository")
    node_options(parser)
    args = parser.parse_args()
    if args.append_sweep and args.strategy != "branch":
        parser.error("Only branch pushes exercise the append sweep")
    mac = platform.system() == "Darwin"
    writers, seconds = ([1, 4], 30) if mac else ([1, 4, 16], 15)
    with (args.bin / "crab-server").open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
        with mmap.mmap(binary.fileno(), 0, access=mmap.ACCESS_READ) as image:
            experimental = image.find(b"CRAB_EXP_REQUESTS") >= 0
    if experimental != args.append_sweep:
        parser.error("Use the CRAB_EXP_REQUESTS measuring build only with --append-sweep "
                     "and a release build for the comparison")
    nodes = dict(node_workers=args.node_workers, cellar_disk_gib=args.cellar_disk_gib)
    trial = partial(measure, args.bin, **nodes)
    report = dict(platform=platform.platform(), server_sha256=digest, strategy=args.strategy, **nodes)
    if args.append_sweep:
        # Keep experiments with unreleased Cellar out of release qualification.
        report.update(append_sweep=[], winning_limits=[])
        for number, limit in SWEEP:
            print(f"Round {number} append limit {limit}", flush=True)
            run = trial("crab", SWEEP_WRITERS, 15, number, limit)
            report["append_sweep"].append(run)
            args.out.write_text(json.dumps(report, indent=2) + "\n")
        winners, misses = evaluate_sweep(report["append_sweep"])
        report.update(winning_limits=winners, misses=misses)
        args.out.write_text(json.dumps(report, indent=2) + "\n")
        print(f"Limits beating four in all rounds: {winners}")
        return int(not winners)

    report.update(comparison=[], failures=[], passed=False)
    bursts = writers if mac else writers + [64] * 6
    print(f"Checking concurrent Git pushes at {bursts}", flush=True)
    check = trial("crab", bursts, None, 0)
    report["stock_check"] = check
    mirrors = [r["verified_branches"] for r in check["results"] if "verified_branches" in r]
    if check["status"] or mirrors != [1 + sum(bursts)]:
        report["failures"].append("Concurrent stock Git verification failed")
    args.out.write_text(json.dumps(report, indent=2) + "\n")
    if report["failures"]:
        return 1
    order = [*CONTROLS, "crab"]
    if args.strategy == "session":
        # ForgeMark deletes its session branches. Check individual commits with
        # stock clients before trusting a clean final mirror on each backend.
        # Start with a cold clone burst. Smaller waves can warm peer routes
        # and hide catalog saturation during the first ref advertisements.
        clients = writers if mac else [64, *writers]
        report["session_checks"] = []
        for target in order:
            print(f"Checking session pushes and fetches on {target}", flush=True)
            check = trial(target, clients, None, 0, strategy="stock-session")
            report["session_checks"].append(check)
            rows = check["results"]
            observed = [(r["clients"], r["verified_pushes"], r["deleted"]) for r in rows if "clients" in r]
            if (check["status"] or observed != [(n, n * SESSION_CHANGES, n) for n in clients]
                    or [r["verified_branches"] for r in rows if "verified_branches" in r] != [1]):
                report["failures"].append(f"{target} failed session verification")
            args.out.write_text(json.dumps(report, indent=2) + "\n")
        if report["failures"]:
            return 1
    stress = not mac and args.strategy == "branch"
    strategy = args.strategy
    if strategy == "sustained":
        # Keep the stock preflight above. A preceding one-writer level would
        # change the starting history and hide the initial push rate.
        strategy, writers, seconds = "branch", [4], 90
    for number in (1, 2):
        runs = []
        schedule = [(target, writers) for target in order]
        if stress:
            schedule.append(("crab", [64]))
        for target, levels in schedule:
            print(f"Round {number} {target} {levels}", flush=True)
            run = trial(target, levels, seconds, number, strategy=strategy)
            runs.append(run)
            report["comparison"].append(run)
            args.out.write_text(json.dumps(report, indent=2) + "\n")
        failures = evaluate(runs, writers, stress=stress, strategy=strategy)
        report["failures"].extend(f"Round {number} {reason}" for reason in failures)
        order.reverse()
    report["passed"] = not report["failures"]
    args.out.write_text(json.dumps(report, indent=2) + "\n")
    for failure in report["failures"]:
        print(failure)
    return int(not report["passed"])


if __name__ == "__main__":
    sys.exit(main())
