#!/usr/bin/env python3
"""Run from the trusted control repository of a Crab CI pipeline."""

import argparse
import base64
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener


SHA = re.compile(r"[0-9a-f]{40}")
TOKEN = re.compile(r"[0-9a-f]{64}")
RUN_PATH = re.compile(r"/ci/runs/[0-9a-f-]{36}/[0-9a-f-]{36}")
SECRETS = ("CRAB_CI_TOKEN", "CRAB_REVIEW_TOKEN", "CODERABBIT_API_KEY")


def run_url(endpoint):
    """Returns an endpoint of this build's Crab run under the trusted origin."""
    origin = urlsplit(os.environ["CRAB_ORIGIN"])
    target = urlsplit(os.environ["CRAB_RUN_URL"])
    loopback_http = origin.scheme == "http" and origin.hostname in ("127.0.0.1", "::1")
    if (
        (origin.scheme != "https" and not loopback_http)
        or origin.path not in ("", "/")
        or origin.username is not None
        or origin.password is not None
        or origin.query
        or origin.fragment
        or (target.scheme, target.netloc) != (origin.scheme, origin.netloc)
        or target.query
        or target.fragment
        or not RUN_PATH.fullmatch(target.path)
    ):
        raise SystemExit("Crab run URL is outside the configured HTTPS or loopback origin.")
    return f"{origin.scheme}://{origin.netloc}{target.path}/{endpoint}"


def token(name):
    value = os.environ[name]
    if not TOKEN.fullmatch(value):
        raise SystemExit(f"Invalid {name}.")
    return value


def sha(side):
    value = os.environ[f"CRAB_{side}_SHA"]
    if not SHA.fullmatch(value) or value == "0" * 40:
        raise SystemExit("Crab CI requires a full commit SHA.")
    return value


def git(workdir, *arguments, env=None):
    if env is None:
        env = {name: value for name, value in os.environ.items() if not name.startswith("GIT_CONFIG")}
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
    for secret in SECRETS:
        env.pop(secret, None)
    return subprocess.run(
        ("git", "-C", workdir, *arguments), check=True, stdout=subprocess.PIPE, env=env
    ).stdout


def checkout(workdir, *, comparison):
    workdir.mkdir()
    git(workdir, "init", "--quiet")
    credential = base64.b64encode(f"crab-ci:{token('CRAB_CI_TOKEN')}".encode()).decode()
    env = {name: value for name, value in os.environ.items() if not name.startswith("GIT_CONFIG")}
    env.update(
        GIT_TERMINAL_PROMPT="0",
        GIT_CONFIG_COUNT="2",
        GIT_CONFIG_KEY_0="http.extraHeader",
        GIT_CONFIG_VALUE_0=f"Authorization: Basic {credential}",
        GIT_CONFIG_KEY_1="http.followRedirects",
        GIT_CONFIG_VALUE_1="false",
    )
    head = sha("HEAD")
    git(workdir, "-c", "protocol.version=2", "fetch", "--no-tags", run_url("head.git"), head, env=env)
    git(workdir, "checkout", "--quiet", "--detach", "FETCH_HEAD")
    if git(workdir, "rev-parse", "HEAD").decode().strip() != head:
        raise SystemExit("The fetched commit differs from the Crab head.")
    if comparison:
        base = sha("BASE")
        git(workdir, "-c", "protocol.version=2", "fetch", "--no-tags", run_url("base.git"), base, env=env)
        if git(workdir, "rev-parse", "FETCH_HEAD").decode().strip() != base:
            raise SystemExit("The fetched commit differs from the Crab base.")


def findings(events, changed, exit_code):
    completion = None
    annotations = []
    count = 0
    malformed = False
    for line in events:
        try:
            event = json.loads(line)
        except ValueError:
            malformed = True
            continue
        if not isinstance(event, dict):
            malformed = True
            continue
        if event.get("type") == "complete":
            completion = event
        elif event.get("type") == "finding":
            count += 1
            annotation = finding_annotation(event, changed)
            if annotation and len(annotations) < 30:
                annotations.append(annotation)
    complete = (
        exit_code == 0
        and not malformed
        and completion is not None
        and completion.get("status") in ("review_completed", "review_skipped")
        and completion.get("outcome") != "failed"
        and completion.get("unreviewedFileCount", 0) == 0
        and not completion.get("reused", False)
    )
    if not complete:
        description = "CodeRabbit could not confirm a complete review. Inspect the CI job for details."
    elif completion.get("status") == "review_skipped":
        description = "There were no changes to review."
    else:
        description = f"CodeRabbit reported {count} findings."
    if len(annotations) < count:
        description += f" {len(annotations)} findings are shown with file and line locations."
    return {
        "head_sha": sha("HEAD"),
        "base_sha": sha("BASE"),
        "complete": complete,
        "output": {"title": "CodeRabbit review", "summary": description, "annotations": annotations},
    }


