"""Regression coverage for mixed-traffic qualification."""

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


if __name__ == "__main__":
    unittest.main()
