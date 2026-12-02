"""Protect strict outage verdicts without creating Kubernetes resources."""
import contextlib
import io
from pathlib import Path
import stat
import tempfile
import unittest

import qualify_cellar_kubernetes as qualification


class OutageVerdictTests(unittest.TestCase):
    def test_only_original_container_ordinary_failure_is_accepted(self):
        original = {"containerID": "containerd://original", "exitCode": 1,
                    "finishedAt": "2026-12-02T00:00:00Z", "reason": "Error"}
        later = dict(original, containerID="containerd://later", exitCode=137)
        self.assertEqual(qualification.ordinary_fence_exit(
            {"state": {"terminated": later}, "lastState": {"terminated": original}},
            "containerd://original"), original)
        self.assertIsNone(qualification.ordinary_fence_exit(
            {"state": {"terminated": later}}, "containerd://original"))

    def test_success_signals_oom_and_incomplete_exit_never_pass(self):
        original = {"containerID": "containerd://original", "exitCode": 1,
                    "finishedAt": "2026-12-02T00:00:00Z", "reason": "Error"}
        rejected = [dict(original, exitCode=code) for code in [0, 134, 137, 143]]
        rejected += [dict(original, signal=15), dict(original, reason="OOMKilled"), dict(original, exitCode=None),
                     dict(original, finishedAt="")]
        for terminated in rejected:
            with self.subTest(terminated=terminated), self.assertRaises(RuntimeError):
                qualification.ordinary_fence_exit(
                    {"lastState": {"terminated": terminated}}, "containerd://original")

    def test_fleet_remains_default_and_object_is_explicit(self):
        required = ["--kubeconfig", "owned", "--cluster", "owned", "--image", "candidate",
                    "--source-revision", "candidate", "--artifacts", "owned"]
        default = qualification.arguments(required)
        self.assertEqual(default.durability, "fleet")
        self.assertEqual(default.large_file_bytes, 3 * 1024**3)
        self.assertEqual(qualification.arguments(required + ["--durability", "object"]).durability,
                         "object")
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as failure:
            qualification.arguments(required + ["--durability", "unsupported"])
        self.assertEqual(failure.exception.code, 2)


class ExternalMaterialTests(unittest.TestCase):
    def test_protected_capture_preserves_bytes_and_refuses_existing_path(self):
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory) / "state.json"
            payload = b'opaque synthetic key bytes\x00\xff'
            qualification.private_file(target, payload)
            self.assertEqual(target.read_bytes(), payload)
            self.assertEqual(stat.S_IMODE(target.stat().st_mode), 0o600)
            with self.assertRaises(FileExistsError):
                qualification.private_file(target, b"replacement")
            self.assertEqual(target.read_bytes(), payload)

    def test_restoration_preserves_secret_data_without_reusing_live_identity(self):
        captured = {"apiVersion": "v1", "kind": "Secret", "type": "Opaque",
                    "metadata": {"name": "state", "uid": "old", "namespace": "owned",
                                 "resourceVersion": "7", "ownerReferences": [{"uid": "old-owner"}]},
                    "data": {"state-key": "c3ludGhldGlj"}, "immutable": True}
        restored = qualification.restored_resource(captured, "state-restored")
        self.assertEqual(restored["metadata"], {"name": "state-restored"})
        self.assertEqual(restored["data"], captured["data"])
        self.assertEqual(restored["type"], "Opaque")
        self.assertTrue(restored["immutable"])
        restored["data"]["state-key"] = "changed"
        self.assertEqual(captured["data"]["state-key"], "c3ludGhldGlj")


if __name__ == "__main__":
    unittest.main()
