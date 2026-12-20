#!/usr/bin/env python3
"""Exercise installed Actions media and a server binary on a disposable Linux host."""

import argparse
from contextlib import contextmanager
import hashlib
import io
import json
import os
from pathlib import Path
import platform
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
import uuid
import zipfile

from qualify_pressure import inventory


HERE = Path(__file__).resolve().parent
VERIFY = HERE.parents[3] / "crab/scripts/release/verify_actions_catalog.py"
ACTIONS = "/api/repos/team/project/actions"
WORKFLOW = ACTIONS + "/workflows/check.yml"
DOCKER = ["docker", "--host", "unix:///var/run/docker.sock"]


def ports():
    with socket.socket() as public, socket.socket() as private:
        for listener in (public, private):
            listener.bind(("127.0.0.1", 0))
        return public.getsockname()[1], private.getsockname()[1]


def wait_runtime(available):
    # The test never reconfigures a daemon. An operator controls the
    # outage on the dedicated host and the probe checks the live result.
    print("Restore runsc" if available else "Withdraw runsc", flush=True)
    deadline = time.monotonic() + (30 if available else 90)
    while time.monotonic() < deadline:
        runtimes = json.loads(subprocess.check_output([
            *DOCKER, "info", "--format", "{{json .Runtimes}}",
        ], timeout=5))
        if ("runsc" in runtimes) == available:
            return
        time.sleep(1)
    raise TimeoutError("Docker runtime registration")


def running_job():
    # Wait for a persistent exec, not just the container's idle entrypoint
    # or a short-lived lease writer. Never request command arguments.
    deadline = time.monotonic() + 60
    previous = set()
    while time.monotonic() < deadline:
        children = subprocess.check_output([
            *DOCKER, "ps", "--no-trunc", "-q", "--filter", "label=cellar.class=ActionSandbox",
        ], text=True, timeout=5).splitlines()
        if children:
            child, = children
            ids = json.loads(subprocess.check_output([
                *DOCKER, "inspect", "--format", "{{json .ExecIDs}}", child,
            ], timeout=5))
            active = set(ids or [])
            if active & previous:
                return child
            previous = active
        time.sleep(1)
    raise TimeoutError("running sandbox command")


