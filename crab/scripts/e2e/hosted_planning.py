"""Project commands across two accounts, a Chromium session and a real receive-pack."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import subprocess
import uuid


def exercise(a, b, alice):
    repo = "engineering/planning"
    path = f"/api/repos/{repo}"
    team = f"/api/organizations/{alice.team}"
    a.cli("repo", "create", repo, "--private", "--clone")
    a.cwd = a.home / "planning"
    a.git("symbolic-ref", "HEAD", "refs/heads/main")
    original = a.commit("README.md", b"Planning\n")
    identity = next(r["id"] for r in alice.request("/api/repos")["repositories"]
                    if r["name"] == "planning" and r["owner"] == "engineering")

    def project(*args, fail=False):
        return a.cli("project", *args, fail=fail)

    assert "board" in [t["id"] for t in project("template-list")["items"]]
    project("create", "-t", "No board", "--template", "unknown", fail=True)
    assert not alice.request(path + "/projects")["items"]
    board = project("create", "-t", "First", "--template", "board")["project"]
    root = f"{path}/projects/{board}"
    assert project("list")["items"][0]["id"] == board

    def version():
        return str(alice.request(root)["project"]["version"])

    project("edit", board, "-t", "Release board", "--version", version())
    project("edit", board, "-t", "Stale", "--version", "1", fail=True)
    assert project("view", board)["project"]["definition"]["name"] == "Release board"
    for verb, options in [
        ("copy", ["-t", "Stale copy"]),
        ("close", []),
        ("mark-template", []),
        ("field-create", ["--name", "Stale field", "--data-type", "text"]),
    ]:
        project(verb, board, "--version", "1", *options, fail=True)
    assert len(alice.request(path + "/projects")["items"]) == 1
    assert not alice.request(root)["project"]["definition"]["is_template"]
    field = project("field-create", board, "--version", version(), "--name", "Risk",
                    "--data-type", "single-select", "--single-select-options", "Low,High")["field"]
    assert field in [f["id"] for f in project("field-list", board)["items"]]
    draft = project("item-create", board, "-t", "Publish release notes")["item"]
    initial_page = project("item-list", board, "--id", draft)
    row = initial_page["items"][0]
    assert row["item"]["title"] == "Publish release notes"
    browser = dict(a.env, PLAYWRIGHT_BROWSERS_PATH=os.environ["PLAYWRIGHT_BROWSERS_PATH"])
    subprocess.run(["node", Path(__file__).resolve().with_name("hosted_planning.mjs"),
                    "https://" + alice.host, f"/{repo}/projects/{board}"],
                   cwd=a.home, env=browser, check=True, timeout=100)
    # Both edits start with the same observed item version. Exactly one may commit.
    def edit(value):
        args = ["crab", "project", "item-edit", board, "--id", draft, "--field-id", field,
                "--value", value, "--version", str(row["version"]), "--json"]
        run = subprocess.run(args, env=a.env, cwd=a.cwd, capture_output=True, timeout=120)
        reply = json.loads(run.stdout)
        assert reply["schema"] == "server.project.item-edit"
        if run.returncode:
            assert "409" in json.dumps(reply["error"])
            return None
        return value

    with ThreadPoolExecutor(max_workers=2) as threads:
        winners = list(filter(None, threads.map(edit, ("Low", "High"))))
    current = alice.request(root + "/items")["page"]
    saved = current["items"][0]
    assert winners == [saved["item"]["values"][field]]
    assert saved["version"] > row["version"]
    project("item-list", board, "--cursor", draft, "--revision", str(initial_page["revision"]), fail=True)
    resumed = project("item-list", board, "--cursor", draft, "--revision", str(current["revision"]))
    assert not resumed["items"]
    project("item-delete", board, "--id", draft, "--version", str(row["version"]), fail=True)
    project("field-delete", board, "--version", version(), "--id", field, fail=True)
    project("item-delete", board, "--id", draft, "--version", str(saved["version"]))
    assert not alice.request(root + "/items")["page"]["items"]
    project("field-delete", board, "--version", version(), "--id", field)
    assert field not in [f["id"] for f in alice.request(root)["project"]["definition"]["fields"]]
    project("mark-template", board, "--version", version())
    assert project("list", "--templates")["items"][0]["id"] == board
    copied = project("copy", board, "-t", "Second", "--version", version())["project"]
    assert alice.request(f"{path}/projects/{copied}")["project"]["definition"]["name"] == "Second"
    project("close", board, "--version", version())
    assert project("list", "--closed")["items"][0]["id"] == board
    project("item-create", board, "-t", "Archived", fail=True)
    project("close", board, "--undo", "--version", version())
    assert not alice.request(root)["project"]["archived"]

    secret = "Confidential roadmap"
    issue = a.cli("issue", "create", "-t", secret)["number"]
    org = ["--org", alice.team]
    shared = project("create", *org, "-t", "Shared")["project"]
    shared_root = f"{team}/projects/{shared}"
    listing = project("list", *org)
    assert listing["items"][0]["id"] == shared and isinstance(listing["revision"], int)
    project("mark-template", shared, *org, "--version", "1", fail=True)
    project("copy", shared, *org, "--version", "1", "-t", "Unsupported", fail=True)

    def link(action, fail=False):
        stamp = alice.request(shared_root)["project"]["version"]
        project(action, shared, *org, "--version", str(stamp), "--repository", identity, fail=fail)

    project("link", shared, *org, "--version", "0", "--repository", identity, fail=True)
    project("item-add", shared, *org, "--issue", str(issue), "--repository", identity, fail=True)
    assert not alice.request(shared_root)["repositories"]
    assert not alice.request(shared_root + "/items")["page"]["items"]
    link("link")
    assert project("view", shared, *org)["repositories"][0]["id"] == identity
    linked = project("item-add", shared, *org, "--issue", str(issue), "--repository", identity)["item"]
    visible = project("item-list", shared, *org)["items"][0]
    assert visible["work"]["title"] == secret
    project("item-edit", shared, *org, "--id", linked, "--version", str(visible["version"]),
            "--status", "In progress")
    visible = alice.request(shared_root + "/items")["page"]["items"][0]
    assert visible["work"]["title"] == secret and visible["item"]["status"] == "In progress"
    link("unlink", fail=True)
    assert secret in json.dumps(b.cli("project", "item-list", shared, *org))
    alice.request(team + "/repository-policy", dict(version=1, member_creation=True, baseline=None), "PUT")
    hidden = b.cli("project", "item-list", shared, *org)
    assert hidden["items"][0]["restricted"] and hidden["items"][0]["item"]["subject"] is None
    assert all(private not in json.dumps(hidden) for private in (secret, identity, repo))
    b.cli("project", "item-edit", shared, *org, "--id", linked, "--version", str(visible["version"]),
          "--title", "Exposed", fail=True)
    b.cli("project", "list", "-R", repo, fail=True)
    project("item-delete", shared, *org, "--id", linked, "--version", str(visible["version"]))
    link("unlink")
    assert not alice.request(shared_root)["repositories"]

    # A local and an inherited rule may share a UUID. Both scopes must be addressable.
    rule_id = str(uuid.uuid4())
    rule = dict(id=rule_id, name="Require reviews", target="branch", enforcement="active",
                include=["~DEFAULT_BRANCH"], exclude=[], restrict_creations=False,
                restrict_deletions=False, require_pull_request=True, required_approvals=1,
                required_code_owner_reviews=False, required_checks=[], required_integrations=[])
    entry = dict(ruleset=rule, repositories=dict(kind="selected", ids=[identity]))
    alice.request(team + "/rulesets", dict(expected_version=0, rulesets=[entry]), "PUT")
    local = dict(rule, name="Local rule", include=["local-only"])
    alice.request(path + "/rulesets", dict(expected_version=0, rulesets=[local]), "PUT", repository=identity)
    assert len(a.cli("ruleset", "list")["items"]) == 2
    assert a.cli("ruleset", "view", rule_id)["ruleset"]["name"] == local["name"]
    assert a.cli("ruleset", "view", rule_id, "--inherited")["ruleset"]["name"] == rule["name"]
    decision, = a.cli("ruleset", "check", "main")["matches"]
    assert decision["blocks_direct_update"] and decision["source"]["organization"] == alice.team
    assert not a.cli("ruleset", "check", "topic")["matches"]
    assert not a.cli("ruleset", "check", "main", "--tag")["matches"]
    a.git("commit", "--allow-empty", "-m", "Test the inherited rule")
    a.git("push", "origin", "HEAD:refs/heads/main", fail=True)
    assert a.git("ls-remote", "origin", "refs/heads/main").split()[0].decode() == original
    a.git("push", "origin", "HEAD:refs/heads/topic")
    assert a.git("ls-remote", "origin", "refs/heads/topic").split()[0] == a.git("rev-parse", "HEAD").strip()
