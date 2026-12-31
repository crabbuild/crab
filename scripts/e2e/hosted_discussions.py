"""Exercise hosted CLI discussions with independent Git and browser API observers."""

import json
import time
import uuid


def wait_for(read, matches):
    deadline = time.monotonic() + 90
    while True:
        state = read()
        if matches(state):
            return state
        if time.monotonic() >= deadline:
            raise AssertionError("Server did not publish the expected discussion state")
        time.sleep(1)


def exercise(a, b, alice):
    repo = "engineering/design"
    target = "engineering/docs"
    path = f"/api/repos/{repo}"
    a.cli("repo", "create", target, "--private")
    a.cli("repo", "create", repo, "--private", "--clone")
    a.cwd = a.home / "design"
    a.git("symbolic-ref", "HEAD", "refs/heads/main")
    initial = a.commit("README.md", b"Design\n")
    identity = next(r["id"] for r in alice.request("/api/repos")["repositories"]
                    if r["name"] == "design" and r["owner"] == "engineering")

    def tip(branch):
        return a.git("ls-remote", "origin", "refs/heads/" + branch).split()[0].decode()

    def lock(kind, number):
        plural = "issues" if kind == "issue" else "pulls"
        a.cli(kind, "lock", number, "--reason", "off-topic")
        assert alice.request(f"{path}/{plural}/{number}/lock")["locked"]
        b.cli(kind, "comment", number, "-R", repo, "-b", "Blocked", fail=True)
        b.cli(kind, "unlock", number, "-R", repo, fail=True)
        a.cli(kind, "unlock", number)
        b.cli(kind, "comment", number, "-R", repo, "-b", "Allowed")

    def post_stale(route, payload):
        a.run("crab", "api", f"crab/repos/{repo}/{route}", "--method", "POST", "--input", "-",
              data=json.dumps(dict(repository_id=identity, input=payload)).encode(), fail=True)

    issue = str(a.cli("issue", "create", "-t", "Document the change")["number"])
    other = str(a.cli("issue", "create", "-t", "Separate issue")["number"])
    lock("issue", issue)
    a.cli("issue", "pin", other)
    a.cli("issue", "pin", issue)
    a.cli("issue", "unpin", issue)
    pins = alice.request(path + "/issues/pins")
    assert [row["number"] for row in pins["items"]] == [int(other)]
    a.cli("issue", "unpin", other)
    a.cli("issue", "transfer", other, "different/docs", fail=True)
    preview = a.cli("issue", "transfer", other, target)
    assert preview["state"] == "preview"
    a.cli("issue", "edit", other, "-t", "Moved issue")
    post_stale(f"issues/{other}/transfer", dict(request_id=str(uuid.uuid4()),
               version=preview["version"], destination=preview["destinationId"]))
    assert a.cli("issue", "transfer", other, target, "--yes")["state"] == "accepted"
    old = wait_for(lambda: alice.request(f"{path}/issues/{other}"),
                   lambda view: view.get("transfer", {}).get("state") == "ready")
    location = a.cli("issue", "transfer", other)["transfer"]
    assert location == old["transfer"] and location["repository"]["name"] == "docs"
    moved = a.cli("issue", "view", str(location["number"]), "-R", target)
    assert moved["title"] == "Moved issue"

    branch = a.cli("issue", "develop", issue, "--name", "guide", "--base", "main")
    assert branch["headOid"] == tip("guide") == initial
    linked = a.cli("issue", "develop", issue, "--list")["items"]
    assert any(i["reference"] == "refs/heads/guide" and i["exists"] for i in linked)
    a.git("push", "origin", "main:refs/heads/release")
    a.git("fetch", "origin")
    a.git("switch", "--track", "origin/guide")
    first = a.commit("guide.md", b"Install\nRun\n")
    pr = str(a.cli("pr", "create", "-B", "release", "-H", "guide", "-t", "Guide")["number"])
    pull = f"{path}/pulls/{pr}"
    lock("pr", pr)
    a.cli("pr", "edit", pr, "--base", "main")
    assert alice.request(pull)["base_ref"] == "refs/heads/main"
    a.cli("pr", "edit", pr, "--add-reviewer", "alice", fail=True)
    a.cli("pr", "edit", pr, "--add-reviewer", "bob")
    previous = a.cli("pr", "reviewers", pr)
    review = next(r for r in previous["items"] if r["name"] == "bob")
    assert review["state"] == "requested"
    a.cli("pr", "edit", pr, "--remove-reviewer", "bob")
    a.cli("pr", "edit", pr, "--add-reviewer", "bob")
    post_stale(f"pulls/{pr}/reviewers", dict(version=previous["version"],
               change=dict(kind="cancel", id=review["requestId"])))
    assert alice.request(pull + "/reviewers")["items"][0]["request"]["state"]["kind"] == "requested"

    a.git("switch", "main")
    base = a.commit("news", b"Base moved\n")
    a.git("switch", "guide")
    inline = ("pr", "inline", pr, "-R", repo, "--path", "guide.md", "--line", "2",
              "-b", "Document the command")
    b.cli(*inline, "--match-head-commit", initial, fail=True)
    b.cli(*inline, "--match-head-commit", first)
    thread = alice.request(pull + "/threads")["items"][0]
    assert thread["end_line"] == 2 and thread["path"] == "guide.md" and thread["base_oid"] == initial
    b.cli(*inline, "--pending", "--match-head-commit", first)
    a.cli("pr", "update-branch", pr, "--match-head-commit", initial, fail=True)
    update = a.cli("pr", "update-branch", pr, "--match-head-commit", first)
    head = tip("guide")
    assert head == update["headOid"] and head != first and tip("main") == base
    a.git("pull", "--ff-only")
    a.git("merge-base", "--is-ancestor", base, head)
    pending = ("pr", "pending-review", pr, "-R", repo)
    stale = b.cli(*pending)
    assert len(stale["items"]) == 1 and not a.cli(*pending)["items"]
    b.cli(*pending, "--submit", "approve", "--version", stale["version"],
          "--match-head-commit", head, fail=True)
    b.cli(*pending, "--discard", "--version", stale["version"])
    draft = b.cli(*inline, "--pending", "--match-head-commit", head)
    b.cli(*pending, "--discard", "--version", stale["version"], fail=True)
    edit = ("pr", "inline", pr, "-R", repo, "--path", "guide.md", "--line", "1",
            "-b", "Explain installation", "--pending", "--match-head-commit", head)
    another = b.cli(*edit)
    b.cli(*edit, "--replace", draft["commentId"], "--version", draft["version"], fail=True)
    revised = b.cli(*edit, "--replace", draft["commentId"], "--version", another["version"])
    assert revised["commentId"] == draft["commentId"]
    draft = b.cli(*pending, "--remove", another["commentId"], "--version", revised["version"])
    assert [row["body"] for row in draft["items"]] == ["Explain installation"]
    published = b.cli(*pending, "--submit", "comment", "--version", draft["version"],
                      "--match-head-commit", head, "-b", "Please clarify")
    assert len(published["threads"]) == 1 and not b.cli(*pending)["items"]
    assert len(alice.request(pull + "/threads")["items"]) == 2
    exercise_auto(a, b, alice, repo, pr, identity, head, base, tip, post_stale)


