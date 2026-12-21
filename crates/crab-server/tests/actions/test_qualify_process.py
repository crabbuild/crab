"""Check the public summary of private process evidence."""

import io
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from qualify_process import (
    check_rerun, ingress_failures, main, object_status, options, peer_config, running_jobs, verified_starts,
)


class ProcessEvidence(unittest.TestCase):
    base = ["--binary", "server", "--media", "media", "--key", "key",
            "--source", "source", "--bucket", "trial"]

    def test_new_peer_keeps_ingress_and_enrollment(self):
        config = ('listen = "127.0.0.1:12001"\nmanagement_listen = "127.0.0.1:1200"\n'
                  '[cells]\npeer_advertise = "https://127.0.0.1:1200"\n'
                  '[cells.actions_executor]\npolicy = "127.0.0.1:1200"\n')
        updated = peer_config(config, 1200, 3400)
        self.assertEqual(updated, config.replace(':1200"', ':3400"', 2))
        for port in (1200, 12001):
            with self.assertRaises(AssertionError):
                peer_config(config, port, 1200)

    def test_new_peer_requires_a_fenced_replacement(self):
        self.assertTrue(options(self.base + ["--replace-host", "tmpabc", "--new-peer"]).new_peer)
        for flags in (["--new-peer"], ["--resume-host", "tmpabc", "--new-peer"],
                      ["--replace-host", "../tmpabc"], ["--resume-host", ""]):
            with self.subTest(flags=flags), patch("sys.stderr", io.StringIO()), self.assertRaises(SystemExit) as error:
                options(self.base + flags)
            self.assertEqual(error.exception.code, 2)

    def test_recovery_rejects_shared_state_before_opening_a_log(self):
        with tempfile.TemporaryDirectory() as scratch, patch.dict(os.environ, TMPDIR=scratch):
            trial = Path(scratch, "tmpabc")
            trial.mkdir()
            trial.chmod(0o750)
            argv = ["probe", *self.base, "--replace-host", trial.name, "--new-peer"]
            with patch("sys.argv", argv), patch("os.umask"), self.assertRaisesRegex(SystemExit, "private trial"):
                main()
            self.assertFalse((trial / "events.log").exists())

    def test_cold_replay_requires_clean_shutdown_of_both_roles(self):
        base = self.base + ["--cold-replay"]
        args = options(base + ["--split", "late", "--rerun", "--wait-for-expiry"])
        self.assertEqual(args.split, "late")
        self.assertTrue(options(base + ["--parallel"]).parallel)
        for conflict in (["--split", "restart"], ["--split", "cancel"], ["--worker-loss"],
                         ["--runtime-outage", "recover"], ["--storage-partition"],
                         ["--host-loss"], ["--resume-host", "tmpabc"], ["--replace-host", "tmpabc"],
                         ["--rerun", "--parallel"], ["--wait-for-expiry"]):
            with self.subTest(flags=conflict), patch("sys.stderr", io.StringIO()), self.assertRaises(SystemExit) as error:
                options(base + conflict)
            self.assertEqual(error.exception.code, 2)

    def test_artifact_probe_distinguishes_missing_objects_from_unavailable_storage(self):
        storage = {"AWS_ACCESS_KEY_ID": "probe", "AWS_SECRET_ACCESS_KEY": "test-only"}
        with patch("qualify_process.subprocess.check_output") as curl:
            for code in (200, 404, 403, 503):
                with self.subTest(code=code):
                    curl.return_value = str(code)
                    if code in (200, 404):
                        self.assertEqual(object_status("http://127.0.0.1/object", storage), code)
                    else:
                        with self.assertRaisesRegex(RuntimeError, str(code)):
                            object_status("http://127.0.0.1/object", storage)
                    self.assertNotIn("test-only", " ".join(curl.call_args.args[0]))

    def test_rerun_rejects_replaced_authority_source_or_plan(self):
        fields = ("event", "workflow", "commit", "source_transaction", "source_expires_ms",
                  "plan_digest", "enrollment", "owner_epoch")
        original = dict.fromkeys(fields, "original")
        original["key"] = {"repository": "team", "run": "selected", "attempt": 1}
        original.update(queued_ms=10, queue_deadline_ms=15, deadline_ms=18)
        replay = dict(original, key=dict(original["key"], attempt=2),
                      queued_ms=20, queue_deadline_ms=25, deadline_ms=28)
        check_rerun(original, replay)
        for field in fields:
            with self.subTest(field=field), self.assertRaises(AssertionError):
                check_rerun(original, {**replay, field: "replaced"})
        for field in original["key"]:
            with self.subTest(field=field), self.assertRaises(AssertionError):
                check_rerun(original, dict(replay, key={**replay["key"], field: "replaced"}))

    def test_summary_retains_only_known_counts(self):
        events = io.BytesIO(
            b'event="cell_ingress_unavailable" class="Repository" replay=false retry_after=true\n'
            b'\x1b[2mevent\x1b[0m="cell_ingress_unavailable" class="ActionRun" replay=true\n'
            b'event="cell_ingress_unavailable" class="unknown" overloaded=true detail=private\n'
            b'event="other" message="cell_ingress_unavailable" replay=true\n'
        )
        self.assertEqual(ingress_failures(events), {
            "total": 3, "Repository": 1, "ActionRun": 1,
            "retry_after": 1, "replay": 1, "overloaded": 1,
        })

    def test_both_execs_must_persist_across_the_same_samples(self):
        samples = [
            "first\nsecond\n", '["a"]', '["b"]',
            "first\nsecond\n", '["a"]', '["c"]',
            "first\nsecond\n", '["d"]', '["c"]',
            "first\nsecond\n", '["d"]', '["c"]',
        ]
        with patch("qualify_process.subprocess.check_output", side_effect=samples) as docker, \
                patch("qualify_process.time.sleep"), patch("sys.stdout", new=io.StringIO()) as output:
            self.assertEqual(running_jobs(2), ["first", "second"])
        self.assertEqual(docker.call_count, len(samples))
        self.assertRegex(output.getvalue(), r"^Observed 2 persistent sandbox execs after [0-9.]+s\n$")

    def test_late_inspect_cannot_extend_startup_deadline(self):
        samples = ["first\n", '["a"]'] * 2
        with patch("qualify_process.subprocess.check_output", side_effect=samples), \
                patch("qualify_process.time.sleep"), \
                patch("qualify_process.time.monotonic", side_effect=[0, 0, 59, 61]):
            with self.assertRaisesRegex(TimeoutError, "running sandbox command"):
                running_jobs(1)

    def test_unstarted_or_duplicate_create_fails_replay_verification(self):
        for extra in ("create lost", "create a", "start orphan"):
            with self.subTest(extra=extra), patch("qualify_process.subprocess.check_output",
                                                  return_value=f"create a\nstart a\n{extra}\n"):
                with self.assertRaisesRegex(AssertionError, "unmatched sandbox"):
                    verified_starts(0)

    def test_concurrent_starts_can_reverse_creation_order(self):
        with patch("qualify_process.subprocess.check_output", return_value="create a\ncreate b\nstart b\nstart a\n"):
            self.assertEqual(verified_starts(0), ["b", "a"])
