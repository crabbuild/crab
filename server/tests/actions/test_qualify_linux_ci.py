"""Replay a failed shard and a selective retry with attempt-scoped HTTP responses."""

import hashlib
import io
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest
from uuid import UUID
import zipfile

from capture_linux_ci import changed_files
from collect_linux_ci import WORKFLOW, crab_history, crab_index, github_history, summarize
from qualify_linux_ci import archive, reader, traces, verify
from shadow_linux_ci import JOBS, check_inventory, compare


SCRIPTS = Path(__file__).resolve().parents[3] / "scripts"
RUN = str(UUID(int=42))
SHA = "c" * 40
IDENTITY = dict(run="42", tested=SHA)


def bundle(name, content):
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w") as zip_file:
        zip_file.writestr(name, content)
    return out.getvalue()


def trial(attempt, trace=None, *, event="push", docs_only=False):
    failing = attempt == 1
    jobs = ["changes[0]", "rust[0]", "vfs[0]", *(f"repository-ui[{n}]" for n in range(4)), "web[0]", "status[0]"]
    retried = ["repository-ui[1]", "status[0]"]
    run = dict(queued_ms=1000, key=dict(run=RUN, attempt=attempt), commit=SHA, plan_digest="d"*64,
               reference="refs/heads/main", push=dict(previous="b"*40), path=".github/workflows/rust.yml")
    full = event in ("merge_group", "workflow_dispatch")
    parents = ["b"*40]
    baseline = SHA
    if event != "push":
        run["push"] = None
    if event in ("merge_group", "pull_request"):
        baseline = parents[0]
        activity = "opened"
        if event == "merge_group":
            activity = dict(merge_group=dict(publication=dict(prefix=baseline)))
        else:
            parents.append("e"*40)
        run["pull"] = dict(base_ref="refs/heads/main", base_oid=baseline, head_oid="e"*40, activity=activity)
    timings = {str(i): dict(started_ms=2000+i*1000, finished_ms=3000+i*1000) for i in range(len(jobs))}
    view = dict(run=run, timings=timings, finished_ms=11000, status="failure" if failing else "success", jobs=[], artifacts=[],
                execution_enabled=True, reserved_jobs=[], executor_jobs=[], reused_jobs={})
    responses = {}

    def add(name, body):
        ident = str(UUID(int=len(view["artifacts"]) + 1))
        item = dict(id=ident, name=name, job=index, sha256=hashlib.sha256(body).hexdigest(),
                    sealed=True, bytes=len(body))
        if source != attempt:
            item["source_attempt"] = source
        view["artifacts"].append(item)
        responses[f"/artifacts/{ident}?attempt={attempt}"] = body

    for index, job in enumerate(jobs):
        source = attempt if job in retried else 1
        if source != attempt:
            view["reused_jobs"][job] = source
        failed = failing and job in retried
        shard = index - 2 if job.startswith("repository-ui") else None
        state = "failure" if failed else "success"
        if job == "web[0]":
            if not (full or docs_only):
                state = "skipped"
        elif docs_only and (shard or job in ("vfs[0]", "rust[0]")):
            state = "skipped"
        view["jobs"].append(dict(id=job, matrix={"shard": shard} if shard else {}, state=state))
        if state == "skipped":
            continue
        labels = {"changes[0]": ["Check repository documentation"],
                  "rust[0]": ["Reject breaking managed OpenAPI changes"]}.get(job, ["step"])
        exits = [int(failed)]
        if shard:
            labels = ["Install Chromium on GitHub", "Verify the locked Playwright browser",
                      "Run shell command", "Retain failed browser traces", "Retain test counts"]
            exits = [None, 0, int(failed), 0 if failed else None, 0]
        if job == "web[0]":
            labels = ["Typecheck", "Lint", "Test", "Build", "Check documentation links", "Retain test counts"]
            exits = [0] * 6 if full else [None, None, None, 0, 0, None]
        if job == "status[0]":
            labels = ["Fail when a selected gate failed", "Report selected gates"]
            exits = [1, None] if failing else [None, 0]
        for cursor, code in enumerate(exits):
            url = "/jobs/" + job.replace("[", "%5B").replace("]", "%5D")
            responses[f"{url}/logs?attempt={source}&cursor={cursor}"] = json.dumps(dict(
                job=job, cursor=cursor, complete=True, next=cursor+1, eof=cursor+1 == len(exits),
                labels=labels, step=dict(index=cursor, part=0, partial=False, exit=code)))
        if job == "changes[0]":
            flags = dict(rust=str(not docs_only).lower(), web=str(full).lower(),
                         docs=str(full or docs_only).lower(), repo_docs="true")
            inputs = dict(**IDENTITY, event=event, attempt=source, tree="a"*40, parents=parents,
                          diff_base="b"*40, baseline=baseline, outputs=flags)
            add("linux-ci-inputs", bundle("inputs.json", json.dumps(inputs)))
        elif job != "status[0]" and not docs_only:
            suite = f"browser-{shard}" if shard else job.split("[")[0]
            names = ["ui", "catalog", "probes", "collector", "http", "language", "workspace"] if suite == "rust" else [suite]
            lines = [json.dumps(dict(**IDENTITY, attempt=source, suite=name, exit=int(failed),
                                     counts={"failed" if failed else "passed": 1})) for name in names]
            if suite == "rust":
                add("linux-ci-rust-preflight", bundle("tests.jsonl", "\n".join(lines[:4])))
            add("linux-ci-tests-" + suite, bundle("tests.jsonl", "\n".join(lines)))
            if failed:
                add("repository-browser-failures-2", trace or bundle("failed/trace.zip", bundle("test.trace", b"{}")))
    responses[f"?attempt={attempt}"] = json.dumps(view)
    return responses


