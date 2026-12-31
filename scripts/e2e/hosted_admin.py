"""Repository lifecycle against a standalone Crab Server with native Git."""
import json
import os
from pathlib import Path
import subprocess
import time
import uuid


def exercise(a, b, alice, bob):
    repo = "engineering/starter"
    assert "C++" in a.cli("repo", "gitignore", "list")["items"]
    assert "MIT" in a.cli("repo", "license", "list")["items"]
    ignore = a.cli("repo", "gitignore", "view", "Rust")["body"]
    assert "MIT License" in a.cli("repo", "license", "view", "MIT")["body"]
    a.cli("repo", "license", "view", "missing", fail=True)
    a.cli("repo", "create", repo, "--private", "--license", "missing", fail=True)
    a.cli("repo", "create", repo, "--private", "--description", "Example",
          "--add-readme", "--gitignore", "Rust", "--license", "MIT")
    a.cli("repo", "clone", repo, "writer")
    a.cwd = a.home / "writer"
    assert (a.cwd / "README.md").read_text() == "# starter\n\nExample\n"
    assert (a.cwd / ".gitignore").read_text() == ignore
    license_text = (a.cwd / "LICENSE").read_text()
    assert "MIT License" in license_text and "engineering" in license_text

    changed = a.cli("repo", "edit", "--description", "Published")
    identity = changed["repositoryId"]
    a.cli("repo", "edit", repo, "--description", "Stale", "--expected-version", "0", fail=True)
    a.cli("repo", "edit", repo, "--homepage", "https://example.test", "--template")
    a.cli("repo", "edit", repo, "--add-topic", "rust,storage")
    a.cli("repo", "edit", repo, "--remove-topic", "storage")
    view = a.cli("repo", "view", repo)
    assert view["description"] == "Published" and view["topics"] == ["rust"]
    assert view["isTemplate"] and view["homepage"].rstrip("/") == "https://example.test"
    b.cli("repo", "edit", repo, "--description", "Denied", fail=True)
    a.cli("repo", "delete", repo, "--preview", fail=True)
    a.login(alice.issue_token("Repository administrator", ["repo", "read:org", "delete_repo"]))
    b.login(bob.issue_token("Repository reader", ["repo", "read:org", "delete_repo"]))
    a.cli("repo", "create", "personal", "--private")
    a.cli("repo", "delete", "alice/personal", "--preview", fail=True)

    old = a.cli("repo", "delete", repo, "--preview")
    assert old["repositoryId"] == identity and old["canDelete"]
    renamed = a.cli("repo", "rename", "renamed", "-R", repo, "--yes")
    assert renamed["repositoryId"] == identity
    a.cli("repo", "create", repo, "--private")
    a.cli("repo", "delete", repo, "--confirm", old["confirmation"], fail=True)
    replacement = a.cli("repo", "delete", repo, "--preview")["repositoryId"]
    assert replacement != identity
    repo = "engineering/renamed"
    a.cli("repo", "delete", repo, "--confirm", old["confirmation"], fail=True)
    a.git("remote", "set-url", "origin", a.cli("repo", "view", repo)["cloneUrl"])
    a.cli("repo", "archive", repo, "--yes")
    assert a.cli("repo", "view", repo)["isArchived"]
    archived = a.cli("repo", "list", "engineering", "--archived")
    assert [row["nameWithOwner"] for row in archived["items"]] == [repo]
    a.git("commit", "--allow-empty", "-m", "Archived")
    a.git("push", "origin", "HEAD", fail=True)
    a.cli("repo", "edit", repo, "--description", "Frozen", fail=True)
    a.cli("repo", "unarchive", repo, "--yes")
    a.git("push", "origin", "HEAD")

    # Submit an observed head after a real push. The worker must fail
    # before publication even when the caller skips the CLI's fresh preview.
    source = b.cli("repo", "fork", repo, "--fork-name", "stale", "--preview")
    assert source["sourceRepositoryId"] == identity
    assert source["upstreamOid"] == a.git("rev-parse", "HEAD").decode().strip()
    a.commit("moved", b"new default branch tip")
    job = str(uuid.uuid4())
    request = dict(repository_id=identity, input=dict(
        request_id=job, name="stale",
        fork_head=dict(branch=source["branch"], oid=source["upstreamOid"])))
    state = json.loads(b.run("crab", "api", f"crab/repos/{repo}/fork", "--method", "POST",
                             "--input", "-", data=json.dumps(request).encode()))["data"]
    deadline = time.monotonic() + 90
    while state["state"] in ("queued", "running") and time.monotonic() < deadline:
        time.sleep(1)
        state = json.loads(b.run("crab", "api", f"crab/forks/{job}?source={identity}"))
    assert state["id"] == job and state["state"] == "failed", state
    b.cli("repo", "view", "bob/stale", fail=True)

    before = a.cli("repo", "delete", repo, "--preview")
    b.cli("repo", "delete", repo, "--confirm", before["confirmation"], fail=True)
    fork = "bob/copy"
    b.cli("repo", "fork", repo, "--fork-name", "copy", "--default-branch-only")
    forks = b.cli("repo", "list", "--fork")
    assert [row["nameWithOwner"] for row in forks["items"]] == [fork]
    b.cli("repo", "clone", fork, "copy")
    b.cwd = b.home / "copy"
    assert b.git("rev-parse", "HEAD") == a.git("rev-parse", "HEAD")
    a.cli("repo", "delete", repo, "--confirm", before["confirmation"], "--include-private-forks", fail=True)
    # The private fork appeared after this server-side deletion preview.
    request = dict(repository_id=identity, input=dict(
        request_id=str(uuid.uuid4()), confirmation=repo, version=before["version"],
        catalog_version=int(before["confirmation"].rsplit(":", 1)[1]), include_private_forks=True))
    a.run("crab", "api", f"crab/repos/{repo}/deletion", "--method", "POST", "--input", "-",
          data=json.dumps(request).encode(), fail=True)
    first = a.commit("one", b"one")
    stale = b.cli("repo", "sync", fork, "--preview")
    assert stale["state"] == "behind" and stale["upstreamOid"] == first
    head = a.commit("two", b"two")
    # Bypass the CLI's fresh preview to exercise the server-side tip guard.
    payload = dict(repository_id=stale["repositoryId"], input=dict(
        request_id=str(uuid.uuid4()), branch=stale["branch"], fork_oid=stale["forkOid"],
        upstream_oid=first, upstream_repository_id=stale["upstreamRepositoryId"]))
    b.run("crab", "api", f"crab/repos/{fork}/sync", "--method", "POST", "--input", "-",
          data=json.dumps(payload).encode(), fail=True)
    assert b.cli("repo", "sync", "--branch", "main")["result"]["commit"] == head
    b.git("pull", "--ff-only")
    assert b.git("rev-parse", "HEAD").decode().strip() == head
    b.commit("fork", b"fork")
    a.commit("upstream", b"upstream")
    assert b.cli("repo", "sync", "--preview")["state"] == "diverged"
    b.cli("repo", "sync", fail=True)

    preview = a.cli("repo", "delete", repo, "--preview")
    assert preview["privateForks"] == 1
    command = ("repo", "delete", repo, "--confirm", preview["confirmation"])
    a.cli(*command, fail=True)
    a.cli(*command, "--include-private-forks")
    a.cli("repo", "view", repo, fail=True)
    b.cli("repo", "view", fork, fail=True)
    assert a.cli("repo", "delete", "engineering/starter", "--preview")["repositoryId"] == replacement
    browser = dict(a.env, PLAYWRIGHT_BROWSERS_PATH=os.environ["PLAYWRIGHT_BROWSERS_PATH"])
    subprocess.run(["node", Path(__file__).resolve().with_name("hosted_restore.mjs"), "https://" + alice.host],
                   cwd=a.home, env=browser, check=True, timeout=100)
    assert a.cli("repo", "delete", repo, "--preview")["repositoryId"] == identity
    assert b.git("ls-remote", "origin", "refs/heads/main").split()[0] == b.git("rev-parse", "HEAD").strip()

    # Public forks keep their commits and become independent repositories.
    upstream = "engineering/public"
    detached = "engineering/independent"
    a.cli("repo", "create", upstream, "--public", "--add-readme")
    a.cli("repo", "fork", upstream, "--org", "engineering", "--fork-name", "independent")
    fork_view = a.cli("repo", "view", detached)
    assert fork_view["isFork"]
    expected = a.git("ls-remote", fork_view["cloneUrl"], "refs/heads/main")
    assert expected
    preview = a.cli("repo", "delete", upstream)
    assert preview["publicForks"] == 1 and preview["privateForks"] == 0
    a.cli("repo", "delete", upstream, "--confirm", preview["confirmation"])
    a.cli("repo", "view", upstream, fail=True)
    assert a.cli("repo", "view", detached)["isFork"] is False
    assert a.git("ls-remote", fork_view["cloneUrl"], "refs/heads/main") == expected
