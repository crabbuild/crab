"""Run a real serverless Git round trip using a private local RustFS instance.

Usage: python3 run_serverless_git_rustfs.py path/to/crab [path/to/crab-server [--moto] [--auth-only | --collaboration | --web-login | --repo-admin | --publication | --direct-lfs | --discussions | --discovery | --planning | --releases | --team | --interop | --failover | --node-loss]]
With the second binary, run the hosted HTTPS scenario (also requires Caddy and OpenSSL).
Requires git, rustfs (or moto_server with --moto) and aws on PATH. Set TMPDIR to the test volume.
"""
import argparse
from functools import partial
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import tempfile
import time


def round_trip(root, env):
    def run(*args, cwd=root):
        print(cwd.name, *args, flush=True)
        result = subprocess.run(args, cwd=cwd, env=env, capture_output=True, timeout=180)
        if result.returncode:
            message = result.stderr.decode(errors="replace")
            for key in ("AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"):
                message = message.replace(env[key], "[redacted]")
            raise RuntimeError(message)
        return result.stdout

    def home(name):
        path = root / name
        path.mkdir()
        env["HOME"] = str(path)

    home("writer-home")
    run("aws", "--endpoint-url", env["AWS_ENDPOINT_URL"], "s3api", "create-bucket",
        "--bucket", "crab-test")
    remote = "crab://crab-test/models"
    writer = root / "writer"
    reader = root / "reader"
    run("git", "init", "-b", "main", "writer")
    run("crab", "configure", remote, "--provider", "s3", "--track", "*.bin", cwd=writer)
    assert run("git", "remote", "get-url", "origin", cwd=writer).decode().strip() == remote
    run("git", "add", "crab.toml", ".gitattributes", cwd=writer)

    def commit():
        payload = os.urandom(4 * 1024 * 1024)
        (writer / "model.bin").write_bytes(payload)
        run("crab", "add", "model.bin", cwd=writer)
        run("git", "commit", "-m", "Update model", cwd=writer)
        return payload, run("git", "rev-parse", "HEAD", cwd=writer)

    for command in (["repo", "list", "--service", "old"], ["login", "--provider", "aws-oidc"],
                    ["status", "--workflow"], ["storage", "auth", "login", "https://crab.build"],
                    ["data", "workflow", "status", "-R"]):
        result = subprocess.run(["crab", *command], cwd=writer, env=env,
                                capture_output=True, timeout=10)
        assert result.returncode == 2, command
    tokens = Path(env["HOME"]) / ".config/crab/tokens"
    tokens.mkdir(parents=True, exist_ok=True)
    providers = ("aws-oidc", "gcp-workload-identity", "azure-entra", "crab-auth")
    for name in (*providers, "unrelated"):
        (tokens / f"{name}.json.enc").write_bytes(b"fixture")
    run("crab", "storage", "auth", "logout", "--all", cwd=writer)
    assert (tokens / "unrelated.json.enc").read_bytes() == b"fixture"
    assert all(not (tokens / f"{name}.json.enc").exists() for name in providers)
    auth = run("crab", "storage", "auth", "status", "--json", cwd=writer)
    assert json.loads(auth)["schema"] == "auth.status"
    releases = run("crab", "data", "release", "list", "--json", cwd=writer)
    assert json.loads(releases)["schema"] == "release.list"
    first, first_oid = commit()
    run("crab", "push", "origin", "HEAD:refs/heads/main", cwd=writer)
    common = run("git", "-c", "protocol.version=2", "fetch", "--negotiate-only",
                 "--negotiation-tip=HEAD", "origin", cwd=writer)
    assert common.splitlines() == [first_oid.strip()]
    home("reader-home")
    run("crab", "clone", "--branch", "main", "--lazy", remote, "reader")
    assert run("git", "rev-parse", "HEAD", cwd=reader) == first_oid
    model = reader / "model.bin"
    pointer = run("git", "show", "HEAD:model.bin", cwd=reader)
    assert model.read_bytes() == pointer != first

    def status():
        result = json.loads(run("crab", "storage", "status", "--json", cwd=reader))
        assert result["schema"] == "status"
        return result["data"]

    assert status()["pointer"] == 1
    # A configured Git endpoint wins over a stale project content URL.
    policy = reader / "crab.toml"
    original = policy.read_text()
    assert remote in original
    policy.write_text(original.replace(remote, "crab://crab-test/unused"))
    fetched = json.loads(run("crab", "fetch", "--include", "model.bin", "--json", cwd=reader))
    policy.write_text(original)
    assert fetched["schema"] == "fetch" and fetched["data"]["objects_fetched"] == 1
    assert fetched["data"]["bytes_downloaded"] == len(first)
    assert model.read_bytes() == pointer
    run("crab", "hydrate", "model.bin", cwd=reader)
    assert model.read_bytes() == first
    assert status()["hydrated"] == 1
    listing = run("crab", "ls-files", cwd=reader).decode().splitlines()
    assert any("hydrated" in row and row.endswith("model.bin") for row in listing)
    files = json.loads(run("crab", "ls-files", "--json", cwd=reader))["data"]["files"]
    assert [item["name"] for item in files if item["hydrated"]] == ["model.bin"]
    run("crab", "dehydrate", "model.bin", cwd=reader)
    assert model.read_bytes() == pointer
    run("crab", "hydrate", "model.bin", cwd=reader)
    assert model.read_bytes() == first
    stats = run("crab", "storage", "cache", "stats", "--json", cwd=reader)
    assert json.loads(stats)["schema"] == "cache.stats"
    env["HOME"] = str(root / "writer-home")
    second, second_oid = commit()
    assert second_oid != first_oid
    run("git", "push", "origin", "main", cwd=writer)
    env["HOME"] = str(root / "reader-home")
    run("git", "fetch", "origin", cwd=reader)
    assert run("git", "rev-parse", "origin/main", cwd=reader) == second_oid
    run("git", "remote", "add", "hosted", "https://host.invalid/alice/other.git", cwd=reader)
    run("git", "config", "branch.main.pushRemote", "hosted", cwd=reader)
    pulled = json.loads(run("crab", "pull", "--json", cwd=reader))
    assert pulled["schema"] == "pull" and pulled["data"]["remote"] == "origin"
    assert pulled["data"]["changed_files"] == 1
    run("crab", "hydrate", "model.bin", cwd=reader)
    assert model.read_bytes() == second
    run("crab", "pull", "--remote", "origin", "--branch", "main", cwd=reader)
    assert run("git", "rev-parse", "HEAD", cwd=reader) == second_oid
    home("fresh-home")
    run("crab", "clone", "--branch", "main", "--no-lazy", remote, "fresh")
    assert run("git", "rev-parse", "HEAD", cwd=root / "fresh") == second_oid
    assert (root / "fresh/model.bin").read_bytes() == second

    env["HOME"] = str(root / "writer-home")
    # In a mixed worktree the Git push default overrides the fetch upstream.
    run("git", "remote", "add", "hosted", "https://host.invalid/alice/other.git", cwd=writer)
    run("git", "config", "branch.main.remote", "hosted", cwd=writer)
    run("git", "config", "remote.pushDefault", "origin", cwd=writer)
    third = os.urandom(4 * 1024 * 1024)
    (writer / "model.bin").write_bytes(third)
    run("crab", "ship", "model.bin", "-m", "Ship model", cwd=writer)
    third_oid = run("git", "rev-parse", "HEAD", cwd=writer)
    assert third_oid != second_oid

    # The same lazy reader now opts into automatic hydration. Its tracked
    # project URL points elsewhere, so only the selected fetch URL can work.
    env["HOME"] = str(root / "reader-home")
    policy = reader / "crab.toml"
    assert remote in policy.read_text()
    policy.write_text(policy.read_text().replace(remote, "crab://crab-test/unused"))
    (reader / ".crab/local.toml").write_text(
        '[checkout]\nlazy = true\n[hydrate]\nauto = true\ninclude = ["*.bin"]\n'
    )
    auto = json.loads(run("crab", "pull", "--remote", "origin", "--json", cwd=reader))
    assert auto["schema"] == "pull" and auto["data"]["hydrated"] == 1
    assert run("git", "rev-parse", "HEAD", cwd=reader) == third_oid
    assert model.read_bytes() == third
    print("Verified automatic hydration from selected storage remote", flush=True)

    # Even a normally eager checkout must leave this update as a pointer.
    env["HOME"] = str(root / "fresh-home")
    fresh = root / "fresh"
    skipped = json.loads(run("crab", "pull", "--no-hydrate", "--json", cwd=fresh))
    assert skipped["data"]["hydrated"] == 0
    assert run("git", "rev-parse", "HEAD", cwd=fresh) == third_oid
    assert (fresh / "model.bin").read_bytes() == run("git", "show", "HEAD:model.bin", cwd=fresh) != third

    home("git-home")
    run("git", "config", "--global", "alias.crab-status", "!crab status")
    run("git", "config", "--global", "alias.ship", "!echo custom")
    for _ in range(2):
        run("crab", "install", "--global", "--aliases", "--no-completions")
    assert run("git", "config", "--global", "alias.ship").strip() == b"!echo custom"
    assert run("git", "config", "--global", "alias.crab-status").strip() == b"!crab storage status"
    run("git", "clone", "--branch", "main", remote, "plain")
    plain = root / "plain"
    assert run("git", "rev-parse", "HEAD", cwd=plain) == third_oid
    run("git", "crab-status", "--porcelain", cwd=plain)
    run("crab", "hydrate", "model.bin", cwd=plain)
    assert (plain / "model.bin").read_bytes() == third

    (plain / "model.bin").write_bytes(b"uncommitted")
    rejected = subprocess.run(["crab", "dehydrate", "model.bin"], cwd=plain, env=env,
                              capture_output=True, timeout=20)
    assert (plain / "model.bin").read_bytes() == b"uncommitted"
    assert rejected.returncode != 0 or b"skip" in (rejected.stdout + rejected.stderr).lower()

    # A corrupt profile must block even a reachable bucket with the same name.
    profiles = Path(env["HOME"]) / ".config/crab/service-profiles"
    profiles.mkdir(parents=True, exist_ok=True)
    (profiles / "crab-test.json").write_text("{", encoding="utf-8")
    for target, error in [(remote, b"profile for crab-test is invalid"),
                          ("crab://crab.build/org/models", b"managed repository support is not enabled")]:
        result = subprocess.run(["git", "ls-remote", target], cwd=plain, env=env,
                                capture_output=True, timeout=20)
        assert result.returncode != 0 and error in result.stderr, target

    # The normal command discovers its own worktree. Exercise a Git-only
    # successor without an explicit Git directory or a persistent stream.
    env["HOME"] = str(root / "writer-home")
    (writer / "note").write_text("ordinary push")
    run("git", "add", "note", cwd=writer)
    run("git", "commit", "-m", "Add note", cwd=writer)
    run("crab", "push", "origin", "main", cwd=writer)
    tip = run("git", "rev-parse", "HEAD", cwd=writer).strip()
    assert run("git", "ls-remote", "origin", "refs/heads/main", cwd=writer).split()[0] == tip

    # Linked publication keeps no per-worktree leaf cache. A separate home
    # must be able to reconstruct the successor from storage alone.
    home("successor-home")
    run("crab", "clone", "--lazy", "--branch", "main", remote, "successor")
    successor = root / "successor"
    assert run("git", "rev-parse", "HEAD", cwd=successor).strip() == tip
    assert (successor / "note").read_bytes() == b"ordinary push"
    run("git", "fsck", "--full", cwd=successor)
    env["HOME"] = str(root / "writer-home")

    # Meter the complete process, including any retries and release. Keep the
    # endpoint stable across enrollment and the independently launched writer.
    from run_concurrent_push_smoke import RequestCountingProxy
    meter = RequestCountingProxy(env["AWS_ENDPOINT_URL"], "models")
    meter.start()
    try:
        upstream = env["AWS_ENDPOINT_URL"]
        env.update(AWS_ENDPOINT_URL=meter.url, AWS_ENDPOINT_URL_S3=meter.url)
        # An effective push rewrite must force Git's complete URL check,
        # before a dry run can claim it would publish to the original URL.
        for key, value in (("remote.origin.pushurl", "crab://crab-test/other"),
                           ("url.crab://crab-test/elsewhere.pushInsteadOf", remote)):
            override = dict(env, GIT_CONFIG_COUNT="1", GIT_CONFIG_KEY_0=key, GIT_CONFIG_VALUE_0=value)
            rejected = subprocess.run(["crab", "push", "--dry-run", "origin", "main"],
                                      cwd=writer, env=override, capture_output=True, timeout=20)
            assert rejected.returncode and b"single unchanged Git push URL" in rejected.stderr, key
        trace = root / "push-events.jsonl"
        for change in ("register", "advance"):
            (writer / "note").write_text(change)
            run("git", "commit", "-am", change, cwd=writer)
            before = meter.snapshot()["requests"]
            if change == "advance":
                env["GIT_TRACE2_EVENT"] = str(trace)
            run("crab", "push", "origin", "main", cwd=writer)
        assert meter.snapshot()["requests"] - before == 4, meter.snapshot()
        events = [json.loads(line) for line in trace.read_text().splitlines()]
        commands = [event["name"] for event in events if event["event"] == "cmd_name"]
        assert commands == ["config"], commands
    finally:
        env.update(AWS_ENDPOINT_URL=upstream, AWS_ENDPOINT_URL_S3=upstream)
        env.pop("GIT_TRACE2_EVENT", None)
        meter.close()
    tip = run("git", "rev-parse", "HEAD", cwd=writer).strip()
    assert run("git", "ls-remote", "origin", "refs/heads/main", cwd=writer).split()[0] == tip


