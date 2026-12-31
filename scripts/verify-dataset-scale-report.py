#!/usr/bin/env python3
"""Validate a measured Crab dataset qualification report."""

from __future__ import annotations

import argparse
from collections.abc import Iterable
import hashlib
import json
from pathlib import Path
import re


OPERATIONS = {
    "build", "cold_first", "warm_first", "warm_deep", "warm_filter", "warm_search", "profile",
}
SAMPLE_FIELDS = {
    "duration_ns", "metadata_requests", "body_requests", "range_requests", "object_response_bytes",
}
RESOURCE_FIELDS = {
    "sample_count", "test_peak_rss_bytes", "origin_peak_rss_bytes", "run_directory_peak_allocated_bytes",
}
# Independent reference for the ordered fixture and selected rows. Bump the
# fixture version and recompute both digests if the generated dataset changes.
FIXTURE_BYTES = 120_618_826
SOURCE_SHA256 = "b71b7874a14d2f006e63fcf95bbc77b5eb7789efa2167c9d5842b75b55ef4a56"
EXPECTED_ROWS_SHA256 = "440924132034c219a6deb32b0e76d879d029c3fa9afbed2f36c7d6c884908b9e"
TIERS = {"mb", "gb", "sharded-smoke", "taxi"}
READERS = 32
PEER_READERS = 4
PILOT_OPERATIONS = ("first", "deep", "equality", "miss")
PILOT_READ_FIELDS = SAMPLE_FIELDS - {"duration_ns"} | {"source_response_bytes"}
READER_FIELDS = {"readers", "correct", "statuses", "durations_ns"}


def require(condition: bool, detail: str) -> None:
    if not condition:
        raise ValueError(detail)


def unique_keys(fields: list[tuple[str, object]]) -> dict:
    document = dict(fields)
    require(len(document) == len(fields), "duplicate report field")
    return document


def integer(value: object, field: str, minimum: int = 0) -> int:
    require(type(value) is int and value >= minimum, f"{field} must be an integer ≥ {minimum}")
    return value


def hex_digest(value: object, digits: int, field: str) -> str:
    require(isinstance(value, str) and bool(re.fullmatch(rf"[0-9a-f]{{{digits}}}", value)),
            f"{field} must be a lowercase {digits}-digit hex digest")
    return value


