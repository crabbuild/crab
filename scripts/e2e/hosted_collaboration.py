"""Two isolated Git users collaborate through the staged Crab CLI and native server."""

import json
import time
import uuid


def collaborate(root, env, alice, first, bob, second, *, scenario, run_client):
    team = f"/api/organizations/{alice.team}"
    alice.request(f"{team}/invitations/{bob.actor}", dict(version=0, role="member"), "PUT")
    invitation = f"{team}/invitation"
    decision = dict(version=1, accept=True)
    try:
        accepted = bob.request(invitation, decision, "POST")
    except ValueError as error:
        if error.args != ("POST", invitation, 504):
            raise
        # The detached catalog write can still hold the policy lease after a
        # timeout. Reuse its exact version so decide_locked can recover it.
        print("Invitation timed out. Recovering the same decision.", flush=True)
        for delay in (1, 2, 4, 8, 16):
            time.sleep(delay)
            try:
                accepted = bob.request(invitation, decision, "POST")
                break
            except ValueError as busy:
                if busy.args != ("POST", invitation, 429):
                    raise
        else:
            raise
    assert accepted["recipient"] == bob.actor and accepted["state"] == "accepted"
    assert accepted["version"] == decision["version"] + 1
    policy = dict(version=0, member_creation=True, baseline="write")
    if scenario == "repo-admin":
        policy.update(private_forks=True, baseline="read")
    if scenario in ("discussions", "releases"):
        policy["baseline"] = "read"
    alice.request(f"{team}/repository-policy", policy, "PUT")
    credentials = [first, second]

    class Client:
        def __init__(self, user):
            self.home = self.cwd = root / user
            self.home.mkdir()
            self.env = {k: v for k, v in env.items() if k.startswith("GIT_") or k in (
                "PATH", "CRAB_NO_KEYCHAIN", "SSL_CERT_FILE", "NO_PROXY",
            )}
            self.env.update(HOME=str(self.home), TMPDIR=str(self.home),
                            GIT_SSL_CAINFO=env["SSL_CERT_FILE"],
                            GIT_AUTHOR_NAME=user, GIT_COMMITTER_NAME=user)
            self.run("git", "config", "--global", "init.defaultBranch", "main")

        def run(self, *args, fail=False, data=None):
            result = run_client(args, input=data, cwd=self.cwd, env=self.env,
                                    capture_output=True, timeout=120)
            for credential in credentials:
                secret = credential["token"].encode()
                if secret in result.stdout or secret in result.stderr:
                    raise AssertionError("Child output disclosed a credential")
            if bool(result.returncode) != fail:
                raise AssertionError((args, result.returncode, result.stdout[:500], result.stderr[:500]))
            return result.stdout

        def cli(self, *args, fail=False, data=None):
            print(self.home.name, "crab", *args, "(expect failure)" if fail else "", flush=True)
            result = json.loads(self.run("crab", *args, "--json", fail=fail, data=data))
            depth = 1 if args[0] == "status" else 2
            if args[1:2] in (("license",), ("gitignore",)):
                depth = 3
            assert result["schema"] == "server." + ".".join(args[:depth])
            return result["error" if fail else "data"]

        def login(self, credential):
            credentials.append(credential)
            return self.cli("auth", "login", "--hostname", alice.host, "--with-token",
                            data=credential["token"].encode())["login"]

        def git(self, *args, fail=False):
            return self.run("git", *args, fail=fail)

        def commit(self, path, content):
            (self.cwd / path).write_bytes(content)
            self.git("add", path)
            self.git("commit", "-m", "Add " + path)
            self.git("push", "-u", "origin", "HEAD")
            return self.git("rev-parse", "HEAD").decode().strip()

    a, b = Client("alice"), Client("bob")
    assert a.login(first) == "alice" and b.login(second) == "bob"
    for account in (a, b):
        account.cli("auth", "setup-git")
        assert "engineering" in [row["login"] for row in account.cli("org", "list")["items"]]

    if scenario == "repo-admin":
        from hosted_admin import exercise
        return exercise(a, b, alice, bob)

    if scenario == "releases":
        from hosted_releases import exercise
        return exercise(a, b, alice, bob, first["token"])

    if scenario == "planning":
        from hosted_planning import exercise
        return exercise(a, b, alice)

    if scenario == "discovery":
        from hosted_discovery import exercise
        return exercise(a, b, alice)

    if scenario == "discussions":
        from hosted_discussions import exercise
        return exercise(a, b, alice)

    repo = "engineering/tools"
    a.cli("repo", "create", repo, "--private", "--clone")
    a.cwd = a.home / "tools"
    a.git("symbolic-ref", "HEAD", "refs/heads/main")
    a.commit("README.md", b"Hello\n")
    a.cli("label", "create", "triage", "--color", "0052cc")
    a.cli("label", "create", "triage", "--color", "aaaaaa", fail=True)
    assert a.cli("label", "edit", "triage", "--description", "Needs attention")["color"] == "0052cc"
    labels = a.cli("label", "list", "-R", repo)["items"]
    assert next(row for row in labels if row["name"] == "triage")["description"] == "Needs attention"
    first_page = a.cli("label", "list", "--limit", "1")
    assert first_page["hasMore"]
    rest = a.cli("label", "list", "--after", first_page["next"])
    assert first_page["items"] + rest["items"] == labels and not rest["hasMore"]
    a.cli("repo", "create", "backup", "--private")
    copied = a.cli("label", "clone", repo, "-R", "alice/backup")
    assert [row["name"] for row in copied["items"] if row["result"] == "copied"] == ["triage"]
    a.cli("label", "edit", "triage", "-R", "alice/backup", "--color", "aaaaaa")
    a.cli("label", "clone", repo, "-R", "alice/backup", fail=True)
    backup = a.cli("label", "list", "-R", "alice/backup")["items"]
    assert next(row for row in backup if row["name"] == "triage")["color"] == "aaaaaa"
    a.cli("label", "clone", repo, "-R", "alice/backup", "--force")
    a.cli("label", "delete", "triage", "-R", "alice/backup", "--yes")
    assert "triage" not in [row["name"] for row in a.cli("label", "list", "-R", "alice/backup")["items"]]

    a.cli("issue", "create", "-t", "Rejected", "-l", "missing", fail=True)
    issue = a.cli("issue", "create", "--title", "Guide", "--body", "Document setup", "--label", "triage")
    number = str(issue["number"])
    assert issue["labels"]["nodes"][0]["name"] == "triage"
    a.git("switch", "-c", "guide")
    old = a.commit("GUIDE.md", b"Install.\n")
    opened = a.cli("pr", "create", "--base", "main", "--head", "guide", "--draft",
                   "--title", "Guide", "--body", "Document installation")
    pr = str(opened["number"])
    assert opened["isDraft"] and pr == number
    assert a.cli("pr", "status")["headOid"] == old
    b.cli("pr", "merge", pr, "-R", repo, "--merge", "--match-head-commit", old, fail=True)
    assert a.cli("pr", "view", pr)["state"] == "OPEN"
    assert a.git("ls-remote", "--heads", "origin", "refs/heads/main").split()[0] == a.git(
        "rev-parse", "main").strip()
    assert a.cli("pr", "list")["items"][0]["number"] == opened["number"]
    assert [i["number"] for i in a.cli("issue", "list")["items"]] == [issue["number"]]
    assert a.cli("issue", "status")["authored"]["items"][0]["title"] == "Guide"
    edited = a.cli("issue", "edit", number, "--title", "Guide issue",
                   "--remove-label", "triage", "--add-assignee", "bob")
    assert edited["labels"]["nodes"] == []
    assert [user["login"] for user in edited["assignees"]["nodes"]] == ["bob"]
    a.cli("issue", "comment", number, "-b", "Issue only")
    assert a.cli("issue", "close", number)["state"] == "CLOSED"
    assert a.cli("pr", "view", pr)["state"] == "OPEN"
    assert a.cli("issue", "reopen", number)["state"] == "OPEN"
    assert a.cli("search", "issues", "Guide")["items"][0]["title"] == "Guide issue"
    assert a.cli("search", "prs", "Guide")["items"][0]["title"] == "Guide"
    a.cli("pr", "edit", pr, "--title", "Guide PR")
    assert a.cli("pr", "close", pr)["state"] == "CLOSED"
    assert a.cli("pr", "reopen", pr)["state"] == "OPEN"
    assert not a.cli("pr", "ready", pr)["isDraft"]
    a.cli("pr", "comment", pr, "-b", "Review this change")
    a.cli("pr", "review", pr, "--approve", "--match-head-commit", old, fail=True)
    b.cli("repo", "clone", repo, "review")
    b.cwd = b.home / "review"
    assert b.cli("issue", "view", number)["title"] == "Guide issue"
    assert b.cli("issue", "status")["assigned"]["items"][0]["title"] == "Guide issue"
    assert b.cli("pr", "view", pr)["title"] == "Guide PR"
    query = """query($n:Int!) { repository(owner:"engineering",name:"tools") {
        issue(number:$n) { comments(first:10) { nodes { body } } }
        pullRequest(number:$n) { comments(first:10) { nodes { body } } }
    } }"""
    payload = json.dumps(dict(query=query, variables=dict(n=int(number)))).encode()
    conversation = json.loads(b.run("crab", "api", "graphql", "--input", "-", data=payload))["data"]["repository"]
    assert conversation["issue"]["comments"]["nodes"] == [{"body": "Issue only"}]
    assert conversation["pullRequest"]["comments"]["nodes"] == [{"body": "Review this change"}]
    (b.cwd / "dirty").write_text("keep")
    b.cli("pr", "checkout", pr, fail=True)
    assert (b.cwd / "dirty").read_text() == "keep"
    (b.cwd / "dirty").unlink()
    b.cli("pr", "checkout", pr)
    assert b.git("rev-parse", "HEAD").decode().strip() == old
    assert b"+Install." in b.run("crab", "pr", "diff", pr)
    review = b.cli("pr", "review", pr, "--request-changes", "-b", "Specify the package")
    assert review["state"] == "CHANGES_REQUESTED"
    content = b"Install Crab.\n"
    head = a.commit("GUIDE.md", content)
    b.cli("pr", "review", pr, "--approve", "--match-head-commit", old, fail=True)
    b.cli("pr", "merge", pr, "--merge", "--match-head-commit", old, fail=True)
    b.cli("pr", "checkout", pr)
    assert b.git("rev-parse", "HEAD").decode().strip() == head
    b.cli("pr", "checks", pr, fail=True)

    repository = next(r for r in alice.request("/api/repos")["repositories"] if r["name"] == "tools")
    for state in ("pending", "failure", "success"):
        alice.request(f"/api/repos/{repo}/statuses/{head}",
                      dict(request_id=str(uuid.uuid4()), context="ci", state=state),
                      "POST", repository=repository["id"])
        status = b.cli("pr", "checks", pr, fail=state != "success")
    assert status["state"] == "SUCCESS" and status["headOid"] == head
    # Cross the old default, native page and GraphQL page boundaries.
    print("Publishing 100 check runs alongside one commit status", flush=True)
    for index in range(100):
        alice.request(f"/api/repos/{repo}/check-runs", dict(
            request_id=str(uuid.uuid4()), head_sha=head, name=f"check-{index}",
            status="completed", conclusion="success",
            output=dict(title="CLI check", summary="Passed"),
        ), "POST", repository=repository["id"])
        if index == 29:
            page = b.cli("pr", "checks", pr)
            assert len([item for item in page["items"] if "name" in item]) == 30
    checks = b.cli("pr", "checks", pr, "--watch")
    assert len(checks["items"]) == 101
    assert {"context": "ci", "state": "SUCCESS"} in checks["items"]
    assert {item["name"] for item in checks["items"] if "name" in item} == {
        f"check-{index}" for index in range(100)
    }
    approved = b.cli("pr", "review", pr, "--approve", "--match-head-commit", head, "-b", "Verified")
    assert approved["author"]["login"] == "bob" and approved["state"] == "APPROVED"
    query = """query($n:Int!) { repository(owner:"engineering",name:"tools") {
        pullRequest(number:$n) { reviews(first:10) { nodes { state author { login } commit { oid } } } }
    } }"""
    payload = json.dumps(dict(query=query, variables=dict(n=int(pr)))).encode()
    observed = json.loads(a.run("crab", "api", "graphql", "--input", "-", data=payload))["data"]
    reviews = observed["repository"]["pullRequest"]["reviews"]["nodes"]
    assert any(r["author"]["login"] == "bob" and r["commit"]["oid"] == head
               and r["state"] == "APPROVED" for r in reviews)
    merged = b.cli("pr", "merge", pr, "--merge", "--match-head-commit", head, "--delete-branch")
    assert merged["branchDeleted"]
    assert not b.git("ls-remote", "--heads", "origin", "refs/heads/guide")
    assert merged["state"] == "MERGED" and merged["mergeOid"]
    receipt = merged["crabMergeRequestId"]
    assert receipt and b.cli("pr", "view", pr)["crabMergeRequestId"] == receipt
    observed = a.cli("pr", "view", pr)
    assert observed["mergeCommit"]["oid"] == merged["mergeOid"]
    assert observed["crabMergeRequestId"] is None
    b.cli("repo", "clone", repo, "verify")
    b.cwd = b.cwd / "verify"
    b.git("merge-base", "--is-ancestor", head, "origin/main")
    assert (b.cwd / "GUIDE.md").read_bytes() == content
    # A cleanup retry must not remove another push to the same branch name.
    advanced = a.commit("NEXT.md", b"Follow-up\n")
    b.cli("pr", "merge", pr, "--delete-branch", "--match-head-commit", head, fail=True)
    assert b.git("ls-remote", "--heads", "origin", "refs/heads/guide").decode().split()[0] == advanced

    private_checkouts = a.cwd, b.cwd
    review_fork(a, b, bob)
    a.cwd, b.cwd = private_checkouts
    assert b.login(first) == "alice"
    b.cli("auth", "switch", "--hostname", alice.host, "--user", "missing", fail=True)
    assert b.cli("auth", "status")["login"] == "alice"
    b.cli("auth", "switch", "--hostname", alice.host, "--user", "bob")
    assert b.cli("auth", "status")["login"] == "bob"
    b.git("ls-remote", "origin")
    bob.request("/api/personal-access-tokens/" + second["id"], {}, "DELETE")
    b.cli("issue", "view", number, fail=True)
    b.git("ls-remote", "origin", fail=True)
    b.cli("auth", "switch", "--hostname", alice.host, "--user", "alice")
    b.git("ls-remote", "origin")
    assert b.cli("auth", "status")["login"] == "alice"
    b.cli("auth", "switch", "--hostname", alice.host, "--user", "bob", fail=True)
    assert b.cli("auth", "status")["login"] == "alice"
    a.git("ls-remote", "origin")


