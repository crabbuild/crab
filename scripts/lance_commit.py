"""Stage one local LanceDB edit and publish it through a Crab file receipt."""

import base64
import hashlib
import json
import os
import re
import subprocess
import tempfile
import uuid
from pathlib import Path
from urllib.parse import urlsplit

import lancedb
import requests


def _endpoint(repository):
    url = urlsplit(repository)
    if not url.hostname or url.username or url.password or url.query or url.fragment:
        raise ValueError("Expected the Crab repository API URL")
    if url.scheme != "https" and not (
        url.scheme == "http" and url.hostname in {"localhost", "127.0.0.1", "::1"}
    ):
        raise ValueError("Use HTTPS outside loopback")
    return repository.rstrip("/") + "/datasets/lance/commit"


def _lfs(repository, oid):
    # Keep the Git credential on the same origin as the coordinator.
    base, marker, name = repository.rstrip("/").rpartition("/api/repos/")
    if not marker or not re.fullmatch(r"[^/]+/[^/]+", name):
        raise ValueError("Expected a repository API URL with owner and name")
    return f"{base}/git/{name}.git/info/lfs/objects/{oid}"


def _materialize(checkout, commit, table, root, repository, token):
    # Read immutable Git blobs, never unstaged changes, symlinks or checkout filters.
    def git(*args):
        return subprocess.check_output(
            ["git", "-C", checkout, "--no-replace-objects", *args], timeout=60
        )

    path = table["path"]
    version = int(table["table_version"])
    manifests = {f"{version}.manifest", f"{2**64 - 1 - version:020}.manifest"}
    entries = git("ls-tree", "-rlz", commit, "--", ":(literal)" + path + "/")
    if not entries:
        raise ValueError("Selected table is missing from the Git parent")
    remaining = 1 << 30
    for entry in entries.rstrip(b"\0").split(b"\0"):
        header, name = entry.split(b"\t", 1)
        mode, kind, oid, size = header.split()
        relative = name.decode().removeprefix(path + "/")
        if not re.fullmatch(
            r"(?:data|_versions|_transactions|_deletions|_indices/[a-f0-9-]{36})/"
            r"[A-Za-z0-9_-]+\.[A-Za-z0-9]+",
            relative,
        ):
            continue
        if (
            relative.startswith("_versions/")
            and relative.split("/")[1] not in manifests
        ):
            continue
        if mode != b"100644" or kind != b"blob":
            raise ValueError("Expected regular Lance files")
        if int(size) > remaining:
            raise ValueError("Local Lance snapshot exceeds 1 GiB")
        target = root / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        if int(size) > 1024:
            # Only small blobs can be LFS pointers. Stream regular Git data to disk.
            with target.open("xb") as out:
                subprocess.run(
                    [
                        "git",
                        "-C",
                        checkout,
                        "--no-replace-objects",
                        "cat-file",
                        "blob",
                        oid.decode(),
                    ],
                    stdout=out,
                    check=True,
                    timeout=120,
                )
            remaining -= int(size)
            continue
        blob = git("cat-file", "blob", oid.decode())
        pointer = re.fullmatch(
            rb"version https://git-lfs.github.com/spec/v1\noid sha256:([0-9a-f]{64})\nsize ([0-9]+)\n?",
            blob,
        )
        if not pointer:
            remaining -= len(blob)
            target.write_bytes(blob)
            continue
        digest, length = pointer[1].decode(), int(pointer[2])
        remaining -= length
        if remaining < 0:
            raise ValueError("Local Lance snapshot exceeds 1 GiB")
        with (
            requests.get(
                _lfs(repository, digest),
                params={"size": length},
                auth=("crab", token),
                allow_redirects=False,
                stream=True,
                timeout=120,
            ) as response,
            target.open("xb") as out,
        ):
            response.raise_for_status()
            if response.status_code != 200:
                raise ValueError("Expected complete LFS content")
            checksum = hashlib.sha256()
            for block in response.iter_content(1 << 20):
                if out.tell() + len(block) > length:
                    raise ValueError("LFS object exceeds the pointer size")
                checksum.update(block)
                out.write(block)
            if out.tell() != length or checksum.hexdigest() != digest:
                raise ValueError("LFS content differs from the Git pointer")


