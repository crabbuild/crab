"""Compare ForgeMark workloads over isolated loopback HTTPS. Set TMPDIR to the workspace volume.

The default strategy pushes branches. Clone and session read a seeded base branch.
"""
import argparse
from bisect import bisect_right
from collections import Counter
from concurrent.futures import ThreadPoolExecutor, as_completed
from contextlib import ExitStack, contextmanager, nullcontext
from functools import partial
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import random
import re
import secrets
import shutil
import socket
import ssl
import subprocess
import tempfile
import threading
import time
import tomllib
import urllib.error
import urllib.request
from urllib.parse import urlsplit

from benchmark_git_origin import Origin
from benchmark_hosted_git import Traffic, counted_storage, percentiles
from git_push_stream import PushStream
from hosted_git import certificates, hosted_round_trip, isolated_client, port
from run_serverless_git_rustfs import main


SESSION_CHANGES = 5


class GitHTTPServer(ThreadingHTTPServer):
    # Older Python versions queue just five connections. A writer burst can
    # overflow that queue and cause proxy 502s before Git sees the request.
    request_queue_size = socket.SOMAXCONN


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
def process(root, env, address, *args, traffic=None):
    with subprocess.Popen(args, env=env, cwd=root, stdout=subprocess.PIPE if traffic else subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL) as child:
        if traffic:
            traffic.observe(child.stdout)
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
            if traffic:
                traffic.thread.join()


@contextmanager
def backend(name, root, env, upstream, run):
    if name in ("git", "git-fsync"):
        run("git", "init", "--bare", "-b", "main", "alice/perf.git")
        run("git", "-C", "alice/perf.git", "config", "http.receivepack", "true")
        # By default Git replies before a small push's objects and refs are on disk.
        if name == "git-fsync":
            run("git", "-C", "alice/perf.git", "config", "core.fsync", "all")
        with GitHTTPServer(("127.0.0.1", upstream), GitBackend) as http:
            http.env = env
            thread = threading.Thread(target=http.serve_forever)
            thread.start()
            try:
                yield
            finally:
                http.shutdown()
                thread.join()
    elif name == "gitaly":
        # Disposable bare storage. The adapter only serves this fixed project.
        run("git", "init", "--bare", "-b", "main", "storage/fixture.git")
        gitaly = shutil.which("gitaly")
        if not gitaly or not shutil.which("gitaly-bench"):
            raise RuntimeError("Add gitaly and gitaly-bench to PATH for the Gitaly control")
        (root / "run").mkdir()
        address = port()
        (root / ".gitlab_shell_secret").write_text(secrets.token_hex(32))
        config = root / "gitaly.toml"
        config.write_text(f'''listen_addr = "127.0.0.1:{address}"
socket_path = "{root}/g.sock"
bin_dir = "{Path(gitaly).parent}"
runtime_dir = "{root}/run"
[gitlab]
url = "http://127.0.0.1:{upstream}"
[[storage]]
name = "default"
path = "{root}/storage"
''')
        server_env = dict(env, GITALY_TESTING_GIT_BINARY=shutil.which("git"))
        with process(root, server_env, address, "gitaly", config), process(
            root, env, upstream, "gitaly-bench", root / "g.sock", str(upstream)
        ):
            yield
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