class Evidence(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))

    def test_timeout_and_lost_server_preserve_other_sealed_evidence(self):
        responses = trial(1)
        view = json.loads(responses["?attempt=1"])
        view["jobs"][1]["state"] = "failure"
        view["jobs"][3]["state"] = "cancelled"
        lost = {"linux-ci-tests-rust", "linux-ci-tests-browser-1"}
        view["artifacts"] = [a for a in view["artifacts"] if a["name"] not in lost]
        responses["?attempt=1"] = json.dumps(view)
        with self.assertRaises(ValueError):
            verify(responses.pop, RUN, 1, self.root)
        saved = json.loads((self.root / "diagnostics.json").read_text())
        self.assertEqual(saved["states"]["repository-ui[0]"], "cancelled")
        for name in ("linux-ci-rust-preflight", "repository-browser-failures-2"):
            body = (self.root / (name + ".zip")).read_bytes()
            self.assertEqual(hashlib.sha256(body).hexdigest(), saved["artifacts"][name]["sha256"])
        self.assertFalse((self.root / "report.json").exists())

    def test_cancelled_run_retains_evidence_without_certification(self):
        responses = trial(1)
        view = json.loads(responses["?attempt=1"])
        view["status"] = "cancelled"
        responses["?attempt=1"] = json.dumps(view)
        with self.assertRaisesRegex(ValueError, "cancelled run cannot qualify"):
            verify(responses.pop, RUN, 1, self.root)
        saved = json.loads((self.root / "diagnostics.json").read_text())
        self.assertEqual(saved["status"], "cancelled")
        self.assertIn("repository-browser-failures-2", saved["artifacts"])

    def test_missing_cancelled_log_keeps_gate_and_trace_diagnostics(self):
        responses = trial(1)
        view = json.loads(responses["?attempt=1"])
        view["jobs"][3]["state"] = "cancelled"
        responses["?attempt=1"] = json.dumps(view)
        del responses["/jobs/repository-ui%5B0%5D/logs?attempt=1&cursor=0"]
        with self.assertRaisesRegex(KeyError, "repository-ui"):
            verify(responses.pop, RUN, 1, self.root)
        saved = json.loads((self.root / "diagnostics.json").read_text())
        self.assertEqual(saved["steps"]["status[0]"][0]["exit"], 1)
        self.assertIn("repository-browser-failures-2", saved["artifacts"])

    def test_wrong_checkpoint_cannot_certify_success(self):
        responses = trial(2)
        view = json.loads(responses["?attempt=2"])
        item = next(a for a in view["artifacts"] if a["name"] == "linux-ci-rust-preflight")
        body = bundle("tests.jsonl", b"{}\n" * 4)
        item.update(bytes=len(body), sha256=hashlib.sha256(body).hexdigest())
        responses[f"/artifacts/{item['id']}?attempt=2"] = body
        responses["?attempt=2"] = json.dumps(view)
        with self.assertRaisesRegex(ValueError, "preflight count mismatch"):
            verify(responses.pop, RUN, 2, self.root)

    def test_failed_shard_then_selective_retry(self):
        for attempt in (1, 2):
            responses = trial(attempt)
            result = verify(responses.pop, RUN, attempt, self.root)
            self.assertEqual(responses, {})
            self.assertEqual(result["status"], "failure" if attempt == 1 else "success")
            self.assertEqual(result["artifacts"]["linux-ci-inputs"]["attempt"], 1)
            self.assertEqual(result["artifacts"]["linux-ci-tests-browser-2"]["attempt"], attempt)
            self.assertEqual(bool(result["traces"]), attempt == 1)

    def test_full_events_and_filtered_pull_compare_their_captured_base(self):
        for event in ("workflow_dispatch", "merge_group", "pull_request"):
            docs = event == "pull_request"
            responses = trial(2, event=event, docs_only=docs)
            result = verify(responses.pop, RUN, 2, self.root)
            self.assertEqual(responses, {})
            self.assertEqual(len(result["tests"]), 0 if docs else 7)
            self.assertEqual(result["inputs"]["baseline"], SHA if event == "workflow_dispatch" else "b"*40)

    def test_missing_damaged_or_misattributed_evidence_fails(self):
        for fault in ("digest", "producer", "attempt", "lost", "gate", "shard"):
            responses = trial(1)
            view = json.loads(responses["?attempt=1"])
            item = next(a for a in view["artifacts"] if "failures" in a["name"])
            if fault == "digest":
                item["sha256"] = "0"*64
            elif fault == "producer":
                item["job"] = 3
            elif fault == "attempt":
                item["source_attempt"] = 2
            elif fault == "lost":
                view["artifacts"].remove(item)
            elif fault == "gate":
                view["status"] = "success"
            else:
                view["jobs"][3]["matrix"]["shard"] = 2
            responses["?attempt=1"] = json.dumps(view)
            with self.subTest(fault=fault), self.assertRaises(ValueError):
                verify(responses.__getitem__, RUN, 1, self.root)

    def test_skipped_required_step_cannot_pass(self):
        responses = trial(2)
        key = "/jobs/rust%5B0%5D/logs?attempt=1&cursor=0"
        page = json.loads(responses[key])
        page["step"]["exit"] = None
        responses[key] = json.dumps(page)
        with self.assertRaisesRegex(ValueError, "OpenAPI"):
            verify(responses.__getitem__, RUN, 2, self.root)

    def test_trace_with_damaged_contents_fails_even_if_the_archive_digest_matches(self):
        body = bundle("test.trace", b"abc").replace(b"abc", b"xyz")
        with self.assertRaisesRegex(ValueError, "invalid browser trace"):
            traces({"failed/trace.zip": body})

    def test_success_cannot_hide_a_failed_test(self):
        responses = trial(2)
        view = json.loads(responses["?attempt=2"])
        item = next(a for a in view["artifacts"] if a["name"] == "linux-ci-tests-vfs")
        row = dict(**IDENTITY, attempt=1, suite="vfs", exit=0, counts=dict(failed=1))
        body = bundle("tests.jsonl", json.dumps(row))
        item.update(bytes=len(body), sha256=hashlib.sha256(body).hexdigest())
        responses[f"/artifacts/{item['id']}?attempt=2"] = body
        responses["?attempt=2"] = json.dumps(view)
        with self.assertRaisesRegex(ValueError, "disagrees with exit"):
            verify(responses.__getitem__, RUN, 2, self.root)

    def test_last_run_metadata_does_not_count_as_a_trace(self):
        with self.assertRaisesRegex(ValueError, "missing browser trace"):
            traces({".last-run.json": b"{}"})

    def test_compressed_artifact_cannot_exceed_file_budget(self):
        out = io.BytesIO()
        with zipfile.ZipFile(out, "w", compression=zipfile.ZIP_DEFLATED) as z:
            z.writestr("trace.zip", bytes((16 << 20) + 1))
        data = out.getvalue()
        with self.assertRaisesRegex(ValueError, "inventory"):
            archive(dict(sha256=hashlib.sha256(data).hexdigest(), sealed=True, bytes=len(data)), data)

    def test_moving_main_cannot_change_the_recorded_pull_comparison(self):
        def git(*args):
            return subprocess.check_output(["git", "-C", self.root, *args], text=True).strip()

        git("init", "-q", "--initial-branch=main", "--object-format=sha1")
        env = dict(os.environ, GITHUB_EVENT_NAME="pull_request", GITHUB_RUN_ID="42",
                   RUNNER_TEMP=str(self.root), GITHUB_OUTPUT=str(self.root / "out"),
                   RUST_SELECTED="true", DOCS_SELECTED="true", WEB_SELECTED="false", REPO_DOCS_SELECTED="false")
        for text in ("base", "candidate", "later"):
            (self.root / "contract").write_text(text)
            git("add", "contract")
            git("-c", "commit.gpgsign=false", "-c", "user.name=test", "-c", "user.email=test@example.invalid", "commit", "-qm", text)
            env[text] = git("rev-parse", "HEAD")
        env.update(BASE_SHA=env["base"], GITHUB_SHA=env["candidate"])
        git("checkout", "-q", "--detach", env["candidate"])
        for attempt, target in enumerate(("base", "later"), 1):
            git("update-ref", "refs/remotes/origin/main", env[target])
            env.update(GITHUB_RUN_ATTEMPT=str(attempt))
            subprocess.run([sys.executable, SCRIPTS / "ci-inputs.py"], env=env, cwd=self.root, check=True)
            record = json.loads((self.root / "inputs.json").read_bytes())
            self.assertEqual(record["baseline"], env["base"])
            self.assertEqual(record["diff_base"], env["base"])
            self.assertEqual(git("show", record["baseline"] + ":contract"), "base")
        env.update(BASE_SHA="f"*40)
        result = subprocess.run([sys.executable, SCRIPTS / "ci-inputs.py"], env=env,
                                cwd=self.root, capture_output=True)
        self.assertNotEqual(result.returncode, 0)

    def test_verbose_failure_keeps_exit_and_summary_with_bounded_output(self):
        env = dict(os.environ, RUNNER_TEMP=str(self.root), RUNNER_ENVIRONMENT="self-hosted",
                   GITHUB_RUN_ID="42", GITHUB_RUN_ATTEMPT="1", GITHUB_SHA=SHA)
        script = "print('x'*5000000);print('test result: FAILED. 12 passed; 1 failed; 2 ignored');exit(101)"
        result = subprocess.run([sys.executable, SCRIPTS / "ci-test.py", "workspace",
                                 sys.executable, "-c", script], env=env, capture_output=True)
        self.assertEqual(result.returncode, 101)
        self.assertLess(len(result.stdout), 400000)
        self.assertIn(b"FAILED", result.stdout)
        row = json.loads((self.root / "tests.jsonl").read_bytes())
        self.assertEqual(row["counts"], dict(passed=12, failed=1, ignored=2))

    def test_test_summary_formats(self):
        counts = runpy.run_path(SCRIPTS / "ci-test.py")["counts"]
        self.assertEqual(counts("ui", "   Tests   25 passed | 1 skipped (26)"), dict(passed=25, skipped=1))
        self.assertEqual(counts("collector", "ℹ pass 78"), {"pass": 78})
        self.assertEqual(counts("catalog", "Ran 22 tests in 3.2s"), dict(tests=22))

    def test_browser_shards_spread_adjacent_cases_without_loss(self):
        select = runpy.run_path(SCRIPTS / "ci-test.py")["browser_shard"]
        tests = [f"spec.ts:{i}:1 › group › case {i}" for i in range(11)]
        listing = "\n".join(["Listing tests:", *tests, "Total: 11 tests in 1 file"])
        for shard in range(1, 5):
            command = [sys.executable, "-c", f"print({listing!r})"]
            size = select(command, shard, self.root)
            rows = Path(command[-1]).read_text().splitlines()
            self.assertEqual((size, rows), (len(rows), tests[shard - 1::4]))
        with self.assertRaisesRegex(ValueError, "discovery"):
            select([sys.executable, "-c", "print('Total: 1 test in 1 file')"], 1, self.root)


