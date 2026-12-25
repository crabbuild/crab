"""Compare ForgeMark workloads over isolated loopback HTTPS. Set TMPDIR to the workspace volume.

The default strategy pushes branches. Clone and session read a seeded base branch.
"""
import argparse
from collections import Counter
from contextlib import ExitStack, contextmanager
from functools import partial
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import random
import re
import socket
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.request
import uuid
from urllib.parse import urlsplit

from benchmark_hosted_git import counted_storage, percentiles
from hosted_git import certificates, hosted_round_trip, isolated_client, port
from run_serverless_git_rustfs import main


class GitBackend(BaseHTTPRequestHandler):
    """CGI adapter for stock Git. Only expose the disposable bare repository."""

    def log_message(self, *args):
        pass

    def do_GET(self):
        uri = urlsplit(self.path)
        if uri.path not in ("/alice/perf.git/info/refs", "/alice/perf.git/git-receive-pack",
                            "/alice/perf.git/git-upload-pack"):
            return self.send_error(404)
        if self.headers.get("Transfer-Encoding"):
            return self.send_error(411)
        length = self.headers.get("Content-Length", "0")
        env = dict(self.server.env, GIT_PROJECT_ROOT=self.server.env["HOME"], GIT_HTTP_EXPORT_ALL="1",
                   PATH_INFO=uri.path, QUERY_STRING=uri.query, REQUEST_METHOD=self.command,
                   CONTENT_TYPE=self.headers.get("Content-Type", ""), CONTENT_LENGTH=length,
                   HTTP_GIT_PROTOCOL=self.headers.get("Git-Protocol", ""),
                   # Git compresses requests that name many refs.
                   HTTP_CONTENT_ENCODING=self.headers.get("Content-Encoding", ""))
        response = subprocess.run(["git", "http-backend"], env=env, cwd=env["HOME"],
                                  input=self.rfile.read(int(length)), capture_output=True, timeout=120)
        headers, _, body = response.stdout.partition(b"\r\n\r\n")
        if response.returncode or b"Status:" in headers:
            return self.send_error(502)
        self.send_response(200)
        self.flush_headers()
        self.wfile.write(headers + b"\r\n\r\n" + body)

    do_POST = do_GET


@contextmanager
def process(root, env, address, *args):
    with subprocess.Popen(args, env=env, cwd=root, stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL) as child:
        try:
            for _ in range(200):
                try:
                    with socket.create_connection(("127.0.0.1", address), timeout=1):
                        break
                except OSError:
                    if child.poll() is not None:
                        raise RuntimeError(f"{args[0]} exited during startup")
                    time.sleep(0.1)
            else:
                raise TimeoutError(args[0])
            yield
        finally:
            child.terminate()
            try:
                child.wait(timeout=20)
            except subprocess.TimeoutExpired:
                child.kill()


@contextmanager
def backend(name, root, env, upstream, run):
    if name in ("git", "git-fsync"):
        run("git", "init", "--bare", "-b", "main", "alice/perf.git")
        run("git", "-C", "alice/perf.git", "config", "http.receivepack", "true")
        # By default Git replies before a small push's objects and refs are on disk.
        if name == "git-fsync":
            run("git", "-C", "alice/perf.git", "config", "core.fsync", "all")
        with ThreadingHTTPServer(("127.0.0.1", upstream), GitBackend) as http:
            http.env = env
            thread = threading.Thread(target=http.serve_forever)
            thread.start()
            try:
                yield
            finally:
                http.shutdown()
                thread.join()
    else:
        with process(root, env, upstream + 1, "enroute", "dev", "--port-base", str(upstream),
                     "--dir", str(root / "enroute")):
            run("enroute", "repo", "create", "--api", f"http://127.0.0.1:{upstream+1}", "alice/perf")
            yield


def accepted_groups(lines):
    groups = Counter()
    for line in lines:
        if b"Git publication group decision" in line and b"accepted=true" in line:
            groups[int(re.search(rb"count=(\d+)", line)[1])] += 1
    return groups


