"""Exercise the qualification deadline without a privileged container host."""

import io
from itertools import count
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest.mock import patch

import qualify_pressure as pressure


class Pressure(unittest.TestCase):
    def setUp(self):
        scratch = self.enterContext(tempfile.TemporaryDirectory())
        self.enterContext(patch.dict(os.environ, TMPDIR=scratch))
        self.enterContext(patch.object(pressure, "stalls", side_effect=count(0, 1000)))
        self.binary = Path(scratch) / "probe"
        self.binary.write_text("#!/bin/sh\nexec sleep 0.25\n")
        self.binary.chmod(0o700)

    def test_deadline_kills_probe_even_while_sync_is_stalled(self):
        self.binary.write_text("#!/bin/sh\nexec sleep 30\n")
        blocked = threading.Event()
        resume = threading.Event()

        def stall(_):
            blocked.set()
            resume.wait(5)

        self.enterContext(patch.object(pressure, "PROBE_SECONDS", 0.5))
        self.enterContext(patch.object(pressure, "STOP_SECONDS", 0.5))
        self.enterContext(patch.object(os, "fdatasync", stall, create=True))
        try:
            with self.assertRaises(subprocess.TimeoutExpired):
                pressure.trial(self.binary, "fleet")
            self.assertTrue(blocked.is_set())
        finally:
            resume.set()

    def test_failed_probe_preserves_exit_code_without_measured_pressure(self):
        self.binary.write_text("#!/bin/sh\nexit 7\n")
        with patch.object(pressure, "stalls", return_value=0), patch.object(os, "fdatasync", create=True):
            self.assertEqual(pressure.trial(self.binary, "fleet"), 7)

    def test_successful_probe_requires_writer_to_stop(self):
        resume = threading.Event()
        self.enterContext(patch.object(pressure, "STOP_SECONDS", 0.1))
        self.enterContext(patch.object(os, "fdatasync", lambda _: resume.wait(5), create=True))
        try:
            with self.assertRaisesRegex(TimeoutError, "writer failed to stop"):
                pressure.trial(self.binary, "fleet")
        finally:
            resume.set()

    def test_writer_failure_after_first_sync_rejects_trial(self):
        with patch.object(os, "fdatasync", side_effect=[None, OSError("disk full")], create=True):
            with self.assertRaisesRegex(OSError, "disk full"):
                pressure.trial(self.binary, "fleet")

    def test_completed_sync_and_stalls_allow_success(self):
        # The filesystem can stall longer than a fixed sleep. Exit only
        # after the writer has completed a real sync and counted it.
        self.binary.write_text(
            '#!/bin/sh\nwhile [ ! -e "$TMPDIR/synced" ]; do sleep 0.01; done\n'
        )
        synced = self.binary.with_name("synced")
        completed = False

        def sync(fd):
            nonlocal completed
            if completed:
                synced.touch()
            else:
                os.fsync(fd)
                completed = True

        with patch.object(os, "fdatasync", sync, create=True):
            self.assertEqual(pressure.trial(self.binary, "fleet"), 0)
        self.assertTrue(completed)

    def test_ignored_probe_is_rejected_before_docker_access(self):
        self.enterContext(patch.object(sys, "argv", ["qualify_pressure.py", "probe"]))
        case = "host::api_routes_to_runner_and_retires_at_capacity"
        self.enterContext(patch.object(subprocess, "check_output", return_value=f"{case}: test\n"))
        inventory = self.enterContext(patch.object(pressure, "inventory"))
        with self.assertRaisesRegex(SystemExit, "ignored"):
            pressure.main()
        inventory.assert_not_called()

    def test_opt_in_profiles_execute_only_the_selected_opt_in_test(self):
        self.enterContext(patch.object(pressure, "inventory", return_value=(set(), set(), set())))
        self.binary.write_text(
            '#!/bin/sh\n'
            'if [ "$1" = --list ]; then echo "$3: test"; exit 0; fi\n'
            'printf "%s\\n" "$@" > "$TMPDIR/args"\n'
            'while [ ! -e "$TMPDIR/synced" ]; do sleep 0.01; done\n'
        )
        synced = self.binary.with_name("synced")
        for profile, case in [
            ("cache", "api::actions::tests::cache_saves_after_success_and_restores_across_jobs_and_attempts"),
            ("push-filter", "api::actions::tests::push_filters_use_net_changes_even_after_an_intermediate_edit"),
            ("rerun", "api::actions::tests::signed_rerun_checks_out_retained_commit_and_keeps_attempt_artifacts_separate"),
            ("compute-pids", "host::compute_runner_retires_at_pid_limit"),
            ("compute-burst", "host::compute_runner_retires_after_pid_burst"),
            ("compute-guarded", "host::compute_runner_preserves_runtime_headroom"),
            ("spool", "host::exited_jobs_hold_both_output_slots_until_retirement"),
        ]:
            args = ["qualify_pressure.py", str(self.binary), "--profile", profile]
            with self.subTest(profile=profile), patch.object(sys, "argv", args):
                with patch.object(os, "fdatasync", lambda _: synced.touch(), create=True):
                    self.assertEqual(pressure.main(), 0)
                synced.unlink()
                self.assertEqual(self.binary.with_name("args").read_text().splitlines(), [
                    "--ignored", "--exact", case, "--test-threads=1", "--nocapture",
                ])

    def test_opt_in_profiles_reject_an_unignored_test_before_docker_access(self):
        inventory = self.enterContext(patch.object(pressure, "inventory"))
        for profile, case in pressure.OPT_IN_PROBES.items():
            args = ["qualify_pressure.py", "probe", "--profile", profile]
            with self.subTest(profile=profile), patch.object(sys, "argv", args):
                with patch.object(subprocess, "check_output", side_effect=[f"{case}: test\n", ""]):
                    with self.assertRaisesRegex(SystemExit, "ignored"):
                        pressure.main()
                inventory.assert_not_called()

    def test_volume_change_rejects_a_successful_trial(self):
        self.enterContext(patch.object(sys, "argv", ["qualify_pressure.py", "probe"]))
        case = "host::api_routes_to_runner_and_retires_at_capacity"
        self.enterContext(patch.object(subprocess, "check_output", side_effect=[f"{case}: test\n", ""]))
        self.enterContext(patch.object(pressure, "inventory", side_effect=[
            (set(), set(), {"existing"}), (set(), set(), {"stranded"}),
        ]))
        self.enterContext(patch.object(pressure, "trial", return_value=0))
        errors = self.enterContext(patch.object(sys, "stderr", io.StringIO()))
        self.assertEqual(pressure.main(), 1)
        self.assertIn("added volumes=['stranded'] removed volumes=['existing']", errors.getvalue())

    def test_timeout_reports_stranded_resources_without_removing_them(self):
        self.enterContext(patch.object(sys, "argv", ["qualify_pressure.py", "probe", "--profile", "standard-4"]))
        case = "host::compute_runner_retires_at_capacity_with_server_deadlines"
        commands = self.enterContext(patch.object(subprocess, "check_output", side_effect=[
            f"{case}: test\n", "", "", "default\n", "", "helper\n", "default\ninternal\n", "",
        ]))
        trial = self.enterContext(patch.object(pressure, "trial", side_effect=subprocess.TimeoutExpired("probe", 1)))
        errors = self.enterContext(patch.object(sys, "stderr", io.StringIO()))
        with self.assertRaises(subprocess.TimeoutExpired):
            pressure.main()
        self.assertIn("containers=['helper'] added networks=['internal']", errors.getvalue())
        trial.assert_called_once_with("probe", case)
        self.assertEqual(commands.call_count, 8)
