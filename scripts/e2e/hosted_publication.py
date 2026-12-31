"""Exercise Git remote selection and real LFS transfers without bucket credentials."""
from base64 import b64encode
from hashlib import sha256
import http.client
import json
import os
import ssl
from urllib.parse import urlsplit


def digest(path):
    checksum = sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            checksum.update(block)
    return checksum.hexdigest()


def staged_transfer(home, url, token, receipt, model):
    host = urlsplit(url).netloc
    route = "/git/alice/publish.git/info/lfs/crab-xet"
    context = ssl.create_default_context(cafile=str(home.parent / "public-ca.crt"))

    def request(method, path, body=None, expected=(200,)):
        headers = {"Authorization": "Basic " + b64encode(f"alice:{token}".encode()).decode()}
        if isinstance(body, dict):
            headers["Content-Type"] = "application/json"
            body = json.dumps(body).encode()
        connection = http.client.HTTPSConnection(host, context=context, timeout=45)
        try:
            connection.request(method, path, body, headers)
            response = connection.getresponse()
            assert response.status in expected, (method, path, response.status)
            return response.read()
        finally:
            connection.close()

    chunks = receipt["samples"][:2]
    with model.open("rb") as source:
        first, second = (source.read(size) for _, size in chunks)
    recipe = dict(repository=receipt["repository"], chunks=chunks, size=len(first + second),
                  oid=sha256(first + second).hexdigest())
    wrong = dict(recipe, oid=sha256(second + first).hexdigest())
    invalid = json.loads(request("POST", route, wrong))
    invalid_endpoint = route + "/" + invalid["session"]
    request("PUT", invalid_endpoint + "?first=0", first + second)
    request("POST", invalid_endpoint, expected=(422,))
    request("GET", route.removesuffix("crab-xet") + "objects/" + wrong["oid"]
            + "?size=" + str(wrong["size"]), expected=(404,))

    started = json.loads(request("POST", route, recipe))
    assert started["missing"] == [0, 1]
    recipe["resume"] = started["session"]
    endpoint = route + "/" + started["session"]
    request("POST", endpoint, expected=(422,))
    request("PUT", endpoint + "?first=0", first + second[:-1], (422,))
    request("PUT", endpoint + "?first=0", bytes(len(first)), (422,))
    # Drop the connection between verified batches. The repeated recipe
    # must consume the accepted first chunk only.
    request("PUT", endpoint + "?first=0", first)
    resumed = json.loads(request("POST", route, recipe))
    assert resumed == dict(session=started["session"], missing=[1])
    request("PUT", endpoint + "?first=1", second)

    def denied_after_create():
        request("POST", endpoint.replace("/publish.git/", "/attached.git/"), expected=(404,))

    def denied_after_revoke():
        request("POST", endpoint, expected=(401, 403, 404))

    return denied_after_create, denied_after_revoke