def receive_slices(requests, start, seconds):
    """Expose stalls hidden by one aggregate rate. Each row covers ten complete seconds."""
    intervals = [[] for _ in range(seconds // 10)]
    for kind, elapsed, end, status in requests:
        index = int((end - start) // 10)
        if kind == "git-receive-pack" and status == 200 and 0 <= index < len(intervals):
            intervals[index].append(elapsed)
    return [[i * 10, len(values), *(percentiles(values) if values else [])]
            for i, values in enumerate(intervals)]


def git_http_metrics(requests, result):
    """Count the whole level, including warmup. ForgeMark owns the timed score."""
    durations = {}
    errors = Counter()
    for kind, elapsed, _, status in requests:
        if status == 200:
            durations.setdefault(kind, []).append(elapsed)
        elif status >= 400:
            errors[str(status)] += 1
    uploads = len(durations.get("git-upload-pack", ()))
    if uploads < result.get("clone_ok", 0):
        raise RuntimeError("Missing clone responses in the proxy log")
    return dict(receive_pack_http_200=len(durations.get("git-receive-pack", ())),
                upload_pack_http_200=uploads, http_errors=errors,
                git_ms={kind: percentiles(values) for kind, values in durations.items()})


def failure_counts(lines):
    # A Git client sees the same HTTP 503 for different owner and receive errors.
    # Keep only known event names. Error details can identify the repository.
    events = (b"Git receive failed", b"Git repository read failed", b"Repository owner is unknown",
              b"Repository owner could not be confirmed", b"cell_overload_refused",
              b"Repository owner transport failed", b"Repository moved while its owner was asked",
              b"Accepted Git pushes are not installed yet", b"Git push append is unresolved",
              b"Git push outcome is unknown", b"Git push authority expired", b"SELF-FENCE",
              b"accepted Git pushes wait for the origin",
              b"node_lease_watchdog_fence", b"node_lease_record_missing_fence",
              b"node_lease_record_mismatch_fence", b"the conditional-write probe could not",
              b"fleet storage contract is violated", b"connection closed before message completed")
    return Counter(event.decode() for line in lines for event in events if event in line)


def server_events(lines):
    """Summarize fixed event names and their numbers. Raw lines name repositories."""
    def number(name, line):
        return float(re.search(name + rb"=([\d.eE+-]+)", line)[1])

    phases, appends, installs, leases, renewals = {}, Counter(), Counter(), Counter(), []
    waits = Counter()
    fenced = expired = saturated = queue_expirations = skipped_pushes = 0
    for line in lines:
        if b"Git receive phase completed" in line:
            phase = re.search(rb'phase="(\w+)"', line)[1].decode()
            if phase == "durability_wait":
                confirmed = re.search(rb"confirmed=(true|false)", line)[1] == b"true"
                waits["confirmed" if confirmed else "uncertain"] += 1
            phases.setdefault(phase, []).append(number(rb"elapsed_ms", line))
        elif b"Git push log append committed" in line:
            appends[int(number(rb"count", line))] += 1
            # These are per command. The append phase above is per writer.
            if b"queue_ms=" in line and b"command_ms=" in line:
                phases.setdefault("append_queue", []).append(number(rb"queue_ms", line))
                phases.setdefault("append_command", []).append(number(rb"command_ms", line))
        elif b'event="log_ship_round"' in line:
            # These samples describe replication rounds. One round can cover
            # several pushes and a peer can report a later, redundant ack.
            phases.setdefault("capture", []).append(number(rb"capture_ms", line))
            phases.setdefault("capture_fsync", []).append(number(rb"fsync_us", line) / 1000)
            phases.setdefault("capture_write", []).append(number(rb"file_write_us", line) / 1000)
            phases.setdefault("ship", []).append(number(rb"ship_ms", line))
        elif b'event="log_append_serve"' in line:
            phases.setdefault("follower_fsync", []).append(number(rb"state_fsync_us", line) / 1000)
        elif b'event="log_append_rtt"' in line:
            phases.setdefault("follower_rtt", []).append(number(rb"rtt_ms", line))
        elif b"accepted Git pushes reached the origin" in line:
            installs[int(number(rb"entries", line))] += 1
            phases.setdefault("origin", []).append(number(rb"elapsed_ms", line))
        elif b"Git push log moved to the origin's current runs" in line:
            phases.setdefault("rebase", []).append(number(rb"elapsed_ms", line))
        elif b"Git checkpoint phase completed" in line:
            phase = re.search(rb'phase="(\w+)"', line)[1].decode()
            phases.setdefault(f"checkpoint_{phase}", []).append(number(rb"elapsed_ms", line))
        elif b"Repository owner confirmed" in line:
            # A replica that forwards a request and the owner that serves it
            # each confirm the owner once.
            phases.setdefault("owner", []).append(number(rb"elapsed_ms", line))
        elif b"Git push authority expired" in line:
            expired += 1
        elif b"Git push grants expired in queue" in line:
            queue_expirations += 1
            skipped_pushes += int(number(rb"count", line))
        elif b"cell_overload_refused" in line:
            # Cellar reports the first refusal in each saturation period.
            saturated += 1
        elif b'event="node_lease_attempt"' in line:
            leases[re.search(rb'outcome="(\w+)"', line)[1].decode()] += 1
            renewals.append(number(rb"elapsed_ms", line))
        elif b"SELF-FENCE" in line:
            fenced += 1
    return dict(phase_ms={k: percentiles(v) for k, v in phases.items()},
                phase_max_ms={k: round(max(v), 3) for k, v in phases.items()},
                log_appends=appends, origin_batches=installs,
                publication_waits=waits,
                lease_attempts=leases, slowest_lease_ms=max(renewals, default=None),
                fenced=fenced, expired_authority=expired, cell_saturation_events=saturated,
                queue_expirations=queue_expirations, skipped_append_pushes=skipped_pushes)


def push_costs(counts, groups):
    # Each completed origin call belongs to exactly one path, including
    # range reads, failed conditionals, retries and batch deletes.
    active = sum(v for k, v in counts.items() if k.startswith("path_"))
    tail = sum(v for k, v in counts.items() if k.startswith("tail_path_"))
    return dict(active_requests=active, total_requests=active + tail,
                total_puts=counts.get("PUT", 0) + counts.get("tail_PUT", 0),
                grouped_receives=sum(size * n for size, n in groups.items()),
                group_commits=sum(groups.values()))


def successful_level(result):
    if result.get("strategy") in ("fetch", "pull"):
        return result["ok"] > 0 and result["ok"] == result["reads"]
    # Session workloads count failed clones separately from pushes.
    return (result["ok"] > 0 and result["ok"] == result["pushes"]
            and not result["cancelled"] and not result.get("clone_errors")
            and (result.get("strategy") not in ("clone", "session")
                 or result.get("clones", 0) > 0 and result["clones"] == result.get("clone_ok")))


def verify_branch_progress(subjects, levels):
    # ForgeMark resets history every 128 commits, but keeps numbering each
    # agent's commits from zero across resets, including the warmup.
    for writers, run_id, ok, receives in levels:
        attempts = 0
        for agent in range(writers):
            ref = f"refs/heads/load{writers}/{run_id}-c{writers}-a{agent}"
            match = re.fullmatch(fr"agent {agent} commit (\d+)", subjects.get(ref, ""))
            if not match:
                raise AssertionError(f"Missing or incorrect writer tip for {ref}")
            attempts += int(match[1]) + 1
        if attempts < ok or attempts != receives:
            raise AssertionError(f"{writers} writers reached {attempts} attempts, "
                                 f"observed {ok} timed successes and {receives} HTTP 200 receives")


def verify_writer_tips(git, tips, levels):
    if len(tips) != 1 + sum(writers for writers, *_ in levels):
        raise AssertionError(f"Unexpected number of branches after clone: {len(tips)}")
    subjects = git("-C", "verify", "for-each-ref", "--format=%(refname)%09%(subject)", "refs/heads/")
    verify_branch_progress(dict(line.split("\t", 1) for line in subjects.decode().splitlines()), levels)


def offline_branch_history(git, expected):
    """Account for each writer's retained commits before any managed restart."""
    retained = superseded = 0
    for tip in expected:
        ref = tip.split(b"\t", 1)[1].decode()
        if ref == "refs/heads/main":
            continue
        subjects = git("-C", "verify", "log", "--reverse", "--format=%s", ref).decode().splitlines()
        match = re.fullmatch(r"agent (\d+) commit (\d+)", subjects[-1])
        if not match or not ref.endswith(f"-a{match[1]}"):
            raise AssertionError(f"Unexpected standalone writer tip for {ref}")
        agent, last = map(int, match.groups())
        # ForgeMark force-pushes a new orphan every 128 changes. Do not
        # report earlier, unreachable generations as recovered.
        first = last - last % 128
        if subjects != [f"agent {agent} commit {i}" for i in range(first, last + 1)]:
            raise AssertionError(f"Incomplete standalone history for {ref}")
        retained += len(subjects)
        superseded += first
    return dict(offline_writer_commits=retained, superseded_writer_commits=superseded)


def push_stock_branches(git, url, writers, commits, refs_per_push=1):
    """Check the actual client OIDs after each burst, including Git process startup in timings."""
    tree = git("-C", "seed", "rev-parse", "HEAD^{tree}").strip()
    seed = git("-C", "seed", "rev-parse", "HEAD").strip()
    commits.add(seed)
    expected = [seed + b"\trefs/heads/main"]
    for burst, count in enumerate(writers, 1):
        updates = []
        for agent in range(count):
            ref = f"refs/heads/load{count}/topic-{burst}-{agent}"
            oid = git("-C", "seed", "commit-tree", tree, "-p", "HEAD", "-m", ref).strip()
            refs = [ref] + [f"{ref}-{i}" for i in range(1, refs_per_push)]
            updates.append((oid, [f"{oid.decode()}:{name}" for name in refs]))
            expected.extend(oid + b"\t" + name.encode() for name in refs)
        barrier = threading.Barrier(count, timeout=60)

        def push(update):
            barrier.wait()
            started = time.monotonic()
            git("-C", "seed", "push", url, *update)
            return round(1000 * (time.monotonic() - started), 3)

        with ThreadPoolExecutor(max_workers=count) as pool:
            attempts = {pool.submit(push, update): oid for oid, update in updates}
        commits.update(oid for task, oid in attempts.items() if task.exception() is None)
        errors = Counter(str(f.exception()) for f in attempts if f.exception() is not None)
        if errors:
            raise RuntimeError(f"Burst {burst}: {sum(errors.values())}/{count} concurrent pushes failed: {dict(errors)}")
        if sorted(git("-C", "seed", "ls-remote", "--heads", url).splitlines()) != sorted(expected):
            raise AssertionError(f"Server tips differ from stock Git after {count} concurrent pushes")
        print(json.dumps(dict(burst=burst, writers=count, verified_push_ms=[f.result() for f in attempts])),
              flush=True)
    return sorted(expected)


def continuous_pushes(git, url, writers, warmup, seconds, *, stream=None):
    """Push uninterrupted fast-forward chains. Keep each client OID even if another writer fails."""
    tree = git("-C", "seed", "rev-parse", "HEAD^{tree}").strip()
    seed = git("-C", "seed", "rev-parse", "HEAD").strip()
    histories = {f"refs/heads/writer-{i}": [] for i in range(writers)}
    start = None

    def begin():
        nonlocal start
        start = time.monotonic() + warmup

    barrier = threading.Barrier(writers, action=begin, timeout=60)
    stop = threading.Event()

    def write(ref, history):
        parent = seed
        client = stream(ref) if stream else None
        try:
            barrier.wait()
            while not stop.is_set() and time.monotonic() < start + seconds:
                if client:
                    oid, sent = client.push(parent)
                else:
                    oid = git("-C", "seed", "commit-tree", tree, "-p", parent, "-m", ref).strip()
                    sent = time.monotonic()
                    if sent >= start + seconds:
                        break
                    git("-C", "seed", "push", url, f"{oid.decode()}:{ref}")
                history.append((oid, sent - start, (time.monotonic() - sent) * 1000))
                parent = oid
        finally:
            if client:
                client.close()

    with ThreadPoolExecutor(max_workers=writers) as pool:
        tasks = [pool.submit(write, ref, history) for ref, history in histories.items()]
        for task in as_completed(tasks):
            if task.exception():
                stop.set()
    failure = next((t.exception() for t in tasks if t.exception()), None)
    expected = [seed + b"\trefs/heads/main"]
    commits = {seed}
    timed = []
    total = 0
    for ref, history in histories.items():
        total += len(history)
        if history:
            expected.append(history[-1][0] + b"\t" + ref.encode())
        commits.update(oid for oid, _, _ in history)
        measured = [(offset, ms) for _, offset, ms in history if 0 <= offset < seconds]
        if not measured and failure is None:
            failure = RuntimeError("A writer completed no timed pushes")
        timed.extend(measured)
    slices = []
    for lower in range(0, seconds, 10):
        samples = [ms for offset, ms in timed if lower <= offset < lower + 10]
        slices.append([lower, len(samples), *(percentiles(samples) if samples else [])])
    metrics = dict(acknowledged=total, timed=len(timed), seconds=seconds, warmup=warmup,
                   push_ms=percentiles([ms for _, ms in timed]) if timed else [], slices=slices)
    return sorted(expected), commits, metrics, failure


def verify_commits(git, commits):
    recovered = set(git("-C", "verify", "rev-list", "--all").splitlines())
    if missing := commits - recovered:
        raise AssertionError(f"Mirror lost {len(missing)} acknowledged commits")
    return len(commits)


def stock_sessions(git, home, url, writers):
    """Check every published tip before a session can delete the evidence."""
    seed = git("-C", "seed", "rev-parse", "HEAD")
    clients = [f"session-{writers}-{i}" for i in range(writers)]

    def clone(client):
        git("clone", "--branch", "main", url, client)
        if git("-C", client, "rev-parse", "HEAD") != seed:
            raise AssertionError("Session clone differs from seed")

    def publish(client):
        data = random.Random(f"{client}-{step}").randbytes(1024)
        (home / client / "delta").write_bytes(data)
        git("-C", client, "add", "delta")
        git("-C", client, "commit", "-m", f"{client} change {step}")
        tip = git("-C", client, "rev-parse", "HEAD")
        git("-C", client, "push", "origin", f"HEAD:refs/heads/{client}")
        return client, tip, data

    def verify(reader, change):
        client, tip, data = change
        git("-C", reader, "fetch", url, f"refs/heads/{client}")
        if (git("-C", reader, "rev-parse", "FETCH_HEAD") != tip
                or git("-C", reader, "show", "FETCH_HEAD:delta") != data):
            raise AssertionError("Session fetch differs from the acknowledged push")

    def delete(client):
        git("-C", client, "push", "origin", "--delete", client)

    with ThreadPoolExecutor(max_workers=writers) as pool:
        list(pool.map(clone, clients))
        # The publisher already has the objects locally, even with a broken upload.
        readers = clients[1:] + clients[:1] if writers > 1 else ["seed"]
        for step in range(SESSION_CHANGES):
            changes = list(pool.map(publish, clients))
            list(pool.map(verify, readers, changes))
        list(pool.map(delete, clients))
    if git("-C", "seed", "ls-remote", "--heads", url).splitlines() != [seed.strip() + b"\trefs/heads/main"]:
        raise AssertionError("Session cleanup left unexpected branches")


def read_level(git, home, url, strategy, readers, rounds, traffic=None, *, anonymous=False):
    """One new commit per burst. Exclude setup, publication and verification from client timings."""
    clients = [f"reader-{readers}-{i}" for i in range(readers)]
    # Suppress the configured helper only for readers. A private repository
    # must fail this comparison instead of silently falling back to a login.
    options = ("-c", "credential.helper=") if anonymous else ()
    for client in clients:
        git(*options, "clone", "--branch", "main", url, client)
    command, ref = (("pull", "--ff-only"), "HEAD") if strategy == "pull" else (("fetch",), "origin/main")
    barrier = threading.Barrier(readers, timeout=60)

    def read(client):
        barrier.wait()
        start = time.perf_counter()
        git("-C", client, *options, *command, "origin", "main")
        return start, time.perf_counter()

    durations = []
    windows = []
    elapsed = 0
    with ThreadPoolExecutor(max_workers=readers) as pool:
        for i in range(rounds + 1):
            data = random.Random(f"{readers}-{i}").randbytes(1024)
            (home / "seed" / "delta").write_bytes(data)
            git("-C", "seed", "add", "delta")
            git("-C", "seed", "commit", "-m", f"change {i}")
            expected = git("-C", "seed", "rev-parse", "HEAD")
            git("-C", "seed", "push", url, "main")
            entered = time.time()
            spans = list(pool.map(read, clients))
            if i:
                windows.extend((entered, time.time()))
            for client in clients:
                if git("-C", client, "rev-parse", ref) != expected:
                    raise AssertionError(f"{strategy} returned a stale tip")
                if strategy == "pull" and (home / client / "delta").read_bytes() != data:
                    raise AssertionError("Pull did not update the working tree")
            if i:  # First burst warms every client.
                durations.extend(1000 * (end - start) for start, end in spans)
                elapsed += max(end for _, end in spans) - min(start for start, _ in spans)
    p50, p95, p99 = percentiles(durations)
    metrics = dict(concurrency=readers, ok=len(durations), reads=readers * rounds,
                   ops_per_sec=len(durations) / elapsed, p50_ms=p50, p95_ms=p95, p99_ms=p99)
    if anonymous:
        metrics["anonymous"] = True
    if traffic:
        # Caddy timestamps each completed RPC on the client host. Count only
        # successful upload-pack POSTs in timed bursts, excluding seed pushes.
        time.sleep(0.3)
        uploads = [ms for kind, ms, end, status in traffic.git_ms
                   if kind == "git-upload-pack" and status == 200 and bisect_right(windows, end) % 2]
        if len(uploads) < len(durations):
            raise RuntimeError("Missing upload-pack responses in the proxy log")
        metrics.update(upload_pack_http_200=len(uploads), upload_pack_ms=percentiles(uploads))
    return metrics


def benchmark(args, name, home, env, url, secret=b"unused", traffic=None, restart=None, log=None):
    def git(*cmd):
        proc = subprocess.run(["git", *cmd], env=env, cwd=home, capture_output=True, timeout=180)
        if proc.returncode:
            status = re.search(rb"(?:returned error: |HTTP )(\d{3})", proc.stderr)
            code = status[1].decode() if status else "unknown"
            index = 2 if cmd[0] == "-C" else 0
            operation = cmd[index + 2] if cmd[index] == "-c" else cmd[index]
            raise RuntimeError(f"git {operation} exited {proc.returncode}, HTTP status {code}")
        return proc.stdout

    git("init", "-b", "main", "seed")
    if args.strategy == "stock-clone":
        git("-C", "seed", "commit", "--allow-empty", "-m", "parent")
    for number in range(args.seed_files):
        # Incompressible content of a fixed size makes clone transfers comparable.
        path = home / "seed" / f"dir{number % 64}" / f"file{number}.bin"
        path.parent.mkdir(exist_ok=True)
        path.write_bytes(random.Random(number).randbytes(args.seed_bytes))
    git("-C", "seed", "add", "--all")
    git("-C", "seed", "commit", "--allow-empty", "-m", "seed")
    # Pack headers and trees put even a 1 MiB seed over Git's POST buffer.
    # The CGI adapter requires Content-Length. Buffer only the untimed seed.
    buffer = (1 << 20) + args.seed_files * (args.seed_bytes + 256)
    git("-C", "seed", "-c", f"http.postBuffer={buffer}", "push", url, "main")
    if args.strategy == "stock-clone":
        tip = git("-C", "seed", "rev-parse", "HEAD")
        depth = [f"--depth={args.clone_depth}"] if args.clone_depth else []
        options = ("-c", "credential.helper=") if args.public_reads else ()
        for readers in args.writers:
            barrier = threading.Barrier(readers, timeout=60)

            def clone(index):
                path = f"clone-{readers}-{index}"
                barrier.wait()
                start = time.monotonic()
                git(*options, "clone", "--bare", *depth, url, path)
                end = time.monotonic()
                git("-C", path, "fsck", "--strict")
                if git("-C", path, "rev-parse", "HEAD") != tip:
                    raise AssertionError("Clone returned a stale tip")
                expected = b"1" if args.clone_depth == 1 else b"2"
                if git("-C", path, "rev-list", "--count", "HEAD").strip() != expected:
                    raise AssertionError("Incorrect shallow boundary for two-commit fixture")
                shutil.rmtree(home / path)
                return start, end

            with ThreadPoolExecutor(readers) as pool:
                for burst in range(args.read_rounds + 1):
                    spans = list(pool.map(clone, range(readers)))
                    wall = max(end for _, end in spans) - min(start for start, _ in spans)
                    durations = [round(1000 * (end - start), 3) for start, end in spans]
                    print(json.dumps(dict(target=name, strategy=args.strategy, depth=args.clone_depth,
                                          concurrency=readers, warmup=burst == 0, client_ms=durations,
                                          ops_per_sec=readers / wall)), flush=True)
        return
    if args.strategy == "stock-session":
        for writers in args.writers:
            stock_sessions(git, home, url, writers)
            print(json.dumps(dict(target=name, strategy=args.strategy, clients=writers,
                                  verified_pushes=writers * SESSION_CHANGES, deleted=writers)), flush=True)
        seed = git("-C", "seed", "rev-parse", "HEAD").strip()
        verify_mirror(git, url, restart, [seed + b"\trefs/heads/main"])
        print(json.dumps(dict(target=name, verified_branches=1)), flush=True)
        return
    if args.strategy in ("stock", "stock-continuous", "continuous"):
        counts = None
        metrics = {}
        failure = None
        if log is not None:
            time.sleep(args.settle_seconds)
            git_start = len(traffic.git_ms)
            put_start = {k: len(v) for k, v in traffic.put_ms.items()}
            before = traffic.counts.copy()
            if traffic.trace:
                offset = len(traffic.trace.spans)
                initial = traffic.trace.counts.copy()
            start = os.fstat(log.fileno()).st_size
        if args.strategy != "stock":
            stream = None
            if args.strategy == "continuous":
                context = ssl.create_default_context(cafile=env["GIT_SSL_CAINFO"])
                stream = partial(PushStream, url, secret, context)
            expected, commits, metrics, failure = continuous_pushes(
                git, url, args.writers[0], args.warmup, args.seconds, stream=stream)
        else:
            commits = set()
            try:
                expected = push_stock_branches(git, url, args.writers, commits, args.refs_per_push)
            except Exception:
                if restart and commits:
                    restart(None, commits=commits)
                raise
            metrics["acknowledged"] = sum(args.writers)
        if log is not None:
            end = traffic.counts.copy()
            puts = {k: samples[put_start.get(k, 0):] for k, samples in traffic.put_ms.items()}
            time.sleep(args.settle_seconds)
            length = os.fstat(log.fileno()).st_size - start
            counts = server_events(os.pread(log.fileno(), length, start).splitlines())
            if not args.direct_storage:
                counts.update(end - before)
                counts["put_ms"] = {k: percentiles(v) for k, v in puts.items() if v}
                counts.update({f"tail_{k}": v for k, v in (traffic.counts - end).items()})
                if traffic.trace:
                    counts.update(traffic.trace.counts - initial)
                    counts["repeated_capsule_bytes"] = traffic.trace.repeated_bytes(offset)
            metrics["http"] = git_http_metrics(traffic.git_ms[git_start:], {})
        report = dict(target=name, strategy=args.strategy, writers=args.writers,
                      refs_per_push=args.refs_per_push, storage=counts, **metrics)
        if args.strategy != "stock":
            print(json.dumps(report), flush=True)
        # A failed push may have landed. Recover all known successes before
        # reporting that error, even if the server cannot advertise its refs.
        if restart:
            restart(None if failure else expected, commits=commits)
        if failure:
            raise failure
        check_mirror(git, url, expected)
        verify_commits(git, commits)
        if len(commits) != metrics["acknowledged"] + 1:
            raise AssertionError("Duplicate client commit IDs")
        verified = report if args.strategy == "stock" else dict(target=name)
        print(json.dumps(dict(verified, verified_branches=len(expected))), flush=True)
        return len(commits)
    uri = urlsplit(url)
    failed = False
    levels = []
    receives = {}
    for writers in args.writers:
        if args.strategy in ("fetch", "pull"):
            metrics = read_level(git, home, url, args.strategy, writers, args.read_rounds, traffic,
                                 anonymous=args.public_reads)
            print(json.dumps(dict(target=name, strategy=args.strategy, **metrics)), flush=True)
            continue
        output = home / f"result-{writers}.json"
        time.sleep(0.3)
        git_start = len(traffic.git_ms)
        if log is not None:
            start = os.fstat(log.fileno()).st_size
            before = traffic.counts.copy()
            storage_start = len(traffic.storage_ms)
            put_start = {kind: len(times) for kind, times in traffic.put_ms.items()}
        command = ["forgemark", "-remote", f"https://{uri.netloc}", "-repos", uri.path.lstrip("/"),
                   "-insecure", "-token-file", "-", "-ref-namespace", "refs/heads/",
                   "-strategy", args.strategy, "-branch-prefix", f"load{writers}/",
                   "-concurrency", str(writers), "-duration", f"{args.seconds}s", "-warmup", f"{args.warmup}s",
                   "-files-min", "1", "-files-max", "1", "-file-size", "1024", "-out", str(output)]
        if args.strategy != "branch":
            command += ["-base-ref", "main", "-clone-depth", str(args.clone_depth)]
        window = [time.time()]
        subprocess.run(command, env=env, cwd=home, input=secret, capture_output=True, check=True,
                       timeout=args.seconds + args.warmup + 180)
        window.append(time.time())
        report = json.loads(output.read_bytes())
        result = report["levels"][0]
        time.sleep(0.3)
        git_requests = traffic.git_ms[git_start:]
        http = git_http_metrics(git_requests, result)
        if args.strategy == "branch":
            receives.setdefault(writers, []).extend(ms for kind, ms, _, status in git_requests
                                                    if kind == "git-receive-pack" and status == 200)
            # Proxy completions approximate the timed window.
            http["receive_slices"] = receive_slices(git_requests, window[0] + args.warmup, args.seconds)
        counts = None
        if log is not None:
            end = traffic.counts.copy()
            # Read only this writer level without moving the live server's
            # file offset. Never emit raw log lines or repository identities.
            length = os.fstat(log.fileno()).st_size - start
            lines = os.pread(log.fileno(), length, start).splitlines()
            counts = server_events(lines)
            if not args.direct_storage:
                counts.update(end - before)
                durations = traffic.storage_ms[storage_start:]
                counts["storage_ms"] = percentiles(durations) if durations else []
                puts = {kind: samples for kind, times in traffic.put_ms.items()
                        if (samples := times[put_start[kind]:])}
                counts["put_ms"] = {k: percentiles(v) for k, v in puts.items()}
                counts["put_max_ms"] = {k: round(max(v), 3) for k, v in puts.items()}
                # Even an idle node renews its lease, so a long gap is a stall.
                times = sorted([*window, *(t for t in traffic.storage_at if window[0] < t < window[1])])
                counts["longest_storage_gap_s"] = round(max(b - a for a, b in zip(times, times[1:])), 3)
                if args.settle_seconds:
                    # Keep delayed maintenance visible without changing the active sample.
                    time.sleep(args.settle_seconds)
                    counts.update({f"tail_{k}": v for k, v in (traffic.counts - end).items()})
                counts.update(push_costs(counts, accepted_groups(lines)))
            elif args.settle_seconds:
                time.sleep(args.settle_seconds)
        metrics = {k: v for k, v in result.items() if isinstance(v, (int, float))}
        if args.strategy == "session":
            metrics["clones_per_sec"] = result.get("clone_ok", 0) / result["window_sec"]
        metrics["nodes"] = args.nodes if name in ("crab", "enroute-fleet") else 1
        print(json.dumps(dict(target=name, strategy=args.strategy, http=http, storage=counts, **metrics)), flush=True)
        if args.strategy == "branch":
            levels.append((writers, report["run_id"], result["ok"], http["receive_pack_http_200"]))
        if not successful_level(result):
            failed = True
    try:
        advertised = sorted(git("-C", "seed", "ls-remote", "--heads", url).splitlines())
    except (RuntimeError, subprocess.TimeoutExpired):
        # A fenced owner cannot advertise its tips. Still account for every
        # receive offline, then fail the run even if recovery succeeded.
        if levels and restart and args.verify_offline:
            seed = git("-C", "seed", "rev-parse", "HEAD").strip()
            restart(None, levels=levels, seed=seed)
        raise
    verify_mirror(git, url, restart, advertised)
    if args.strategy == "branch":
        verify_writer_tips(git, advertised, levels)
        # Pool individual requests, never window percentiles. Includes warmup
        # and excludes discovery and client work outside receive-pack.
        for writers, samples in receives.items():
            if samples:
                print(json.dumps(dict(target=name, writers=writers, verified_receives=len(samples),
                                      receive_pack_ms=percentiles(samples))), flush=True)
    print(json.dumps(dict(target=name, verified_branches=len(advertised))), flush=True)
    if failed:
        raise RuntimeError("ForgeMark operations failed")


def verify_mirror(git, url, restart, expected):
    if restart:
        restart(expected)
    check_mirror(git, url, expected)
    if git("-C", "verify", "rev-parse", "refs/heads/main") != git("-C", "seed", "rev-parse", "HEAD"):
        raise AssertionError("Seed commit changed during ForgeMark")


def check_mirror(git, url, expected):
    git("clone", "--mirror", url, "verify")
    git("-C", "verify", "fsck", "--strict")
    tips = sorted(git("-C", "verify", "for-each-ref", "--format=%(objectname)%09%(refname)",
                      "refs/heads/").splitlines())
    if expected is not None and tips != expected:
        raise AssertionError("Mirror differs from expected branch tips")
    return tips


@contextmanager
def proxy(root, env, upstreams):
    """Serve the given local ports under one HTTPS origin, as Crab's harness does for its nodes."""
    front = port()
    origin = f"https://127.0.0.1:{front}"
    traffic = Traffic()
    (root / "Caddyfile").write_text(f"""{{
 admin off
 auto_https off
}}
{origin} {{
 bind 127.0.0.1
 tls "{root}/public.crt" "{root}/public.key"
 log {{
  output stdout
  format json
 }}
 reverse_proxy {" ".join(f"127.0.0.1:{upstream}" for upstream in upstreams)}
}}
""")
    with process(root, env, front, "caddy", "run", "--config", "Caddyfile", traffic=traffic):
        yield origin, traffic
    if traffic.git_server_errors:
        raise RuntimeError("Git HTTP failures during verification")


def control(args, name, root):
    env = dict(PATH=os.environ["PATH"], HOME=str(root), TMPDIR=str(root), GIT_CONFIG_NOSYSTEM="1",
               GIT_TERMINAL_PROMPT="0", GIT_AUTHOR_NAME="Writer", GIT_COMMITTER_NAME="Writer",
               GIT_AUTHOR_EMAIL="writer@example.test", GIT_COMMITTER_EMAIL="writer@example.test",
               SSL_CERT_FILE=str(root / "public-ca.crt"), GIT_SSL_CAINFO=str(root / "public-ca.crt"))

    def run(*cmd):
        subprocess.run(cmd, cwd=root, env=env, capture_output=True, check=True, timeout=60)

    certificates(run, root, "public", "rsa:2048")
    upstream = port()
    with backend(name, root, env, upstream, run), proxy(root, env, [upstream]) as (origin, traffic):
        benchmark(args, name, root, env, f"{origin}/alice/perf.git", traffic=traffic)


def enroute_fleet(root, env, binary, *, scenario, run_client, args):
    """Enroute as it replicates in production: each node holds the logs and serves Git, and a majority
    of them has every write on disk before the reply. Object storage is the same as Crab's."""
    env = dict(env, SSL_CERT_FILE=str(root / "public-ca.crt"), GIT_SSL_CAINFO=str(root / "public-ca.crt"))
    if args.node_workers is not None:
        env["TOKIO_WORKER_THREADS"] = str(args.node_workers)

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
        ports = [git for _, git, *_ in nodes]
        origin, traffic = stack.enter_context(proxy(root, env, ports))
        benchmark(args, "enroute-fleet", root, env, f"{origin}/alice/perf.git", traffic=traffic)


@contextmanager
def storage_delay(env, milliseconds):
    """Delay each S3 response independently, leaving Git and peer connections untouched."""
    if milliseconds is None:
        yield
        return
    from run_concurrent_push_smoke import RequestCountingProxy

    class DelayedStorage(RequestCountingProxy):
        def gate_ref_journal_response(self, method, path, status):
            if milliseconds:
                time.sleep(milliseconds / 1000)

    upstream = env["AWS_ENDPOINT_URL_S3"]
    proxy = DelayedStorage(upstream, "repositories")
    proxy.start()
    try:
        env["AWS_ENDPOINT_URL_S3"] = proxy.url
        yield
    finally:
        env["AWS_ENDPOINT_URL_S3"] = upstream
        proxy.close()
    if not proxy.requests or proxy.proxy_errors:
        raise RuntimeError("Storage delay proxy missed traffic or failed")


def hosted(root, env, binary, *, scenario, run_client, args):
    expected_receives = None

    def exercise(root, env, browser, credential, restart):
        nonlocal expected_receives
        home, client = isolated_client(root, env)
        token = credential["token"].encode()

        def crab(*cmd, data=None):
            return run_client(["crab", *cmd], cwd=home, env=client, capture_output=True,
                              check=True, input=data, timeout=180).stdout

        crab("auth", "login", "--hostname", browser.host, "--with-token", data=token)
        crab("auth", "setup-git")
        owner = "engineering" if args.organization else "alice"
        visibility = "--public" if args.public_reads else "--private"
        url = json.loads(crab("repo", "create", f"{owner}/perf", visibility, "--json"))["data"]["cloneUrl"]
        # ForgeMark resets each agent to an orphan history every 128 commits.
        # Only its disposable branches need rewrites. A policy rejection is
        # otherwise reported as a CAS loss even with one writer per branch.
        if args.strategy in ("branch", "session"):
            browser.allow_rewrites(f"{owner}/perf", [f"load{n}/**" for n in dict.fromkeys(args.writers)])
        identity = browser.repository_id(f"{owner}/perf") if args.verify_offline else None

        def recover(expected, *, levels=None, seed=None, commits=None):
            if identity is None:
                return restart(binary)

            def offline():
                fresh = root / "standalone"
                fresh.mkdir()
                storage = dict(env, HOME=str(fresh))

                def git(*cmd):
                    return subprocess.run(["git", *cmd], env=storage, cwd=fresh, capture_output=True,
                                          check=True, timeout=180).stdout

                remote = f"crab://crab-test/repositories/browser-repositories/{identity}"
                tips = check_mirror(git, remote, expected)
                if levels is not None:
                    if seed + b"\trefs/heads/main" not in tips:
                        raise AssertionError("Unexpected standalone seed after losing the owner")
                    verify_writer_tips(git, tips, levels)
                history = offline_branch_history(git, tips) if args.strategy == "branch" else {}
                if commits is not None:
                    history["offline_client_commits"] = verify_commits(git, commits)
                print(json.dumps(dict(target="crab", offline_heads=len(tips), offline_fsck=True,
                                      compared_advertisement=expected is not None, **history)), flush=True)
                if history.get("superseded_writer_commits"):
                    raise AssertionError("ForgeMark reset a writer's history. Repeat shorter writer levels "
                                         "to verify every push before restart.")

            return restart(binary, after_crash=offline, keep_disks=args.durability != "bucket")

        expected_receives = benchmark(args, "crab", home, client, url, token, traffic, recover, log)
        # Identify the runtime serving the recovered repository. The checkout's
        # lockfile can differ from the release binary supplied with --bin.
        command = [binary, "--config", root / "server.toml", "cells", "status", "--owner", owner, "--name", "perf"]
        status = json.loads(subprocess.check_output(command, env=env, cwd=root, timeout=60))
        config = tomllib.loads((root / "server.toml").read_text())
        print(json.dumps(dict(target="crab", runtime=status["runtime"], version=status["version"],
                              durability=config["cells"]["durability"], object_store=args.object_store,
                              storage_delay_ms=args.storage_delay_ms, storage_proxy=not args.direct_storage)), flush=True)

    if args.node_workers is not None:
        env["TOKIO_WORKER_THREADS"] = str(args.node_workers)
    # Only numeric summaries leave the temporary workspace.
    env.update(NO_COLOR="1", RUST_LOG="cellule=warn,crab_server=warn,crab_server::git::receive=info,crab_server::git::receive::push_log=debug,"
                                      "crab_remote::prepare=info,"
                                      "crab_server::server::http::owner=debug,cellule::actor=info")
    if args.append_requests is not None:
        env["CRAB_EXP_REQUESTS"] = str(args.append_requests)
    if args.trace_replication or args.append_requests is not None:
        env["RUST_LOG"] += ",cellule::node_log=info,cellule::ltx_repl=info,crab_remote::checkpoint=info"
    trace = Origin() if args.trace_replication else None
    with (
        storage_delay(env, args.storage_delay_ms),
        (nullcontext(Traffic()) if args.direct_storage else counted_storage(root, env, trace)) as traffic,
        tempfile.TemporaryFile() as log,
    ):
        try:
            hosted_round_trip(root, env, binary, benchmark=exercise, observe=traffic.observe,
                              server_stderr=log, nodes=args.nodes, disk_gib=args.cellar_disk_gib,
                              durability=args.durability)
        finally:
            # The proxy has stopped. Drain the access log before accepting a
            # clean run, including errors hidden by a successful client retry.
            if traffic.thread:
                traffic.thread.join()
            log.seek(0)
            failures = failure_counts(log)
            log.seek(0)
            print(json.dumps(dict(target="crab", accepted_groups=accepted_groups(log), failures=failures,
                                  receive_pack_http_200=traffic.receives, http_errors=traffic.http_errors,
                                  git_server_errors=traffic.git_server_errors)), flush=True)
        # A surviving replica can serve the mirror after another node lost its lease.
        if failures["SELF-FENCE"]:
            raise RuntimeError("Cellar node self-fenced during the run")
        if traffic.git_server_errors:
            raise RuntimeError("Git HTTP failures during verification")
        # The seed can enter the access log after timing begins. Compare
        # the complete log against the client ledger, including that seed.
        if expected_receives is not None and traffic.receives != expected_receives:
            raise AssertionError("Receive count differs from acknowledged pushes")
        if args.strategy == "stock-session" and traffic.receives < 1 + (SESSION_CHANGES + 1) * sum(args.writers):
            raise RuntimeError("Missing receive-pack responses in the proxy log")


def node_options(parser):
    def positive(value):
        count = int(value)
        if count < 1:
            raise argparse.ArgumentTypeError("Node workers and Cellar disk budgets must be positive")
        return count

    parser.add_argument("--node-workers", type=positive,
                        help="Tokio workers per Crab or replicated Enroute process. Does not limit CPU usage")
    parser.add_argument("--cellar-disk-gib", type=positive, default=32, help="Cellar local disk budget per node in GiB")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--targets", nargs="+", choices=["git", "git-fsync", "gitaly", "enroute", "enroute-fleet", "crab"],
                        default=["git", "enroute", "crab"])
    parser.add_argument("--writers", type=int, nargs="+", default=[1, 4],
                        help="Repeat branch levels to measure fresh refs without orphan resets")
    parser.add_argument("--seconds", type=int, default=30)
    parser.add_argument("--warmup", type=int, default=5)
    parser.add_argument("--settle-seconds", type=int, default=0, help="Sample idle storage traffic after each Crab level")
    parser.add_argument("--strategy", default="branch",
                        choices=["branch", "clone", "session", "stock-clone", "stock", "stock-continuous", "continuous", "stock-session", "fetch", "pull"],
                        help="stock times Git bursts. stock-continuous uses Git processes and continuous "
                             "uses persistent HTTPS to push fast-forward histories for --seconds")
    parser.add_argument("--clone-depth", type=int, default=1, help="Clone and session only. 0 clones the full history")
    parser.add_argument("--refs-per-push", type=int, default=1,
                        help="Stock Git only. Compare 256 refs with 257 to exercise direct publication")
    parser.add_argument("--read-rounds", type=int, default=100,
                        help="Stock-clone, fetch and pull use this many bursts after one warmup burst instead of timed windows")
    parser.add_argument("--public-reads", action="store_true",
                        help="Stock-clone, fetch and pull without a credential helper. Use a public Crab repository")
    parser.add_argument("--seed-files", type=int, default=0, help="Files in the base branch")
    parser.add_argument("--seed-bytes", type=int, default=4096, help="Size of each base branch file")
    parser.add_argument("--nodes", type=int, default=1,
                        help="Servers of Crab and enroute-fleet behind the proxy")
    parser.add_argument("--durability", choices=("bucket", "fleet"), default="bucket",
                        help="Crab only. Defaults to bucket at every node count")
    parser.add_argument("--object-store", choices=("rustfs", "minio"), default="rustfs",
                        help="Local S3 server for the Crab target")
    parser.add_argument("--direct-storage", action="store_true",
                        help="Run Crab branch or stock pushes without the S3 counting proxy. Keep HTTP and server timings.")
    parser.add_argument("--storage-delay-ms", type=int,
                        help="Crab only. Delay S3 responses locally. Use 0 to measure the extra proxy alone")
    node_options(parser)
    parser.add_argument("--verify-offline", action="store_true",
                        help="Kill Crab nodes and verify a fresh standalone mirror before server recovery. "
                             "Branch workloads require all writer commits, including warmup.")
    parser.add_argument("--trace-replication", action="store_true",
                        help="Record Cellule replication and Git checkpoint timings on a separate diagnostic run")
    parser.add_argument("--append-requests", type=int, choices=(1, 2, 4, 8), help=argparse.SUPPRESS)
    parser.add_argument("--organization", action="store_true",
                        help="Crab only. An organization's repository checks membership and policy as well")
    parser.add_argument("--bin", type=Path, default=Path("target/debug"))
    args = parser.parse_args()
    if args.verify_offline and ("crab" not in args.targets or args.strategy == "stock-clone"):
        parser.error("--verify-offline requires a Crab target and a strategy with final mirror verification")
    if args.strategy == "continuous" and args.targets != ["crab"]:
        parser.error("continuous requires the Crab HTTPS fixture")
    if args.strategy in ("stock-continuous", "continuous") and len(args.writers) != 1:
        parser.error("Continuous pushes require one writer level")
    if args.direct_storage and ("crab" not in args.targets
                                or args.strategy not in ("branch", "stock", "stock-continuous", "continuous")
                                or args.storage_delay_ms is not None):
        parser.error("--direct-storage requires a Crab branch or stock run without --storage-delay-ms")
    if args.storage_delay_ms is not None and args.storage_delay_ms < 0:
        parser.error("--storage-delay-ms cannot be negative")
    if args.public_reads and args.strategy not in ("fetch", "pull", "stock-clone"):
        parser.error("--public-reads requires stock-clone, fetch or pull")
    if not __debug__ or min(args.writers) < 1 or args.seconds < 1 or args.nodes < 1 or args.read_rounds < 1 or min(
            args.warmup, args.settle_seconds, args.clone_depth, args.seed_files, args.seed_bytes) < 0:
        parser.error("Require assertions, positive writers, seconds and nodes, and no negative values")
    if args.strategy not in ("stock", "branch") and len(set(args.writers)) != len(args.writers):
        parser.error("Only stock Git bursts and branch runs can repeat writer levels")
    if args.refs_per_push < 1 or (args.strategy != "stock" and args.refs_per_push != 1):
        parser.error("Positive --refs-per-push requires --strategy stock")
    for target in args.targets:
        with tempfile.TemporaryDirectory() as directory:
            if target == "crab":
                main(Path(directory), (args.bin / "crab").resolve(strict=True),
                     (args.bin / "crab-server").resolve(strict=True), hosted=partial(hosted, args=args),
                     object_store=args.object_store)
            elif target == "enroute-fleet":
                main(Path(directory), Path("unused"), "enroute", hosted=partial(enroute_fleet, args=args))
            else:
                control(args, target, Path(directory))