class ShadowComparison(unittest.TestCase):
    def setUp(self):
        responses = trial(1, event="pull_request")
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.crab = verify(responses.pop, RUN, 1, root)
        self.github = dict(run=1, attempt=1, event="pull_request", head="e"*40, base="b"*40,
                           tree="a"*40, tested="f"*40, elapsed_seconds=8, conclusion="failure",
                           replayed_filter=self.crab["inputs"]["outputs"],
                           jobs={name: self.crab["states"][job] for job, name in JOBS.items()})

    def test_distinct_merge_commits_match_only_on_ordered_parents_and_tree(self):
        result = compare(dict(runs=[self.github]), [self.crab])
        self.assertEqual(result["pairs"][0]["differences"], [])
        self.assertEqual(result["groups"]["filtered"], dict(
            count=1, p95_first_start_ms=1000, p95_github_ms=8000, p95_crab_ms=10000))
        for field in ("head", "base", "tree"):
            with self.subTest(field=field):
                run = dict(self.github, **{field: "0"*40})
                result = compare(dict(runs=[run]), [self.crab])
                self.assertEqual((result["pairs"], result["missing"], result["unmatched"]), ([], [1], [RUN]))

    def test_push_must_match_the_tested_commit_even_when_the_tree_matches(self):
        responses = trial(1)
        with tempfile.TemporaryDirectory() as path:
            crab = verify(responses.pop, RUN, 1, Path(path))
        run = dict(self.github, event="push", head=SHA, tested=SHA)
        self.assertEqual(len(compare(dict(runs=[run]), [crab])["pairs"]), 1)
        other = dict(run, head="d"*40, tested="d"*40)
        self.assertEqual(compare(dict(runs=[other]), [crab])["missing"], [1])

    def test_release_before_start_cannot_supply_duration_evidence(self):
        responses = trial(1)
        view = json.loads(responses["?attempt=1"])
        view["timings"]["0"]["finished_ms"] = 1999
        responses["?attempt=1"] = json.dumps(view)
        with tempfile.TemporaryDirectory() as path, self.assertRaisesRegex(ValueError, "job timing"):
            verify(responses.pop, RUN, 1, Path(path))

    def test_failure_cannot_be_replaced_by_a_retry_or_duplicate(self):
        capture = dict(runs=[self.github])
        with self.assertRaisesRegex(ValueError, "first attempts"):
            compare(capture, [dict(self.crab, attempt=2)])
        duplicate = dict(self.crab, run=str(UUID(int=43)))
        result = compare(capture, [self.crab, duplicate])
        self.assertFalse(result["pairs"])
        self.assertEqual(result["duplicates"][0]["crab"], [RUN, duplicate["run"]])

    def test_green_against_a_failed_reference_identifies_the_differing_jobs(self):
        states = {job: "success" if state == "failure" else state for job, state in self.crab["states"].items()}
        result = compare(dict(runs=[self.github]), [dict(self.crab, status="success", states=states)])
        self.assertEqual(result["false_greens"], [RUN])
        self.assertCountEqual(result["pairs"][0]["differences"], ["repository-ui[1]", "status[0]"])

    def test_historical_capture_without_crab_reports_counts_every_missing_run(self):
        capture = json.loads(Path(__file__).with_name("linux-ci.json").read_bytes())
        self.assertEqual(compare(capture, [])["missing"], [r["run"] for r in capture["runs"]])

    def test_population_and_nearest_rank_thresholds_include_first_attempts_only(self):
        runs, reports = [], []
        for index in range(100):
            head = f"{index:040x}"
            flags = dict(self.github["replayed_filter"], web="true" if index < 20 else "false")
            inputs = dict(self.crab["inputs"], parents=[self.github["base"], head], outputs=flags)
            states = dict(self.crab["states"])
            if index < 20:
                states["web[0]"] = "success"
            runs.append(dict(self.github, run=index+1, head=head, replayed_filter=flags,
                             jobs={name: states[job] for job, name in JOBS.items()}))
            reports.append(dict(self.crab, run=str(UUID(int=index+1)), inputs=inputs, states=states,
                                timing=dict(self.crab["timing"], queued_ms=index*86400000)))
        self.assertEqual(compare(dict(runs=runs), reports)["blockers"], [])
        for report in reports[:6]:
            report["timing"].update(first_start_ms=300000, elapsed_ms=310000)
        self.assertEqual(compare(dict(runs=runs), reports)["blockers"],
                         ["first start p95", "full duration p95"])

    def test_cancelled_inventory_entry_blocks_an_otherwise_matching_comparison(self):
        capture = dict(runs=[self.github])
        result = compare(capture, [self.crab])
        github = dict(run=1, attempt=1, event="pull_request", head=self.github["head"], status="failure")
        crab = dict(run=RUN, attempt=1, event="pull_request", tested=SHA, status="failure",
                    claims=[], reservations=[], enabled=True, finished_ms=11000, unavailable=[])
        snapshots = [
            {"github": {"attempts": [github, dict(github, run=2, status="cancelled")]}},
            {"crab": {"attempts": [crab, dict(crab, attempt=2, status="success")]}},
        ]
        check_inventory(result, capture, [self.crab], snapshots)
        self.assertEqual(result["inventory_gaps"], {"github": [2], "crab": []})
        self.assertIn("first attempt inventory mismatch", result["blockers"])
        crab["claims"] = ["rust[0]"]
        check_inventory(result, capture, [self.crab], snapshots)
        self.assertEqual(result["inventory_gaps"]["crab"], [RUN])


