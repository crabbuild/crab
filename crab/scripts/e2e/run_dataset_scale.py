#!/usr/bin/env python3
"""Run a Crab dataset qualification against an isolated loopback RustFS origin."""

from __future__ import annotations

import argparse
from decimal import Decimal
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import secrets
import shutil
import socket
import subprocess
import time


REPO = Path(__file__).resolve().parents[3]
TESTS = {
    "taxi": "api::datasets::qualification::taxi::rustfs_taxi",
    "mb": "api::datasets::qualification::rustfs_dataset_baseline",
    "gb": "api::datasets::qualification::pilot::rustfs_dataset_pilot",
    "sharded-smoke": "api::datasets::qualification::pilot::rustfs_dataset_pilot",
}
DERIVED_INDEX_PATH = "/v2/derived/dataset-index-v2/"
DERIVED_SHARDS_PATH = "/v2/derived/dataset-shards-v1/"
GIB = 1024**3


def sha256(path: Path) -> str:
    with path.open("rb") as data:
        return hashlib.file_digest(data, "sha256").hexdigest()


def build_binary(env: dict[str, str]) -> Path:
    proc = subprocess.run(
        ["cargo", "test", "-p", "crab-server", "--locked", "--lib", "--no-run",
         "--message-format=json"],
        cwd=REPO, env=env, text=True, stdout=subprocess.PIPE,
    )
    records = [json.loads(line) for line in proc.stdout.splitlines() if line.startswith("{")]
    if proc.returncode:
        for record in records:
            if record.get("reason") == "compiler-message":
                print(record["message"].get("rendered", ""), end="")
        raise SystemExit(proc.returncode)
    return next(
        Path(item["executable"])
        for item in records
        if item.get("reason") == "compiler-artifact"
        and item["target"]["name"] == "crab_server"
        and item["profile"]["test"]
        and item.get("executable")
    )


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def sample_process(pid: int) -> tuple[int, int]:
    sample = subprocess.run(
        ["ps", "-o", "rss=", "-o", "time=", "-p", str(pid)],
        text=True, capture_output=True, timeout=10,
    )
    parts = sample.stdout.split()
    if not parts:
        return 0, 0
    rss, clock = parts
    days, separator, clock = clock.partition("-")
    seconds = Decimal(days) * 86400 if separator else 0
    for index, part in enumerate(reversed((clock if separator else days).split(":"))):
        seconds += Decimal(part) * 60**index
    return int(rss) * 1024, int(seconds * 1_000_000_000)


def sample_disk(directory: Path) -> int:
    # Per-shard staging is removed while measurements are in flight. Count
    # entries that still exist and retain the maximum of completed snapshots.
    def walk_error(error: OSError) -> None:
        if not isinstance(error, FileNotFoundError):
            raise error

    total = 0
    links = set()
    for root, _, files in os.walk(directory, onerror=walk_error):
        for name in files:
            try:
                entry = (Path(root) / name).lstat()
            except FileNotFoundError:
                continue
            if entry.st_nlink > 1:
                key = (entry.st_dev, entry.st_ino)
                if key in links:
                    continue
                links.add(key)
            total += entry.st_blocks * 512
    return total


