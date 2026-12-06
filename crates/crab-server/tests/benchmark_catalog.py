#!/usr/bin/env python3
"""Compare Crab Server binaries on fresh, same-host RustFS catalogs.

Requires native RustFS, AWS CLI, OpenSSL and Python 3.12+. Use optimized binaries
with the same build profile. Artifacts must be on the mounted workspace volume.
"""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
import hashlib
import http.client
import json
import math
import os
from pathlib import Path
import platform
import secrets
import socket
import subprocess
import tempfile
from threading import Barrier, BrokenBarrierError
import time
import uuid


def port():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def wait(description, check, timeout=180):
    deadline = time.monotonic() + timeout
    while True:
        try:
            return check()
        except (OSError, AssertionError, http.client.HTTPException, subprocess.SubprocessError) as error:
            if time.monotonic() >= deadline:
                raise RuntimeError(f"{description}: {error}") from error
            time.sleep(0.35)


def request_id():
    timestamp = time.time_ns() // 1_000_000
    random = secrets.randbits(74)
    return str(uuid.UUID(int=(timestamp << 80) | (7 << 76) | ((random >> 62) << 64)
                             | (2 << 62) | (random & ((1 << 62) - 1))))


class Client:
    def __init__(self):
        self.connections = {}

    def request(self, listener, method, path, payload=None, repository=None):
        if listener not in self.connections:
            self.connections[listener] = http.client.HTTPConnection("127.0.0.1", listener, timeout=45)
        connection = self.connections[listener]
        headers = {}
        if payload is not None:
            headers["Content-Type"] = "application/json"
        if repository is not None:
            headers["X-Crab-Repository-Id"] = repository
        try:
            connection.request(method, path, json.dumps(payload) if payload is not None else None, headers)
            response = connection.getresponse()
            return response.status, response.read()
        except (OSError, http.client.HTTPException):
            connection.close()
            raise

    def json(self, listener, method, path, payload=None, repository=None, expected=200):
        actual, data = self.request(listener, method, path, payload, repository)
        assert actual == expected, f"{method} {path} returned {actual}: {data[:300]!r}"
        return json.loads(data)

    def close(self):
        for connection in self.connections.values():
            connection.close()

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()


def digest(path):
    with path.open("rb") as binary:
        return hashlib.file_digest(binary, "sha256").hexdigest()


