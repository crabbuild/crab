"""Count completed origin calls once and attribute batch participation by writer level."""

from contextlib import nullcontext
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import qualify_forgemark
from benchmark_forgemark import (
    accepted_groups, backend, benchmark, failure_counts, git_http_metrics, hosted, push_costs, push_stock_branches, read_level,
    offline_branch_history, receive_slices, server_events, stock_sessions, storage_delay, successful_level,
    continuous_pushes, verify_branch_progress, verify_commits,
)
from benchmark_hosted_git import Traffic
from hosted_git import port
from qualify_forgemark import CONTROLS, evaluate, evaluate_sweep


class PushCostsTest(unittest.TestCase):
    def test_a_delay_trial_cannot_bypass_its_proxy(self):
        upstream = "http://127.0.0.1:1"
        env = {"AWS_ENDPOINT_URL_S3": upstream}
        with self.assertRaisesRegex(RuntimeError, "missed traffic"):
            with storage_delay(env, 0):
                self.assertNotEqual(env["AWS_ENDPOINT_URL_S3"], upstream)
        self.assertEqual(env["AWS_ENDPOINT_URL_S3"], upstream)

    def test_bucket_durability_reaches_a_three_node_fixture(self):
        args = SimpleNamespace(strategy="branch", append_requests=None, trace_replication=False,
                               nodes=3, node_workers=2, cellar_disk_gib=20, durability="bucket", storage_delay_ms=None,
                               direct_storage=False)
        with (
            patch("benchmark_forgemark.counted_storage", return_value=nullcontext(Traffic())),
            patch("benchmark_forgemark.hosted_round_trip") as run,
        ):
            hosted(None, {}, None, scenario=None, run_client=None, args=args)
        self.assertEqual((run.call_args.kwargs["nodes"], run.call_args.kwargs["durability"]), (3, "bucket"))

    def test_direct_storage_skips_only_the_storage_proxy(self):
        args = SimpleNamespace(strategy="branch", append_requests=None, trace_replication=False,
                               nodes=3, node_workers=2, cellar_disk_gib=20, durability="bucket",
                               storage_delay_ms=None, direct_storage=True)
        with (
            patch("benchmark_forgemark.counted_storage") as storage,
            patch("benchmark_forgemark.hosted_round_trip") as run,
        ):
            hosted(None, {}, None, scenario=None, run_client=None, args=args)
        storage.assert_not_called()
        self.assertTrue(callable(run.call_args.kwargs["observe"]))

    def test_push_intervals_keep_idle_time_and_exclude_warmup_and_partial_windows(self):
        requests = [("git-receive-pack", 3, end, 200) for end in (4.99, 5, 14.99, 25, 35)]
        requests.extend([("refs", 1, 15, 200), ("git-receive-pack", 100, 19, 503)])
        self.assertEqual(receive_slices(requests, 5, 32),
                         [[0, 2, 3, 3, 3], [10, 0], [20, 1, 3, 3, 3]])

    def test_stock_bursts_keep_the_tips_of_earlier_writers(self):
        heads = {b"refs/heads/main": b"seed"}

        def git(*args):
            if args[2] == "rev-parse":
                return b"seed"
            if args[2] == "commit-tree":
                return args[-1].split("/")[-1].encode()
            if args[2] == "push":
                for update in args[4:]:
                    oid, ref = update.encode().split(b":")
                    heads[ref] = oid
            else:
                self.assertEqual(args[2], "ls-remote")
                return b"\n".join(oid + b"\t" + ref for ref, oid in heads.items())

        verified = push_stock_branches(git, "test", [2, 2], set(), refs_per_push=257)
        self.assertEqual(len(set(verified)), 1 + 4 * 257)

    def test_failed_burst_retains_each_successful_push_for_offline_recovery(self):
        def git(*args):
            if args[2] == "rev-parse":
                return b"seed"
            if args[2] == "commit-tree":
                return args[-1].split("/")[-1].encode()
            if args[2] == "push" and args[-1].startswith("topic-1-0:"):
                raise RuntimeError("rejected")

        commits = set()
        with self.assertRaisesRegex(RuntimeError, "1/2 concurrent pushes failed"):
            push_stock_branches(git, "test", [2], commits)
        self.assertEqual(commits, {b"seed", b"topic-1-1"})

    def test_git_failures_distinguish_advertisement_and_receive_without_logging_paths(self):
        traffic = Traffic()
        events = [(503, "info/refs?service=git-receive-pack"), (503, "git-receive-pack"),
                  (401, "info/refs"), (500, "other")]
        traffic.observe([json.dumps(dict(request=dict(uri=f"/private/{path}"), status=status,
                                         duration=0.02, ts=1)) for status, path in events])
        traffic.thread.join()
        self.assertEqual(traffic.git_server_errors, {"refs 503": 1, "git-receive-pack 503": 1})

    def test_failed_runs_keep_only_known_diagnostics(self):
        lines = [b"repository=private Git receive failed error=secret",
                 b'event="cell_overload_refused" scope=private',
                 b"Repository owner could not be confirmed repository=private",
                 b"unrelated error=secret"]
        self.assertEqual(failure_counts(lines),
                         {"Git receive failed": 1, "Repository owner could not be confirmed": 1,
                          "cell_overload_refused": 1})
        self.assertEqual(server_events(lines)["cell_saturation_events"], 1)

    def test_failed_startup_distinguishes_transport_and_storage_contract_errors(self):
        lines = [b"the conditional-write probe could not update its object in private",
                 b"private connection closed before message completed",
                 b"fleet storage contract is violated: private"]
        self.assertEqual(failure_counts(lines), {
            "the conditional-write probe could not": 1,
            "connection closed before message completed": 1,
            "fleet storage contract is violated": 1,
        })

    def test_self_fences_preserve_the_lease_cause_without_node_details(self):
        for cause in ("node_lease_watchdog_fence", "node_lease_record_missing_fence",
                      "node_lease_record_mismatch_fence"):
            with self.subTest(cause=cause):
                line = f'event="{cause}" node=private SELF-FENCE: halting'.encode()
                self.assertEqual(failure_counts([line]), {"SELF-FENCE": 1, cause: 1})

    def test_replication_rounds_report_milliseconds_without_peer_names(self):
        events = server_events([
            b'event="log_ship_round" capture_ms=5 fsync_us=1200 file_write_us=2700 ship_ms=9',
            b'event="log_append_serve" leader=private state_fsync_us=3750',
            b'event="log_append_rtt" member=private rtt_ms=7',
        ])
        self.assertEqual(events["phase_ms"], {
            "capture": [5] * 3, "capture_fsync": [1.2] * 3, "capture_write": [2.7] * 3, "ship": [9] * 3,
            "follower_fsync": [3.75] * 3, "follower_rtt": [7] * 3,
        })

    def test_checkpoint_capture_is_separate_from_cell_capture_and_rebase(self):
        events = server_events([
            b'Git checkpoint phase completed phase="capture" elapsed_ms=190',
            b"Git push log moved to the origin's current runs kept_bytes=120 elapsed_ms=300",
        ])
        self.assertEqual(events["phase_max_ms"], {"checkpoint_capture": 190, "rebase": 300})

    def test_a_successful_mirror_does_not_hide_a_fenced_replica(self):
        def round_trip(*args, server_stderr, **kwargs):
            server_stderr.write(b'event="node_lease_watchdog_fence" SELF-FENCE: halting\n')

        args = SimpleNamespace(strategy="clone", append_requests=None, trace_replication=False,
                               nodes=3, node_workers=None, cellar_disk_gib=32, durability="bucket", storage_delay_ms=None,
                               direct_storage=False)
        with (
            patch("benchmark_forgemark.counted_storage", return_value=nullcontext(Traffic())),
            patch("benchmark_forgemark.hosted_round_trip", round_trip),
            self.assertRaisesRegex(RuntimeError, "self-fenced"),
        ):
            hosted(None, {}, None, scenario=None, run_client=None, args=args)

    def test_session_clone_failure_fails_an_otherwise_successful_level(self):
        level = dict(ok=8, pushes=8, cancelled=0)
        self.assertTrue(successful_level(level))
        self.assertFalse(successful_level(dict(level, clone_errors=1)))

    def test_skipped_queue_members_are_not_committed_appends(self):
        events = server_events([
            b"Git push grants expired in queue count=3",
            b"Git push grants expired in queue count=2",
            b"Git push log append committed count=5",
        ])
        self.assertEqual((events["queue_expirations"], events["skipped_append_pushes"]), (2, 5))
        self.assertEqual(events["log_appends"], {5: 1})

    def test_log_appends_are_distinct_from_direct_groups_and_storage_batches(self):
        events = server_events([
            b"Git push log append committed count=1",
            b"Git push log append committed count=3",
            b"Git push log append committed count=3",
            b"Git publication group decision count=2 accepted=true",
            b"accepted Git pushes reached the origin entries=7 elapsed_ms=4",
        ])
        self.assertEqual(events["log_appends"], {1: 1, 3: 2})

    def test_group_command_times_are_sampled_once_per_append(self):
        events = server_events([
            b"Git push log append committed count=2 queue_ms=7.5 command_ms=55",
            b'Git receive phase completed phase="append" sequence=1 elapsed_ms=64',
            b'Git receive phase completed phase="append" sequence=2 elapsed_ms=56',
        ])
        self.assertEqual(events["phase_ms"], {
            "append_queue": [7.5] * 3, "append_command": [55] * 3, "append": [56, 64, 64],
        })
        self.assertEqual(events["phase_max_ms"], {"append_queue": 7.5, "append_command": 55, "append": 64})

    def test_waiting_for_installation_counts_uncertain_outcomes_separately(self):
        events = server_events([
            b'Git receive phase completed phase="append" sequence=1 elapsed_ms=10',
            b'Git receive phase completed phase="durability_wait" confirmed=true elapsed_ms=3 sequence=1',
            b'Git receive phase completed phase="durability_wait" confirmed=false elapsed_ms=30000 sequence=2',
        ])
        self.assertEqual(events["publication_waits"], {"confirmed": 1, "uncertain": 1})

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


