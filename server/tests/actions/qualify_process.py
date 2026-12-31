#!/usr/bin/env python3
"""Exercise installed Actions media and a server binary on a disposable Linux host."""

import argparse
from collections import Counter
from contextlib import ExitStack, contextmanager, nullcontext
import hashlib
import http.client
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

from qualify_pressure import disk_pressure, inventory


HERE = Path(__file__).resolve().parent
ACTIONS = "/api/repos/team/project/actions"
WORKFLOW = ACTIONS + "/workflows/check.yml"
DOCKER = ["docker", "--host", "unix:///var/run/docker.sock"]


def long_workflow(source):
    # Keep the same log, artifact and overlap checks. Delay the producer
    # after the overlap measurement, inside the existing shell step.
    job = "  build:\n"
    ready = "          echo 'build ready'"
    if source.count(job) != 1 or source.count(ready) != 1:
        raise ValueError("expected one artifact producer")
    source = source.replace(job, job + "    timeout-minutes: 150\n")
    return source.replace(ready, "          sleep 3660\n" + ready)


def ports():
    with ExitStack() as stack:
        listeners = [stack.enter_context(socket.socket()) for _ in range(3)]
        for listener in listeners:
            listener.bind(("127.0.0.1", 0))
        return [listener.getsockname()[1] for listener in listeners]


def peer_config(text, original, replacement):
    # Only these two addresses identify the local Cellar peer. Preserve
    # public ingress, signed enrollment and the original storage selection.
    for key, scheme in (("management_listen", ""), ("peer_advertise", "https://")):
        before = f'{key} = "{scheme}127.0.0.1:{original}"'
        after = f'{key} = "{scheme}127.0.0.1:{replacement}"'
        assert before != after and text.count(before) == 1
        text = text.replace(before, after)
    return text


def idle_networks(volumes):
    containers, networks, current = inventory()
    assert not containers
    assert current == volumes, "Docker volumes changed after sandbox cleanup"
    return networks


def serving_children(supervisor):
    # Only the direct child owns the serving lease. A live parent alone
    # cannot distinguish a successful restart from a stuck lease check.
    rows = subprocess.check_output(["ps", "-eo", "ppid=,pid="], text=True, timeout=5)
    if supervisor.poll() is not None:
        raise RuntimeError("supervisor exited during recovery")
    return {int(pid) for parent, pid in map(str.split, rows.splitlines()) if int(parent) == supervisor.pid}


def wait_for_exit(supervisor, original):
    deadline = time.monotonic() + 140
    while time.monotonic() < deadline:
        children = serving_children(supervisor)
        if not children:
            return
        assert children == {original}, "supervisor replaced the server before observing its exit"
        time.sleep(0.25)
    raise TimeoutError("supervised server did not exit")


def runsc_available():
    runtimes = json.loads(subprocess.check_output([
        *DOCKER, "info", "--format", "{{json .Runtimes}}",
    ], timeout=5))
    if "runsc" not in runtimes:
        return False
    # A daemon reboot can discard the overlay even when runsc is installed.
    # Match the server watchdog before consuming a replacement's empty disk.
    args = runtimes["runsc"].get("runtimeArgs") or []
    overlays = [arg for arg in args if arg.startswith("--overlay")]
    size = re.fullmatch(r"--overlay2=root:self,size=([0-9]+)", overlays[0]) if len(overlays) == 1 else None
    if size is None or not 64 << 30 <= int(size[1]) < 1 << 64:
        raise RuntimeError("restore the runsc root overlay of at least 64 GiB in the Docker daemon")
    return True


def wait_runtime(available):
    # The test never reconfigures a daemon. An operator controls the
    # outage on the dedicated host and the probe checks the live result.
    print("Restore runsc" if available else "Withdraw runsc", flush=True)
    deadline = time.monotonic() + (30 if available else 90)
    while time.monotonic() < deadline:
        if runsc_available() == available:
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


def running_jobs(count):
    # Wait for a persistent exec, not just the container's idle command
    # or a short-lived lease writer. Never request command arguments.
    start = time.monotonic()
    deadline = start + 60
    previous = {}
    while time.monotonic() < deadline:
        children = subprocess.check_output([
            *DOCKER, "ps", "--no-trunc", "-q", "--filter", "label=cellule.class=ActionSandbox",
        ], text=True, timeout=5).splitlines()
        assert len(children) <= count
        current = {}
        for child in children:
            ids = json.loads(subprocess.check_output([
                *DOCKER, "inspect", "--format", "{{json .ExecIDs}}", child,
            ], timeout=5))
            current[child] = set(ids or [])
        if len(current) == count and all(ids & previous.get(child, set()) for child, ids in current.items()):
            elapsed = time.monotonic() - start
            if elapsed >= 60:
                break
            print(f"Observed {count} persistent sandbox execs after {elapsed:.2f}s", flush=True)
            return children
        previous = current
        time.sleep(1)
    raise TimeoutError("running sandbox command")


def wait_stopped(children, *, deadline=None):
    # All original children must stop within one shared deadline,
    # before a replacement process can reconcile their reservations.
    if deadline is None:
        deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        running = subprocess.check_output([
            *DOCKER, "ps", "--no-trunc", "-q", "--filter", "label=cellule.class=ActionSandbox",
        ], text=True, timeout=5)
        if set(children).isdisjoint(running.splitlines()) and time.monotonic() <= deadline:
            break
        time.sleep(0.25)
    else:
        raise TimeoutError("sandbox did not stop by the deadline")
    print("Stopped", len(children), "sandboxes", flush=True)