@contextmanager
def cluster(binary, work, creation_ids, primary_members):
    storage_port = port()
    endpoint = f"http://127.0.0.1:{storage_port}"
    access, secret = secrets.token_hex(12), secrets.token_hex(24)
    env = dict(
        os.environ,
        AWS_ACCESS_KEY_ID=access,
        AWS_SECRET_ACCESS_KEY=secret,
        AWS_REGION="us-east-1",
        AWS_DEFAULT_REGION="us-east-1",
        AWS_ENDPOINT_URL_S3=endpoint,
        AWS_ALLOW_HTTP="true",
        AWS_VIRTUAL_HOSTED_STYLE_REQUEST="false",
        AWS_EC2_METADATA_DISABLED="true",
        RUSTFS_ACCESS_KEY=access,
        RUSTFS_SECRET_KEY=secret,
        RUSTFS_CONSOLE_ENABLE="false",
        RUST_LOG="warn",
        TMPDIR=str(work),
    )
    with ExitStack() as stack:
        journal = stack.enter_context((work / "commands.log").open("w"))

        def command(*args, capture=False):
            return subprocess.run(
                [str(arg) for arg in args], env=env, check=True, timeout=180,
                stdout=subprocess.PIPE if capture else journal, stderr=journal,
            )

        def stop(child):
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=120)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()

        def spawn(label, *args):
            logfile = stack.enter_context((work / f"{label}.log").open("w"))
            child = subprocess.Popen([str(arg) for arg in args], env=env, stdout=logfile, stderr=logfile)
            stack.callback(stop, child)
            return child

        (work / "objects").mkdir()
        spawn("rustfs", "rustfs", "server", "--address", f"127.0.0.1:{storage_port}", work / "objects")
        aws = ["aws", "--endpoint-url", endpoint, "--no-cli-pager", "s3api"]
        wait("RustFS startup", lambda: command(*aws, "list-buckets"))
        bucket = "crab-catalog-perf-" + secrets.token_hex(5)
        command(*aws, "create-bucket", "--bucket", bucket)
        command(
            "openssl", "req", "-x509", "-newkey", "ed25519", "-nodes",
            "-keyout", work / "ca.key", "-out", work / "ca.crt", "-days", "1",
            "-subj", "/CN=Crab benchmark CA", "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign",
        )
        command(
            "openssl", "req", "-new", "-newkey", "ed25519", "-nodes",
            "-keyout", work / "peer.key", "-out", work / "peer.csr", "-subj", "/CN=localhost",
        )
        (work / "extensions.cnf").write_text(
            "subjectAltName=DNS:localhost,IP:127.0.0.1\nextendedKeyUsage=serverAuth,clientAuth\n"
        )
        command(
            "openssl", "x509", "-req", "-in", work / "peer.csr", "-CA", work / "ca.crt",
            "-CAkey", work / "ca.key", "-CAcreateserial", "-out", work / "peer.crt",
            "-days", "1", "-extfile", work / "extensions.cnf",
        )
        nodes = []
        for label in ("first", "second"):
            public, private = port(), port()
            config = work / f"{label}.toml"
            config.write_text(f'''listen = "127.0.0.1:{public}"
management_listen = "127.0.0.1:{private}"
[storage]
url = "s3://{bucket}/repositories"
[cells]
durability = "object"
data_dir = "{work}/{label}-data"
local_disk_limit_bytes = 34359738368
peer_advertise = "https://127.0.0.1:{private}"
peer_certificate = "{work}/peer.crt"
peer_private_key = "{work}/peer.key"
peer_ca = "{work}/ca.crt"
''')
            nodes.append((label, public, config))

        def start(node, client):
            label, listener, config = node
            child = spawn(label, binary, "--config", config, "serve")

            def ready():
                if child.poll() is not None:
                    raise RuntimeError(f"server {label} exited, see {work}/{label}.log")
                return client.json(listener, "GET", "/api/repos")

            wait(f"startup of {label}", ready)
            return listener

        first_conf = nodes[0][2]
        members_args = []
        if primary_members:
            members = work / "members.toml"
            members.write_text("\n".join(
                f'[[members]]\nsubject = "member-{index:04d}-{70 * "a"}"\n'
                f'name = "Synthetic benchmark member {index:04d} {42 * "b"}"\naccess = "read"\n'
                for index in range(primary_members)
            ))
            members_args = ["--members-file", members]
        command(binary, "--config", first_conf, "repository", "create", "--owner", "team",
                "--name", "primary", "--prefix", "team/primary", *members_args)
        with Client() as client:
            first = start(nodes[0], client)
            command(binary, "--config", first_conf, "cells", "initialize-directory")
            second = start(nodes[1], client)
            repos = [("team", "primary")]
            for index, creation_id in enumerate(creation_ids, 1):
                name = f"catalog-perf-{index:04d}"
                listener = (first, second)[index % 2]
                payload = {"request_id": creation_id, "name": name, "description": "Catalog benchmark"}
                wait(f"create {name}", lambda: client.json(
                    listener, "POST", "/api/repos/creation", payload, expected=201,
                ))
                repos.append(("local", name))
            records = []
            for index, (owner, name) in enumerate(repos):
                path = f"/api/repos?owner={owner}&name={name}"
                first_view = wait(f"catalog publication for {name}", lambda: exact(client, first, path))
                second_view = wait(f"catalog refresh for {name}", lambda: exact(client, second, path))
                assert first_view["id"] == second_view["id"]
                listener = (first, second)[index % 2]
                issues = f"/api/repos/{owner}/{name}/issues"
                seed = client.json(listener, "POST", issues, {
                    "request_id": request_id(), "title": "Seed issue", "body": "Catalog benchmark",
                }, first_view["id"], expected=201)
                records.append((first_view["id"], path, issues, f"{issues}/{seed['number']}"))
        ownership = Counter()
        keys = json.loads(command(
            *aws, "list-objects-v2", "--bucket", bucket,
            "--prefix", "repositories/.crab/cellar/cells/Repository:", capture=True,
        ).stdout)
        lease = work / "owner.json"
        for item in keys.get("Contents", []):
            if item["Key"].endswith("/own.json"):
                command(*aws, "get-object", "--bucket", bucket, "--key", item["Key"], lease)
                owner = json.loads(lease.read_text())["node"]
                if owner:
                    ownership[owner] += 1
        yield (first, second), records, sorted(ownership.values(), reverse=True)


