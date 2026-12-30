"""Private Crab integration. Started by the ignored private_lance_qualification test."""

import base64
import contextlib
import hashlib
import json
import os
import random
import resource
import runpy
import subprocess
import sys
import tempfile
import time
import uuid
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Barrier
from unittest.mock import patch

import aiohttp
import fsspec
import lance_namespace as namespace
import managed_lance
import pyarrow as pa
import pyarrow.parquet as pq
import requests
from lance_ranges import pinned_reader
from playwright.sync_api import sync_playwright
from qualify_dataset_lance import IMPORT, INVENTORY

FIXTURE = Path.cwd()
REFERENCE = Path("reference.lance")
SCALE = Path("scale/table.lance")
COLUMNS = ["id", "group_id", "twice"]


def measure(command="measure"):
    print(command, file=CHANNEL, flush=True)
    return json.loads(input())


def copy_example(origin, cookie):
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch()
        context = browser.new_context()
        name, value = cookie.split("=", 1)
        context.add_cookies(
            [{"name": name, "value": value, "url": origin, "httpOnly": True}]
        )
        page = context.new_page()
        page.add_init_script("""Object.defineProperty(navigator, 'clipboard', {
            value: {async writeText(value) { window.example = value }}
        })""")
        page.goto(origin + "/team/private/datasets/survey")
        page.get_by_role("button", name="Use with…").press("Enter")
        page.get_by_role("menuitem", name="LanceDB", exact=True).press("Enter")
        dialog = page.get_by_role("dialog", name="Use with LanceDB")
        dialog.get_by_role("button", name="Copy Python").press("Enter")
        dialog.get_by_text("Copied", exact=True).wait_for()
        example = page.evaluate("window.example")
        browser.close()
        return example


def git(*args, token=None):
    env = dict(
        os.environ,
        GIT_CONFIG_GLOBAL=os.devnull,
        GIT_CONFIG_NOSYSTEM="1",
        GIT_TERMINAL_PROMPT="0",
        GIT_AUTHOR_NAME="Fixture",
        GIT_AUTHOR_EMAIL="fixture@example.invalid",
        GIT_COMMITTER_NAME="Fixture",
        GIT_COMMITTER_EMAIL="fixture@example.invalid",
    )
    if token:
        value = base64.b64encode(f"crab:{token}".encode()).decode()
        env.update(
            GIT_CONFIG_COUNT="1",
            GIT_CONFIG_KEY_0="http.extraHeader",
            GIT_CONFIG_VALUE_0="Authorization: Basic " + value,
        )
    # Git receive may verify every newly introduced LFS object before publication.
    timeout = 30 * 60 if args[0] == "push" else 180
    return subprocess.check_output(
        ["git", *args], env=env, timeout=timeout, text=True
    ).strip()


def push(origin, token):
    git("add", ".")
    git("commit", "-qm", "Publish dataset fixture")
    git("push", "-q", origin + "/git/team/private.git", "survey", token=token)
    return git("rev-parse", "HEAD")


def manifest(split, version=1):
    body = {
        "version": version,
        "configurations": [{"name": "default", "splits": [split]}],
    }
    Path("crab-datasets.json").write_text(json.dumps(body))


def shard(path, row):
    pq.write_table(
        pa.table(
            {
                "id": [row],
                "vector": pa.array([[row, 1]], type=pa.list_(pa.float32(), 2)),
            }
        ),
        path,
    )


def browser_import(origin, api, cookie, writer, token, repo_id):
    import lancedb

    paths = [f"part-{i:02}.parquet" for i in range(33)]
    for i, path in enumerate(paths):
        shard(path, i)
    manifest({"name": "train", "files": paths})
    revision = push(origin, writer)
    example = copy_example(origin, cookie)
    assert revision in example and token not in example and "getpass(" in example
    assert Path(IMPORT).read_text().strip() in example
    script = FIXTURE / "example.py"
    script.write_text(example)
    pages = []
    original = requests.Session.get

    def advance(session, url, **kwargs):
        response = original(session, url, **kwargs)
        if url == api + "/datasets/source":
            page = response.json()
            assert page["commit"] == revision
            pages.append(page)
            if len(pages) == 1:
                assert page["next"]
                shard(paths[-1], 99)
                new = push(origin, writer)
                assert new != revision
                assert (
                    original(
                        session, url, params={"rev": "survey", "split": "train"}
                    ).json()["commit"]
                    == new
                )
        return response

    with (
        patch("getpass.getpass", return_value=token),
        patch.object(requests.Session, "get", advance),
        patch.dict(os.environ, PIP_NO_INDEX="1", PIP_QUIET="1"),
    ):
        result = runpy.run_path(str(script))
    assert len(pages) == 2
    destination = result["destination"]
    reopened = lancedb.connect(destination).open_table("data")
    assert reopened.to_arrow()["id"].to_pylist() == list(range(33))
    assert result["similar"]("vector", [32, 1])["id"][0].as_py() == 32
    assert json.loads((destination / "source.json").read_text()) == {
        "repository": {"owner": "team", "name": "private", "id": repo_id},
        "rev": revision,
        "config": "default",
        "split": "train",
    }
    return revision, pages[1]["files"][0]


def inventory(root):
    return {
        "table/" + str(p.relative_to(FIXTURE / root)): p.stat().st_size
        for p in (FIXTURE / root).rglob("*")
        if p.is_file()
        and not p.is_symlink()
        and p.suffix in {".lance", ".arrow", ".manifest"}
    }


def seed(paths):
    objects = FIXTURE / "objects"
    objects.mkdir(exist_ok=True)
    for source in paths:
        with source.open("rb") as f:
            oid = hashlib.file_digest(f, "sha256").hexdigest()
        target = objects / oid
        if not target.exists():
            os.link(source, target)
        assert target.samefile(source)
        pointer = source.relative_to(FIXTURE)
        pointer.parent.mkdir(parents=True, exist_ok=True)
        pointer.write_text(
            f"version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {source.stat().st_size}\n"
        )