def server_events(lines):
    """Summarize fixed event names and their numbers. Raw lines name repositories."""
    def number(name, line):
        return float(re.search(name + rb"=([\d.eE+-]+)", line)[1])

    phases, installs, leases, renewals = {}, Counter(), Counter(), []
    fenced = expired = 0
    for line in lines:
        if b"Git receive phase completed" in line:
            phase = re.search(rb'phase="(\w+)"', line)[1].decode()
            phases.setdefault(phase, []).append(number(rb"elapsed_ms", line))
        elif b"accepted Git pushes reached the origin" in line:
            installs[int(number(rb"entries", line))] += 1
            phases.setdefault("origin", []).append(number(rb"elapsed_ms", line))
        elif b"Repository owner confirmed" in line:
            # A replica that forwards a request and the owner that serves it
            # each confirm the owner once.
            phases.setdefault("owner", []).append(number(rb"elapsed_ms", line))
        elif b"Git push authority expired" in line:
            expired += 1
        elif b'event="node_lease_attempt"' in line:
            leases[re.search(rb'outcome="(\w+)"', line)[1].decode()] += 1
            renewals.append(number(rb"elapsed_ms", line))
        elif b"SELF-FENCE" in line:
            fenced += 1
    return dict(phase_ms={k: percentiles(v) for k, v in phases.items()}, origin_batches=installs,
                lease_attempts=leases, slowest_lease_ms=max(renewals, default=None),
                fenced=fenced, expired_authority=expired)


def push_costs(counts, groups):
    # Each completed origin call belongs to exactly one path, including
    # range reads, failed conditionals, retries and batch deletes.
    active = sum(v for k, v in counts.items() if k.startswith("path_"))
    tail = sum(v for k, v in counts.items() if k.startswith("tail_path_"))
    return dict(active_requests=active, total_requests=active + tail,
                total_puts=counts.get("PUT", 0) + counts.get("tail_PUT", 0),
                grouped_receives=sum(size * n for size, n in groups.items()),
                group_commits=sum(groups.values()))