def exact(client, listener, path):
    records = client.json(listener, "GET", path)["repositories"]
    assert len(records) == 1, "catalog record is warming"
    return records[0]


def percentile(samples, fraction):
    if not samples:
        return None
    return round(samples[math.ceil(fraction * len(samples)) - 1], 3)


def measure(listeners, records, name, workers, operations):
    started = []
    barrier = Barrier(workers + 1, action=lambda: started.append(time.perf_counter()))

    def worker(slot):
        with Client() as client:
            repository, catalog, issues, detail = records[slot % len(records)]
            listener = listeners[slot % len(listeners)]
            metadata = f"/api/repositories/{repository}/description"
            version = None
            if name == "catalog-edit":
                try:
                    version = wait("metadata version", lambda: client.json(listener, "GET", metadata)["version"], timeout=30)
                except RuntimeError:
                    barrier.abort()
                    raise
            else:
                try:
                    # Connection warmup is best-effort. The timed run records every status.
                    client.request(listener, "GET", catalog if name == "catalog-read" else detail)
                except (OSError, http.client.HTTPException):
                    pass
            samples = []
            barrier.wait(timeout=90)
            for offset, _ in enumerate(range(slot, operations, workers)):
                if name == "issue-write":
                    payload = {"request_id": request_id(), "title": "Benchmark issue", "body": "Synthetic"}
                    request = ("POST", issues, payload, repository)
                elif name == "catalog-edit":
                    suffix = "x" * (24 if offset % 2 == 0 else 240)
                    request = ("PUT", metadata, {"description": f"sample {request_id()} {suffix}", "version": version}, None)
                elif name == "catalog-read":
                    request = ("GET", catalog, None, None)
                else:
                    request = ("GET", detail, None, None)
                started = time.perf_counter()
                try:
                    status, body = client.request(listener, *request)
                except (OSError, http.client.HTTPException):
                    status, body = 0, b""
                samples.append((status, (time.perf_counter() - started) * 1000))
                if name == "catalog-edit" and status == 200:
                    version = json.loads(body)["version"]
            return samples

    with ThreadPoolExecutor(max_workers=workers) as pool:
        futures = [pool.submit(worker, slot) for slot in range(workers)]
        try:
            barrier.wait(timeout=90)
        except BrokenBarrierError:
            for future in futures:
                try:
                    future.result()
                except BrokenBarrierError:
                    continue
            raise
        samples = [sample for future in futures for sample in future.result()]
        elapsed = time.perf_counter() - started[0]
    expected = 201 if name == "issue-write" else 200
    successes = sorted(latency for status, latency in samples if status == expected)

    return {
        "attempts": len(samples), "statuses": dict(Counter(status for status, _ in samples)),
        "successes_per_second": round(len(successes) / elapsed, 3),
        "success_p50_ms": percentile(successes, 0.50), "success_p95_ms": percentile(successes, 0.95),
        "success_p99_ms": percentile(successes, 0.99), "elapsed_seconds": round(elapsed, 6),
        "success_ms": [round(latency, 3) for latency in successes],
    }


def summarize(rows):
    trials = {}
    for row in rows:
        key = (row["server"], row["workload"], row["ingress"], row["workers"])
        trials.setdefault(key, []).append(row)
    summary = []
    for (server, workload, ingress, workers), group in trials.items():
        statuses = Counter()
        for row in group:
            statuses.update(row["statuses"])
        successes = sorted(sample for row in group for sample in row["success_ms"])
        elapsed = sum(row["elapsed_seconds"] for row in group)
        summary.append({
            "server": server, "workload": workload, "ingress": ingress, "workers": workers,
            "attempts": statuses.total(), "statuses": dict(statuses),
            "successes_per_second": round(len(successes) / elapsed, 3),
            "success_p50_ms": percentile(successes, 0.50),
            "success_p95_ms": percentile(successes, 0.95),
        })
    return summary