def native_manifest():
    import lance
    import lancedb
    from lancedb.index import BTree

    data = pq.read_table(FIXTURE / "v1.parquet")
    # Keep two fragments so a single live page spans a deletion and a file boundary.
    lance.write_dataset(data.slice(0, 3), "git.lance", enable_v2_manifest_paths=False)
    table = lance.write_dataset(data.slice(3), "git.lance", mode="append")
    table.delete("id = 5")
    table.add_columns({"twice": "id * 2"})
    assert table.to_table().equals(pq.read_table(FIXTURE / "v3.parquet"))
    lance.write_dataset(data, "stable.lance", enable_stable_row_ids=True)
    labels = lancedb.connect(Path.cwd()).create_table(
        "labels", data=[{"id": 1, "description": "original"}]
    )
    labels.create_index("id", config=BTree())
    managed_lance.seed()
    splits = [
        {
            "name": name,
            "format": "lance",
            "path": str(path),
            "table_version": str(version),
        }
        for name, path, version in [
            ("train", REFERENCE, 3),
            ("original", REFERENCE, 1),
            ("git", "git.lance", table.version),
            ("unsupported", "stable.lance", 1),
            ("labels", "labels.lance", labels.version),
            ("managed", "managed.lance", 1),
        ]
    ]
    splits.append(
        {"name": "parquet", "files": [f"part-{i:02}.parquet" for i in range(3)]}
    )
    body = {"version": 3, "configurations": [{"name": "default", "splits": splits}]}
    Path("crab-datasets.json").write_text(json.dumps(body))
    git(
        "add",
        "crab-datasets.json",
        "git.lance",
        "stable.lance",
        "labels.lance",
        "managed.lance",
    )


