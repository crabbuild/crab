"""Check that a partial crash log cannot qualify as a full run."""

import unittest

from hosted_recovery import MAIN, TOPIC, summarize


def trial():
    records = []

    def emit(event, **values):
        records.append(dict(seed=2, case="delete", event=event, **values))

    emit("start")
    emit("attempt", old={MAIN: None}, new={MAIN: "a"})
    emit("ack", refs={MAIN: "a"})
    emit("attempt", old={MAIN: "a", TOPIC: None}, new={MAIN: "b", TOPIC: "a"})
    emit("ack", refs={MAIN: "b", TOPIC: "a"})
    emit("attempt", old={TOPIC: "a"}, new={TOPIC: None})
    emit("crash")
    emit("ack", refs={MAIN: "b"})
    emit("recover")
    emit("pass", pushes=3, verified_refs={MAIN: "b"}, recovery_ms=100, payload_bytes=25)
    return records


class RecoveryLogTests(unittest.TestCase):
    def test_counts_acknowledged_pushes_including_a_superseded_tip(self):
        self.assertEqual(summarize(trial(), 2, 1), dict(
            first=2, last=2, crashes=1, acknowledged_pushes=3, recovery_ms=100, payload_bytes=25))

    def test_missing_or_repeated_crashes_cannot_pass(self):
        rows = trial()
        for records in (rows[:-1], rows[:6] + rows[7:], rows + rows):
            with self.subTest(length=len(records)), self.assertRaises(ValueError):
                summarize(records, 2, 1)
        with self.assertRaises(ValueError):
            summarize(rows, 2, 2)

    def test_missing_update_or_resurrected_branch_cannot_pass(self):
        for refs in ({MAIN: "a"}, {MAIN: "b", TOPIC: "a"}):
            rows = trial()
            rows[-1]["verified_refs"] = refs
            with self.subTest(refs=refs), self.assertRaises(ValueError):
                summarize(rows, 2, 1)

    def test_wrong_prior_tip_cannot_pass(self):
        rows = trial()
        rows[5]["old"][TOPIC] = "b"
        with self.assertRaises(ValueError):
            summarize(rows, 2, 1)
