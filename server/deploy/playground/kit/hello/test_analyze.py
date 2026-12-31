import unittest

from analyze import total


class NotebookTest(unittest.TestCase):
    def test_counts_visits(self):
        self.assertEqual(total([{"count": "12"}, {"count": "7"}]), 19)

    def test_rejects_negative_counts(self):
        with self.assertRaises(ValueError):
            total([{"count": "-1"}])