def verify_search(browser, endpoint, selector, headers, writer, reader, repo_id):
    params = dict(selector)
    spec = {
        "field": "vector",
        "model": "survey",
        "revision": "r1",
        "dimension": 2,
        "metric": "l2",
        "columns": ["id"],
    }
    headers = {**headers, "x-crab-repository-id": repo_id}

    def post(path, body, status):
        response = browser.post(endpoint + path, headers=headers, json=body, timeout=35)
        assert response.status_code == status, (
            path,
            response.status_code,
            response.text[:240],
        )
        return response.json()

    def prepare(search=spec, cancel=False):
        body = {
            **params,
            "operation": "prepare_search",
            "search": search,
            "request_id": str(uuid.uuid7()),
        }
        job = post("jobs", body, 202)
        assert post("jobs", body, 202)["id"] == job["id"]
        path = "jobs/" + job["id"]
        if cancel:
            assert (
                post(path + "/cancel", {"request_id": str(uuid.uuid7())}, 200)["state"]
                == "cancelled"
            )
            return
        measure("cold")
        usage = measure("prepare")
        result = browser.get(endpoint + path).json()
        assert result["state"] == "ready", result
        binding = browser.get(endpoint + "search-index", params=params).json()
        assert binding["spec"] == job["id"] and binding["search"] == search
        return job["id"], usage

    identifier, counts = prepare()
    query = {**params, "spec": identifier, "query": {"row_idx": 2}, "k": 2}
    measure("cold")
    matches = post("retrieve", query, 200)["rows"]
    retrieval = measure()
    assert retrieval["payload_get"] == retrieval["payload_range"] == 0
    assert "dataset_put" not in retrieval["operations"]
    assert matches == [
        {"row_idx": 1, "distance": 1.0, "row": {"id": 2}},
        {"row_idx": 3, "distance": 9.0, "row": {"id": 4}},
    ], matches
    vector = {"vector": [3.0, 1.0], "model": "survey", "revision": "r1"}
    results = post("retrieve", {**query, "query": vector}, 200)["rows"]
    assert [hit["row_idx"] for hit in results] == [1, 3]
    full = post("retrieve", {**query, "query": vector, "nprobes": 16}, 200)
    assert full["mode"] == "ivf_flat" and full["rows"] == results
    measure("cold")
    approximate = post("retrieve", {**query, "query": vector, "nprobes": 1}, 200)
    assert approximate["indexed_rows"] == 5 and approximate["lists_read"] == 1
    assert approximate["candidates"] < 5
    assert measure()["operations"]["dataset_range"] == 1
    post("retrieve", {**query, "nprobes": 0}, 400)
    # This namespace client receives only a repository token, never S3 credentials.
    uri = endpoint + f"lance/{repo_id}/{params['rev']}"
    auth = base64.b64encode(f"crab:{reader}".encode()).decode()
    client = namespace.connect(
        "rest",
        {
            "uri": uri,
            "header.Authorization": "Basic " + auth,
            "header.x-crab-search-spec": identifier,
        },
    )
    for options in [{"bypass_vector_index": True}, {"nprobes": 16}]:
        remote = namespace.QueryTableRequest.from_dict(
            {
                "id": [params["config"], params["split"]],
                "k": 2,
                "version": 3,
                "vector": {"single_vector": vector["vector"]},
                "vector_column": "vector",
                "distance_type": "l2",
                "columns": {"column_names": ["id"]},
                "filter": "id >= 2",
                **options,
            }
        )
        data = pa.ipc.open_file(pa.BufferReader(client.query_table(remote))).read_all()
        assert data.to_pylist() == [
            {"id": hit["row"]["id"], "_distance": hit["distance"]} for hit in results
        ]
    page = namespace.QueryTableRequest.from_dict(
        {
            "id": [params["config"], params["split"]],
            "vector": {"single_vector": vector["vector"]},
            "k": 1,
            "offset": 1,
            "version": 3,
            "columns": {"column_names": ["id"]},
            "nprobes": 16,
        }
    )
    second = pa.ipc.open_file(pa.BufferReader(client.query_table(page))).read_all()
    assert second.to_pylist() == [
        {"id": results[1]["row"]["id"], "_distance": results[1]["distance"]}
    ]
    filtered = post(
        "retrieve",
        {**query, "conditions": [{"column": "id", "op": "gt", "value": 4}]},
        200,
    )
    assert [hit["row_idx"] for hit in filtered["rows"]] == [4, 0]
    for invalid in [{"model": "other"}, {"revision": "r2"}, {"vector": [1.0]}]:
        post("retrieve", {**query, "query": {**vector, **invalid}}, 400)
    post("retrieve", {**query, "split": "original"}, 409)
    prepare({**spec, "revision": "r2"}, cancel=True)
    assert post("retrieve", query, 200)["rows"] == matches
    params["split"] = "parquet"
    initial, original = prepare()
    measure("cold")
    selected = post(
        "retrieve",
        {**params, "spec": initial, "query": vector, "k": 1, "nprobes": 1},
        200,
    )
    assert selected["lists_read"] == 1 and selected["indexed_rows"] == 3
    cold = measure()["operations"]
    assert cold["dataset_range"] == 1 and cold["dataset_get"] == 1
    measure("memory-cold")
    warm = post(
        "retrieve",
        {**params, "spec": initial, "query": vector, "k": 1, "nprobes": 1},
        200,
    )
    assert warm["rows"] == selected["rows"]
    cached = measure()["operations"]
    assert cached.get("dataset_range", 0) == 0, cached
    measure("cold")
    full = post(
        "retrieve",
        {**params, "spec": initial, "query": vector, "k": 1, "nprobes": 16},
        200,
    )
    assert full["rows"] == selected["rows"]
    exhaustive = measure()["operations"]
    assert exhaustive["dataset_get"] == 4 and exhaustive.get("dataset_range", 0) == 0
    Path("README.md").write_text("Documentation change\n")
    params["rev"] = push(headers["Origin"], writer)
    updated, reuse = prepare()
    assert initial != updated and reuse["payload_get"] == reuse["payload_range"] == 0
    path = Path("crab-datasets.json")
    doc = json.loads(path.read_text())
    files = doc["configurations"][0]["splits"][-1]["files"]
    files.reverse()
    shard(files[1], 8)
    path.write_text(json.dumps(doc))
    params["rev"] = push(headers["Origin"], writer)
    edited, edit = prepare()
    rebuilt, rebuild = prepare({**spec, "revision": "r3"})
    # Two writes per changed partition and one root per published job.
    builds = (original, reuse, edit, rebuild)
    assert [cost["operations"]["dataset_put"] for cost in builds] == [7, 1, 3, 7]

    def nearest(binding):
        return post(
            "retrieve",
            {**params, "spec": binding, "query": {"row_idx": 2}, "k": 2},
            200,
        )["rows"]

    assert (
        nearest(edited)
        == nearest(rebuilt)
        == [
            {"row_idx": 0, "distance": 4.0, "row": {"id": 2}},
            {"row_idx": 1, "distance": 64.0, "row": {"id": 8}},
        ]
    )
    # Removing the middle shard shifts the last live ordinal without rewriting it.
    del files[1]
    path.write_text(json.dumps(doc))
    params["rev"] = push(headers["Origin"], writer)
    reduced, deleted = prepare()
    assert deleted["operations"]["dataset_put"] == 1
    current = {**params, "spec": reduced, "query": {"row_idx": 0}, "k": 2}
    assert post("retrieve", current, 200)["rows"] == [
        {"row_idx": 1, "distance": 4.0, "row": {"id": 0}},
    ]
    post("retrieve", {**current, "spec": edited}, 409)
    vector = {**vector, "vector": [0.0, 1.0]}
    for metric, expected in (("dot", [-1.0, -1.0]), ("cosine", [0.0, 1 - 1 / 5**0.5])):
        binding, _ = prepare({**spec, "metric": metric})
        search = {**current, "spec": binding, "query": vector}
        hits = post("retrieve", search, 200)["rows"]
        assert [hit["row_idx"] for hit in hits] == (
            [0, 1] if metric == "dot" else [1, 0]
        )
        assert [hit["distance"] for hit in hits] == expected
    post("retrieve", {**search, "query": {**vector, "vector": [0.0, 0.0]}}, 400)

    # Expanding the directory must leave a one-probe lookup at one root,
    # one routing page and one vector range, with original split ordinals.
    for count in (6, 12):
        for row in range(len(files), count):
            name = f"extra-{row}.parquet"
            shard(name, row + 100)
            files.append(name)
        path.write_text(json.dumps(doc))
        params["rev"] = push(headers["Origin"], writer)
        binding, _ = prepare()
        route = {
            **params,
            "spec": binding,
            "query": {**vector, "vector": [count + 99, 1]},
            "k": 1,
        }
        measure("cold")
        hit = post("retrieve", {**route, "nprobes": 1}, 200)
        cost = measure()["operations"]
        assert cost["dataset_range"] == 1 and cost["dataset_get"] == 2, cost
        assert hit["rows"] == post("retrieve", route, 200)["rows"]
        assert hit["rows"][0]["row_idx"] == count - 1
    del files[2:]

    # BM25 must use corpus-wide statistics while applying filters before top-k.
    pq.write_table(
        pa.table(
            {
                "id": [1, 2, 3, 4],
                "label": ["red crab", "red crab", "blue crab", "blue shell"],
                "vector": pa.array(
                    [[0, 1], [1, 1], [2, 1], [3, 1]], type=pa.list_(pa.float32(), 2)
                ),
            }
        ),
        "terms.parquet",
    )
    splits = doc["configurations"][0]["splits"]
    splits.append({"name": "terms", "files": ["terms.parquet"]})
    path.write_text(json.dumps(doc))
    params["rev"] = push(headers["Origin"], writer)
    params["split"] = "terms"
    binding, _ = prepare({**spec, "columns": ["id", "label"]})
    text = {"column": "label", "query": "red"}
    req = {**params, "spec": binding, "k": 4, "columns": ["id"], "query": text}
    lexical = post("retrieve", req, 200)
    assert lexical["mode"] == "bm25" and [h["row_idx"] for h in lexical["rows"]] == [
        0,
        1,
    ]
    empty = post("retrieve", {**req, "query": {**text, "query": "absent"}}, 200)
    assert empty["rows"] == [] and empty["lists_read"] == 0
    filtered = post(
        "retrieve",
        {**req, "conditions": [{"column": "id", "op": "ge", "value": 2}]},
        200,
    )
    assert [h["row"] for h in filtered["rows"]] == [{"id": 2}]
    combined = {
        **req,
        "query": vector,
        "text": {"column": "label", "query": "blue shell", "reranker": "phrase-v1"},
    }
    fused = post("retrieve", combined, 200)
    assert fused["mode"] == "rrf-60-v1" and fused["rows"][0]["row"] == {"id": 4}
    post("retrieve", {**combined, "text": {**text, "reranker": "unreviewed"}}, 400)
    post("retrieve", {**req, "query": {**text, "column": "id"}}, 400)
    splits.pop()

    # v1 includes the distractor at [5, 1]. Reinstating v3 restores the
    # judged nearest document even though the candidate commit has changed.
    params["split"] = "train"
    examples = Path(__file__).resolve().parents[3] / "crates/crab-server/examples/ci"
    comparisons = []
    for version, expected in [("1", 2), ("3", 0)]:
        doc["configurations"][0]["splits"][0]["table_version"] = version
        path.write_text(json.dumps(doc))
        params["rev"] = push(headers["Origin"], writer)
        binding, _ = prepare()
        measure("cold")
        result = subprocess.run(
            [
                sys.executable,
                examples / "retrieval_checks.py",
                "--server",
                headers["Origin"],
                "--repository",
                "team/private",
                "--base",
                selector["rev"],
                "--base-spec",
                identifier,
                "--candidate",
                params["rev"],
                "--candidate-spec",
                binding,
                examples / "retrieval_policy.json",
            ],
            env={**os.environ, "CRAB_READ_TOKEN": reader},
            capture_output=True,
            text=True,
            check=False,
            timeout=80,
        )
        assert result.returncode == expected, result.stderr
        report = json.loads(result.stdout)
        assert report["overall"]["base"] == 1
        assert report["overall"]["candidate"] == (1 if expected == 0 else 0)
        usage = measure()
        assert usage["payload_get"] == usage["payload_range"] == 0
        assert "dataset_put" not in usage["operations"]
        comparisons.append({"report": report, "usage": usage})
    assert post("retrieve", query, 200)["rows"] == matches
    print("Verified exact search and partition reuse", file=sys.stderr)
    return query, {
        "comparisons": comparisons,
        "native": counts,
        "retrieve": retrieval,
        "parquet": original,
        "docs": reuse,
        "edited": edit,
        "deleted": deleted,
        "rebuild": rebuild,
    }


