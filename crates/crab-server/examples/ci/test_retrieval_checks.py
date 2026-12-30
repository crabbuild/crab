"""Run the trusted checker against a private, pinned HTTP fixture."""

import base64
import hashlib
import json
import os
import subprocess
import sys
import tempfile
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from threading import Thread

import retrieval_checks

KEY = 9_007_199_254_740_993
BASE = "a" * 40
HEAD = "b" * 40
TOKEN = "fixture-read-only"
REPOSITORY = "018f1ce2-6175-7444-a26f-b8a524b12d63"


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.requests.append((self.path, self.headers["Authorization"], body))
        if self.path.endswith("/confirm"):
            self.send_response(204)
            self.end_headers()
            return
        status = self.server.status
        self.send_response(status)
        if status == 307:
            self.send_header("Location", "/other")
        self.end_headers()
        if status != 200:
            self.wfile.write(b"private error")
            return
        candidate = body["rev"] == HEAD
        model = body["query"]
        first = model["vector"][0] == 1
        keys = [KEY, KEY - 1]
        if first == candidate and self.server.regression:
            keys.reverse()
        response = {
            "mode": "exact",
            "commit": body["rev"],
            "spec": body["spec"],
            "config": body["config"],
            "split": body["split"],
            "unique_key": {"column": "id", "rows": 12, "repository": REPOSITORY},
            "search": {
                "model": model["model"],
                "revision": model["revision"],
                "dimension": 2,
                "columns": ["id"],
            },
            "rows": [
                {"row_idx": i + 10 * candidate, "row": {"id": key}, "distance": i}
                for i, key in enumerate(keys)
            ],
        }
        if "nprobes" in body:
            response.update(
                mode="ivf_flat", nprobes=body["nprobes"], indexed_rows=12, candidates=2
            )
            if candidate:
                response["rows"][0]["row"]["id"] = KEY + 1
        if candidate:
            response.update(self.server.changes)
        self.wfile.write(json.dumps(response).encode())