def host_load(limit):
    load = os.getloadavg()
    if limit is not None and load[0] > limit:
        raise AssertionError(f"one-minute host load {load[0]:.2f} exceeds {limit:.2f}")
    return load


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", action="append", required=True, metavar="NAME=BINARY")
    parser.add_argument("--artifacts", required=True, type=Path)
    parser.add_argument("--repositories", type=int, default=8)
    parser.add_argument("--primary-members", type=int, default=128)
    parser.add_argument("--requests", type=int, default=120, help="Read requests per workload and trial")
    parser.add_argument("--write-requests", type=int, default=24, help="Writes per workload and trial")
    parser.add_argument("--concurrency", type=int, default=8)
    parser.add_argument("--trials", type=int, default=3)
    routes = ("first", "second", "first-many", "both")
    parser.add_argument("--route", choices=routes, action="append", help="Select a route shape. Repeat to compare several shapes.")
    parser.add_argument("--max-load", type=float, help="Maximum one-minute host load before and after each timed sample")
    args = parser.parse_args()
    if not 1 <= args.concurrency <= args.repositories <= 1000 or min(args.requests, args.write_requests) < args.concurrency or args.trials < 1:
        parser.error("require 1 ≤ concurrency ≤ repositories ≤ 1000, request counts ≥ concurrency and trials ≥ 1")
    if not 0 <= args.primary_members <= 500:
        parser.error("require 0–500 synthetic primary members")
    if args.max_load is not None and (not math.isfinite(args.max_load) or args.max_load <= 0):
        parser.error("require a positive finite host load limit")
    args.artifacts.mkdir(parents=True, exist_ok=True)
    run = Path(tempfile.mkdtemp(prefix="catalog-perf-", dir=args.artifacts.resolve()))
    report = {
        "host": platform.platform(), "logical_cpus": os.cpu_count(), "repositories": args.repositories,
        "primary_members": args.primary_members, "rows": [],
        "workload": "persistent loopback HTTP, two processes, fresh RustFS object durability",
        "binaries": {}, "max_one_minute_load": args.max_load,
    }
    print(f"Writing measurements to {run / 'results.json'}", flush=True)
    creation_ids = [request_id() for _ in range(args.repositories - 1)]
    with ExitStack() as clusters:
        deployed = []
        for item in args.server:
            label, sep, value = item.partition("=")
            if not sep or not label.isalnum() or label in report["binaries"]:
                parser.error("use distinct alphanumeric labels in --server NAME=BINARY")
            binary = Path(value).resolve(strict=True)
            report["binaries"][label] = {"path": str(binary), "sha256": digest(binary)}
            work = run / label
            work.mkdir()
            listeners, records, owner_counts = clusters.enter_context(cluster(binary, work, creation_ids, args.primary_members))
            report["binaries"][label]["repository_cells_per_owner"] = owner_counts
            deployed.append((label, (listeners, records)))
        for trial in range(args.trials):
            order = deployed if trial % 2 == 0 else deployed[::-1]
            for name in ("catalog-read", "issue-read", "issue-write", "catalog-edit"):
                count = args.write_requests if name in {"issue-write", "catalog-edit"} else args.requests
                for route in dict.fromkeys(args.route or routes):
                    wait("host load before comparison", lambda: host_load(args.max_load), timeout=900)
                    for label, ((first, second), records) in order:
                        ingresses, targets, workers = {
                            "first": ((first,), records[:1], 1),
                            "second": ((second,), records[:1], 1),
                            "first-many": ((first,), records, args.concurrency),
                            "both": ((first, second), records, args.concurrency),
                        }[route]
                        row = {"server": label, "trial": trial + 1, "workload": name,
                               "ingress": route, "workers": workers, "load_before": host_load(args.max_load)}
                        row.update(measure(ingresses, targets, name, workers, count))
                        row["load_after"] = host_load(args.max_load)
                        report["rows"].append(row)
                        (run / "results.json").write_text(json.dumps(report, indent=2) + "\n")
                        print(json.dumps({k: v for k, v in row.items() if k != "success_ms"}, sort_keys=True), flush=True)
    report["summary"] = summarize(report["rows"])
    (run / "results.json").write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
