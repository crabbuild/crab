"""Recover Git, native Xet and every LFS version with and without Crab Server."""

import hashlib
import json
import random
import subprocess
import time


REPO = "team/project"
REBUILT = "team/rebuilt"
REMOTE = f"crab://crab-test/repositories/{REPO}"


def payload(seed):
    return random.Random(seed).randbytes(4 * 1024 * 1024)


def lfs_key(version):
    oid = hashlib.sha256(payload(version)).hexdigest()
    return f"lfs/objects/{oid[:2]}/{oid[2:4]}/{oid}"


def seed(root, run, server, endpoint):
    writer = root / "seed"
    run("git", "init", "-b", "main", writer.name)
    run("crab", "configure", REMOTE, "--provider", "s3", "--track", "*.xet", cwd=writer)
    run("crab", "lfs", "install", "--local", "--skip-repo", cwd=writer)
    run("git", "lfs", "track", "*.bin", cwd=writer)
    (writer / "model.bin").write_bytes(payload("direct"))
    (writer / "base").write_bytes(b"direct\n")
    (writer / "weights.xet").write_bytes(payload("native"))
    run("crab", "add", "weights.xet", cwd=writer)
    run("git", "add", "base", "model.bin", "crab.toml", ".gitattributes", cwd=writer)
    run("git", "commit", "-m", "Direct", cwd=writer)
    run("crab", "push", "origin", "main", cwd=writer)
    run("crab", "clone", "--lazy", REMOTE, "reader")
    # The isolated bucket contains only this fixture's immutable data.
    for kind in ("shards", "xorbs"):
        reject_incomplete(run, server, REPO, kind.encode())
        copy(run, endpoint, f".crab/{kind}/", f"repositories/.crab/{kind}/")
    # Change writer authority once. Only the server may publish after adoption.
    return run("git", "rev-parse", "HEAD", cwd=writer).strip(), adopt(run, server, REPO)


def copy(run, endpoint, source, target, bucket="crab-test"):
    run("aws", "--endpoint-url", endpoint, "s3", "cp", "--recursive", "--exclude", "browse-*",
        f"s3://crab-test/{source}", f"s3://{bucket}/{target}")


def reject_incomplete(run, server, repo, evidence):
    try:
        adopt(run, server, repo)
    except subprocess.CalledProcessError as error:
        if evidence not in error.stderr:
            raise
    else:
        raise AssertionError("Adopted incomplete repository")


def adopt(run, server, repo):
    owner, name = repo.split("/")
    record = run(*server, "repository", "adopt", "--owner", owner, "--name", name,
                 "--prefix", repo, "--members-file", "-",
                 data=b'members = [{ subject = "alice-id", name = "Alice", access = "admin" }]')
    return json.loads(record)["id"]


def exercise_interop(home, run, cli, browser, restore):
    # This client has only its HTTPS login, with no access to the bucket.
    cli("auth", "setup-git")
    run("git", "lfs", "install")
    cli("repo", "clone", REPO, "writer")
    writer = home / "writer"

    def git(*args):
        return run("git", *args, cwd=writer).strip()

    tips = [git("rev-parse", "HEAD")]
    assert (writer / "model.bin").read_bytes() == payload("direct")
    for client in ("git", "crab"):
        (writer / "model.bin").write_bytes(payload(client))
        (writer / client).write_text(f"{client}\n")
        git("add", client, "model.bin")
        git("commit", "-m", client)
        run(client, "push", "origin", "main", cwd=writer)
        tips.append(git("rev-parse", "HEAD"))
    receipt, = (writer / ".git/crab/xet").glob("*/last.json")
    transfer = json.loads(receipt.read_text())
    assert transfer["oid"] == hashlib.sha256(payload("crab")).hexdigest()
    assert transfer["uploaded"] == len(payload("crab"))
    restore(tips)
    for repo in (REPO, REBUILT):
        name = repo.split("/")[1]
        cli("repo", "clone", repo, name)
        verify_checkout(run, home / name, tips)
        verify_projection(browser, repo, tips)
        read = ("crab", "repo", "read-file", "-R", repo)
        tip = tips[-1].decode()
        pointer = run(*read, "weights.xet", "--ref", tip)
        assert pointer == run("git", "show", "HEAD:weights.xet", cwd=writer)
        assert run(*read, "weights.xet", "--ref", tip, "--content", "xet") == payload("native")
        for version, oid in zip(("direct", "git", "crab"), tips, strict=True):
            assert run(*read, "--path-hex", b"model.bin".hex(), "--ref", oid.decode(),
                       "--content", "lfs") == payload(version)
        assert not run(*read, "model.bin", "--ref", tip, "--content", "xet", fail=True)
        assert not run(*read, "weights.xet", "--ref", "main", "--content", "xet", fail=True)


