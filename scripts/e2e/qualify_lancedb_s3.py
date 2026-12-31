"""Exercise a disposable Crab account S3 listener, started by the Rust test."""

import json
import os
import subprocess
import sys
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Barrier, Lock, Thread
from urllib.parse import parse_qs, urlsplit

import lancedb
import requests
from lancedb.index import IvfFlat


def connect(endpoint, key, ref):
    return lancedb.connect(
        f"s3://team/private/{ref}/database",
        storage_options={
            "aws_access_key_id": key[0],
            "aws_secret_access_key": key[1],
            "aws_region": "us-east-1",
            "aws_endpoint": endpoint,
            "aws_allow_http": "true",
            "aws_virtual_hosted_style_request": "false",
            "aws_conditional_put": "etag",
        },
    )


def vector(i):
    return [float(i), 1.0, 2.0, 3.0]


def row(i, size=8):
    return {"id": i, "vector": vector(i), "payload": os.urandom(size)}


def reopen(endpoint, key, ref, count, indexed):
    table = connect(endpoint, key, ref).open_table("vectors")
    assert table.count_rows() == count
    ids = table.to_lance().to_table(columns=["id"])["id"].to_pylist()
    assert sorted(ids) == list(range(count))
    query = table.search(vector(count - 1)).select(["id"]).limit(1)
    if indexed:
        assert table.index_stats("vector_idx").num_indexed_rows == count
        assert "ANNSubIndex" in query.explain_plan()
    assert query.to_arrow()["id"].to_pylist() == [count - 1]


@contextmanager
def trace_requests(origin):
    # Forward signed requests unchanged, including Host. Keep only counts,
    # never signed headers, upload IDs or request bodies.
    lock = Lock()
    counts = Counter()
    failed = set()
    fault = set()

    class Forward(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *args):
            pass

        def forward(self):
            method = self.command
            path = urlsplit(self.path)
            assert not self.headers.get("Transfer-Encoding")
            body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
            request = method, self.path
            with lock:
                listing = method == "GET" and "list-type" in parse_qs(path.query)
                counts["LIST" if listing else method] += 1
                counts["request_bytes"] += len(body)
                if request in failed:
                    counts["retry"] += 1
                    failed.remove(request)
                if "If-None-Match" in self.headers or "If-Match" in self.headers:
                    counts["conditional"] += 1
                if "uploadId=" in path.query or "uploads" in path.query:
                    counts["multipart"] += 1
                if method == "PUT" and path.path.endswith(".manifest") and fault:
                    counts["interrupted"] += 1
                    self.send_error(403)
                    return
            upstream = HTTPConnection(urlsplit(origin).netloc, timeout=60)
            try:
                upstream.request(
                    method, self.path, body=body, headers=dict(self.headers)
                )
                response = upstream.getresponse()
                data = response.read()
                with lock:
                    counts[str(response.status)] += 1
                    counts["response_bytes"] += len(data)
                    if response.status >= 500 or response.status == 429:
                        failed.add(request)
                self.send_response_only(response.status)
                for header, value in response.getheaders():
                    if header.lower() not in (
                        "transfer-encoding",
                        "connection",
                        "content-length",
                    ):
                        self.send_header(header, value)
                length = (
                    response.getheader("Content-Length") if method == "HEAD" else None
                )
                self.send_header("Content-Length", length or str(len(data)))
                self.end_headers()
                self.wfile.write(data)
            finally:
                upstream.close()

        do_GET = do_HEAD = do_PUT = do_POST = do_DELETE = forward

    with ThreadingHTTPServer(("127.0.0.1", 0), Forward) as server:
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", counts, failed, fault
        finally:
            server.shutdown()
            thread.join()