def benchmark(args, name, home, env, url, secret=b"unused", traffic=None, restart=None, log=None):
    def git(*cmd):
        proc = subprocess.run(["git", *cmd], env=env, cwd=home, capture_output=True, timeout=180)
        if proc.returncode:
            status = re.search(rb"(?:returned error: |HTTP )(\d{3})", proc.stderr)
            code = status[1].decode() if status else "unknown"
            raise RuntimeError(f"git {cmd[0]} exited {proc.returncode}, HTTP status {code}")
        return proc.stdout

    git("init", "-b", "main", "seed")
    for number in range(args.seed_files):
        # Incompressible content of a fixed size makes clone transfers comparable.
        path = home / "seed" / f"dir{number % 64}" / f"file{number}.bin"
        path.parent.mkdir(exist_ok=True)
        path.write_bytes(random.Random(number).randbytes(args.seed_bytes))
    git("-C", "seed", "add", "--all")
    git("-C", "seed", "commit", "--allow-empty", "-m", "seed")
    git("-C", "seed", "push", url, "main")
    uri = urlsplit(url)
    failed = False
    for writers in args.writers:
        output = home / f"result-{writers}.json"
        if traffic:
            time.sleep(0.3)
            start = os.fstat(log.fileno()).st_size
            before = traffic.counts.copy()
            storage_start = len(traffic.storage_ms)
            git_start = len(traffic.git_ms)
            window = [time.time()]
            receives = traffic.receives
            errors = traffic.http_errors.copy()
        command = ["forgemark", "-remote", f"https://{uri.netloc}", "-repos", uri.path.lstrip("/"),
                   "-insecure", "-token-file", "-", "-ref-namespace", "refs/heads/",
                   "-strategy", args.strategy, "-branch-prefix", f"load{writers}/",
                   "-concurrency", str(writers), "-duration", f"{args.seconds}s", "-warmup", f"{args.warmup}s",
                   "-files-min", "1", "-files-max", "1", "-file-size", "1024", "-out", str(output)]
        if args.strategy != "branch":
            command += ["-base-ref", "main", "-clone-depth", str(args.clone_depth)]
        subprocess.run(command, env=env, cwd=home, input=secret, capture_output=True, check=True,
                       timeout=args.seconds + args.warmup + 180)
        report = json.loads(output.read_bytes())
        result = report["levels"][0]
        counts = None
        if traffic:
            window.append(time.time())
            time.sleep(0.3)
            end = traffic.counts.copy()
            # Read only this writer level without moving the live server's
            # file offset. Never emit raw log lines or repository identities.
            length = os.fstat(log.fileno()).st_size - start
            lines = os.pread(log.fileno(), length, start).splitlines()
            groups = accepted_groups(lines)
            counts = dict(end - before)
            counts.update(server_events(lines))
            counts["receive_pack_http_200"] = traffic.receives - receives
            counts["http_errors"] = traffic.http_errors - errors
            durations = traffic.storage_ms[storage_start:]
            counts["storage_ms"] = percentiles(durations) if durations else []
            requests = {}
            for kind, elapsed in traffic.git_ms[git_start:]:
                requests.setdefault(kind, []).append(elapsed)
            counts["git_ms"] = {k: percentiles(v) for k, v in requests.items()}
            # Even an idle node renews its lease, so a long gap is a stall.
            times = sorted([*window, *(t for t in traffic.storage_at if window[0] < t < window[1])])
            counts["longest_storage_gap_s"] = round(max(b - a for a, b in zip(times, times[1:])), 3)
            if args.settle_seconds:
                # Keep delayed maintenance visible without changing the active sample.
                time.sleep(args.settle_seconds)
                counts.update({f"tail_{k}": v for k, v in (traffic.counts - end).items()})
            counts.update(push_costs(counts, groups))
        metrics = {k: v for k, v in result.items() if isinstance(v, (int, float))}
        metrics["nodes"] = args.nodes if name in ("crab", "enroute-fleet") else 1
        print(json.dumps(dict(target=name, storage=counts, **metrics)), flush=True)
        if not result["ok"] or result["ok"] != result["pushes"] or result["cancelled"]:
            failed = True
    advertised = sorted(git("-C", "seed", "ls-remote", "--heads", url).splitlines())
    if restart:
        restart()
    git("clone", "--mirror", url, "verify")
    git("-C", "verify", "fsck", "--strict")
    tips = sorted(git("-C", "verify", "for-each-ref", "--format=%(objectname)%09%(refname)",
                      "refs/heads/").splitlines())
    if tips != advertised:
        raise AssertionError("Mirror differs from the tips advertised after ForgeMark")
    if args.strategy == "branch" and len(tips) != 1 + sum(args.writers):
        raise AssertionError(f"Unexpected number of branches after clone: {len(tips)}")
    print(json.dumps(dict(target=name, verified_branches=len(tips))), flush=True)
    if failed:
        raise RuntimeError("ForgeMark operations failed")


@contextmanager
def proxy(root, env, upstreams):
    """Serve the given local ports under one HTTPS origin, as Crab's harness does for its nodes."""
    front = port()
    origin = f"https://127.0.0.1:{front}"
    (root / "Caddyfile").write_text(f"""{{
 admin off
 auto_https off
}}
{origin} {{
 bind 127.0.0.1
 tls "{root}/public.crt" "{root}/public.key"
 reverse_proxy {" ".join(f"127.0.0.1:{upstream}" for upstream in upstreams)}
}}
""")
    with process(root, env, front, "caddy", "run", "--config", "Caddyfile"):
        yield origin