def review_fork(a, b, bob):
    # A real fork has its own repository identity. Bob opens a PR from his
    # fork. Alice has only the upstream remote when she checks it out.
    a.cwd, b.cwd = a.home, b.home
    upstream = "engineering/upstream"
    a.cli("repo", "create", upstream, "--public", "--clone")
    a.cwd = a.home / "upstream"
    a.git("symbolic-ref", "HEAD", "refs/heads/main")
    a.commit("README.md", b"Upstream\n")
    source = next(r for r in bob.request("/api/repos")["repositories"]
                  if r["name"] == "upstream" and r["owner"] == "engineering")
    job = str(uuid.uuid4())
    bob.request(f"/api/repos/{upstream}/forks",
                dict(request_id=job, name="fork", destination="personal"),
                "POST", repository=source["id"])
    deadline = time.monotonic() + 90
    while True:
        state = bob.request(f"/api/imports/git/{job}")["state"]
        if state == "succeeded":
            break
        if state == "failed" or time.monotonic() >= deadline:
            raise AssertionError(("Fork did not complete", state))
        time.sleep(0.5)
    b.cli("repo", "clone", "bob/fork", "fork")
    b.cwd = b.home / "fork"
    b.git("switch", "-c", "feature")
    initial = b.commit("FEATURE.md", b"Feature\n")
    opened = b.cli("pr", "create", "-R", upstream, "--base", "main",
                   "--head", "bob/fork:feature", "--title", "Feature", "--draft")
    assert opened["headRepository"]["nameWithOwner"] == "bob/fork"
    number = str(opened["number"])
    b.cli("pr", "edit", number, "-R", upstream, "--title", "Fork contribution")
    b.cli("pr", "ready", number, "-R", upstream)
    b.cli("pr", "review", number, "-R", upstream, "--approve", "--match-head-commit", initial, fail=True)
    assert a.git("remote").split() == [b"origin"]
    a.cli("pr", "checkout", number)
    assert a.git("rev-parse", "HEAD").decode().strip() == initial
    patch = a.run("crab", "pr", "diff", number)
    assert b"+Feature" in patch and patch == a.git("diff", "main", "HEAD")
    files = json.loads(a.run("crab", "api", f"repos/{upstream}/pulls/{number}/files"))
    assert [(item["filename"], item["additions"]) for item in files] == [("FEATURE.md", 1)]
    a.cli("pr", "review", number, "--request-changes", "-b", "Explain the feature")
    updated = b.commit("FEATURE.md", b"Updated feature\n")
    a.cli("pr", "review", number, "--approve", "--match-head-commit", initial, fail=True)
    a.git("remote", "add", "contributor", b.git("remote", "get-url", "origin").decode().strip())
    a.cli("pr", "checkout", number, "-R", upstream)
    assert a.git("rev-parse", "HEAD").decode().strip() == updated
    patch = a.run("crab", "pr", "diff", number, "-R", upstream)
    assert b"+Updated feature" in patch and patch == a.git("diff", "main", "HEAD")
    approved = a.cli("pr", "review", number, "-R", upstream, "--approve")
    assert approved["commit"]["oid"] == updated and approved["author"]["login"] == "alice"
    a.cli("pr", "merge", number, "-R", upstream, "--delete-branch", fail=True)
    assert a.cli("pr", "view", number, "-R", upstream)["state"] == "OPEN"