def publish_large_row(page, browser, api, origin, writer, parent):
    raw = base64.b64encode(random.Random(138).randbytes(1_100_000)).decode()
    label = " ".join(raw[i : i + 60] for i in range(0, len(raw), 60))
    page.goto(origin + "/team/private/datasets/survey?config=default&split=labels")
    page.get_by_role("button", name="Edit rows", exact=True).click()
    dialog = page.get_by_role("dialog")

    def click(title):
        dialog.get_by_role("button", name=title, exact=True).click()

    click("Append row")
    dialog.get_by_label("id", exact=True).fill("2")
    dialog.get_by_label("description", exact=True).fill(label)
    click("Add to draft")
    measure()
    with page.expect_response(
        lambda r: r.url.rstrip("?") == api + "/datasets/lance/preview"
    ) as preview:
        click("Preview changes")
    usage = {"preview": measure()}
    assert preview.value.status == 200, preview.value.status
    assert json.loads(preview.value.json()["diff"][0]["after"])["description"] == label
    dialog.get_by_text("in Git LFS", exact=False).first.wait_for()
    assert (
        browser.get(api + "/commits", params={"rev": "survey", "limit": 1}).json()[
            "items"
        ][0]["oid"]
        == parent
    )
    measure()
    with (
        page.expect_response(
            lambda r: r.url.rstrip("?") == api + "/datasets/lance/commit"
        ) as submitted,
        page.expect_response(
            lambda r: r.url.startswith(api + "/uploads/lfs?")
        ) as uploaded,
    ):
        click("Publish one commit")
    assert uploaded.value.ok, uploaded.value.status
    assert submitted.value.status == 201, submitted.value.status
    usage["publish"] = measure()
    files = submitted.value.request.post_data_json["files"]
    (ref,) = [v for v in files.values() if isinstance(v, dict)]
    assert ref["size"] > 900 * 1024
    usage["staged_bytes"] = ref["size"]
    # Allow one full integrity read plus bounded ranges. Metadata activity
    # from background workers is counted separately from the LFS payload.
    assert usage["preview"]["put"] == 0
    publish = usage["publish"]
    assert publish["payload_get"] <= 1
    assert 0 < publish["payload_range"] <= 8
    assert publish["payload_head"] <= 4
    assert publish["payload_bytes"] <= ref["size"] + (128 << 10)
    commit = submitted.value.json()["commit"]
    link = page.get_by_role("link", name="Open published rows")
    assert commit in link.get_attribute("href")
    git("fetch", "-q", origin + "/git/team/private.git", "survey", token=writer)
    assert git("rev-list", "--parents", "-n1", "FETCH_HEAD").split() == [commit, parent]
    rows = browser.get(
        api + "/datasets/rows",
        params={
            "rev": commit,
            "config": "default",
            "split": "labels",
            "offset": 1,
            "length": 1,
        },
    )
    assert rows.status_code == 200, rows.status_code
    assert rows.json()["rows"][0]["row"]["description"] == label
    return usage


