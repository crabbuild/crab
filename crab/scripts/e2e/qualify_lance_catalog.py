"""Unmodified Python namespace client against private Crab HTTP and S3 listeners."""

import base64
import hashlib
import json
import subprocess
import sys
import uuid
from pathlib import Path
from urllib.parse import urlsplit

import lance
import lance_namespace as namespace
import pyarrow as pa
import requests
from lance_namespace import ListNamespacesRequest, ListTablesRequest
from pyarrow.fs import S3FileSystem


def inventory(repository, version):
    script = (
        Path(__file__).resolve().parents[3]
        / "crates/crab-server/examples/lance_inventory.py"
    )
    report = json.loads(
        subprocess.check_output(
            [
                sys.executable,
                "-B",
                script,
                "survey.lance",
                "--repository",
                repository,
                "--version",
                str(version),
                "--key",
                "id",
                "--writer",
                "ingest",
                "--reader",
                "review",
            ],
            timeout=30,
        )
    )
    assert report["repository"] == repository and report["version"] == version
    assert report["status"] == "attachable"
    return report


def verify_attachment(browser, url, repository, commit, basic, report):
    params = {"rev": commit, "config": "default", "split": "train"}
    pin = browser.get(url + "/commit", params=params, timeout=30)
    pin.raise_for_status()
    plan = {
        "scope": pin.json()["scope"],
        "request_id": str(uuid.uuid4()),
        "table": str(uuid.uuid4()),
        "branch": "refs/heads/catalog",
        "parent": commit,
        "config": "default",
        "split": "train",
        "version": report["version"],
        "manifest_sha256": report["manifest_sha256"],
        "files": {},
    }
    headers = {"x-crab-repository-id": repository}
    target = url + "/managed"
    denied = requests.post(
        target, headers={"Authorization": basic}, json=plan, timeout=30
    )
    assert denied.status_code == 401, denied.status_code
    for mismatch in [
        {"scope": {**plan["scope"], "repository": str(uuid.uuid4())}},
        {"manifest_sha256": "0" * 64},
    ]:
        result = browser.post(
            target, headers=headers, json={**plan, **mismatch}, timeout=35
        )
        assert result.status_code == 409, result.status_code
    item = target + "/" + plan["request_id"]
    assert browser.get(item, timeout=30).status_code == 404
    response = browser.post(target, headers=headers, json=plan, timeout=35)
    # This harness builds with cfg(test), which resolves this exact reader.
    # Missing decoder must leave no attachment, while the catalog stays usable.
    reader = (
        Path(__file__).resolve().parents[3]
        / "crates/crab-server/lance-reader/target/debug/crab-lance-reader"
    )
    if not reader.is_file():
        assert response.status_code == 422, response.status_code
        assert response.json()["error"]["code"] == "dataset_capability_unavailable"
        assert browser.get(item, timeout=30).status_code == 404
        print("Missing reader refused before attachment")
        return
    response.raise_for_status()
    assert response.json()["state"] == "attached"
    rows = browser.post(
        item + "/rows",
        headers=headers,
        json={"commit": commit, "offset": 0, "length": report["rows"]},
        timeout=35,
    )
    rows.raise_for_status()
    assert rows.json()["total"] == report["rows"]
    assert [row["id"] for row in rows.json()["rows"]] == report["sample_keys"]


def verify_marker(browser, storage, repository, url, parent):
    # An ordinary S3 writer can advance Git history, but only a repository
    # receipt can make a managed snapshot readable.
    table, request = str(uuid.uuid4()), str(uuid.uuid4())
    name = f"team/private/catalog/.crab/lance/{table}/{request}.json"
    marker = json.dumps(
        {"table": table, "intent": "a" * 64, "parent": parent, "version": 2}
    ).encode()
    with storage.open_output_stream(name) as out:
        out.write(marker)
    with storage.open_input_file(name) as source:
        assert source.read() == marker
    history = browser.get(
        url + "/commits", params={"rev": "catalog", "limit": 1}, timeout=30
    )
    history.raise_for_status()
    moved = history.json()["items"][0]["oid"]
    assert moved != parent
    item = f"{url}/datasets/lance/managed/{request}"
    assert browser.get(item, timeout=30).status_code == 404
    response = browser.post(
        item + "/rows",
        headers={"x-crab-repository-id": repository},
        json={"commit": moved, "offset": 0, "length": 1},
        timeout=35,
    )
    assert response.status_code == 404, response.status_code


