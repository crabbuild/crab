#!/usr/bin/env python3
"""Qualify real CloudFront browser downloads and remove the isolated AWS resources.

Requires an authenticated AWS CLI profile, a default public VPC/subnet in
us-east-1, SSH, Docker-free native test prerequisites, and agent-browser.
The tiny EC2 relay exposes only synthetic download routes; SSH forwarding keeps
Crab and its OIDC fixture local. sslip.io supplies an ephemeral public DNS name
and Caddy obtains its HTTPS certificate through ACME.
"""

import argparse
import hashlib
import json
import signal
from pathlib import Path
import subprocess
import time
import urllib.error
import urllib.request
import uuid

from qualify_browser_downloads import REPO, build_binary

TEST = "api::tests::large_downloads::browser_downloads_large_lfs_and_xet_through_cloudfront"


def aws(profile, *arguments):
    result = subprocess.run(
        ["aws", "--profile", profile, "--region", "us-east-1", "--output", "json", *arguments],
        check=True, capture_output=True, text=True,
    )
    return json.loads(result.stdout) if result.stdout.strip() else {}


def wait(predicate, message, seconds=1800):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(5)
    raise RuntimeError(message)


def cleanup(root, state):
    """Remove only IDs created by this run; keep the receipt on cleanup failure."""
    if state.get("cleaned_up"):
        return
    profile = state["profile"]
    if state.get("instance"):
        aws(profile, "ec2", "terminate-instances", "--instance-ids", state["instance"])
    if state.get("stack"):
        distribution = state.get("outputs", {}).get("DistributionId")
        if distribution:
            current = aws(profile, "cloudfront", "get-distribution-config", "--id", distribution)
            config = current["DistributionConfig"]
            behaviors = [config["DefaultCacheBehavior"], *config.get("CacheBehaviors", {}).get("Items", [])]
            if config["Enabled"] or any(b.get("LambdaFunctionAssociations", {}).get("Quantity") for b in behaviors):
                config["Enabled"] = False
                for behavior in behaviors:
                    behavior["LambdaFunctionAssociations"] = {"Quantity": 0}
                aws(profile, "cloudfront", "update-distribution", "--id", distribution,
                    "--if-match", current["ETag"], "--distribution-config", json.dumps(config))
            wait(lambda: aws(profile, "cloudfront", "get-distribution", "--id", distribution)
                 ["Distribution"]["Status"] == "Deployed", "CloudFront disable did not propagate")
        aws(profile, "cloudformation", "delete-stack", "--stack-name", state["stack"])

        def deleted():
            try:
                stack = aws(profile, "cloudformation", "describe-stacks",
                            "--stack-name", state["stack"])["Stacks"][0]
            except subprocess.CalledProcessError as error:
                if "does not exist" in error.stderr:
                    return True
                raise
            if stack["StackStatus"] == "DELETE_FAILED":
                events = aws(profile, "cloudformation", "describe-stack-events",
                             "--stack-name", state["stack"])["StackEvents"]
                failed = {e["LogicalResourceId"] for e in events
                          if e["ResourceStatus"] == "DELETE_FAILED" and e["LogicalResourceId"] != state["stack"]}
                if not failed or not failed <= {"Edge", "EdgeVersion"}:
                    raise RuntimeError("AWS cleanup failed outside Lambda replica release; inspect stack events")
                # AWS retains Lambda@Edge replicas after disassociation. Retry
                # deletion until replication releases the numbered version.
                aws(profile, "cloudformation", "delete-stack", "--stack-name", state["stack"])
            return False

        print("Removing CloudFront and waiting for Lambda@Edge replicas to release", flush=True)
        wait(deleted, "CloudFront cleanup incomplete; rerun --cleanup with this receipt", 14400)
    if state.get("instance"):
        wait(lambda: aws(profile, "ec2", "describe-instances", "--instance-ids", state["instance"])
             ["Reservations"][0]["Instances"][0]["State"]["Name"] == "terminated",
             "Relay termination incomplete")
    if state.get("group"):
        aws(profile, "ec2", "delete-security-group", "--group-id", state["group"])
    if state.get("key"):
        aws(profile, "ec2", "delete-key-pair", "--key-name", state["key"])
    if state.get("bucket"):
        subprocess.run(["aws", "--profile", profile, "--region", "us-east-1", "s3", "rm",
                        "s3://" + state["bucket"], "--recursive"], check=True,
                       stdout=subprocess.DEVNULL)
        aws(profile, "s3api", "delete-bucket", "--bucket", state["bucket"])
    state["cleaned_up"] = True
    (root / "resources.json").write_text(json.dumps(state, indent=2))
    (root / "ssh").unlink(missing_ok=True)
    print("Removed all resources created by this qualification", flush=True)


