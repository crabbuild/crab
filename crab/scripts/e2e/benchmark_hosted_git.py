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
import subprocess
import tempfile
import threading
import time
from urllib.parse import unquote, urlsplit

from hosted_git import hosted_round_trip, isolated_client, port
from run_serverless_git_rustfs import main


@contextmanager
def counted_storage(root, env):
    """Count all completed S3 requests, including retries and concurrent maintenance."""
    counts = Counter()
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
            if method == "GET" and "list-type=" in uri.query:
                method = "LIST"
            elif method == "GET" and "Range" in request["headers"]:
                method = "RANGE"
            # Never retain request headers, object names or signed query strings.
            counts[method] += 1
            counts["out_bytes"] += event["size"]
            counts["in_bytes"] += event["bytes_read"]
            if "/v2/" in unquote(request["uri"]):
                counts[f"v2_{method}"] += 1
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
            yield counts
            assert counts["PUT"] and counts["GET"] and thread.is_alive()
        finally:
            child.terminate()
            child.wait(timeout=15)
            thread.join()


def measure(counts, repo, variant, name, workers, n, action):
    def one(_):
        start = time.perf_counter()
        try:
            action()
        except (OSError, ValueError, http.client.HTTPException, subprocess.SubprocessError) as error:
            return str(error.args[1]) if isinstance(error, ValueError) and len(error.args) == 2 else type(error).__name__
        return (time.perf_counter() - start) * 1000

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
        before = counts.copy()
        start = time.perf_counter()
        results = list(pool.map(one, range(n)))
        elapsed = time.perf_counter() - start
    time.sleep(0.1)
    samples = sorted(x for x in results if isinstance(x, float))
    failures = Counter(x for x in results if isinstance(x, str))
    assert samples, (name, failures)
    print(json.dumps(dict(repo=repo, variant=variant, action=name, workers=workers, ok=len(samples),
                          errors=failures, seconds=round(elapsed, 4),
                          per_sec=round(len(samples) / elapsed, 2),
                          ms=[round(samples[math.ceil(p * len(samples)) - 1], 2)
                              for p in (0.50, 0.95, 0.99)],
                          storage=counts.copy() - before)), flush=True)


def benchmark(root, env, browser, credential, restart, counts, args):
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
        if args.compare:
            variants.append(("after", args.compare))
        if index % 2:
            variants.reverse()
        actions = (ui, cli) if args.tree_only else (discovery, receive, ui, cli)
        for variant, binary in variants:
            for action in actions:
                if action in (actions[0], cli):
                    restart(binary.resolve(strict=True))
                    local = threading.local()
                    time.sleep(2)
                    if action == actions[0]:
                        before = counts.copy()
                        time.sleep(2)
                        print(json.dumps(dict(repo=repo, variant=variant, action="idle", seconds=2,
                                              storage=counts.copy() - before)), flush=True)
                measure(counts, repo, variant, action.__name__ + "_first", 1, 1, action)
                for concurrency in args.workers:
                    measure(counts, repo, variant, action.__name__, concurrency, args.requests, action)
            # Verify pack production and receive discovery on each build.
            assert tip in git("-c", "protocol.version=2", "ls-remote", url)
            git("push", "--dry-run", url, f"{tip}:refs/heads/main")
            run("git", "clone", "--bare", url, f"{name}-{variant}")
            assert run("git", "-C", f"{name}-{variant}", "rev-parse", "HEAD").decode().strip() == tip


def hosted(root, env, binary, *, scenario, run_client):
    with counted_storage(root, env) as counts:
        hosted_round_trip(root, env, binary, run_client=run_client, benchmark=lambda *params: benchmark(*params, counts, args))


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Assertions required")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("crab", type=Path)
    parser.add_argument("server", type=Path)
    parser.add_argument("repo", nargs="+", help="Local source repository[:subdirectory], at most 100 entries")
    parser.add_argument("--compare", type=Path)
    parser.add_argument("--tree-only", action="store_true", help="Restart directly into tree reads")
    parser.add_argument("--requests", type=int, default=40)
    parser.add_argument("--workers", type=int, nargs="+", default=[1, 4])
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        main(Path(directory), args.crab.resolve(strict=True), args.server.resolve(strict=True), hosted=hosted)
