"""Validate the staging target before seeding, exercising or restarting it."""

from hashlib import sha256
import json
from os import environ as env
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
import tomllib


class Mismatch(ValueError):
    """A fixed diagnostic safe for the public evidence file."""


def require(condition, message):
    if not condition:
        raise Mismatch(message)


def execute(*args):
    return subprocess.run(args, capture_output=True, check=True, timeout=45).stdout


def aws(*args):
    return json.loads(execute("aws", *args, "--output", "json", "--no-cli-pager"))


def deployment(get, seed):
    workload = get("deployment")
    spec, status = workload["spec"], workload["status"]
    require(status["observedGeneration"] == workload["metadata"]["generation"]
            and spec["replicas"] >= 1
            and all(status.get(k) == spec["replicas"] for k in
                    ("replicas", "updatedReplicas", "readyReplicas", "availableReplicas")),
            "Incomplete API rollout")
    pod = spec["template"]["spec"]
    container, = [c for c in pod["containers"] if c["name"] == "crab-server"]
    require(re.fullmatch(r"sha256:[0-9a-f]{64}", env["CRAB_IMAGE_DIGEST"])
            and container["image"].endswith("@" + env["CRAB_IMAGE_DIGEST"]),
            "Wrong API image")
    mount, = [v["configMap"] for v in pod["volumes"] if v["name"] == "config"]
    require(mount["name"] == env["CRAB_RELEASE"]
            and mount["items"] == [{"key": "server.toml", "path": "server.toml"}],
            "Expected chart-managed server.toml")
    raw = get("configmap")["data"]["server.toml"]
    checksum = spec["template"]["metadata"]["annotations"]["checksum/managed-config"]
    # Helm hashes the template before YAML adds a final newline.
    require(sha256(raw.removesuffix("\n").encode()).hexdigest() == checksum,
            "ConfigMap differs from the rolled-out API")
    config = tomllib.loads(raw)
    require(config["auth"]["public_url"] == env["CRAB_ORIGIN"]
            and config["auth"]["issuer"] == env["CRAB_ISSUER"]
            and env["CRAB_STORAGE"].startswith("s3://")
            and config["storage"]["url"] == env["CRAB_STORAGE"],
            "Wrong staging auth or storage")
    if seed:
        return
    executor = config["cells"]["actions_executor"]
    require(executor["placement"] == "remote" and executor["slots"] in (1, 2)
            and re.fullmatch("[0-9a-f]{40}", env["CRAB_SOURCE"])
            and executor["server_source"] == env["CRAB_SOURCE"], "Wrong executor profile")
    return executor["slots"]


def runner(instance, operation):
    command = aws("ssm", "send-command", "--instance-ids", instance,
                  "--document-name", "CrabActions-" + instance, "--timeout-seconds", "60",
                  "--parameters", "operation=" + operation)["Command"]["CommandId"]
    deadline = time.monotonic() + 270
    while time.monotonic() < deadline:
        time.sleep(4)
        try:
            result = aws("ssm", "get-command-invocation", "--command-id", command,
                         "--instance-id", instance)
        except subprocess.CalledProcessError as error:
            # Run Command may not yet have published the invocation.
            if b"InvocationDoesNotExist" in error.stderr:
                continue
            raise
        if result["Status"] in ("Pending", "InProgress", "Delayed"):
            continue
        require(result["Status"] == "Success" and result["ResponseCode"] == 0,
                "Runner command failed")
        return json.loads(result["StandardOutputContent"])
    raise TimeoutError("No runner response")


def qualify(operation, directory, report):
    require(operation in ("seed", "check", "restart"), "Unknown operation")
    report["stage"] = "AWS identity"
    require(aws("sts", "get-caller-identity")["Account"] == env["CRAB_AWS_ACCOUNT"],
            "Wrong account")
    report["stage"] = "EKS"
    with TemporaryDirectory() as temp:
        path = str(Path(temp) / "config")
        execute("aws", "eks", "update-kubeconfig", "--name", env["CRAB_CLUSTER"],
                "--kubeconfig", path)

        def get(resource):
            return json.loads(execute("kubectl", "--kubeconfig", path, "--namespace",
                                      env["CRAB_NAMESPACE"], "get", resource,
                                      env["CRAB_RELEASE"], "-o", "json"))

        slots = deployment(get, operation == "seed")
        if operation == "seed":
            return
        policy = get("networkpolicy")
    report["stage"] = "EC2"
    instance = env["CRAB_INSTANCE"]
    require(re.fullmatch("i-[0-9a-f]{17}", instance), "Invalid instance")
    result = aws("ec2", "describe-instances", "--instance-ids", instance)
    host, = [h for r in result["Reservations"] for h in r["Instances"]]
    require(host["InstanceId"] == instance and host["State"]["Name"] == "running"
            and not host.get("PublicIpAddress") and host["Architecture"] == "arm64"
            and {"Key": "CrabActionsQualification", "Value": "staging"} in host["Tags"],
            "Expected a private staging runner")
    require(any(src.get("ipBlock", {}).get("cidr") == host["PrivateIpAddress"] + "/32"
                for rule in policy["spec"]["ingress"]
                if any(p["port"] == "management" for p in rule.get("ports", []))
                for src in rule.get("from", [])),
            "Runner missing from API ingress")
    report["stage"] = "SSM"
    if operation == "restart":
        before = json.loads((directory / "check.json").read_bytes())
        proof = json.loads((directory / "verify.json").read_bytes())
        require(before["ok"] and before["instance"] == instance and proof["ok"]
                and proof["repository"] == env["CRAB_REPOSITORY_ID"]
                and proof["origin"] == env["CRAB_ORIGIN"], "Missing verification")
    response = runner(instance, operation)
    invocation = response["invocation"]
    require(response["source"] == env["CRAB_SOURCE"] and response["slots"] == slots
            and response["storage"] == env["CRAB_STORAGE"]
            and re.fullmatch("[0-9a-f]{32}", invocation), "Wrong live runner")
    if operation == "restart":
        require(before["invocation"] != invocation, "Runner did not restart")
    report.update(instance=instance, invocation=invocation, source=response["source"], slots=slots)


if __name__ == "__main__":
    mode, destination = sys.argv[1:]
    evidence = {"ok": False, "stage": "configure"}
    try:
        qualify(mode, Path(destination), evidence)
        evidence.update(ok=True, stage="complete")
    except Exception as error:
        # Never publish raw command output, cluster configuration or SSM logs.
        evidence["error"] = str(error) if isinstance(error, Mismatch) else type(error).__name__
    data = json.dumps(evidence, indent=2)
    print(data)
    Path(destination, "preflight.json" if mode == "seed" else mode + ".json").write_text(data + "\n")
    sys.exit(0 if evidence["ok"] else 1)
