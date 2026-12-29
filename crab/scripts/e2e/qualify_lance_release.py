"""Private protected release with a real trusted runner and local CI transport."""

import base64
import hashlib
import json
import os
import subprocess
import sys
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Thread

import lancedb
import pyarrow as pa
import requests
from lancedb.index import IvfFlat

CI = Path(__file__).resolve().parents[3] / "crates/crab-server/examples/ci"


def step(command):
    print(command, flush=True)
    assert input() == "ok"


def qualify(config):
    origin = config["origin"]
    api = origin + "/api/repos/team/private"
    browser = requests.Session()
    browser.headers["Cookie"] = config["cookie"]
    csrf = browser.get(origin + "/api/session").json()["csrf"]
    browser.headers.update({"Origin": origin, "x-csrf-token": csrf})

    def issue(access):
        auth = browser.post(
            origin + "/api/git-token",
            json={"owner": "team", "repository": "private", "access": access},
        )
        auth.raise_for_status()
        step("audit")
        return auth.json()["token"]

    token, reader = issue("write"), issue("read")
    browser.headers["x-crab-repository-id"] = config["repository"]
    basic = base64.b64encode(("crab:" + token).encode()).decode()
    remote = origin + "/git/team/private.git"

    def git(*args, success=True):
        result = subprocess.run(
            ["git", *args],
            check=False,
            env=dict(
                os.environ,
                GIT_CONFIG_COUNT="1",
                GIT_CONFIG_KEY_0="http.extraHeader",
                GIT_CONFIG_VALUE_0="Authorization: Basic " + basic,
                GIT_TERMINAL_PROMPT="0",
            ),
            capture_output=True,
            text=True,
            timeout=30,
        )
        assert (result.returncode == 0) == success, args[0]
        return result.stdout.strip()

    git("init", "-q", "-b", "main")
    git("config", "user.name", "Release author")
    git("config", "user.email", "release@example.org")
    suite = (CI / "native_retrieval.json").read_bytes()
    Path(".crab").mkdir()
    Path(".crab/retrieval.json").write_bytes(suite)
    table = lancedb.connect(".").create_table(
        "items",
        data=pa.table(
            {
                "id": list(range(512)),
                "vector": pa.array(
                    [[float(i), 1] for i in range(512)], type=pa.list_(pa.float32(), 2)
                ),
            }
        ),
    )
    table.create_index("vector", config=IvfFlat(num_partitions=4))

    def snapshot(label):
        split = {
            "name": "train",
            "format": "lance",
            "path": "items.lance",
            "table_version": str(table.version),
        }
        Path("crab-datasets.json").write_text(
            json.dumps(
                {
                    "version": 3,
                    "configurations": [{"name": "default", "splits": [split]}],
                }
            )
        )
        Path("model.txt").write_text(label)
        git("add", ".")
        git("commit", "-qm", label)
        return git("rev-parse", "HEAD")

    base = snapshot("initial")
    git("push", "-q", remote, "main")
    git("switch", "-qc", "development")
    table.add([{"id": 600, "vector": [600.0, 1.0]}])
    good = snapshot("addition")
    table.delete("id = 0")
    bad = snapshot("regression")
    git("push", "-q", remote, "development")
    reports = {}
    errors = []

    class Runner(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            env = body["inputs"]
            head = env["CRAB_HEAD_SHA"]
            command = [
                sys.executable,
                "-B",
                CI / "retrieval_checks.py",
                "--server",
                origin,
                "--repository",
                "team/private",
                "--native-git",
                ".",
                "--release",
                "--confirm",
                "--base",
                env["CRAB_BASE_SHA"],
                "--candidate",
                head,
            ]
            result = subprocess.run(
                command,
                check=False,
                capture_output=True,
                text=True,
                timeout=60,
                env={
                    **os.environ,
                    **env,
                    "CRAB_ORIGIN": origin,
                    "CRAB_CI_TOKEN": ci_token,
                    "CRAB_READ_TOKEN": reader,
                    "CRAB_RETRIEVAL_POLICY_SHA256": hashlib.sha256(suite).hexdigest(),
                },
            )
            if result.returncode not in (0, 2) or not result.stdout:
                errors.append((result.returncode, result.stderr[:160]))
                self.send_error(400)
                return
            reports[head] = json.loads(result.stdout)
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            # Deliberately green even on a regression. The attested policy must win.
            self.wfile.write(
                json.dumps(
                    {
                        "dispatch_id": body["dispatch_id"],
                        "job": "release",
                        "revision": "v1",
                        "run_id": body["dispatch_id"],
                        "status": "completed",
                        "conclusion": "success",
                    }
                ).encode()
            )

    def execute(revision, source, passing):
        args = ["--promote", source] if source else ["--rollback"]
        proposal = json.loads(
            subprocess.check_output(
                [
                    sys.executable,
                    "-B",
                    CI / "lance_release.py",
                    "--base",
                    revision,
                    *args,
                ]
            )
        )
        head = proposal["candidate"]
        branch = proposal["branch"]
        git("push", "-q", remote, branch)
        git("push", "-q", remote, head + ":refs/heads/main", success=False)
        response = browser.post(
            api + "/pulls",
            json={
                "request_id": str(uuid.uuid4()),
                "title": proposal["action"],
                "body": "",
                "base_ref": "refs/heads/main",
                "head_ref": "refs/heads/" + branch,
            },
        )
        response.raise_for_status()
        url = api + "/pulls/" + str(response.json()["number"])
        deadline = time.monotonic() + 65
        while True:
            step("sweep")
            assert not errors, errors
            pull = browser.get(url).json()
            checks = pull["merge_requirements"]["checks"]
            if head in reports and checks[0]["state"] in ("success", "failure"):
                break
            assert time.monotonic() < deadline, checks[0]["state"]
            time.sleep(0.25)
        assert (checks[0]["state"] == "success") == passing
        report = reports[head]
        assert report["passed"] == passing
        assert report["release"] == {
            k: proposal[k] for k in ("action", "source", "tree")
        }
        body = {
            "request_id": str(uuid.uuid4()),
            "version": pull["version"],
            "method": "fast_forward",
            "base_oid": revision,
            "head_oid": head,
        }
        merge = browser.post(url + "/merge", json=body)
        if passing:
            merge.raise_for_status()
            browser.post(url + "/merge", json=body).raise_for_status()
        else:
            assert merge.status_code in (403, 409, 422), merge.status_code
            assert report["regressed_queries"] == ["first"]
            browser.patch(
                url, json={"version": pull["version"], "state": "closed"}
            ).raise_for_status()
        live = git("ls-remote", remote, "refs/heads/main").split()[0]
        assert live == (head if passing else revision)
        return live

    with ThreadingHTTPServer(("127.0.0.1", 0), Runner) as server:
        Thread(target=server.serve_forever, daemon=True).start()
        connection = str(uuid.uuid4())
        configured = browser.post(
            api + "/settings/integrations/configure",
            json={
                "id": connection,
                "name": "Release quality",
                "retrieval": json.loads(
                    subprocess.check_output(
                        [
                            sys.executable,
                            "-B",
                            CI / "retrieval_checks.py",
                            "--print-pin",
                            CI / "native_retrieval.json",
                        ]
                    )
                ),
                "configuration": {
                    "job": {
                        "provider": "external",
                        "label": "Trusted runner",
                        "endpoint": f"http://127.0.0.1:{server.server_port}",
                        "job": "release",
                        "revision": "v1",
                    },
                    "secret": "fixture-token",
                    "policies": ["retrieval_release"],
                },
            },
        )
        configured.raise_for_status()
        ci_token = configured.json()["ci_token"]
        browser.put(
            api + "/settings/branch-protections",
            json={
                "expected_version": 0,
                "rules": [
                    {
                        "branch": "main",
                        "required_approvals": 0,
                        "required_integrations": [connection],
                    }
                ],
            },
        ).raise_for_status()
        browser.put(
            api + "/settings/merge-methods",
            json={
                "expected_version": 0,
                "enabled": ["fast_forward"],
                "delete_head_branches": False,
            },
        ).raise_for_status()
        execute(base, bad, False)
        promoted = execute(base, good, True)
        restored = execute(promoted, None, True)
        server.shutdown()
        assert git("rev-parse", restored + "^{tree}") == git(
            "rev-parse", base + "^{tree}"
        )
        assert git("rev-parse", restored + "^") == promoted
        browser.delete(origin + "/api/git-token").raise_for_status()
        query = {
            "target": {"rev": restored, "config": "default", "split": "train"},
            "vector": [0, 1],
            "key": "id",
            "field": "vector",
            "k": 2,
        }
        denied = requests.post(
            api + "/datasets/lance/nearest",
            json=query,
            auth=("crab", reader),
            timeout=10,
        )
        assert denied.status_code == 401
        print(
            "Verified blocked regression, protected promotion, retry and forward rollback",
            file=sys.stderr,
        )


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Qualification requires assertions")
    qualify(json.loads(input()))
