#!/usr/bin/env python3
"""Qualify Crab billing on private, versioned AWS S3 with Stripe test mode."""

import argparse
import fcntl
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import time
import uuid


REPO = Path(__file__).resolve().parents[3]
TESTS = ("aws_s3_billing_clock_matches_exact_native_versions",
         "aws_s3_billing_reclaims_only_retired_lfs_incarnations",
         "aws_s3_billing_expires_unlinked_lfs_uploads",
         "aws_s3_billing_closes_a_shadow_cycle_for_two_payers")
ECHOED_CREDENTIAL = re.compile(r"(<(?:AWSAccessKeyId|Token-[0-9]+)>)[^<]*(</[^>]+>)")


def aws(profile, region, service, command, *args):
    cli = ["aws", "--profile", profile, "--region", region, "--no-cli-pager"]
    if service == "s3api":
        cli += ["--endpoint-url", f"https://s3.{region}.amazonaws.com"]
    result = subprocess.run(
        [*cli, service, command, *args, "--output", "json"],
        check=True, capture_output=True, text=True,
    )
    return json.loads(result.stdout) if result.stdout.strip() else {}


def bucket_call(state, command, *args):
    return aws(state["profile"], state["region"], "s3api", command,
               "--bucket", state["bucket"], "--expected-bucket-owner", state["owner"], *args)


def provision(state, save):
    state["bucket"] = f"crab-billing-qual-{uuid.uuid4()}"
    config = [] if state["region"] == "us-east-1" else [
        "--create-bucket-configuration", f"LocationConstraint={state['region']}",
    ]
    aws(state["profile"], state["region"], "s3api", "create-bucket",
        "--bucket", state["bucket"], *config)
    save()
    bucket_call(state, "put-public-access-block", "--public-access-block-configuration",
                "BlockPublicAcls=true,IgnorePublicAcls=true,BlockPublicPolicy=true,RestrictPublicBuckets=true")
    bucket_call(state, "put-bucket-versioning", "--versioning-configuration", "Status=Enabled")
    state["versioning_enabled_at"] = time.time()
    save()


def cleanup(state, save):
    while True:
        page = bucket_call(state, "list-object-versions", "--no-paginate")
        objects = [{"Key": item["Key"], "VersionId": item["VersionId"]}
                   for part in ("Versions", "DeleteMarkers") for item in page.get(part, [])]
        if not objects:
            break
        result = bucket_call(state, "delete-objects", "--delete", json.dumps({"Objects": objects}))
        if result.get("Errors"):
            raise RuntimeError("S3 failed to delete fixture versions. Retry cleanup using the receipt.")
    bucket_call(state, "delete-bucket")
    state["cleaned_up"] = True
    save()


def wait_for_versioned_reads(state, directory):
    path = directory / "versioning-probe"
    output = directory / "versioning-readback"
    deadline = time.monotonic() + 900
    while time.monotonic() < deadline:
        try:
            versions = []
            for body in (b"earlier version", b"later version"):
                path.write_bytes(body)
                created = bucket_call(state, "put-object", "--key", "versioning-probe", "--body", str(path))
                versions.append((created.get("VersionId"), body))
            if all(version and version != "null" for version, _ in versions):
                if versions[0][0] == versions[1][0]:
                    raise RuntimeError("S3 returned the same version for different probe payloads")
                for version, body in versions:
                    observed = bucket_call(state, "get-object", "--key", "versioning-probe",
                                           "--version-id", version, str(output))
                    if observed.get("VersionId") != version or output.read_bytes() != body:
                        raise RuntimeError("S3 returned different bytes or version metadata for the readiness probe")
                return
        except subprocess.CalledProcessError as error:
            if not re.search(r"\((?:404|NoSuchKey|NoSuchVersion)\)", error.stderr):
                raise
        time.sleep(5)
    raise RuntimeError("S3 versioned writes and reads did not become available within 15 minutes")


def build_tests(directory):
    scratch = directory / "tmp"
    scratch.mkdir(exist_ok=True)
    env = dict(os.environ, TMPDIR=str(scratch))
    commands = (
        ("binaries.json", ["cargo", "nextest", "list", "-p", "crab-server", "--lib", "--locked",
                           "--list-type", "binaries-only", "--message-format", "json"]),
        ("cargo.json", ["cargo", "metadata", "--locked", "--format-version", "1"]),
    )
    with (directory / "build.log").open("w") as log:
        for name, command in commands:
            with (directory / name).open("w") as output:
                result = subprocess.run(command, cwd=REPO, env=env, stdout=output, stderr=log)
            if result.returncode:
                raise RuntimeError(f"Preparing S3 billing test binaries failed. See {log.name}")


