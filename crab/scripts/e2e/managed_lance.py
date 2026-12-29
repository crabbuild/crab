"""Two immutable, resumable appends against a disposable private branch."""

import hashlib
import shutil
import tempfile
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import lance
import numpy as np
import pyarrow as pa


def seed():
    lance.write_dataset(
        pa.table({"id": [9007199254740992, 9007199254740993]}),
        "managed.lance",
        enable_v2_manifest_paths=False,
    )


def append(source, scratch):
    dest = Path(scratch) / "child.lance"
    shutil.copytree(source, dest)
    ids = np.random.default_rng(7).integers(0, 2**63, 9_000_000, dtype=np.int64)
    table = lance.write_dataset(
        pa.table({"id": ids}), dest, mode="append", max_rows_per_file=len(ids)
    )
    assert table.version == 2

    def names():
        return {p.relative_to(dest).as_posix() for p in dest.glob("*/*")}

    files, parts = delta(
        dest, {p.relative_to(source).as_posix() for p in source.glob("*/*")}
    )
    assert sum(map(len, parts)) >= 64 << 20
    client = lance.dataset(dest, version=2)
    assert client.count_rows() == 2 + len(ids)
    before = names()
    third = lance.write_dataset(pa.table({"id": [42]}), dest, mode="append")
    assert third.version == 3
    return files, parts, client.take([0, 1, 2]).to_pylist(), delta(dest, before)


def delta(dest, previous):
    files, parts = {}, []
    for path in sorted(dest.glob("*/*")):
        name = path.relative_to(dest).as_posix()
        if not path.is_file() or name in previous or name.endswith(".json"):
            continue
        files[name] = []
        with path.open("rb") as stream:
            while block := stream.read(4 << 20):
                files[name].append(
                    {"bytes": len(block), "sha256": hashlib.sha256(block).hexdigest()}
                )
                parts.append(block)
    return files, parts


def verify(browser, endpoint, headers, rev, measure):
    base = endpoint + "lance/managed"
    parent = {"rev": rev, "config": "default", "split": "managed"}
    response = browser.get(endpoint + "lance/commit", params=parent, timeout=35)
    response.raise_for_status()
    root = Path("managed.lance")
    manifest = (root / "_versions/1.manifest").read_bytes()
    plan = {
        "scope": response.json()["scope"],
        "branch": "refs/heads/managed",
        "table": str(uuid.uuid4()),
        "config": "default",
        "split": "managed",
        "parent": rev,
        "version": 1,
        "manifest_sha256": hashlib.sha256(manifest).hexdigest(),
    }

    def post(path, body, status=200):
        result = browser.post(path, headers=headers, json=body, timeout=60)
        assert result.status_code == status, (
            path,
            result.status_code,
            result.text[:160],
        )
        return result.json()

    def reserve(files):
        call = {**plan, "files": files, "request_id": str(uuid.uuid4())}
        entry = post(base, call)
        assert post(base, call)["digest"] == entry["digest"]
        return base + "/" + call["request_id"]

    def read(url, commit):
        return post(url + "/rows", {"commit": commit, "offset": 0, "length": 3})

    def put(url, index, part):
        return browser.put(
            f"{url}/parts/{index}", headers=headers, data=part, timeout=60
        )

    attached = reserve({})
    readers = [{"issuer": "fixture", "subject": "reviewer"}]
    post(attached, {"action": "readers", "readers": readers * 9}, 409)
    for grants in [readers, []]:
        changed = post(attached, {"action": "readers", "readers": grants})
        assert changed["readers"] == grants
        assert browser.get(attached, timeout=35).json()["entry"]["readers"] == grants
    with tempfile.TemporaryDirectory() as scratch:
        files, parts, sample, (extra, new_parts) = append(root, scratch)
    assert read(attached, rev)["rows"] == sample[:2]
    aborted = reserve(files)
    assert put(aborted, 0, parts[0]).ok
    for _ in range(2):
        assert post(aborted, {"action": "abort"})["state"] == "aborted"
    assert put(aborted, 1, parts[1]).status_code == 409

    candidates = [reserve(files), reserve(files)]
    for url in candidates:
        assert put(url, 0, bytes(len(parts[0]))).status_code == 400
        for _ in range(2):
            assert put(url, 0, parts[0]).json()["uploaded"] == 1
        post(url, {"action": "seal"}, 409)
        progress = browser.get(url, timeout=35).json()["entry"]["uploaded"]
        for index, part in enumerate(parts):
            if not progress & (1 << index):
                put(url, index, part).raise_for_status()
        post(url + "/rows", {"commit": rev, "offset": 0, "length": 1}, 404)
        assert post(url, {"action": "seal"})["state"] == "sealed"

    def publish(url):
        result = browser.post(
            url, headers=headers, json={"action": "publish"}, timeout=60
        )
        return result.status_code, url, result.json()

    with ThreadPoolExecutor(2) as pool:
        winner, loser = sorted(pool.map(publish, candidates))
    assert [winner[0], loser[0]] == [200, 409], (winner[0], loser[0])
    _, url, receipt = winner
    assert receipt["state"] == "published"
    assert browser.get(url, timeout=35).json()["entry"] == receipt
    assert publish(url) == winner
    assert post(url, {"action": "recover"}) == receipt
    post(loser[1], {"action": "recover"}, 409)
    assert post(loser[1], {"action": "abort"})["state"] == "aborted"
    post(url, {"action": "abort"}, 409)
    post(url + "/rows", {"commit": rev, "offset": 0, "length": 1}, 404)
    post(
        loser[1] + "/rows", {"commit": receipt["commit"], "offset": 0, "length": 1}, 404
    )
    assert read(url, receipt["commit"]) == {
        "commit": receipt["commit"],
        "total": 9_000_002,
        "rows": sample,
    }
    assert read(attached, rev)["rows"] == sample[:2]
    plan.update(
        parent=receipt["commit"],
        version=2,
        manifest_sha256=files["_versions/2.manifest"][0]["sha256"],
    )
    child = reserve(extra)
    for index, part in enumerate(new_parts):
        put(child, index, part).raise_for_status()
    post(child, {"action": "seal"})
    measure("interrupt-receipt")
    status, _, _ = publish(child)
    assert status >= 500, status
    for _ in range(80):
        second = browser.get(child, timeout=35).json()["entry"]
        if second["state"] == "published":
            break
        time.sleep(0.5)
    assert second["state"] == "published"
    measure("stop-recovery")
    assert (
        second["state"] == "published" and post(child, {"action": "recover"}) == second
    )
    assert post(
        child + "/rows", {"commit": second["commit"], "offset": 9_000_002, "length": 1}
    )["rows"] == [{"id": 42}]
    assert read(child, second["commit"])["rows"] == sample
    assert read(url, receipt["commit"])["total"] == 9_000_002
    post(child, {"action": "readers", "readers": readers})
    return {
        "request": second["plan"]["request_id"],
        "commit": second["commit"],
        "parent": receipt["commit"],
        "child_marker": f".crab/lance/{plan['table']}/{second['plan']['request_id']}.json",
        "extra_parts": len(new_parts),
        "marker": f".crab/lance/{plan['table']}/{receipt['plan']['request_id']}.json",
        "intent": receipt["digest"],
        "parts": len(parts),
        "bytes": sum(map(len, parts)),
    }