def partition_jobs(link, children, cancel):
    import qualify_api
    # Both first steps write their start time before sleeping for 80 seconds.
    # Verify the file is populated without reading workflow-controlled bytes.
    for child in children:
        subprocess.run([*DOCKER, "exec", child, "/bin/sh", "-c", "test -s /tmp/job/crab-*/output-0"],
                       check=True, timeout=5)
    with qualify_api.paused(link):
        cut = time.monotonic()
        print("Private peer link paused", flush=True)
        assert cancel() == 202
        print("Cancellation accepted during peer partition", flush=True)
        # A renewal committed just before the cut can cover at most 60s.
        # Allow five seconds for local engine signalling and observation.
        wait_stopped(children, deadline=cut + 65)
        print("Partitioned jobs stopped after", round(time.monotonic() - cut, 1), "seconds", flush=True)
        time.sleep(max(0, cut + 70 - time.monotonic()))
    print("Private peer link restored", flush=True)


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


def interrupted_children(children, parallel):
    # Docker loses its journal on reboot. The witness must cover each slot
    # exactly once before we can rule out a replay on the next boot.
    ids = set(children)
    if len(ids) != len(children) or len(ids) != (2 if parallel else 1):
        raise ValueError("interrupted sandboxes do not match the selected workflow")
    return ids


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


def sandbox_history(since):
    # A cancelled provider create can disappear before the next inventory
    # and leave no start event. Request only lifecycle events and IDs.
    lines = subprocess.check_output([
        *DOCKER, "events", "--since", str(since), "--until", str(int(time.time()) + 1),
        "--filter", "type=container", "--filter", "label=cellule.class=ActionSandbox",
        "--filter", "event=create", "--filter", "event=start", "--format", "{{.Action}} {{.Actor.ID}}",
    ], text=True, timeout=10).splitlines()
    created, started = [], []
    for line in lines:
        event, child = line.split()
        assert event in ("create", "start")
        (created if event == "create" else started).append(child)
    return created, started


def verified_starts(since):
    created, started = sandbox_history(since)
    assert Counter(created) == Counter(started), "unmatched sandbox create or start"
    return started


def object_status(url, storage):
    # Pass test credentials through stdin so the process list contains no keys.
    user = storage["AWS_ACCESS_KEY_ID"] + ":" + storage["AWS_SECRET_ACCESS_KEY"]
    code = subprocess.check_output([
        "curl", "-q", "--config", "-", "--aws-sigv4", "aws:amz:us-east-1:s3",
        "--noproxy", "*", "--globoff", "--silent", "--head", "--output", os.devnull,
        "--write-out", "%{http_code}", url,
    ], input="user = " + json.dumps(user) + "\n", text=True, timeout=10)
    if code not in ("200", "404"):
        raise RuntimeError(f"artifact storage returned HTTP {code}")
    return int(code)


def terminal(request, detail, timeout):
    deadline = time.monotonic() + timeout
    summary = "no observation"
    while time.monotonic() < deadline:
        view = request(detail)
        # Repository-only pending and cancelling replies omit executor_jobs.
        # Only the full ActionRun view can prove all claims were released.
        if view["status"] in ("pending", "cancelling"):
            summary = view["status"]
        else:
            claims = len(view["executor_jobs"])
            if view["status"] != "queued" and not claims:
                return view
            summary = f"executor claims {claims}"
        time.sleep(3)
    raise TimeoutError(f"workflow execution, last observation: {summary}")


def ended(request, detail, cancelled=False):
    # A job that loses its sandbox, runner or capacity says why. It fails, or it is
    # cancelled if no host was left to report before its lease ended.
    view = terminal(request, detail, 120)
    assert view["status"] in (["cancelled"] if cancelled else ["cancelled", "failure"]), view["status"]
    assert not view["artifacts"]
    lost = ["failure"] if cancelled else ["cancelled", "failure"]
    for job in (job["id"] for job in view["jobs"] if job["state"] in lost):
        for cursor in range(64):
            page = request(f"{detail}/jobs/{urllib.parse.quote(job, safe='')}/logs?cursor={cursor}")
            if page["eof"] or not page["step"]:
                break
        reason, = (page["step"] or page["open"])["stderr"]["lines"][-1:]
        assert reason.startswith("Error: "), reason
        print("Reported", job, reason, flush=True)
    return view


def check_rerun(original, rerun):
    assert original["key"]["attempt"] == 1
    # Only the attempt number and scheduling window advance. In particular,
    # the deadline for collecting the original Git roots must stay fixed.
    expected = dict(original, key=dict(original["key"], attempt=2))
    for field in ("queued_ms", "queue_deadline_ms", "deadline_ms"):
        expected[field] = rerun[field]
    assert rerun == expected