def control(args, name, root):
    env = dict(PATH=os.environ["PATH"], HOME=str(root), TMPDIR=str(root), GIT_CONFIG_NOSYSTEM="1",
               GIT_TERMINAL_PROMPT="0", GIT_AUTHOR_NAME="Writer", GIT_COMMITTER_NAME="Writer",
               GIT_AUTHOR_EMAIL="writer@example.test", GIT_COMMITTER_EMAIL="writer@example.test",
               SSL_CERT_FILE=str(root / "public-ca.crt"), GIT_SSL_CAINFO=str(root / "public-ca.crt"))

    def run(*cmd):
        subprocess.run(cmd, cwd=root, env=env, capture_output=True, check=True, timeout=60)

    certificates(run, root, "public", "rsa:2048")
    upstream = port()
    with backend(name, root, env, upstream, run), proxy(root, env, [upstream]) as origin:
        benchmark(args, name, root, env, f"{origin}/alice/perf.git")


def enroute_fleet(root, env, binary, *, scenario, run_client, args):
    """Enroute as it replicates in production: each node holds the logs and serves Git, and a majority
    of them has every write on disk before the reply. Object storage is the same as Crab's."""
    env = dict(env, SSL_CERT_FILE=str(root / "public-ca.crt"), GIT_SSL_CAINFO=str(root / "public-ca.crt"))

    def run(*cmd):
        subprocess.run(cmd, cwd=root, env=env, capture_output=True, check=True, timeout=60)

    def replicas(address):
        try:
            with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(
                    f"http://127.0.0.1:{address}/status", timeout=5) as reply:
                return json.load(reply)["consensus"]["repos"]
        except (OSError, urllib.error.URLError, KeyError):
            return None

    def wait(condition, problem):
        deadline = time.monotonic() + 60
        while not condition():
            if time.monotonic() > deadline:
                raise TimeoutError(problem)
            time.sleep(0.2)

    certificates(run, root, "public", "rsa:2048")
    nodes = [(root / f"enroute-{number}.toml", port(), port(), port()) for number in range(args.nodes)]
    with ExitStack() as stack:
        for config, git, api, internal in nodes:
            config.write_text(f"""
[bucket]
uri = "s3://crab-test/enroute?region=us-east-1&endpoint={env['AWS_ENDPOINT_URL']}&allow_http=true"
[bucket.credentials]
access_key_id = "${{AWS_ACCESS_KEY_ID}}"
secret_access_key = "${{AWS_SECRET_ACCESS_KEY}}"
[node]
data_dir = "{config.with_suffix('')}"
internal_listen = "127.0.0.1:{internal}"
advertise_url = "http://127.0.0.1:{internal}"
[listen]
git = "127.0.0.1:{git}"
api = "127.0.0.1:{api}"
""")
            stack.enter_context(process(root, env, git, "enroute", "--config", f"file://{config}"))
            wait(lambda: replicas(internal) is not None, "An Enroute node did not become ready")
        run("enroute", "repo", "create", "--api", f"http://127.0.0.1:{nodes[0][2]}", "alice/perf")
        wait(lambda: all(replicas(internal) for *_, internal in nodes), "The repository lacks a replica")
        origin = stack.enter_context(proxy(root, env, [git for _, git, *_ in nodes]))
        benchmark(args, "enroute-fleet", root, env, f"{origin}/alice/perf.git")


