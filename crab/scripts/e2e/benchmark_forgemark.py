"""Compare ForgeMark branch pushes over isolated loopback HTTPS. Set TMPDIR to the workspace volume."""
import argparse
from collections import Counter
from contextlib import contextmanager
from functools import partial
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import tempfile
import threading
import time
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
                   HTTP_GIT_PROTOCOL=self.headers.get("Git-Protocol", ""))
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
    if name == "git":
        run("git", "init", "--bare", "-b", "main", "alice/perf.git")
        run("git", "-C", "alice/perf.git", "config", "http.receivepack", "true")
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
            receives = traffic.receives
            errors = traffic.http_errors.copy()
        command = ["forgemark", "-remote", f"https://{uri.netloc}", "-repos", uri.path.lstrip("/"),
                   "-insecure", "-token-file", "-", "-ref-namespace", "refs/heads/", "-strategy", "branch", "-branch-prefix", f"load{writers}/",
                   "-concurrency", str(writers), "-duration", f"{args.seconds}s", "-warmup", f"{args.warmup}s",
                   "-files-min", "1", "-files-max", "1", "-file-size", "1024", "-out", str(output)]
        subprocess.run(command, env=env, cwd=home, input=secret, capture_output=True, check=True,
                       timeout=args.seconds + args.warmup + 180)
        report = json.loads(output.read_bytes())
        result = report["levels"][0]
        counts = None
        if traffic:
            time.sleep(0.3)
            end = traffic.counts.copy()
            # Read only this writer level without moving the live server's
            # file offset. Never emit raw log lines or repository identities.
            length = os.fstat(log.fileno()).st_size - start
            groups = accepted_groups(os.pread(log.fileno(), length, start).splitlines())
            counts = end - before
            counts["receive_pack_http_200"] = traffic.receives - receives
            counts["http_errors"] = traffic.http_errors - errors
            durations = traffic.storage_ms[storage_start:]
            counts["storage_ms"] = percentiles(durations) if durations else []
            if args.settle_seconds:
                # Keep delayed maintenance visible without changing the active sample.
                time.sleep(args.settle_seconds)
                counts.update({f"tail_{k}": v for k, v in (traffic.counts - end).items()})
            counts.update(push_costs(counts, groups))
        metrics = {k: v for k, v in result.items() if isinstance(v, (int, float))}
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
    if len(tips) != 1 + sum(args.writers):
        raise AssertionError(f"Unexpected number of branches after clone: {len(tips)}")
    print(json.dumps(dict(target=name, verified_branches=len(tips))), flush=True)
    if failed:
        raise RuntimeError("ForgeMark push failures")


def control(args, name, root):
    env = dict(PATH=os.environ["PATH"], HOME=str(root), TMPDIR=str(root), GIT_CONFIG_NOSYSTEM="1",
               GIT_TERMINAL_PROMPT="0", GIT_AUTHOR_NAME="Writer", GIT_COMMITTER_NAME="Writer",
               GIT_AUTHOR_EMAIL="writer@example.test", GIT_COMMITTER_EMAIL="writer@example.test",
               SSL_CERT_FILE=str(root / "public-ca.crt"), GIT_SSL_CAINFO=str(root / "public-ca.crt"))

    def run(*cmd):
        subprocess.run(cmd, cwd=root, env=env, capture_output=True, check=True, timeout=60)

    certificates(run, root, "public", "rsa:2048")
    upstream, front = port(), port()
    while upstream <= front <= upstream + 2:
        front = port()
    origin = f"https://127.0.0.1:{front}"
    (root / "Caddyfile").write_text(f"""{{
 admin off
 auto_https off
}}
{origin} {{
 bind 127.0.0.1
 tls "{root}/public.crt" "{root}/public.key"
 reverse_proxy 127.0.0.1:{upstream}
}}
""")
    with backend(name, root, env, upstream, run), process(root, env, front, "caddy", "run", "--config", "Caddyfile"):
        benchmark(args, name, root, env, f"{origin}/alice/perf.git")


def hosted(root, env, binary, *, scenario, run_client, args):
    def exercise(root, env, browser, credential, restart):
        home, client = isolated_client(root, env)
        token = credential["token"].encode()

        def crab(*cmd, data=None):
            return run_client(["crab", *cmd], cwd=home, env=client, capture_output=True,
                              check=True, input=data, timeout=180).stdout

        crab("auth", "login", "--hostname", browser.host, "--with-token", data=token)
        crab("auth", "setup-git")
        url = json.loads(crab("repo", "create", "perf", "--private", "--json"))["data"]["cloneUrl"]
        # ForgeMark resets each agent to an orphan history every 128 commits.
        # Only its disposable branches need rewrites. A policy rejection is
        # otherwise reported as a CAS loss even with one writer per branch.
        identity = next(r["id"] for r in browser.request("/api/repos")["repositories"]
                        if r["owner"] == "alice" and r["name"] == "perf")
        rule = dict(id=str(uuid.uuid4()), name="ForgeMark agent resets", target="branch",
                    enforcement="active", include=[f"load{n}/**" for n in args.writers],
                    exclude=[], force_pushes="allow", restrict_creations=False,
                    restrict_deletions=False, require_pull_request=False, required_approvals=0,
                    required_code_owner_reviews=False, required_checks=[], required_integrations=[])
        browser.request("/api/repos/alice/perf/rulesets", dict(expected_version=0, rulesets=[rule]),
                        "PUT", repository=identity)
        benchmark(args, "crab", home, client, url, token, traffic, lambda: restart(binary), log)

    # Discard everything except accepted group sizes. Raw server logs never
    # leave the isolated process and temporary workspace.
    env.update(NO_COLOR="1", RUST_LOG="crab_server::git::receive::batch=info")
    with counted_storage(root, env) as traffic, tempfile.TemporaryFile() as log:
        try:
            hosted_round_trip(root, env, binary, benchmark=exercise, observe=traffic.observe, server_stderr=log)
        finally:
            log.seek(0)
            print(json.dumps(dict(target="crab", accepted_groups=accepted_groups(log))), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--targets", nargs="+", choices=["git", "enroute", "crab"], default=["git", "enroute", "crab"])
    parser.add_argument("--writers", type=int, nargs="+", default=[1, 4])
    parser.add_argument("--seconds", type=int, default=30)
    parser.add_argument("--warmup", type=int, default=5)
    parser.add_argument("--settle-seconds", type=int, default=0, help="Sample idle storage traffic after each Crab level")
    parser.add_argument("--bin", type=Path, default=Path("target/debug"))
    args = parser.parse_args()
    if not __debug__ or min(args.writers) < 1 or args.seconds < 1 or min(args.warmup, args.settle_seconds) < 0:
        parser.error("Require assertions, positive writers and seconds, and nonnegative warmup and settle times")
    if len(set(args.writers)) != len(args.writers):
        parser.error("Writer levels must be distinct")
    for target in args.targets:
        with tempfile.TemporaryDirectory() as directory:
            if target == "crab":
                main(Path(directory), (args.bin / "crab").resolve(strict=True),
                     (args.bin / "crab-server").resolve(strict=True), hosted=partial(hosted, args=args))
            else:
                control(args, target, Path(directory))
