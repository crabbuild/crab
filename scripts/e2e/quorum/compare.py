"""Measure the same ref transaction and crash the active node on a disposable cluster."""

import argparse
import base64
import http.client
import json
import math
import os
import secrets
import shutil
import subprocess
import threading
import time
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from pathlib import Path

IMAGE = "ghcr.io/rustfs/rustfs:1.0.0-glibc@sha256:bffcab0c9d647aab0055d1c69d340b202d0909966b385932d4ead1aeb7602858"
NODES = (1, 2, 3)


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


def wait_until(predicate, description, timeout=30):
    end = time.monotonic() + timeout
    error = None
    while time.monotonic() < end:
        try:
            if predicate():
                return
        except (OSError, http.client.HTTPException) as exc:
            error = exc
        time.sleep(0.1)
    raise TimeoutError(description) from error


def request(port, token, op, body=None):
    admin = op == "convergence"
    conn = http.client.HTTPConnection(f"127.0.0.1:{port}", timeout=15)
    try:
        conn.request(
            "GET" if admin else "POST",
            "/" + op,
            json.dumps(body or {}),
            {
                "Authorization": "Bearer " + token,
                "Content-Type": "application/json",
            },
        )
        response = conn.getresponse()
        raw = response.read()
        if response.status != 200:
            raise ConnectionError(
                f"{op} on port {port} returned HTTP {response.status}"
            )
        return json.loads(raw)
    finally:
        conn.close()


@contextmanager
def rustfs(env):
    docker_env = dict(
        os.environ,
        RUSTFS_ACCESS_KEY=env["AWS_ACCESS_KEY_ID"],
        RUSTFS_SECRET_KEY=env["AWS_SECRET_ACCESS_KEY"],
    )
    container = subprocess.check_output(
        [
            "docker",
            "run",
            "--rm",
            "-d",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges=true",
            "--ulimit=nofile=65536:65536",
            "--mount",
            "type=volume,destination=/data",
            "-p",
            "127.0.0.1::9000",
            "-e",
            "RUSTFS_ACCESS_KEY",
            "-e",
            "RUSTFS_SECRET_KEY",
            "-e",
            "RUSTFS_CONSOLE_ENABLE=false",
            "-e",
            "RUSTFS_OBS_LOG_DIRECTORY=/data/logs",
            IMAGE,
        ],
        env=docker_env,
        text=True,
    ).strip()
    try:
        endpoint = (
            "http://"
            + subprocess.check_output(
                ["docker", "port", container, "9000/tcp"], text=True
            ).strip()
        )
        env["STORE_URL"] = endpoint

        def aws(*args):
            return subprocess.run(
                [
                    "aws",
                    "--endpoint-url",
                    endpoint,
                    "s3api",
                    *args,
                    "--bucket",
                    "trial",
                ],
                env=env,
                capture_output=True,
                check=False,
                timeout=20,
            )

        def ready():
            with urllib.request.urlopen(endpoint + "/health/ready", timeout=3) as r:
                return json.load(r)["ready"]

        wait_until(ready, "RustFS storage and IAM readiness", timeout=120)
        wait_until(lambda: aws("create-bucket").returncode == 0, "RustFS bucket setup")

        yield aws
    finally:
        subprocess.run(
            ["docker", "stop", "-t", "3", container],
            stdout=subprocess.DEVNULL,
            timeout=30,
            check=True,
        )