class ContinuousPushTest(unittest.TestCase):
    def test_a_failed_writer_keeps_prior_acknowledgments_for_recovery(self):
        def git(*cmd):
            return b"seed"

        class Client:
            def push(self, parent):
                if parent == b"seed":
                    return b"first", time.monotonic()
                raise RuntimeError("second push failed")

            def close(self):
                pass

        tips, commits, metrics, error = continuous_pushes(git, "unused", 1, 0, 10, stream=lambda ref: Client())
        self.assertRegex(str(error), "second push failed")
        self.assertIn(b"first\trefs/heads/writer-0", tips)
        self.assertEqual(commits, {b"seed", b"first"})
        self.assertEqual(metrics["acknowledged"], 1)

    def test_a_matching_tip_cannot_hide_a_missing_intermediate_commit(self):
        with self.assertRaisesRegex(AssertionError, "lost 1"):
            verify_commits(lambda *cmd: b"seed\ntip\n", {b"seed", b"middle", b"tip"})

    def test_a_rejected_push_is_not_an_acknowledgment_even_with_http_200(self):
        from git_push_stream import PushStream

        with patch("git_push_stream.HTTPSConnection") as connection:
            response = connection.return_value.getresponse.return_value
            response.status = 200
            response.read.side_effect = [b"report-status", b"000eunpack ok\n0018ng refs/heads/a bad\n0000"]
            client = PushStream("https://localhost/repo", b"fixture", None, "refs/heads/a")
            with self.assertRaisesRegex(RuntimeError, "successful report"):
                client.push(b"0" * 40)


