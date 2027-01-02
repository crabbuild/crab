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
    accepted_groups, assembly_phases, assembly_trace, backend, benchmark, failure_counts, fetch_trace, git_http_metrics, hosted, push_costs, push_stock_branches, read_level,
    receive_slices, server_events, stock_sessions, storage_delay, successful_level, verify_branch_progress,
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
        args = SimpleNamespace(strategy="branch", append_requests=None, trace_replication=False, trace_fetch=False,
                               nodes=3, node_workers=2, cellar_disk_gib=20, durability="bucket", storage_delay_ms=None)
        with (
            patch("benchmark_forgemark.counted_storage", return_value=nullcontext(Traffic())),
            patch("benchmark_forgemark.hosted_round_trip") as run,
        ):
            hosted(None, {}, None, scenario=None, run_client=None, args=args)
        self.assertEqual((run.call_args.kwargs["nodes"], run.call_args.kwargs["durability"]), (3, "bucket"))

    def test_assembly_trace_separates_reuse_transfer_and_verification(self):
        summary = assembly_phases([
            b"Git registration wait registration_wait_us=17500",
            b"Git response staging stage_create_us=20 peer_read_us=2700 stage_write_us=900",
            b"Git worker adopted claim worker_proof_us=10 reused=false adopt_us=28000",
            b"Git worker adopted claim worker_proof_us=24 reused=true adopt_us=1",
            b"Git response verified transfer_us=4000 verify_us=10500 private_us=19",
            b"unrelated request transfer_us=100",
        ])
        self.assertEqual(summary, {
            "registration_wait": dict(count=1, ms=[17.5] * 3),
            "stage_create": dict(count=1, ms=[0.02] * 3),
            "peer_read": dict(count=1, ms=[2.7] * 3),
            "stage_write": dict(count=1, ms=[0.9] * 3),
            "worker_proof": dict(count=2, ms=[0.01, 0.024, 0.024]),
            "adopt": dict(count=1, ms=[28.0] * 3),
            "reuse": dict(count=1, ms=[0.001] * 3),
            "transfer": dict(count=1, ms=[4.0] * 3),
            "verify": dict(count=1, ms=[10.5] * 3),
        })
        with self.assertRaisesRegex(ValueError, "verify"):
            assembly_phases([b"Git response verified transfer_us=1"])

    def test_remote_assembly_requires_verified_generation_for_each_producer(self):
        phases = [b'Git fetch phase completed route="local" phase="write" elapsed_us=40']
        producer = [
            b'Git pack producer route="forwarded" pack_class="candidate"',
            b'Git selection preflight forwarded=true outcome="encoded" elapsed_us=3',
            b'Git pack generated forwarded=true objects=3 bytes=120 selection_bytes=100',
        ]
        events = [b'Git assembly event outcome="' + stage + b'" repo="private"'
                  for stage in (b"offered", b"accepted", b"completed_remote")]
        routes = fetch_trace(phases + producer)
        report = assembly_trace(events, routes, required=True)
        self.assertEqual(report, dict(offered=1, accepted=1, completed_remote=1))
        self.assertNotIn("private", json.dumps(report))
        self.assertEqual(assembly_trace([], routes, required=False), {})
        for name, attempts, observed in [
            ("cached", [], []), ("no dispatch", producer, []),
            ("missing confirmation", producer, events[::2]),
            ("incomplete", producer, events[:2]),
            ("missing generated pack", producer[:-1], events),
            ("duplicate", producer, events * 2),
            ("partial delegation", producer * 2, events),
            ("cancelled", producer, events + [b'Git assembly event outcome="worker_cancelled"']),
            ("refused", producer, events + [b'Git assembly event outcome="refused"']),
            ("rebuilt", producer, events[:1] + [b'Git assembly event outcome="rebuilt_local"']),
        ]:
            with self.subTest(name=name), self.assertRaises(RuntimeError):
                assembly_trace(observed, fetch_trace(phases + attempts), required=True)
        with self.assertRaises(ValueError):
            assembly_trace([b'Git assembly event outcome="private"'], routes, required=False)

    def test_fetch_trace_counts_only_producers_and_omits_private_fields(self):
        result = fetch_trace([
            b'Git pack producer route="local" pack_class="native" repo="private"',
            b'Git pack producer route="local" pack_class="candidate"',
            b'Git pack generated forwarded=false objects=3 bytes=1024',
            b'Git relay reply reused=false bytes=1072',
            b'Git relay reply reused=true bytes=1072',
            b'Git fetch phase completed route="local" phase="generate" elapsed_us=5100',
            b'Git fetch phase completed route="local" phase="generate" elapsed_us=1600',
            b'Git fetch phase completed route="forwarded" phase="shared_wait" elapsed_us=630',
        ])
        self.assertEqual(result["local"]["candidate_fraction"], 0.5)
        self.assertEqual(result["local"]["generated"], dict(packs=1, objects=3, pack_bytes=1024))
        self.assertEqual(result["forwarded"]["small_replies"],
                         dict(staged_bytes=1072, staged_replies=1, reused_bytes=1072, reused_replies=1))
        self.assertEqual(result["local"]["phases"]["generate"], dict(count=2, ms=[1.6, 5.1, 5.1]))
        self.assertEqual(result["forwarded"]["producers"], 0)
        self.assertIsNone(result["forwarded"]["candidate_fraction"])
        self.assertNotIn("private", json.dumps(result))

    def test_selection_cost_pairs_only_completed_packs_with_a_measured_plan(self):
        result = fetch_trace([
            b'Git fetch phase completed route="local" phase="open" elapsed_us=5',
            b'Git selection preflight forwarded=false outcome="capture" elapsed_us=1',
            b'Git selection preflight forwarded=true outcome="encoded" elapsed_us=50',
            b'Git selection preflight forwarded=true outcome="encoded" elapsed_us=80',
            b'Git pack generated forwarded=true objects=1 bytes=500',
            b'Git pack generated forwarded=true objects=2 bytes=1200 selection_bytes=84',
        ])
        self.assertEqual(result["local"]["preflight"], {"capture": 1})
        self.assertNotIn("selection_cost", result["local"])
        self.assertEqual(result["forwarded"]["preflight"], {"encoded": 2})
        self.assertEqual(result["forwarded"]["phases"]["preflight"]["count"], 2)
        self.assertEqual(result["forwarded"]["selection_cost"],
                         dict(packs=1, selection_bytes=84, pack_bytes=1200))

    def test_invalid_selection_traces_do_not_count_as_measurements(self):
        for event in [
            b'Git selection preflight forwarded=false outcome="private" elapsed_us=1',
            b'Git pack generated forwarded=false objects=2 bytes=99 selection_bytes=524289',
        ]:
            with self.assertRaises(ValueError):
                fetch_trace([event])
        with self.assertRaises(RuntimeError):
            fetch_trace([b'Git selection preflight forwarded=false outcome="encoded" elapsed_us=1'])

    def test_relay_waits_are_distinct_from_owner_confirmations(self):
        report = fetch_trace([
            b'Git relay wait outcome="found" elapsed_us=125',
            b'Git relay wait outcome="timeout" elapsed_us=10000',
            b'Git relay wait outcome="miss" elapsed_us=250',
            b'Git fetch phase completed route="forwarded" phase="open" elapsed_us=600',
        ])["forwarded"]
        self.assertEqual(report["small_replies"], dict(wait_found=1, wait_timeout=1, wait_miss=1))
        self.assertEqual(report["phases"]["relay_wait"], dict(count=3, ms=[0.25, 10, 10]))

    def test_append_group_fill_and_fallback_reasons_are_separate(self):
        report = server_events([
            b"Git push log append committed count=2 submitted=3 queue_ms=1 command_ms=5",
            b'Git log requires direct publication reason="busy" repository=private',
            b'Git log requires direct publication reason="leaf_memory"',
        ])
        self.assertEqual(report["committed_group_sizes"], {3: 1})
        self.assertEqual(report["log_appends"], {2: 1})
        self.assertEqual(report["log_fallbacks"], {"busy": 1, "leaf_memory": 1})
        self.assertNotIn("private", json.dumps(report))
        with self.assertRaises(ValueError):
            server_events([b"Git push log append committed count=3 submitted=2"])
        with self.assertRaises(ValueError):
            server_events([b'Git log requires direct publication reason="private"'])

    def test_fetch_trace_rejects_unknown_labels_or_missing_instrumentation(self):
        with self.assertRaises(ValueError):
            fetch_trace([b'Git pack producer route="local" pack_class="private"'])
        with self.assertRaises(RuntimeError):
            fetch_trace([b"nothing recorded"])
        with self.assertRaises(RuntimeError):
            fetch_trace([b'Git relay wait outcome="found" elapsed_us=3'])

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

        verified = push_stock_branches(git, "test", [2, 2], refs_per_push=257)
        self.assertEqual(len(set(verified)), 1 + 4 * 257)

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

    def test_a_successful_mirror_does_not_hide_a_fenced_replica(self):
        def round_trip(*args, server_stderr, **kwargs):
            server_stderr.write(b'event="node_lease_watchdog_fence" SELF-FENCE: halting\n')

        args = SimpleNamespace(strategy="clone", append_requests=None, trace_replication=False, trace_fetch=False,
                               nodes=3, node_workers=None, cellar_disk_gib=32, durability="bucket", storage_delay_ms=None)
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

    def test_installation_waits_separate_uncertainty_from_success_and_append_costs(self):
        events = server_events([
            b"Git push log append committed count=2 queue_ms=1.5 command_ms=7",
            b'Git receive phase completed phase="durability_wait" confirmed=true elapsed_ms=15',
            b'Git receive phase completed phase="durability_wait" confirmed=false elapsed_ms=300',
            b"accepted Git pushes reached the origin entries=2 elapsed_ms=20",
        ])
        self.assertEqual(events["phase_ms"], {
            "append_sender_queue": [1.5] * 3, "append_command": [7] * 3, "origin": [20] * 3,
            "durability_wait": [15] * 3, "durability_unconfirmed": [300] * 3,
        })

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


class BranchProgressTest(unittest.TestCase):
    def setUp(self):
        self.subjects = {"refs/heads/load2/fm1-c2-a0": "agent 0 commit 128",
                         "refs/heads/load2/fm1-c2-a1": "agent 1 commit 1"}

    def test_commit_numbers_span_orphan_resets_and_warmup(self):
        verify_branch_progress(self.subjects, [(2, "fm1", 100, 131)])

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
        trace = tempfile.TemporaryFile()
        self.addCleanup(trace.close)

        def git(*args):
            result = self.git(*args)
            if args[2:3] == ("fetch",):
                os.write(trace.fileno(), b'Git fetch phase completed route="local" phase="open" elapsed_us=10\n')
                end = time.time()
                traffic.git_ms.extend([("refs", 700, end, 200), ("git-receive-pack", 800, end, 200),
                                       ("git-upload-pack", 600, end, 401),
                                       ("git-upload-pack", next(samples), end, 200)])
            return result

        row = read_level(git, self.home, self.url, "fetch", 1, 2, traffic, trace=trace)
        self.assertEqual(row["fetch_trace"]["local"]["phases"]["open"]["count"], 2)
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
