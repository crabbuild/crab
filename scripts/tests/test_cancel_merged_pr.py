from pathlib import Path
import re
import unittest
from unittest.mock import Mock, patch

from scripts import cancel_merged_pr as cancel


PR = {
    "number": 42, "created_at": "2026-01-02", "merged_at": "2026-01-05", "closed_at": "2026-01-05",
    "head": {"repo": {"id": 1}, "ref": "topic", "label": "org:topic", "sha": "new"},
}
REPO = {"id": 1, "default_branch": "main"}
RUN = {
    "id": 100, "event": "pull_request", "status": "queued",
    "head_repository": {"id": 1, "owner": {"login": "org"}},
    "head_branch": "topic", "head_sha": "old", "created_at": "2026-01-03", "pull_requests": [],
}


class MergeCleanup(unittest.TestCase):
    def test_merge_matrix_covers_each_pr_concurrency_group(self):
        workflows = Path(__file__).resolve().parents[2] / ".github/workflows"
        matrix = workflows / "cancel-merged-pr-groups.yml"
        prefixes = re.findall(r"^ +- (.+)$", matrix.read_text(), re.MULTILINE)
        called = (workflows / "cancel-pr-group.yml").read_text()
        template = re.search(r"^  group: (.+)$", called, re.MULTILINE)
        self.assertIsNotNone(template)
        actual = [template[1].replace("${{ inputs.prefix }}", prefix) for prefix in prefixes]
        expected = []
        for path in workflows.glob("*.y*ml"):
            text = path.read_text()
            if path == matrix or not re.search(r"^  pull_request:", text, re.MULTILINE):
                continue
            # Resolve the naming convention used by the PR workflows. A new
            # group format needs a matching merge-time cancellation rule.
            name = re.search(r"^name: (.+)$", text, re.MULTILINE)
            group = re.search(r"^  group: (.+)$", text, re.MULTILINE)
            self.assertIsNotNone(name, path.name)
            self.assertIsNotNone(group, path.name)
            key = group[1].replace("${{ github.workflow }}", name[1])
            expected.append(key.replace(" || github.ref", ""))
        self.assertCountEqual(actual, expected)

    def test_never_target_the_default_branch_or_main(self):
        runs = [dict(RUN, head_branch=branch) for branch in ("main", "stable")]
        with patch.object(cancel, "active_runs", return_value=runs), patch.object(cancel, "pages") as pages:
            self.assertEqual(cancel.outstanding(dict(REPO, default_branch="stable")), {})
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
        heads = []

        def pages(path, **filters):
            if path == "pulls":
                heads.append(filters["head"])
                return [[PR]]
            self.assertEqual(path, "actions/runs")
            self.assertEqual(filters["event"], "pull_request")
            return [
                {"total_count": 2, "workflow_runs": [RUN]},
                {"total_count": 2, "workflow_runs": [dict(RUN, id=101)]},
            ]

        with patch.object(cancel, "pages", side_effect=pages):
            self.assertEqual(cancel.outstanding(REPO), {100: 42, 101: 42})
        self.assertEqual(heads, ["org:topic"])

    def test_one_push_covers_backlogged_merges_and_preserves_open_and_closed_unmerged_prs(self):
        runs = []
        pulls = {}
        for number in (42, 43, 44, 45):
            branch = f"topic-{number}"
            runs.append(dict(RUN, id=number + 100, head_branch=branch))
            pr = dict(PR, number=number, head=dict(PR["head"], ref=branch))
            if number in (44, 45):
                pr["merged_at"] = None
            if number == 45:
                pr["closed_at"] = None
            pulls[f"org:{branch}"] = [[pr]]
        with patch.object(cancel, "active_runs", return_value=runs), patch.object(
            cancel, "pages", side_effect=lambda path, state, head: pulls[head]
        ):
            self.assertEqual(cancel.outstanding(REPO), {142: 42, 143: 43})

    def test_truncated_scans_fail_before_cancellation(self):
        with patch.object(cancel, "pages", return_value=[{"total_count": 1001}]):
            with self.assertRaisesRegex(RuntimeError, "truncated"):
                cancel.cleanup(REPO)

    @patch.object(cancel.time, "sleep")
    def test_escalate_only_accepted_cancellations_still_active(self, sleep):
        # 100 finishes before POST, 101 stalls, and 102 enters the queue late.
        with patch.object(cancel, "outstanding", side_effect=[{100: 42, 101: 42}, {101: 42, 102: 43}, {}]):
            with patch.object(cancel.subprocess, "run") as post:
                post.side_effect = [Mock(returncode=code) for code in (1, 0, 0, 0)]
                cancel.cleanup(REPO)
        self.assertEqual([call.args[0][-1].split("/runs/")[1] for call in post.call_args_list],
                         ["100/cancel", "101/cancel", "101/force-cancel", "102/cancel"])
        self.assertEqual(sleep.call_count, 2)

    @patch.object(cancel.time, "sleep")
    def test_persistent_errors_fail_without_forcing_a_rejected_request(self, sleep):
        with patch.object(cancel, "outstanding", return_value={100: 42}):
            with patch.object(cancel.subprocess, "run", return_value=Mock(returncode=1)) as post:
                with self.assertRaisesRegex(RuntimeError, "still active"):
                    cancel.cleanup(REPO)
        self.assertEqual(post.call_count, 3)
        self.assertTrue(all(call.args[0][-1].endswith("/cancel") for call in post.call_args_list))

    def test_slow_cancellation_gets_a_bounded_read_only_confirmation_window(self):
        for finish_at, expected_time in [(100, 120), (301, 330), (None, 330)]:
            with self.subTest(finish_at=finish_at):
                elapsed = 0

                def advance(seconds):
                    nonlocal elapsed
                    elapsed += seconds

                def active():
                    if finish_at is None or elapsed < finish_at:
                        yield RUN
                    yield dict(RUN, id=101)

                with (
                    patch.object(cancel.time, "monotonic", side_effect=lambda: elapsed),
                    patch.object(cancel.time, "sleep", side_effect=advance),
                    patch.object(cancel, "outstanding", return_value={100: 42}),
                    patch.object(cancel, "active_runs", side_effect=active),
                    patch.object(cancel.subprocess, "run", return_value=Mock(returncode=0)) as post,
                ):
                    if finish_at is not None:
                        cancel.cleanup(REPO)
                    else:
                        with self.assertRaisesRegex(RuntimeError, r"still active.*100"):
                            cancel.cleanup(REPO)
                self.assertEqual(elapsed, expected_time)
                self.assertEqual([call.args[0][-1].split("/runs/")[1] for call in post.call_args_list],
                                 ["100/cancel", "100/force-cancel"])