class BranchProgressTest(unittest.TestCase):
    def setUp(self):
        self.subjects = {"refs/heads/load2/fm1-c2-a0": "agent 0 commit 128",
                         "refs/heads/load2/fm1-c2-a1": "agent 1 commit 1"}

    def test_commit_numbers_span_orphan_resets_and_warmup(self):
        verify_branch_progress(self.subjects, [(2, "fm1", 100, 131)])

    def test_standalone_history_counts_only_reachable_generations(self):
        def git(*args):
            if args[-1].endswith("-a0"):
                return b"agent 0 commit 128\n"
            return b"agent 1 commit 0\nagent 1 commit 1\n"

        tips = [f"oid\t{ref}".encode() for ref in self.subjects]
        self.assertEqual(offline_branch_history(git, tips),
                         dict(offline_writer_commits=3, superseded_writer_commits=128))

    def test_standalone_history_rejects_a_gap_even_with_the_right_tip(self):
        def git(*args):
            return b"agent 1 commit 1\n"

        with self.assertRaisesRegex(AssertionError, "Incomplete standalone history"):
            offline_branch_history(git, [b"oid\trefs/heads/load2/fm1-c2-a1"])

    def test_one_missing_tip_update_can_hide_behind_warmup(self):
        self.subjects["refs/heads/load2/fm1-c2-a0"] = "agent 0 commit 127"
        with self.assertRaisesRegex(AssertionError, "130 attempts"):
            verify_branch_progress(self.subjects, [(2, "fm1", 100, 131)])

    def test_matching_proxy_count_must_cover_timed_pushes(self):
        with self.assertRaisesRegex(AssertionError, "132 timed successes"):
            verify_branch_progress(self.subjects, [(2, "fm1", 132, 131)])

    def test_correct_count_with_wrong_ref_or_agent_fails(self):
        with self.assertRaisesRegex(AssertionError, "writer tip"):
            verify_branch_progress(self.subjects, [(2, "fm2", 100, 131)])
        self.subjects["refs/heads/load2/fm1-c2-a1"] = "agent 0 commit 1"
        with self.assertRaisesRegex(AssertionError, "writer tip"):
            verify_branch_progress(self.subjects, [(2, "fm1", 100, 131)])


