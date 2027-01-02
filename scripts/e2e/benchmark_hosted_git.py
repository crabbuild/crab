"""Benchmark private tree pages and Git advertisements on isolated native RustFS.

Use --compare for paired measurements. Set TMPDIR to the workspace volume.
Requires the tools from run_serverless_git_rustfs.py. Outputs JSON lines.
"""
import argparse
import base64
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import http.client
import json
import math
from pathlib import Path
import re
import subprocess
import tempfile
import threading
import time
from urllib.parse import parse_qs, unquote, urlsplit

from hosted_git import hosted_round_trip, isolated_client, port
from run_serverless_git_rustfs import main


def percentiles(values):
    samples = sorted(values)
    return [round(samples[math.ceil(p * len(samples)) - 1], 3) for p in (0.50, 0.95, 0.99)]


class Traffic:
    def __init__(self, trace=None):
        self.trace = trace
        self.counts = Counter()
        self.requests = []
        self.receives = 0
        self.http_errors = Counter()
        self.git_server_errors = Counter()
        self.storage_ms = []
        self.put_ms = {"capsule": [], "ref": [], "ltx": []}
        self.storage_at = []
        self.git_ms = []
        self.thread = None

    def observe(self, stdout):
        def consume():
            # Retain only numeric durations. A command can issue multiple HTTP
            # requests if the server asks it to retry an indexing response.
            for line in stdout:
                event = json.loads(line)
                if "request" not in event:
                    continue
                if self.trace:
                    self.trace.http(event)
                if event["status"] >= 400:
                    self.http_errors[str(event["status"])] += 1
                if event["request"]["uri"].endswith("/git-receive-pack") and event["status"] == 200:
                    self.receives += 1
                timings = {"proxy": 1000 * event["duration"]}
                path = urlsplit(event["request"]["uri"]).path
                if path.endswith(("/info/refs", "/git-receive-pack", "/git-upload-pack")):
                    operation = path.rsplit("/", 1)[1]
                    self.git_ms.append((operation, timings["proxy"], event["ts"], event["status"]))
                    if event["status"] >= 500:
                        self.git_server_errors[f'{operation} {event["status"]}'] += 1
                for value in event.get("resp_headers", {}).get("Server-Timing", []):
                    for key, ms in re.findall(r"(\w+);dur=([\d.]+)", value):
                        timings[key] = float(ms)
                self.requests.append((event["ts"], timings))

        self.thread = threading.Thread(target=consume)
        self.thread.start()