def offline(root, run, tips, endpoint):
    # Use only the managed backup for this independent, unscoped restoration.
    bucket = "crab-recovered"
    run("aws", "--endpoint-url", endpoint, "s3api", "create-bucket", "--bucket", bucket)
    for kind in ("shards", "xorbs"):
        copy(run, endpoint, f"repositories/.crab/{kind}/", f".crab/{kind}/", bucket)
    for prefix in ("v2", "lfs/objects"):
        copy(run, endpoint, f"repositories/{REPO}/{prefix}/", f"{REPO}/{prefix}/", bucket)
    home = root / "offline-home"
    home.mkdir()
    direct = ("env", f"HOME={home}", "crab")
    fresh = root / "fresh"
    run(*direct, "clone", "--no-lazy", f"crab://{bucket}/{REPO}", "fresh")
    assert (fresh / "weights.xet").read_bytes() == payload("native")
    verify_checkout(run, fresh, tips)
    run(*direct, "lfs", "fetch", "--all", cwd=fresh)
    for version in ("direct", "git", "crab"):
        assert (fresh / ".git" / lfs_key(version)).read_bytes() == payload(version)

    reader = root / "reader"
    run("git", "fetch", "origin", cwd=reader)
    assert run("git", "rev-parse", "HEAD", cwd=reader).strip() == tips[0]
    assert run("git", "rev-parse", "origin/main", cwd=reader).strip() == tips[-1]
    run("crab", "pull", cwd=reader)
    run("crab", "fetch", cwd=reader)
    run("crab", "hydrate", "weights.xet", cwd=reader)
    assert (reader / "weights.xet").read_bytes() == payload("native")
    run("crab", "lfs", "pull", cwd=reader)
    verify_checkout(run, reader, tips)


def verify_checkout(run, checkout, tips):
    assert run("git", "rev-list", "--reverse", "HEAD", cwd=checkout).splitlines() == tips
    assert (checkout / "base").read_bytes() == b"direct\n"
    for name in ("git", "crab"):
        assert (checkout / name).read_text() == f"{name}\n"
    assert (checkout / "model.bin").read_bytes() == payload("crab")
    run("git", "fsck", "--strict", cwd=checkout)


def rebuild(run, server, endpoint, original):
    source = f"repositories/{REPO}"
    target = f"repositories/{REBUILT}"
    copy(run, endpoint, f"{source}/v2/", f"{target}/v2/")
    for version in ("direct", "crab", "git"):
        key = lfs_key(version)
        run("aws", "--endpoint-url", endpoint, "s3", "cp",
            f"s3://crab-test/{source}/{key}", f"s3://crab-test/{target}/{key}")
        if version == "crab":
            reject_incomplete(run, server, REBUILT, lfs_key("git").split("/")[-1].encode())
    assert adopt(run, server, REBUILT) != original


def verify_projection(browser, repo, tips):
    deadline = time.monotonic() + 90
    while True:
        page = browser.request(f"/api/repos/{repo}/tree-attribution?rev=main&limit=99")
        if page["state"] == "ready":
            break
        assert page["state"] == "indexing" and time.monotonic() < deadline
        time.sleep(2)
    base, git, crab = (oid.decode() for oid in tips)
    expected = {"base": base, "crab.toml": base, "git": git, "crab": crab}
    expected.update({".gitattributes": base, "weights.xet": base, "model.bin": crab})
    actual = {row["path"]: row["last_commit"]["oid"] for row in page["items"]}
    assert actual == expected, (actual, expected)