def qualify(state, directory):
    if bucket_call(state, "get-bucket-versioning").get("Status") != "Enabled":
        raise RuntimeError("The fixture bucket must have AWS S3 versioning enabled")
    block = bucket_call(state, "get-public-access-block").get("PublicAccessBlockConfiguration", {})
    if not all(block.get(key) for key in ("BlockPublicAcls", "IgnorePublicAcls", "BlockPublicPolicy",
                                          "RestrictPublicBuckets")):
        raise RuntimeError("The fixture bucket must block public access")

    # Isolate initial propagation behind a test-only key before writing any repository data.
    wait_for_versioned_reads(state, directory)
    env = os.environ.copy()
    for key in ("AWS_ENDPOINT_URL_S3", "AWS_ENDPOINT_URL", "AWS_ENDPOINT", "ENDPOINT_URL", "ENDPOINT"):
        env.pop(key, None)
    credentials = aws(state["profile"], state["region"], "configure", "export-credentials", "--format", "process")
    env.update(AWS_ACCESS_KEY_ID=credentials["AccessKeyId"], AWS_SECRET_ACCESS_KEY=credentials["SecretAccessKey"])
    env.pop("AWS_SESSION_TOKEN", None)
    if credentials.get("SessionToken"):
        env["AWS_SESSION_TOKEN"] = credentials["SessionToken"]
    env.update(CRAB_BILLING_TEST_S3_BUCKET=state["bucket"], CRAB_BILLING_TEST_S3_REGION=state["region"],
               CRAB_BILLING_TEST_SECRETS=str(Path(env["CRAB_BILLING_TEST_SECRETS"]).resolve()),
               TMPDIR=str(directory / "tmp"), RUST_MIN_STACK="8388608")

    expression = " | ".join(f"test({test})" for test in TESTS)
    command = ["cargo", "nextest", "run", "--binaries-metadata", str(directory / "binaries.json"),
               "--cargo-metadata", str(directory / "cargo.json"), "--run-ignored",
               "ignored-only", "-E", expression, "--test-threads", "1", "--no-tests", "fail",
               "--success-output", "final"]
    with (directory / "qualification.log").open("w") as log:
        with subprocess.Popen(command, cwd=REPO, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                              encoding="utf-8", errors="replace", start_new_session=True) as process:
            try:
                for line in process.stdout:
                    for key in ("AccessKeyId", "SecretAccessKey", "SessionToken"):
                        if credentials.get(key):
                            line = line.replace(credentials[key], "[redacted]")
                    log.write(ECHOED_CREDENTIAL.sub(r"\1[redacted]\2", line))
                    log.flush()
                if process.wait():
                    raise RuntimeError(f"S3 billing qualification failed. See {log.name}")
            except KeyboardInterrupt:
                if process.poll() is None:
                    os.killpg(process.pid, signal.SIGTERM)
                    try:
                        process.wait(timeout=30)
                    except subprocess.TimeoutExpired:
                        os.killpg(process.pid, signal.SIGKILL)
                        process.wait()
                raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile", required=True)
    parser.add_argument("--region", default="us-west-2")
    parser.add_argument("--evidence-dir", type=Path, required=True)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--resume", action="store_true", help="Run against the private bucket in an existing receipt")
    mode.add_argument("--cleanup", action="store_true", help="Remove only the disposable bucket in an existing receipt")
    args = parser.parse_args()
    if not re.fullmatch(r"[a-z]{2}-[a-z]+-[0-9]+", args.region):
        parser.error("use a commercial AWS region such as us-west-2")
    directory = args.evidence_dir.resolve()
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    with (directory / "qualification.lock").open("a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            parser.error("a qualification or cleanup already owns this evidence directory")
        run(args, parser, directory)


def run(args, parser, directory):
    receipt = directory / "resources.json"
    owner = aws(args.profile, args.region, "sts", "get-caller-identity")["Account"]
    state = {"profile": args.profile, "region": args.region, "owner": owner}
    if args.resume or args.cleanup:
        saved = json.loads(receipt.read_text())
        prefix, name = "crab-billing-qual-", saved["bucket"]
        if (any(saved[key] != value for key, value in state.items()) or not name.startswith(prefix)
                or str(uuid.UUID(name[len(prefix):])) != name[len(prefix):]):
            parser.error("receipt does not match the profile, region, and AWS account")
        state = saved
    elif receipt.exists():
        parser.error("evidence directory already contains a run. Use --resume or --cleanup.")

    def save():
        pending = receipt.with_suffix(".tmp")
        pending.write_text(json.dumps(state, indent=2) + "\n")
        pending.replace(receipt)

    if args.cleanup:
        if not state.get("cleaned_up"):
            cleanup(state, save)
        return
    if state.get("cleaned_up") or any(not os.environ.get(key) for key in
                                      ("CRAB_BILLING_TEST_SECRETS", "CRAB_BILLING_TEST_ACCOUNT")):
        parser.error("supply disposable PostgreSQL and Stripe test configuration for an unused run")
    if args.resume and not state.get("versioning_enabled_at"):
        parser.error("versioning setup did not finish. Clean up this receipt and start a fresh run.")

    def interrupted(_signal, _frame):
        raise KeyboardInterrupt

    signal.signal(signal.SIGTERM, interrupted)
    try:
        # Compile before provisioning or exporting short-lived AWS credentials.
        build_tests(directory)
        if not args.resume:
            provision(state, save)
        qualify(state, directory)
        state["test_passed"] = True
        save()
    finally:
        if receipt.is_file():
            cleanup(state, save)


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        raise SystemExit(ECHOED_CREDENTIAL.sub(r"\1[redacted]\2", error.stderr.strip())) from None
