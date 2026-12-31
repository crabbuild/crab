"""Exercise release publication, streaming and recovery with independent observers."""

import contextlib
import hashlib
import http.client
import time
import urllib.parse
import uuid


def connection(browser):
    return contextlib.closing(http.client.HTTPSConnection(
        browser.host, context=browser.context, timeout=45))


def native_asset(browser, path, status):
    cookie = "; ".join(f"{k}={v}" for k, v in browser.cookies.items())
    with connection(browser) as client:
        client.request("GET", path, headers={"Cookie": cookie})
        response = client.getresponse()
        assert response.status == status, response.status
        return response.read()


def exercise(a, b, alice, bob, token):
    repo = "engineering/builds"
    tag = "preview/v1"
    a.cli("repo", "create", repo, "--private", "--clone")
    a.cwd = a.home / "builds"
    a.git("symbolic-ref", "HEAD", "refs/heads/main")
    oid = a.commit("README.md", b"Release this revision\n")
    created = a.cli("release", "create", tag, "--target", "main", "--draft",
                    "--title", "Preview", "--notes", "First build", "--prerelease")
    assert created["target_oid"] == oid and created["draft"] and not created["tag_oid"]
    number = str(created["number"])
    detail = a.cli("release", "view", number, "--number")
    assert detail["tag_name"] == tag
    assert not b.cli("release", "list", "-R", repo)["items"]
    b.cli("release", "view", tag, "-R", repo, fail=True)
    assert not a.git("ls-remote", "--tags", "origin", f"refs/tags/{tag}")
    tip = a.commit("NEXT.md", b"The branch moved after the draft\n")
    # The first release number is also a valid short tag for a different draft.
    numeric = a.cli("release", "create", number, "--draft")
    assert numeric["target_oid"] == tip
    assert a.cli("release", "view", number)["number"] == numeric["number"]
    page = a.cli("release", "list", "--limit", "1")
    assert page["items"][0]["tag_name"] == number
    rest = a.cli("release", "list", "--limit", "1", "--cursor", str(page["next"]))
    assert rest["items"][0]["tag_name"] == tag
    a.cli("release", "delete", number, "--version", str(numeric["version"]), "--yes")
    native = f"/api/repos/{repo}/releases/{number}"
    endpoint = f"/api/v3/crab/repos/{repo}/releases/{number}/assets"
    name = "build 1+2.bin"
    content = bytes(range(256)) * 32769
    checksum = hashlib.sha256(content).hexdigest()
    (a.cwd / name).write_bytes(content)

    def upload_path(request_id, version, digest):
        params = dict(repository_id=detail["repository_id"], request_id=request_id,
                      name=name, version=version, size=len(content), sha256=digest)
        return endpoint + "?" + urllib.parse.urlencode(params)

    headers = {"Authorization": f"Bearer {token}", "Content-Type": "application/octet-stream",
               "Content-Length": str(len(content))}
    bad = str(uuid.uuid4())
    with connection(alice) as client:
        client.request("POST", upload_path(bad, detail["version"], "0" * 64), content, headers)
        response = client.getresponse()
        assert response.status == 422, response.status
        response.read()
    failed = alice.request(native)
    assert not failed["assets"] and [p["id"] for p in failed["pending_assets"]] == [bad]
    cleared = a.cli("release", "delete-asset", tag, "--pending", bad,
                    "--version", str(failed["version"]), "--yes")
    version = str(cleared["version"])
    receipt = str(uuid.uuid4())
    with connection(alice) as client:
        # Wait for durable admission before dropping a partial HTTP body.
        client.request("POST", upload_path(receipt, version, checksum), content[:65536], headers)
        for _ in range(50):
            pending = alice.request(native)["pending_assets"]
            if any(item["id"] == receipt for item in pending):
                break
            time.sleep(0.2)
        else:
            raise AssertionError("Interrupted transfer did not reserve an asset")
    assert not a.cli("release", "view", tag)["assets"]
    upload = ("release", "upload", tag, name, "--version", version, "--request-id", receipt)
    attached = a.cli(*upload)
    asset = attached["assets"][0]
    assert asset["id"] == receipt and asset["digest"] == "sha256:" + checksum
    assert asset["size"] == len(content)
    assert a.cli(*upload)["version"] == attached["version"]
    link = f"{native}/assets/{receipt}"
    native_asset(bob, link, 404)
    a.cli("release", "edit", tag, "--version", version, "--publish", fail=True)
    assert alice.request(native)["draft"]
    published = a.cli("release", "edit", tag, "--version", str(attached["version"]),
                      "--publish", "--title", "Ready")
    assert published["tag_oid"] == oid and published["body"] == "First build"
    assert published["prerelease"] and not published["draft"]
    b.cli("repo", "clone", repo, "reader")
    b.cwd = b.home / "reader"
    assert b.git("rev-parse", f"refs/tags/{tag}").decode().strip() == oid
    assert b.git("rev-parse", "HEAD").decode().strip() != oid
    assert b.cli("release", "list", "--limit", "1")["items"][0]["title"] == "Ready"
    seen = b.cli("release", "view", tag)
    assert "pending_assets" not in seen
    current = str(seen["version"])
    b.cli("release", "edit", tag, "--version", current, "--notes", "Denied", fail=True)
    assert native_asset(bob, link, 200) == content
    download = ("release", "download", number, name, "--number")
    b.cli(*download, "--sha256", "0" * 64, fail=True)
    assert not (b.cwd / name).exists()
    assert b.cli(*download, "--sha256", checksum)["size"] == len(content)
    assert (b.cwd / name).read_bytes() == content
    (b.cwd / name).write_bytes(b"keep")
    b.cli(*download, fail=True)
    assert (b.cwd / name).read_bytes() == b"keep"
    a.cli("release", "delete-asset", tag, name, "--version", version, "--yes", fail=True)
    assert bob.request(native)["assets"][0]["id"] == receipt
    removed = a.cli("release", "delete-asset", tag, name, "--version", current, "--yes")
    assert not b.cli("release", "view", tag)["assets"]
    native_asset(bob, link, 404)
    a.cli("release", "delete", number, "--number", "--version", str(removed["version"]), "--yes")
    assert not b.cli("release", "list")["items"]
    b.cli("release", "view", tag, fail=True)
    assert b.git("ls-remote", "--tags", "origin", f"refs/tags/{tag}").split()[0].decode() == oid
