"""Unmodified Python namespace client against private Crab HTTP and S3 listeners."""

import base64
import json
import sys
from pathlib import Path
from urllib.parse import urlsplit

import lance
import lance_namespace as namespace
import pyarrow as pa
import requests
from lance_namespace import ListNamespacesRequest, ListTablesRequest
from pyarrow.fs import S3FileSystem


def run(config):
    origin = config["origin"]
    browser = requests.Session()
    browser.headers["Cookie"] = config["cookie"]
    csrf = browser.get(origin + "/api/session").json()["csrf"]
    browser.headers.update({"Origin": origin, "x-csrf-token": csrf})

    lance.write_dataset(pa.table({"id": [8, 2, 5]}), "survey.lance")
    lance.write_dataset(pa.table({"id": [9]}), "survey.lance", mode="append")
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
    # commit contains both manifests before the read-only client connects.
    writer = config["write"]
    storage = S3FileSystem(
        access_key=writer[0],
        secret_key=writer[1],
        scheme="http",
        endpoint_override=urlsplit(config["endpoint"]).netloc,
        region="us-east-1",
    )
    for path in Path("survey.lance").rglob("*"):
        if path.is_file():
            with storage.open_output_stream(f"team/private/catalog/{path}") as out:
                out.write(path.read_bytes())
    with storage.open_output_stream("team/private/catalog/crab-datasets.json") as out:
        out.write(
            json.dumps(
                {
                    "version": 3,
                    "configurations": [{"name": "default", "splits": splits}],
                }
            ).encode()
        )
    history = browser.get(
        origin + "/api/repos/team/private/commits",
        params={"rev": "catalog", "limit": 1},
    )
    history.raise_for_status()
    commit = history.json()["items"][0]["oid"]
    response = browser.post(
        origin + "/api/git-token",
        json={"owner": "team", "repository": "private", "access": "read"},
    )
    response.raise_for_status()
    token = response.json()["token"]
    basic = "Basic " + base64.b64encode(("crab:" + token).encode()).decode()
    url = f"{origin}/api/repos/team/private/datasets/lance/{config['repository']}/{commit}"
    coordinator = origin + "/api/repos/team/private/datasets/lance/commit"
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
    for split, version, ids in [("train", 1, [8, 2, 5]), ("test", 2, [8, 2, 5, 9])]:
        for requested in [None, version]:
            ds = lance.dataset(
                namespace_client=catalog,
                table_id=["default", split],
                version=requested,
                storage_options=options,
            )
            assert ds.version == version and ds.to_table()["id"].to_pylist() == ids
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