class LiveInventory(unittest.TestCase):
    def test_capped_comparison_uses_both_recorded_trees_or_refuses_capture(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))

        def git(*args):
            return subprocess.check_output(
                ["git", "-c", "commit.gpgsign=false", "-c", "user.name=test",
                 "-c", "user.email=test@example.invalid", *args], cwd=root, text=True,
            ).strip()

        git("init", "-q", "--object-format=sha1")
        git("commit", "-qm", "base", "--allow-empty")
        base = git("rev-parse", "HEAD")
        names = [f"doc-{i:03}" for i in range(300)]
        for name in [*names, "server.rs"]:
            (root / name).touch()
        git("add", ".")
        git("commit", "-qm", "tested")
        tested = git("rev-parse", "HEAD")
        git("checkout", "-q", "--detach", base)
        page = dict(merge_base_commit=dict(sha=base), files=[dict(filename=n) for n in names])
        self.assertEqual(changed_files(root, base, tested, page), [*names, "server.rs"])
        with self.assertRaisesRegex(ValueError, "local Git history"):
            changed_files(root, base, "f"*40, page)

    def test_queued_and_cancelled_jobs_without_a_runner_do_not_count_as_starts(self):
        date = "2026-12-01T00:00:00Z"
        run = dict(id=42, path=WORKFLOW, head_sha=SHA, event="push", run_attempt=1, status="queued",
                   created_at=date, run_started_at=date, conclusion=None)
        job = dict(name="test", status="queued", started_at=date, conclusion=None, runner_id=0)
        responses = {"runs/42": run, "runs/42/attempts/1/jobs?per_page=100": dict(
            total_count=2, jobs=[job, dict(job, name="other", status="completed", conclusion="cancelled")])}
        row, = github_history(42, responses.pop)
        metrics = summarize([row], row["queued_ms"] + 7000)
        self.assertEqual((metrics["started"], metrics["oldest_unstarted_ms"]), (0, 7000))
        self.assertFalse(responses)

    def test_github_retry_preserves_failure_and_elapsed_recovery(self):
        start, failed, end = [f"2026-12-01T00:00:{second}Z" for second in ("00", "10", "25")]
        run = dict(id=42, path=WORKFLOW, head_sha=SHA, event="push", run_attempt=2, status="completed",
                   created_at=start, run_started_at=failed, updated_at=end, conclusion="success")
        job = dict(name="test", status="completed", started_at=start, completed_at=failed,
                   conclusion="failure", runner_id=1)
        responses = {"runs/42": run, "runs/42/attempts/1": dict(
            run, run_attempt=1, updated_at=failed, conclusion="failure"),
            "runs/42/attempts/1/jobs?per_page=100": dict(total_count=1, jobs=[job]),
            "runs/42/attempts/2/jobs?per_page=100": dict(total_count=1, jobs=[
                dict(job, started_at=failed, completed_at=end, conclusion="success")])}
        rows = list(github_history(42, responses.pop))
        metrics = summarize(rows, rows[-1]["finished_ms"])
        self.assertEqual((metrics["outcomes"], metrics["recovery_ms"]), ({"failure": 1}, {42: 15000}))
        self.assertFalse(responses)

    def test_empty_filtered_page_does_not_hide_a_run_or_repeat_the_cursor(self):
        item = dict(id=RUN, path=WORKFLOW)
        pages = iter([dict(runs=[], next=RUN), dict(runs=[item], next=None)])
        paths = []

        def fetch(path):
            paths.append(path)
            return json.dumps(next(pages))

        self.assertEqual(list(crab_index(fetch)), [item])
        self.assertIn("before=" + RUN, paths[1])
        with self.assertRaisesRegex(ValueError, "repeated"):
            list(crab_index(lambda _: json.dumps(dict(runs=[item], next=RUN))))

    def test_crab_retry_keeps_first_trace_and_waits_for_retirement(self):
        responses = {}
        for attempt in (1, 2):
            fixture = trial(attempt)
            query = f"?attempt={attempt}"
            view = json.loads(fixture[query])
            if attempt == 2:
                view.update(finished_ms=25000, executor_jobs=["status[0]"])
            path = "/runs/" + RUN
            responses[path + query] = json.dumps(view)
            for artifact in view["artifacts"]:
                if artifact["name"].startswith("repository-browser-failures"):
                    url = "/artifacts/" + artifact["id"] + query
                    responses[path + url] = fixture[url]
        rows = list(crab_history(dict(id=RUN, trigger="push", attempt=2, commit=SHA), responses.pop))
        self.assertFalse(responses)
        self.assertEqual(list(rows[0]["traces"]), ["repository-browser-failures-2"])
        self.assertFalse(summarize(rows, 25000)["recovery_ms"])
        rows[1]["claims"] = []
        self.assertEqual(summarize(rows, 25000)["recovery_ms"], {RUN: 14000})

    def test_missing_or_wrong_trace_keeps_failed_job_observable(self):
        for cause in ("absent", "unsealed", "producer", "digest"):
            fixture = trial(1)
            view = json.loads(fixture["?attempt=1"])
            artifact = next(a for a in view["artifacts"] if a["name"].startswith("repository-browser-failures"))
            if cause == "absent":
                view["artifacts"].remove(artifact)
            elif cause == "unsealed":
                artifact["sealed"] = False
            elif cause == "producer":
                artifact["job"] = 0
            else:
                artifact["sha256"] = "0"*64
            fixture["?attempt=1"] = json.dumps(view)
            with self.subTest(cause=cause):
                row, = crab_history(dict(id=RUN, trigger="push", attempt=1, commit=SHA),
                                    lambda path: fixture.pop(path.removeprefix("/runs/" + RUN)))
                self.assertEqual((row["status"], row["unavailable"]), ("failure", [artifact["name"]]))

    def test_reader_refuses_embedded_credentials_and_nonlocal_cleartext(self):
        for url in ("https://user@example.org/actions", "http://example.org/actions", "https://host/?key=x"):
            with self.subTest(url=url), self.assertRaises(ValueError):
                reader(url, None)