def verify_native(browser, api, rev, writer, reader, headers, cookie, repo_id, managed):
    origin = headers["Origin"]
    endpoint = api + "/datasets/"
    selector = {"rev": rev, "config": "default", "split": "train"}

    def read(action, status=200, **options):
        response = browser.get(
            endpoint + action, params={**selector, **options}, timeout=35
        )
        assert response.status_code == status, (
            action,
            response.status_code,
            response.text[:180],
        )
        if status == 200:
            assert "no-store" in response.headers["Cache-Control"]
            return response.json()

    assert read("index", split="original")["rows"] == 6
    assert (
        read("rows", split="original", offset=2, length=1)["rows"][0]["row"]["id"] == 5
    )
    read("index", 422, split="unsupported")
    read("source", 422)
    costs = {}
    for split in ("train", "git"):
        index = read("index", split=split)
        assert index["rows"] == 5
        assert [col["name"] for col in index["columns"]] == [
            "id",
            "label",
            "vector",
            "twice",
        ]
        measure("cold")
        for offset, ids in [(0, [8, 2]), (1, [2, 1]), (4, [7])]:
            page = read("rows", split=split, offset=offset, length=2, columns="1,4")
            assert page["rows"] == [
                {"row_idx": offset + i, "row": {"id": n, "twice": n * 2}}
                for i, n in enumerate(ids)
            ]
        costs[split] = measure()
        assert costs[split]["payload_get"] == 0
        assert bool(costs[split]["payload_range"]) == (split == "train")
        matches = read(
            "filter", split=split, column="id", op="gt", value=4, columns="4"
        )
        assert [row["row"] for row in matches["rows"]] == [{"twice": 16}, {"twice": 14}]
        assert read("profile", split=split)["rows"] == 5
        assert read("sql", split=split, query="SELECT count(*) AS rows FROM data")[
            "rows"
        ] == [{"rows": "5"}]
        assert read(
            "sql",
            split=split,
            query="SELECT id,twice FROM data WHERE id > 4 ORDER BY id LIMIT 10",
        )["rows"] == [{"id": "7", "twice": "14"}, {"id": "8", "twice": "16"}]
    read("sql", 422, query="DROP TABLE data")
    # Exercise an LFS-backed parent with an existing deletion and a column
    # added in a separate file. Preview must leave publication to the writer.
    measure("cold")
    preview = browser.post(
        endpoint + "lance/preview",
        headers={**headers, "x-crab-repository-id": repo_id},
        json={
            "parent": selector,
            "branch": "refs/heads/survey",
            "table_version": "3",
            "changes": [
                {"op": "update", "row_idx": 2, "values": '{"label":"revised"}'},
                {"op": "delete", "row_idx": 0},
            ],
        },
        timeout=35,
    )
    preview.raise_for_status()
    costs["preview"] = usage = measure()
    assert usage["payload_get"] == 0
    assert 0 < usage["payload_range"] <= 8
    assert usage["payload_bytes"] <= 256 << 10
    edit, deletion = preview.json()["diff"]
    before = json.loads(edit["before"])
    assert before["id"] == 1
    assert json.loads(edit["after"]) == {**before, "label": "revised"}
    assert json.loads(deletion["before"])["id"] == 8
    query, costs["search"] = verify_search(
        browser, endpoint, selector, headers, writer, reader, repo_id
    )
    for path in Path("git.lance/data").glob("*.lance"):
        path.unlink()
    broken = push(origin, writer)
    read("rows", 422, rev=broken, split="git")
    assert read("rows", split="git")["rows"][2]["row"]["id"] == 1
    with sync_playwright() as playwright:
        client = playwright.chromium.launch()
        context = client.new_context()
        name, value = cookie.split("=", 1)
        context.add_cookies(
            [{"name": name, "value": value, "url": origin, "httpOnly": True}]
        )
        page = context.new_page()
        url = origin + f"/team/private/datasets/{rev}?config=default&split=train"
        page.goto(url + "&row=3")
        page.get_by_label("Row 3", exact=True).wait_for()
        page.get_by_text("Lance v3", exact=True).first.wait_for()
        assert not page.get_by_role("button", name="Use with…").count()
        page.get_by_text("Find similar", exact=True).press("Enter")
        page.get_by_role("button", name="Find nearest rows").press("Enter")
        page.get_by_role("link", name="Row 2 ·", exact=False).first.press("Enter")
        page.get_by_label("Row 2", exact=True).wait_for()
        # Build from the inspector on the second split, which has no index.
        page.goto(url.replace("split=train", "split=git") + "&row=3")
        page.get_by_text("Find similar", exact=True).press("Enter")
        page.get_by_text("Prepare vector search", exact=True).press("Enter")
        page.get_by_label("Vector column", exact=True).fill("vector")
        page.get_by_label("Dimensions", exact=True).fill("2")
        page.get_by_label("Embedding model").fill("survey")
        page.get_by_label("Model revision").fill("r1")
        page.get_by_label("Display columns, comma-separated").fill("id")
        with page.expect_response(
            lambda response: response.url.rstrip("?") == endpoint + "jobs"
        ) as submitted:
            page.get_by_role("button", name="Prepare search index").press("Enter")
        assert submitted.value.status == 202
        measure("prepare")
        page.get_by_role("button", name="Find nearest rows").press("Enter")
        page.get_by_role("link", name="Row 2 ·").first.wait_for()
        page.goto(url + "&panel=sql")
        page.get_by_label("Server SQL", exact=True).first.wait_for()
        assert not page.get_by_text("Browser SQL", exact=True).count()
        costs["large_edit"] = publish_large_row(
            page, browser, api, origin, writer, broken
        )
        client.close()
    read("rows")
    measure("relocate " + managed["request"])
    child = endpoint + "lance/managed/" + managed["request"]
    receipt = browser.get(child, timeout=35).json()["entry"]
    assert (
        receipt["scope"]["placement_generation"]
        == receipt["plan"]["scope"]["placement_generation"] + 1
    )
    assert receipt["readers"] == [] and receipt["commit"] == managed["commit"]
    restored = browser.post(
        child + "/rows",
        headers={**headers, "x-crab-repository-id": repo_id},
        json={"commit": managed["commit"], "offset": 9_000_002, "length": 1},
        timeout=35,
    )
    restored.raise_for_status()
    assert restored.json()["rows"] == [{"id": 42}]
    assert browser.delete(origin + "/api/git-token", headers=headers).status_code == 204
    measure("audit")
    denied = requests.post(
        endpoint + "retrieve", auth=("crab", reader), json=query, timeout=35
    )
    assert denied.status_code == 401
    browser.post(origin + "/auth/logout", headers=headers, json={}).raise_for_status()
    read("rows", 401)
    assert (
        browser.post(
            endpoint + "retrieve",
            headers={**headers, "x-crab-repository-id": repo_id},
            json=query,
        ).status_code
        == 401
    )
    print("Private native Git and LFS reads passed", costs, file=sys.stderr)
    return costs


