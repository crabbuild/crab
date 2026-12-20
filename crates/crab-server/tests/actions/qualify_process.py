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
import urllib.parse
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


def storage_online(endpoint):
    try:
        with socket.create_connection(("127.0.0.1", int(endpoint.rsplit(":", 1)[1])), timeout=1):
            return True
    except ConnectionRefusedError:
        return False


def wait_storage(endpoint, online):
    print("Restore storage" if online else "Disconnect storage", flush=True)
    deadline = time.monotonic() + (30 if online else 10)
    while time.monotonic() < deadline:
        if storage_online(endpoint) == online:
            return
        time.sleep(0.2)
    raise TimeoutError("loopback storage tunnel")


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


def boot_id():
    return Path("/proc/sys/kernel/random/boot_id").read_text().strip()


def daemon_id():
    identity = subprocess.check_output([
        *DOCKER, "info", "--format", "{{.ID}}",
    ], text=True, timeout=5).strip()
    assert identity
    return identity


def default_bridge():
    return subprocess.check_output([
        *DOCKER, "network", "inspect", "--format", "{{.Id}}", "bridge",
    ], text=True, timeout=5).strip()


def await_power_cut(root, state):
    with (root / "interrupted.json").open("x") as witness:
        json.dump(state, witness)
        witness.flush()
        os.fsync(witness.fileno())
    # Flush only the witness directory. A machine-wide sync
    # would also flush server state ahead of the power cut.
    directory = os.open(root, os.O_DIRECTORY)
    try:
        os.fsync(directory)
    finally:
        os.close(directory)
    print("Power off disposable host", root.name, flush=True)
    time.sleep(15)
    raise TimeoutError("host stayed online")


def starts_since(since):
    # Provider history catches short-lived duplicates invisible to inventory.
    return subprocess.check_output([
        *DOCKER, "events", "--since", str(since), "--until", str(int(time.time()) + 1),
        "--filter", "type=container", "--filter", "label=cellar.class=ActionSandbox",
        "--filter", "event=start", "--format", "{{.Actor.ID}}",
    ], text=True, timeout=10).splitlines()