def stage(
    repository, token, branch, parent, config, split, edit, request, *, checkout="."
):
    """Run edit(table) once against a private copy. Save the retry body outside Git."""
    if not re.fullmatch("[0-9a-f]{40}", parent):
        raise ValueError("Expected a full Git commit ID")
    selector = {"rev": parent, "config": config, "split": split}
    response = requests.get(
        _endpoint(repository),
        params=selector,
        auth=("crab", token),
        timeout=30,
        allow_redirects=False,
    )
    response.raise_for_status()
    if response.status_code != 200:
        raise ValueError("Unexpected transaction preparation response")
    base = response.json()
    table = base["table"]
    version = int(table["table_version"])
    with tempfile.TemporaryDirectory() as scratch:
        root = Path(scratch) / "data.lance"
        _materialize(checkout, parent, table, root, repository, token)
        before = set(root.rglob("*"))
        db = lancedb.connect(scratch)
        local = db.open_table("data")
        if local.version != version:
            raise ValueError("Checkout does not match the selected table version")
        edit(local)
        if local.version != version + 1:
            raise ValueError("Expected exactly one new Lance version")
        files = {}
        remaining = 4 << 20
        staged = 0
        for path in sorted(set(root.rglob("*")) - before):
            name = path.relative_to(root).as_posix()
            if name == "_versions/latest_version_hint.json" or path.is_dir():
                continue
            size = path.stat().st_size
            if path.is_symlink() or not size or len(files) >= 64:
                raise ValueError("Expected at most 64 nonempty regular files")
            if name.startswith("data/") and (size > 900 * 1024 or size > remaining):
                staged += size
                if staged > 1 << 30:
                    raise ValueError("Staged Lance data exceeds 1 GiB")
                with path.open("rb") as fragment:
                    checksum = hashlib.sha256()
                    while block := fragment.read(1 << 20):
                        checksum.update(block)
                    digest = checksum.hexdigest()
                    fragment.seek(0)
                    response = requests.put(
                        _lfs(repository, digest),
                        params={"size": size},
                        auth=("crab", token),
                        data=fragment,
                        allow_redirects=False,
                        timeout=120,
                    )
                response.raise_for_status()
                if not 200 <= response.status_code < 300:
                    raise ValueError("Expected an LFS upload acknowledgement")
                files[name] = {"sha256": digest, "size": size}
            else:
                remaining -= size
                if size > 900 * 1024 or remaining < 0:
                    raise ValueError("Edit exceeds the inline transaction limits")
                files[name] = base64.b64encode(path.read_bytes()).decode("ascii")

    body = {
        "scope": base["scope"],
        "request_id": str(uuid.uuid4()),
        "branch": "refs/heads/" + branch,
        "parent": selector,
        "table_version": str(version),
        "files": files,
    }
    # Save the exact proposal before requesting any change to the Git branch.
    with os.fdopen(
        os.open(request, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w"
    ) as out:
        json.dump(body, out)
        out.flush()
        os.fsync(out.fileno())


def publish(repository, token, request):
    """Submit or reconcile the same saved request. Return the accepted Git commit."""
    body = json.loads(Path(request).read_bytes())
    response = requests.post(
        _endpoint(repository),
        json=body,
        auth=("crab", token),
        timeout=120,
        allow_redirects=False,
    )
    response.raise_for_status()
    if response.status_code != 201:
        raise ValueError("Expected a publication receipt")
    receipt = response.json()
    if (
        receipt["request_id"] != body["request_id"]
        or receipt["repository_id"] != body["scope"]["repository"]
        or receipt["branch"] != body["branch"]
        or not re.fullmatch("[0-9a-f]{40}", receipt["commit"])
    ):
        raise ValueError("Unexpected publication receipt")
    return receipt["commit"]