def run():
    config = json.loads(input())
    origin, cookie = config["origin"], config["cookie"]
    api = origin + "/api/repos/team/private"
    browser = requests.Session()
    browser.headers["Cookie"] = cookie
    csrf = browser.get(origin + "/api/session").json()["csrf"]
    headers = {"Origin": origin, "x-csrf-token": csrf}

    def issue(access):
        response = browser.post(
            origin + "/api/git-token",
            headers=headers,
            json={"owner": "team", "repository": "private", "access": access},
        )
        response.raise_for_status()
        measure("audit")
        return response.json()["token"]

    writer, token = issue("write"), issue("read")
    # The fixture protects main. Publish the concurrent edit on a disposable branch.
    git("init", "-q", "-b", "survey")
    Path(".git/info/exclude").write_text("/crab-lancedb/\n")
    revision, last = browser_import(origin, api, cookie, writer, token, config["id"])
    print("Private browser import passed", file=sys.stderr)
    source = api + "/datasets/source"
    selection = {"rev": revision, "config": "default", "split": "train"}
    assert requests.get(source, params=selection).status_code == 401
    revoked = browser.delete(origin + "/api/git-token", headers=headers)
    assert revoked.status_code == 204
    assert (
        requests.get(source, params=selection, auth=("crab", token)).status_code == 401
    )
    assert (
        requests.get(
            api + "/datasets/content/" + last, auth=("crab", token)
        ).status_code
        == 401
    )
    measure("audit")
    writer = issue("write")
    Path("rows.jsonl").write_text('{"id":1}\n')
    manifest({"name": "train", "files": ["rows.jsonl"]})
    pending = push(origin, writer)
    assert browser.get(source, params={**selection, "rev": pending}).status_code == 409
    reference = inventory(REFERENCE)
    scale = inventory(SCALE)
    parquet = sorted((FIXTURE / "scale").glob("*.parquet"))
    Path(".gitattributes").write_text(
        "reference.lance/** filter=lfs\nscale/** filter=lfs\n"
    )
    for root, items in [(REFERENCE, reference), (SCALE, scale)]:
        seed(FIXTURE / root / key.removeprefix("table/") for key in items)
    seed(parquet)
    evidence = {
        "private": {
            "rows": 33,
            "pages": 2,
            "neighbor": 32,
            "revoked": True,
            "pending": 409,
        }
    }
    print("Checking LFS objects", file=sys.stderr)
    measure()
    evidence["verification"] = measure("seed")
    print("Publishing Lance pointers", file=sys.stderr)
    # Each receive admits at most 1024 LFS dependencies.
    if not scale:
        native_manifest()
    git("add", ".gitattributes", str(REFERENCE))
    if scale:
        manifest(
            {
                "name": "train",
                "format": "lance",
                "path": str(SCALE),
                "table_version": "1",
            },
            3,
        )
        git("add", str(SCALE), "crab-datasets.json")
    git("commit", "-qm", "Pin versioned Lance inputs")
    git("push", "-q", origin + "/git/team/private.git", "survey", token=writer)
    rev = git("rev-parse", "HEAD")
    evidence["publish_lance"] = measure()
    print("Reading pinned Lance snapshots", file=sys.stderr)
    for version in (1, 3):
        measure()
        table, trace = pinned_reader(
            browser, api, rev, FIXTURE, REFERENCE, reference, version
        )
        assert table.equals(pq.read_table(FIXTURE / f"v{version}.parquet"))
        evidence[f"v{version}"] = {"trace": trace, "origin": measure()}
    if scale:
        evidence["scale"] = baseline(
            browser, api, rev, writer, headers, config["id"], scale, parquet
        )
    else:
        git(
            "push",
            "-q",
            origin + "/git/team/private.git",
            "HEAD:refs/heads/managed",
            token=writer,
        )
        measure()
        evidence["managed"] = managed_lance.verify(
            browser,
            api + "/datasets/",
            {**headers, "x-crab-repository-id": config["id"]},
            rev,
            measure,
        )
        evidence["managed"]["origin"] = measure()
        operations = evidence["managed"]["origin"]["operations"]
        assert (
            operations["managed_put"]
            == 2 * evidence["managed"]["parts"] + 1 + evidence["managed"]["extra_parts"]
        )
        assert (
            operations.get("managed_list", 0)
            == operations.get("managed_delete", 0)
            == 0
        )
        # Replay must leave exactly one marker per append and no private data.
        managed = evidence["managed"]
        git(
            "fetch",
            "-q",
            origin + "/git/team/private.git",
            "refs/heads/managed",
            token=writer,
        )
        assert git("rev-parse", "FETCH_HEAD") == managed["commit"]
        assert git("rev-parse", "FETCH_HEAD^") == managed["parent"]
        assert git("rev-parse", "FETCH_HEAD^^") == rev
        assert git("diff", "--name-only", rev, "FETCH_HEAD^") == managed["marker"]
        assert (
            git("diff", "--name-only", "FETCH_HEAD^", "FETCH_HEAD")
            == managed["child_marker"]
        )
        marker = json.loads(git("show", "FETCH_HEAD:" + managed["marker"]))
        assert marker["intent"] == managed["intent"]
        evidence["native"] = verify_native(
            browser,
            api,
            rev,
            writer,
            issue("read"),
            headers,
            cookie,
            config["id"],
            managed,
        )
    # The macOS counter reports bytes. Linux reports KiB. This is the
    # qualification client, not the server or its isolated subprocesses.
    rss = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    evidence["client_max_rss_bytes"] = rss * (1024 if sys.platform == "linux" else 1)
    evidence["client_platform"] = sys.platform
    # Preserve measured counts for investigation even when a budget fails.
    (FIXTURE / "private.json").write_text(json.dumps(evidence, indent=2) + "\n")
    if scale:
        check_costs(evidence["scale"], len(parquet))


