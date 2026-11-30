#!/usr/bin/env python3
"""Verify multi-GiB native browser downloads against isolated local RustFS."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import uuid


IMAGE = "ghcr.io/rustfs/rustfs:1.0.0-glibc@sha256:bffcab0c9d647aab0055d1c69d340b202d0909966b385932d4ead1aeb7602858"
TEST = "api::tests::large_downloads::browser_downloads_large_lfs_and_xet_without_cdn"
REPO = Path(__file__).resolve().parents[3]


def run(*arguments, **options):
    return subprocess.run(arguments, check=True, **options)


def build_binary():
    workspace = (Path.home() / "Workspace").resolve(strict=True)
    target = Path(os.environ["CARGO_TARGET_DIR"]).absolute()
    if not workspace.is_mount() or not target.resolve().is_relative_to(workspace / "crabbuild-target"):
        raise SystemExit("CARGO_TARGET_DIR must be beneath the mounted Workspace/crabbuild-target")
    target.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    # Reuse the completed incremental build directly; sccache rejects explicit
    # incremental mode. These settings apply only to this qualification process.
    env.update(CARGO_TARGET_DIR=str(target), CARGO_BUILD_BUILD_DIR=str(target),
               RUST_MIN_STACK="8388608",
               CARGO_INCREMENTAL="1", RUSTC_WRAPPER="")
    print("Building the browser qualification binary", flush=True)
    build = subprocess.run(
        ["cargo", "test", "-p", "crab-server", "--locked", "--lib", "--no-run",
         "--config", "profile.test.package.crab-server.debug=0", "--message-format=json"],
        cwd=REPO, env=env, stdout=subprocess.PIPE, text=True,
    )
    records = [json.loads(line) for line in build.stdout.splitlines() if line.startswith("{")]
    if build.returncode:
        for record in records:
            if record.get("reason") == "compiler-message":
                print(record["message"].get("rendered", ""), end="")
        raise SystemExit(build.returncode)
    binary = next(record["executable"] for record in records
                  if record.get("reason") == "compiler-artifact"
                  and record["target"]["name"] == "crab_server"
                  and record["profile"]["test"] and record.get("executable"))

    return target, env, binary


def main():
    target, env, binary = build_binary()
    name = "crab-browser-downloads-" + uuid.uuid4().hex[:12]
    # These credentials are public fixture values, scoped to this local container.
    env.pop("AWS_SESSION_TOKEN", None)
    env.pop("AWS_PROFILE", None)
    env.update(AWS_ACCESS_KEY_ID="crab-local-access",
               AWS_SECRET_ACCESS_KEY="crab-local-secret-key",
               AWS_DEFAULT_REGION="us-east-1", AWS_REGION="us-east-1",
               AWS_EC2_METADATA_DISABLED="true", AWS_PAGER="",
               CRAB_HTTP_CELL_TEST_BUCKET="crab-browser-downloads",
               CRAB_HTTP_CELL_TEST_PREFIX=name)
    with tempfile.TemporaryDirectory(prefix="browser-rustfs-", dir=target) as directory:
        mount = str(Path(directory).resolve()) + ":/data"
        try:
            run("docker", "run", "--rm", "--user", "0:0", "--entrypoint", "/bin/sh",
                "--volume", mount, IMAGE, "-c", "chown 10001:10001 /data")
            print("Starting isolated local RustFS", flush=True)
            run("docker", "run", "--detach", "--name", name,
                "--publish", "127.0.0.1::9000", "--memory", "1g", "--cpus", "2",
                "--env", "RUSTFS_ACCESS_KEY=" + env["AWS_ACCESS_KEY_ID"],
                "--env", "RUSTFS_SECRET_KEY=" + env["AWS_SECRET_ACCESS_KEY"],
                "--env", "RUSTFS_CONSOLE_ENABLE=false", "--volume", mount,
                IMAGE, stdout=subprocess.DEVNULL)
            address = run("docker", "port", name, "9000/tcp", capture_output=True,
                          text=True).stdout.strip()
            endpoint = "http://" + address
            env["CRAB_HTTP_CELL_TEST_ENDPOINT"] = endpoint
            for _ in range(120):
                ready = subprocess.run(
                    ["aws", "--endpoint-url", endpoint, "s3api", "list-buckets"],
                    env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                    timeout=10,
                )
                if ready.returncode == 0:
                    break
                time.sleep(0.25)
            else:
                raise RuntimeError("Local RustFS did not reach authenticated S3 readiness")
            run("aws", "--endpoint-url", endpoint, "s3api", "create-bucket", "--bucket",
                env["CRAB_HTTP_CELL_TEST_BUCKET"], env=env, stdout=subprocess.DEVNULL)
            print("Running real browser downloads with CDN disabled", flush=True)
            result = subprocess.run([binary, TEST, "--exact", "--ignored", "--nocapture"],
                                    cwd=REPO, env=env)
            if result.returncode:
                raise SystemExit(result.returncode)
            print("Verified report: " + str(target / "browser-origin-downloads.json"), flush=True)
        finally:
            # A failed start can still leave a named container behind.
            subprocess.run(["docker", "rm", "--force", name],
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            # RustFS uses its published unprivileged UID; return ownership of
            # only this runner's directory before TemporaryDirectory removes it.
            run("docker", "run", "--rm", "--user", "0:0", "--entrypoint", "/bin/sh",
                "--volume", mount, IMAGE, "-c", f"chown -R {os.getuid()}:{os.getgid()} /data")


if __name__ == "__main__":
    main()
