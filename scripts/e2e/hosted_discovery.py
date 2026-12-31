"""Compare CLI discovery to Git, then remove the reader's grant between pages."""


def exercise(a, b, alice):
    repo = "engineering/atlas"
    other = "engineering/atlas-docs"
    a.cli("repo", "create", repo, "--private", "--clone")
    a.cwd = a.home / "atlas"
    a.git("symbolic-ref", "HEAD", "refs/heads/main")
    folder = a.cwd / "src"
    folder.mkdir()
    for number in range(23):
        (folder / f"unit-{number:02}.rs").write_text(f"fn atlas_marker_{number}() {{}}\n")
    a.git("add", "src")
    path = "data & + #.bin"
    first = a.commit(path, bytes(range(256)) * 1024)
    tree = ("repo", "read-dir", "-R", repo, "--ref", first, "--limit", "1")
    page = b.cli(*tree)
    assert page["commit"] == first and page["hasMore"]
    assert page["directory_oid"] == a.git("rev-parse", f"{first}^{{tree}}").decode().strip()
    latest = a.commit(path, b"Second revision\n")
    following = b.cli(*tree, "--cursor", page["next"])
    assert following["commit"] == first and not following["hasMore"]
    entries = page["items"] + following["items"]
    assert [row["path"] for row in entries] == [path, "src"]
    assert entries[0]["oid"] == a.git("rev-parse", f"{first}:{path}").decode().strip()
    b.cli("repo", "read-dir", "-R", repo, "--ref", latest, "--cursor", page["next"], fail=True)
    raw = ("crab", "repo", "read-file", "-R", repo)
    expected = a.git("show", f"{first}:{path}")
    assert b.run(*raw, path, "--ref", first) == expected
    assert b.run(*raw, "--path-hex", entries[0]["path_hex"], "--ref", first) == expected
    assert b.run(*raw, path, "--ref", "main") == a.git("show", f"{latest}:{path}")
    assert not b.run(*raw, "missing", fail=True)
    b.cli("repo", "read-file", path, "-R", repo, fail=True)

    # A historical revision deliberately bypasses the default branch code index.
    scoped = ("search", "code", "atlas_marker", "-R", repo, "--ref", first,
              "--kind", "content", "--directory", "src", "--limit", "2")
    hits = b.cli(*scoped)
    assert len(hits["items"]) == 2 and hits["hasMore"] and hits["commit"] == first
    more = b.cli(*scoped, "--cursor", hits["next"])
    assert {row["path"] for row in hits["items"]}.isdisjoint(row["path"] for row in more["items"])
    sample = hits["items"][0]
    assert sample["lines"][0]["matched"].encode() in a.git("show", f"{first}:{sample['path']}")

    a.cli("repo", "create", other, "--private", "--add-readme")
    a.cli("repo", "create", "alice/atlas-hidden", "--private")
    catalog = ("search", "repos", "atlas", "--limit", "1")
    repos = b.cli(*catalog)
    next_repos = b.cli(*catalog, "--cursor", repos["next"])
    assert not next_repos["hasMore"]
    assert {row["name"] for row in repos["items"] + next_repos["items"]} == {"atlas", "atlas-docs"}
    b.cli("search", "repos", "docs", "--cursor", repos["next"], fail=True)

    a.cli("issue", "create", "-t", "Atlas parser", "-a", "bob")
    a.cli("issue", "create", "-R", other, "-t", "Atlas docs", "-a", "bob")
    a.cli("issue", "create", "-R", "alice/atlas-hidden", "-t", "Atlas hidden")
    a.git("switch", "-c", "review")
    a.commit("guide.md", b"Review this guide\n")
    pr = str(a.cli("pr", "create", "-B", "main", "-H", "review", "-t", "Atlas guide")["number"])
    a.cli("pr", "edit", pr, "--add-reviewer", "bob")
    assert len(a.cli("search", "issues", "Atlas")["items"]) == 1
    issues = ("search", "issues", "Atlas", "--workspace", "--limit", "1")
    discussions = b.cli(*issues)
    rest = b.cli(*issues, "--cursor", discussions["next"])
    assert {row["title"] for row in discussions["items"] + rest["items"]} == {"Atlas parser", "Atlas docs"}
    assert not rest["hasMore"]
    pulls = b.cli("search", "prs", "--workspace", "--owner", "engineering", "Atlas")
    assert [row["title"] for row in pulls["items"]] == ["Atlas guide"]
    status = b.cli("status")
    assert [row["title"] for row in status["reviewRequested"]["items"]] == ["Atlas guide"]
    assert len(status["assigned"]["items"]) == 2
    assert [row["title"] for row in a.cli("status")["authored"]["items"]] == ["Atlas guide"]
    inbox = ("status", "--relation", "assigned", "--limit", "1")
    assigned = b.cli(*inbox)
    assert assigned["hasMore"]
    b.cli("status", "--relation", "authored", "--cursor", assigned["next"], fail=True)

    code = ("search", "code", "atlas_marker", "--kind", "content")
    matches = b.cli(*code)
    assert matches["hasMore"] and all(row["repository"] == repo for row in matches["items"])
    b.cli("search", "code", "other", "--cursor", matches["next"], fail=True)
    found = list(matches["items"])
    current = matches
    while current["hasMore"]:
        current = b.cli(*code, "--cursor", current["next"])
        found.extend(current["items"])
    assert len(found) == len({row["path"] for row in found}) == 23
    assert all(row["commit"] == latest for row in found)

    alice.request(f"/api/organizations/{alice.team}/repository-policy",
                  dict(version=1, member_creation=True, baseline=None), "PUT")
    for args, previous in [(inbox, assigned), (issues, discussions), (code, matches), (catalog, repos)]:
        b.cli(*args, "--cursor", previous["next"], fail=True)
        assert b.cli(*args)["items"] == []
    assert not b.cli("status")["reviewRequested"]["items"]
    assert not b.run(*raw, path, "--ref", first, fail=True)
    b.cli(*tree, fail=True)
    assert len(a.cli("search", "issues", "--workspace", "Atlas")["items"]) == 3