def hosted(root, env, binary, *, scenario, run_client, args):
    def exercise(root, env, browser, credential, restart):
        home, client = isolated_client(root, env)
        token = credential["token"].encode()

        def crab(*cmd, data=None):
            return run_client(["crab", *cmd], cwd=home, env=client, capture_output=True,
                              check=True, input=data, timeout=180).stdout

        crab("auth", "login", "--hostname", browser.host, "--with-token", data=token)
        crab("auth", "setup-git")
        owner = "engineering" if args.organization else "alice"
        url = json.loads(crab("repo", "create", f"{owner}/perf", "--private", "--json"))["data"]["cloneUrl"]
        # ForgeMark resets each agent to an orphan history every 128 commits.
        # Only its disposable branches need rewrites. A policy rejection is
        # otherwise reported as a CAS loss even with one writer per branch.
        # Another replica lists the repository after its next catalog refresh.
        deadline = time.monotonic() + 60
        while not (identity := next((r["id"] for r in browser.request("/api/repos")["repositories"]
                                     if r["owner"] == owner and r["name"] == "perf"), None)):
            if time.monotonic() > deadline:
                raise RuntimeError("The new repository is missing from the catalog")
            time.sleep(0.2)
        rule = dict(id=str(uuid.uuid4()), name="ForgeMark agent resets", target="branch",
                    enforcement="active", include=[f"load{n}/**" for n in args.writers],
                    exclude=[], force_pushes="allow", restrict_creations=False,
                    restrict_deletions=False, require_pull_request=False, required_approvals=0,
                    required_code_owner_reviews=False, required_checks=[], required_integrations=[])
        browser.request(f"/api/repos/{owner}/perf/rulesets", dict(expected_version=0, rulesets=[rule]),
                        "PUT", repository=identity)
        benchmark(args, "crab", home, client, url, token, traffic, lambda: restart(binary), log)

    # Keep only fixed event names and numbers. Raw server logs never leave the
    # isolated process and temporary workspace.
    env.update(NO_COLOR="1", RUST_LOG="crab_server::git::receive=info,crab_remote::prepare=info,"
                                      "crab_server::server::http::owner=debug,cellar::actor=info")
    with counted_storage(root, env) as traffic, tempfile.TemporaryFile() as log:
        try:
            hosted_round_trip(root, env, binary, benchmark=exercise, observe=traffic.observe,
                              server_stderr=log, nodes=args.nodes)
        finally:
            log.seek(0)
            print(json.dumps(dict(target="crab", accepted_groups=accepted_groups(log))), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--targets", nargs="+", choices=["git", "git-fsync", "enroute", "enroute-fleet", "crab"],
                        default=["git", "enroute", "crab"])
    parser.add_argument("--writers", type=int, nargs="+", default=[1, 4])
    parser.add_argument("--seconds", type=int, default=30)
    parser.add_argument("--warmup", type=int, default=5)
    parser.add_argument("--settle-seconds", type=int, default=0, help="Sample idle storage traffic after each Crab level")
    parser.add_argument("--strategy", choices=["branch", "clone", "session"], default="branch")
    parser.add_argument("--clone-depth", type=int, default=1, help="Clone and session only. 0 clones the full history")
    parser.add_argument("--seed-files", type=int, default=0, help="Files in the base branch")
    parser.add_argument("--seed-bytes", type=int, default=4096, help="Size of each base branch file")
    parser.add_argument("--nodes", type=int, default=1,
                        help="Servers of Crab and enroute-fleet behind the proxy. With one Crab server, object "
                             "storage proves each commit. With more, fsyncs on the nodes do")
    parser.add_argument("--organization", action="store_true",
                        help="Crab only. An organization's repository checks membership and policy as well")
    parser.add_argument("--bin", type=Path, default=Path("target/debug"))
    args = parser.parse_args()
    if not __debug__ or min(args.writers) < 1 or args.seconds < 1 or args.nodes < 1 or min(
            args.warmup, args.settle_seconds, args.clone_depth, args.seed_files, args.seed_bytes) < 0:
        parser.error("Require assertions, positive writers, seconds and nodes, and no negative values")
    if len(set(args.writers)) != len(args.writers):
        parser.error("Writer levels must be distinct")
    for target in args.targets:
        with tempfile.TemporaryDirectory() as directory:
            if target == "crab":
                main(Path(directory), (args.bin / "crab").resolve(strict=True),
                     (args.bin / "crab-server").resolve(strict=True), hosted=partial(hosted, args=args))
            elif target == "enroute-fleet":
                main(Path(directory), Path("unused"), "enroute", hosted=partial(enroute_fleet, args=args))
            else:
                control(args, target, Path(directory))