def run(config):
    browser = requests.Session()
    browser.headers["Cookie"] = config["cookie"]
    origin = config["origin"]
    csrf = browser.get(origin + "/api/session").json()["csrf"]
    browser.headers.update({"Origin": origin, "x-csrf-token": csrf})
    reader, writer = config["read"], config["write"]
    # Organization adoption reloads the repository from the catalog. Install
    # reviews on that repository instead of relying on the harness seed config.
    browser.put(
        origin + "/api/repos/team/private/settings/branch-protections",
        headers={"x-crab-repository-id": config["repository"]},
        json={
            "expected_version": 0,
            "rules": [{"branch": "main", "required_approvals": 1}],
        },
        timeout=30,
    ).raise_for_status()

    def history(ref="survey"):
        result = browser.get(
            origin + "/api/repos/team/private/commits",
            params={"rev": ref, "limit": 100},
        )
        result.raise_for_status()
        page = result.json()
        assert not page.get("next")
        return [item["oid"] for item in page["items"]]

    with trace_requests(config["endpoint"]) as (endpoint, counts, failed, fault):
        previous = []
        report = {}

        @contextmanager
        def step(name):
            nonlocal previous
            counts.clear()
            failed.clear()
            try:
                yield
            except BaseException:
                print(name, dict(counts), file=sys.stderr)
                raise
            current = history()
            assert not previous or current[-len(previous) :] == previous
            report[name] = {"commits": len(current) - len(previous), **counts}
            previous = current
            print(name, report[name], file=sys.stderr, flush=True)

        def check(ref, count, indexed=False):
            # A new interpreter cannot use the previous writer's manifest cache.
            result = subprocess.run(
                [sys.executable, "-B", __file__, "reopen"],
                input=json.dumps([endpoint, reader, ref, count, indexed]),
                text=True,
                timeout=120,
                capture_output=True,
                check=False,
            )
            assert result.returncode == 0, "fresh process could not verify pinned rows"

        def denied(action, status="403"):
            before = counts[status]
            try:
                action()
            except (OSError, RuntimeError, ValueError):
                assert counts[status] > before
            else:
                raise AssertionError("unexpected successful operation")

        with step("create"):
            db = connect(endpoint, writer, "survey")
            table = db.create_table("vectors", data=[row(i, 48000) for i in range(256)])
        initial = previous[0]
        with step("append"):
            table.add([row(256)])
        with step("reopen"):
            check(initial, 256)
            check("survey", 257)
        with step("index"):
            table.create_index("vector", config=IvfFlat(num_partitions=1))
        indexed = previous[0]
        with step("indexed_search"):
            check(indexed, 257, True)
        with step("concurrent_append"):
            barrier = Barrier(2, timeout=30)

            def append(i):
                handle = connect(endpoint, writer, "survey").open_table("vectors")
                barrier.wait()
                handle.add([row(i)])

            with ThreadPoolExecutor(max_workers=2) as pool:
                list(pool.map(append, (257, 258)))
        with step("compare_commits"):
            check(previous[0], 259)
            check(indexed, 257, True)
            check(initial, 256)
        with step("interrupt"):
            handle = connect(endpoint, writer, "survey").open_table("vectors")
            fault.add("manifest")
            denied(lambda: handle.add([row(259)]), "interrupted")
            fault.clear()
        with step("after_interrupt"):
            check("survey", 259)
        with step("protected"):
            main = history("main")
            denied(
                lambda: connect(endpoint, writer, "main").create_table(
                    "vectors", data=[row(0)]
                )
            )
            assert history("main") == main
        with step("read_only"):
            handle = connect(endpoint, reader, "survey").open_table("vectors")
            denied(lambda: handle.add([row(259)]))
        with step("revoked"):
            response = browser.delete(origin + "/api/s3-access-keys/" + reader[0])
            assert response.status_code == 204
            denied(lambda: connect(endpoint, reader, "survey").open_table("vectors"))
        with step("disabled"):
            url = (
                origin
                + "/api/organizations/"
                + config["organization"]
                + "/repository-policy"
            )
            policy = browser.get(url).json()
            assert policy["s3_access"]
            policy["s3_access"] = False
            browser.put(url, json=policy).raise_for_status()
            denied(lambda: connect(endpoint, writer, "survey").open_table("vectors"))
        for name, result in report.items():
            if name not in {
                "create",
                "append",
                "index",
                "concurrent_append",
                "interrupt",
            }:
                assert result["commits"] == 0
        print(
            json.dumps({"lancedb": lancedb.__version__, "account": report}), flush=True
        )


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("The qualification requires Python assertions")
    if sys.argv[1:] == ["reopen"]:
        reopen(*json.load(sys.stdin))
    else:
        run(json.load(sys.stdin))