def verify(path: Path, tier: str) -> dict:
    report = json.loads(path.read_text(), object_pairs_hook=unique_keys)
    require(isinstance(report, dict), "expected a report object")
    require(set(report) == {
        "schema", "version", "tier", "run_id", "entry_point", "provider", "host", "build",
        "measurement", "resources", "derived_storage", "observations",
    }, "unexpected or missing report fields")
    version = 1 if tier == "mb" else 3
    require(report["schema"] == "crab.dataset-scale" and type(report["version"]) is int
            and report["version"] == version, "unsupported report schema")
    require(tier in TIERS and report["tier"] == tier, "unsupported or mismatched qualification tier")
    require(report["entry_point"] == "repository_http", "report must measure the repository HTTP path")
    require(isinstance(report["run_id"], str) and bool(re.fullmatch(r"[a-z0-9][a-z0-9-]{0,62}", report["run_id"])),
            "invalid run ID")
    origin = report["provider"]
    require(isinstance(origin, dict) and set(origin) == {"kind", "version", "topology"}
            and origin["kind"] == "rustfs" and origin["topology"] == "loopback"
            and isinstance(origin["version"], str) and bool(re.fullmatch(r"rustfs [0-9][a-zA-Z0-9.+-]*", origin["version"])),
            "qualification requires an identified RustFS loopback origin")
    host = report["host"]
    require(isinstance(host, dict) and set(host) == {"os", "arch"}
            and all(isinstance(value, str) and bool(re.fullmatch(r"[a-zA-Z0-9_-]+", value)) for value in host.values()),
            "host OS and architecture are required")
    build = report["build"]
    require(isinstance(build, dict) and set(build) == {"mode", "binary_sha256", "checkout", "checkout_dirty"}
            and build["mode"] in ("prebuilt", "current_checkout")
            and type(build["checkout_dirty"]) is bool, "invalid build evidence")
    hex_digest(build["checkout"], 40, "checkout")
    hex_digest(build["binary_sha256"], 64, "binary_sha256")
    measurement = {
        "object_response_bytes": "declared successful object response ranges",
        "cold_first": "first row request after index publication",
        "warm": "same server after first row request",
        "resource_sampling_interval_ms": 500,
    }
    if tier == "taxi":
        measurement.update(
            cold_first="dataset metadata and LFS ranges evicted before solo and eight-reader last-row reads",
            warm="identical last-row read immediately after cold solo",
            io_scope="derived objects and Git LFS, including verification receipts",
            source_response_bytes="declared successful LFS object response ranges",
        )
    elif tier != "mb":
        measurement.update(
            cold_first="dataset metadata, retained projections, and verified range caches evicted before each cold solo request and wave; RustFS and Git caches retained",
            warm="same server after the preceding reads for the same operation",
            io_scope="solo request and concurrent wave aggregate",
            source_response_bytes="declared successful native xorb response ranges",
        )
    require(report["measurement"] == measurement, "measurement boundaries differ from the tier contract")
    resources = report["resources"]
    resource_fields = RESOURCE_FIELDS if tier == "mb" else RESOURCE_FIELDS | {
        "test_sampled_cpu_ns", "origin_sampled_cpu_ns",
    }
    require(isinstance(resources, dict) and set(resources) == resource_fields, "missing resource observations")
    for name in resource_fields:
        integer(resources[name], name, minimum=1)
    derived = report["derived_storage"]
    require(isinstance(derived, dict) and set(derived) == {"objects", "stored_bytes"},
            "missing derived storage observations")
    # The legacy fixture publishes Parquet, SQLite and profile objects. Its
    # readiness receipt may live in the Repository Cell or in object storage.
    integer(derived["objects"], "derived_storage.objects", minimum=3 if tier == "mb" else 4)
    integer(derived["stored_bytes"], "derived_storage.stored_bytes", minimum=1)

    if tier == "mb":
        verify_baseline(report["observations"])
    elif tier == "taxi":
        verify_taxi(report["observations"])
        require(derived["stored_bytes"] * 100 < report["observations"]["stored_source_bytes"],
                "taxi index must stay below one percent of source bytes")
        require(resources["test_peak_rss_bytes"] <= 1024**3, "taxi test process exceeded 1 GiB RSS")
    else:
        verify_pilot(report["observations"], tier)
    return report


def verify_taxi(data: dict) -> None:
    # Independent DuckDB counts and column chunk sizes for the pinned monthly files.
    require(isinstance(data, dict) and set(data) == {
        "fixture", "source_sha256", "stored_source_bytes", "rows", "shards", "ingest_ns",
        "counts", "build", "reuse", "cold", "warm", "concurrent",
    }, "missing taxi observations")
    require(data["fixture"] == "nyc-yellow-2016-2019"
            and data["source_sha256"] == "35d4194d49b94cc6a84eb0b006f5474753879c52649a38c3123863b3902009d3"
            and integer(data["stored_source_bytes"], "stored_source_bytes") == 6_135_700_517
            and integer(data["rows"], "rows") == 432_101_963
            and integer(data["shards"], "shards") == 48, "taxi fixture mismatch")
    integer(data["ingest_ns"], "ingest_ns", minimum=1)
    expected = [502827, 294424268, 134348174, 2130878, 695766, 50]
    require(data["counts"] == [{"payment_type": k, "n": n} for k, n in enumerate(expected)],
            "taxi payment counts differ from DuckDB")
    fields = SAMPLE_FIELDS | {"source_heads", "source_ranges", "source_bytes", "dataset_reads"}
    for name in ("build", "reuse", "cold", "warm", "concurrent"):
        sample = data[name]
        build = name in ("build", "reuse")
        require(isinstance(sample, dict) and set(sample) == fields | ({"commit"} if build else {"readers"}),
                f"missing taxi evidence for {name}")
        for field in fields:
            integer(sample[field], f"{name}.{field}", minimum=1 if field == "duration_ns" else 0)
        if build:
            hex_digest(sample["commit"], 40, "commit")
        else:
            count = 8 if name == "concurrent" else 1
            require(integer(sample["readers"], "readers") == count, f"incomplete {name} requests")
            require(sample["dataset_reads"] == (0 if name == "warm" else 7),
                    f"unexpected {name} read count")
        if name == "build":
            budget = (48, 144, 66_681_233 + 48 * (65_536 + 4))
        elif name in ("warm", "reuse"):
            budget = (0, 0, 0)
        else:
            budget = (1, 1, 1_151_941)
        require((sample["source_heads"], sample["source_ranges"], sample["source_bytes"]) == budget,
                f"unexpected taxi source reads for {name}")
        require(sample["source_heads"] <= sample["metadata_requests"]
                and sample["source_ranges"] <= sample["range_requests"] <= sample["body_requests"]
                and sample["source_bytes"] <= sample["object_response_bytes"]
                and sample["dataset_reads"] <= sample["metadata_requests"] + sample["body_requests"],
                f"inconsistent taxi measurements for {name}")
    require(data["build"]["commit"] != data["reuse"]["commit"], "reuse needs a different revision")


