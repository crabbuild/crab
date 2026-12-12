import json
import os
import unittest
from unittest.mock import patch

from crab_ci import confirm, findings, run_url

HEAD = "a" * 40
BASE = "b" * 40
RUN = "https://crab.example/ci/runs/01900000-0000-7000-8000-000000000001/01900000-0000-7000-8000-000000000002"


class RunContractTests(unittest.TestCase):
    def test_run_endpoints_stay_under_the_trusted_origin(self):
        local = RUN.replace("https://crab.example", "http://127.0.0.1:8000")
        for origin, run, expected in [
            ("https://crab.example", RUN, f"{RUN}/confirm"),
            ("https://crab.example/", RUN, f"{RUN}/confirm"),
            ("https://other.example", RUN, None),
            ("http://crab.example", RUN.replace("https:", "http:"), None),
            ("http://127.0.0.1:8000", local, f"{local}/confirm"),
            ("http://127.0.0.1:8001", local, None),
            ("https://crab.example", f"{RUN}/review", None),
            ("https://crab.example", f"{RUN}?next=1", None),
        ]:
            environment = {"CRAB_ORIGIN": origin, "CRAB_RUN_URL": run}
            with self.subTest(origin=origin, run=run), patch.dict(os.environ, environment):
                if expected is None:
                    with self.assertRaises(SystemExit):
                        run_url("confirm")
                else:
                    self.assertEqual(run_url("confirm"), expected)

    def test_confirms_only_a_full_head_sha(self):
        for head, confirmed in [(HEAD, True), ("0" * 40, False), (HEAD[:39], False)]:
            with (
                self.subTest(head=head),
                patch.dict(os.environ, {"CRAB_HEAD_SHA": head}),
                patch("crab_ci.post") as post,
            ):
                if confirmed:
                    confirm()
                    post.assert_called_once_with("confirm", "CRAB_CI_TOKEN", {"sha": HEAD}, "confirmation")
                else:
                    with self.assertRaises(SystemExit):
                        confirm()
                    post.assert_not_called()


class ReviewReportTests(unittest.TestCase):
    def report(self, stream, exit_code=0):
        with patch.dict(os.environ, {"CRAB_HEAD_SHA": HEAD, "CRAB_BASE_SHA": BASE}):
            return findings((json.dumps(event) for event in stream), {"README.md"}, exit_code)

    def test_maps_line_findings_and_ignores_unrelated_files(self):
        first = {
            "type": "finding", "fileName": "README.md", "startLine": 2, "endLine": 3,
            "severity": "major", "comment": "Clarify the example.",
        }
        report = self.report([
            first,
            {**first, "fileName": "untouched.md"},
            {"type": "complete", "status": "review_completed", "outcome": "completed"},
        ])
        self.assertTrue(report["complete"])
        self.assertEqual(report["head_sha"], HEAD)
        self.assertEqual(report["base_sha"], BASE)
        self.assertEqual(report["output"]["annotations"], [{
            "path": "README.md", "start_line": 2, "end_line": 3,
            "level": "warning", "message": "Clarify the example.",
        }])

    def test_distinguishes_incomplete_review_from_empty_diff(self):
        for status, fields, exit_code, expected in [
            ("review_skipped", {}, 0, True),
            ("review_completed", {"outcome": "failed"}, 0, False),
            ("review_completed", {"unreviewedFileCount": 1}, 0, False),
            ("review_completed", {"reused": True}, 0, False),
            ("review_completed", {}, 1, False),
        ]:
            with self.subTest(status=status, fields=fields, exit_code=exit_code):
                report = self.report([{"type": "complete", "status": status, **fields}], exit_code)
                self.assertIs(report["complete"], expected)