def finding_annotation(event, changed):
    path = event.get("fileName")
    start, end = event.get("startLine"), event.get("endLine")
    message = event.get("comment") or event.get("codegenInstructions")
    if (
        not isinstance(path, str)
        or path not in changed
        or len(path.encode()) > 1024
        or not path.isprintable()
        or type(start) is not int
        or type(end) is not int
        or not 1 <= start <= end <= (1 << 53) - 1
        or not isinstance(message, str)
        or not message.strip()
    ):
        return None
    message = message.replace("\0", "").encode()[:2000].decode(errors="ignore").strip()
    if not message:
        return None
    severity = event.get("severity")
    return {
        "path": path,
        "start_line": start,
        "end_line": end,
        "level": "warning" if severity in ("critical", "major") else "notice",
        "message": message,
    }


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def post(endpoint, secret, document, subject, retry=(429, 502, 503, 504)):
    request = Request(
        run_url(endpoint),
        data=json.dumps(document, ensure_ascii=False).encode(),
        headers={"Authorization": f"Bearer {token(secret)}", "Content-Type": "application/json"},
        method="POST",
    )
    opener = build_opener(NoRedirect)
    for attempt in range(4):
        try:
            with opener.open(request, timeout=10) as response:
                if response.status == 204:
                    return
        except HTTPError as error:
            if error.code not in retry or attempt == 3:
                raise SystemExit(f"Crab rejected the {subject} (HTTP {error.code}).") from None
        except (OSError, TimeoutError):
            if attempt == 3:
                raise SystemExit(f"Crab did not accept the {subject}.") from None
        time.sleep(2 ** attempt)
    raise SystemExit(f"Crab did not accept the {subject}.")


def confirm():
    """Reports that the tests of the Crab head passed."""
    post("confirm", "CRAB_CI_TOKEN", {"sha": sha("HEAD")}, "confirmation")


def review():
    if os.environ.get("CRAB_REVIEW") != "1":
        return
    with tempfile.TemporaryDirectory() as temp:
        workdir = Path(temp) / "source"
        checkout(workdir, comparison=True)
        merge_base = git(workdir, "merge-base", sha("BASE"), sha("HEAD")).decode().strip()
        changed = set(
            git(workdir, "diff", "--name-only", "--diff-filter=ACMRT", "-z", merge_base, "HEAD")
            .decode(errors="replace")
            .split("\0")
        )
        env = os.environ.copy()
        env.pop("CRAB_REVIEW_TOKEN", None)
        env.pop("CRAB_CI_TOKEN", None)
        region = env.get("CODERABBIT_REGION", "us")
        if region not in ("us", "eu"):
            raise SystemExit("CodeRabbit region must be us or eu.")
        with tempfile.TemporaryFile() as output:
            try:
                result = subprocess.run(
                    ("coderabbit", "review", "--agent", "--committed", "--base-commit", merge_base,
                     "--region", region, "--api-key", env.pop("CODERABBIT_API_KEY")),
                    cwd=workdir, env=env, stdout=output, timeout=1800, check=False,
                )
                exit_code = result.returncode
            except (OSError, subprocess.TimeoutExpired):
                exit_code = 1
            output.seek(0)
            # Crab answers 409 until it records the build that runs this step.
            post("review", "CRAB_REVIEW_TOKEN", findings(output, changed, exit_code),
                 "review report", retry=(409, 429, 502, 503, 504))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    commands.add_parser("checkout").add_argument("directory", type=Path)
    commands.add_parser("confirm")
    commands.add_parser("review")
    options = parser.parse_args()
    if options.action == "checkout":
        checkout(options.directory, comparison=False)
    elif options.action == "confirm":
        confirm()
    else:
        review()


if __name__ == "__main__":
    main()
