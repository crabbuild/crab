#!/usr/bin/env python3
"""Compare reservation paths with a disposable local ledger, without contacting Stripe."""

import argparse
import json
import os
from pathlib import Path
import re
import secrets
from statistics import median
import subprocess
import tempfile
import time


SERVER = Path(__file__).resolve().parents[1]
ROOT = SERVER.parents[1]
DATABASE = "crab_capacity_benchmark"
SUITE = "cells::billing::tests::"
PROFILES = ("serial_capacity", "concurrent_capacity", "concurrent_capacity_longer_wal")


def docker(*args, **kwargs):
    return subprocess.check_output(["docker", *args], text=True, **kwargs).strip()


def build():
    output = subprocess.check_output(
        ["cargo", "test", "--release", "--locked", "-p", "crab-server", "--lib",
         "--no-run", "--message-format=json-render-diagnostics"],
        cwd=ROOT, text=True,
    )
    binaries = [
        event["executable"] for event in map(json.loads, output.splitlines())
        if event.get("executable") and event["target"]["name"] == "crab_server"
        and event["profile"]["test"]
    ]
    if len(binaries) != 1:
        raise RuntimeError("Expected one crab-server library test binary")
    return binaries[0]


def run_profile(binary, profile, scratch, url=None):
    env = dict(os.environ, TMPDIR=scratch)
    env.pop("CRAB_BILLING_BENCH_DATABASE_FILE", None)
    if url is not None:
        env["CRAB_BILLING_BENCH_DATABASE_FILE"] = str(url)
    run = subprocess.run(
        [binary, "--exact", SUITE + profile, "--ignored", "--nocapture", "--test-threads=1"],
        stdout=subprocess.PIPE, text=True, cwd=ROOT, env=env,
    )
    print(run.stdout, flush=True)
    run.check_returncode()
    return run.stdout


def qualify(binary, profile, cellar_only=False):
    if cellar_only:
        with tempfile.TemporaryDirectory(dir=ROOT / "target") as scratch:
            return run_profile(binary, profile, scratch)

    password = secrets.token_hex(32)
    container = docker(
        "run", "-d", "--rm", "--publish", "127.0.0.1::5432",
        "-e", "POSTGRES_PASSWORD", "-e", f"POSTGRES_DB={DATABASE}", "postgres:17-alpine",
        env=dict(os.environ, POSTGRES_PASSWORD=password),
    )
    try:
        address = docker("port", container, "5432")
        # The temporary initialization server listens only on its Unix socket.
        for _ in range(120):
            if subprocess.run(
                ["docker", "exec", container, "pg_isready", "-h", "127.0.0.1",
                 "-U", "postgres", "-d", DATABASE], stdout=subprocess.DEVNULL,
            ).returncode == 0:
                break
            time.sleep(0.5)
        else:
            raise RuntimeError("PostgreSQL did not become ready")
        docker(
            "exec", "-i", container, "psql", "-v", "ON_ERROR_STOP=1",
            "-U", "postgres", "-d", DATABASE, "-q",
            input=(SERVER / "src/billing/schema.sql").read_text(),
        )
        with tempfile.TemporaryDirectory(dir=ROOT / "target") as scratch:
            url = Path(scratch) / "database-url"
            url.write_text(f"postgres://postgres:{password}@{address}/{DATABASE}?sslmode=disable")
            return run_profile(binary, profile, scratch, url)
    finally:
        docker("stop", container)


def measurements(output, cellar_only=False):
    rows = {}
    # The test harness prefixes the first measurement with the test name.
    for backend, case, rate, p50, p95, p99 in re.findall(
        r"(postgres|cellar) ((?:Egress|Upload) payers=\d+ clients=\d+) "
        r"ops/s=([\d.]+) p50_us=(\d+) p95_us=(\d+) p99_us=(\d+)", output
    ):
        if (backend, case) in rows:
            raise RuntimeError(f"Duplicate measurement for {backend} {case}")
        rows[backend, case] = (float(rate), int(p50), int(p95), int(p99))
    expected = {
        (backend, f"{work} payers={payers} clients={clients}")
        for backend in (("cellar",) if cellar_only else ("postgres", "cellar"))
        for work in ("Egress", "Upload")
        for payers, clients in ((1, 1), (1, 8), (8, 8))
    }
    if rows.keys() != expected:
        raise RuntimeError("Expected six workloads on each backend")
    return rows


