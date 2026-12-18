"""Exercise both Git push selection and real LFS transfer without bucket credentials."""
from hashlib import sha256
import json
import os


def digest(path):
    checksum = sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            checksum.update(block)
    return checksum.hexdigest()


def publish(home, run, cli, revoke, credential):
    repo = "alice/publish"
    writer = home / "publish"
    created = cli("repo", "create", repo, "--private", "--clone")
    url = created["cloneUrl"]

    def git(*args):
        return run("git", *args, cwd=writer)

    def crab(*args, fail=False):
        print("crab", *args, "(expect failure)" if fail else "", flush=True)
        result = json.loads(run("crab", *args, "--json", cwd=writer, fail=fail))
        assert result["schema"] == args[0]
        return result["error" if fail else "data"]

    git("symbolic-ref", "HEAD", "refs/heads/main")
    git("remote", "add", "backup", "crab://crab-test/independent")
    (writer / "source.txt").write_text("original code\n")
    git("add", "source.txt")
    git("commit", "-m", "Initial source")
    original = git("rev-parse", "HEAD").decode().strip()
    assert crab("push", "--dry-run")["refs_pushed"] == 0
    # Empty repositories also have a default branch name. Inspect the refs.
    cli("repo", "clone", repo, "preview")
    assert not run("git", "for-each-ref", cwd=home / "preview")
    initial = crab("push")
    assert initial["remote_url"] == url and initial["refs_pushed"] == 1
    assert crab("push", "origin", "main")["refs_pushed"] == 0

    (writer / "source.txt").write_text("published code\n")
    git("remote", "set-url", "--add", "--push", "origin", url)
    git("remote", "set-url", "--add", "--push", "origin", url + ".other")
    before = git("status", "--porcelain")
    crab("ship", "source.txt", "-m", "Must fail", fail=True)
    assert git("rev-parse", "HEAD").decode().strip() == original
    assert git("status", "--porcelain") == before
    git("config", "--unset-all", "remote.origin.pushurl")
    git("config", "url.https://other.invalid/.pushInsteadOf", url)
    crab("push", fail=True)
    git("config", "--unset-all", "url.https://other.invalid/.pushInsteadOf")

    # No global credential helper. Git and its LFS hook both use the login
    # pinned by Crab for this single transport invocation.
    git("lfs", "install")
    model = writer / "model.bin"
    with model.open("wb") as target:
        target.truncate(129 * 1024 * 1024)
    before = git("status", "--porcelain")
    rejected = crab("ship", "model.bin", "-m", "Too large", fail=True)
    assert "git lfs track" in rejected["message"]
    assert git("status", "--porcelain") == before
    assert git("rev-parse", "HEAD").decode().strip() == original
    git("lfs", "track", "*.bin")
    with model.open("wb") as target:
        for _ in range(129):
            target.write(os.urandom(1024 * 1024))
    expected = digest(model)
    files = ["source.txt", ".gitattributes", "model.bin"]
    before = git("status", "--porcelain")
    assert crab("ship", *files, "-m", "Preview", "--dry-run")["dry_run"]
    assert git("status", "--porcelain") == before
    shipped = crab("ship", *files, "-m", "Publish code and model")
    assert shipped["committed"] and shipped["push"]["remote_url"] == url
    assert shipped["push"]["refs_pushed"] == 1
    assert f"oid sha256:{expected}\n" in git("show", "HEAD:model.bin").decode()
    assert not (writer / ".crab" / "staging").exists()
    cli("repo", "clone", repo, "reader")
    reader = home / "reader"
    assert run("git", "rev-parse", "HEAD", cwd=reader).decode().strip() == shipped["commit_oid"]
    assert (reader / "source.txt").read_bytes() == (writer / "source.txt").read_bytes()
    assert digest(reader / "model.bin") == expected
    print("Verified 129 MiB SHA-256 and Git commit in fresh clone", flush=True)

    # Import a committed branch without disturbing an independent origin.
    run("git", "init", "-b", "main", "local")
    local = home / "local"
    (local / "code.rs").write_text("fn main() {}\n")
    run("git", "add", "code.rs", cwd=local)
    run("git", "commit", "-m", "Local source", cwd=local)
    oid = run("git", "rev-parse", "HEAD", cwd=local)
    backup = "crab://crab-test/independent"
    attached = cli("repo", "create", "attached", "--source", "local", "--private")
    assert run("git", "remote", "get-url", "origin", cwd=local).decode().strip() == attached["cloneUrl"]
    cli("repo", "clone", "alice/attached", "attached-reader")
    assert not run("git", "for-each-ref", cwd=home / "attached-reader")
    run("git", "remote", "set-url", "origin", backup, cwd=local)
    create = ["repo", "create", "from-source", "--source", "local", "--private", "--push"]
    cli(*create, fail=True)
    cli("repo", "view", "alice/from-source", fail=True)
    rewrite = "url.https://other.invalid/.pushInsteadOf"
    run("git", "config", rewrite, url.rsplit("/", 1)[0] + "/", cwd=local)
    cli(*create, "--remote", "hosted", fail=True)
    cli("repo", "view", "alice/from-source", fail=True)
    run("git", "config", "--unset-all", rewrite, cwd=local)
    imported = cli(*create, "--remote", "hosted")
    assert run("git", "remote", "get-url", "origin", cwd=local).decode().strip() == backup
    assert run("git", "remote", "get-url", "hosted", cwd=local).decode().strip() == imported["cloneUrl"]
    cli("repo", "clone", "alice/from-source", "source-reader")
    assert run("git", "rev-parse", "HEAD", cwd=home / "source-reader") == oid

    hook = local / ".git/hooks/pre-push"
    hook.parent.mkdir(exist_ok=True)
    hook.write_text("#!/bin/sh\nexit 1\n")
    hook.chmod(0o755)
    partial = cli("repo", "create", "rejected", "--source", "local", "--private",
                  "--remote", "blocked", "--push", fail=True)
    assert partial["details"]["outcome"] == "created"
    assert partial["details"]["publication"] == "unconfirmed"
    assert run("git", "rev-parse", "HEAD", cwd=local) == oid
    cli("repo", "clone", "alice/rejected", "rejected-reader")
    assert not run("git", "for-each-ref", cwd=home / "rejected-reader")

    hook.unlink()
    resumed = json.loads(run("crab", "push", "blocked", "--json", cwd=local))
    assert resumed["data"]["refs_pushed"] == 1
    cli("repo", "clone", "alice/rejected", "resumed-reader")
    assert run("git", "rev-parse", "HEAD", cwd=home / "resumed-reader") == oid

    revoke(credential)
    (writer / "source.txt").write_text("must stay local\n")
    before = git("status", "--porcelain")
    crab("ship", "source.txt", "-m", "Revoked", fail=True)
    assert git("status", "--porcelain") == before
    assert git("rev-parse", "HEAD").decode().strip() == shipped["commit_oid"]
    crab("push", fail=True)
    saved = crab("ship", "source.txt", "-m", "Local only", "--no-push")
    assert saved["committed"] and not saved.get("push")
    assert git("rev-parse", "HEAD").decode().strip() == saved["commit_oid"]
