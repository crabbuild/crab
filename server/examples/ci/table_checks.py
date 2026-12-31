"""Check one pinned Crab table against a trusted, versioned Tables rules file."""

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import re
import subprocess
from urllib.parse import urlsplit
import uuid


def rules(raw):
    policy = json.loads(raw)
    if (not isinstance(policy, dict)
            or set(policy) != {"version", "table", "column", "unique", "minRows", "maxNullPercent"}
            or type(policy["version"]) is not int or policy["version"] != 1
            or not isinstance(policy["table"], str)
            or not re.fullmatch(r"[a-z0-9_]+(?:\.[a-z0-9_]+)+", policy["table"])
            or not isinstance(policy["column"], str) or not policy["column"]
            or type(policy["unique"]) is not bool
            or type(policy["minRows"]) is not int or not 0 <= policy["minRows"] < 2**53
            or type(policy["maxNullPercent"]) not in (int, float)
            or not math.isfinite(policy["maxNullPercent"])
            or not 0 <= policy["maxNullPercent"] <= 100):
        raise ValueError("Invalid Tables rules file")
    return policy


def evaluate(policy, rows, missing, distinct):
    checks = {
        "minimum_rows": rows >= policy["minRows"],
        "null_rate": rows > 0 and missing * 100 <= rows * policy["maxNullPercent"],
    }
    if policy["unique"]:
        checks["unique"] = distinct == rows - missing
    return checks


def evaluate_table(args):
    import pyarrow.compute as pc
    from pyiceberg.catalog import load_catalog

    raw = args.rules.read_bytes()
    if len(raw) > 65536:
        raise ValueError("Rules file exceeds 64 KiB")
    policy = rules(raw)
    catalog = load_catalog("crab", **{
        "type": "rest", "uri": f"{args.server.rstrip('/')}/api/iceberg",
        "warehouse": f"{args.repository}/{args.commit}",
        "rest.sigv4-enabled": "true", "rest.signing-name": "execute-api",
        "rest.signing-region": "us-east-1", "client.region": "us-east-1",
        "client.access-key-id": os.environ["AWS_ACCESS_KEY_ID"],
        "client.secret-access-key": os.environ["AWS_SECRET_ACCESS_KEY"],
        "s3.endpoint": args.s3.rstrip("/"), "s3.path-style-access": "true",
    })
    table = catalog.load_table(policy["table"])
    name = policy["column"]
    if not any(field.name == name for field in table.schema().fields):
        raise ValueError("The required column is absent")
    # Never let an incomplete scan certify the candidate. Bound the
    # materialized column and let the CI runner enforce memory and time limits.
    limit = 1_000_000
    values = table.scan(selected_fields=(name,), limit=limit + 1).to_arrow()[name]
    if len(values) > limit:
        raise ValueError("Check exceeds one million rows. Use the Spark operator check.")
    distinct = pc.count_distinct(values).as_py() if policy["unique"] else None
    checks = evaluate(policy, len(values), values.null_count, distinct)
    passed = all(checks.values())
    if not passed or not args.quiet_on_success:
        print(json.dumps({"commit": args.commit, "rules_sha256": hashlib.sha256(raw).hexdigest(),
                          "table": policy["table"], "checks": checks}))
    return 0 if passed else 2


def report(args, state):
    import requests

    # The target and context belong to the trusted pipeline, never the rules file.
    url = f"{args.server.rstrip('/')}/api/repos/{args.repository}/statuses/{args.commit}"
    response = requests.post(url, auth=("crab", os.environ["CRAB_STATUS_TOKEN"]),
                             json={"request_id": str(uuid.uuid7()), "context": args.report,
                                   "state": state, "description": "Crab Tables quality checks"},
                             allow_redirects=False, timeout=30)
    if response.status_code != 201:
        raise RuntimeError(f"Could not publish quality status (HTTP {response.status_code})")


def branch_head(server, repository, branch):
    # Resolve once without checking out the monitored repository. Both the
    # Iceberg warehouse and any status report must use this exact commit.
    ref = "refs/heads/" + branch
    url = f"{server.rstrip('/')}/git/{repository}.git"
    result = subprocess.run(["git", "ls-remote", "--exit-code", "--refs", url, ref],
                            env={**os.environ, "GIT_TERMINAL_PROMPT": "0"},
                            capture_output=True, timeout=30, check=True)
    oid, separator, name = result.stdout.decode().rstrip("\n").partition("\t")
    if not separator or name != ref or not re.fullmatch("[0-9a-f]{40}", oid):
        raise ValueError("Expected one exact branch head")
    return oid


def check(args):
    if not re.fullmatch(r"[\w.-]+/[\w.-]+", args.repository) or ".." in args.repository.split("/"):
        raise ValueError("Expected owner/repository")
    origin = urlsplit(args.server)
    if (origin.scheme != "https" or not origin.hostname or origin.username is not None
            or origin.path not in ("", "/") or origin.query or origin.fragment):
        raise ValueError("Choose the HTTPS origin of the Crab Server")
    if args.commit is None:
        args.commit = branch_head(args.server, args.repository, args.branch)
    if not re.fullmatch("[0-9a-f]{40}", args.commit):
        raise ValueError("Expected a full Git commit")
    if not args.report:
        return evaluate_table(args)
    report(args, "pending")
    try:
        status = evaluate_table(args)
    except Exception:
        report(args, "error")
        raise
    report(args, "success" if status == 0 else "failure")
    return status


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for option in ("server", "s3", "repository"):
        parser.add_argument("--" + option, required=True)
    target = parser.add_mutually_exclusive_group(required=True)
    target.add_argument("--commit", help="Full candidate commit for a required check")
    target.add_argument("--branch", help="Branch name to resolve once for a scheduled check")
    parser.add_argument("--quiet-on-success", action="store_true", help="Only print failing checks for cron")
    parser.add_argument("--report", metavar="CONTEXT", help="Report this required status with CRAB_STATUS_TOKEN")
    parser.add_argument("rules", type=Path)
    raise SystemExit(check(parser.parse_args()))