class RetrievalChecks(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = HTTPServer(("127.0.0.1", 0), Handler)
        thread = Thread(target=cls.server.serve_forever, daemon=True)
        thread.start()
        cls.addClassCleanup(cls.server.server_close)
        cls.addClassCleanup(thread.join)
        cls.addClassCleanup(cls.server.shutdown)

    def setUp(self):
        self.server.status = 200
        self.server.changes = {}
        self.server.regression = False
        self.server.requests = []
        self.policy = {
            "config": "default",
            "split": "train",
            "key": "id",
            "k": 2,
            "min_score": 0.5,
            "max_drop": 0.02,
            "base": {"model": "survey", "revision": "r1"},
            "candidate": {"model": "survey", "revision": "r2"},
            "queries": [
                {
                    "id": f"q{i}",
                    "slice": name,
                    "relevant": [KEY],
                    "base": [i, 1],
                    "candidate": [i, 2],
                }
                for i, name in enumerate(("en", "zh"))
            ],
        }

    def check(self, expected, base=BASE, confirmation=None):
        origin = f"http://127.0.0.1:{self.server.server_port}"
        with tempfile.TemporaryDirectory() as root:
            policy = Path(root) / "policy.json"
            policy.write_text(json.dumps(self.policy))
            result = subprocess.run(
                [
                    sys.executable,
                    retrieval_checks.__file__,
                    "--server",
                    origin,
                    "--repository",
                    "team/private",
                    "--base",
                    base,
                    "--candidate",
                    HEAD,
                    "--base-spec",
                    "c" * 64,
                    "--candidate-spec",
                    "d" * 64,
                    *(["--confirm"] if confirmation is not None else []),
                    str(policy),
                ],
                check=False,
                env={
                    **os.environ,
                    "CRAB_READ_TOKEN": TOKEN,
                    "CRAB_CI_TOKEN": "1" * 64,
                    "CRAB_ORIGIN": origin,
                    "CRAB_RUN_URL": f"{origin}/ci/runs/{REPOSITORY}/{REPOSITORY}",
                    "CRAB_BASE_SHA": BASE,
                    "CRAB_HEAD_SHA": HEAD,
                    "CRAB_RETRIEVAL_POLICY_SHA256": hashlib.sha256(
                        policy.read_bytes()
                    ).hexdigest(),
                    **(confirmation or {}),
                },
                capture_output=True,
                text=True,
                timeout=10,
            )
        self.assertEqual(result.returncode, expected, result.stderr)
        for private in (TOKEN, str(KEY), "private error", "vector"):
            self.assertNotIn(private, result.stdout + result.stderr)
        if expected == 1:
            self.assertEqual(result.stdout, "")
            return
        return json.loads(result.stdout)

    def test_confirm_scores_served_probe_budget_after_whole_split_validation(self):
        self.policy["nprobes"] = 1
        self.check(2, confirmation={})
        requests = self.server.requests
        self.assertEqual(requests[-1][2]["results"][0]["retrieval"]["nprobes"], 1)
        self.assertEqual(len(requests), 9)
        for i in range(0, 8, 2):
            self.assertIn("unique_key", requests[i][2])
            self.assertNotIn("unique_key", requests[i + 1][2])
            self.assertEqual(requests[i + 1][2]["nprobes"], 1)

    def test_slice_drop_blocks_despite_flat_mean_then_repair_passes(self):
        self.server.regression = True
        report = self.check(2)
        self.assertTrue(report["overall"]["passed"])
        self.assertFalse(report["slices"]["zh"]["passed"])
        self.assertEqual(report["regressed_queries"], ["q1"])
        self.server.regression = False
        self.assertTrue(self.check(0)["passed"])

    def test_pins_credentials_models_and_exact_keys_survive_row_moves(self):
        report = self.check(0)
        self.assertEqual(
            report["policy_sha256"],
            hashlib.sha256(json.dumps(self.policy).encode()).hexdigest(),
        )
        self.assertEqual(report["overall"]["candidate"], 1)
        self.assertEqual(len(self.server.requests), 4)
        for i, (path, auth, body) in enumerate(self.server.requests):
            self.assertEqual(path, "/api/repos/team/private/datasets/retrieve")
            self.assertEqual(
                auth, "Basic " + base64.b64encode(f"crab:{TOKEN}".encode()).decode()
            )
            self.assertEqual(body["unique_key"], "id")
            self.assertEqual(body["columns"], ["id"])
            self.assertEqual(body["rev"], [BASE, HEAD][i % 2])
            self.assertEqual(body["spec"], ["c" * 64, "d" * 64][i % 2])
            self.assertEqual(body["query"]["revision"], ["r1", "r2"][i % 2])

    def test_confirmation_binds_regression_and_repair_to_run_and_report(self):
        for regression in (True, False):
            self.server.regression = regression
            report = self.check(2 if regression else 0, confirmation={})
            path, auth, document = self.server.requests[-1]
            self.assertTrue(path.endswith("/confirm"))
            self.assertEqual(auth, "Bearer " + "1" * 64)
            (decision,) = document["results"]
            self.assertEqual(decision["state"], "failure" if regression else "success")
            self.assertEqual(
                decision["retrieval"]["report_sha256"],
                hashlib.sha256(json.dumps(report, sort_keys=True).encode()).hexdigest(),
            )
            self.assertEqual(decision["retrieval"]["queries"][0]["hits"][1][1], 10)

    def test_wrong_run_or_policy_cannot_confirm(self):
        for field in ("CRAB_BASE_SHA", "CRAB_HEAD_SHA", "CRAB_RETRIEVAL_POLICY_SHA256"):
            self.check(1, confirmation={field: "9" * 40})
        self.assertFalse(
            any(path.endswith("/confirm") for path, _, _ in self.server.requests)
        )

    def test_missing_judgments_reduce_ideal_score(self):
        self.assertAlmostEqual(retrieval_checks.ndcg([1], [1, 2], 2), 0.61314719)

    def test_floor_blocks_equally_poor_results(self):
        self.policy["min_score"] = 0.9
        for query in self.policy["queries"]:
            query["relevant"] = [KEY - 1]
        self.assertFalse(self.check(2)["overall"]["passed"])

    def test_incomplete_responses_never_report_a_score(self):
        duplicate = [
            {"row_idx": i, "row": {"id": KEY}, "distance": i} for i in range(2)
        ]
        reversed_hits = [dict(duplicate[1], row={"id": KEY - 1}), duplicate[0]]
        for changes in (
            {"spec": "e" * 64},
            {"commit": BASE},
            {"mode": "ann"},
            {"unique_key": None},
            {"unique_key": {"column": "other", "rows": 12}},
            {"rows": duplicate[:1]},
            {"rows": duplicate},
            {"rows": reversed_hits},
            {"rows": []},
            {"search": {}},
        ):
            with self.subTest(changes=changes):
                self.server.changes = changes
                self.check(1)

    def test_no_redirect_retry_or_partial_verdict(self):
        for status in (307, 401, 409, 429):
            self.server.status = status
            self.server.requests.clear()
            self.check(1)
            self.assertEqual(len(self.server.requests), 1)

    def test_bad_policies_fail_before_any_request(self):
        self.check(1, base="main")
        query = self.policy["queries"][0]
        for edits in (
            {"queries": []},
            {"queries": [query, query]},
            {"k": True},
            {"queries": [dict(query, relevant=[KEY, KEY])]},
            {"queries": [dict(query, candidate=[float("nan")])]},
            {"queries": [dict(query, relevant=[True])]},
            {"max_dorp": 0.1},
        ):
            with self.subTest(edits=edits), self.assertRaises(ValueError):
                retrieval_checks.validate(self.policy | edits)
        self.assertFalse(self.server.requests)


if __name__ == "__main__":
    unittest.main()
