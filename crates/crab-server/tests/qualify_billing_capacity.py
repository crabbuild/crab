#!/usr/bin/env python3
"""Measure Cellar reservations with a disposable object bucket, without contacting Stripe."""

import argparse
import json
import os
from pathlib import Path
import re
from statistics import median
import subprocess
import tempfile


SERVER = Path(__file__).resolve().parents[1]
ROOT = SERVER.parents[1]
SUITE = "cells::billing::tests::"
PROFILES = ("serial_capacity", "concurrent_capacity", "concurrent_capacity_longer_wal")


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


def run_profile(binary, profile, scratch):
    env = dict(os.environ, TMPDIR=scratch)
    run = subprocess.run(
        [binary, "--exact", SUITE + profile, "--ignored", "--nocapture", "--test-threads=1"],
        stdout=subprocess.PIPE, text=True, cwd=ROOT, env=env,
    )
    print(run.stdout, flush=True)
    run.check_returncode()
    return run.stdout


def measurements(output):
    rows = {}
    # The test harness prefixes the first measurement with the test name.
    for case, rate, p50, p95, p99 in re.findall(
        r"cellar ((?:Egress|Upload) payers=\d+ clients=\d+) "
        r"ops/s=([\d.]+) p50_us=(\d+) p95_us=(\d+) p99_us=(\d+)", output
    ):
        if case in rows:
            raise RuntimeError(f"Duplicate measurement for {case}")
        rows[case] = (float(rate), int(p50), int(p95), int(p99))
    expected = {
        f"{work} payers={payers} clients={clients}"
        for work in ("Egress", "Upload")
        for payers, clients in ((1, 1), (1, 8), (8, 8))
    }
    if rows.keys() != expected:
        raise RuntimeError("Expected six Cellar workloads")
    return rows


def compare_baseline(current, original):
    passed = True
    for case in current[0]:
        before, after = (
            list(map(median, zip(*(run[case] for run in rows))))
            for rows in (original, current)
        )
        print(f"{case} Cellar ops/s {before[0]} -> {after[0]}, p99_us {before[3]} -> {after[3]}")
        if after[0] < before[0] or after[3] > before[3]:
            passed = False
    return passed


def benchmark(binary, baseline=None):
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
                with tempfile.TemporaryDirectory(dir=ROOT / "target") as scratch:
                    output = run_profile(executable, profile, scratch)
                peaks = [int(n) for n in re.findall(r"peak_in_flight=(\d+)", output)]
                expected = 1 if profile == "serial_capacity" else 2
                if len(peaks) != 6 or max(peaks) != expected:
                    raise RuntimeError(f"Commit concurrency was not exercised for {profile}: {peaks}")
                samples[profile].append(measurements(output))
            builds.reverse()
    passed = []
    for profile, runs in results.items():
        print(f"Median results for {profile}")
        for case in runs[0]:
            rate, p50, p95, p99 = map(median, zip(*(run[case] for run in runs)))
            print(f"  {case} ops/s={rate} p50_us={p50} p95_us={p95} p99_us={p99}")
        if baseline is not None and not compare_baseline(runs, previous[profile]):
            print("  Throughput or p99 regressed against the prior Cellar build")
            continue
        passed.append(profile)
    if baseline is None:
        return
    if not any(profile in passed for profile in PROFILES[1:]):
        raise SystemExit("No concurrent profile matched prior throughput and p99.")
    print("Passed all workloads:", ", ".join(passed))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, help="Saved release test binary from the prior checkout")
    args = parser.parse_args()
    original = args.baseline.resolve(strict=True) if args.baseline is not None else None
    benchmark(build(), original)
