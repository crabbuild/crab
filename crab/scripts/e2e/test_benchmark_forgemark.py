"""Count completed origin calls once and attribute batch participation by writer level."""

import unittest

from benchmark_forgemark import accepted_groups, push_costs


class PushCostsTest(unittest.TestCase):
    def test_counts_retries_ranges_and_late_cleanup_without_double_counting_verbs(self):
        counts = dict(path_refs=1, path_ref_lock=1, path_transactions=1, path_pins=1,
                      PUT=2, RANGE=1, POST=1, preconditions=1, puts_refs=1, puts_ref_lock=1,
                      tail_path_ref_lock=1, tail_path_pins=1, tail_PUT=1, tail_POST=1)
        self.assertEqual(push_costs(counts, {}),
                         dict(active_requests=4, total_requests=6, total_puts=3,
                              grouped_receives=0, group_commits=0))

    def test_counts_only_accepted_members_of_the_sample(self):
        groups = accepted_groups([
            b"Git publication group decision count=4 accepted=false",
            b"Git publication group decision count=2 accepted=true",
            b"Git publication group decision count=3 accepted=true",
            b"Git publication group decision count=2 accepted=true",
            b"other count=8 accepted=true",
        ])
        self.assertEqual(push_costs({}, groups),
                         dict(active_requests=0, total_requests=0, total_puts=0,
                              grouped_receives=7, group_commits=3))