@contextmanager
def counted_storage(root, env, trace=None):
    """Count all completed S3 requests, including retries and concurrent maintenance."""
    traffic = Traffic(trace)
    counts = traffic.counts
    address = f"127.0.0.1:{port()}"
    config = root / "s3.caddy"
    config.write_text(f"""{{
 admin off
 auto_https off
}}
http://{address} {{
 bind 127.0.0.1
 log {{
  output stdout
  format json
 }}
 reverse_proxy {env["AWS_ENDPOINT_URL_S3"]}
}}
""")

    def consume(log):
        for line in log:
            event = json.loads(line)
            if "request" not in event:
                continue
            request = event["request"]
            uri = urlsplit(request["uri"])
            method = request["method"]
            if method == "GET" and ("list-type=" in uri.query or
                                    "versions" in parse_qs(uri.query, keep_blank_values=True)):
                method = "LIST"
            elif method == "GET" and "Range" in request["headers"]:
                method = "RANGE"
            # Never retain request headers, object names or signed query strings.
            if trace:
                trace.storage(event, method)
            counts[method] += 1
            if event["status"] >= 500:
                counts["storage_5xx"] += 1
            # Classify LISTs by prefix and other requests by path. Retain only
            # fixed category names, never provider keys or query strings.
            key = parse_qs(uri.query).get("prefix", [""])[0] if method == "LIST" else unquote(uri.path)
            for part, category in (
                ("/http-server/v1/auth/", "auth"),
                ("/http-server/v1/accounts/", "accounts"),
                ("http-transfer-admission", "transfer"),
                ("internal/gc-fence", "gc"),
                ("internal/publication-pins", "pins"),
                ("internal/branch-rulesets", "policy"),
                ("internal/lfs-locks", "lfs_lock"),
                ("internal/publication-plan-", "plan_lock"),
                ("/locks/refs/", "ref_lock"),
                ("/locks/", "other_lock"),
                ("/manifests/", "manifests"),
                ("/metadata/", "metadata"),
                ("v2/refs/heads", "refs"),
                ("v2/transactions/", "transactions"),
                ("v2/plans/", "plans"),
                ("v2/root", "root"),
                ("/v2/", "other_v2"),
                ("cellar", "cellar"),
                ("", "other"),
            ):
                if part in key:
                    counts[f"path_{category}"] += 1
                    break
            # Service times overlap. Sum them for attribution, separately
            # from end-to-end receive latency and provider request counts.
            micros = round(1_000_000 * event["duration"])
            counts[f"service_us_{category}"] += micros
            counts[f"verb_us_{method}"] += micros
            if key.endswith("/clock"):
                counts["clock_requests"] += 1
                counts["clock_us"] += micros
            if event["status"] == 412:
                counts["preconditions"] += 1
                counts[f"preconditions_{category}"] += 1
                counts["precondition_us"] += micros
            traffic.storage_ms.append(1000 * event["duration"])
            traffic.storage_at.append(event["ts"])
            counts["out_bytes"] += event["size"]
            counts["in_bytes"] += event["bytes_read"]
            if "/v2/" in unquote(request["uri"]):
                counts[f"v2_{method}"] += 1
            if method == "PUT":
                # Keep application data, head activation and Cell log writes
                # separate. A fast GET population can mask a slow PUT tail.
                if "/v2/capsules/" in key:
                    traffic.put_ms["capsule"].append(1000 * event["duration"])
                elif category == "refs":
                    traffic.put_ms["ref"].append(1000 * event["duration"])
                elif category == "cellar" and "/ltx/" in key:
                    traffic.put_ms["ltx"].append(1000 * event["duration"])
                # Distinguish application transactions from SDK maintenance.
                # Only fixed labels leave the proxy, including in idle samples.
                if category == "cellar":
                    kind = next((label for part, label in (
                        ("/ltx/", "ltx"),
                        ("/nodes/", "node"),
                        ("/fleet/capacity-v1.json", "capacity"),
                        ("/wake/", "wake"),
                    ) if part in key), "other")
                    counts[f"cellar_put_{kind}"] += 1
                counts[f"puts_{category}"] += 1
                if "If-None-Match" in request["headers"]:
                    counts[f"creates_{category}"] += 1
                elif "If-Match" in request["headers"]:
                    counts[f"updates_{category}"] += 1
                if "/v2/transactions/records/" in uri.path:
                    counts["activation_put"] += 1
                elif "/v2/transactions/committed/" in uri.path:
                    counts["marker_put"] += 1
                elif "/v2/plans/" in uri.path and uri.path.endswith("/terminal.json"):
                    counts["terminal_put"] += 1
            if method == "RANGE" and "/v2/" in uri.path:
                counts["git_ranges"] += 1
                counts["git_range_bytes"] += event["size"]
            if uri.path.endswith((".pack", ".idx")) or any(
                part in uri.path for part in ("/capsules/", "/pack-layers/", "/visibility/", "/locators/")
            ):
                counts["git_payload"] += 1
            if "http-transfer-admission" in uri.path:
                counts["ticket"] += 1
            if event["status"] >= 500:
                counts["5xx"] += 1

    with subprocess.Popen(["caddy", "run", "--config", config, "--adapter", "caddyfile"],
                          cwd=root, env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as child:
        thread = threading.Thread(target=consume, args=(child.stdout,))
        thread.start()
        try:
            env.update(AWS_ENDPOINT_URL=f"http://{address}", AWS_ENDPOINT_URL_S3=f"http://{address}")
            yield traffic
            assert counts["PUT"] and counts["GET"] and thread.is_alive() and traffic.requests
        finally:
            child.terminate()
            child.wait(timeout=15)
            thread.join()
            if traffic.thread:
                traffic.thread.join()


def measure(traffic, repo, variant, name, workers, n, action, ready_ms=None):
    spans = []

    def one(_):
        entered = time.time()
        start = time.perf_counter()
        try:
            action()
        except (OSError, ValueError, http.client.HTTPException, subprocess.SubprocessError) as error:
            return str(error.args[1]) if isinstance(error, ValueError) and len(error.args) == 2 else type(error).__name__
        elapsed = (time.perf_counter() - start) * 1000
        if workers == 1:
            spans.append((entered, time.time()))
        return elapsed

    with ThreadPoolExecutor(max_workers=workers) as pool:
        if not name.endswith("_first"):
            # Open a connection per UI/Git worker before timing. CLI calls
            # intentionally include process launch, login lookup and TLS.
            barrier = threading.Barrier(workers, timeout=60)

            def prime(_):
                barrier.wait()
                return one(None)

            list(pool.map(prime, range(workers)))
        time.sleep(0.3)
        before = traffic.counts.copy()
        http_start = len(traffic.requests)
        s3_start = len(traffic.storage_ms)
        spans.clear()
        start = time.perf_counter()
        results = list(pool.map(one, range(n)))
        elapsed = time.perf_counter() - start
    time.sleep(0.1)
    samples = sorted(x for x in results if isinstance(x, float))
    failures = Counter(x for x in results if isinstance(x, str))
    assert samples, (name, failures)
    events = traffic.requests[http_start:]
    assert events and traffic.thread.is_alive()
    # The client and proxy share a clock. Associate spans only for sequential
    # calls with exactly one exchange each, never by concurrent completion order.
    if len(events) == len(spans) == n:
        for (entered, finished), (end, row) in zip(spans, events):
            row["before_proxy"] = (end - entered) * 1000 - row["proxy"]
            row["after_proxy"] = (finished - end) * 1000
    requests = [row for _, row in events]
    timing = {key: percentiles(row[key] for row in requests if key in row)
              for key in sorted(set().union(*requests))}
    storage_ms = traffic.storage_ms[s3_start:]
    print(json.dumps(dict(repo=repo, variant=variant, action=name, workers=workers, ok=len(samples),
                          **({"ready_ms": ready_ms} if ready_ms is not None else {}),
                          errors=failures, seconds=round(elapsed, 4),
                          per_sec=round(len(samples) / elapsed, 2),
                          ms=percentiles(samples), http=len(requests), timing_ms=timing,
                          storage_ms=percentiles(storage_ms) if storage_ms else [],
                          storage=traffic.counts.copy() - before)), flush=True)


def benchmark(root, env, browser, credential, restart, traffic, args):
    home, client = isolated_client(root, env)
    token = credential["token"].encode()

    def run(*argv, data=None):
        result = subprocess.run(argv, cwd=home, env=client, input=data, capture_output=True, timeout=180)
        if token in result.stdout or token in result.stderr:
            raise AssertionError("Credential disclosed")
        if result.returncode and argv[:3] == ("crab", "repo", "read-dir"):
            # Count hosted read failures alongside HTTP failures. Setup and
            # correctness failures still abort the benchmark.
            error = json.loads(result.stdout)["error"]
            status = (error.get("details") or {}).get("status", error["code"])
            raise ValueError("read-dir", status)
        if result.returncode:
            raise RuntimeError((argv, result.returncode, result.stderr[:300], result.stdout[:300]))
        return result.stdout

    run("crab", "auth", "login", "--hostname", browser.host, "--with-token", data=token)
    run("crab", "auth", "setup-git")
    git_headers = {"Authorization": "Basic " + base64.b64encode(b"alice:" + token).decode(),
                   "Git-Protocol": "version=2"}
    ui_headers = {"Cookie": "; ".join(f"{k}={v}" for k, v in browser.cookies.items())}
    local = threading.local()

    def request(path, headers, body=None):
        if not hasattr(local, "conn"):
            local.conn = http.client.HTTPSConnection(browser.host, context=browser.context, timeout=45)
        local.conn.request("GET" if body is None else "POST", path, body, headers)
        response = local.conn.getresponse()
        data = response.read()
        if response.status != 200:
            raise ValueError(path, response.status)
        return data

    for index, source in enumerate(args.repo):
        path, _, subdir = source.partition(":")
        path = Path(path).resolve(strict=True)
        name = path.name
        repo = f"alice/{name}"
        url = f"https://{browser.host}/{repo}.git"
        run("crab", "repo", "create", name, "--private", "--json")
        run("git", "clone", "--bare", "--no-hardlinks", str(path), name)

        def git(*argv):
            return run("git", "-C", name, *argv).decode().strip()

        # Shallow qualification checkouts lack parents. Re-root the exact tree
        # in a private bare clone, keeping every mode, blob and tree ID intact.
        original = git("rev-parse", "HEAD")
        client.update(GIT_AUTHOR_DATE="@1700000000 +0000", GIT_COMMITTER_DATE="@1700000000 +0000")
        tip = git("commit-tree", "HEAD^{tree}", "-m", original)
        tree = git("rev-parse", f"HEAD:{subdir}")
        expected = {}
        for line in git("ls-tree", "-l", tree).splitlines():
            meta, leaf = line.split("\t")
            mode, kind, oid, size = meta.split()
            key = f"{subdir}/{leaf}" if subdir else leaf
            expected[key] = (mode, oid, None if kind == "tree" else int(size))
        print(json.dumps(dict(repo=repo, source=original, tree=tree, commit=tip,
                              entries=len(expected))), flush=True)
        git("push", url, f"{tip}:refs/heads/main")
        assert tip in git("-c", "protocol.version=2", "ls-remote", url)
        run("git", "clone", "--bare", url, f"{name}-verify")
        assert run("git", "-C", f"{name}-verify", "rev-parse", "HEAD").decode().strip() == tip

        def check(page):
            assert page["commit"] == tip and page["directory_oid"] == tree
            actual = {row["path"]: (row["mode"], row["oid"], row.get("size"))
                      for row in page["items"]}
            assert actual == expected and len(actual) == len(page["items"])

        def ui():
            query = f"/api/repos/{repo}/tree?rev=main&limit=100"
            if subdir:
                query += f"&path_hex={subdir.encode().hex()}"
            check(json.loads(request(query, ui_headers)))

        def cli():
            page = run("crab", "repo", "read-dir", *([subdir] if subdir else []),
                       "-R", repo, "--ref", "main", "--json")
            check(json.loads(page)["data"])

        def discovery():
            headers = {**git_headers, "Content-Type": "application/x-git-upload-pack-request"}
            result = request(f"/{repo}.git/git-upload-pack", headers, b"0014command=ls-refs\n00010000")
            assert f"{tip} refs/heads/main".encode() in result

        def receive():
            result = request(f"/{repo}.git/info/refs?service=git-receive-pack", git_headers)
            assert f"{tip} refs/heads/main".encode() in result

        # One RustFS dataset, account, HTTPS endpoint and CLI across both
        # binaries. Reverse order on alternate repositories to reduce drift.
        variants = [("before", args.server)]
        if args.control:
            variants.insert(0, ("control", args.control))
        if args.compare:
            variants.append(("after", args.compare))
        if index % 2:
            variants.reverse()
        actions = (ui, cli) if args.tree_only else (discovery, receive, ui, cli)
        for variant, binary in variants:
            for action in actions:
                if action in (actions[0], cli):
                    for _ in range(args.cold_runs):
                        ready_ms = restart(binary.resolve(strict=True))
                        local = threading.local()
                        time.sleep(2)
                        if action == actions[0]:
                            before = traffic.counts.copy()
                            time.sleep(2)
                            print(json.dumps(dict(repo=repo, variant=variant, action="idle", seconds=2,
                                                  storage=traffic.counts.copy() - before)), flush=True)
                        measure(traffic, repo, variant, action.__name__ + "_first", 1, 1, action, ready_ms)
                else:
                    measure(traffic, repo, variant, action.__name__ + "_first", 1, 1, action)
                for concurrency in args.workers:
                    measure(traffic, repo, variant, action.__name__, concurrency, args.requests, action)
            # Verify pack production and receive discovery on each build.
            assert tip in git("-c", "protocol.version=2", "ls-remote", url)
            git("push", "--dry-run", url, f"{tip}:refs/heads/main")
            run("git", "clone", "--bare", url, f"{name}-{variant}")
            assert run("git", "-C", f"{name}-{variant}", "rev-parse", "HEAD").decode().strip() == tip


def hosted(root, env, binary, *, scenario, run_client):
    with counted_storage(root, env) as traffic:
        if scenario == "interop":
            def measured(argv, **kwargs):
                before = traffic.counts.copy()
                start = len(traffic.requests)
                result = run_client(argv, **kwargs)
                if argv[:3] == ("crab", "storage", "copy-content") and result.returncode == 0:
                    report = json.loads(result.stdout)["data"]
                    fields = ("xet_objects", "xet_created", "lfs_objects", "lfs_uploaded")
                    phase = argv[argv.index("--live") + 1] if "--live" in argv else "offline"
                    print(json.dumps(dict(copy_content={key: report[key] for key in fields if key in report},
                                          phase=phase, storage=traffic.counts - before)), flush=True)
                elif "--content" in argv and result.returncode == 0:
                    # Includes concurrent maintenance. Keep payloads and credentials out of logs.
                    print(json.dumps(dict(content=argv[argv.index("--content") + 1],
                                          bytes=len(result.stdout), requests=len(traffic.requests) - start,
                                          storage=traffic.counts - before)), flush=True)
                return result

            return hosted_round_trip(root, env, binary, scenario=scenario,
                                     run_client=measured, observe=traffic.observe)
        hosted_round_trip(root, env, binary, run_client=run_client, observe=traffic.observe,
                          benchmark=lambda *params: benchmark(*params, traffic, args))


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Assertions required")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("crab", type=Path)
    parser.add_argument("server", type=Path)
    parser.add_argument("repo", nargs="*", help="Local source repository[:subdirectory], at most 100 entries")
    parser.add_argument("--interop", action="store_true", help="Measure large-file transfers and reads during recovery")
    parser.add_argument("--compare", type=Path)
    parser.add_argument("--control", type=Path, help="Additional server build preceding the baseline")
    parser.add_argument("--cold-runs", type=int, default=1, help="Restarts before each warm tree load")
    parser.add_argument("--tree-only", action="store_true", help="Restart directly into tree reads")
    parser.add_argument("--requests", type=int, default=40)
    parser.add_argument("--workers", type=int, nargs="+", default=[1, 4])
    args = parser.parse_args()
    if args.interop == bool(args.repo):
        parser.error("Provide local repositories or --interop")
    if args.interop and (args.compare or args.control or args.tree_only):
        parser.error("--interop runs the recovery fixture on a single build")
    if args.cold_runs < 1 or (args.cold_runs > 1 and not args.tree_only):
        parser.error("Use --tree-only for multiple cold runs. At least one run is required.")
    with tempfile.TemporaryDirectory() as directory:
        main(Path(directory), args.crab.resolve(strict=True), args.server.resolve(strict=True),
             scenario="interop" if args.interop else None, hosted=hosted)