class GitControlTest(unittest.TestCase):
    def test_lost_advertisement_requests_offline_proof_and_still_fails(self):
        home = Path(self.enterContext(tempfile.TemporaryDirectory()))
        args = SimpleNamespace(strategy="branch", seed_files=0, seed_bytes=0, writers=[1], seconds=1,
                               warmup=1, nodes=1, verify_offline=True)
        traffic = Traffic()
        attempts = []

        def run(cmd, **kwargs):
            if cmd[0] == "forgemark":
                traffic.git_ms.extend([("git-receive-pack", 5, 1, 200)] * 2)
                level = dict(ok=1, pushes=1, cancelled=0, strategy="branch")
                Path(cmd[-1]).write_text(json.dumps(dict(run_id="fm1", levels=[level])))
            if "ls-remote" in cmd:
                return subprocess.CompletedProcess(cmd, 128, b"", b"HTTP 502")
            return subprocess.CompletedProcess(cmd, 0, b"seed\n", b"")

        def restart(expected, **proof):
            attempts.append((expected, proof))

        with patch("benchmark_forgemark.subprocess.run", run), patch("benchmark_forgemark.time.sleep"):
            with self.assertRaisesRegex(RuntimeError, "ls-remote exited 128"):
                benchmark(args, "crab", home, {}, "https://example.test/project", traffic=traffic, restart=restart)
        self.assertEqual(attempts, [(None, dict(levels=[(1, "fm1", 1, 2)], seed=b"seed"))])

    def test_retries_and_auth_challenges_do_not_lower_successful_rpc_latency(self):
        requests = [("refs", 1, 0, 401), ("refs", 5, 1, 200), ("git-receive-pack", 2, 2, 503),
                    ("git-receive-pack", 8, 3, 200), ("git-upload-pack", 9, 4, 200)]
        self.assertEqual(git_http_metrics(requests, {"clone_ok": 1}),
                         dict(receive_pack_http_200=1, upload_pack_http_200=1, http_errors={"401": 1, "503": 1},
                              git_ms={"refs": [5, 5, 5], "git-receive-pack": [8, 8, 8], "git-upload-pack": [9, 9, 9]}))

    def test_missing_clone_rpc_fails_even_when_the_client_reports_success(self):
        with self.assertRaisesRegex(RuntimeError, "Missing clone responses"):
            git_http_metrics([("git-upload-pack", 1, 0, 401)], {"clone_ok": 1})

    def test_cgi_accepts_a_seed_larger_than_the_default_git_post_buffer(self):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            env = dict(HOME=directory, PATH=os.environ["PATH"], GIT_CONFIG_NOSYSTEM="1",
                       GIT_AUTHOR_NAME="Test", GIT_AUTHOR_EMAIL="test@example.test",
                       GIT_COMMITTER_NAME="Test", GIT_COMMITTER_EMAIL="test@example.test")

            def run(*args):
                subprocess.run(args, cwd=home, env=env, capture_output=True, check=True, timeout=30)

            address = port()
            args = SimpleNamespace(strategy="stock", seed_files=256, seed_bytes=4096, writers=[1], refs_per_push=1)
            with backend("git", home, env, address, run):
                benchmark(args, "git", home, env, f"http://127.0.0.1:{address}/alice/perf.git")


