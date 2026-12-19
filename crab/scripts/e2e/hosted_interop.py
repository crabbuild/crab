"""Recover Git, native Xet and every LFS version with and without Crab Server."""

import hashlib
import json
import random
import subprocess
import time


REPO = "team/project"
REBUILT = "team/rebuilt"
REMOTE = f"crab://crab-test/repositories/{REPO}"
BUCKET = "s3://crab-test"
MANAGED = f"{BUCKET}/repositories"
RECOVERED_BUCKET = "crab-recovered"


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
    reject_incomplete(run, server, REPO, b"shards")
    # Keep an earlier snapshot for the mismatched destination check.
    copy_git(run, endpoint, f"{MANAGED}/before")
    unrelated = f"xorbs/aa/{'a' * 64}"
    aws = ("aws", "--endpoint-url", endpoint)
    run(*aws, "s3", "cp", "-", f"{BUCKET}/.crab/{unrelated}", data=b"unrelated")
    direct = (BUCKET, f"repositories/{REPO}", MANAGED, REPO)
    first = copy_content(run, *direct)
    assert first["xet_objects"] == first["xet_created"] >= 2
    assert first["lfs_objects"] == 1 and first["lfs_uploaded"] == 0
    listing = json.loads(run(*aws, "s3api", "list-objects-v2", "--bucket", "crab-test",
                             "--prefix", "repositories/.crab/xorbs/"))
    keys = [obj["Key"] for obj in listing["Contents"]]
    assert f"repositories/.crab/{unrelated}" not in keys
    # Withhold one newly created fixture object, then resume just that copy.
    run(*aws, "s3", "mv", f"{BUCKET}/{keys[0]}", f"{BUCKET}/withheld")
    reject_incomplete(run, server, REPO, b"xorbs")
    resumed = copy_content(run, *direct)
    assert resumed["state_digest"] == first["state_digest"] and resumed["xet_created"] == 1
    # Change writer authority once. Only the server may publish after adoption.
    initial = run("git", "rev-parse", "HEAD", cwd=writer).strip()
    return initial, adopt(run, server, REPO, resumed["state_digest"])


def copy_git(run, endpoint, destination):
    run("aws", "--endpoint-url", endpoint, "s3", "cp", "--recursive", "--exclude", "browse-*",
        f"{MANAGED}/{REPO}/v2/", f"{destination}/v2/")


def copy_content(run, source, prefix, destination, target):
    result = json.loads(run("crab", "storage", "copy-content", "--from-root", source,
                            "--from-prefix", prefix, "--to-root", destination, "--to-prefix", target,
                            "--json"))
    assert result["schema"] == "storage.copy-content"
    return result["data"]


def reject_incomplete(run, server, repo, evidence, expected=None):
    try:
        adopt(run, server, repo, expected)
    except subprocess.CalledProcessError as error:
        if evidence not in error.stderr:
            raise
    else:
        raise AssertionError("Adopted incomplete repository")


def adopt(run, server, repo, expected):
    owner, name = repo.split("/")
    pin = ("--expected-state", expected) if expected is not None else ()
    record = run(*server, "repository", "adopt", *pin, "--owner", owner, "--name", name,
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


def offline(root, run, tips, endpoint, recovered_endpoint):
    # Use only the managed backup for this independent, unscoped restoration.
    bucket = RECOVERED_BUCKET
    run("aws", "--endpoint-url", endpoint, "s3api", "create-bucket", "--bucket", bucket)
    try:
        copy_content(run, MANAGED, REPO, MANAGED, "before")
    except subprocess.CalledProcessError as error:
        if b"snapshots differ" not in error.stdout + error.stderr:
            raise
    else:
        raise AssertionError("Copied into a different snapshot")
    recovered = f"s3://{bucket}"
    copy_git(run, endpoint, f"{recovered}/{REPO}")
    copied = copy_content(run, MANAGED, REPO, recovered, REPO)
    assert copied["lfs_objects"] == copied["lfs_uploaded"] == 3
    assert copied["xet_created"] == copied["xet_objects"] >= 2
    retried = copy_content(run, MANAGED, REPO, recovered, REPO)
    assert retried["state_digest"] == copied["state_digest"]
    assert retried["xet_created"] == retried["lfs_uploaded"] == 0
    home = root / "offline-home"
    home.mkdir()
    direct = ("env", f"HOME={home}", f"AWS_ENDPOINT_URL={recovered_endpoint}",
              f"AWS_ENDPOINT_URL_S3={recovered_endpoint}", "crab")
    fresh = root / "fresh"
    run(*direct, "clone", "--no-lazy", f"crab://{bucket}/{REPO}", "fresh")
    assert (fresh / "weights.xet").read_bytes() == payload("native")
    verify_checkout(run, fresh, tips)
    run(*direct, "lfs", "fetch", "--all", cwd=fresh)
    for version in ("direct", "git", "crab"):
        assert (fresh / ".git" / lfs_key(version)).read_bytes() == payload(version)
    assert (fresh / "crab.toml").read_bytes() == (root / "seed" / "crab.toml").read_bytes()
    run(*direct, "fetch", cwd=fresh)
    run(*direct, "dehydrate", "weights.xet", cwd=fresh)
    run(*direct, "hydrate", "weights.xet", cwd=fresh)
    assert (fresh / "weights.xet").read_bytes() == payload("native")
    # Promote only the isolated copy to a writable standalone remote.
    (fresh / "weights.xet").write_bytes(payload("restored"))
    run(*direct, "add", "weights.xet", cwd=fresh)
    run(*direct[:-1], "git", "commit", "-m", "Standalone update", cwd=fresh)
    run(*direct, "push", "origin", "main", cwd=fresh)
    run(*direct, "clone", "--no-lazy", f"crab://{bucket}/{REPO}", "second")
    assert (root / "second" / "weights.xet").read_bytes() == payload("restored")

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
    copy_git(run, endpoint, f"{MANAGED}/{REBUILT}")
    for version in ("direct", "crab"):
        key = lfs_key(version)
        run("aws", "--endpoint-url", endpoint, "s3", "cp",
            f"{MANAGED}/{REPO}/{key}", f"{MANAGED}/{REBUILT}/{key}")
    reject_incomplete(run, server, REBUILT, lfs_key("git").split("/")[-1].encode())
    restored = copy_content(run, MANAGED, REPO, MANAGED, REBUILT)
    assert restored["xet_created"] == 0 and restored["lfs_uploaded"] == 1
    reject_incomplete(run, server, REBUILT, b"does not match the expected state", "0" * 64)
    assert adopt(run, server, REBUILT, restored["state_digest"]) != original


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
