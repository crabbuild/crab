"""Stage one local LanceDB edit and publish it through a Crab file receipt."""

import base64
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


def _materialize(checkout, commit, table, root):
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
    remaining = 64 << 20
    for entry in entries.rstrip(b"\0").split(b"\0"):
        header, name = entry.split(b"\t", 1)
        mode, kind, oid, size = header.split()
        relative = name.decode().removeprefix(path + "/")
        if not re.fullmatch(
            r"(data|_versions|_transactions|_deletions)/[A-Za-z0-9_-]+\.[A-Za-z0-9]+",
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
        remaining -= int(size)
        if remaining < 0:
            raise ValueError("Local Lance snapshot exceeds 64 MiB")
        target = root / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(git("cat-file", "blob", oid.decode()))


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
        _materialize(checkout, parent, table, root)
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
        for path in sorted(set(root.rglob("*")) - before):
            name = path.relative_to(root).as_posix()
            if name == "_versions/latest_version_hint.json" or path.is_dir():
                continue
            size = path.stat().st_size
            remaining -= size
            if (
                path.is_symlink()
                or size > 900 * 1024
                or remaining < 0
                or len(files) >= 64
            ):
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
    # Never send before the caller has the exact bytes for crash recovery.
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