class ReadLevelTest(unittest.TestCase):
    def setUp(self):
        directory = self.enterContext(tempfile.TemporaryDirectory())
        home = Path(directory)
        env = dict(HOME=directory, PATH=os.environ["PATH"], GIT_CONFIG_NOSYSTEM="1",
                   GIT_AUTHOR_NAME="Test", GIT_AUTHOR_EMAIL="test@example.test",
                   GIT_COMMITTER_NAME="Test", GIT_COMMITTER_EMAIL="test@example.test")

        def git(*args):
            return subprocess.run(["git", *args], cwd=home, env=env, capture_output=True,
                                  check=True, timeout=30).stdout

        git("init", "--bare", "-b", "main", "origin")
        git("init", "-b", "main", "seed")
        git("-C", "seed", "commit", "--allow-empty", "-m", "seed")
        url = (home / "origin").as_uri()
        git("-C", "seed", "push", url, "main")
        self.git, self.home, self.url = git, home, url

    def test_each_reader_observes_each_change_after_warmup(self):
        for readers, strategy in enumerate(("fetch", "pull"), 2):
            with self.subTest(strategy=strategy):
                row = read_level(self.git, self.home, self.url, strategy, readers, 2)
                self.assertEqual((row["reads"], row["ok"]), (2 * readers, 2 * readers))
        self.assertEqual(self.git("-C", "seed", "rev-list", "--count", "HEAD").strip(), b"7")

    def test_public_readers_disable_helpers_without_changing_the_writer(self):
        for readers, strategy in enumerate(("fetch", "pull"), 1):
            with self.subTest(strategy=strategy):
                calls = []

                def git(*args):
                    calls.append(args)
                    return self.git(*args)

                result = read_level(git, self.home, self.url, strategy, readers, 1, anonymous=True)
                self.assertTrue(result["anonymous"])
                for args in calls:
                    if "push" in args:
                        self.assertNotIn("credential.helper=", args)
                    elif "clone" in args or strategy in args:
                        self.assertIn("credential.helper=", args)

    def test_upload_pack_timings_exclude_warmup_writes_and_rejected_requests(self):
        traffic = Traffic()
        samples = iter([900, 2, 5])

        def git(*args):
            result = self.git(*args)
            if args[2:3] == ("fetch",):
                end = time.time()
                traffic.git_ms.extend([("refs", 700, end, 200), ("git-receive-pack", 800, end, 200),
                                       ("git-upload-pack", 600, end, 401),
                                       ("git-upload-pack", next(samples), end, 200)])
            return result

        row = read_level(git, self.home, self.url, "fetch", 1, 2, traffic)
        self.assertEqual((row["upload_pack_http_200"], row["upload_pack_ms"]), (2, [2, 5, 5]))

    def test_sessions_delete_only_after_verifying_every_push(self):
        stock_sessions(self.git, self.home, self.url, 2)
        for index in range(2):
            peer = f"session-2-{1-index}"
            head = self.git("-C", f"session-2-{index}", "rev-parse", "HEAD")
            self.assertEqual(self.git("-C", peer, "rev-parse", "FETCH_HEAD"), head)

    def test_single_session_fetches_into_a_separate_repository(self):
        stock_sessions(self.git, self.home, self.url, 1)
        self.assertEqual(self.git("-C", "seed", "rev-parse", "FETCH_HEAD"),
                         self.git("-C", "session-1-0", "rev-parse", "HEAD"))

    def test_session_rejects_incorrect_bytes_before_cleanup(self):
        def corrupt(*args):
            return b"wrong" if args[-1] == "FETCH_HEAD:delta" else self.git(*args)

        with self.assertRaisesRegex(AssertionError, "acknowledged push"):
            stock_sessions(corrupt, self.home, self.url, 2)
        tips = self.git("-C", "seed", "ls-remote", "--heads", self.url)
        self.assertEqual(len(tips.splitlines()), 3)


