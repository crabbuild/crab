"""Exercise Git release proposals without remote credentials or a checkout switch."""

import json
import subprocess
import tempfile
import unittest
from pathlib import Path

import lance_release as release
import retrieval_checks as checks


class Release(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.repo = Path(temp.name)
        self.git("init", "--object-format=sha1", "-b", "main")
        self.git("config", "user.name", "Tester")
        self.git("config", "user.email", "tester@example.org")
        self.path = self.repo / release.SUITE
        self.path.parent.mkdir()
        self.raw = Path(__file__).with_name("native_retrieval.json").read_bytes()
        self.path.write_bytes(self.raw)
        self.base = self.snapshot("initial")
        self.git("switch", "-c", "development")
        self.source = self.snapshot("next")

    def git(self, *args):
        return release.git(self.repo, *args).decode().strip()

    def snapshot(self, name):
        for path in ("index", "model", "data"):
            (self.repo / path).write_text(name)
        self.git("add", ".")
        self.git("commit", "-m", name)
        return self.git("rev-parse", "HEAD")

    def test_proposal_restores_whole_snapshot_without_rewinding_history(self):
        first = release.prepare(self.repo, self.base, self.source)
        head = first["candidate"]
        self.assertEqual(
            release.verify(self.repo, self.base, head)["source"], self.source
        )
        self.git("update-ref", "refs/heads/main", head, self.base)
        second = release.prepare(self.repo, head, None)
        restored = second["candidate"]
        self.assertEqual(
            release.verify(self.repo, head, restored)["action"], "rollback"
        )
        self.assertEqual(second["tree"], release.tree(self.repo, self.base))
        self.assertEqual(release.previous(self.repo, restored), head)
        self.assertEqual(self.git("rev-parse", "main"), head)
        self.assertEqual(self.git("rev-parse", "HEAD"), self.source)

    def test_stale_or_divergent_tree_cannot_use_another_proposal(self):
        head = release.prepare(self.repo, self.base, self.source)["candidate"]
        with self.assertRaisesRegex(ValueError, "parent"):
            release.verify(self.repo, self.source, head)
        forged = self.git(
            "commit-tree",
            release.tree(self.repo, self.base),
            "-p",
            self.base,
            "-m",
            self.git("show", "-s", "--format=%B", head),
        )
        with self.assertRaisesRegex(ValueError, "snapshot"):
            release.verify(self.repo, self.base, forged)

    def test_policy_is_bound_to_the_git_blobs_and_ignores_worktree_edits(self):
        self.path.write_text("{}")
        self.assertEqual(release.suite(self.repo, self.base, self.source), self.raw)
        changed = self.snapshot("weaker")
        with self.assertRaisesRegex(ValueError, "reviewed suite"):
            release.prepare(self.repo, self.base, changed)

    def test_unverified_release_metadata_cannot_describe_a_rollback(self):
        with self.assertRaises(subprocess.CalledProcessError):
            release.prepare(self.repo, self.base, None)
        with self.assertRaisesRegex(ValueError, "prior release"):
            release.proposal(self.repo, self.source, self.snapshot("other"), "rollback")

    def test_native_queries_use_the_same_embedding_on_both_sides(self):
        policy = json.loads(self.raw)
        self.assertEqual(checks.native_policy(policy), ("vector", "l2"))
        self.assertIs(checks.validate(policy), int)
        self.assertTrue(all(q["base"] == q["candidate"] for q in policy["queries"]))

    def test_unknown_suite_version_or_per_side_override_is_rejected(self):
        for change in (
            {"version": 2},
            {"version": True},
            {"candidate": {}},
            {"metric": "missing"},
        ):
            with self.subTest(change=change), self.assertRaises(ValueError):
                checks.native_policy(json.loads(self.raw) | change)

    def test_native_ranking_must_be_complete_and_pinned(self):
        from unittest.mock import patch

        policy = json.loads(self.raw)
        index = checks.native_policy(policy)
        pins = {"base": {"commit": self.base}, "candidate": {"commit": self.source}}
        ranking = {
            "metric": "l2",
            "key_type": "Int64",
            "probes": 1,
            "partitions": 4,
            "indexed_fragments": 1,
            "fragments": 2,
            "hits": [{"key": str(i), "row_idx": i, "distance": i} for i in range(2)],
        }
        base = {
            "commit": self.base,
            "rows": 512,
            "table_version": "2",
            "ranking": ranking,
        }
        head = {**base, "commit": self.source}
        answer = {
            "repository": "private",
            "config": "default",
            "split": "train",
            "base": base,
            "head": head,
        }

        def evaluate():
            with patch.object(checks, "post", return_value=answer):
                return checks.native(
                    None, None, policy, policy["queries"][0], pins, int, index
                )

        self.assertEqual(evaluate()[1][1], 1.0)
        for change in (
            {"commit": self.base},
            {"table_version": "3"},
            {"rows": 16385},
            {"ranking": {**ranking, "metric": "dot"}},
            {"ranking": {**ranking, "key_type": "Utf8"}},
            {"ranking": {**ranking, "probes": 5}},
            {"ranking": {**ranking, "hits": ranking["hits"][:1]}},
            {"ranking": {**ranking, "hits": ranking["hits"][:1] * 2}},
        ):
            answer["head"] = head | change
            with self.subTest(change=change), self.assertRaises(ValueError):
                evaluate()