def main(root, binary, hosted_server=None, moto=False, scenario=None, run_client=subprocess.run, *, hosted=None, standalone=round_trip):
    (root / "crab").symlink_to(binary)
    (root / "git-remote-crab").symlink_to(binary)
    data = root / "store"
    data.mkdir()
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        address = f"127.0.0.1:{listener.getsockname()[1]}"
    env = dict(PATH=f"{root}{os.pathsep}{os.environ['PATH']}", HOME=str(root),
               TMPDIR=str(root), CRAB_NO_KEYCHAIN="1", NO_PROXY="127.0.0.1,localhost", HTTPS_PROXY="http://127.0.0.1:1",
               HTTP_PROXY="http://127.0.0.1:1", GIT_CONFIG_NOSYSTEM="1", GIT_TERMINAL_PROMPT="0",
               GIT_AUTHOR_NAME="Writer", GIT_COMMITTER_NAME="Writer",
               GIT_AUTHOR_EMAIL="writer@example.test", GIT_COMMITTER_EMAIL="writer@example.test",
               AWS_REGION="us-east-1", AWS_DEFAULT_REGION="us-east-1",
               AWS_SECRET_ACCESS_KEY=secrets.token_hex(16), AWS_ACCESS_KEY_ID=secrets.token_hex(8),
               AWS_ENDPOINT_URL=f"http://{address}", AWS_ENDPOINT_URL_S3=f"http://{address}",
               AWS_ALLOW_HTTP="true", AWS_EC2_METADATA_DISABLED="true", AWS_MAX_ATTEMPTS="1")
    server_env = dict(env, RUSTFS_ACCESS_KEY=env["AWS_ACCESS_KEY_ID"],
                      RUSTFS_SECRET_KEY=env["AWS_SECRET_ACCESS_KEY"], RUSTFS_CONSOLE_ENABLE="false")
    storage = (["moto_server", "-H", "127.0.0.1", "-p", address.split(":")[1]] if moto else
               ["rustfs", "server", "--address", address, str(data)])
    with subprocess.Popen(storage,
                          cwd=root, env=server_env, stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL) as server:
        try:
            deadline = time.monotonic() + 60
            while subprocess.run(["aws", "--endpoint-url", env["AWS_ENDPOINT_URL"],
                                  "s3api", "list-buckets"], env=env, cwd=root,
                                 capture_output=True, timeout=10).returncode:
                if server.poll() is not None or time.monotonic() > deadline:
                    raise RuntimeError(f"{storage[0]} failed to start")
                time.sleep(0.5)
            if hosted_server:
                subprocess.run(["aws", "--endpoint-url", env["AWS_ENDPOINT_URL"], "s3api",
                                "create-bucket", "--bucket", "crab-test"], cwd=root, env=env,
                               check=True, timeout=30, stdout=subprocess.DEVNULL)
                from hosted_git import hosted_round_trip
                (hosted or hosted_round_trip)(root, env, hosted_server, scenario=scenario, run_client=run_client)
            else:
                standalone(root, env)
        finally:
            server.terminate()
            try:
                server.wait(timeout=10)
            except subprocess.TimeoutExpired:
                server.kill()


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("This test requires Python assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("crab", type=Path)
    parser.add_argument("server", nargs="?", type=Path)
    parser.add_argument("--moto", action="store_true")
    scenario = parser.add_mutually_exclusive_group()
    scenario.add_argument("--collaboration", dest="scenario", action="store_const", const="collaboration", help="Run the two-account issue, review and merge scenario")
    scenario.add_argument("--auth-only", dest="scenario", action="store_const", const="auth-only", help="Exercise server authentication without creating repositories")
    scenario.add_argument("--web-login", dest="scenario", action="store_const", const="web-login", help="Approve CLI login through Chromium and exercise private Git")
    scenario.add_argument("--repo-admin", dest="scenario", action="store_const", const="repo-admin",
                          help="Exercise repository administration, Git and browser restoration")
    scenario.add_argument("--publication", dest="scenario", action="store_const", const="publication",
                          help="Publish code and a large Git LFS object through Crab Server")
    scenario.add_argument("--direct-lfs", dest="scenario", action="store_const", const="direct-lfs",
                          help="Check scoped HTTPS uploads and downloads against RustFS")
    scenario.add_argument("--discussions", dest="scenario", action="store_const", const="discussions",
                          help="Exercise issue transfers, PR reviews, branch updates and auto-merge")
    scenario.add_argument("--discovery", dest="scenario", action="store_const", const="discovery",
                          help="Check pinned reads, workspace search and inbox revocation")
    scenario.add_argument("--planning", dest="scenario", action="store_const", const="planning",
                          help="Exercise projects, linked issue privacy and inherited push rules")
    scenario.add_argument("--releases", dest="scenario", action="store_const", const="releases",
                          help="Check Git release publication and streamed asset recovery")
    scenario.add_argument("--interop", dest="scenario", action="store_const", const="interop",
                          help="Recover Git, native Xet and LFS history through HTTPS and direct storage")
    scenario.add_argument("--team", dest="scenario", action="store_const", const="team",
                          help="Measure catalog writes and concurrent fetches and pulls after narrow pushes")
    scenario.add_argument("--failover", dest="scenario", action="store_const", const="failover",
                          help="Kill the repository owner and verify Git transfers on a surviving server")
    scenario.add_argument("--node-loss", dest="scenario", action="store_const", const="node-loss",
                          help="Kill, stop and freeze each of three servers under pushes and verify every commit")
    scenario.add_argument("--all-hosted", dest="scenario", action="store_const", const="all",
                          help="Run every hosted scenario and require every public command to succeed")
    args = parser.parse_args()
    if (args.moto or args.scenario) and not args.server:
        parser.error("Hosted options require the crab-server binary")
    server = args.server.resolve(strict=True) if args.server else None
    if args.scenario == "direct-lfs" and args.moto:
        parser.error("Direct LFS qualification requires RustFS")
    if args.scenario == "all":
        from hosted_suite import suite
        scenarios = ("collaboration", None, "auth-only", "web-login", "repo-admin", "publication",
                     "discussions", "discovery", "planning", "releases", "team", "failover")
        if not args.moto:
            scenarios += ("direct-lfs", "interop")
        suite(main, args.crab.resolve(strict=True), server, args.moto, scenarios)
        raise SystemExit(0)
    with tempfile.TemporaryDirectory() as directory:
        hosted = None
        if args.scenario == "node-loss":
            from hosted_git import hosted_round_trip
            hosted = partial(hosted_round_trip, nodes=3, durability="fleet")
        main(Path(directory), args.crab.resolve(strict=True), server, args.moto, args.scenario, hosted=hosted)
    if args.scenario == "interop":
        print("Direct and hosted recovery of Git, native Xet and LFS history passed")
    elif args.scenario == "failover":
        print("Hosted Git owner loss and recovery passed")
    elif args.scenario == "node-loss":
        print("Every acknowledged commit survived the loss of each node and of all nodes")
    elif args.scenario == "team":
        print("Hosted team Git transfers passed")
    elif args.scenario == "releases":
        print("Hosted releases, protected drafts and verified transfers passed")
    elif args.scenario == "planning":
        print("Hosted project planning and protected pushes passed")
    elif args.scenario == "discovery":
        print("Hosted browsing, search and personal work passed")
    elif args.scenario == "discussions":
        print("Hosted issues, reviews and scheduled merges passed")
    elif args.scenario == "direct-lfs":
        print("Signed LFS transfers and hosted publication passed")
    elif args.scenario == "publication":
        print("Hosted publication and large-file round trip passed")
    elif args.scenario == "repo-admin":
        print("Repository administration and browser restoration passed")
    elif args.scenario == "web-login":
        print("Browser login and private Git round trip passed")
    elif args.scenario == "collaboration":
        print("Hosted collaboration passed")
    elif args.scenario == "auth-only":
        print("Crab Server authentication passed")
    else:
        print("Hosted Git round trip passed" if server else "Serverless Git round trip passed")