class QualificationTest(unittest.TestCase):
    def test_sustained_pushes_start_with_four_writers_in_both_orders(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "crab-server").write_bytes(b"test")
            report = root / "report.json"
            argv = ["qualify", "--bin", directory, "--out", str(report), "--strategy", "sustained"]
            stock = dict(status=0, results=[dict(verified_branches=6)])
            order = [*CONTROLS, "crab"]
            targets = order + list(reversed(order))
            failed = [dict(target=t, writers=[4], status=1, results=[]) for t in targets]
            with (
                patch("sys.argv", argv), patch("platform.system", return_value="Darwin"),
                patch("qualify_forgemark.measure", side_effect=[stock, *failed]) as run,
            ):
                self.assertEqual(qualify_forgemark.main(), 1)
            self.assertEqual(run.call_args_list[0].args[2:4], ([1, 4], None))
            self.assertEqual([(c.args[1:4], c.kwargs["strategy"]) for c in run.call_args_list[1:]],
                             [((t, [4], 90), "branch") for t in targets])

    def test_clean_mirror_cannot_hide_unverified_session_pushes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "crab-server").write_bytes(b"test")
            report = root / "report.json"
            argv = ["qualify", "--bin", directory, "--out", str(report), "--strategy", "session"]
            stock = dict(status=0, results=[dict(verified_branches=406)])
            session = dict(status=0, results=[dict(clients=n, verified_pushes=5 * n, deleted=n)
                                              for n in (64, 1, 4, 16)] + [dict(verified_branches=1)])
            incomplete = dict(status=0, results=session["results"][1:])
            with patch("sys.argv", argv), patch("platform.system", return_value="Linux"), \
                    patch("qualify_forgemark.measure", side_effect=[stock, incomplete] + [session] * 4) as run:
                self.assertEqual(qualify_forgemark.main(), 1)
            result = json.loads(report.read_text())
            self.assertEqual([call.args[2] for call in run.call_args_list[1:]], [[64, 1, 4, 16]] * 5)
            self.assertEqual(result["failures"], ["git failed session verification"])
            self.assertEqual(result["comparison"], [])

    def test_stock_check_and_both_orders_use_the_reported_node_settings(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "crab-server").write_bytes(b"test")
            report = root / "report.json"
            argv = ["qualify", "--bin", directory, "--out", str(report),
                    "--node-workers", "2", "--cellar-disk-gib", "20"]
            stock = SimpleNamespace(returncode=0, stdout='{"target":"crab","verified_branches":6}')
            failed = SimpleNamespace(returncode=1, stdout="")
            order = [*CONTROLS, "crab"]
            with (
                patch("sys.argv", argv), patch("platform.system", return_value="Darwin"),
                patch("platform.platform", return_value="Mac"), patch("builtins.print"),
                patch("subprocess.run", side_effect=[stock] + [failed] * (2 * len(order))) as run,
            ):
                self.assertEqual(qualify_forgemark.main(), 1)
            result = json.loads(report.read_text())
            self.assertEqual((result["node_workers"], result["cellar_disk_gib"]), (2, 20))
            commands = [call.args[0] for call in run.call_args_list]
            self.assertEqual([cmd[cmd.index("--targets") + 1] for cmd in commands],
                             ["crab", *order, *reversed(order)])
            for cmd in commands:
                for flag, value in (("--nodes", "3"), ("--node-workers", "2"), ("--cellar-disk-gib", "20")):
                    self.assertEqual(cmd[cmd.index(flag) + 1], value)

    def test_linux_does_not_time_a_build_that_loses_tips_or_returns_503(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "crab-server").write_bytes(b"test")
            report = root / "report.json"
            argv = ["qualify", "--bin", directory, "--out", str(report)]
            for status, branches in [(0, 405), (1, 406)]:
                check = dict(status=status, results=[dict(verified_branches=branches)])
                with patch("sys.argv", argv), patch("platform.system", return_value="Linux"), \
                        patch("qualify_forgemark.measure", return_value=check) as run:
                    self.assertEqual(qualify_forgemark.main(), 1)
                run.assert_called_once_with(root, "crab", [1, 4, 16] + [64] * 6, None, 0,
                                            node_workers=None, cellar_disk_gib=32)
                result = json.loads(report.read_text())
                self.assertFalse(result["passed"])
                self.assertEqual(result["comparison"], [])

    def setUp(self):
        self.runs = []
        for target in (*CONTROLS, "crab"):
            metrics = dict(concurrency=1, ok=10, pushes=10, cancelled=0,
                           ops_per_sec=10, p50_ms=10, p95_ms=20, p99_ms=30)
            self.runs.append(dict(target=target, writers=[1], status=0,
                                  results=[metrics, dict(verified_branches=2)]))
        self.crab = self.runs[-1]["results"][0]
        self.crab.update(ops_per_sec=11, p50_ms=9, p95_ms=19, p99_ms=29)

    def test_each_latency_and_throughput_must_win_against_every_control(self):
        self.assertEqual(evaluate(self.runs, [1], stress=False), [])
        for run in self.runs[:-1]:
            control = run["results"][0]
            for key in ("ops_per_sec", "p50_ms", "p95_ms", "p99_ms"):
                with self.subTest(target=run["target"], key=key):
                    old = control[key]
                    control[key] = self.crab[key]
                    self.assertEqual(evaluate(self.runs, [1], stress=False), [f'1 writer(s) vs {run["target"]} missed {key}'])
                    control[key] = old

    def test_incomplete_or_duplicate_comparisons_cannot_pass(self):
        for runs in ([], self.runs[1:], self.runs[:-1], self.runs + self.runs):
            self.assertTrue(evaluate(runs, [1], stress=False))
        self.assertTrue(evaluate(self.runs, [1, 4], stress=False))
        self.assertTrue(evaluate(self.runs, [1], stress=True))

    def test_nonfinite_latency_cannot_win(self):
        self.crab["p95_ms"] = float("nan")
        self.assertTrue(evaluate(self.runs, [1], stress=False))

    def test_short_window_cannot_win_a_sustained_comparison(self):
        for run in self.runs:
            run["seconds"] = 90
            run["results"][0]["window_sec"] = 90
        self.assertEqual(evaluate(self.runs, [1], stress=False), [])
        self.crab["window_sec"] = 30
        self.assertTrue(evaluate(self.runs, [1], stress=False))

    def test_read_runs_require_all_bursts_and_a_single_verified_branch(self):
        for run in self.runs:
            row, mirror = run["results"]
            row.update(strategy="fetch", reads=100, ok=100)
            mirror["verified_branches"] = 1
        self.assertEqual(evaluate(self.runs, [1], stress=False, strategy="fetch"), [])
        self.assertTrue(evaluate(self.runs, [1], stress=False, strategy="pull"))
        self.crab.update(ok=99, reads=99)
        self.assertTrue(evaluate(self.runs, [1], stress=False, strategy="fetch"))

    def test_fast_session_pushes_cannot_hide_slow_or_missing_clones(self):
        for run in self.runs:
            row, mirror = run["results"]
            mirror["verified_branches"] = 1
            row.update(strategy="session", clones=2, clone_ok=2, clones_per_sec=row["ops_per_sec"] / 5,
                       clone_p50_ms=row["p50_ms"], clone_p95_ms=row["p95_ms"], clone_p99_ms=row["p99_ms"])
        self.assertEqual(evaluate(self.runs, [1], stress=False, strategy="session"), [])
        for key, value in (("clone_ok", 1), ("clone_p99_ms", 30), ("clones_per_sec", 2)):
            with self.subTest(key=key), patch.dict(self.crab, {key: value}):
                self.assertTrue(evaluate(self.runs, [1], stress=False, strategy="session"))

    def test_failed_push_cannot_win_on_rate(self):
        self.crab["pushes"] += 1
        self.assertTrue(evaluate(self.runs, [1], stress=False))

    def test_failure_after_timing_invalidates_the_run(self):
        self.runs[0]["status"] = 1
        self.assertTrue(evaluate(self.runs, [1], stress=False))

    def test_missing_mirror_or_level_cannot_pass(self):
        for index in (0, 1):
            with self.subTest(index=index):
                rows = self.runs[-1]["results"]
                removed = rows.pop(index)
                self.assertTrue(evaluate(self.runs, [1], stress=False))
                rows.insert(index, removed)