def check_costs(results, shards):
    for sample, baseline in zip(
        results["lance_cold"], results["parquet_cold"], strict=True
    ):
        reads = ("get", "range", "head")
        assert sum(sample[k] for k in reads) <= 2 * sum(baseline[k] for k in reads)
        assert sample["bytes"] <= 2 * baseline["bytes"]
    counts = results["import"]
    client = counts["http"]
    assert counts["payload_get"] == 0
    assert counts["payload_head"] <= 4 * shards

    def check_derived_reads(observation, expected):
        # Exclude asynchronous Git and Cell work. Account for every dataset
        # operation so a write, listing or unexpected range always fails.
        operations = {
            k: v
            for k, v in observation["operations"].items()
            if k.startswith("dataset_")
        }
        assert operations == expected, observation

    check_derived_reads(counts, {})
    for state in ("cold", "warm"):
        for kind in ("parquet", "lance"):
            name = f"{kind}_{state}"
            # Cold Parquet readers share the root, page, index and footer
            # even when 32 clients request the same page at once.
            expected = {"dataset_get": 4} if name == "parquet_cold" else {}
            for sample in results[name]:
                check_derived_reads(sample, expected)
            waves = results[name + "_waves"]
            assert Counter(w["clients"] for w in waves) == {1: 10, 8: 10, 32: 10}
            for wave in waves:
                check_derived_reads(wave["origin"], expected)
                assert len(wave["samples"]) == wave["clients"]
                assert set(wave["busy"]) <= {
                    "request",
                    "page",
                    "content",
                    "lance_worker",
                }, wave
                if wave["clients"] <= (3 if kind == "lance" else 8):
                    assert not wave["busy"], wave
                assert any(s["status"] == 200 for s in wave["samples"]), wave

    assert counts["payload_range"] == client["range"]
    assert counts["payload_bytes"] == client["bytes"]
    # JSON omits zero-count methods when replaying the saved HTTP counter.
    assert client["head"] == shards and client["range"] <= 3 * shards
    assert client.get("get", 0) == 0


def baseline(browser, api, rev, writer, headers, repo_id, scale, parquet):
    origin = headers["Origin"]
    manifest(
        {
            "name": "train",
            "format": "parquet",
            "schema": "schema.json",
            "inventory": "inventory.json",
        },
        2,
    )
    fields = [
        {"id": i, "name": field, "source": [field], "type": "int64", "nullable": True}
        for i, field in enumerate(COLUMNS, 1)
    ]
    Path("schema.json").write_text(
        json.dumps({"version": 1, "fields": fields, "equality": 1})
    )
    Path("inventory.json").write_text(
        json.dumps({"version": 1, "pages": ["page.json"]})
    )
    shards = [{"path": str(path.relative_to(FIXTURE))} for path in parquet]
    Path("page.json").write_text(json.dumps({"version": 1, "shards": shards}))
    print("Publishing Parquet pointers", file=sys.stderr)
    measure()
    commit = push(origin, writer)
    published = measure()
    selection = {"rev": commit, "config": "default", "split": "train"}
    print("Preparing matched Parquet split", file=sys.stderr)
    measure()
    response = browser.post(
        api + "/datasets/jobs",
        headers={**headers, "x-crab-repository-id": repo_id},
        json={**selection, "request_id": str(uuid.uuid7()), "operation": "prepare"},
    )
    response.raise_for_status()
    results = {"publish_parquet": published, "prepare": measure("prepare")}
    expected = pq.read_table(parquet[0], columns=COLUMNS).slice(0, 25)
    expected_json = [
        {key: str(value) for key, value in row.items()} for row in expected.to_pylist()
    ]

    def parquet_page(session):
        response = session.get(
            api + "/datasets/rows",
            params={**selection, "length": 25, "columns": "1,2,3"},
            timeout=35,
        )
        response.raise_for_status()
        assert [r["row"] for r in response.json()["rows"]] == expected_json
        return response

    def server_page(session):
        response = session.get(
            api + "/datasets/rows",
            params={**selection, "rev": rev, "length": 25, "columns": "1,2,3"},
            timeout=35,
        )
        response.raise_for_status()
        assert [r["row"] for r in response.json()["rows"]] == expected.to_pylist()
        return response

    def native_page(session):
        actual, trace = pinned_reader(
            session, api, rev, FIXTURE, SCALE, scale, 1, page=True
        )
        assert actual.equals(expected)
        assert (
            len(trace["http"]) == 2
            and sum(end - start for _, start, end in trace["http"]) <= 192 << 10
        )
        return trace

    for name, action in [("parquet", parquet_page), ("lance", native_page)]:
        for state in ("cold", "warm"):
            samples = []
            for _ in range(10):
                measure("cold" if state == "cold" else "measure")
                start = time.perf_counter_ns()
                trace = action(browser)
                elapsed = time.perf_counter_ns() - start
                counts = measure()
                assert counts["payload_get"] == 0
                if name == "lance":
                    assert counts["payload_range"] == 2
                    assert counts["payload_bytes"] <= 192 << 10
                samples.append({"ns": elapsed, **counts})
            results[name + "_" + state] = samples
            if name == "lance":
                results["trace"] = trace
            print(name, state, samples[0], file=sys.stderr)
            # Use the authenticated server route on both sides for admission.
            # The standalone range trace above remains the storage cost control.
            request = server_page if name == "lance" else parquet_page
            waves = [
                wave(request, browser, state, clients)
                for clients in (1, 8, 32)
                for _ in range(10)
            ]
            results[name + "_" + state + "_waves"] = waves
            results[name + "_" + state + "_summary"] = [
                summarize_waves(waves, clients) for clients in (1, 8, 32)
            ]
    results["import"] = bulk_import(api, selection, browser, headers, len(parquet))
    return results


