"""Regression coverage for dataset qualification reports."""

import importlib.util
from pathlib import Path
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "verify-dataset-scale-report.py"
SPEC = importlib.util.spec_from_file_location("verify_dataset_scale_report", SCRIPT)
if SPEC is None or SPEC.loader is None:
    raise RuntimeError(f"cannot import {SCRIPT}")
VERIFY = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(VERIFY)


def readers(count):
    return {
        "readers": count,
        "correct": count,
        "statuses": {"200": count},
        "durations_ns": [10] * count,
    }


def mixed_evidence():
    def peers():
        return {"git_fetch": readers(4), "repository_refs": readers(4)}

    reads = dict.fromkeys(VERIFY.PILOT_READ_FIELDS, 0)
    return {
        "baseline": {"peers": peers(), "reads": reads.copy()},
        "waves": {
            condition: {
                "dataset": {**readers(32), "duration_ns": 10},
                "peers": peers(),
                "reads": reads.copy(),
                "puts": 0,
            }
            for condition in ("cold", "warm")
        },
    }


class MixedTrafficTests(unittest.TestCase):
    def test_verifies_both_mixed_waves_and_peer_baseline(self):
        VERIFY.verify_mixed(mixed_evidence())

    def test_cold_dataset_admission_rejections_fail_mixed_gate(self):
        report = mixed_evidence()
        report["waves"]["cold"]["dataset"].update(
            correct=20, statuses={"200": 20, "429": 12},
        )
        with self.assertRaisesRegex(ValueError, "incomplete.*cold mixed traffic dataset"):
            VERIFY.verify_mixed(report)

    def test_peer_failures_cannot_be_masked_by_correct_dataset_rows(self):
        for phase, peer in (("baseline", "repository_refs"), ("warm", "git_fetch")):
            with self.subTest(phase=phase, peer=peer):
                report = mixed_evidence()
                cohort = report["baseline"] if phase == "baseline" else report["waves"][phase]
                cohort["peers"][peer]["statuses"] = {"200": 3, "503": 1}
                with self.assertRaisesRegex(ValueError, f"unexpected response statuses.*{peer}"):
                    VERIFY.verify_mixed(report)

    def test_missing_mixed_wave_cannot_qualify(self):
        report = mixed_evidence()
        del report["waves"]["warm"]
        with self.assertRaisesRegex(ValueError, "missing cold or warm mixed traffic"):
            VERIFY.verify_mixed(report)


class TaxiTests(unittest.TestCase):
    def setUp(self):
        def sample(heads, ranges, size, reads, **extra):
            return dict(duration_ns=1, metadata_requests=heads, body_requests=reads - heads,
                        range_requests=ranges, object_response_bytes=size, source_heads=heads,
                        source_ranges=ranges, source_bytes=size, dataset_reads=reads, **extra)

        self.data = dict(
            fixture="nyc-yellow-2016-2019", stored_source_bytes=6_135_700_517, shards=48,
            rows=432_101_963, ingest_ns=1,
            source_sha256="35d4194d49b94cc6a84eb0b006f5474753879c52649a38c3123863b3902009d3",
            counts=[{"payment_type": k, "n": n}
                    for k, n in enumerate([502827, 294424268, 134348174, 2130878, 695766, 50])],
            build=sample(48, 144, 69_827_153, 288, commit="1" * 40),
            reuse=sample(0, 0, 0, 96, commit="2" * 40),
            cold=sample(1, 1, 1_151_941, 7, readers=1),
            concurrent=sample(1, 1, 1_151_941, 7, readers=8),
            warm=sample(0, 0, 0, 0, readers=1),
        )

    def test_verified_budget(self):
        VERIFY.verify_taxi(self.data)

    def test_rejects_extra_reads_and_incomplete_results(self):
        for phase, field, value in [
            ("warm", "dataset_reads", 1), ("reuse", "source_bytes", 1),
            ("reuse", "commit", "1" * 40), ("concurrent", "readers", 7),
            ("concurrent", "dataset_reads", 8), ("build", "source_ranges", 145),
        ]:
            with self.subTest(phase=phase, field=field):
                altered = {**self.data, phase: {**self.data[phase], field: value}}
                with self.assertRaises(ValueError):
                    VERIFY.verify_taxi(altered)


if __name__ == "__main__":
    unittest.main()