class AppendSweepTest(unittest.TestCase):
    def setUp(self):
        self.runs = []
        for number, limits in enumerate(((1, 2, 4, 8), (8, 4, 2, 1), (1, 2, 4, 8)), start=1):
            for limit in limits:
                writers = [1, 4, 16, 64]
                results = [dict(concurrency=n, ok=10, pushes=10, cancelled=0,
                                ops_per_sec=20 - limit, p50_ms=limit, p95_ms=2 * limit, p99_ms=3 * limit)
                           for n in writers]
                results.append(dict(verified_branches=86))
                self.runs.append(dict(round=number, target="crab", writers=writers,
                                      append_requests=limit, results=results, status=0))

    def test_one_tail_regression_in_reverse_order_disqualifies_a_limit(self):
        self.assertEqual(evaluate_sweep(self.runs)[0], [1, 2])
        self.runs[6]["results"][3]["p99_ms"] = 13
        self.assertEqual(evaluate_sweep(self.runs)[0], [1])

    def test_missing_round_wrong_order_or_failed_mirror_invalidates_sweep(self):
        self.assertEqual(evaluate_sweep(self.runs[:-4])[0], [])
        self.assertEqual(evaluate_sweep(self.runs[::-1])[0], [])
        self.runs[-1]["results"].pop()
        self.assertEqual(evaluate_sweep(self.runs)[0], [])