def publish(home, run, cli, revoke, credential, *, direct=False):
    repo = "alice/publish"
    writer = home / "publish"
    created = cli("repo", "create", repo, "--private", "--clone")
    url = created["cloneUrl"]

    def git(*args):
        return run("git", *args, cwd=writer)

    def crab(*args, cwd=writer, fail=False):
        print("crab", *args, "(expect failure)" if fail else "", flush=True)
        result = json.loads(run("crab", *args, "--json", cwd=cwd, fail=fail))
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
    # Read using the actual clone URL. A repository path must not depend on
    # direct storage policy, even in a worktree with a storage push default.
    tracked = home / "tracked"
    cloned = crab("clone", url, "tracked", "--branch", "main", "--depth", "1", cwd=home)
    assert cloned["url"] == url and cloned["branch"] == "main" and not cloned["lazy"]
    assert run("git", "rev-parse", "HEAD", cwd=tracked).decode().strip() == original
    assert run("git", "rev-parse", "--is-shallow-repository", cwd=tracked).strip() == b"true"
    assert not (tracked / ".crab").exists()
    run("git", "remote", "rename", "origin", "upstream", cwd=tracked)
    run("git", "remote", "add", "origin", "crab://crab-test/independent", cwd=tracked)
    run("git", "config", "branch.main.pushRemote", "origin", cwd=tracked)
    run("git", "config", "remote.pushDefault", "origin", cwd=tracked)
    run("git", "config", "remote.upstream.pushurl", "crab://crab-test/independent", cwd=tracked)
    (tracked / "crab.toml").write_text("[invalid storage policy")
    crab("clone", url, "unsupported", "--sync-chunk-index", cwd=home, fail=True)
    assert not (home / "unsupported").exists()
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

    rewrite = "url.https://other.invalid/.insteadOf"
    run("git", "config", rewrite, url, cwd=tracked)
    crab("pull", cwd=tracked, fail=True)
    run("crab", "fetch", cwd=tracked, fail=True)
    crab("clone", url, "rewritten", cwd=tracked, fail=True)
    assert not (tracked / "rewritten").exists()
    assert run("git", "rev-parse", "HEAD", cwd=tracked).decode().strip() == original
    run("git", "config", "--unset-all", rewrite, cwd=tracked)
    remote_ref = "refs/remotes/upstream/main"
    run("crab", "fetch", "--remote", "missing", cwd=tracked, fail=True)
    run("crab", "fetch", "--all", cwd=tracked, fail=True)
    run("crab", "fetch", "--no-sync-chunk-index", cwd=tracked, fail=True)
    preview = json.loads(run("crab", "fetch", "upstream", "--dry-run", "--json", cwd=tracked))
    assert preview["schema"] == "server.fetch" and preview["data"]["dryRun"]
    assert run("git", "rev-parse", remote_ref, cwd=tracked).decode().strip() == original
    fetched = json.loads(run("crab", "fetch", "--jsonl", cwd=tracked))
    assert fetched["schema"] == "server.fetch.event" and fetched["data"]["remote"] == "upstream"
    assert run("git", "rev-parse", remote_ref, cwd=tracked).decode().strip() == shipped["commit_oid"]
    assert run("git", "rev-parse", "HEAD", cwd=tracked).decode().strip() == original
    assert not (tracked / "model.bin").exists()
    pulled = crab("pull", cwd=tracked)
    assert pulled["remote"] == "upstream" and pulled["changed_files"] == 3
    assert run("git", "rev-parse", "HEAD", cwd=tracked).decode().strip() == shipped["commit_oid"]
    assert digest(tracked / "model.bin") == expected
    assert (tracked / "source.txt").read_bytes() == (writer / "source.txt").read_bytes()
    assert not (tracked / ".crab").exists()
    noop = json.loads(run("crab", "pull", "--remote", "upstream", "--branch", "main",
                          "--jsonl", cwd=tracked))
    assert noop["schema"] == "pull.event" and noop["data"]["changed_files"] == 0
    print("Verified 129 MiB SHA-256 after pull from the configured HTTPS upstream", flush=True)

    receipt_path, = (writer / ".git/crab/xet").glob("*/last.json")
    initial = json.loads(receipt_path.read_text())
    assert initial["oid"] == expected and initial["uploaded"] == model.stat().st_size
    if direct:
        assert initial["batches"] == 1
    else:
        assert 17 <= initial["batches"] <= 19
    before = receipt_path.stat().st_mtime_ns
    assert crab("push")["refs_pushed"] == 0
    assert receipt_path.stat().st_mtime_ns == before
    denied_other, denied_revoked = staged_transfer(home, url, credential["token"], initial, model)
    with model.open("r+b") as target:
        target.seek(64 * 1024 * 1024)
        target.write(os.urandom(4096))
    expected = digest(model)
    shipped = crab("ship", "model.bin", "-m", "Change 4 KiB of model")
    delta = json.loads(receipt_path.read_text())
    assert delta["oid"] == expected and 4096 <= delta["uploaded"] < 2 * 1024 * 1024
    assert delta["batches"] == 1
    assert crab("pull", cwd=tracked)["changed_files"] == 1
    assert digest(tracked / "model.bin") == expected
    print("Xet verified initial and incremental payload bytes and PUT counts",
          initial["uploaded"], initial["batches"], delta["uploaded"], delta["batches"], flush=True)

    # Exercise the /git/ URL advertised in the UI and pointer-only checkout.
    ui_url = url.replace("/alice/", "/git/alice/")
    lazy = home / "lazy"
    assert crab("clone", ui_url, "lazy", "--lazy", cwd=home)["lazy"]
    assert (lazy / "model.bin").read_bytes() == git("show", "HEAD:model.bin")
    payload = lazy / ".git/lfs/objects" / expected[:2] / expected[2:4] / expected
    fetch = ("crab", "fetch", "--remote", "origin", "--include", "*.bin", "--json")
    assert json.loads(run(*fetch, "--dry-run", cwd=lazy))["data"]["dryRun"]
    assert not payload.exists()
    warmed = json.loads(run(*fetch, cwd=lazy))
    assert warmed["data"]["operation"] == "lfs"
    assert digest(payload) == expected
    assert (lazy / "model.bin").read_bytes() == git("show", "HEAD:model.bin")
    updated = os.urandom(1024 * 1024)
    model.write_bytes(updated)
    shipped = crab("ship", "model.bin", "-m", "New model revision")
    assert crab("pull", "--no-hydrate", cwd=lazy)["changed_files"] == 1
    assert (lazy / "model.bin").read_bytes() == git("show", "HEAD:model.bin")
    assert crab("pull", "--remote", "origin", cwd=reader)["changed_files"] == 1
    assert (reader / "model.bin").read_bytes() == updated
    eager = home / "eager"
    assert not crab("clone", ui_url, "eager", "--eager", cwd=home)["lazy"]
    assert (eager / "model.bin").read_bytes() == updated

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

    denied_other()
    revoke(credential)
    denied_revoked()
    run("crab", "fetch", cwd=tracked, fail=True)
    before = run("git", "rev-parse", "HEAD", cwd=tracked)
    crab("pull", cwd=tracked, fail=True)
    assert run("git", "rev-parse", "HEAD", cwd=tracked) == before
    crab("clone", url, "revoked", cwd=home, fail=True)
    assert not (home / "revoked").exists()
    (writer / "source.txt").write_text("must stay local\n")
    before = git("status", "--porcelain")
    crab("ship", "source.txt", "-m", "Revoked", fail=True)
    assert git("status", "--porcelain") == before
    assert git("rev-parse", "HEAD").decode().strip() == shipped["commit_oid"]
    crab("push", fail=True)
    saved = crab("ship", "source.txt", "-m", "Local only", "--no-push")
    assert saved["committed"] and not saved.get("push")
    assert git("rev-parse", "HEAD").decode().strip() == saved["commit_oid"]