def compare(rounds):
    failed = False
    for backend, case in rounds[0]:
        if backend != "postgres":
            continue
        print(case)
        results = {}
        for name in ("postgres", "cellar"):
            values = zip(*(run[name, case] for run in rounds))
            rate, p50, p95, p99 = map(median, values)
            print(f"  {name} ops/s={rate} p50_us={p50} p95_us={p95} p99_us={p99}")
            results[name] = (rate, p50, p95, p99)
        regressions = [
            metric for metric, current, baseline in zip(
                ("ops/s", "p50", "p95", "p99"), results["cellar"], results["postgres"]
            )
            if (current < baseline if metric == "ops/s" else current > baseline)
        ]
        if regressions:
            print("  Cellar regressed on " + ", ".join(regressions))
            failed = True
    return not failed


def compare_baseline(current, original):
    passed = True
    for backend, case in current[0]:
        if backend != "cellar":
            continue
        before, after = (
            list(map(median, zip(*(run[backend, case] for run in rows))))
            for rows in (original, current)
        )
        print(f"{case} Cellar ops/s {before[0]} -> {after[0]}, p99_us {before[3]} -> {after[3]}")
        if after[0] < before[0] or after[3] > before[3]:
            passed = False
    return passed


def benchmark(binary, baseline=None, cellar_only=False):
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as scratch:
        subprocess.run(
            [binary, SUITE, "--test-threads=1"], cwd=ROOT, check=True,
            env=dict(os.environ, TMPDIR=scratch),
        )
    results = {profile: [] for profile in PROFILES}
    previous = {profile: [] for profile in PROFILES}
    # Rotate the profiles and alternate which build runs first in each pair.
    builds = [("current", binary, results)]
    if baseline is not None:
        builds.append(("baseline", baseline, previous))
    for i in range(len(PROFILES)):
        for profile in PROFILES[i:] + PROFILES[:i]:
            for name, executable, samples in builds:
                load = f"{os.getloadavg()[0]:.2f}" if hasattr(os, "getloadavg") else "unavailable"
                print(f"Round {i + 1} {profile} load_1m={load} cpus={os.cpu_count()} build={name}", flush=True)
                output = qualify(executable, profile, cellar_only)
                peaks = [int(n) for n in re.findall(r"peak_in_flight=(\d+)", output)]
                expected = 1 if profile == "serial_capacity" else 2
                if len(peaks) != 6 or max(peaks) != expected:
                    raise RuntimeError(f"Commit concurrency was not exercised for {profile}: {peaks}")
                samples[profile].append(measurements(output, cellar_only))
            builds.reverse()
    passed = []
    for profile, runs in results.items():
        print(f"Median results for {profile}")
        if cellar_only:
            for key in runs[0]:
                rate, p50, p95, p99 = map(median, zip(*(run[key] for run in runs)))
                print(f"  {key[1]} ops/s={rate} p50_us={p50} p95_us={p95} p99_us={p99}")
        parity = cellar_only or compare(runs)
        if baseline is not None and not compare_baseline(runs, previous[profile]):
            print("  Throughput or p99 regressed against the prior Cellar build")
            continue
        if parity:
            passed.append(profile)
    if cellar_only and baseline is None:
        return
    if not any(profile in passed for profile in PROFILES[1:]):
        raise SystemExit("Capacity benchmark failed. Keep PostgreSQL authoritative.")
    print("Passed all workloads:", ", ".join(passed))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, help="Saved release test binary from the prior checkout")
    parser.add_argument("--cellar-only", action="store_true",
                        help="Measure Cellar without starting or connecting to PostgreSQL")
    args = parser.parse_args()
    original = args.baseline.resolve(strict=True) if args.baseline is not None else None
    benchmark(build(), original, args.cellar_only)