@contextmanager
def cluster(lab, binary, mode, root):
    root.mkdir(mode=0o700)
    shutil.copytree(lab / "crates/cellule/transport/tcp/fixtures", root / "config")
    for node in NODES:
        (root / "config" / f"process{node}").write_bytes(secrets.token_bytes(16))
        (root / str(node)).mkdir()
    token = secrets.token_hex(24)
    base = 20000 + secrets.randbelow(8000)

    def addr(node, offset=0):
        return f"127.0.0.1:{base + 10 * node + offset}"

    def call(node, op, body=None):
        port = base + 10 * node + (2 if op == "convergence" else 0)
        return request(port, token, op, body)

    def hook_env(node):
        return {"CRAB_LAB_PORT": str(base + 10 * node), "CRAB_LAB_TOKEN": token}

    env = {
        "PATH": os.environ["PATH"],
        "HOME": str(root),
        "TMPDIR": str(root),
        "AWS_ACCESS_KEY_ID": secrets.token_hex(10),
        "AWS_SECRET_ACCESS_KEY": secrets.token_hex(18),
        "AWS_DEFAULT_REGION": "us-east-1",
        "AWS_EC2_METADATA_DISABLED": "true",
        "CELLULE_PERF_TOKEN": token,
        "CELLULE_PERF_PRIMITIVE": "cell",
        "CELLULE_PERF_ENTITIES": "1",
        "CELLULE_PERF_THREADS": "2",
        "CELLULE_PERF_LOG_TRANSPORT": "stream",
        "CELLULE_PERF_LOG_WINDOW": "8",
        "CELLULE_PERF_TRUNCATE_PAGES": "4096",
        "CELLULE_PERF_PEER_KEY": base64.b64encode(secrets.token_bytes(32)).decode(),
        "CELLULE_PERF_DURABILITY": mode,
        "RAFT_NETWORK_PREFIX": "127.0.0",
        "PORT_BASE": str(base),
        "CELLULE_PERF_BUCKET": "trial",
    }
    nodes = {}
    with rustfs(env) as aws, stop_nodes(nodes):
        endpoint = env["STORE_URL"]

        def active():
            if mode == "raft-quorum":
                return call(1, "convergence")["groups"][0]["leader"]
            # This isolated bucket hosts just one cell. Only its owner can
            # have admitted transactions with follower acknowledgements.
            owners = []
            for node in NODES:
                path = root / "lease.json"
                aws(
                    "get-object", "--key", f"nodes/node{node}.json", str(path)
                ).check_returncode()
                if json.loads(path.read_text())["log"]["may_have_fleet_acks"]:
                    owners.append(node)
            check(len(owners) == 1, "expected one Fleet owner with follower evidence")
            return owners[0]

        def boot(node, init=False, resume=False):
            child = dict(
                env,
                CELLULE_PERF_NODE=f"node{node}",
                CELLULE_PERF_DATA_DIR=str(root / str(node)),
                RAFT_NODE=str(node),
            )
            if resume:
                child["CRAB_RESUME"] = "1"
            if init:
                child["RAFT_INITIALIZE"] = "1"
            cmd = [
                binary,
                "--bucket",
                "trial",
                "--region",
                "us-east-1",
                "--endpoint",
                endpoint,
                "--listen",
                addr(node),
                "--internal-listen",
                addr(node, 1),
                "--advertise",
                addr(node, 1),
            ]
            name = "init" if init else f"resumed-{node}" if resume else str(node)
            with (root / f"{name}.log").open("wb") as log:
                if init:
                    subprocess.run(
                        cmd,
                        env=child,
                        stdout=log,
                        stderr=log,
                        cwd=root,
                        timeout=60,
                        check=True,
                    )
                else:
                    nodes[node] = subprocess.Popen(
                        cmd, env=child, stdout=log, stderr=log, cwd=root
                    )

        if mode == "raft-quorum":
            boot(1, init=True)
        for node in NODES:
            boot(node)
        wait_until(
            lambda: all(call(node, "ready")["entities"] == 1 for node in NODES),
            "node startup",
        )

        def wait_for_leader():
            def ready():
                leaders = {call(n, "convergence")["groups"][0]["leader"] for n in NODES}
                return len(leaders) == 1 and leaders.pop() in NODES

            wait_until(ready, "Raft voter convergence")

        def resume():
            check(
                all(p.poll() is not None for p in nodes.values()),
                "voters still running",
            )
            # Peers share the process directory. Replace every generation before
            # starting the first voter, keeping disk and member IDs unchanged.
            for n in NODES:
                (root / "config" / f"process{n}").write_bytes(secrets.token_bytes(16))
            for n in NODES:
                boot(n, resume=True)
            wait_for_leader()

        if mode == "raft-quorum":
            wait_for_leader()
        else:
            time.sleep(3)
        yield nodes, call, active, resume, hook_env


@contextmanager
def stop_nodes(nodes):
    try:
        yield
    finally:
        for proc in nodes.values():
            if proc.poll() is None:
                proc.terminate()
        for proc in nodes.values():
            try:
                proc.wait(timeout=40)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


def command(branch, number):
    def oid(n):
        return f"{branch:020x}{n:020x}" if n else None

    return {
        "key": f"refs/heads/b{branch}",
        "id": f"{branch}-{number}",
        "old": oid(number - 1),
        "new": oid(number),
        "payload": "a" * 768,
    }


def verify(call, node, msg):
    check(call(node, "read", {"key": msg["key"]}) == msg["new"], "wrong tip")
    check(call(node, "read", {"key": "log/" + msg["id"]}) == msg, "wrong receipt")
    return True


