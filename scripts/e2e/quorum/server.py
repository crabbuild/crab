"""Exercise three actual Crab Server processes on one host with disposable RustFS."""

import argparse
import errno
import json
import os
import re
import secrets
import socket
import subprocess
import time
import urllib.request
import uuid
from contextlib import nullcontext
from pathlib import Path

from compare import NODES, check, rustfs, stop_nodes, wait_until
from containers import colima, docker
from traffic import measure, percentiles


def certificates(root):
    def openssl(*args):
        subprocess.run(["openssl", *args], cwd=root, check=True, timeout=10)

    openssl(
        "req",
        "-x509",
        "-newkey",
        "ed25519",
        "-nodes",
        "-keyout",
        "ca.key",
        "-out",
        "ca.crt",
        "-subj",
        "/CN=Crab qualification CA",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
        "-addext",
        "keyUsage=critical,keyCertSign,cRLSign",
        "-days",
        "1",
    )
    (root / "peer.ext").write_text(
        "subjectAltName=DNS:localhost,IP:127.0.0.1\n"
        "extendedKeyUsage=serverAuth,clientAuth\nkeyUsage=critical,digitalSignature\n"
        "authorityKeyIdentifier=keyid,issuer\n"
    )
    for n in NODES:
        openssl(
            "req",
            "-new",
            "-newkey",
            "ed25519",
            "-nodes",
            "-keyout",
            f"{n}.key",
            "-out",
            f"{n}.csr",
            "-subj",
            "/CN=localhost",
        )
        openssl(
            "x509",
            "-req",
            "-in",
            f"{n}.csr",
            "-CA",
            "ca.crt",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-out",
            f"{n}.crt",
            "-days",
            "1",
            "-extfile",
            "peer.ext",
        )