def qualify(args, root, log):
    if not runsc_available():
        raise RuntimeError("register runsc with a root overlay of at least 64 GiB in the Docker daemon")
    media = args.media.resolve()
    binary = args.binary.resolve()
    target = {"aarch64": "linux/arm64", "x86_64": "linux/amd64"}[platform.machine()]
    if args.installer:
        verifier = ["-I", args.installer]
    else:
        verifier = ["-B", HERE.parents[2] / "crab/scripts/release/verify_actions_catalog.py"]
    receipt = json.loads(subprocess.check_output([
        sys.executable, *verifier, media, "--key", args.key,
        "--source", args.source, "--platform", target,
    ]))
    containers, networks, volumes = inventory()
    resuming = args.resume_host or args.replace_host
    split = args.split or args.external_api
    api_identity = None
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
        previous_children = interrupted_children(state["children"], args.parallel)
        if bool(state["api"]) != args.external_api:
            raise ValueError("interrupted API placement does not match")
        if args.external_api:
            private, runner_port = state["private"], state["runner"]
        if state["boot"] == boot_id():
            raise RuntimeError("host has not rebooted")
        assert state["bucket"] == args.bucket and state["receipt"] == receipt
        assert state["config"] == hashlib.sha256(config.read_bytes()).hexdigest()
        assert state["binary"] == binary_digest
        if args.replace_host:
            # External fencing is required even when the replacement
            # advertises a different address. Both hosts have the same grant.
            assert daemon_id() != state["daemon"]
            assert networks.isdisjoint(state["retained"])
            assert not volumes
            assert str(root) == state["root"]
            if args.new_peer:
                port = next(p for p in ports() if p not in (state["port"], state["private"]))
                updated = peer_config(config.read_text(), state["private"], port)
                config = root / "replacement.toml"
                with config.open("x") as replacement:
                    replacement.write(updated)
                print("Replacing lost host with a distinct Cellar peer", flush=True)
            (root / "cells").mkdir()
        else:
            assert daemon_id() == state["daemon"]
            assert containers <= previous_children
            assert not subprocess.check_output([*DOCKER, "ps", "-q"], timeout=5)
            # Docker recreates its built-in bridge at boot. Both Cellar
            # networks and all other networks must retain their original IDs.
            bridge = default_bridge()
            assert bridge in networks and state["bridge"] in state["networks"]
            assert networks - {bridge} == set(state["retained"]) - {state["bridge"]}
            volumes = set(state["volumes"])
            resumed = networks
            networks = (set(state["networks"]) - {state["bridge"]}) | {bridge}
        public = int(state["port"])
    else:
        public, private, runner_port = ports()
    origin = f"http://127.0.0.1:{public}"
    server = [binary, "--config", config]
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def request(path, repository=None, data=None, *, binary=False, method=None):
        req = urllib.request.Request(origin + path, method=method)
        if data is not None:
            req.add_header("Content-Type", "application/json")
            req.add_header("X-Crab-Repository-Id", repository)
            req.data = json.dumps(data).encode()
        with opener.open(req, timeout=45) as response:
            if response.status == 202 and path.endswith("/cancel"):
                return response.status
            return response.read() if binary else json.load(response)

    @contextmanager
    def service(command, *, crash=False, partition=False, env=storage):
        process = subprocess.Popen(command, cwd=root, env=env, stdout=log, stderr=log)
        try:
            yield process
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

    @contextmanager
    def serve(*, initial=False, crash=False, partition=False, cold=False, separate=False, attach=False):
        nonlocal api_identity
        if args.external_api:
            import qualify_api
            previous = state["api"] if attach else None
            with qualify_api.external(root.name, (public, private, runner_port), previous=previous) as identity:
                api_identity = identity
                yield ready(None)
            return
        command = [*server, "serve"]
        if args.api_host:
            import qualify_api
            tunnel = qualify_api.connection(args.api_host, public, private, runner_port,
                                            int(endpoint.rsplit(":", 1)[1]), separate=separate)
            service_context = qualify_api.controller(
                tunnel, binary, root, storage, log, initial=initial, cold=cold,
            )
        else:
            if args.split:
                # Mask only this process's socket. Private propagation keeps the
                # host daemon accessible to the independent runner and observer.
                command = [
                    "unshare", "--mount", "--propagation", "private", "--", "sh", "-ec",
                    'mount --bind /dev/null /var/run/docker.sock; test ! -S /var/run/docker.sock; exec "$@"',
                    "sh", *command,
                ]
            service_context = service(command, crash=crash, partition=partition)
        with service_context as process:
            yield ready(process)

    def ready(process):
        deadline = time.monotonic() + 120
        while time.monotonic() < deadline:
            if process is not None and process.poll() is not None:
                raise RuntimeError("server startup failed")
            try:
                listing = request("/api/repos?owner=team&name=project")
                break
            except urllib.error.HTTPError:
                raise
            except (http.client.RemoteDisconnected, ConnectionResetError):
                # SSH accepts the local connection before the remote HTTP
                # listener binds. A dropped direct connection still fails.
                if not (args.api_host or args.external_api):
                    raise
                time.sleep(0.4)
            except urllib.error.URLError:
                time.sleep(0.4)
        else:
            raise TimeoutError("server startup")
        return listing["repositories"][0]["id"]

    def start_runner(peers, *, crash=False):
        command = [binary, "--config", root / "runner.toml"]
        process = peers.enter_context(service([*command, "runner"], crash=crash))
        deadline = time.monotonic() + 120
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise RuntimeError("private runner exited")
            try:
                execute(*command, "healthcheck", env=storage)
                break
            except subprocess.CalledProcessError:
                time.sleep(1)
        else:
            raise TimeoutError("runner readiness")
        execute(*command, "healthcheck", "--liveness", env=storage)
        print("Private runner ready alongside isolated controller", flush=True)

    if resuming:
        repo = state["repo"]
        lost_body, lost, previous = state["submission"]
        commit = lost_body["expected_commit"]
    else:
        # Only peer TLS must outlive the two-day trial. Executor approval
        # retains the normal short lifetime and is absent during collection.
        peer_days = "4" if args.wait_for_expiry else "1"
        issuer = identity("authority.pem")
        executor = identity("executor.pem")
        execute("openssl", "pkcs8", "-topk8", "-nocrypt", "-in", "executor.pem", "-outform", "DER", "-out", "executor.der")
        execute("openssl", "req", "-x509", "-nodes", "-newkey", "ed25519", "-keyout", "ca.key",
                "-out", "ca.crt", "-subj", "/CN=Local", "-addext", "basicConstraints=critical,CA:TRUE",
                "-addext", "keyUsage=critical,keyCertSign,cRLSign", "-days", peer_days)
        execute("openssl", "req", "-new", "-newkey", "ed25519", "-nodes", "-keyout", "peer.key",
                "-out", "peer.csr", "-subj", "/CN=localhost")
        (root / "peer.ext").write_text("subjectAltName=DNS:localhost,IP:127.0.0.1\nextendedKeyUsage=serverAuth,clientAuth\n"
                                       "keyUsage=critical,digitalSignature\nauthorityKeyIdentifier=keyid,issuer\n")
        execute("openssl", "x509", "-req", "-in", "peer.csr", "-CA", "ca.crt", "-CAkey", "ca.key",
                "-CAcreateserial", "-out", "peer.crt", "-days", peer_days, "-extfile", "peer.ext")
        (root / "cells").mkdir()
        prefix = f"actions-{uuid.uuid4().hex}"
        config.write_text(f"""listen = "127.0.0.1:{public}"
management_listen = "127.0.0.1:{private}"
[storage]
url = "s3://{args.bucket}/{prefix}"
[cells]
durability = "bucket"
data_dir = {json.dumps(str(root / 'cells'))}
local_disk_limit_bytes = 34359738368
peer_advertise = "https://127.0.0.1:{private}"
peer_certificate = {json.dumps(str(root / 'peer.crt'))}
peer_private_key = {json.dumps(str(root / 'peer.key'))}
peer_ca = {json.dumps(str(root / 'ca.crt'))}
""")
        # Check the binary before creating a repository or publishing a ref.
        # The independently supplied source already matched the signed catalog.
        runtime = json.loads(execute(*server, "cells", "runtime"))
        if runtime["build"]["source_revision"] != args.source:
            raise RuntimeError("crab-server build revision does not match the signed Actions catalog")
        execute(*server, "repository", "create", "--owner", "team", "--name", "project",
                "--prefix", "team/project", env=storage)
        with serve(initial=True) as repo:
            execute("git", "init", "--initial-branch=main", "--object-format=sha1", "src")
            workflow = root / "src/.github/workflows/check.yml"
            workflow.parent.mkdir(parents=True)
            fixture = "parallel.yml" if args.parallel else "artifact-context.yml"
            if args.rerun:
                fixture = "artifact-rerun.yml"
                (root / "src/message").write_text("captured")
            source = (HERE / fixture).read_text()
            workflow.write_text(long_workflow(source) if args.long_job else source)
            git = ["git", "-C", "src", "-c", "user.name=operator", "-c", "user.email=operator@example.invalid"]
            execute(*git, "add", ".")
            execute(*git, "commit", "-m", "build")
            commit = execute(*git, "rev-parse", "HEAD").decode().strip()
            execute(*git, "push", origin + "/git/team/project.git", "HEAD:refs/heads/main")
            plan = request(WORKFLOW + "/plan", repo, {"event": "workflow_dispatch"})
            assert plan["matched"] and plan["commit"] == commit and plan["repository"] == repo

        approval = {k: plan[k] for k in ("commit", "repository", "owner_epoch", "plan_digest")}
        approval.update({k: receipt[k] for k in ("image", "fence_image", "catalog_sha256")})
        approved = ["attempt 1", "attempt 2"] if args.rerun else ["build ready"]
        approval.update(profile="crab-steps-v8", executor=executor, log_lines=approved,
                        expires_ms=int(time.time() + (4800 if args.long_job else 900)) * 1000)
        if args.parallel:
            approval["slots"] = 2
        (root / "approvals").mkdir()
        (root / "approvals/policy.json").write_text(json.dumps(approval))
        execute("openssl", "pkeyutl", "-sign", "-rawin", "-inkey", "authority.pem",
                "-in", "approvals/policy.json", "-out", "approvals/policy.sig")
        if args.wait_for_expiry:
            controller = config.read_text()
        with config.open("a") as file:
            file.write(f"""[cells.actions_executor]
issuer = "{issuer}"
approvals = {json.dumps(str(root / 'approvals'))}
signing_key = {json.dumps(str(root / 'executor.der'))}
release_key = "{receipt['release_key']}"
server_source = "{args.source}"
catalog = {json.dumps(str(media / 'catalog.json'))}
catalog_signature = {json.dumps(str(media / 'catalog.sig'))}
""")
            if args.parallel:
                file.write("slots = 2\n")
    if split:
        # Keep the public address occupied by the controller. The runner
        # needs only its own peer address and local data directory.
        runner_cells = root / "runner-cells"
        runner_cells.mkdir()
        placement = 'placement = "remote"\n'
        runner = peer_config(config.read_text(), private, runner_port)
        if resuming:
            # Only the API config survives disk loss. Its placement must
            # stay remote while the regenerated runner owns the engine.
            assert runner.endswith(placement)
            runner = runner.removesuffix(placement)
        else:
            with config.open("a") as file:
                file.write(placement)
        (root / "runner.toml").write_text(runner.replace(json.dumps(str(root / "cells")), json.dumps(str(runner_cells))))
    report = json.loads(execute(*server, "cells", "capacity", "--json", env=storage))
    assert report["admission"]["actions_slots"] == (0 if split else 2 if args.parallel else 1)
    expected_jobs = {"build[0]", "check[0]"}
    if args.parallel:
        expected_jobs.add("verify[0]")
    print("Resident Cell limit", report["admission"]["max_active_cells"], flush=True)

    def dispatch():
        body = {"expected_commit": commit, "submission_id": str(uuid.uuid4())}
        accepted = request(WORKFLOW + "/dispatch", repo, body)
        assert accepted["execution_enabled"]
        return body, accepted, ACTIONS + "/runs/" + accepted["run"]["key"]["run"]

    expected = {"build[0]", "check[0]"} if args.parallel else {"build[0]"}

    def active_jobs(detail):
        try:
            children = running_jobs(len(expected))
        except TimeoutError:
            # Keep the startup failure even if Docker stopped responding.
            try:
                created, started = sandbox_history(since)
                print("Trial sandbox creates", len(created), "starts", len(started),
                      "never started", len(set(created) - set(started)), flush=True)
            except (OSError, subprocess.SubprocessError):
                print("Sandbox history unavailable", flush=True)
            raise
        assert set(request(detail)["executor_jobs"]) == expected
        return children

    def logs(detail, jobs, attempt):
        pages = {}
        assert {job["id"] for job in jobs} == expected_jobs
        deadline = time.monotonic() + 30
        # The retained checkout precedes the step producing three pages.
        index = 1 if args.rerun else 0
        marker = f"attempt {attempt}" if args.rerun else "build ready"
        for job in jobs:
            name = urllib.parse.quote(job["id"], safe="")
            # Terminal delivery can precede acknowledgement of the retention deadline.
            for cursor in range(64):
                url = f"{detail}/jobs/{name}/logs?cursor={cursor}"
                if args.rerun:
                    url += f"&attempt={attempt}"
                page = request(url)
                while page["expires_ms"] is None:
                    if time.monotonic() >= deadline:
                        raise TimeoutError("log retention deadline")
                    time.sleep(1)
                    page = request(url)
                assert page["job"] == job["id"] and page["complete"] and page["step"] is not None
                assert page["cursor"] == cursor and page["next"] == cursor + 1
                if args.rerun and job["id"] == "build[0]" and cursor == 0:
                    # Git index-pack prints the pack ID before the shell runs.
                    assert page["step"]["index"] == 0
                    assert page["step"]["stdout"]["lines"] == ["[redacted]"]
                part = cursor - index
                if job["id"] == "build[0]" and 0 <= part < 3:
                    step = page["step"]
                    assert step["index"] == index and step["part"] == part
                    assert step["partial"] == (part < 2)
                    expected = ["[redacted]"] * 256 if part < 2 else [marker]
                    assert step["stdout"]["lines"] == expected
                pages[url] = page
                if page["eof"]:
                    break
            else:
                raise AssertionError("missing final job log page")
        # The default artifact fixture also executes the offline setup-node action.
        assert len(pages) == (8 if args.parallel or args.rerun else 9)
        return pages

    def completed(detail, run):
        attempt = run["key"]["attempt"]
        view = terminal(request, detail, 4200 if args.long_job else 360)
        assert view["status"] == "success", view["status"]
        assert view["run"] == run and run["commit"] == commit
        assert [job["state"] for job in view["jobs"]] == ["success"] * len(expected_jobs)
        artifact, = view["artifacts"]
        path = detail + "/artifacts/" + str(artifact["id"])
        if args.rerun:
            assert artifact["name"] == "bundle"
            created = artifact["expires_ms"] - attempt * 86_400_000
            assert since * 1000 <= created <= time.time_ns() // 1_000_000
            path += f"?attempt={attempt}"
        payload = request(path, binary=True)
        assert hashlib.sha256(payload).hexdigest() == artifact["sha256"]
        with zipfile.ZipFile(io.BytesIO(payload)) as archive:
            assert sorted(archive.namelist()) == ["data", "sub/note"]
            note = f"captured-{attempt}".encode() if args.rerun else b"artifact"
            assert archive.read("data") == bytes(300000) and archive.read("sub/note") == note
        return view, path, payload, logs(detail, view["jobs"], attempt)

    since = state["since"] if resuming else int(time.time())
    lost_children = []
    fenced = args.storage_partition or args.renewal_faults
    interrupted = args.worker_loss or fenced
    # Keep pressure active while both service generations drain. Release it
    # before the independent clean restart used to verify retained results.
    pressure = disk_pressure() if args.recovery_pressure else nullcontext()
    with pressure, ExitStack() as services, ExitStack() as peers:
        supervisor = None
        if interrupted or args.host_loss:
            if args.supervise or args.renewal_faults:
                env = storage
                if args.renewal_faults:
                    import qualify_renewal
                    renewal, proxy = services.enter_context(qualify_renewal.faults(endpoint))
                    env = dict(storage, AWS_ENDPOINT_URL=proxy, AWS_ENDPOINT_URL_S3=proxy)
                supervisor = services.enter_context(service([*server, "supervise"], env=env))
                first = nullcontext(ready(supervisor))
                original, = serving_children(supervisor)
            else:
                first = serve(crash=args.worker_loss, partition=args.storage_partition)
            with first as current:
                assert current == repo
                with disk_pressure() if args.startup_pressure else nullcontext():
                    lost_body, lost, previous = dispatch()
                    if args.external_api:
                        start_runner(peers)
                    lost_children = active_jobs(previous)
                if fenced:
                    offset = os.fstat(log.fileno()).st_size
                if args.renewal_faults:
                    cut = time.monotonic()
                    renewal.interrupt()
                if args.storage_partition:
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
                    children = interrupted_children(lost_children, args.parallel)
                    assert Counter(verified_starts(since)) == Counter(lost_children)
                    active, retained, _ = inventory()
                    assert active == children
                    assert networks < retained and len(retained - networks) == 2
                    await_power_cut(root, dict(
                        boot=boot_id(), daemon=daemon_id(), bridge=default_bridge(), root=str(root),
                        repo=repo, children=sorted(children), port=public, private=private, since=since,
                        api=api_identity, runner=runner_port,
                        submission=[lost_body, lost, previous], networks=sorted(networks), retained=sorted(retained),
                        bucket=args.bucket, receipt=receipt, binary=binary_digest, volumes=sorted(volumes),
                        config=hashlib.sha256(config.read_bytes()).hexdigest(),
                    ))
            if fenced:
                if supervisor:
                    wait_for_exit(supervisor, original)
                with (root / "events.log").open("rb") as events:
                    events.seek(offset)
                    assert any(b"node_lease_watchdog_fence" in line for line in events)
                print("Node fenced after", round(time.monotonic() - cut, 1), "seconds", flush=True)
            wait_stopped(lost_children)
            if args.storage_partition:
                # Keep the tunnel down beyond the full execution lease even
                # when the node watchdog fences the writer much earlier.
                while time.monotonic() - cut < 65:
                    assert not storage_online(endpoint)
                    if args.supervise:
                        assert not serving_children(supervisor)
                    time.sleep(1)
                assert not storage_online(endpoint)
                wait_storage(endpoint, True)

        separate = args.split == "partition"
        if separate:
            import qualify_api
            link = services.enter_context(qualify_api.peer_link(args.api_host, private, runner_port, log))
        if supervisor:
            current = ready(supervisor)
            replacement, = serving_children(supervisor)
            assert replacement != original
            print("Supervisor restarted the serving process", flush=True)
            if args.renewal_faults:
                renewal.deliver()
        else:
            current = services.enter_context(serve(separate=separate, attach=args.external_api))
            if args.external_api:
                # The API retained the original claims. Let the replacement
                # reconcile them before issuing any fresh dispatch.
                start_runner(peers)
        assert current == repo
        if interrupted or resuming:
            # Separate the outage and startup from the actual recovery
            # reads, replacement run and completed-run replay.
            recovery_offset = os.fstat(log.fileno()).st_size
            assert request(WORKFLOW + "/dispatch", repo, lost_body) == lost
            ended(request, previous)
            idle_networks(volumes)
            if resuming:
                assert not verified_starts(since), "a sandbox started before the fresh dispatch"
            print("Recovered and released the previous claim", flush=True)
        if args.runtime_outage:
            wait_runtime(False)
        start = time.monotonic()
        with disk_pressure() if args.startup_pressure else nullcontext():
            body, accepted, detail = dispatch()
            if (args.parallel and not args.split) or args.renewal_faults:
                active_jobs(detail)
                if args.parallel:
                    print("Two sandbox commands running concurrently", flush=True)
        if args.renewal_faults:
            renewal.lose_reply()
            assert serving_children(supervisor) == {replacement}
        if interrupted or resuming:
            assert detail != previous
        if args.runtime_outage or args.split:
            while set(request(detail).get("executor_jobs", [])) != expected:
                if time.monotonic() - start > 30:
                    raise TimeoutError("executor claim")
                time.sleep(1)
            # Span multiple dispatch alarms with the same lease and no provider.
            time.sleep(8)
            assert set(request(detail)["executor_jobs"]) == expected
            idle_networks(volumes)
        if args.split:
            assert not verified_starts(since)
            print("Controller held the original claim without an engine", flush=True)
            start_runner(peers, crash=args.split == "restart")
            if args.split in ("cancel", "restart", "partition"):
                lost_children = active_jobs(detail)
                if separate:
                    partition_jobs(link, lost_children, lambda: request(detail + "/cancel", repo, {}))
                elif args.split == "cancel":
                    assert request(detail + "/cancel", repo, {}) == 202
                else:
                    # Only the runner dies. The API and its claim survive.
                    peers.close()
                    wait_stopped(lost_children)
                    time.sleep(12)  # Let the lost node's ten-second serving lease expire.
                    start_runner(peers)
                ended(request, detail, cancelled=args.split != "restart")
                idle_networks(volumes)
                print("Split claim released", args.split, flush=True)
        if args.runtime_outage:
            if args.runtime_outage != "recover":
                if args.runtime_outage == "cancel":
                    assert request(detail + "/cancel", repo, {}) == 202
                ended(request, detail, cancelled=args.runtime_outage == "cancel")
                idle_networks(volumes)
                if args.runtime_outage == "expire":
                    # The server reports missing capacity ten seconds before
                    # the lease of the job runs out.
                    assert time.monotonic() - start >= 45
                print("Claim released during outage", args.runtime_outage, flush=True)
            wait_runtime(True)
        if args.runtime_outage in ("expire", "cancel") or args.split in ("cancel", "restart", "partition"):
            # The replacement must be able to use every released slot.
            assert request(WORKFLOW + "/dispatch", repo, body) == accepted
            previous = detail
            body, accepted, detail = dispatch()
            assert detail != previous
        results = [completed(detail, accepted["run"])]
        if args.long_job:
            elapsed = time.monotonic() - start
            assert elapsed >= 3660, elapsed
            print("Long build completed after", int(elapsed), "seconds", flush=True)
        if args.rerun:
            # Replace the sole branch with an unrelated root. A fast-forward
            # would leave the approved commit reachable through normal history.
            (root / "src/message").write_text("moved")
            execute(*git, "add", "message")
            tree = execute(*git, "write-tree").decode().strip()
            moved = execute(*git, "commit-tree", tree, "-m", "replace main").decode().strip()
            rule = dict(id=str(uuid.uuid4()), name="Allow fixture branch replacement",
                        target="branch", enforcement="active", include=["main"], exclude=[],
                        restrict_creations=False, restrict_deletions=False, require_pull_request=False,
                        required_approvals=0, required_code_owner_reviews=False, required_checks=[],
                        required_integrations=[], force_pushes="allow")
            request("/api/repos/team/project/rulesets", repo,
                    {"expected_version": 0, "rulesets": [rule]}, method="PUT")
            remote = origin + "/git/team/project.git"
            lease = f"--force-with-lease=refs/heads/main:{commit}"
            execute(*git, "push", lease, remote, f"{moved}:refs/heads/main")
            published = execute(*git, "ls-remote", "--heads", "--tags", remote).decode().split()
            assert published == [moved, "refs/heads/main"] and moved != commit

    # Cellar retains both host bridges for restart. Never prune the daemon.
    retained = idle_networks(volumes)
    assert networks < retained and len(retained - networks) == 2
    if args.resume_host:
        assert retained == resumed

    @contextmanager
    def restarted_server():
        if args.cold_replay:
            # Only after clean shutdown. Keep the configured path because
            # it participates in the Docker host identity.
            previous = Path(tempfile.mkdtemp(dir=root))
            directories = ["cells", "runner-cells"] if args.split else ["cells"]
            for name in directories:
                (root / name).rename(previous / name)
                (root / name).mkdir()
            print("Empty Cellar directories", *directories, flush=True)
        with serve(cold=args.cold_replay) as current:
            assert current == repo and request(WORKFLOW + "/dispatch", repo, body) == accepted
            yield
        assert idle_networks(volumes) == retained

    def rejected(status, path, data=None):
        try:
            request(path, repo, data, binary=True)
        except urllib.error.HTTPError as error:
            with error:
                assert error.code == status, (path, error.code)
        else:
            raise AssertionError(f"expected HTTP {status} for {path}")

    if args.rerun:
        with restarted_server(), ExitStack() as peers:
            if args.split:
                start_runner(peers)
            plan = request(WORKFLOW + "/plan", repo, {"event": "workflow_dispatch"})
            assert plan["commit"] == moved
            retry = {"expected_attempt": 1, "submission_id": str(uuid.uuid4())}
            next_run = request(detail + "/rerun", repo, retry)
            assert next_run["execution_enabled"] and request(detail + "/rerun", repo, retry) == next_run
            check_rerun(accepted["run"], next_run["run"])
            # A delayed cancellation from the original tab must never stop the new jobs.
            rejected(409, detail + "/cancel", {})
            results.append(completed(detail, next_run["run"]))
            print("Verified retained checkout after branch movement", flush=True)

    with restarted_server():
        if args.rerun:
            assert request(detail + "/rerun", repo, retry) == next_run
            assert request(detail)["run"] == next_run["run"]
        for attempt, (view, path, payload, pages) in enumerate(results, 1):
            replay = request(f"{detail}?attempt={attempt}" if args.rerun else detail)
            assert replay["status"] == "success" and replay["run"] == view["run"]
            assert request(path, binary=True) == payload
            if args.rerun:
                wrong = 2 if attempt == 1 else 1
                other = path.partition("?")[0] + f"?attempt={wrong}"
                rejected(404, other)
            assert replay["jobs"] == view["jobs"] and replay["artifacts"] == view["artifacts"]
            assert logs(detail, replay["jobs"], attempt) == pages
            print("Restored completed jobs and", len(pages), "log pages after restart", flush=True)

    if args.wait_for_expiry:
        # The issuer approval and catalog will expire during the outage.
        # Collection must recover from the ledger without executor credentials.
        config.write_text(controller)
        for key in ("executor.der", "executor.pem", "authority.pem"):
            (root / key).unlink()
        base = f"{endpoint}/{args.bucket}/{prefix}/team/project/actions/artifacts/v1"
        objects = []
        for view, _, _, _ in results:
            key = view["run"]["key"]
            record, = view["artifacts"]
            url = f"{base}/{repo}/{key['run']}/{key['attempt']}/{record['id']}"
            assert object_status(url, storage) == 200
            objects.append((record["expires_ms"], url))

        for expired, (until, url) in enumerate(objects, 1):
            print("Awaiting artifact expiry", expired, until, flush=True)
            while time.time_ns() // 1_000_000 <= until:
                time.sleep(5)
            with restarted_server():
                for attempt, (view, path, payload, pages) in enumerate(results, 1):
                    replay = request(f"{detail}?attempt={attempt}")
                    assert replay["status"] == "success" and replay["jobs"] == view["jobs"]
                    if attempt <= expired:
                        assert not replay["artifacts"]
                        rejected(404, path)
                    else:
                        assert replay["artifacts"] == view["artifacts"]
                        assert request(path, binary=True) == payload
                    assert logs(detail, replay["jobs"], attempt) == pages
                deadline = time.monotonic() + 120
                while object_status(url, storage) == 200:
                    if time.monotonic() >= deadline:
                        raise TimeoutError("expired artifact still in storage")
                    time.sleep(2)
                for attempt, (_, target) in enumerate(objects, 1):
                    assert object_status(target, storage) == (404 if attempt <= expired else 200)
                print("Verified artifact collection through attempt", expired, flush=True)

    starts = verified_starts(since)
    if resuming:
        assert previous_children.isdisjoint(starts)
    jobs = len(expected_jobs) * len(results)
    assert len(starts) == len(set(starts)) == jobs + len(lost_children), starts
    assert set(starts[:len(lost_children)]) == set(lost_children)
    if interrupted or resuming:
        with (root / "events.log").open("rb") as events:
            events.seek(recovery_offset)
            print("Cell ingress failures after restart", ingress_failures(events), flush=True)
    print("Verified", jobs, "jobs, artifact replay and bridge reuse",
          sum(len(payload) for _, _, payload, _ in results), "ZIP bytes")