def main():
    def interrupted(_signal, _frame):
        raise KeyboardInterrupt("Interrupted; cleaning up owned AWS resources")

    signal.signal(signal.SIGTERM, interrupted)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile", required=True)
    parser.add_argument("--cleanup", type=Path, help="Retry cleanup from a prior run's artifact directory")
    args = parser.parse_args()
    if args.cleanup:
        state = json.loads((args.cleanup / "resources.json").read_text())
        if state["profile"] != args.profile:
            parser.error("cleanup must use the profile that created the run")
        cleanup(args.cleanup, state)
        return
    target, env, binary = build_binary()
    root = target / ("cloudfront-live-" + uuid.uuid4().hex[:12])
    root.mkdir(mode=0o700)
    state = {"profile": args.profile, "name": root.name.replace("cloudfront-live-", "crab-browser-cdn-")}

    def save():
        (root / "resources.json").write_text(json.dumps(state, indent=2))

    def call(*arguments):
        return aws(args.profile, *arguments)

    def ssh(*arguments, **options):
        return subprocess.run([
            "ssh", "-i", str(root / "ssh"), "-o", "StrictHostKeyChecking=accept-new",
            "-o", "UserKnownHostsFile=" + str(root / "known_hosts"),
            "-o", "ConnectTimeout=10", "ubuntu@" + state["ip"], *arguments,
        ], **options)

    test = tunnel = None
    save()
    try:
        call("sts", "get-caller-identity")
        state["bucket"] = state["name"]
        save()
        call("s3api", "create-bucket", "--bucket", state["bucket"])
        call("s3api", "put-public-access-block", "--bucket", state["bucket"],
             "--public-access-block-configuration",
             "BlockPublicAcls=true,IgnorePublicAcls=true,BlockPublicPolicy=true,RestrictPublicBuckets=true")
        subnet = call("ec2", "describe-subnets", "--filters", "Name=default-for-az,Values=true")["Subnets"][0]
        state["group"] = call("ec2", "create-security-group", "--group-name", state["name"],
                              "--description", "Isolated Crab browser CDN qualification", "--vpc-id", subnet["VpcId"])["GroupId"]
        save()
        address = urllib.request.urlopen("https://checkip.amazonaws.com", timeout=15).read().decode().strip()
        for port, cidr in [(22, address + "/32"), (80, "0.0.0.0/0"), (443, "0.0.0.0/0")]:
            call("ec2", "authorize-security-group-ingress", "--group-id", state["group"],
                 "--protocol", "tcp", "--port", str(port), "--cidr", cidr)
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(root / "ssh")], check=True)
        state["key"] = state["name"]
        save()
        call("ec2", "import-key-pair", "--key-name", state["key"], "--public-key-material", "fileb://" + str(root / "ssh.pub"))
        ami = call("ssm", "get-parameter", "--name", "/aws/service/canonical/ubuntu/server/24.04/stable/current/amd64/hvm/ebs-gp3/ami-id")["Parameter"]["Value"]
        userdata = "#!/bin/bash\nset -eu\nexport DEBIAN_FRONTEND=noninteractive\napt-get update -qq\napt-get install -y -qq caddy\n"
        state["instance"] = call("ec2", "run-instances", "--image-id", ami, "--instance-type", "t3.small",
                                 "--key-name", state["key"], "--subnet-id", subnet["SubnetId"], "--associate-public-ip-address",
                                 "--security-group-ids", state["group"], "--user-data", userdata,
                                 "--metadata-options", "HttpTokens=required",
                                 "--block-device-mappings", json.dumps([{"DeviceName": "/dev/sda1", "Ebs": {"VolumeSize": 20, "VolumeType": "gp3", "Encrypted": True, "DeleteOnTermination": True}}]),
                                 "--tag-specifications", json.dumps([{"ResourceType": "instance", "Tags": [{"Key": "Name", "Value": state["name"]}]}]))["Instances"][0]["InstanceId"]
        save()

        def running():
            instance = call("ec2", "describe-instances", "--instance-ids", state["instance"])["Reservations"][0]["Instances"][0]
            if instance["State"]["Name"] != "running":
                return False
            state["ip"] = instance["PublicIpAddress"]
            return True

        wait(running, "Relay did not start")
        state["host"] = state["name"] + "." + state["ip"].replace(".", "-") + ".sslip.io"
        save()
        wait(lambda: ssh("command -v caddy", stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0,
             "HTTPS relay bootstrap failed")
        # Caddy's default error logs include request URLs. Suppress them here:
        # even failed proxy requests must never persist the encrypted ticket.
        caddy = "{\n log default {\n  level FATAL\n }\n}\n" + state["host"] + " {\n handle /downloads/* {\n  reverse_proxy 127.0.0.1:8765\n }\n handle {\n  respond \"Crab isolated CDN relay\" 404\n }\n}\n"
        ssh("sudo tee /etc/caddy/Caddyfile >/dev/null && sudo systemctl restart caddy", input=caddy, text=True, check=True)

        def certificate_ready():
            try:
                urllib.request.urlopen("https://" + state["host"] + "/", timeout=10).close()
            except urllib.error.HTTPError as error:
                return error.code == 404
            except (urllib.error.URLError, TimeoutError):
                return False
            return False

        wait(certificate_ready, "Relay HTTPS certificate was not issued")
        subprocess.run(["node", str(REPO / "crates/crab-server/deploy/downloads/build.mjs"),
                        "https://" + state["host"], str(root / "edge")], check=True)
        code = root / "edge/edge.zip"
        key = "code/" + hashlib.sha256(code.read_bytes()).hexdigest() + ".zip"
        call("s3api", "put-object", "--bucket", state["bucket"], "--key", key, "--body", str(code))
        state["stack"] = state["name"]
        save()
        parameters = {"OriginHost": state["host"], "CodeBucket": state["bucket"], "CodeKey": key,
                      "CodeSha256": (root / "edge/edge.sha256").read_text().strip()}
        call("cloudformation", "create-stack", "--stack-name", state["stack"],
             "--template-body", "file://" + str(REPO / "crates/crab-server/deploy/downloads/cloudfront.yaml"),
             "--capabilities", "CAPABILITY_IAM", "--parameters", json.dumps([
                 {"ParameterKey": k, "ParameterValue": v} for k, v in parameters.items()]))

        def deployed():
            stack = call("cloudformation", "describe-stacks", "--stack-name", state["stack"])["Stacks"][0]
            if stack["StackStatus"] == "CREATE_COMPLETE":
                state["outputs"] = {o["OutputKey"]: o["OutputValue"] for o in stack["Outputs"]}
                save()
                return True
            if "FAILED" in stack["StackStatus"] or "ROLLBACK" in stack["StackStatus"]:
                events = call("cloudformation", "describe-stack-events", "--stack-name", state["stack"])["StackEvents"]
                failed = [e for e in events if e["ResourceStatus"].endswith("FAILED")]
                (root / "deployment-failure.json").write_text(json.dumps(failed, indent=2))
                raise RuntimeError("CloudFront deployment failed: " + "; ".join(e.get("ResourceStatusReason", "unknown") for e in failed))
            return False

        print("Waiting for the real CloudFront distribution", flush=True)
        wait(deployed, "CloudFront deployment timed out")
        distribution = call("cloudfront", "get-distribution", "--id", state["outputs"]["DistributionId"])["Distribution"]
        function = call("lambda", "get-function", "--function-name", state["outputs"]["EdgeVersionArn"])["Configuration"]
        assert distribution["Status"] == "Deployed"
        assert function["CodeSha256"] == parameters["CodeSha256"]
        # Keep deployment evidence free of credentials and viewer tickets.
        (root / "deployment.json").write_text(json.dumps({"distribution": distribution, "edge": function}, indent=2))
        credentials = call("configure", "export-credentials", "--format", "process")
        env.update(AWS_ACCESS_KEY_ID=credentials["AccessKeyId"], AWS_SECRET_ACCESS_KEY=credentials["SecretAccessKey"],
                   CRAB_BROWSER_CLOUDFRONT_BUCKET=state["bucket"], CRAB_BROWSER_CLOUDFRONT_VIEWER=state["outputs"]["ViewerUrl"])
        env.pop("AWS_SESSION_TOKEN", None)
        if credentials.get("SessionToken"):
            env["AWS_SESSION_TOKEN"] = credentials["SessionToken"]
        ready = target / "cloudfront-relay-ready"
        origin = target / "cloudfront-origin.json"
        ready.unlink(missing_ok=True)
        origin.unlink(missing_ok=True)
        with (root / "qualification.log").open("w") as log:
            test = subprocess.Popen([binary, TEST, "--exact", "--ignored", "--nocapture"], cwd=REPO, env=env,
                                    stdout=log, stderr=subprocess.STDOUT)
            wait(lambda: origin.is_file() or test.poll() is not None, "Test did not start")
            if test.poll() is not None:
                raise RuntimeError("Test exited before relay readiness; inspect qualification.log")
            local_port = json.loads(origin.read_text())["origin"].rsplit(":", 1)[1]
            tunnel = subprocess.Popen(["ssh", "-i", str(root / "ssh"), "-o", "StrictHostKeyChecking=yes",
                                       "-o", "UserKnownHostsFile=" + str(root / "known_hosts"),
                                       "-o", "ExitOnForwardFailure=yes", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=3",
                                       "-N", "-R", "127.0.0.1:8765:127.0.0.1:" + local_port, "ubuntu@" + state["ip"]])
            time.sleep(2)
            if tunnel.poll() is not None:
                raise RuntimeError("SSH relay did not establish its reverse forward")
            ready.touch()
            print("Running multi-GiB browser saves against CloudFront and real S3", flush=True)

            def finished():
                if tunnel.poll() is not None:
                    raise RuntimeError("The HTTPS relay lost its SSH forward")
                return test.poll() is not None

            wait(finished, "Browser qualification timed out", 7200)
            if test.returncode:
                raise RuntimeError("Browser qualification failed; inspect qualification.log")
        report = json.loads((target / "browser-cloudfront-downloads.json").read_text())
        assert report["cdn"] and len(report["results"]) == 2
        (root / "browser-cloudfront-downloads.json").write_text(json.dumps(report, indent=2))
        print("Real CloudFront browser proof passed; evidence in " + str(root), flush=True)
    finally:
        for process in [test, tunnel]:
            if process is not None and process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=30)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
        cleanup(root, state)


if __name__ == "__main__":
    main()