def summarize_waves(waves, clients):
    samples = [
        sample
        for wave in waves
        if wave["clients"] == clients
        for sample in wave["samples"]
    ]
    latency = sorted(s["ns"] for s in samples if s["status"] == 200)
    return {
        "clients": clients,
        "successes": len(latency),
        "rejections": Counter(s["stage"] for s in samples if s["status"] == 429),
        "success_ns": {
            f"p{p}": latency[(p * len(latency) - 1) // 100] for p in (50, 95, 99)
        }
        if latency
        else {},
    }


def wave(action, browser, state, clients):
    ready = Barrier(clients, timeout=30)

    def run_one(_):
        with requests.Session() as client:
            client.headers.update(browser.headers)
            ready.wait()
            start = time.perf_counter_ns()
            try:
                response = action(client)
            except requests.HTTPError as error:
                if error.response.status_code != 429:
                    raise
                response = error.response
            return {
                "status": response.status_code,
                "ns": time.perf_counter_ns() - start,
                "stage": response.headers.get("crab-dataset-busy", "unattributed"),
                "timing": response.headers.get("server-timing"),
            }

    measure("cold" if state == "cold" else "measure")
    with ThreadPoolExecutor(max_workers=clients) as pool:
        samples = list(pool.map(run_one, range(clients)))
    busy = Counter(s["stage"] for s in samples if s["status"] == 429)
    return {"clients": clients, "origin": measure(), "samples": samples, "busy": busy}


def bulk_import(api, selection, browser, headers, shards):
    import lancedb
    import numpy as np

    print("Importing", shards, "shards", file=sys.stderr)
    token = browser.post(
        headers["Origin"] + "/api/git-token",
        headers=headers,
        json={"owner": "team", "repository": "private", "access": "read"},
    ).json()["token"]
    auth = base64.b64encode(f"crab:{token}".encode()).decode()
    scope = {
        "endpoint": api + "/datasets",
        "params": selection.copy(),
        "auth": ("crab", token),
        "repository": {"owner": "team", "name": "private"},
        "headers": {"Authorization": "Basic " + auth},
    }
    with tempfile.TemporaryDirectory(dir=FIXTURE) as target, contextlib.chdir(target):
        measure()
        start = time.perf_counter_ns()
        with patch.object(
            requests.Session, "get", autospec=True, side_effect=requests.Session.get
        ) as get:
            source = runpy.run_path(INVENTORY, init_globals=scope)
            pages = get.call_count
        assert len(source["files"]) == shards and pages == (shards + 31) // 32
        trace = aiohttp.TraceConfig()
        client = Counter()

        async def count_request(_session, _context, params):
            if params.method == "HEAD":
                client["head"] += 1
            else:
                client["range" if params.response.status == 206 else "get"] += 1
                client["bytes"] += int(params.response.headers["Content-Length"])

        trace.on_request_end.append(count_request)
        filesystem = fsspec.filesystem

        def traced(*args, **kwargs):
            return filesystem(*args, client_kwargs={"trace_configs": [trace]}, **kwargs)

        with patch.object(fsspec, "filesystem", traced):
            runpy.run_path(IMPORT, init_globals=source)
        elapsed = time.perf_counter_ns() - start
        counts = measure()
        destination = Path("crab-lancedb")
        table = lancedb.connect(destination).open_table("data")
        assert table.count_rows() == shards * 10_000
        ids = table.to_lance().to_table(columns=["id"])["id"].to_numpy()
        assert np.array_equal(ids, np.arange(shards * 10_000))
        retained = sum(p.stat().st_size for p in destination.rglob("*") if p.is_file())
        return {
            "ns": elapsed,
            "retained": retained,
            "inventory": pages,
            "http": client,
            **counts,
        }


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("The qualification requires Python assertions")
    CHANNEL = os.fdopen(os.dup(sys.stdout.fileno()), "w")
    # Keep pip and the copied notebook's prints out of the test control channel.
    os.dup2(sys.stderr.fileno(), sys.stdout.fileno())
    with tempfile.TemporaryDirectory(dir=FIXTURE) as repo, contextlib.chdir(repo):
        run()
