"""Check that timed pushes and warmup have independent latency samples."""

import tempfile
import unittest
from pathlib import Path

from server import publication_metrics


class PublicationMetricsTest(unittest.TestCase):
    def test_per_push_append_times_exclude_warmup_and_group_timings(self):
        with tempfile.TemporaryDirectory() as root:
            log = Path(root) / "1.log"
            log.write_text(
                "Git push log append committed count=1 queue_ms=0 command_ms=88\n"
                'Git receive phase completed phase="append" sequence=1 elapsed_ms=90\n'
            )
            offsets = {1: log.stat().st_size}
            with log.open("a") as out:
                out.write(
                    "Git push log append committed count=2 queue_ms=3 command_ms=4\n"
                    'Git receive phase completed phase="append" sequence=2 elapsed_ms=5\n'
                    'Git receive phase completed phase="append" sequence=3 elapsed_ms=8\n'
                )
            owners, metrics = publication_metrics(Path(root), offsets)
            self.assertEqual(owners, [1])
            self.assertEqual(metrics["accepted_via_log"], 2)
            self.assertEqual(metrics["append_ms"], {"p50": 5, "p95": 8, "p99": 8})
            self.assertEqual(metrics["append_command_ms"]["p95"], 4)

    def test_missing_append_samples_fail_the_measurement(self):
        with tempfile.TemporaryDirectory() as root:
            (Path(root) / "1.log").write_text("Git push log append committed count=1\n")
            with self.assertRaisesRegex(RuntimeError, "one append latency sample"):
                publication_metrics(Path(root), {1: 0})