def measure(
    binary: Path, tier: str, env: dict[str, str], directory: Path, rustfs: subprocess.Popen
) -> dict[str, int]:
    peak_test_rss = peak_origin_rss = peak_disk = samples = 0
    test_cpu = origin_cpu = 0
    with (directory / "test.log").open("w") as log:
        with subprocess.Popen(
            [str(binary), TESTS[tier], "--exact", "--ignored", "--nocapture", "--test-threads=1"],
            cwd=REPO, env=env, stdout=log, stderr=subprocess.STDOUT,
        ) as test:
            try:
                budget_minutes = 45 if tier in ("gb", "taxi") else 20
                deadline = time.monotonic() + budget_minutes * 60
                while test.poll() is None:
                    if rustfs.poll() is not None:
                        test.terminate()
                        raise RuntimeError(f"RustFS exited during dataset qualification ({rustfs.returncode})")
                    if time.monotonic() >= deadline:
                        test.terminate()
                        raise RuntimeError(f"{tier} dataset test exceeded its {budget_minutes}-minute budget")
                    if shutil.disk_usage(directory).free < GIB:
                        test.terminate()
                        raise RuntimeError("dataset qualification stopped below 1 GiB free on its volume")
                    rss, cpu = sample_process(test.pid)
                    peak_test_rss = max(peak_test_rss, rss)
                    test_cpu = max(test_cpu, cpu)
                    rss, cpu = sample_process(rustfs.pid)
                    peak_origin_rss = max(peak_origin_rss, rss)
                    origin_cpu = max(origin_cpu, cpu)
                    peak_disk = max(peak_disk, sample_disk(directory))
                    samples += 1
                    time.sleep(0.5)
                if test.returncode:
                    raise RuntimeError(f"dataset test failed; see {directory / 'test.log'}")
            finally:
                if test.poll() is None:
                    test.kill()
    usage = {
        "sample_count": samples,
        "test_peak_rss_bytes": peak_test_rss,
        "origin_peak_rss_bytes": peak_origin_rss,
        "run_directory_peak_allocated_bytes": peak_disk,
    }
    if tier != "mb":
        usage.update(test_sampled_cpu_ns=test_cpu, origin_sampled_cpu_ns=origin_cpu)
    return usage


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tier", required=True, choices=TESTS)
    parser.add_argument("--run-id", required=True)
    parser.add_argument("--report", required=True, type=Path)
    parser.add_argument("--rustfs-bin", default="rustfs")
    parser.add_argument("--binary", type=Path, help="Previously built crab-server lib test binary")
    parser.add_argument("--taxi-dir", type=Path, help="Local checkout with inventory.json and 48 hydrated Parquet files")
    args = parser.parse_args()
    if (args.tier == "taxi") != (args.taxi_dir is not None):
        parser.error("--taxi-dir must be supplied exactly for the taxi tier")
    if args.taxi_dir:
        source = args.taxi_dir.resolve(strict=True)
        if not (source / "inventory.json").is_file():
            parser.error("missing inventory.json in the taxi checkout")
        for year in range(2016, 2020):
            for month in range(1, 13):
                path = source / "data" / f"yellow_tripdata_{year}-{month:02d}.parquet"
                if not path.is_file() or path.stat().st_size < 1024:
                    parser.error(f"missing or unhydrated taxi file {path.name}")
    if not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,62}", args.run_id):
        parser.error("run ID must be a short lowercase name")
    mounted = (Path.home() / "Workspace").resolve(strict=True)
    target = Path(os.environ["CARGO_TARGET_DIR"]).resolve(strict=True)
    if not mounted.is_mount() or not target.is_relative_to(mounted / "crabbuild-target"):
        parser.error("CARGO_TARGET_DIR must be on the mounted Workspace volume")
    report_path = args.report.resolve()
    if not report_path.is_relative_to(target) or report_path.exists():
        parser.error("report must be a new path beneath CARGO_TARGET_DIR")
    required_gib = 16 if args.tier in ("gb", "taxi") else 4
    if shutil.disk_usage(target).free < required_gib * GIB:
        parser.error(f"the {args.tier} run requires {required_gib} GiB free on its volume")
    directory = target / "dataset-qualification" / args.run_id
    directory.mkdir(parents=True, exist_ok=False)
    for name in ("rustfs", "tmp"):
        (directory / name).mkdir()
    env = dict(os.environ, TMPDIR=str(directory / "tmp"), RUST_MIN_STACK="8388608")
    if args.taxi_dir:
        env["CRAB_DATASET_TAXI_DIR"] = str(source)
    if args.binary:
        binary = args.binary.resolve(strict=True)
        build = "prebuilt"
    else:
        subprocess.run(["npm", "run", "build", "--prefix", "packages/ui"], cwd=REPO, env=env, check=True)
        binary = build_binary(env)
        build = "current_checkout"
        if shutil.disk_usage(target).free < required_gib * GIB:
            parser.error(f"the {args.tier} run requires {required_gib} GiB free after the build")

    build_sha = sha256(binary)
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=REPO, text=True).strip()
    dirty = bool(subprocess.check_output(["git", "status", "--porcelain"], cwd=REPO))
    port = free_port()
    endpoint = f"http://127.0.0.1:{port}"
    for name in ("AWS_SESSION_TOKEN", "AWS_PROFILE", "AWS_DEFAULT_PROFILE", "AWS_ENDPOINT_URL"):
        env.pop(name, None)
    local_key = "crab-dataset-fixture"
    local_secret = secrets.token_hex(24)
    env.update(
        AWS_ACCESS_KEY_ID=local_key,
        AWS_SECRET_ACCESS_KEY=local_secret,
        AWS_DEFAULT_REGION="us-east-1",
        AWS_EC2_METADATA_DISABLED="true",
        AWS_PAGER="",
        CRAB_HTTP_CELL_TEST_ENDPOINT=endpoint,
        CRAB_HTTP_CELL_TEST_BUCKET="dataset-scale",
        CRAB_HTTP_CELL_TEST_PREFIX=args.run_id,
        CRAB_DATASET_QUALIFICATION_DIR=str(directory),
        CRAB_DATASET_QUALIFICATION_TIER=args.tier,
    )
    origin_env = dict(env, RUSTFS_ACCESS_KEY=local_key, RUSTFS_SECRET_KEY=local_secret,
                      RUSTFS_CONSOLE_ENABLE="false")
    version = subprocess.check_output([args.rustfs_bin, "--version"], text=True).splitlines()[0]
    with (directory / "rustfs.log").open("w") as log:
        with subprocess.Popen(
            [args.rustfs_bin, "server", "--address", f"127.0.0.1:{port}", str(directory / "rustfs")],
            env=origin_env, stdout=log, stderr=subprocess.STDOUT,
        ) as origin:
            try:
                aws = ["aws", "--endpoint-url", endpoint, "s3api"]
                for _ in range(90):
                    probe = subprocess.run(
                        [*aws, "list-buckets"], env=env,
                        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10,
                    )
                    if probe.returncode == 0:
                        break
                    if origin.poll() is not None:
                        raise RuntimeError("isolated RustFS exited during startup")
                    time.sleep(0.25)
                else:
                    raise RuntimeError("RustFS did not reach authenticated S3 readiness")
                subprocess.run(
                    [*aws, "create-bucket", "--bucket", env["CRAB_HTTP_CELL_TEST_BUCKET"]],
                    env=env, check=True, stdout=subprocess.DEVNULL,
                )
                resources = measure(binary, args.tier, env, directory, origin)
                inventory = subprocess.check_output(
                    [*aws, "list-objects-v2", "--bucket", env["CRAB_HTTP_CELL_TEST_BUCKET"],
                     "--prefix", args.run_id + "/", "--output", "json"],
                    env=env, text=True, timeout=30,
                )
                families = (DERIVED_INDEX_PATH,) if args.tier == "mb" else (
                    DERIVED_INDEX_PATH, DERIVED_SHARDS_PATH,
                )
                derived_sizes = [item["Size"] for item in json.loads(inventory)["Contents"]
                                 if any(prefix in item["Key"] for prefix in families)]
            finally:
                if origin.poll() is None:
                    origin.terminate()
                    try:
                        origin.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        origin.kill()

    observations = json.loads((directory / "observations.json").read_text())
    if sha256(binary) != build_sha:
        raise RuntimeError("the test binary changed during dataset qualification")
    report = {
        "schema": "crab.dataset-scale",
        "version": 1 if args.tier == "mb" else 3,
        "tier": args.tier,
        "run_id": args.run_id,
        "entry_point": "repository_http",
        "provider": {"kind": "rustfs", "version": version, "topology": "loopback"},
        "host": {"os": platform.system(), "arch": platform.machine()},
        "build": {"mode": build, "binary_sha256": build_sha, "checkout": revision,
                  "checkout_dirty": dirty},
        "measurement": {
            "object_response_bytes": "declared successful object response ranges",
            "cold_first": "first row request after index publication",
            "warm": "same server after first row request",
            "resource_sampling_interval_ms": 500,
        },
        "resources": resources,
        "derived_storage": {"objects": len(derived_sizes), "stored_bytes": sum(derived_sizes)},
        "observations": observations,
    }
    if args.tier == "taxi":
        report["measurement"].update(
            cold_first="dataset metadata and LFS ranges evicted before solo and eight-reader last-row reads",
            warm="identical last-row read immediately after cold solo",
            io_scope="derived objects and Git LFS, including verification receipts",
            source_response_bytes="declared successful LFS object response ranges",
        )
    elif args.tier != "mb":
        cold_cache_policy = observations.pop("cold_cache_policy", None)
        if not isinstance(cold_cache_policy, str) or not cold_cache_policy:
            raise RuntimeError("the test binary did not report its dataset cache policy")
        if not isinstance(observations.get("mixed"), dict):
            raise RuntimeError("the test binary did not report its mixed traffic observations")
        report["measurement"].update(
            cold_first=cold_cache_policy,
            warm="same server after the preceding reads for the same operation",
            io_scope="solo request and concurrent wave aggregate",
            source_response_bytes="declared successful native xorb response ranges",
        )
    with report_path.open("x", encoding="utf-8") as destination:
        json.dump(report, destination, indent=2)
        destination.write("\n")
    # Each run owns its origin directory. The fixture is reproducible and the
    # reports and logs are the evidence retained between independent runs.
    shutil.rmtree(directory / "rustfs")
    (directory / "train.jsonl").unlink(missing_ok=True)
    print(f"Retained dataset qualification report at {report_path}")


if __name__ == "__main__":
    main()
