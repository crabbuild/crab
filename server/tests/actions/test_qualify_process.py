"""Check the public summary of private process evidence."""

import hashlib
from http.client import HTTPConnection, RemoteDisconnected
import io
import json
import os
import sys
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

import qualify_api
import qualify_renewal
from qualify_process import (
    check_rerun, ended, idle_networks, ingress_failures, interrupted_children, long_workflow, main, object_status, options,
    partition_jobs, peer_config, qualify, running_jobs, runsc_available, terminal, verified_starts,
    wait_for_exit, wait_stopped,
)


class ProcessEvidence(unittest.TestCase):
    base = ["--binary", "server", "--media", "media", "--key", "key",
            "--source", "source", "--bucket", "trial"]

    def test_long_job_keeps_the_artifact_and_parallel_checks(self):
        for name in ("parallel.yml", "artifact-context.yml"):
            with self.subTest(name=name):
                source = Path(__file__).with_name(name).read_text()
                trial = long_workflow(source)
                self.assertIn("  build:\n    timeout-minutes: 150\n", trial)
                self.assertIn("          sleep 3660\n          echo 'build ready'", trial)
                self.assertEqual(trial.replace("    timeout-minutes: 150\n", "")
                                 .replace("          sleep 3660\n", ""), source)

    def test_long_job_excludes_faults_and_reruns(self):
        for flag in ("--worker-loss", "--rerun"):
            with self.subTest(flag=flag), patch("sys.stderr", io.StringIO()), self.assertRaises(SystemExit):
                options(self.base + ["--long-job", flag])
        self.assertTrue(options(self.base + ["--long-job", "--parallel"]).long_job)

    def test_replacement_checks_daemon_before_initializing_local_state(self):
        args = options(self.base + ["--replace-host", "tmpabc"])
        with tempfile.TemporaryDirectory() as root, patch("qualify_process.subprocess.check_output", return_value=b"{}"):
            with self.assertRaisesRegex(RuntimeError, "register runsc"):
                qualify(args, Path(root), None)
            self.assertEqual(list(Path(root).iterdir()), [])

    def test_runtime_restore_requires_exactly_one_qualified_overlay(self):
        quota = "--overlay2=root:self,size=68719476736"
        with patch("qualify_process.subprocess.check_output") as docker:
            for args in (None, [], ["--overlay"], ["--overlay2=root:self,size=1048576"], [quota, quota], [quota, "--overlay2=none"]):
                docker.return_value = json.dumps({"runsc": {"runtimeArgs": args}})
                with self.subTest(args=args), self.assertRaisesRegex(RuntimeError, "64 GiB"):
                    runsc_available()
            docker.return_value = json.dumps({"runsc": {"runtimeArgs": ["--debug=false", quota]}})
            self.assertTrue(runsc_available())

    def test_cleanup_preserves_only_original_volumes(self):
        networks = {"bridge", "internal"}
        volumes = {"preexisting"}
        with patch("qualify_process.inventory") as inventory:
            inventory.return_value = set(), networks, volumes
            self.assertEqual(idle_networks(volumes), networks)
            for changed in (set(), volumes | {"workspace"}):
                inventory.return_value = set(), networks, changed
                with self.subTest(changed=changed), self.assertRaisesRegex(AssertionError, "volumes"):
                    idle_networks(volumes)

    def test_supervision_requires_a_storage_partition(self):
        with patch("sys.stderr", io.StringIO()), self.assertRaises(SystemExit):
            options(self.base + ["--supervise"])
        args = options(self.base + ["--supervise", "--storage-partition", "--parallel"])
        self.assertTrue(args.supervise)

    def test_recovery_pressure_spans_one_interruption_with_one_writer(self):
        flags = self.base + ["--recovery-pressure", "--parallel"]
        for interruption in ("--worker-loss", "--storage-partition", "--renewal-faults"):
            self.assertTrue(options(flags + [interruption]).recovery_pressure)
        for extra in ([], ["--renewal-faults", "--startup-pressure"]):
            with self.subTest(extra=extra), patch("sys.stderr", io.StringIO()), self.assertRaises(SystemExit):
                options(flags + extra)

    def test_renewal_faults_cannot_share_another_fault_or_clean_replay(self):
        flags = self.base + ["--renewal-faults", "--parallel"]
        self.assertTrue(options(flags).renewal_faults)
        for conflict in ("--cold-replay", "--storage-partition", "--worker-loss"):
            with self.subTest(conflict=conflict), patch("sys.stderr", io.StringIO()), self.assertRaises(SystemExit):
                options(flags + [conflict])

    def test_only_the_replaced_writers_original_conditional_put_reaches_storage_late(self):
        node = "/bucket/nodes/crab-" + "a" * 64 + ".json"
        original = b'{"generation":"old","expires_ms":1}'
        retry = b'{"generation":"old","expires_ms":2}'
        replacement = b'{"generation":"new"}'
        with qualify_renewal.faults("http://127.0.0.1:1234") as (renewal, address), \
                patch("qualify_renewal.HTTPConnection") as upstream:
            remote = upstream.return_value
            response = remote.getresponse.return_value
            response.status = 200
            response.read.return_value = b""
            response.getheaders.return_value = []

            def send(method, path, body=None, version='"first"'):
                client = HTTPConnection("127.0.0.1", int(address.split(":")[-1]), timeout=5)
                try:
                    client.request(method, path, body, {"If-Match": version})
                    return client.getresponse().status
                finally:
                    client.close()

            self.assertEqual(send("PUT", node, original), 200)
            renewal.armed.set()
            for body in (original, retry):
                with self.assertRaises(RemoteDisconnected):
                    send("PUT", node, body)
            self.assertEqual(remote.request.call_count, 1)
            self.assertEqual(send("GET", node), 200)
            self.assertEqual(send("PUT", "/bucket/other", original), 200)
            self.assertEqual(send("PUT", node, replacement, '"other"'), 200)
            with self.assertRaisesRegex(AssertionError, "same lease"):
                renewal.deliver()
            self.assertEqual(send("PUT", node, replacement), 200)
            with self.assertRaisesRegex(AssertionError, "HTTP 200"):
                renewal.deliver()
            response.status = 412
            with patch("sys.stdout", io.StringIO()):
                renewal.deliver()
            method, path, body, headers = remote.request.call_args.args
            self.assertEqual((method, path, body, headers["If-Match"]), ("PUT", node, original, '"first"'))

    def test_lost_reply_requires_readback_and_a_successful_renewal_of_that_version(self):
        node = "/nodes/crab-" + "1" * 64 + ".json"
        renewal = qualify_renewal.Renewal(1234)
        renewal.armed.set()
        renewal.hold(node, {"If-Match": "old"}, b'{"generation":"original"}')
        request = Mock(path=node, command="PUT", headers={"If-Match": "old"})
        response = Mock(status=200)
        response.getheader.return_value = "committed"
        body = b'{"generation":"replacement"}'
        self.assertFalse(renewal.suppress_reply(request, body, response, b""))
        renewal.drop_reply.set()
        request.headers["If-Match"] = "acquired"
        self.assertTrue(renewal.suppress_reply(request, body, response, b""))
        request.headers["If-Match"] = "committed"
        read = Mock(path=node, command="GET")
        renewal.suppress_reply(read, b"", response, b"other")
        self.assertFalse(renewal.suppress_reply(request, body, response, b""))
        self.assertFalse(renewal.renewed.is_set())
        renewal.suppress_reply(read, b"", response, body)
        renewal.suppress_reply(request, b'{"generation":"another"}', response, b"")
        self.assertFalse(renewal.renewed.is_set())
        renewal.suppress_reply(request, body, response, b"")
        self.assertTrue(renewal.renewed.is_set())

    def test_partition_requires_the_original_child_to_exit_without_replacement(self):
        parent = Mock(pid=12)
        parent.poll.return_value = None
        with patch("qualify_process.subprocess.check_output") as ps, patch("qualify_process.time.sleep"):
            ps.side_effect = ["12 17\n17 20", "1 12\n1 20"]
            wait_for_exit(parent, 17)
            ps.side_effect = ["12 18"]
            with self.assertRaisesRegex(AssertionError, "replaced"):
                wait_for_exit(parent, 17)
            parent.poll.return_value = 75
            ps.side_effect = ["1 20"]
            with self.assertRaisesRegex(RuntimeError, "supervisor exited"):
                wait_for_exit(parent, 17)

    def test_cancellation_waits_for_full_view_and_released_claims(self):
        released = {"status": "cancelled", "executor_jobs": []}
        views = iter([{"status": "pending"}, {"status": "queued", "executor_jobs": []},
                      {"status": "cancelling"}, {"status": "cancelled", "executor_jobs": ["build"]}, released])
        with patch("qualify_process.time.sleep"):
            self.assertEqual(terminal(lambda _: next(views), "run", 120), released)
        with self.assertRaises(KeyError):
            terminal(lambda _: {"status": "cancelled"}, "run", 120)

    def test_a_lost_job_must_give_its_reason_and_a_cancellation_stays_cancelled(self):
        def view(status, reason=""):
            lines = {"stderr": {"lines": ["redacted", reason]}}
            # Nobody seals the log of a job whose host is gone.
            page = {"eof": True, "step": lines} if status == "failure" else {"eof": False, "step": None, "open": lines}
            detail = {"status": status, "executor_jobs": [], "artifacts": [],
                      "jobs": [{"id": "build[0]", "state": status}, {"id": "check[0]", "state": "skipped"}]}
            return lambda path: page if "/jobs/build%5B0%5D/logs?cursor=0" in path else detail
        with patch("sys.stdout", io.StringIO()):
            ended(view("failure", "Error: The sandbox stopped before this step finished."), "run")
            ended(view("cancelled", "Error: The runner lost its connection to Crab."), "run")
            ended(view("cancelled"), "run", cancelled=True)
            for request, cancelled in ((view("failure", "no reason"), False), (view("success"), False),
                                       (view("cancelled"), False), (view("failure", "Error: lost"), True)):
                with self.assertRaises(AssertionError):
                    ended(request, "run", cancelled)

    def test_timeout_reports_only_the_outstanding_claim_count(self):
        view = {"status": "queued", "executor_jobs": ["private"]}
        with patch("qualify_process.time.monotonic", side_effect=[0, 1, 121]), patch("qualify_process.time.sleep"), \
                self.assertRaises(TimeoutError) as error:
            terminal(lambda _: view, "run", 120)
        self.assertEqual(str(error.exception), "workflow execution, last observation: executor claims 1")

    def test_remote_api_requires_split_and_a_single_ssh_alias(self):
        split = ["--split", "late"]
        self.assertEqual(options(self.base + split + ["--api-host", "api-1"]).api_host, "api-1")
        invalid = ["", "-v", "a b", "a;b", "a@b", "host:22"]
        for flags in [["--api-host", "api"]] + [split + ["--api-host", name] for name in invalid]:
            with self.subTest(flags=flags), patch("sys.stderr", io.StringIO()), self.assertRaises(SystemExit):
                options(self.base + flags)

    def test_external_api_requires_runner_disk_loss_with_same_peer(self):
        flags = self.base + ["--parallel", "--external-api"]
        for mode in (["--host-loss"], ["--replace-host", "tmpabc"]):
            self.assertTrue(options(flags + mode).external_api)
        for mode in ([], ["--split", "partition", "--api-host", "api"], ["--resume-host", "tmpabc"],
                     ["--replace-host", "tmpabc", "--new-peer"]):
            with self.subTest(mode=mode), patch("sys.stderr", io.StringIO()), self.assertRaises(SystemExit):
                options(flags + mode)

    def test_external_api_must_survive_runner_replacement_and_confirm_shutdown(self):
        original = "a" * 64
        for identity, reply, message in (("b" * 64, "stopped", "restarted"), ("", "stopped", "digest"),
                                         (original, "unknown", "shutdown")):
            with self.subTest(message=message), patch("sys.stdout", io.StringIO()), \
                    patch("sys.stdin", io.StringIO(f"{identity}\n{reply}\n")), \
                    patch("qualify_api.select.select", return_value=([1], [], [])), \
                    self.assertRaisesRegex(RuntimeError, message):
                with qualify_api.external("tmpabc", (1, 2, 3), previous=original) as current:
                    self.assertEqual(current, original)
                    self.assertEqual(message, "shutdown")

    def test_external_api_connects_to_same_process_before_stopping_it(self):
        identity = "1" * 64
        with patch("sys.stdin", io.StringIO(f"{identity}\nstopped\n")), patch("sys.stdout", io.StringIO()) as output, \
                patch("qualify_api.select.select", return_value=([1], [], [])):
            with qualify_api.external("tmpabc", (1, 2, 3), previous=identity) as current:
                self.assertEqual(current, identity)
                self.assertNotIn("Stop", output.getvalue())
            self.assertEqual(output.getvalue().splitlines(),
                             ["Attach external API tmpabc 1 2 3", "Stop external API tmpabc"])

    def test_partition_requires_two_running_slots_and_an_independent_api(self):
        flags = ["--split", "partition"]
        required = ["--parallel", "--api-host", "api"]
        self.assertEqual(options(self.base + flags + required).split, "partition")
        for extra in ([], ["--parallel"], ["--api-host", "api"], required + ["--startup-pressure"]):
            with self.subTest(extra=extra), patch("sys.stderr", io.StringIO()), self.assertRaises(SystemExit):
                options(self.base + flags + extra)

    def test_partition_separates_both_peer_directions_from_http_and_storage(self):
        controller = qualify_api.connection("api", 1, 2, 3, 4, separate=True)
        with patch("qualify_api.transport") as transport:
            with qualify_api.peer_link("api", 2, 3, None):
                peers = transport.call_args.args[0]
        for command, forwards in ((controller, [("-L", 1), ("-R", 4)]), (peers, [("-L", 2), ("-R", 3)])):
            self.assertEqual([(arg, command[i + 1]) for i, arg in enumerate(command) if arg in ("-L", "-R")],
                             [(direction, f"127.0.0.1:{port}:127.0.0.1:{port}") for direction, port in forwards])
            self.assertEqual(command[command.index("-S") + 1], "none")

    def test_failed_cancellation_resumes_the_private_link(self):
        command = [sys.executable, "-I", "-u", qualify_api.__file__]
        with qualify_api.transport(command, None, None) as link:
            with patch("qualify_process.subprocess.run"), patch("sys.stdout", new=io.StringIO()):
                with self.assertRaises(AssertionError):
                    partition_jobs(link, ["a", "b"], lambda: 503)
            link.stdin.close()
            self.assertEqual(link.wait(timeout=3), 0)

    def test_late_stop_sample_cannot_qualify_a_partition(self):
        with patch("qualify_process.subprocess.check_output", return_value=""), \
                patch("qualify_process.time.monotonic", side_effect=[64, 66, 66]), patch("qualify_process.time.sleep"):
            with self.assertRaisesRegex(TimeoutError, "deadline"):
                wait_stopped(["a", "b"], deadline=65)

    def test_remote_api_forwards_only_loopback_with_pinned_host_keys(self):
        command = qualify_api.connection("api", 1, 2, 3, 4)
        self.assertIn("StrictHostKeyChecking=yes", command)
        self.assertIn("ExitOnForwardFailure=yes", command)
        self.assertIn("ForwardAgent=no", command)
        self.assertEqual([(arg, command[i + 1]) for i, arg in enumerate(command) if arg in ("-L", "-R")], [
            ("-L", "127.0.0.1:1:127.0.0.1:1"), ("-L", "127.0.0.1:2:127.0.0.1:2"),
            ("-R", "127.0.0.1:3:127.0.0.1:3"), ("-R", "127.0.0.1:4:127.0.0.1:4"),
        ])

    def test_remote_api_receives_executor_only_after_signed_enrollment(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            initial = {"server.toml", "ca.crt", "peer.crt", "peer.key"}
            for name in initial | {"executor.der", "authority.pem", "ca.key", "events.log"}:
                (root / name).touch()
            (root / "server.toml").write_text("[cells]\n")
            self.assertEqual(set(qualify_api.deployment(root)), initial)
            (root / "server.toml").write_text("[cells.actions_executor]\n")
            with self.assertRaisesRegex(ValueError, "remote placement"):
                qualify_api.deployment(root)
            (root / "server.toml").write_text('[cells.actions_executor]\nplacement = "remote"\n')
            (root / "approvals").mkdir()
            (root / "approvals/policy.json").touch()
            with self.assertRaises(FileNotFoundError):
                qualify_api.deployment(root)
            (root / "approvals/policy.sig").touch()
            self.assertEqual(set(qualify_api.deployment(root)), initial | set(qualify_api.GRANT))

    def test_remote_api_rejects_same_boot_or_engine_socket_before_staging(self):
        with patch.object(qualify_api, "BOOT") as boot:
            boot.read_text.return_value = "controller\n"
            for runner, socket in (("controller", False), ("other", True)):
                with self.subTest(runner=runner), patch("os.path.lexists", return_value=socket), \
                        self.assertRaisesRegex(RuntimeError, "another boot"):
                    qualify_api.serve({"boot": runner})

    def test_remote_api_requires_matching_binary_and_fresh_storage(self):
        with tempfile.TemporaryDirectory() as scratch, patch("os.path.lexists", return_value=False):
            binary = Path(scratch, "server")
            binary.write_bytes(b"server")
            request = dict(binary=binary, boot="other", digest="different", root=scratch, initial=True)
            with patch.object(qualify_api, "BOOT") as boot:
                boot.read_text.return_value = "controller"
                with self.assertRaisesRegex(RuntimeError, "binary mismatch"):
                    qualify_api.serve(request)
                request["digest"] = hashlib.sha256(b"server").hexdigest()
                with self.assertRaises(FileExistsError):
                    qualify_api.serve(request)
            self.assertFalse(Path(scratch, "cells").exists())

    def test_new_peer_keeps_ingress_and_enrollment(self):
        config = ('listen = "127.0.0.1:12001"\nmanagement_listen = "127.0.0.1:1200"\n'
                  '[cells]\npeer_advertise = "https://127.0.0.1:1200"\n'
                  '[cells.actions_executor]\nissuer = "127.0.0.1:1200"\n')
        updated = peer_config(config, 1200, 3400)
        self.assertEqual(updated, config.replace(':1200"', ':3400"', 2))
        for port in (1200, 12001):
            with self.assertRaises(AssertionError):
                peer_config(config, port, 1200)

    def test_power_cut_and_recovery_agree_on_the_number_of_slots(self):
        for mode in (["--host-loss"], ["--resume-host", "tmpabc"], ["--replace-host", "tmpabc", "--new-peer"]):
            with self.subTest(mode=mode):
                self.assertTrue(options(self.base + mode + ["--parallel"]).parallel)
        self.assertEqual(interrupted_children(["b", "a"], True), {"a", "b"})
        self.assertEqual(interrupted_children(["a"], False), {"a"})
        for children, parallel in (([], False), (["a"], True), (["a", "b"], False), (["a", "a"], True)):
            with self.subTest(children=children), self.assertRaisesRegex(ValueError, "interrupted"):
                interrupted_children(children, parallel)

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
