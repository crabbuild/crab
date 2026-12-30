"""Exercise the deployment drill without touching a real deployment."""

import unittest
from unittest.mock import Mock, patch

from verify_lance_replicas import verify_replicas


class Deployment(unittest.TestCase):
    def setUp(self):
        self.nodes = ["https://a.example.org", "https://b.example.org"]
        data = {"commit": "abc", "config": "default", "split": "train", "spec": "one"}
        self.receipt = {
            "scope": {"repository": "repo"},
            "id": "active",
            "generation": 3,
            "previous": "old",
            "manifest": {"search": {}, "data": data, "rows": 10000000},
        }
        self.result = dict(
            repository="repo",
            release="active",
            generation=3,
            search={},
            peer_lists=2,
            indexed_rows=10_000_000,
            nprobes=4,
            rows=[{"row": {"id": 9}}],
            **data,
        )

    def run_probe(self, **kwargs):
        return verify_replicas(
            self.nodes,
            "team/private",
            "fixture",
            self.receipt,
            {"query": {"vector": [1]}, "nprobes": 4},
            [{"id": 9}],
            **kwargs,
        )

    @patch("verify_lance_replicas.requests.post")
    def test_recovery_warms_each_origin_and_rejects_previous(self, post):
        def answer(url, *, json, allow_redirects, **kwargs):
            self.assertFalse(allow_redirects)
            pin = json.get("expected_release")
            if pin == "old":
                return Mock(status_code=409)
            cost = "get=2" if pin else "get=0, head=0, range=0, bytes=0"
            response = Mock(
                status_code=200,
                headers={
                    "Cache-Control": "no-store",
                    "crab-dataset-storage": cost,
                    "crab-dataset-replica": url,
                },
            )
            response.json.return_value = self.result
            return response

        def first(*args, **kwargs):
            post.side_effect = answer
            return Mock(status_code=503)

        post.side_effect = first
        evidence = self.run_probe(
            prewarm=True,
            recover_seconds=5,
            min_peer_lists=2,
            min_indexed_rows=10_000_000,
        )
        self.assertEqual([p["origin"] for p in evidence["probes"]], self.nodes)
        self.assertEqual(post.call_count, 7)
        for origin in self.nodes:
            pins = [
                c.kwargs["json"].get("expected_release")
                for c in post.call_args_list
                if c.args[0].startswith(origin)
            ]
            self.assertEqual(pins[-3:], ["active", None, "old"])

    @patch("verify_lance_replicas.requests.post")
    def test_two_origins_cannot_pass_on_one_worker(self, post):
        self.receipt["previous"] = None
        post.return_value.status_code = 200
        post.return_value.headers = {
            "Cache-Control": "no-store",
            "crab-dataset-storage": "get=1",
            "crab-dataset-replica": "a",
        }
        post.return_value.json.return_value = self.result
        with self.assertRaisesRegex(RuntimeError, "same Fleet replica"):
            self.run_probe()

    @patch("verify_lance_replicas.requests.post")
    def test_conflict_is_terminal_during_recovery(self, post):
        post.return_value.status_code = 409
        with self.assertRaisesRegex(RuntimeError, "409"):
            self.run_probe(recover_seconds=10)
        self.assertLessEqual(post.call_count, 2)

    @patch("verify_lance_replicas.requests.post")
    def test_incorrect_success_cannot_pass(self, post):
        post.return_value.status_code = 200
        post.return_value.headers = {
            "Cache-Control": "no-store",
            "crab-dataset-storage": "get=1",
        }
        for change, message in [
            ({"generation": 2}, "generation"),
            ({"rows": []}, "ranked rows"),
            ({"peer_lists": 0}, "peer"),
            ({}, "warm cache"),
        ]:
            with self.subTest(message):
                post.return_value.json.return_value = {**self.result, **change}
                with self.assertRaisesRegex(RuntimeError, message):
                    self.run_probe(prewarm=True, recover_seconds=5, min_peer_lists=1)

    @patch("verify_lance_replicas.requests.post")
    def test_small_index_cannot_pass_scale_gate(self, post):
        with self.assertRaisesRegex(ValueError, "requested scale"):
            self.run_probe(min_indexed_rows=10000001)
        post.assert_not_called()

    @patch("verify_lance_replicas.requests.post")
    def test_invalid_origins_rejected_before_transmitting_credentials(self, post):
        for node in (
            "https://a.example.org:443",
            "https://user@example.org",
            "http://b.example.org",
            "https://b.example.org/path",
        ):
            self.nodes[1] = node
            with self.assertRaises(ValueError):
                self.run_probe()
        post.assert_not_called()