def qualify(args, root, log):
    media = args.media.resolve()
    binary = args.binary.resolve()
    target = {"aarch64": "linux/arm64", "x86_64": "linux/amd64"}[platform.machine()]
    receipt = json.loads(subprocess.check_output([
        sys.executable, "-B", VERIFY, media, "--key", args.key,
        "--source", args.source, "--platform", target,
    ]))
    containers, networks = inventory()
    if containers:
        raise RuntimeError("use an empty dedicated Docker daemon")

    local = dict(PATH=os.environ["PATH"], HOME=str(root), TMPDIR=str(root))

    def execute(*cmd, env=local):
        return subprocess.check_output(cmd, cwd=root, stderr=log, env=env, timeout=180)

    def identity(name):
        execute("openssl", "genpkey", "-algorithm", "ED25519", "-out", name)
        return execute("openssl", "pkey", "-in", name, "-pubout", "-outform", "DER")[-32:].hex()

    endpoint = os.environ["AWS_ENDPOINT_URL_S3"]
    if not re.fullmatch(r"http://127\.0\.0\.1:\d+", endpoint):
        raise ValueError("use a dedicated loopback RustFS endpoint")
    storage = dict(local, AWS_REGION="us-east-1", AWS_ENDPOINT_URL=endpoint,
                   AWS_ENDPOINT_URL_S3=endpoint, AWS_ALLOW_HTTP="true", AWS_VIRTUAL_HOSTED_STYLE_REQUEST="false",
                   AWS_EC2_METADATA_DISABLED="true", AWS_ACCESS_KEY_ID=os.environ["AWS_ACCESS_KEY_ID"],
                   AWS_SECRET_ACCESS_KEY=os.environ["AWS_SECRET_ACCESS_KEY"])
    issuer = identity("authority.pem")
    executor = identity("executor.pem")
    execute("openssl", "pkcs8", "-topk8", "-nocrypt", "-in", "executor.pem", "-outform", "DER", "-out", "executor.der")
    execute("openssl", "req", "-x509", "-nodes", "-newkey", "ed25519", "-keyout", "ca.key",
            "-out", "ca.crt", "-subj", "/CN=Local", "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign", "-days", "1")
    execute("openssl", "req", "-new", "-newkey", "ed25519", "-nodes", "-keyout", "peer.key",
            "-out", "peer.csr", "-subj", "/CN=localhost")
    (root / "peer.ext").write_text("subjectAltName=DNS:localhost,IP:127.0.0.1\nextendedKeyUsage=serverAuth,clientAuth\n"
                                   "keyUsage=critical,digitalSignature\nauthorityKeyIdentifier=keyid,issuer\n")
    execute("openssl", "x509", "-req", "-in", "peer.csr", "-CA", "ca.crt", "-CAkey", "ca.key",
            "-CAcreateserial", "-out", "peer.crt", "-days", "1", "-extfile", "peer.ext")
    (root / "cells").mkdir()
    public, private = ports()
    origin = f"http://127.0.0.1:{public}"
    config = root / "server.toml"
    config.write_text(f"""listen = "127.0.0.1:{public}"
management_listen = "127.0.0.1:{private}"
[storage]
url = "s3://{args.bucket}/actions-{uuid.uuid4().hex}"
[cells]
durability = "object"
data_dir = {json.dumps(str(root / 'cells'))}
local_disk_limit_bytes = 34359738368
peer_advertise = "https://127.0.0.1:{private}"
peer_certificate = {json.dumps(str(root / 'peer.crt'))}
peer_private_key = {json.dumps(str(root / 'peer.key'))}
peer_ca = {json.dumps(str(root / 'ca.crt'))}
""")
    server = [binary, "--config", config]
    http = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def request(path, repository=None, data=None, *, binary=False):
        req = urllib.request.Request(origin + path)
        if data is not None:
            req.add_header("Content-Type", "application/json")
            req.add_header("X-Crab-Repository-Id", repository)
            req.data = json.dumps(data).encode()
        with http.open(req, timeout=45) as response:
            if response.status == 202 and path.endswith("/cancel"):
                return response.status
            return response.read() if binary else json.load(response)

    @contextmanager
    def serve(*, crash=False):
        process = subprocess.Popen([*server, "serve"], cwd=root, env=storage, stdout=log, stderr=log)
        try:
            deadline = time.monotonic() + 120
            while time.monotonic() < deadline:
                if process.poll() is not None:
                    raise RuntimeError("server startup failed")
                try:
                    listing = request("/api/repos?owner=team&name=project")
                    break
                except urllib.error.HTTPError:
                    raise
                except urllib.error.URLError:
                    time.sleep(0.4)
            else:
                raise TimeoutError("server startup")
            yield listing["repositories"][0]["id"]
            if crash:
                process.kill()
                assert process.wait(timeout=10) == -signal.SIGKILL
        finally:
            process.terminate()
            try:
                code = process.wait(timeout=145)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
                raise
            if code and not (crash and code == -signal.SIGKILL):
                raise RuntimeError(f"server shutdown failed ({code})")

    execute(*server, "repository", "create", "--owner", "team", "--name", "project",
            "--prefix", "team/project", env=storage)
    with serve() as repo:
        execute("git", "init", "--initial-branch=main", "--object-format=sha1", "src")
        workflow = root / "src/.github/workflows/check.yml"
        workflow.parent.mkdir(parents=True)
        workflow.write_bytes((HERE / "artifact-context.yml").read_bytes())
        git = ["git", "-C", "src"]
        execute(*git, "add", ".")
        execute(*git, "-c", "user.name=operator", "-c", "user.email=operator@example.invalid",
                "commit", "-m", "build")
        commit = execute(*git, "rev-parse", "HEAD").decode().strip()
        execute(*git, "push", origin + "/git/team/project.git", "HEAD:refs/heads/main")
        plan = request(WORKFLOW + "/plan", repo, {"event": "workflow_dispatch"})
        assert plan["matched"] and plan["commit"] == commit and plan["repository"] == repo

    approval = {k: plan[k] for k in ("commit", "repository", "owner_epoch", "plan_digest")}
    approval.update({k: receipt[k] for k in ("image", "fence_image", "catalog_sha256")})
    approval.update(profile="crab-steps-v6", executor=executor, expires_ms=int(time.time() + 900) * 1000)
    (root / "policy.json").write_text(json.dumps(approval))
    execute("openssl", "pkeyutl", "-sign", "-rawin", "-inkey", "authority.pem",
            "-in", "policy.json", "-out", "policy.sig")
    with config.open("a") as file:
        file.write(f"""[cells.actions_executor]
issuer = "{issuer}"
policy = {json.dumps(str(root / 'policy.json'))}
signature = {json.dumps(str(root / 'policy.sig'))}
signing_key = {json.dumps(str(root / 'executor.der'))}
release_key = "{receipt['release_key']}"
server_source = "{args.source}"
catalog = {json.dumps(str(media / 'catalog.json'))}
catalog_signature = {json.dumps(str(media / 'catalog.sig'))}
""")
    report = json.loads(execute(*server, "cells", "capacity", "--json", env=storage))
    print("Resident Cell limit", report["admission"]["max_active_cells"], flush=True)

    def dispatch():
        body = {"expected_commit": commit, "submission_id": str(uuid.uuid4())}
        accepted = request(WORKFLOW + "/dispatch", repo, body)
        assert accepted["execution_enabled"]
        return body, accepted, ACTIONS + "/runs/" + accepted["run"]["key"]["run"]

    def terminal(detail, timeout):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            view = request(detail)
            if view["status"] not in ("pending", "queued", "cancelling") and not view["executor_jobs"]:
                return view
            time.sleep(3)
        raise TimeoutError("workflow execution")

    since = int(time.time())
    if args.worker_loss:
        with serve(crash=True) as current:
            assert current == repo
            lost_body, lost, previous = dispatch()
            child = running_job()
            assert request(previous)["executor_jobs"] == ["build[0]"]
        # The standalone guard must stop this exact child before a
        # replacement process can reconcile the durable reservation.
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            running = subprocess.check_output([
                *DOCKER, "ps", "--no-trunc", "-q", "--filter", "id=" + child,
            ], text=True, timeout=5)
            if not running.strip():
                break
            time.sleep(0.25)
        else:
            raise TimeoutError("worker-loss guard")
        print("Guard stopped the sandbox before restart", flush=True)

    with serve() as current:
        assert current == repo
        if args.worker_loss:
            assert request(WORKFLOW + "/dispatch", repo, lost_body) == lost
            stopped = terminal(previous, 120)
            assert stopped["status"] == "cancelled" and not stopped["artifacts"]
            assert not inventory()[0]
            print("Recovered and released the previous claim", flush=True)
        if args.runtime_outage:
            wait_runtime(False)
        start = time.monotonic()
        body, accepted, detail = dispatch()
        if args.runtime_outage:
            while request(detail).get("executor_jobs") != ["build[0]"]:
                if time.monotonic() - start > 30:
                    raise TimeoutError("executor claim")
                time.sleep(1)
            # Span multiple dispatch alarms with the same lease and no provider.
            time.sleep(8)
            assert request(detail)["executor_jobs"] == ["build[0]"]
            assert not inventory()[0]
            if args.runtime_outage != "recover":
                if args.runtime_outage == "cancel":
                    assert request(detail + "/cancel", repo, {}) == 202
                stopped = terminal(detail, 120)
                assert stopped["status"] == "cancelled" and not stopped["artifacts"]
                assert not inventory()[0]
                if args.runtime_outage == "expire":
                    assert time.monotonic() - start >= 60
                print("Claim released during outage", args.runtime_outage, flush=True)
            wait_runtime(True)
            if args.runtime_outage != "recover":
                # A fresh submission must be able to use the one released slot.
                assert request(WORKFLOW + "/dispatch", repo, body) == accepted
                previous = detail
                body, accepted, detail = dispatch()
                assert detail != previous
        view = terminal(detail, 360)
        assert view["status"] == "success", view["status"]
        assert [job["state"] for job in view["jobs"]] == ["success", "success"]
        artifact, = view["artifacts"]
        path = detail + "/artifacts/" + str(artifact["id"])
        payload = request(path, binary=True)
        assert hashlib.sha256(payload).hexdigest() == artifact["sha256"]
        with zipfile.ZipFile(io.BytesIO(payload)) as archive:
            assert sorted(archive.namelist()) == ["data", "sub/note"]
            assert archive.read("data") == bytes(300000) and archive.read("sub/note") == b"artifact"

    # Cellar retains both host bridges for restart. Never prune the daemon.
    containers, retained = inventory()
    assert not containers and networks < retained and len(retained - networks) == 2
    with serve() as current:
        assert current == repo and request(WORKFLOW + "/dispatch", repo, body) == accepted
        assert request(detail)["status"] == "success"
        assert request(path, binary=True) == payload
    assert inventory() == (set(), retained)
    # On this dedicated daemon, even a short-lived duplicate would have
    # disappeared from inventory. Count provider starts across both restarts.
    starts = subprocess.check_output([
        *DOCKER, "events", "--since", str(since), "--until", str(int(time.time()) + 1),
        "--filter", "type=container", "--filter", "label=cellar.class=ActionSandbox",
        "--filter", "event=start", "--format", "{{.Actor.ID}}",
    ], text=True, timeout=10).splitlines()
    assert len(starts) == len(set(starts)) == 2 + int(args.worker_loss), starts
    print("Verified two jobs, artifact replay and bridge reuse", len(payload), "ZIP bytes")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "media", "key"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--source", required=True)
    parser.add_argument("--bucket", required=True, help="dedicated local S3 bucket name")
    fault = parser.add_mutually_exclusive_group()
    fault.add_argument("--runtime-outage", choices=("recover", "cancel", "expire"),
                       help="coordinate a live runsc registration outage on a disposable host")
    fault.add_argument("--worker-loss", action="store_true", help="kill the serving process during the first job")
    args = parser.parse_args()
    if not __debug__ or not re.fullmatch(r"[a-z0-9][a-z0-9-]{1,61}[a-z0-9]", args.bucket):
        parser.error("enable Python assertions and use a simple local bucket name")
    os.umask(0o077)
    # Keep failed host state private for diagnosis and recovery.
    root = Path(tempfile.mkdtemp(dir=os.environ["TMPDIR"])).resolve()
    try:
        with (root / "events.log").open("wb") as log:
            qualify(args, root, log)
    except BaseException:
        print("Private test state retained at", root, file=sys.stderr)
        raise
    shutil.rmtree(root)


if __name__ == "__main__":
    main()
