import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from crab_ci import confirm, findings, report_review, run_url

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


    def test_confirmation_transmits_only_aggregate_results_on_the_exact_head(self):
        decision = {"provider": "snyk", "state": "failure"}
        report = {"sha": HEAD, "results": [decision]}
        with tempfile.TemporaryDirectory() as temp, patch.dict(os.environ, {"CRAB_HEAD_SHA": HEAD}):
            path = Path(temp) / "results.json"
            path.write_text(json.dumps(report))
            with patch("crab_ci.post") as post:
                confirm(path)
                post.assert_called_once_with("confirm", "CRAB_CI_TOKEN", report, "confirmation")
            for invalid in [
                {**report, "sha": BASE},
                {**report, "results": []},
                {**report, "results": [decision, decision]},
                {**report, "results": [{**decision, "details": "private"}]},
                {**report, "results": [{**decision, "state": "unknown"}]},
                {**report, "file": "private"},
            ]:
                path.write_text(json.dumps(invalid))
                with self.subTest(report=invalid), patch("crab_ci.post") as post:
                    with self.assertRaises(SystemExit):
                        confirm(path)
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


class ImportedReviewTests(unittest.TestCase):
    def report(self, provider, content):
        with tempfile.TemporaryDirectory() as temp, patch.dict(
            os.environ, {"CRAB_HEAD_SHA": HEAD, "CRAB_BASE_SHA": BASE}
        ):
            path = Path(temp) / "report.json"
            path.write_bytes(content)
            return report_review(provider, path, {"src/lib.rs"})

    def test_reviewdog_anchors_changed_files_and_caps_annotations(self):
        entry = {"message": "Prefer an iterator", "location": {
            "path": "./src/lib.rs", "range": {"start": {"line": 7}, "end": {"line": 9}}
        }}
        other = {"message": "Unrelated", "location": {
            "path": "untouched.rs", "range": {"start": {"line": 1}}
        }}
        report = self.report("reviewdog", json.dumps({
            "severity": "WARNING", "diagnostics": [other] + [entry] * 31,
        }).encode())
        self.assertTrue(report["complete"])
        self.assertEqual(report["output"]["annotations"], [{
            "path": "src/lib.rs", "start_line": 7, "end_line": 7,
            "message": "Prefer an iterator", "level": "warning",
        }] * 30)

    def test_truncated_or_invalid_reports_never_look_clean(self):
        for provider, content in [
            ("clippy", b'{"reason":"build-finished","success":false}'),
            ("clippy", b'{"reason":"compiler-artifact"}'),
            ("reviewdog", b'{"diagnostics":{}}'),
            ("reviewdog", b'{"diagnostics":['),
            ("reviewdog", b' ' * (8 * 1024 * 1024) + b'{"diagnostics":[]}'),
        ]:
            with self.subTest(provider=provider):
                self.assertFalse(self.report(provider, content)["complete"])