def qualify(args, root, log):
    media = args.media.resolve()
    binary = args.binary.resolve()
    target = {"aarch64": "linux/arm64", "x86_64": "linux/amd64"}[platform.machine()]
    receipt = json.loads(subprocess.check_output([
        sys.executable, "-B", VERIFY, media, "--key", args.key,
        "--source", args.source, "--platform", target,
    ]))
    containers, networks = inventory()
    resuming = args.resume_host or args.replace_host
    if args.host_loss or resuming:
        with binary.open("rb") as stream:
            binary_digest = hashlib.file_digest(stream, "sha256").hexdigest()
    if containers and not args.resume_host:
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
    config = root / "server.toml"
    if resuming:
        state = json.loads((root / "interrupted.json").read_bytes())
        if state["boot"] == boot_id():
            raise RuntimeError("host has not rebooted")
        assert state["bucket"] == args.bucket and state["receipt"] == receipt
        assert state["config"] == hashlib.sha256(config.read_bytes()).hexdigest()
        assert state["binary"] == binary_digest
        if args.replace_host:
            # A new machine can assume this peer address only after external
            # fencing. Require independently provisioned Docker and Cellar state.
            assert daemon_id() != state["daemon"]
            assert networks.isdisjoint(state["retained"])
            assert not subprocess.check_output([*DOCKER, "volume", "ls", "-q"], timeout=5)
            assert str(root) == state["root"]
            (root / "cells").mkdir()
        else:
            assert daemon_id() == state["daemon"]
            assert not containers - {state["child"]}
            assert not subprocess.check_output([*DOCKER, "ps", "-q"], timeout=5)
            # Docker recreates its built-in bridge at boot. Both Cellar
            # networks and all other networks must retain their original IDs.
            bridge = default_bridge()
            assert bridge in networks and state["bridge"] in state["networks"]
            assert networks - {bridge} == set(state["retained"]) - {state["bridge"]}
            resumed = networks
            networks = (set(state["networks"]) - {state["bridge"]}) | {bridge}
        public = int(state["port"])
    else:
        public, private = ports()
    origin = f"http://127.0.0.1:{public}"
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
    def serve(*, crash=False, partition=False):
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
            if partition:
                # This exit must precede any termination by the harness.
                process.wait(timeout=140)
            elif crash:
                process.kill()
                process.wait(timeout=10)
        finally:
            process.terminate()
            try:
                code = process.wait(timeout=145)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
                raise
        expected = 75 if partition else -signal.SIGKILL if crash else 0
        if code != expected:
            raise RuntimeError(f"expected server exit {expected}, got {code}")

    if resuming:
        repo = state["repo"]
        lost_body, lost, previous = state["submission"]
        commit = lost_body["expected_commit"]
    else:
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

    def logs(detail, jobs):
        pages = {}
        for job in jobs:
            name = urllib.parse.quote(job["id"], safe="")
            # The fixture emits less than a page per step. Bound this
            # walk by the executor's eight steps and eight parts per step.
            for cursor in range(64):
                url = f"{detail}/jobs/{name}/logs?cursor={cursor}"
                page = request(url)
                assert page["job"] == job["id"] and page["complete"] and page["step"] is not None
                assert page["cursor"] == cursor and page["next"] == cursor + 1
                pages[url] = page
                if page["eof"]:
                    break
            else:
                raise AssertionError("missing final job log page")
        return pages

    since = state["since"] if resuming else int(time.time())
    interrupted = args.worker_loss or args.storage_partition
    if interrupted or args.host_loss:
        with serve(crash=args.worker_loss, partition=args.storage_partition) as current:
            assert current == repo
            lost_body, lost, previous = dispatch()
            child = running_job()
            assert request(previous)["executor_jobs"] == ["build[0]"]
            if args.storage_partition:
                offset = os.fstat(log.fileno()).st_size
                wait_storage(endpoint, False)
                cut = time.monotonic()
                try:
                    request(previous + "/cancel", repo, {})
                except urllib.error.HTTPError as error:
                    assert error.code in (500, 502, 503, 504), error.code
                except (urllib.error.URLError, TimeoutError, ConnectionError):
                    pass
                else:
                    raise AssertionError("offline cancellation acknowledged")
            if args.host_loss:
                # Docker's event journal does not survive a VM power cut.
                # Save the live witness and replay inputs before signalling.
                assert starts_since(since) == [child]
                active, retained = inventory()
                assert active == {child}
                assert networks < retained and len(retained - networks) == 2
                await_power_cut(root, dict(
                    boot=boot_id(), daemon=daemon_id(), bridge=default_bridge(), root=str(root),
                    repo=repo, child=child, port=public, since=since,
                    submission=[lost_body, lost, previous], networks=sorted(networks), retained=sorted(retained),
                    bucket=args.bucket, receipt=receipt, binary=binary_digest,
                    config=hashlib.sha256(config.read_bytes()).hexdigest(),
                ))
        if args.storage_partition:
            with (root / "events.log").open("rb") as events:
                events.seek(offset)
                assert any(b"node_lease_watchdog_fence" in line for line in events)
            print("Node fenced after", round(time.monotonic() - cut, 1), "seconds", flush=True)
        # Wait for the original child to stop before a replacement
        # process can reconcile the durable reservation.
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            running = subprocess.check_output([
                *DOCKER, "ps", "--no-trunc", "-q", "--filter", "id=" + child,
            ], text=True, timeout=5)
            if not running.strip():
                break
            time.sleep(0.25)
        else:
            raise TimeoutError("sandbox still running after server exit")
        print("Sandbox stopped before restart", flush=True)
        if args.storage_partition:
            # Keep the tunnel down beyond the full execution lease even
            # when the node watchdog fences the writer much earlier.
            while time.monotonic() - cut < 65:
                assert not storage_online(endpoint)
                time.sleep(1)
            assert not storage_online(endpoint)
            wait_storage(endpoint, True)

    with serve() as current:
        assert current == repo
        if interrupted or resuming:
            assert request(WORKFLOW + "/dispatch", repo, lost_body) == lost
            stopped = terminal(previous, 120)
            assert stopped["status"] == "cancelled" and not stopped["artifacts"]
            assert not inventory()[0]
            print("Recovered and released the previous claim", flush=True)
        if args.runtime_outage:
            wait_runtime(False)
        start = time.monotonic()
        body, accepted, detail = dispatch()
        if interrupted or resuming:
            assert detail != previous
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

        if args.cold_replay:
            pages = logs(detail, view["jobs"])

    # Cellar retains both host bridges for restart. Never prune the daemon.
    containers, retained = inventory()
    assert not containers and networks < retained and len(retained - networks) == 2
    if args.resume_host:
        assert retained == resumed
    if args.cold_replay:
        # Only after clean shutdown. Preserve the original for diagnosis
        # and keep the configured path (part of the Docker host identity).
        cells = root / "cells"
        cells.rename(root / "retired-cells")
        cells.mkdir()
    with serve() as current:
        assert current == repo and request(WORKFLOW + "/dispatch", repo, body) == accepted
        replay = request(detail)
        assert replay["status"] == "success"
        assert request(path, binary=True) == payload
        if args.cold_replay:
            assert replay["jobs"] == view["jobs"] and replay["artifacts"] == view["artifacts"]
            assert logs(detail, replay["jobs"]) == pages
            print("Restored completed jobs and", len(pages), "log pages into empty Cellar storage", flush=True)
    assert inventory() == (set(), retained)
    starts = starts_since(since)
    if resuming:
        assert state["child"] not in starts
    if interrupted:
        assert starts[0] == child
    assert len(starts) == len(set(starts)) == 2 + int(interrupted), starts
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
    fault.add_argument("--cold-replay", action="store_true",
                       help="restart a completed workflow with an empty local Cellar directory")
    fault.add_argument("--worker-loss", action="store_true", help="kill the serving process during the first job")
    fault.add_argument("--storage-partition", action="store_true",
                       help="coordinate withdrawal of a dedicated loopback storage tunnel")
    fault.add_argument("--host-loss", action="store_true", help="wait for an external power cut during a job")
    fault.add_argument("--resume-host", metavar="TRIAL", help="resume the printed trial after reboot")
    fault.add_argument("--replace-host", metavar="TRIAL",
                       help="resume on a clean replacement after externally fencing the lost host")
    args = parser.parse_args()
    if not __debug__ or not re.fullmatch(r"[a-z0-9][a-z0-9-]{1,61}[a-z0-9]", args.bucket):
        parser.error("enable Python assertions and use a simple local bucket name")
    os.umask(0o077)
    # Keep failed host state private for diagnosis and recovery.
    scratch = Path(os.environ["TMPDIR"]).resolve()
    trial = args.resume_host if args.resume_host is not None else args.replace_host
    if trial is not None:
        if not re.fullmatch(r"tmp[a-z0-9_]+", trial):
            parser.error("expected the trial name printed by --host-loss")
        root = scratch / trial
        if root.is_symlink() or root.stat().st_uid != os.getuid() or root.stat().st_mode & 0o077:
            parser.error("expected a private trial directory")
    else:
        root = Path(tempfile.mkdtemp(dir=scratch))
    try:
        with (root / "events.log").open("ab") as log:
            qualify(args, root, log)
    except BaseException:
        print("Private test state retained at", root, file=sys.stderr)
        raise
    if trial is None:
        shutil.rmtree(root)


if __name__ == "__main__":
    main()
