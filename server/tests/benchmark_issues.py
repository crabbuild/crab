#!/usr/bin/env python3
"""Exercise one large Repository Cell through two isolated Crab Server processes."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import http.client
import json
import math
from pathlib import Path
import tempfile
from threading import Barrier
import time
from urllib.parse import urlencode

from benchmark_catalog import Client, cluster, digest, host_load, percentile, request_id


def seed(client, listener, repository, issues, size):
    # Keep the oldest tenth open. Newest-first queries must skip a long closed tail.
    opened = max(80, size // 10)
    for number in range(2, size + 1):
        result = client.json(listener, "POST", issues, {
            "request_id": request_id(), "title": f"Milestone task {number}",
            "body": "Acceptance criteria. " * (800 if number % 100 == 0 else 4),
        }, repository, expected=201)
        assert result["number"] == number
        if number > opened:
            closed = client.json(listener, "PATCH", f"{issues}/{number}", {
                "version": result["version"], "state": "closed",
            }, repository)
            assert closed["state"] == "closed"
        if number % 1000 == 0:
            print(f"Created {number}/{size} issues", flush=True)

    # A wide branch with one path reaching the maximum of sixteen levels.
    for child in range(2, 80):
        parent = 1 if child <= 65 else child - 1
        result = client.json(listener, "POST", issues.removesuffix("/issues") + "/projects/commands", {
            "request_id": request_id(),
            "command": {"kind": "parent", "child": child, "parent": parent, "version": 0},
        }, repository)
        assert result["outcome"] == "applied"
    for child, blocker in [(2, 1), (3, 1), (4, 2), (4, 3)]:
        edge = client.json(listener, "PUT", f"{issues}/{child}/dependencies/blocked_by/{blocker}",
                           {"active": True, "version": 0}, repository)
        assert edge["active"]
    return opened


def check_page(page, matching, numbers):
    assert page["matching"] == matching
    assert [row["number"] for row in page["items"]] == list(numbers)


def workloads(issues, size, opened, cursor):
    def first(page):
        check_page(page, opened, range(opened, opened - 30, -1))
        assert page["counts"]["open"] == opened and page["counts"]["closed"] == size - opened
        assert all(row["state"] == "open" for row in page["items"])

    def closed(page):
        check_page(page, size - opened, range(size, max(opened, size - 30), -1))
        assert all(row["state"] == "closed" for row in page["items"])

    def hierarchy(data):
        tree = data["hierarchy"]
        assert tree["progress"] == {"total": 64, "closed": 0}
        assert sorted(row["subject"]["number"] for row in tree["children"]) == list(range(2, 66))

    def detail(issue):
        assert issue["number"] == 4 and issue["blocked"]

    def impact(graph):
        assert not graph["partial"] and len(graph["edges"]) == 4 and len(graph["nodes"]) == 4
        assert graph["ready"] == [2, 3]

    return {
        "list": (issues, first, 100),
        "closed": (issues + "?q=is:issue+is:closed", closed, 100),
        "continuation": (issues + "?" + urlencode({"before": cursor}),
                         lambda page: check_page(page, opened, range(opened - 30, opened - 60, -1)), 100),
        "detail": (issues + "/4", detail, 100),
        "hierarchy": (issues + "/1/hierarchy?limit=100", hierarchy, 75),
        "subtree": (issues + "?q=descendant-of:1", lambda page: check_page(page, 78, range(79, 49, -1)), 200),
        "blocked": (issues + "?q=is:blocked", lambda page: check_page(page, 3, [4, 3, 2]), 200),
        "impact": (issues + "/1/dependency-impact", impact, 150),
    }


def summarize(samples, elapsed):
    # Include failed and semantically incorrect responses in the denominator.
    ok = sorted(ms for status, ms, _, valid in samples if valid)
    return {
        "requests": len(samples), "failures": len(samples) - len(ok),
        "invalid_200": sum(status == 200 and not valid for status, _, _, valid in samples),
        "statuses": dict(Counter(status for status, *_ in samples)),
        "response_bytes": sum(length for _, _, length, _ in samples),
        "successes_per_second": round(len(ok) / elapsed, 2),
        "p50_ms": percentile(ok, .50), "p95_ms": percentile(ok, .95), "p99_ms": percentile(ok, .99),
    }


def reads_passed(rows, samples, enforce_budgets):
    return bool(rows) and all(
        row["requests"] == samples and row["failures"] == 0
        and (not enforce_budgets or row["p95_ms"] <= row["budget_ms"])
        for row in rows
    )


def measure(listeners, repository, path, validate, workers, samples):
    start = []
    gate = Barrier(workers, action=lambda: start.append(time.perf_counter()))

    def warm(slot):
        listener = listeners[slot % len(listeners)]
        validate(clients[slot].json(listener, "GET", path, repository=repository))

    def worker(slot):
        listener = listeners[slot % len(listeners)]
        client = clients[slot]
        results = []
        gate.wait(timeout=90)
        for _ in range(slot, samples, workers):
            started = time.perf_counter()
            try:
                status, body = client.request(listener, "GET", path, repository=repository)
            except (OSError, http.client.HTTPException):
                status, body = 0, b""
            ms = (time.perf_counter() - started) * 1000
            valid = False
            if status == 200:
                try:
                    validate(json.loads(body))
                    valid = True
                except (AssertionError, ValueError, KeyError, TypeError, IndexError):
                    pass
            results.append((status, ms, len(body), valid))
        return results

    with ExitStack() as stack, ThreadPoolExecutor(max_workers=workers) as pool:
        clients = [stack.enter_context(Client()) for _ in range(workers)]
        # Finish warmup before entering the barrier so a bad route fails immediately.
        list(pool.map(warm, range(workers)))
        batches = list(pool.map(worker, range(workers)))
        elapsed = time.perf_counter() - start[0]
    return summarize([sample for batch in batches for sample in batch], elapsed)


def race(listeners, repository, issues, workers, cursor):
    path = issues + "/1"
    with Client() as client:
        original = client.json(listeners[0], "GET", path, repository=repository)
    version = original["version"]
    gate = Barrier(workers + 1)

    def writer(slot):
        listener = listeners[slot % len(listeners)]
        with Client() as client:
            title = f"Contender {slot}"
            gate.wait(timeout=90)
            status, _ = client.request(listener, "PATCH", path, {"version": version, "title": title}, repository)
            # Every independent comment must survive even when the title write lost.
            comment = client.json(listener, "POST", path + "/comments",
                                  {"request_id": request_id(), "body": title}, repository, expected=201)
            return status, title, comment["number"]

    with Client() as reader, ThreadPoolExecutor(max_workers=workers) as pool:
        futures = [pool.submit(writer, slot) for slot in range(workers)]
        gate.wait(timeout=90)
        page = reader.json(listeners[-1], "GET", issues + "?direction=asc&limit=1", repository=repository)
        observed = page["items"][0]
        results = [future.result() for future in futures]
    statuses = Counter(status for status, _, _ in results)
    assert statuses == {200: 1, 409: workers - 1}, statuses
    comments = {number: title for _, title, number in results}
    assert len(comments) == workers
    winner = next(title for status, title, _ in results if status == 200)
    # A reader may see either side of the commit, but never a torn summary.
    assert observed["number"] == 1
    if observed["version"] == version:
        assert observed["title"] == original["title"] and observed["comment_count"] == 0
    else:
        assert (observed["version"], observed["title"]) == (version + 1, winner)
        assert 0 <= observed["comment_count"] <= workers
    for listener in listeners:
        with Client() as client:
            issue = client.json(listener, "GET", path, repository=repository)
            assert (issue["title"], issue["version"]) == (winner, version + 1)
            matches = client.json(listener, "GET", f"{issues}?q=comments:{workers}", repository=repository)
            check_page(matches, 1, [1])
            assert matches["items"][0]["comment_count"] == workers
            seen = {}
            query = path + "/comments?limit=50"
            while True:
                page = client.json(listener, "GET", query, repository=repository)
                for item in page["items"]:
                    assert item["number"] not in seen
                    seen[item["number"]] = item["body"]
                if page["next"] is None:
                    break
                assert page["items"] and len(seen) < workers
                query = path + "/comments?" + urlencode({"limit": 50, "before": page["next"]})
            assert seen == comments
            stale = issues + "?" + urlencode({"before": cursor})
            status, body = client.request(listener, "GET", stale, repository=repository)
            assert status == 409 and json.loads(body)["error"]["code"] == "stale_search_cursor"
    return {"title_statuses": dict(statuses), "comments": workers, "verified_listeners": len(listeners)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", required=True, type=Path)
    parser.add_argument("--artifacts", required=True, type=Path)
    parser.add_argument("--size", type=int, required=True, help="Issue count, 100 to 1000000")
    parser.add_argument("--concurrency", type=int, default=8)
    parser.add_argument("--samples", type=int, default=100, help="Measured requests per workload and concurrency level")
    parser.add_argument("--max-load", type=float)
    parser.add_argument("--enforce-budgets", action="store_true")
    args = parser.parse_args()
    if not __debug__:
        parser.error("run without Python optimization so correctness checks are active")
    if not 100 <= args.size <= 1_000_000 or not 2 <= args.concurrency <= 64 or not args.concurrency <= args.samples <= 10000:
        parser.error("require 100–1000000 issues, 2–64 clients and clients ≤ samples ≤ 10000")
    if args.max_load is not None and (args.max_load <= 0 or not math.isfinite(args.max_load)):
        parser.error("require positive finite --max-load")
    binary = args.server.resolve(strict=True)
    args.artifacts.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="issues-", dir=args.artifacts.resolve()))
    output = work / "results.json"
    report = {"server_sha256": digest(binary), "size": args.size, "clients": args.concurrency, "samples": args.samples,
              "passed": False, "enforce_budgets": args.enforce_budgets, "reads": []}
    print(f"Writing {output}", flush=True)
    try:
        report["load_before"] = host_load(args.max_load)
        with cluster(binary, work, [], 0) as (listeners, records, _):
            repository, _, issues, _ = records[0]
            with Client() as client:
                opened = seed(client, listeners[0], repository, issues, args.size)
                page = client.json(listeners[0], "GET", issues, repository=repository)
                cursor = page["next"]
                assert cursor
            report["open"] = opened
            for name, (path, validate, budget) in workloads(issues, args.size, opened, cursor).items():
                for workers in (1, args.concurrency):
                    row = measure(listeners, repository, path, validate, workers, args.samples)
                    report["reads"].append(dict(row, workload=name, clients=workers, budget_ms=budget))
                    output.write_text(json.dumps(report, indent=2))
            report["race"] = race(listeners, repository, issues, args.concurrency, cursor)
        report["load_after"] = host_load(args.max_load)
        report["passed"] = reads_passed(report["reads"], args.samples, args.enforce_budgets)
    finally:
        output.write_text(json.dumps(report, indent=2))
    if not report["passed"]:
        raise SystemExit("Issue qualification failed. Inspect results.json.")


if __name__ == "__main__":
    main()