def ingress_failures(events):
    # A successful request can include a lost Cell response. Retain only
    # numeric counts from the diagnostic, never raw provider or job output.
    counts = Counter()
    for line in events:
        if b"cell_ingress_unavailable" not in line:
            continue
        line = re.sub(rb"\x1b\[[0-9;]*m", b"", line)
        if b'event="cell_ingress_unavailable"' not in line:
            continue
        counts["total"] += 1
        for field in (b"replay", b"overloaded", b"retry_after"):
            if field + b"=true" in line:
                counts[field.decode()] += 1
        for name in (b"Repository", b"ActionRun"):
            if b'class="' + name + b'"' in line:
                counts[name.decode()] += 1
    return dict(counts)


def options(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "media", "key"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--installer", type=Path, help="independently authenticated crab-actions.pyz")
    parser.add_argument("--source", required=True)
    parser.add_argument("--bucket", required=True, help="dedicated local S3 bucket name")
    fault = parser.add_mutually_exclusive_group()
    fault.add_argument("--long-job", action="store_true",
                       help="run a 61-minute step on one slot or alongside --parallel")
    fault.add_argument("--runtime-outage", choices=("recover", "cancel", "expire"),
                       help="coordinate a live runsc registration outage on a disposable host")
    fault.add_argument("--split", choices=("late", "cancel", "restart", "partition"),
                       help="serve without the Docker socket and run a private runner (local API requires mount namespaces)")
    parser.add_argument("--api-host", help="run the split HTTP service on a separate disposable host via pinned SSH")
    parser.add_argument("--rerun", action="store_true",
                        help="move the branch, rerun the retained commit and replay both attempts on restart")
    parser.add_argument("--wait-for-expiry", action="store_true",
                        help="wait for both artifact deadlines with --rerun --cold-replay (two days)")
    parser.add_argument("--parallel", action="store_true",
                        help="prove two signed slots overlap through lease renewal and a downstream job")
    pressure = parser.add_mutually_exclusive_group()
    pressure.add_argument("--startup-pressure", action="store_true",
                          help="run a bounded scratch writer during parallel dispatch until both commands start")
    pressure.add_argument("--recovery-pressure", action="store_true",
                          help="keep the bounded scratch writer running across interruption, recovery and shutdown")
    parser.add_argument("--cold-replay", action="store_true",
                        help="restart completed jobs with empty local Cellar directories on both roles")
    fault.add_argument("--worker-loss", action="store_true", help="kill the serving process during the first job")
    fault.add_argument("--storage-partition", action="store_true",
                       help="coordinate withdrawal of a dedicated loopback storage tunnel")
    fault.add_argument("--renewal-faults", action="store_true",
                       help="delay a node renewal across supervised takeover, then lose a committed reply")
    parser.add_argument("--supervise", action="store_true",
                        help="require autonomous serving-process recovery during --storage-partition")
    fault.add_argument("--host-loss", action="store_true", help="wait for an external power cut during a job")
    fault.add_argument("--resume-host", metavar="TRIAL", help="resume the printed trial after reboot")
    fault.add_argument("--replace-host", metavar="TRIAL",
                       help="resume on a clean replacement after externally fencing the lost host")
    parser.add_argument("--external-api", action="store_true",
                        help="keep an independently supervised API live across runner disk loss")
    parser.add_argument("--new-peer", action="store_true",
                        help="give the fenced host's replacement a different Cellar address")
    args = parser.parse_args(argv)
    if args.api_host is not None and (not args.split or not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9.-]*", args.api_host)):
        parser.error("--api-host requires --split and a private SSH host alias")
    if args.supervise and not args.storage_partition:
        parser.error("--supervise requires --storage-partition")
    if args.external_api and (not (args.host_loss or args.replace_host) or args.new_peer):
        parser.error("--external-api requires --host-loss or --replace-host with the same peer")
    if args.new_peer and not args.replace_host:
        parser.error("--new-peer requires --replace-host")
    for trial in (args.resume_host, args.replace_host):
        if trial is not None and not re.fullmatch(r"tmp[a-z0-9_]+", trial):
            parser.error("expected the trial name printed by --host-loss")
    if args.wait_for_expiry and not (args.rerun and args.cold_replay):
        parser.error("--wait-for-expiry requires --rerun --cold-replay")
    if args.long_job and args.rerun:
        parser.error("--long-job requires the single-attempt artifact workflow")
    if args.rerun and args.parallel:
        parser.error("--rerun and --parallel select different workflows")
    if (args.rerun or args.cold_replay) and (args.split not in (None, "late") or any((
            args.runtime_outage, args.worker_loss, args.storage_partition, args.renewal_faults,
            args.host_loss, args.resume_host, args.replace_host))):
        parser.error("--rerun and --cold-replay require clean shutdown with combined execution or --split late")
    if args.recovery_pressure and not (args.worker_loss or args.storage_partition or args.renewal_faults):
        parser.error("--recovery-pressure requires --worker-loss, --storage-partition or --renewal-faults")
    if args.startup_pressure and not args.parallel:
        parser.error("--startup-pressure requires --parallel")
    if args.split == "partition" and not (args.api_host and args.parallel):
        parser.error("--split partition requires --api-host and --parallel")
    if args.parallel and (args.runtime_outage or args.split not in (None, "partition")):
        parser.error("--parallel requires combined execution or --split partition")
    if args.startup_pressure and args.split:
        parser.error("--startup-pressure requires combined execution")
    if not __debug__ or not re.fullmatch(r"[a-z0-9][a-z0-9-]{1,61}[a-z0-9]", args.bucket):
        parser.error("enable Python assertions and use a simple local bucket name")
    return args


def main():
    args = options(sys.argv[1:])
    os.umask(0o077)
    # Keep failed host state private for diagnosis and recovery.
    scratch = Path(os.environ["TMPDIR"]).resolve()
    trial = args.resume_host if args.resume_host is not None else args.replace_host
    if trial is not None:
        root = scratch / trial
        if root.is_symlink() or not root.is_dir() or root.stat().st_uid != os.getuid() or root.stat().st_mode & 0o077:
            raise SystemExit("expected a private trial directory")
    else:
        root = Path(tempfile.mkdtemp(dir=scratch))
    try:
        with (root / "events.log").open("a+b") as log:
            offset = log.tell()
            try:
                qualify(args, root, log)
            finally:
                log.seek(offset)
                print("Cell ingress failures", ingress_failures(log), flush=True)
    except BaseException:
        print("Private test state retained at", root, file=sys.stderr)
        raise
    if trial is None:
        shutil.rmtree(root)


if __name__ == "__main__":
    main()