def verify_baseline(data: dict) -> None:
    require(isinstance(data, dict) and set(data) == {
        "fixture", "stored_source_bytes", "decoded_fixture_bytes", "source_sha256",
        "ordered_expected_rows_sha256", "rows", "commit", "shards", "operations",
    }, "unexpected or missing dataset observations")
    require(data["fixture"] == "nested-jsonl-v1", "unexpected dataset fixture")
    size = integer(data["stored_source_bytes"], "stored_source_bytes")
    require(size == FIXTURE_BYTES, "fixture byte count mismatch")
    shards = data["shards"]
    require(integer(data["decoded_fixture_bytes"], "decoded_fixture_bytes") == size
            and isinstance(shards, list) and len(shards) == 1
            and integer(shards[0], "shard size") == size,
            "fixture must be the declared single uncompressed JSONL file")
    require(integer(data["rows"], "rows") == 32_768, "fixture row count mismatch")
    hex_digest(data["commit"], 40, "commit")
    require(data["source_sha256"] == SOURCE_SHA256, "fixture source digest mismatch")
    require(data["ordered_expected_rows_sha256"] == EXPECTED_ROWS_SHA256, "fixture row digest mismatch")
    operations = data["operations"]
    require(isinstance(operations, dict) and set(operations) == OPERATIONS, "missing qualifying operations")
    for name, sample in operations.items():
        require(isinstance(sample, dict) and set(sample) == SAMPLE_FIELDS, f"invalid sample for {name}")
        integer(sample["duration_ns"], f"{name}.duration_ns", minimum=1)
        for field in SAMPLE_FIELDS - {"duration_ns"}:
            integer(sample[field], f"{name}.{field}")
        require(sample["range_requests"] <= sample["body_requests"], f"invalid range count for {name}")
    require(operations["build"]["object_response_bytes"] >= size, "build did not observe a source read")
    require(operations["cold_first"]["object_response_bytes"] > operations["warm_first"]["object_response_bytes"],
            "cold and warm index loading evidence is missing")


