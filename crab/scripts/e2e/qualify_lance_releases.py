"""Private Crab Server, native client, trusted CI and release qualification."""

import base64
import hashlib
import json
import os
import shutil
import subprocess
import sys
import uuid
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from threading import Barrier, Thread

import lance
import lance_namespace as namespace
import managed_namespace
import pyarrow as pa
import requests
from qualify_dataset_lance_private import git, manifest
from verify_lance_replicas import verify_replicas

CI = Path(__file__).resolve().parents[3] / "crates/crab-server/examples/ci"
RUNNER = CI / "retrieval_checks.py"
POLICY = CI / "retrieval_policy.json"


def step(command):
    print(command, flush=True)
    assert input() == "ok"


def uid():
    return str(uuid.uuid7())


class TrustedJob(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        assert self.path == "/v1/runs"
        job = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.confirm(job)
        body = json.dumps(
            {
                **{k: job[k] for k in ("dispatch_id", "job", "revision")},
                "run_id": job["dispatch_id"],
                "status": "completed",
                "conclusion": "success",
            }
        ).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def run(config, ci):
    origin = config["origin"]
    repo = config["repository"]
    base = origin + "/api/repos/team/private"
    browser = requests.Session()
    browser.headers["Cookie"] = config["cookie"]
    csrf = browser.get(origin + "/api/session", timeout=10).json()["csrf"]
    browser.headers.update(
        {"Origin": origin, "x-csrf-token": csrf, "x-crab-repository-id": repo}
    )

    def write(path, body, method="POST", expected=None):
        url = origin + path if path.startswith("/api/") else base + path
        result = browser.request(method, url, json=body, timeout=40)
        if expected:
            assert result.status_code == expected, (path, result.status_code)
            return None
        result.raise_for_status()
        return result.json() if result.content else None

    def issue(access):
        token = write(
            "/api/git-token",
            {"owner": "team", "repository": "private", "access": access},
        )["token"]
        step("audit")
        return token

    writer, reader = issue("write"), issue("read")
    builds, runs, other_builds, other_runs = {}, {}, {}, {}
    remote = origin + "/git/team/private.git"
    git("init", "-q", "-b", "main")
    vectors = pa.array(
        [[0, 1], [4, 1], [5, 1], [7, 1], [9, 1]], type=pa.list_(pa.float32(), 2)
    )
    table = lance.write_dataset(
        pa.table({"id": [0, 4, 5, 7, 9], "vector": vectors}), "data.lance"
    )
    table.delete("id = 5")

    shutil.copytree("data.lance", "mirror.lance")

    def publish(branch, version, title):
        manifest(
            {
                "name": "train",
                "format": "lance",
                "path": "data.lance",
                "table_version": str(version),
            },
            3,
        )
        definition = Path("crab-datasets.json")
        content = json.loads(definition.read_text())
        splits = content["configurations"][0]["splits"]
        splits.append(dict(splits[0], name="mirror", path="mirror.lance"))
        definition.write_text(json.dumps(content))
        Path("README.md").write_text(title)
        git("add", ".")
        git("commit", "-qm", title)
        git("push", "-q", remote, branch, token=writer)
        rev = git("rev-parse", "HEAD")
        search = {
            "field": "vector",
            "dimension": 2,
            "metric": "l2",
            "model": "survey",
            "revision": "r1",
            "columns": ["id"],
        }
        body = {
            "request_id": uid(),
            "rev": rev,
            "config": "default",
            "split": "train",
            "operation": "prepare_search",
            "search": search,
        }
        job = write("/datasets/jobs", body)["id"]
        step("prepare")
        status = browser.get(base + "/datasets/jobs/" + job, timeout=15).json()
        assert status["state"] == "ready", status
        builds[rev] = job
        other_builds[rev] = write(
            "/datasets/jobs", dict(body, request_id=uid(), split="mirror")
        )["id"]
        step("prepare")
        return rev

    initial = publish("main", 2, "baseline")
    git("checkout", "-qb", "feature")
    failed = publish("feature", 1, "distractor")
    pin = json.loads(
        subprocess.check_output([sys.executable, "-B", RUNNER, "--print-pin", POLICY])
    )
    connection = uid()
    setup = {
        "id": connection,
        "name": "Quality",
        "retrieval": pin,
        "configuration": {
            "job": {
                "provider": "external",
                "label": "Trusted runner",
                "endpoint": f"http://127.0.0.1:{ci.server_port}",
                "job": "checks",
                "revision": pin["policy_sha256"],
            },
            "secret": "fixture-token",
            "policies": ["retrieval"],
        },
    }
    token = write("/settings/integrations/configure", setup)["ci_token"]
    mirror_policy = Path(".git/mirror-policy.json").resolve()
    mirror_policy.write_text(
        json.dumps(dict(json.loads(POLICY.read_text()), split="mirror"))
    )
    mirror_pin = json.loads(
        subprocess.check_output(
            [sys.executable, "-B", RUNNER, "--print-pin", mirror_policy]
        )
    )
    mirror_id = uid()
    mirror_setup = dict(
        setup, id=mirror_id, name="Mirror quality", retrieval=mirror_pin
    )
    mirror_setup["configuration"] = dict(
        setup["configuration"],
        job=dict(
            setup["configuration"]["job"],
            revision=mirror_pin["policy_sha256"],
            job="mirror",
        ),
    )
    mirror_token = write("/settings/integrations/configure", mirror_setup)["ci_token"]
    write(
        "/settings/branch-protections",
        {
            "expected_version": 0,
            "rules": [
                {
                    "branch": "main",
                    "required_approvals": 0,
                    "require_merge_queue": False,
                    "required_integrations": [connection, mirror_id],
                }
            ],
        },
        "PUT",
    )

    def confirm(job):
        mirror = job["job"] == "mirror"
        policy = mirror_policy if mirror else POLICY
        indexes = other_builds if mirror else builds
        event = job["inputs"]
        old, new = event["CRAB_BASE_SHA"], event["CRAB_HEAD_SHA"]
        env = {
            **os.environ,
            "CRAB_READ_TOKEN": reader,
            "CRAB_CI_TOKEN": mirror_token if mirror else token,
            "CRAB_ORIGIN": origin,
            "CRAB_RETRIEVAL_POLICY_SHA256": hashlib.sha256(
                policy.read_bytes()
            ).hexdigest(),
            **{k: event[k] for k in ("CRAB_RUN_URL", "CRAB_HEAD_SHA", "CRAB_BASE_SHA")},
        }
        check = subprocess.run(
            [
                sys.executable,
                "-B",
                RUNNER,
                "--confirm",
                "--server",
                origin,
                "--repository",
                "team/private",
                "--base",
                old,
                "--base-spec",
                indexes[old],
                "--candidate",
                new,
                "--candidate-spec",
                indexes[new],
                policy,
            ],
            capture_output=True,
            env=env,
            timeout=80,
            check=False,
        )
        assert check.returncode == (2 if new == failed else 0), check.returncode
        (other_runs if mirror else runs)[new] = job["dispatch_id"]

    ci.confirm = confirm

    def pull(target, head):
        write(
            "/pulls",
            {
                "request_id": uid(),
                "title": "Rank",
                "body": "",
                "base_ref": "refs/heads/" + target,
                "head_ref": "refs/heads/" + head,
            },
        )
        step("sweep")

    def merge(head, expected=None):
        pr = browser.get(base + "/pulls/1", timeout=15).json()
        assert pr["merge_requirements"]["checks"][0]["state"] == (
            "failure" if head == failed else "success"
        )
        write(
            "/pulls/1/merge",
            {
                "request_id": uid(),
                "method": "merge_commit",
                "version": pr["version"],
                "base_oid": initial,
                "head_oid": head,
            },
            expected=expected,
        )

    route = "/datasets/lance/releases"

    nodes = [origin, *config["replicas"]]
    vector = {"vector": [11, 1], "model": "survey", "revision": "r1"}

    def query(node, **changes):
        return requests.post(
            node + "/api/repos/team/private" + route + "/query",
            auth=("crab", reader),
            json={"query": vector, "columns": ["id"], "k": 1, **changes},
            timeout=35,
        )

    def verify(response, releases):
        assert response.status_code == 200, response.status_code
        assert "no-store" in response.headers["Cache-Control"]
        result = response.json()
        release, key = releases[result["release"]]
        assert result["repository"] == repo
        assert result["generation"] == release["generation"]
        assert result["search"] == release["manifest"]["search"]
        for field in ("commit", "spec", "config", "split"):
            assert result[field] == release["manifest"]["data"][field]
        assert [hit["row"] for hit in result["rows"]] == [{"id": key}]
        return response.headers["crab-dataset-storage"]

    def check_nodes(release, key, *stale):
        for node in nodes:
            expected = {release["id"]: (release, key)}
            cold = verify(query(node), expected)
            warm = verify(query(node, expected_release=release["id"]), expected)
            if node != origin and release["generation"] == 1:
                # Independent cold caches prove the HTTP request stayed local.
                assert cold.startswith("get=2, head=0, range=0, "), cold
            assert warm == "get=0, head=0, range=0, bytes=0", warm
            print("generation", release["generation"], cold, warm, file=sys.stderr)
            verify(query(node, nprobes=16), expected)
            assert query(node, nprobes=1).status_code == 409
            assert query(node, k=2).status_code == 409
            for prior in stale:
                assert query(node, expected_release=prior["id"]).status_code == 409

        if len(nodes) > 1:
            verify_replicas(
                nodes,
                "team/private",
                reader,
                release,
                {"query": vector, "columns": ["id"], "k": 1},
                [{"id": key}],
            )

    def promotion(head, generation):
        return {
            "request_id": uid(),
            "expected_generation": generation,
            "action": {
                "kind": "promote",
                "commit": head,
                "config": "default",
                "split": "train",
                "spec": builds[head],
                "run": runs[head],
            },
        }

    def race(previous, old_key, new_key, *commands):
        # Sample the cutover on each listener. A read spanning two activations
        # must return an intact snapshot or a conflict, never mixed rows.
        barrier = Barrier(len(nodes) + len(commands), timeout=15)

        def send(command):
            barrier.wait()
            return requests.post(
                base + route, headers=dict(browser.headers), json=command, timeout=55
            )

        def sample(node):
            barrier.wait()
            return query(node)

        with ThreadPoolExecutor(max_workers=barrier.parties) as pool:
            reads = [pool.submit(sample, node) for node in nodes]
            writes = [pool.submit(send, command) for command in commands]
            replies = [future.result() for future in writes]
        statuses = [reply.status_code for reply in replies]
        assert sorted(statuses) == [200] + [409] * (len(commands) - 1), statuses
        winner = statuses.index(200)
        response = replies[winner]
        release = response.json()
        assert release["generation"] == previous["generation"] + 1
        assert release["previous"] == previous["id"]
        assert release["id"] == commands[winner]["request_id"]
        cost = response.headers["crab-dataset-storage"]
        print("activation", release["generation"], cost, file=sys.stderr)
        if commands[winner]["action"]["kind"] == "rollback":
            # Rollback has no Git manifest read. One root and one packed file.
            assert cost.startswith("get=2, head=0, range=0, "), cost
        assert write(route, commands[winner]) == release
        for future in reads:
            reply = future.result()
            if reply.status_code != 409:
                verify(
                    reply,
                    {
                        previous["id"]: (previous, old_key),
                        release["id"]: (release, new_key),
                    },
                )
        return release

    pull("main", "feature")
    merge(failed, 409)
    write(route, promotion(failed, 0), expected=409)
    for node in nodes:
        assert query(node).status_code == 409
    fixed = publish("feature", 2, "restore ranking")
    step("sweep")
    command = promotion(fixed, 0)
    first = write(route, command)
    assert first["generation"] == 1 and write(route, command) == first
    check_nodes(first, 9)
    for node in nodes:
        denied = requests.post(
            node + "/api/repos/team/private" + route + "/query",
            json={"query": vector, "k": 1},
            timeout=15,
            allow_redirects=False,
        )
        assert denied.status_code in (401, 403, 404), denied.status_code
        assert query(node, query={"row_idx": 0}).status_code == 409
        assert query(node, query={**vector, "revision": "wrong"}).status_code == 400
        assert (
            query(node, query={"row_idx": 0}, expected_release=first["id"]).status_code
            == 409
        )
        assert query(node, config="default").status_code == 400
        assert query(node, config="default", split="mirror").status_code == 409
    git("checkout", "-qb", "next")
    table = lance.write_dataset(
        pa.table({"id": [11], "vector": pa.array([[11, 1]], type=vectors.type)}),
        "data.lance",
        mode="append",
    )
    shutil.copytree("data.lance", "mirror.lance", dirs_exist_ok=True)
    second = publish("next", table.version, "compatible release")
    pull("feature", "next")
    write(route, promotion(second, 0), expected=409)
    current = race(first, 9, 11, promotion(second, 1), promotion(second, 1))
    check_nodes(current, 11, first)
    rollback = {
        "request_id": uid(),
        "expected_generation": 2,
        "action": {"kind": "rollback", "release": first["id"]},
    }
    step("remove_root\n" + first["manifest"]["root_blake3"])
    write(route, rollback, expected=503)
    check_nodes(current, 11, first)
    step("restore_root")
    restored = race(current, 11, 9, rollback)
    assert restored["manifest"] == first["manifest"] and restored["generation"] == 3
    assert write(route, command) == first
    check_nodes(restored, 9, first, current)
    if config["crash_owner"]:
        step("crash")
        evidence = verify_replicas(
            config["replicas"],
            "team/private",
            reader,
            restored,
            {"query": vector, "columns": ["id"], "k": 1},
            [{"id": 9}],
            recover_seconds=60,
            prewarm=True,
        )
        print("recovery", json.dumps(evidence), file=sys.stderr)
        for node in config["replicas"]:
            assert query(node, expected_release=first["id"]).status_code == 409
        # A surviving owner must be able to commit a new decision. Retry
        # through the other listener to prove the receipt is durable.
        change = {
            "request_id": uid(),
            "expected_generation": 3,
            "action": {"kind": "rollback", "release": current["id"]},
        }
        decisions = []
        for node in config["replicas"]:
            response = browser.post(
                node + "/api/repos/team/private" + route,
                headers={"Origin": node},
                json=change,
                timeout=35,
            )
            assert response.status_code == 200, response.status_code
            decisions.append(response.json())
        assert decisions[0] == decisions[1]
        decision = decisions[0]
        assert decision["generation"] == 4 and decision["previous"] == restored["id"]
        assert decision["manifest"] == current["manifest"]
        for node in config["replicas"]:
            verify(query(node), {decision["id"]: (decision, 11)})
            assert query(node, expected_release=restored["id"]).status_code == 409
        return
    auth = "Basic " + base64.b64encode(("crab:" + reader).encode()).decode()
    assert (
        requests.get(base + route, headers={"Authorization": auth}, timeout=15).json()
        == restored
    )
    uri = base + f"/datasets/lance/{repo}/{fixed}"
    client = namespace.connect(
        "rest",
        {
            "uri": uri,
            "header.Authorization": auth,
            "header.x-crab-search-spec": builds[fixed],
            "header.x-crab-release": restored["id"],
        },
    )
    arrow_query = {
        "id": ["default", "train"],
        "vector": {"single_vector": [5, 1]},
        "columns": {"column_names": ["id"]},
        "k": 1,
        "nprobes": 16,
    }
    result = client.query_table(namespace.QueryTableRequest.from_dict(arrow_query))
    assert pa.ipc.open_file(pa.BufferReader(result)).read_all().to_pylist() == [
        {"id": 4, "_distance": 1.0}
    ]
    assert restored["manifest"]["k"] == 1
    assert restored["manifest"]["nprobes"] is None
    for change in ({"nprobes": 1}, {"offset": 1}, {"filter": "id > 4"}, {"k": 2}):
        denied = requests.post(
            uri + "/v1/table/default%24train/query",
            json={**arrow_query, **change},
            headers={
                "Authorization": auth,
                "x-crab-search-spec": builds[fixed],
                "x-crab-release": restored["id"],
            },
            timeout=15,
        )
        assert denied.status_code == 409, (change, denied.status_code)
    ranking = {
        "config": "default",
        "split": "train",
        "rev": fixed,
        "spec": builds[fixed],
        "query": {"vector": [5, 1], "model": "survey", "revision": "r1"},
        "release": restored["id"],
        "k": 1,
    }
    assert write("/datasets/retrieve", ranking)["rows"][0]["row"]["id"] == 4
    write("/datasets/retrieve", dict(ranking, nprobes=1), expected=409)
    managed = base + "/datasets/lance/managed"
    attach = {
        "scope": restored["scope"],
        "config": "default",
        "split": "train",
        "table": uid(),
        "branch": "refs/heads/feature",
        "parent": fixed,
        "version": 2,
        "files": {},
        "manifest_sha256": restored["manifest"]["data"]["manifest_sha256"],
    }
    ids = [uid() for _ in range(33)]
    for request_id in [*ids, ids[0]]:
        response = browser.post(
            managed, json=dict(attach, request_id=request_id), timeout=30
        )
        assert response.status_code == 200, response.status_code
    policy_url = f"{managed}/tables/{attach['table']}/grants"
    policy = browser.get(policy_url, timeout=15).json()
    assert policy["revision"] == 0 and not policy["grants"]
    policy["grants"] = [
        {"identity": {"issuer": "fixture", "subject": "reader"}, "rights": ["select"]}
    ]
    saved = browser.put(policy_url, json=policy, timeout=15).json()
    assert saved["revision"] == 1 and saved["grants"] == policy["grants"]
    assert browser.put(policy_url, json=policy, timeout=15).status_code == 409
    saved["grants"] = []
    assert browser.put(policy_url, json=saved, timeout=15).json()["revision"] == 2
    actor = browser.get(managed + "/" + ids[0], timeout=15).json()["entry"]["actor"]
    managed_namespace.verify(browser, base, repo, writer, reader, actor)
    page = browser.get(managed, timeout=15).json()
    assert page["requests"] == ids[:32]
    last = browser.get(managed, params={"after": page["next"]}, timeout=15).json()
    assert last == {"requests": ids[32:], "next": None}
    stale = requests.post(
        uri + "/v1/table/default%24train/query",
        json=arrow_query,
        headers={
            "Authorization": auth,
            "x-crab-search-spec": builds[fixed],
            "x-crab-release": first["id"],
        },
        timeout=15,
    )
    assert stale.status_code == 409
    candidate = {
        "commit": second,
        "config": "default",
        "split": "train",
        "run": runs[second],
        "spec": builds[second],
    }

    def transition(generation, action, expected=None):
        body = {
            "request_id": uid(),
            "expected_generation": generation,
            "action": action,
        }
        result = write(route, body, expected=expected)
        if result:
            assert write(route, body) == result
        return result

    stage = {"kind": "stage", "tables": [candidate], "basis_points": 2500}
    transition(3, dict(stage, tables=[candidate, candidate]), 409)
    transition(
        3, dict(stage, tables=[candidate, dict(candidate, run=runs[failed])]), 409
    )
    staged = transition(3, stage)
    view = browser.get(base + route, timeout=15).json()
    assert view["id"] == staged["id"] and view["rollout"]["basis_points"] == 2500
    rollout = view["rollout"]
    selected = second if rollout["candidate"] else fixed
    for node in nodes:
        verify(query(node), {view["id"]: (view, 11 if selected == second else 9)})
    other = fixed if selected == second else second
    write(
        "/datasets/retrieve",
        dict(ranking, release=staged["id"], rev=selected, spec=builds[selected]),
    )
    write(
        "/datasets/retrieve",
        dict(ranking, release=staged["id"], rev=other, spec=builds[other]),
        expected=409,
    )
    advance = {
        "kind": "advance",
        "basis_points": 5000,
        "recall_at_10_bps": 9800,
        "p99_ms": 65,
    }
    transition(3, advance, 409)
    assert transition(4, advance)["rollout"]["seed"] == rollout["seed"]
    halt = transition(5, dict(advance, basis_points=10000, p99_ms=125))
    assert halt["decision"] == "halt" and halt["manifest"] == first["manifest"]
    assert halt["rollback_after_ms"] >= 0 and halt["rollout"] is None
    transition(6, stage)
    assert transition(7, dict(advance, recall_at_10_bps=9300))["decision"] == "halt"
    transition(8, stage)
    live = transition(9, dict(advance, basis_points=10000))
    assert live["manifest"] == current["manifest"] and live["rollout"] is None
    transition(10, {"kind": "rollback", "release": first["id"]})
    mirror = dict(
        candidate, split="mirror", spec=other_builds[second], run=other_runs[second]
    )
    bundle = dict(stage, basis_points=10000, tables=[candidate, mirror])
    transition(
        11, dict(bundle, tables=[candidate, dict(mirror, run=runs[second])]), 409
    )
    live = transition(11, bundle)
    assert live["additional"][0]["data"]["split"] == "mirror"
    if len(nodes) > 1:
        verify_replicas(
            nodes,
            "team/private",
            reader,
            live,
            {
                "config": "default",
                "split": "mirror",
                "query": vector,
                "columns": ["id"],
                "k": 1,
            },
            [{"id": 11}],
            prewarm=True,
        )
    for member in (candidate, mirror):
        actual = write(
            "/datasets/retrieve",
            dict(
                ranking,
                release=live["id"],
                rev=second,
                split=member["split"],
                spec=member["spec"],
            ),
        )
        assert actual["rows"][0]["row"]["id"] == 4
    restored = transition(12, {"kind": "rollback", "release": first["id"]})
    merge(fixed)
    assert browser.get(base + "/pulls/1", timeout=15).json()["state"] == "merged"
    write(
        "/settings/integrations",
        {
            "kind": "rotate",
            "id": connection,
            "expected": connection,
            "credential": uid(),
        },
    )
    for node in nodes:
        assert query(node).status_code == 409
    assert browser.get(base + route, timeout=15).json() == restored

    if len(nodes) == 1:
        # Cross the grouped checkpoint boundary through real Git and Lance
        # with a short final window. The nearest row must retain its split ID.
        width, window = 4096, 255
        kind = pa.list_(pa.float32(), width)
        last = 32 * window
        values = pa.concat_arrays(
            [
                pa.repeat(pa.scalar([0.0] * width, type=kind), last),
                pa.array([[1.0] * width], type=kind),
            ]
        )
        lance.write_dataset(
            pa.table({"id": range(last + 1), "vector": values}),
            "wide.lance",
            # Keep ordinary Git fragments below the 1 MiB inline limit.
            max_rows_per_file=window // 5,
            max_rows_per_group=window // 5,
        )
        manifest(
            {
                "name": "train",
                "format": "lance",
                "path": "wide.lance",
                "table_version": "1",
            },
            3,
        )
        git("add", "wide.lance", "crab-datasets.json")
        git("commit", "-qm", "Cross a routing checkpoint")
        git("push", "-q", remote, "HEAD:refs/heads/wide", token=writer)
        params = {
            "rev": git("rev-parse", "HEAD"),
            "config": "default",
            "split": "train",
        }
        search = {
            "field": "vector",
            "dimension": width,
            "metric": "l2",
            "model": "wide",
            "revision": "r1",
            "columns": ["id"],
        }
        job = write(
            "/datasets/jobs",
            dict(params, operation="prepare_search", search=search, request_id=uid()),
        )
        step("prepare")
        status = browser.get(base + "/datasets/jobs/" + job["id"], timeout=15).json()
        assert status["state"] == "ready", status
        request = dict(
            params,
            spec=job["id"],
            query={"vector": [1] * width, "model": "wide", "revision": "r1"},
            k=1,
        )
        write("/datasets/retrieve", request, expected=422)
        hit = write("/datasets/retrieve", dict(request, nprobes=2))
        assert hit["indexed_rows"] == last + 1 and hit["lists_read"] == 2
        assert hit["rows"] == [{"row_idx": last, "distance": 0.0, "row": {"id": last}}]
        print(
            "grouped Lance build",
            hit["indexed_rows"],
            hit["lists_read"],
            file=sys.stderr,
        )


if __name__ == "__main__":
    with HTTPServer(("127.0.0.1", 0), TrustedJob) as server:
        Thread(target=server.serve_forever, daemon=True).start()
        try:
            run(json.loads(input()), server)
        finally:
            server.shutdown()
