"""Operate the HTTP role on a separate disposable Linux host over pinned SSH."""

import base64
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import select
import shlex
import signal
import subprocess
import sys
import tempfile
import tomllib


TLS = ("ca.crt", "peer.crt", "peer.key")
GRANT = ("executor.der", "approvals/policy.json", "approvals/policy.sig")
BOOT = Path("/proc/sys/kernel/random/boot_id")


def deployment(root):
    # The remote process receives the peer identity and the approved
    # executor key. Keep CA and issuer keys, source and Cellar data local.
    files = ("server.toml", *TLS)
    cells = tomllib.loads((root / "server.toml").read_text())["cells"]
    if "actions_executor" in cells:
        if cells["actions_executor"].get("placement") != "remote":
            raise ValueError("expected remote placement for the API")
        files += GRANT
    return {name: base64.b64encode((root / name).read_bytes()).decode() for name in files}


def ssh(host, forwards):
    command = [
        "ssh", "-T", "-S", "none", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes",
        "-o", "ExitOnForwardFailure=yes", "-o", "ConnectTimeout=10", "-o", "ForwardAgent=no",
    ]
    for direction, port in forwards:
        command.extend((direction, f"127.0.0.1:{port}:127.0.0.1:{port}"))
    return [*command, "--", host, shlex.join(["python3", "-I", "-u", str(Path(__file__).resolve())])]


def connection(host, public, private, runner, storage, *, separate=False):
    forwards = [("-L", public), ("-R", storage)]
    if not separate:
        forwards[1:1] = [("-L", private), ("-R", runner)]
    return ssh(host, forwards)


def peer_link(host, private, runner, log):
    # Isolate the two mTLS directions from public HTTP, S3 and the SSH
    # stream supervising the API. Only this forwarding process may pause.
    command = ssh(host, [("-L", private), ("-R", runner)])
    return transport(command, log, None)


@contextmanager
def paused(link):
    link.send_signal(signal.SIGSTOP)
    _, status = os.waitpid(link.pid, os.WUNTRACED)
    if not os.WIFSTOPPED(status):
        # waitpid already reaped this process. Never signal a reused PID.
        link.returncode = os.waitstatus_to_exitcode(status)
        raise RuntimeError("private peer forwarding exited before the cut")
    try:
        if os.WSTOPSIG(status) != signal.SIGSTOP:
            raise RuntimeError("private peer forwarding did not pause")
        yield
    finally:
        link.send_signal(signal.SIGCONT)
    if link.poll() is not None:
        raise RuntimeError("lost private peer forwarding")


@contextmanager
def external(trial, ports, *, previous=None):
    # The API owner and its storage connection must survive runner power
    # loss. Only exchange the phase, ports and API process identity here.
    action = "Attach" if previous else "Start"
    print(action, "external API", trial, *ports, flush=True)
    if not select.select([sys.stdin], [], [], 120)[0]:
        raise TimeoutError("external API readiness")
    identity = sys.stdin.readline(128).strip()
    if len(identity) != 64 or any(c not in "0123456789abcdef" for c in identity):
        raise RuntimeError("expected external API process digest")
    if previous and previous != identity:
        raise RuntimeError("external API restarted during runner loss")
    yield identity
    print("Stop external API", trial, flush=True)
    if not select.select([sys.stdin], [], [], 160)[0] or sys.stdin.readline(16) != "stopped\n":
        raise RuntimeError("external API shutdown not confirmed")


@contextmanager
def controller(command, binary, root, storage, log, *, initial, cold):
    with binary.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    request = dict(root=str(root), binary=str(binary), digest=digest, boot=BOOT.read_text().strip(),
                   files=deployment(root), initial=initial, cold=cold, storage=storage)
    with transport(command, log, request) as process:
        print("Separate API host verified without Docker socket", flush=True)
        yield process


@contextmanager
def transport(command, log, request):
    # EOF stops either the remote API or its separate peer forwarder.
    # Credentials travel on stdin and never enter process arguments.
    role = "controller" if request else "peer link"
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log,
                          env={"PATH": os.environ["PATH"]}) as process:
        try:
            process.stdin.write(json.dumps(request).encode() + b"\n")
            process.stdin.flush()
            if not select.select([process.stdout], [], [], 60)[0] or process.stdout.readline() != b"ready\n":
                raise RuntimeError(f"remote {role} setup failed")
            yield process
        finally:
            process.stdin.close()
            try:
                code = process.wait(timeout=155 if request else 15)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
                raise
        if code:
            raise RuntimeError(f"remote {role} exited with {code}")


def serve(request):
    if request["boot"] == BOOT.read_text().strip() or os.path.lexists("/var/run/docker.sock"):
        raise RuntimeError("expected another boot without a Docker socket")
    binary = Path(request["binary"])
    with binary.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != request["digest"]:
            raise RuntimeError("controller binary mismatch")
    root = Path(request["root"])
    cells = root / "cells"
    if request["initial"]:
        # A shared scratch mount would let the controller reuse runner state.
        root.mkdir()
        cells.mkdir()
    if root.is_symlink() or root.stat().st_uid != os.getuid() or root.stat().st_mode & 0o077:
        raise RuntimeError("expected a private controller trial directory")
    if cells.is_symlink() or not cells.is_dir() or (root / "events.log").exists():
        raise RuntimeError("expected independent controller storage")
    if request["cold"]:
        cells.rename(Path(tempfile.mkdtemp(dir=root)) / "cells")
        cells.mkdir()
    with tempfile.TemporaryDirectory(dir=root) as stage:
        stage = Path(stage)
        files = request["files"]
        (stage / "approvals").mkdir()
        for name in (*TLS, *GRANT):
            if name in files:
                (stage / name).write_bytes(base64.b64decode(files[name], validate=True))
        config = base64.b64decode(files["server.toml"], validate=True).decode()
        for name in (*TLS, "executor.der", "approvals"):
            config = config.replace(json.dumps(str(root / name)), json.dumps(str(stage / name)))
        path = stage / "server.toml"
        path.write_text(config)
        env = dict(request["storage"], PATH=os.environ["PATH"])
        with subprocess.Popen([binary, "--config", path, "serve"], cwd=root, env=env,
                              stdin=subprocess.DEVNULL, stdout=sys.stderr) as server:
            try:
                print("ready")
                # EOF also stops the API if the private transport disappears.
                while not select.select([sys.stdin], [], [], 1)[0]:
                    if server.poll() is not None:
                        raise RuntimeError("remote server exited before shutdown")
            finally:
                server.terminate()
                try:
                    server.wait(timeout=145)
                except subprocess.TimeoutExpired:
                    server.kill()
                    server.wait()
                    raise
            if server.returncode:
                raise RuntimeError(f"remote server exited with {server.returncode}")


if __name__ == "__main__":
    os.umask(0o077)
    request = json.loads(sys.stdin.buffer.readline(65536))
    if request is None:
        # Use the same forced SSH command for the peer-only connection.
        print("ready", flush=True)
        sys.stdin.buffer.read(1)
    else:
        serve(request)
