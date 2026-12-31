"""Offline checks for the Issues qualification runner."""

from collections import Counter
import json
from threading import Lock
import unittest
from unittest.mock import patch

import benchmark_issues as bench


class IssueQualification(unittest.TestCase):
    def test_fixture_keeps_old_issues_open_and_builds_wide_and_deep_branches(self):
        closed = []
        parents = {}
        edges = []
        number = 1

        def respond(listener, method, path, payload, repository, expected=200):
            nonlocal number
            if path == "/issues":
                number += 1
                return {"number": number, "version": 1}
            if method == "PATCH":
                closed.append(int(path.split("/")[-1]))
                return {"state": payload["state"]}
            if path == "/projects/commands":
                command = payload["command"]
                parents[command["child"]] = command["parent"]
                return {"outcome": "applied"}
            edges.append(path)
            return {"active": payload["active"]}

        with patch.object(bench.Client, "json", side_effect=respond), bench.Client() as client:
            opened = bench.seed(client, 1, "repo", "/issues", 100)
        self.assertEqual(opened, 80)
        self.assertEqual(closed, list(range(81, 101)))
        self.assertEqual([i for i in parents if parents[i] == 1], list(range(2, 66)))
        self.assertEqual([parents[i] for i in range(66, 80)], list(range(65, 79)))
        self.assertEqual(len(set(edges)), 4)

    def test_timing_excludes_warmups_and_counts_wrong_pages_and_transport_errors(self):
        calls = Counter()
        lock = Lock()

        def request(listener, method, path, payload=None, repository=None):
            with lock:
                calls[listener] += 1
                attempt = calls[listener]
            if attempt == 2:
                return 200, b'{"number": 4, "blocked": false}'
            if attempt == 3:
                raise TimeoutError
            return 200, b'{"number": 4, "blocked": true}'

        path, validate, _ = bench.workloads("/issues", 100, 80, "cursor")["detail"]
        with patch.object(bench.Client, "request", side_effect=request):
            row = bench.measure([1, 2], "repo", path, validate, 2, 7)
        self.assertEqual(calls, {1: 5, 2: 4})
        self.assertEqual(row["statuses"], {200: 5, 0: 2})
        self.assertEqual(row["invalid_200"], 2)
        self.assertEqual(row["failures"], 4)
        self.assertEqual(row["requests"], 7)

    def test_no_successes_cannot_report_fast_percentiles(self):
        row = bench.summarize([(503, 0.01, 20, False)], 1)
        self.assertIsNone(row["p95_ms"])
        self.assertEqual(row["successes_per_second"], 0)

    def test_latency_gate_is_optional_but_complete_correct_reads_are_required(self):
        row = {"requests": 10, "failures": 0, "p95_ms": 101, "budget_ms": 100}
        self.assertTrue(bench.reads_passed([row], 10, False))
        self.assertFalse(bench.reads_passed([row], 10, True))
        self.assertFalse(bench.reads_passed([row], 11, False))
        self.assertFalse(bench.reads_passed([dict(row, failures=1)], 10, False))
        self.assertFalse(bench.reads_passed([], 10, False))

    def test_wrong_continuation_fails_even_with_matching_count(self):
        path, validate, _ = bench.workloads("/issues", 100, 80, "a+b")["continuation"]
        self.assertEqual(path, "/issues?before=a%2Bb")
        page = {"matching": 80, "items": [{"number": i} for i in range(50, 20, -1)]}
        validate(page)
        page["items"][0]["number"] = 51
        with self.assertRaises(AssertionError):
            validate(page)

    def run_race(self, stale):
        lock = Lock()
        issue = {"number": 1, "version": 1, "title": "Seed", "comment_count": 0}
        comments = []
        checked = set()

        def request(listener, method, path, payload=None, repository=None):
            with lock:
                status = 200
                if method == "PATCH":
                    if issue["version"] != payload["version"]:
                        return 409, b""
                    issue.update(version=2, title=payload["title"])
                    data = issue
                elif method == "POST":
                    issue["comment_count"] += 1
                    data = {"number": issue["comment_count"], "body": payload["body"]}
                    comments.append(data)
                    status = 201
                elif path == "/issues/1":
                    data = issue
                elif path == "/issues/1/comments?limit=50":
                    data = {"items": comments, "next": None}
                elif path == "/issues?before=cursor":
                    checked.add(listener)
                    return stale, b'{"error":{"code":"stale_search_cursor"}}'
                else:
                    data = {"items": [issue], "matching": 1}
                return status, json.dumps(data).encode()

        with patch.object(bench.Client, "request", side_effect=request):
            result = bench.race([1, 2], "repo", "/issues", 4, "cursor")
        self.assertEqual(checked, {1, 2})
        return result

    def test_concurrent_writes_check_both_listeners(self):
        result = self.run_race(409)
        self.assertEqual(result["title_statuses"], {200: 1, 409: 3})
        self.assertEqual(result["comments"], 4)

    def test_accepted_stale_cursor_fails_qualification(self):
        with self.assertRaises(AssertionError):
            self.run_race(200)
