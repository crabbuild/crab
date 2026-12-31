import unittest
from unittest.mock import Mock, patch

from scripts import cancel_merged_pr as cancel


PR = {
    "number": 42, "merged": True, "created_at": "2026-01-02", "merged_at": "2026-01-05",
    "head": {"repo": {"id": 1}, "ref": "topic", "label": "org:topic", "sha": "new"},
}
EVENT = {
    "action": "closed", "pull_request": PR, "repository": {"id": 1, "default_branch": "main"},
}
RUN = {
    "id": 100, "event": "pull_request", "status": "queued", "head_repository": {"id": 1},
    "head_branch": "topic", "head_sha": "old", "created_at": "2026-01-03", "pull_requests": [],
}


class MergeCleanup(unittest.TestCase):
    def test_unmerged_or_protected_branch_does_no_work(self):
        with patch.object(cancel, "pages") as pages:
            cancel.cleanup(dict(EVENT, action="opened"))
            cancel.cleanup(dict(EVENT, pull_request=dict(PR, merged=False)))
            cancel.cleanup(dict(EVENT, pull_request=dict(PR, head=dict(PR["head"], ref="main"))))
            pages.assert_not_called()

    def test_older_revisions_on_a_reused_branch_belong_to_their_original_pr(self):
        other = {"number": 43, "created_at": "2026-01-06", "closed_at": None}
        for status in cancel.ACTIVE:
            with self.subTest(status=status):
                self.assertTrue(cancel.belongs_to(dict(RUN, status=status), PR, [PR, other]))

    def test_never_select_unrelated_runs_even_on_the_same_commit(self):
        for change in (
            {"event": "push"}, {"event": "workflow_dispatch"}, {"event": "merge_group"},
            {"event": "pull_request_target"}, {"head_branch": "main"}, {"head_branch": "other"},
            {"head_repository": {"id": 2}}, {"head_repository": None}, {"status": "completed"},
            {"created_at": "2026-01-01"}, {"created_at": "2026-01-06"},
            {"pull_requests": [{"number": 43}]},
            {"pull_requests": [{"number": 42}, {"number": 43}]},
        ):
            with self.subTest(change=change):
                self.assertFalse(cancel.belongs_to(dict(RUN, head_sha="new", **change), PR, [PR]))

    def test_unlinked_runs_require_an_unambiguous_source(self):
        other = {"number": 43, "created_at": "2026-01-03", "closed_at": None}
        self.assertFalse(cancel.belongs_to(RUN, PR, [PR, other]))
        linked = dict(RUN, pull_requests=[{"number": 42}])
        self.assertTrue(cancel.belongs_to(linked, PR, [PR, other]))

    def test_scans_all_pages_and_deduplicates_transitions(self):
        def pages(path, **filters):
            self.assertEqual(path, "actions/runs")
            self.assertEqual(filters["branch"], "topic")
            self.assertEqual(filters["event"], "pull_request")
            return [
                {"total_count": 2, "workflow_runs": [RUN]},
                {"total_count": 2, "workflow_runs": [dict(RUN, id=101)]},
            ]

        with patch.object(cancel, "pages", side_effect=pages):
            self.assertEqual(cancel.outstanding(PR, [PR]), {100, 101})

    def test_requires_the_api_to_confirm_the_merged_pr(self):
        with patch.object(cancel, "pages", return_value=[[dict(PR, merged_at=None)]]):
            with self.assertRaisesRegex(RuntimeError, "confirm the merge"):
                cancel.cleanup(EVENT)

    @patch.object(cancel.time, "sleep")
    @patch.object(cancel, "pages", return_value=[[PR]])
    def test_escalate_only_accepted_cancellations_still_active(self, pages, sleep):
        # 100 finishes before POST, 101 stalls, and 102 enters the queue late.
        with patch.object(cancel, "outstanding", side_effect=[{100, 101}, {101, 102}, set()]):
            with patch.object(cancel.subprocess, "run") as post:
                post.side_effect = [Mock(returncode=code) for code in (1, 0, 0, 0)]
                cancel.cleanup(EVENT)
        self.assertEqual([call.args[0][-1].split("/runs/")[1] for call in post.call_args_list],
                         ["100/cancel", "101/cancel", "101/force-cancel", "102/cancel"])
        self.assertEqual(sleep.call_count, 2)

    @patch.object(cancel.time, "sleep")
    @patch.object(cancel, "pages", return_value=[[PR]])
    def test_persistent_errors_fail_without_forcing_a_rejected_request(self, pages, sleep):
        with patch.object(cancel, "outstanding", return_value={100}):
            with patch.object(cancel.subprocess, "run", return_value=Mock(returncode=1)) as post:
                with self.assertRaisesRegex(RuntimeError, "still active"):
                    cancel.cleanup(EVENT)
        self.assertEqual(post.call_count, 3)
        self.assertTrue(all(call.args[0][-1].endswith("/cancel") for call in post.call_args_list))
