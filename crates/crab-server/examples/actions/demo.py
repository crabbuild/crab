"""Seed, enroll and exercise the private smoke repository in the demo VM."""

import hashlib
import io
import json
from pathlib import Path
import subprocess
import sys
import time
import urllib.parse
import urllib.request
import uuid
import zipfile


ORIGIN = "http://127.0.0.1:19140"
REPO = "/api/repos/crab/actions-demo"
WORKFLOW = "/actions/workflows/smoke.yml"
FILE = ".github/workflows/smoke.yml"
MAIN = "refs/heads/main"
MARKERS = {"build[0]": "Checkout verified", "verify[0]": "Artifact verified"}


def run(*args):
    return subprocess.check_output(args).decode().strip()


def git(*args):
    return run("git", "-C", "src", *args)


def request(path, body=None, *, binary=False):
    req = urllib.request.Request(ORIGIN + REPO + path)
    if body is not None:
        req.add_header("Origin", ORIGIN)
        req.add_header("Content-Type", "application/json")
        req.add_header("X-Crab-Repository-Id", repository)
        req.data = json.dumps(body).encode()
    with urllib.request.urlopen(req, timeout=30) as response:
        return response.read() if binary else json.load(response)


def key(name):
    run("openssl", "genpkey", "-algorithm", "ed25519", "-outform", "DER", "-out", name)
    public = subprocess.check_output(["openssl", "pkey", "-in", name, "-pubout", "-outform", "DER"])
    return public[-32:].hex()


def enroll():
    run("git", "init", "-q", "--initial-branch=main", "--object-format=sha1", "src")
    git("config", "user.name", "Crab Actions demo")
    git("config", "user.email", "demo@example.invalid")
    git("remote", "add", "origin", ORIGIN + "/git/crab/actions-demo.git")
    workflow = Path("src", FILE)
    workflow.parent.mkdir(parents=True)
    workflow.write_bytes(Path(__file__).with_name("smoke.yml").read_bytes())
    Path("src/README.md").write_text("# Crab Actions smoke test\n")
    git("add", FILE, "README.md")
    git("commit", "-qm", "Check checkout and artifact transfer")
    git("push", "origin", "main")
    commit = git("rev-parse", "HEAD")

    def preview(event, **details):
        plan = request(WORKFLOW + "/plan", dict(event=event, **details))
        jobs = [(job["id"], job["needs"]) for job in plan["jobs"]]
        # Never sign a branch tip substituted between the push and the preview.
        if (plan["commit"] != commit or plan["repository"] != repository or not plan["matched"]
                or plan["shared_actions"] or plan["runner_labels"] or plan["unset"]
                or jobs != [("build[0]", []), ("verify[0]", ["build[0]"])]):
            raise RuntimeError(f"Unexpected {event} plan for {commit}")
        return plan

    manual = preview("workflow_dispatch")
    push = preview("push", branch="main")
    pull = preview("pull_request", base="main", activity="opened")
    receipt = json.loads(Path("receipt.json").read_bytes())
    catalog = json.loads(Path("media/catalog.json").read_bytes())
    issuer = key("issuer.der")
    common = {k: receipt[k] for k in ("catalog_sha256", "image", "fence_image")}
    common.update(profile="crab-steps-v6", repository=repository, executor=key("executor.der"),
                  expires_ms=catalog["expires"] * 1000, log_lines=list(MARKERS.values()))

    def approve(name, plan, **events):
        scope = dict(reference=MAIN, path=FILE, **events)
        policy = dict(common, trusted_branch=scope, owner_epoch=plan["owner_epoch"], plan_digest=plan["plan_digest"])
        document = Path("approvals", name + ".json")
        document.write_text(json.dumps(policy))
        run("openssl", "pkeyutl", "-sign", "-rawin", "-inkey", "issuer.der",
            "-in", document, "-out", document.with_suffix(".sig"))

    # The combined policy uses the PR digest. Manual dispatch has its own grant.
    approve("manual", manual)
    approve("events", pull, on_push=True, on_pull_request=True, include_updates=True,
            push_plan_digest=push["plan_digest"])
    Path("issuer.der").unlink()
    with Path("server.toml").open("a") as config:
        config.write(f"""
[cells.actions_executor]
issuer = "{issuer}"
approvals = "{Path.cwd()}/approvals"
signing_key = "{Path.cwd()}/executor.der"
release_key = "{receipt['release_key']}"
server_source = "{catalog['source']}"
catalog = "{Path.cwd()}/media/catalog.json"
catalog_signature = "{Path.cwd()}/media/catalog.sig"
""")