def measure(call, writers, count, width, root):
    barrier = threading.Barrier(writers + 1)

    def worker(index):
        branch = width * 10000 + writers * 100 + index * width
        elapsed = []
        retries = 0
        barrier.wait(timeout=10)
        for n in range(1, count + 1):
            group = [command(branch + i, n) for i in range(width)]
            start = time.perf_counter()
            node = (index + n - 1) % 3 + 1
            try:
                result = call(node, "write", group)
                check(result == ["applied"] * width, "append")
            except (TimeoutError, ConnectionError, http.client.HTTPException):
                # An ambiguous command may have committed. Keep every operation
                # ID and include the one permitted retry in the request latency.
                retries += 1
                result = call(node, "write", group)
                check(
                    result in (["applied"] * width, ["replay"] * width), "retry outcome"
                )
            elapsed.append((time.perf_counter() - start) * 1000)
        return elapsed, group, retries

    with ThreadPoolExecutor(writers) as pool:
        tasks = [pool.submit(worker, i) for i in range(writers)]
        start = time.perf_counter()
        barrier.wait(timeout=10)
        results = [task.result() for task in tasks]
        duration = time.perf_counter() - start
    retries = sum(count for _, _, count in results)
    times = sorted(t for values, _, _ in results for t in values)
    (root / f"{writers}x{width}.json").write_text(
        json.dumps({"seconds": duration, "ms": times, "retries": retries})
    )
    print(
        writers,
        width,
        len(times) * width,
        round(len(times) * width / duration, 2),
        *(
            round(times[math.ceil(len(times) * p / 100) - 1], 2)
            for p in (50, 95, 99, 100)
        ),
        retries,
        flush=True,
    )
    last = [msg for _, group, _ in results for msg in group]
    for msg in last:
        for node in NODES:
            verify(call, node, msg)
    return last


def trial(lab, binary, mode, root, quick):
    with cluster(lab, binary, mode, root) as (nodes, call, active, _, _):
        first = command(0, 1)
        check(call(1, "write", [first]) == ["applied"], "first")
        check(call(2, "write", [command(0, 2)]) == ["applied"], "second")
        mixed = [
            first,
            dict(first, payload="other"),
            dict(first, id="bad"),
            command(1, 1),
        ]
        check(
            call(3, "write", mixed) == ["replay", "collision", "stale", "applied"],
            "mixed group outcomes",
        )
        check(call(3, "read", {"key": "log/bad"}) is None, "stale receipt")
        for node in NODES:
            verify(call, node, command(0, 2))
            verify(call, node, command(1, 1))
        for n in range(3, 32):
            check(call(1, "write", [command(0, n)]) == ["applied"], "warmup")
        print(root.name, "active", active(), flush=True)
        print(
            "writers group_size updates updates/s p50_ms p95_ms p99_ms max_ms retries"
        )
        last = []
        for writers, count, width in [
            (1, 150, 1),
            (4, 75, 1),
            (16, 30, 1),
            (1, 30, 16),
        ]:
            last.extend(measure(call, writers, 3 if quick else count, width, root))

        victim = active()
        nodes[victim].kill()
        nodes[victim].wait()
        start = time.perf_counter()
        live = [node for node in NODES if node != victim]

        def recovered():
            if mode == "raft-quorum":
                for node in live:
                    if call(node, "convergence")["groups"][0]["leader"] not in live:
                        return False
            return verify(call, live[0], last[-1])

        wait_until(recovered, "takeover")
        print(
            "stopped",
            victim,
            "first verified read (s)",
            round(time.perf_counter() - start, 3),
            flush=True,
        )
        for node in live:
            for msg in last:
                verify(call, node, msg)
        check(call(live[0], "write", [command(0, 32)]) == ["applied"], "after crash")
        verify(call, live[1], command(0, 32))
        print("survivors OK", flush=True)
        if mode == "raft-quorum":
            # One voter remains reachable but cannot form a majority.
            lost = live.pop()
            nodes[lost].kill()
            nodes[lost].wait()
            try:
                call(live[0], "write", [command(0, 33)])
            except (TimeoutError, ConnectionError, http.client.HTTPException):
                check(nodes[live[0]].poll() is None, "last voter died")
                check(call(live[0], "ready")["entities"] == 1, "last voter unreachable")
                print("last voter did not acknowledge", flush=True)
            else:
                raise RuntimeError("write returned success without a majority")
    for node in live:
        check(nodes[node].returncode == 0, "survivor shutdown")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("lab", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--quick", action="store_true")
    args = parser.parse_args()
    lab = args.lab.resolve()
    binary = (
        args.binary.resolve() if args.binary else lab / "target/lab/cellule-perf-raft"
    )
    check(binary.is_file(), "build the benchmark host first")
    args.output.mkdir(mode=0o700)
    modes = ["raft-quorum", "fleet"]
    if not args.quick:
        modes += modes[::-1]
    for index, mode in enumerate(modes, 1):
        trial(lab, binary, mode, args.output.resolve() / f"{index}-{mode}", args.quick)


if __name__ == "__main__":
    main()