def request(origin, path, data=None):
    req = urllib.request.Request(
        origin + path,
        data=None if data is None else json.dumps(data).encode(),
        headers={"Content-Type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=35) as response:
        return json.load(response)


def publication_metrics(root, offsets):
    """Inspect only receives after recovery and before the owner-loss drill."""
    owners = []
    groups = []
    expired = 0
    uploads = set()
    queues = []
    commands = []
    appends = []
    installations = []
    for n, offset in offsets.items():
        with (root / f"{n}.log").open("rb") as log:
            log.seek(offset)
            before = len(appends)
            for line in log:
                if b"Git push authority expired before its commit" in line:
                    expired += 1
                append = re.search(
                    rb'Git receive phase completed phase="append" .*?elapsed_ms=(\S+)',
                    line,
                )
                if append:
                    appends.append(float(append[1]))
                group = re.search(rb"Git push log append committed count=(\d+)", line)
                if group:
                    groups.append(int(group[1]))
                    timing = re.search(rb"queue_ms=(\S+) command_ms=(\S+)", line)
                    if timing:
                        queues.append(float(timing[1]))
                        commands.append(float(timing[2]))
                waited = re.search(
                    rb'phase="durability_wait" confirmed=true elapsed_ms=(\S+)', line
                )
                if waited:
                    installations.append(float(waited[1]))
                if b"git_receive{" in line:
                    upload = re.search(
                        rb'Git capsule publication phase finished phase="upload" transaction_id=(\S+) succeeded=true',
                        line,
                    )
                    if upload:
                        uploads.add(upload[1])
            if len(appends) > before:
                owners.append(n)
    check(
        len(appends) == sum(groups),
        "expected one append latency sample per logged push",
    )
    metrics = {
        "max_accepted_per_append": max(groups, default=0),
        "accepted_via_log": sum(groups),
        "confirmed_installations": len(installations),
        "committed_groups": len(groups),
        "expired_grants": expired,
        "direct_uploads": len(uploads),
    }
    if appends:
        metrics["append_ms"] = percentiles(appends)
    if queues:
        metrics["sender_queue_ms"] = percentiles(queues)
        metrics["append_command_ms"] = percentiles(commands)
    if installations:
        metrics["installation_wait_ms"] = percentiles(installations)
    return owners, metrics


def wait_for_origin(root, offsets, expected):
    """Drain asynchronous installation outside the timed interval."""
    positions = offsets.copy()
    total = 0

    def installed():
        nonlocal total
        for n, offset in positions.items():
            with (root / f"{n}.log").open("rb") as log:
                log.seek(offset)
                for line in log:
                    if not line.endswith(b"\n"):
                        break
                    positions[n] += len(line)
                    match = re.search(
                        rb"accepted Git pushes reached the origin .*entries=(\d+)", line
                    )
                    if match:
                        total += int(match[1])
        check(total <= expected, "unexpected extra origin installations")
        return total == expected

    wait_until(installed, "all accepted pushes installed at the origin")
    return total


def trial(binary, root, mode, writers, rounds, ack, cluster=None, *, warmup_rounds=0, cli=None):
    certificates(root)
    env = {
        "PATH": os.environ["PATH"],
        "HOME": str(root),
        "TMPDIR": str(root),
        "AWS_ACCESS_KEY_ID": secrets.token_hex(10),
        "AWS_SECRET_ACCESS_KEY": secrets.token_hex(18),
        "AWS_DEFAULT_REGION": "us-east-1",
        "AWS_REGION": "us-east-1",
        "AWS_EC2_METADATA_DISABLED": "true",
        "AWS_ALLOW_HTTP": "true",
        "AWS_VIRTUAL_HOSTED_STYLE_REQUEST": "false",
        "GIT_TERMINAL_PROMPT": "0",
        "NO_COLOR": "1",
        "RUST_LOG": "info,crab_server::git::receive::push_log=debug",
    }
    reserved = set()

    def address():
        while True:
            with socket.socket() as listener:
                # The guest opens outgoing connections before every voter has
                # bound its sockets. Keep these listeners below its ephemeral range.
                port = 18000 + secrets.randbelow(12000) if cluster else 0
                try:
                    listener.bind(("127.0.0.1", port))
                except OSError as error:
                    if error.errno == errno.EADDRINUSE:
                        continue
                    raise
                addr = "127.0.0.1:" + str(listener.getsockname()[1])
                if addr not in reserved:
                    reserved.add(addr)
                    return addr

    public = {n: "http://" + address() for n in NODES}
    key = root / "version.key"
    key.write_bytes(secrets.token_bytes(32))
    voters = [
        {
            "node": str(uuid.uuid4()),
            "disk": str(uuid.uuid4()),
            "advertise": "https://" + address(),
            "server_name": "localhost",
            "control": address(),
            "data": address(),
            "query": address(),
        }
        for _ in NODES
    ]
    manifest = {"cluster": str(uuid.uuid4()), "voters": voters, "version_key": str(key)}
    for n, voter in zip(NODES, voters):
        data = root / str(n)
        data.mkdir()
        text = f'''listen = "{public[n][7:]}"
management_listen = "{voter["advertise"][8:]}"
[storage]
url = "s3://trial/repositories"
[cells]
durability = "{mode}"
data_dir = "{data}"
local_disk_limit_bytes = 34359738368
peer_advertise = "{voter["advertise"]}"
peer_certificate = "{root}/{n}.crt"
peer_private_key = "{root}/{n}.key"
peer_ca = "{root}/ca.crt"
'''
        if mode == "quorum":
            text += f'quorum = "{root}/voters.json"\n'
        if cluster:
            text = text.replace(str(root), "/data")
            text = text.replace("34359738368", "21474836480")
        (root / f"{n}.toml").write_text(text)
    processes = {}

    def child_env():
        if not cluster:
            return env
        return {
            **os.environ,
            "AWS_ACCESS_KEY_ID": env["AWS_ACCESS_KEY_ID"],
            "AWS_SECRET_ACCESS_KEY": env["AWS_SECRET_ACCESS_KEY"],
            "RUST_LOG": env["RUST_LOG"],
            "AWS_ENDPOINT_URL_S3": env["AWS_ENDPOINT_URL_S3"],
        }

    def command(n, *args):
        if cluster:
            return cluster.run(n, *args)
        return [binary, "--config", root / f"{n}.toml", *args]

    def crash(n):
        if cluster:
            docker("kill", cluster.name(n))
        else:
            processes[n].kill()
        check(processes[n].wait(timeout=30) != 0, "expected an unclean exit")

    def empty_directory(n):
        config = root / f"{n}.toml"
        base = Path("/data") if cluster else root
        text = config.read_text()
        old = f'data_dir = "{base}/{n}"'
        check(text.count(old) == 1, "missing original data directory")
        config.write_text(text.replace(old, f'data_dir = "{base}/fresh-{n}"'))

    def start(initial):
        for voter in voters:
            voter["process"] = str(uuid.uuid4())
        if not initial and mode == "bucket":
            # Only Bucket promises every acknowledged write without a local log.
            # Preserve the crashed directories and give each new server an empty one.
            for n in NODES:
                empty_directory(n)
        if cluster:
            manifest["version_key"] = "/data/version.key"
        (root / "voters.json").write_text(json.dumps(manifest))
        if cluster:
            for n in NODES:
                files = [
                    f"{n}.toml",
                    f"{n}.crt",
                    f"{n}.key",
                    "ca.crt",
                    "version.key",
                    "voters.json",
                ]
                cluster.copy(n, files)
        if initial and mode == "quorum":
            subprocess.run(
                command(1, "quorum-provision"), check=True, env=child_env(), timeout=120
            )
        for n in NODES:
            with (root / f"{n}.log").open("ab") as log:
                processes[n] = subprocess.Popen(
                    command(n, "serve"), env=child_env(), stdout=log, stderr=log
                )

        def ready():
            check(
                all(p.poll() is None for p in processes.values()),
                "voter exited, see server logs",
            )
            return all(
                "repositories" in request(origin, "/api/repos")
                for origin in public.values()
            )

        wait_until(ready, "all voters ready", timeout=120)

    def git(*args):
        return subprocess.check_output(
            ["git", *args], cwd=root, env=env, timeout=90, text=True
        ).strip()

    def verify_offline(name, expected):
        # No peer, authentication endpoint or prior CLI cache can help this clone.
        check(all(p.poll() is not None for p in processes.values()), "a voter is running")
        fresh = root / name
        fresh.mkdir()
        for tool in ("crab", "git-remote-crab"):
            (fresh / tool).symlink_to(cli)
        direct = dict(env, HOME=str(fresh), AWS_ENDPOINT_URL=env["STORE_URL"],
                      PATH=f"{fresh}{os.pathsep}{env['PATH']}", CRAB_NO_KEYCHAIN="1")
        url = f"crab://trial/repositories/browser-repositories/{record['id']}"
        subprocess.run(["crab", "clone", "--no-lazy", url, "copy"], cwd=fresh,
                       env=direct, check=True, timeout=180, stdout=subprocess.DEVNULL)
        path = fresh / "copy"
        git("-C", path, "fsck", "--strict")
        refs = git("-C", path, "for-each-ref", "--format=%(objectname)%09%(refname)",
                   "refs/remotes/origin/", "refs/tags/")
        actual = {line.replace("refs/remotes/origin/", "refs/heads/") for line in refs.splitlines()
                  if not line.endswith("\trefs/remotes/origin/HEAD")}
        check(actual == expected, "offline Git refs differ from acknowledged tips")
        check((path / "proof").read_bytes() == original, "offline file differs")
        return len(actual)

    with rustfs(env), stop_nodes(processes):
        env["AWS_ENDPOINT_URL_S3"] = env["STORE_URL"]
        start(True)
        org = str(uuid.uuid4())
        owner = root / "owner.json"
        owner.write_text(
            json.dumps(
                {
                    "owner": {"issuer": "urn:crab:local", "subject": "operator"},
                    "name": "Qualification",
                    "description": "",
                }
            )
        )
        if cluster:
            cluster.copy(1, ["owner.json"])
            owner = Path("/data/owner.json")
        subprocess.run(
            command(
                1,
                "cells",
                "bootstrap-organization",
                "--organization",
                org,
                "--input-file",
                owner,
            ),
            env=child_env(),
            check=True,
            timeout=60,
            stdout=subprocess.DEVNULL,
        )
        record = request(
            public[1],
            f"/api/organizations/{org}/repositories/creation",
            {"request_id": str(uuid.uuid4()), "name": "project", "description": ""},
        )
        path = f"/git/{record['owner']}/project.git"
        git("init", "-b", "main", "source")
        original = secrets.token_bytes(4096)
        (root / "source/proof").write_bytes(original)
        git("-C", "source", "add", "proof")
        git(
            "-C",
            "source",
            "-c",
            "user.name=Trial",
            "-c",
            "user.email=trial@example.invalid",
            "commit",
            "-m",
            "test",
        )
        tip = git("-C", "source", "rev-parse", "HEAD")
        git(
            "-C",
            "source",
            "push",
            public[1] + path,
            "HEAD:refs/heads/main",
            "HEAD:refs/tags/first",
        )
        for n in NODES:
            crash(n)
        tag = tip + "\trefs/tags/first"
        if cli:
            verify_offline("initial", {tip + "\trefs/heads/main", tag})
        time.sleep(7)
        start(False)
        git("clone", public[2] + path, "clone")
        check((root / "clone/proof").read_bytes() == original, "blob mismatch")
        check(git("-C", "clone", "rev-parse", "HEAD") == tip, "branch mismatch")
        check(git("-C", "clone", "rev-parse", "first") == tip, "tag mismatch")
        git("-C", "clone", "fsck", "--full")

        def log_offsets():
            return {n: (root / f"{n}.log").stat().st_size for n in NODES}

        before_resume = log_offsets()
        git("-C", "clone", "push", public[3] + path, "HEAD:refs/heads/resumed")
        if ack == "log":
            wait_for_origin(root, before_resume, 1)
        remotes = [origin + path for origin in public.values()]

        def batch(name, count):
            work = root / name
            work.mkdir()
            offsets = log_offsets()
            sample = measure(remotes, work, writers, count, env)
            expected = sample["verified_pushes"]
            sample["acknowledgement"] = ack
            if ack == "log":
                sample["installed_after_drain"] = wait_for_origin(
                    root, offsets, expected
                )
            owners, counts = publication_metrics(root, offsets)
            check(
                counts["accepted_via_log"] == expected and not counts["direct_uploads"],
                "expected every push to use the asynchronous log",
            )
            check(
                counts["confirmed_installations"]
                == (expected if ack == "installation" else 0),
                "installation confirmations disagree with the selected acknowledgement",
            )
            return owners, {**sample, **counts}

        # A restart can leave follower journals unopened. Verify and drain warmup
        # separately so its first flushes cannot enter the measured distribution.
        warmup = batch("warmup", warmup_rounds)[1] if warmup_rounds else None
        owners, metrics = batch("writers", rounds)
        if warmup is not None:
            metrics["warmup"] = warmup
        # Keep the verified timing sample even if a later fault drill fails.
        (root / "traffic.json").write_text(json.dumps(metrics))
        if mode == "quorum":
            check(len(owners) == 1, "expected one asynchronous Git log owner")
            heads = git("ls-remote", "--heads", public[owners[0]] + path)
            started = time.monotonic()
            crash(owners[0])
            survivors = [n for n in NODES if n not in owners]
            # Probe only discovery during election. Never retry a failed write.
            unavailable = 0
            for n in survivors:
                while True:
                    result = subprocess.run(
                        ["git", "ls-remote", "--heads", public[n] + path],
                        cwd=root,
                        env=env,
                        capture_output=True,
                        text=True,
                        timeout=45,
                        check=False,
                    )
                    if result.returncode == 0:
                        check(
                            result.stdout.strip() == heads, "lost heads after election"
                        )
                        break
                    unavailable += 1
                    check(
                        "error: 503" in result.stderr
                        and time.monotonic() - started < 60,
                        "Git read unavailable after owner loss: " + result.stderr,
                    )
                    time.sleep(1)
            metrics["failover_read_503s"] = unavailable
            metrics["both_survivors_readable_ms"] = round(
                (time.monotonic() - started) * 1000, 2
            )
            # Exercise a recovery entry larger than both the SDK's default
            # command result (64 KiB) and peer reply (128 KiB).
            payload = secrets.token_bytes(192 * 1024)
            (root / "clone/proof").write_bytes(payload)
            git(
                "-C",
                "clone",
                "-c",
                "user.name=Trial",
                "-c",
                "user.email=trial@example.invalid",
                "commit",
                "-am",
                "after election",
            )
            failover = git("-C", "clone", "rev-parse", "HEAD")
            git(
                "-C",
                "clone",
                "push",
                public[survivors[0]] + path,
                "HEAD:refs/heads/failover",
            )
            observed = git(
                "ls-remote", public[survivors[1]] + path, "refs/heads/failover"
            )
            check(
                observed == failover + "\trefs/heads/failover",
                "surviving voters disagree",
            )
            crash(survivors[0])
            last = survivors[1]
            rejected = subprocess.run(
                [
                    "git",
                    "-C",
                    "clone",
                    "push",
                    public[last] + path,
                    "HEAD:refs/heads/minority",
                ],
                check=False,
                cwd=root,
                env=env,
                capture_output=True,
                timeout=90,
            )
            check(
                rejected.returncode != 0
                and processes[last].poll() is None
                and b"error: 503" in rejected.stderr,
                "expected the lone voter to refuse the push with HTTP 503",
            )
            crash(last)
            expected = {*heads.splitlines(), observed}
            if cli:
                metrics["offline_refs"] = verify_offline("all-down", expected | {tag})
                body = subprocess.check_output(
                    ["git", "show", "origin/failover:proof"], cwd=root / "all-down/copy",
                    env=env, timeout=30,
                )
                check(body == payload, "offline failover file differs")
            time.sleep(7)
            start(False)
            for remote in remotes:
                actual = git("ls-remote", "--heads", remote)
                check(set(actual.splitlines()) == expected, "unexpected recovered refs")
            git("clone", "--single-branch", "-b", "failover", remotes[0], "restored")
            check(
                (root / "restored/proof").read_bytes() == payload,
                "recovered blob mismatch",
            )
            git("-C", "restored", "fsck", "--full")
            metrics["recovered_failover_bytes"] = len(payload)
            # Keep both survivors live while an empty directory tries to vote
            # under an existing disk identity. Only a lineage refusal passes.
            crash(last)
            empty_directory(last)
            if cluster:
                cluster.copy(last, [f"{last}.toml"])
            time.sleep(7)
            blank = subprocess.run(
                command(last, "serve"),
                env=child_env(),
                check=False,
                capture_output=True,
                timeout=60,
            )
            check(
                blank.returncode != 0
                and b"quorum disk and voter history disagree" in blank.stderr,
                "expected a blank voter disk to be refused",
            )
            metrics["blank_disk_refused"] = True
        elif cli:
            expected = set(git("ls-remote", "--refs", remotes[0]).splitlines())
            for n in NODES:
                crash(n)
            metrics["offline_refs"] = verify_offline("all-down", expected)
        print(
            json.dumps(
                {
                    "mode": mode,
                    "topology": "colima" if cluster else "loopback",
                    "restart": "bucket-only" if mode == "bucket" else "retained",
                    "recovered": tip,
                    **metrics,
                }
            )
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", help="local binary or image with --colima")
    parser.add_argument("--colima", help="name of the active, isolated Colima profile")
    parser.add_argument("artifacts", type=Path)
    parser.add_argument(
        "--ack",
        choices=["log", "installation"],
        required=True,
        help="expected Git success boundary of the server under test",
    )
    parser.add_argument("--cli", type=Path, help="Verify acknowledged refs with all servers down")
    parser.add_argument("--writers", type=int, default=4)
    parser.add_argument("--rounds", type=int, default=4)
    parser.add_argument(
        "--warmup-rounds",
        type=int,
        default=0,
        help="verified rounds per writer before timing, reported separately",
    )
    parser.add_argument(
        "--mode", choices=["quorum", "fleet", "bucket"], default="quorum"
    )
    args = parser.parse_args()
    if not 0 <= args.warmup_rounds <= 1000:
        parser.error("expected 0–1000 warmup rounds")
    directory = args.artifacts.resolve()
    directory.mkdir(mode=0o700)
    binary = None if args.colima else Path(args.binary).resolve()
    cluster = (
        colima(args.colima, args.binary, directory) if args.colima else nullcontext()
    )
    with cluster as nodes:
        trial(
            binary,
            directory,
            args.mode,
            args.writers,
            args.rounds,
            args.ack,
            nodes,
            warmup_rounds=args.warmup_rounds,
            cli=args.cli.resolve(strict=True) if args.cli else None,
        )