def run(config):
    origin = config["origin"]
    browser = requests.Session()
    browser.headers["Cookie"] = config["cookie"]
    csrf = browser.get(origin + "/api/session").json()["csrf"]
    browser.headers.update({"Origin": origin, "x-csrf-token": csrf})

    def survey(ids, values):
        vectors = pa.array([[x, 1] for x in values], type=pa.list_(pa.float32(), 2))
        return pa.table({"id": ids, "vector": vectors})

    wide = [2**53, 2**53 + 1]
    lance.write_dataset(
        survey([8, 2, 5, *wide, 4], [8, 2, 5, 20, 21, 4]), "survey.lance"
    )
    table = lance.write_dataset(survey([9], [9]), "survey.lance", mode="append")
    table.delete("id = 5")
    reports = {v: inventory(config["repository"], v) for v in (1, 2, 3)}
    splits = [
        {
            "name": name,
            "format": "lance",
            "path": "survey.lance",
            "table_version": str(version),
        }
        for version, name in enumerate(["train", "test"], 1)
    ]

    # Seed a disposable branch. Publish the declaration last so the selected
    # commit contains every manifest before the read-only client connects.
    def filesystem(key):
        return S3FileSystem(
            access_key=key[0],
            secret_key=key[1],
            scheme="http",
            endpoint_override=urlsplit(config["endpoint"]).netloc,
            region="us-east-1",
        )

    storage = filesystem(config["write"])
    for path in Path("survey.lance").rglob("*"):
        if path.is_file():
            with storage.open_output_stream(f"team/private/catalog/{path}") as out:
                out.write(path.read_bytes())

    def declare(version):
        splits[0]["table_version"] = str(version)
        doc = {"version": 3, "configurations": [{"name": "default", "splits": splits}]}
        with storage.open_output_stream(
            "team/private/catalog/crab-datasets.json"
        ) as out:
            out.write(json.dumps(doc).encode())
        history = browser.get(
            origin + "/api/repos/team/private/commits",
            params={"rev": "catalog", "limit": 1},
            timeout=30,
        )
        history.raise_for_status()
        return history.json()["items"][0]["oid"]

    commit = declare(1)
    response = browser.post(
        origin + "/api/git-token",
        json={"owner": "team", "repository": "private", "access": "read"},
    )
    response.raise_for_status()
    token = response.json()["token"]
    basic = "Basic " + base64.b64encode(("crab:" + token).encode()).decode()
    namespace_root = (
        f"{origin}/api/repos/team/private/datasets/lance/{config['repository']}"
    )
    url = f"{namespace_root}/{commit}"
    coordinator = origin + "/api/repos/team/private/datasets/lance/commit"
    verify_attachment(
        browser,
        coordinator.removesuffix("/commit"),
        config["repository"],
        commit,
        basic,
        reports[1],
    )
    verify_marker(
        browser,
        storage,
        config["repository"],
        origin + "/api/repos/team/private",
        commit,
    )
    # A missing specification reaches lookup only after identity checks.
    retrieve = origin + "/api/repos/team/private/datasets/retrieve"
    query = {
        "rev": commit,
        "config": "default",
        "split": "train",
        "spec": "a" * 64,
        "k": 1,
        "query": {"row_idx": 0},
        "columns": ["id"],
        "unique_key": "id",
    }

    def with_token():
        return requests.post(
            retrieve, headers={"Authorization": basic}, json=query, timeout=30
        )

    pending = with_token()
    assert (
        pending.status_code == 409
        and pending.json()["error"]["code"] == "dataset_search_pending"
    )
    identity = {"x-crab-repository-id": config["repository"]}
    rejected = browser.post(
        retrieve, headers={**identity, "x-csrf-token": None}, json=query, timeout=30
    )
    assert rejected.json()["error"]["code"] == "csrf_rejected"
    wrong = browser.post(
        retrieve,
        headers={"x-crab-repository-id": str(uuid.uuid4())},
        json=query,
        timeout=30,
    )
    assert (
        wrong.status_code == 409
        and wrong.json()["error"]["code"] == "repository_changed"
    )
    for method in ["GET", "POST"]:
        denied = requests.request(
            method,
            coordinator,
            params={"rev": commit, "config": "default", "split": "train"},
            headers={"Authorization": basic},
            timeout=30,
        )
        assert denied.status_code == 403, denied.status_code
    catalog = namespace.connect("rest", {"uri": url, "header.Authorization": basic})
    assert catalog.list_namespaces(ListNamespacesRequest(id=[])).namespaces == [
        "default"
    ]
    first = catalog.list_tables(ListTablesRequest(id=["default"], limit=1))
    assert first.tables == ["train"] and first.page_token
    second = catalog.list_tables(
        ListTablesRequest(id=["default"], limit=1, page_token=first.page_token)
    )
    assert second.tables == ["test"] and not second.page_token
    key = config["read"]
    options = {
        "aws_access_key_id": key[0],
        "aws_secret_access_key": key[1],
        "aws_region": "us-east-1",
        "aws_endpoint": config["endpoint"],
        "aws_allow_http": "true",
        "aws_virtual_hosted_style_request": "false",
    }
    reader = filesystem(key)
    for split, version, nearest in [("train", 1, 8), ("test", 2, 9)]:
        report = reports[version]
        assert report == inventory(config["repository"], version)
        for path, expected in report["objects"].items():
            with reader.open_input_file(
                f"team/private/{commit}/survey.lance/{path}"
            ) as stream:
                payload = stream.read()
            assert len(payload) == expected["bytes"]
            assert hashlib.sha256(payload).hexdigest() == expected["sha256"]
        for requested in [None, version]:
            ds = lance.dataset(
                namespace_client=catalog,
                table_id=["default", split],
                version=requested,
                storage_options=options,
            )
            assert ds.version == version and ds.count_rows() == report["rows"]
            assert (
                hashlib.sha256(ds.schema.serialize()).hexdigest()
                == report["schema_sha256"]
            )
            assert ds.to_table()["id"].to_pylist() == report["sample_keys"]
            assert report["sample_keys"][3:5] == wide
            vector = {"column": "vector", "q": [9.0, 1.0], "k": 1}
            assert ds.to_table(nearest=vector)["id"].to_pylist() == [nearest]

    # Use the unmodified client as a relevance oracle independent of the
    # server's prepared index. Reopen each pin after the final branch move.
    revisions = [declare(version) for version in (3, 1, 3)]
    assert len(set(revisions)) == 3
    for revision, version, expected in zip(
        revisions, (3, 1, 3), (4, 5, 4), strict=True
    ):
        pinned = namespace.connect(
            "rest",
            {"uri": f"{namespace_root}/{revision}", "header.Authorization": basic},
        )
        ds = lance.dataset(
            namespace_client=pinned,
            table_id=["default", "train"],
            storage_options=options,
        )
        assert ds.version == version
        assert ds.to_table()["id"].to_pylist() == reports[version]["sample_keys"]
        vector = {"column": "vector", "q": [5.0, 1.0], "k": 1}
        assert ds.to_table(nearest=vector)["id"].to_pylist() == [expected]
    print("Native readback of three pinned commits returned 4, 5, 4")
    path = url + "/v1/table/default%24train/version/describe"
    assert (
        requests.post(
            path,
            headers={"Authorization": basic},
            json={"id": ["default", "train"], "version": 2},
        ).status_code
        == 404
    )
    policy_url = (
        origin + "/api/organizations/" + config["organization"] + "/repository-policy"
    )
    policy = browser.get(policy_url).json()
    assert policy["s3_access"]
    browser.put(policy_url, json={**policy, "s3_access": False}).raise_for_status()
    assert (
        requests.get(
            url + "/v1/namespace/%24/list", headers={"Authorization": basic}
        ).status_code
        == 403
    )
    browser.delete(origin + "/api/git-token").raise_for_status()
    assert with_token().status_code == 401
    assert (
        requests.get(
            url + "/v1/namespace/%24/list", headers={"Authorization": basic}
        ).status_code
        == 401
    )
    print("Private catalog pagination, version binding and revocation passed")


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("The qualification requires Python assertions")
    run(json.load(sys.stdin))