def ordered_pilot_answers(groups: Iterable[Iterable[int]]) -> str:
    """Independent oracle for the published fixture and query boundary positions."""
    expected = hashlib.sha256()
    for ids in groups:
        rows = [
            {"row_idx": row, "row": {
                "key": str(9_007_199_254_740_993 + row - (row > 0 and row % 1024 == 0)),
                "label": f"shard-{row // 4096}-v0",
                "group": str(row // 1024),
                "active": row % 2 == 0,
            }} for row in ids
        ]
        expected.update(json.dumps(rows, sort_keys=True, separators=(",", ":")).encode())
    return expected.hexdigest()


def pilot_reads(sample: object, name: str, count: int | None = None) -> dict:
    require(isinstance(sample, dict) and set(sample) == PILOT_READ_FIELDS, f"missing reads for {name}")
    for key in PILOT_READ_FIELDS:
        integer(sample[key], f"{name}.{key}")
    require(sample["range_requests"] <= sample["body_requests"]
            and sample["source_response_bytes"] <= sample["object_response_bytes"],
            f"inconsistent read attribution for {name}")
    if count is not None:
        require(sample["body_requests"] <= count * 192, f"{name} exceeds the body request budget")
        require(sample["source_response_bytes"] <= count * 32 * 1024**2,
                f"{name} exceeds the source read budget")
        require(sample["object_response_bytes"] <= count * 64 * 1024**2,
                f"{name} exceeds the total object response budget")
    return sample


def verify_readers(wave: dict, name: str, count: int) -> list[int]:
    require(integer(wave["readers"], f"{name}.readers") == count
            and integer(wave["correct"], f"{name}.correct") == count,
            f"wrong or incomplete concurrent results for {name}")
    statuses = wave["statuses"]
    require(isinstance(statuses, dict) and set(statuses) == {"200"}
            and integer(statuses["200"], f"{name} successful statuses") == count,
            f"unexpected response statuses for {name}")
    samples_ns = wave["durations_ns"]
    require(isinstance(samples_ns, list) and len(samples_ns) == count, f"incomplete durations for {name}")
    times = [integer(item, f"{name} reader duration", 1) for item in samples_ns]
    require(times == sorted(times), f"unordered reader durations for {name}")
    return times


def verify_dataset_wave(wave: dict, name: str) -> list[int]:
    duration = integer(wave["duration_ns"], f"{name} wave duration", 1)
    times = verify_readers(wave, name, READERS)
    require(times[-1] <= duration, f"reader lasted longer than {name} wave")
    return times


def verify_wave(wave: object, name: str, gb: bool) -> dict:
    require(isinstance(wave, dict) and set(wave) == READER_FIELDS | {"duration_ns", "reads"},
            f"missing wave for {name}")
    times = verify_dataset_wave(wave, name)
    if gb:
        bound = 3_000_000_000 if name.startswith("cold_") else 750_000_000
        require(times[30] <= bound, f"{name} exceeds the 32-reader p95 latency gate")
    return pilot_reads(wave["reads"], f"{name} wave aggregate", READERS)


def verify_peers(peers: object, name: str) -> None:
    require(isinstance(peers, dict) and set(peers) == {"git_fetch", "repository_refs"},
            f"missing Git or repository-ref peers for {name}")
    for kind, sample in peers.items():
        require(isinstance(sample, dict) and set(sample) == READER_FIELDS,
                f"invalid {kind} sample for {name}")
        verify_readers(sample, f"{name} {kind}", PEER_READERS)


def verify_mixed(mixed: object) -> None:
    require(isinstance(mixed, dict) and set(mixed) == {"baseline", "waves"},
            "missing mixed dataset and Git traffic")
    baseline = mixed["baseline"]
    require(isinstance(baseline, dict) and set(baseline) == {"peers", "reads"},
            "missing mixed-traffic peer baseline")
    verify_peers(baseline["peers"], "peer baseline")
    pilot_reads(baseline["reads"], "peer baseline")
    waves = mixed["waves"]
    require(isinstance(waves, dict) and set(waves) == {"cold", "warm"},
            "missing cold or warm mixed traffic")
    for condition, wave in waves.items():
        name = f"{condition} mixed traffic"
        require(isinstance(wave, dict) and set(wave) == {"dataset", "peers", "reads", "puts"},
                f"missing observations for {name}")
        dataset = wave["dataset"]
        require(isinstance(dataset, dict) and set(dataset) == READER_FIELDS | {"duration_ns"},
                f"missing dataset cohort for {name}")
        verify_dataset_wave(dataset, f"{name} dataset")
        verify_peers(wave["peers"], name)
        pilot_reads(wave["reads"], name)
        integer(wave["puts"], f"{name} puts")


def verify_pilot(data: dict, tier: str) -> None:
    require(isinstance(data, dict) and set(data) == {
        "fixture", "commit", "rows", "shards", "stored_source_bytes", "decoded_payload_bytes",
        "source_sha256", "ordered_expected_rows_sha256", "ingest_ns", "build", "operations", "update", "spread", "mixed",
    }, "unexpected or missing native pilot observations")
    gb = tier == "gb"
    shard_count, payload = (40, 65_536) if gb else (5, 4096)
    fixture = "wide-parquet-v1-10gib" if gb else "wide-parquet-v1-smoke"
    require(data["fixture"] == fixture, "unexpected native pilot fixture")
    rows = integer(data["rows"], "rows")
    require(rows == shard_count * 4096, "native pilot row count mismatch")
    require(integer(data["decoded_payload_bytes"], "decoded payload bytes") == rows * payload,
            "native pilot payload dimensions mismatch")
    shards = data["shards"]
    require(isinstance(shards, list) and len(shards) == shard_count, "native pilot shard count mismatch")
    size = sum(integer(shard, "shard bytes", 4096 * payload) for shard in shards)
    require(integer(data["stored_source_bytes"], "stored source bytes") == size,
            "native pilot stored shard bytes mismatch")
    hex_digest(data["commit"], 40, "commit")
    hex_digest(data["source_sha256"], 64, "source SHA-256")
    boundary = shard_count // 2 * 4096
    repeated = (range(25), range(boundary - 12, boundary + 13), (boundary - 1, boundary), ())
    require(data["ordered_expected_rows_sha256"] == ordered_pilot_answers(repeated),
            "native pilot query oracle mismatch")
    integer(data["ingest_ns"], "ingest duration", 1)

    build = data["build"]
    require(isinstance(build, dict) and set(build) == {"duration_ns", "reads"}, "missing preparation evidence")
    integer(build["duration_ns"], "build duration", 1)
    require(pilot_reads(build["reads"], "build")["source_response_bytes"] > 0, "build read no native source objects")

    operations = data["operations"]
    cases = {f"{temperature}_{name}" for temperature in ("cold", "warm") for name in PILOT_OPERATIONS}
    require(isinstance(operations, dict) and set(operations) == cases, "missing native pilot query cases")
    for name, samples in operations.items():
        require(isinstance(samples, dict) and set(samples) == {"solo", "wave"}, f"missing solo or wave for {name}")
        solo, wave = samples["solo"], samples["wave"]
        require(isinstance(solo, dict) and set(solo) == {"duration_ns", "status", "correct", "reads"},
                f"missing solo sample for {name}")
        integer(solo["duration_ns"], f"{name} solo duration", 1)
        require(solo["status"] == 200 and solo["correct"] is True, f"wrong solo result for {name}")
        single = pilot_reads(solo["reads"], f"{name} solo", 1)
        aggregate = verify_wave(wave, name, gb)
        for reads in (single, aggregate):
            if name.endswith("_miss"):
                require(reads["source_response_bytes"] == 0, f"miss read native payload for {name}")
            elif name.startswith("cold_"):
                require(reads["source_response_bytes"] > 0, f"cold sample read no native payload for {name}")

    spread = data["spread"]
    require(isinstance(spread, dict) and set(spread) == {"ordered_expected_rows_sha256", "waves"},
            "missing spread queries")
    starts = (reader * shard_count * 4 // READERS * 1024 for reader in range(READERS))
    require(spread["ordered_expected_rows_sha256"] == ordered_pilot_answers(range(start, start + 25) for start in starts),
            "spread query oracle mismatch")
    waves = spread["waves"]
    require(isinstance(waves, dict) and set(waves) == {"cold", "warm"}, "missing spread waves")
    require(verify_wave(waves["cold"], "cold_spread", gb)["source_response_bytes"] > 0,
            "cold spread wave read no native payload")
    verify_wave(waves["warm"], "warm_spread", gb)
    verify_mixed(data["mixed"])

    update = data["update"]
    require(isinstance(update, dict) and set(update) == {
        "duration_ns", "commit", "stored_replacement_bytes", "reads", "unchanged_source_body_requests",
    }, "missing replacement revision evidence")
    integer(update["duration_ns"], "replacement duration", 1)
    integer(update["stored_replacement_bytes"], "replacement stored bytes", payload * 4096)
    require(hex_digest(update["commit"], 40, "replacement commit") != data["commit"], "replacement kept the old commit")
    require(integer(update["unchanged_source_body_requests"], "unchanged shard body reads") == 0,
            "the replacement reopened an unchanged source shard")
    require(pilot_reads(update["reads"], "replacement")["source_response_bytes"] > 0,
            "replacement preparation read no new source bytes")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--require-tier", required=True, choices=sorted(TIERS))
    parser.add_argument("report", type=Path)
    parser.add_argument("--compare", type=Path, help="Compare fixture and measurement identity across two runs")
    args = parser.parse_args()
    try:
        report = verify(args.report, args.require_tier)
        if args.compare:
            other = verify(args.compare, args.require_tier)
            require(report["run_id"] != other["run_id"], "comparison requires two independent runs")
            for key in ("host", "provider", "measurement", "build"):
                require(report[key] == other[key], f"comparison differs in {key}")
            answers = "counts" if args.require_tier == "taxi" else "ordered_expected_rows_sha256"
            for key in ("fixture", "rows", "shards", "source_sha256", answers):
                require(report["observations"][key] == other["observations"][key],
                        f"comparison differs in fixture {key}")
    except (OSError, ValueError) as error:
        parser.exit(1, f"Dataset qualification rejected: {error}\n")
    print(f"Verified {report['tier']} dataset qualification on {report['provider']['version']}")


if __name__ == "__main__":
    main()
