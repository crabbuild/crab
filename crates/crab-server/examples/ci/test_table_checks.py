"""Rules and reporting tests for the trusted Tables check."""

import json
from types import SimpleNamespace
import unittest
from unittest.mock import call, patch

import table_checks


class TableChecks(unittest.TestCase):
    def setUp(self):
        self.policy = dict(version=1, table="analytics.events", column="event",
                           minRows=3, maxNullPercent=25, unique=True)

    def test_null_limit_is_inclusive_and_duplicates_ignore_nulls(self):
        self.assertEqual(table_checks.evaluate(self.policy, rows=4, missing=1, distinct=2),
                         {"minimum_rows": True, "null_rate": True, "unique": False})

    def test_empty_table_does_not_satisfy_null_rate(self):
        result = table_checks.evaluate(self.policy, rows=0, missing=0, distinct=0)
        self.assertFalse(result["null_rate"])

    def test_invalid_thresholds_are_rejected(self):
        for edit in [{"minRows": True}, {"maxNullPercent": -1}, {"maxNullPercent": float("nan")},
                     {"unique": 0}, {"sql": "SELECT 1"}, {"version": 2}]:
            with self.subTest(edit=edit), self.assertRaises(ValueError):
                table_checks.rules(json.dumps(self.policy | edit))

    @patch("table_checks.report")
    @patch("table_checks.evaluate_table", side_effect=ValueError("missing column"))
    def test_failed_scan_reports_error_and_never_succeeds(self, evaluate, report):
        args = SimpleNamespace(server="https://crab.example", repository="team/data",
                               commit="a" * 40, report="tables/analytics.events")
        with self.assertRaises(ValueError):
            table_checks.check(args)
        self.assertEqual(report.call_args_list, [call(args, "pending"), call(args, "error")])


if __name__ == "__main__":
    unittest.main()