def exercise_auto(a, b, alice, repo, pr, identity, head, base, tip, post_stale):
    root = f"/api/repos/{repo}"
    team = f"/api/organizations/{alice.team}/repository-policy"
    auto = f"{root}/pulls/{pr}/auto-merge"

    def protect(version, queue):
        rule = dict(branch="main", required_approvals=0, required_checks=["ci"], require_merge_queue=queue)
        alice.request(root + "/settings/branch-protections", dict(expected_version=version, rules=[rule]),
                      "PUT", repository=identity)

    def success(oid):
        alice.request(f"{root}/statuses/{oid}", dict(request_id=str(uuid.uuid4()),
                      context="ci", state="success"), "POST", repository=identity)

    def wait_state(reason):
        return wait_for(lambda: alice.request(auto)["request"], lambda row: row["stopped"] == reason)

    alice.request(root + "/settings/merge-methods",
                  dict(expected_version=0, auto_merge=True, enabled=["merge_commit"]),
                  "PUT", repository=identity)
    protect(0, True)
    alice.request(team, dict(version=1, member_creation=True, baseline="write"), "PUT")
    schedule = ("pr", "merge", pr, "-R", repo, "--auto", "--match-head-commit", head)
    b.cli(*schedule, "--queue", "--when-ready")
    assert alice.request(auto)["request"]["waiting_for_queue"]
    alice.request(team, dict(version=2, member_creation=True, baseline="read"), "PUT")
    wait_state("permission_changed")
    assert tip("main") == base
    protect(1, False)
    scheduled = a.cli(*schedule)["request"]["request_id"]
    assert a.cli("pr", "merge", pr, "--disable-auto")["state"] == "canceled"
    current = a.cli(*schedule)["request"]["request_id"]
    post_stale(f"pulls/{pr}/disable-auto-merge", dict(request_id=scheduled))
    active = alice.request(auto)["request"]
    assert active["request_id"] == current != scheduled and active["stopped"] is None
    latest = a.commit("guide.md", b"Install\nRun locally\n")
    success(head)
    wait_for(lambda: alice.request(auto)["request"], lambda row: row["head_oid"] == latest)
    assert tip("main") == base
    assert a.cli("pr", "auto-merge", pr)["headOid"] == latest
    success(latest)
    wait_state("merged")
    a.git("fetch", "origin", "main")
    a.git("merge-base", "--is-ancestor", latest, "FETCH_HEAD")
    assert a.git("show", "FETCH_HEAD:guide.md") == b"Install\nRun locally\n"