def check(run_id, event, attempt=1):
    detail = "/actions/runs/" + run_id
    deadline = time.monotonic() + 180
    while True:
        view = request(detail)
        if not view["execution_enabled"]:
            raise RuntimeError(f"{run_id} has no matching approval")
        if view["status"] not in ("pending", "queued", "executing", "cancelling"):
            break
        if time.monotonic() >= deadline:
            raise TimeoutError(f"{run_id} is still {view['status']}")
        time.sleep(2)
    jobs = {job["id"]: job["state"] for job in view["jobs"]}
    if view["status"] != "success" or jobs != dict.fromkeys(MARKERS, "success"):
        raise RuntimeError(f"{run_id} ended with {view['status']}: {jobs}")
    for job, marker in MARKERS.items():
        logs = detail + "/jobs/" + urllib.parse.quote(job, safe="") + "/logs"
        for cursor in range(64):
            page = request(f"{logs}?cursor={cursor}&attempt={attempt}")
            if marker in page["step"]["stdout"]["lines"]:
                break
            if page["eof"]:
                raise RuntimeError(f"Missing {marker} in {job}")
        else:
            raise RuntimeError(f"Unexpected log length for {job}")

    artifact, = view["artifacts"]
    data = request(f"{detail}/artifacts/{artifact['id']}?attempt={attempt}", binary=True)
    if artifact["name"] != "run-proof" or hashlib.sha256(data).hexdigest() != artifact["sha256"]:
        raise RuntimeError("Unexpected artifact or digest")
    commit = view["run"]["commit"]
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        files = {name: archive.read(name).decode().strip() for name in archive.namelist()}
    if files != {"commit.txt": commit, "event.txt": event, "attempt.txt": str(attempt)}:
        raise RuntimeError(f"Unexpected archive contents for {run_id}")
    print(f"Verified {event} attempt {attempt} on {commit}", flush=True)
    return view["run"]


def automatic(event, reference, commit=None):
    for _ in range(60):
        for row in request("/actions/runs")["runs"]:
            if row["trigger"] == event and row["reference"] == reference and (not commit or row["commit"] == commit):
                return check(row["id"], event)
        time.sleep(2)
    raise TimeoutError(f"No {event} run for {reference}. Check Actions for skipped events.")


def verify():
    readme = Path("src/README.md")
    with readme.open("a") as file:
        file.write("\nOpen Actions and select smoke.yml to run the workflow.\n")
    git("commit", "-qam", "Run the approved workflow on main")
    git("push", "origin", "main")
    main = git("rev-parse", "HEAD")
    automatic("push", MAIN, main)

    submission = request(WORKFLOW + "/dispatch", dict(expected_commit=main, submission_id=str(uuid.uuid4())))
    run_id = submission["run"]["key"]["run"]
    check(run_id, "workflow_dispatch")
    request(f"/actions/runs/{run_id}/rerun", dict(expected_attempt=1, submission_id=str(uuid.uuid4())))
    rerun = check(run_id, "workflow_dispatch", 2)
    if rerun["commit"] != main:
        raise RuntimeError("Rerun changed commits")

    git("switch", "-qc", "test-merge")
    with readme.open("a") as file:
        file.write("\nThe pull request archive records the test merge commit.\n")
    git("commit", "-qam", "Explain the test merge")
    git("push", "origin", "test-merge")
    head = git("rev-parse", "HEAD")
    git("switch", "-q", "main")
    pull = request("/pulls", dict(request_id=str(uuid.uuid4()), title="Test a proposed merge", body="",
                                  base_ref=MAIN, head_ref="refs/heads/test-merge"))
    merge = automatic("pull_request", f"refs/pull/{pull['number']}/merge")
    if merge["pull"]["base_oid"] != main or merge["pull"]["head_oid"] != head or merge["commit"] in (main, head):
        raise RuntimeError("Expected a test merge of the two pushed commits")


if __name__ == "__main__":
    with urllib.request.urlopen(ORIGIN + "/api/repos", timeout=30) as repos:
        repo, = json.load(repos)["repositories"]
    repository = repo["id"]
    {"enroll": enroll, "verify": verify}[sys.argv[1]]()
