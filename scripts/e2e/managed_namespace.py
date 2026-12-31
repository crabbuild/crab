"""Qualify private mutable tables through the installed REST client."""

import base64
import uuid

import lance_namespace as ns
import pyarrow as pa
import requests


def verify(browser, base, repo, writer, reader, actor):
    uri = f"{base}/datasets/lance/{repo}/managed"
    table = ["default", "items"]
    path = uri + "/v1/table/default%24items"

    def token(value):
        return "Basic " + base64.b64encode(("crab:" + value).encode()).decode()

    def client(version, request_id=None, credential=None):
        headers = (
            {"Authorization": token(credential)}
            if credential
            else {
                name: browser.headers[name]
                for name in ("Cookie", "Origin", "x-csrf-token", "x-crab-repository-id")
            }
        )
        return ns.connect(
            "rest",
            {
                "uri": uri,
                **{"header." + k: v for k, v in headers.items()},
                "header.x-crab-request-id": request_id or str(uuid.uuid4()),
                "header.x-crab-expected-version": str(version),
            },
        )

    def payload(keys):
        batch = pa.record_batch(
            {
                "id": keys,
                "label": ["initial"] * len(keys),
                "vector": pa.array(
                    [[i, 1] for i in keys], type=pa.list_(pa.float32(), 2)
                ),
            }
        )
        output = pa.BufferOutputStream()
        with pa.ipc.new_stream(output, batch.schema) as stream:
            stream.write_batch(batch)
        return output.getvalue().to_pybytes()

    def rows(version):
        result = browser.get(path + "/rows", params={"version": version}, timeout=30)
        result.raise_for_status()
        return pa.ipc.open_stream(result.content).read_all().to_pylist()

    key = str(uuid.uuid4())
    create = ns.CreateTableRequest(id=table)
    first = client(0, key).create_table(create, payload([1, 2]))
    assert first.version == 1
    assert client(0, key).create_table(create, payload([1, 2])) == first
    conflict = browser.post(
        path + "/create",
        headers={"x-crab-request-id": key, "x-crab-expected-version": "0"},
        data=payload([3]),
        timeout=30,
    )
    assert conflict.status_code == 409
    grants = (
        f"{base}/datasets/lance/managed/tables/{first.properties['crab.table']}/grants"
    )
    policy = browser.get(grants, timeout=15).json()

    def rights(permissions):
        nonlocal policy
        policy["grants"] = (
            [{"identity": actor, "rights": permissions}] if permissions else []
        )
        response = browser.put(grants, json=policy, timeout=15)
        response.raise_for_status()
        policy = response.json()

    def insert(version, credential):
        return requests.post(
            path + "/insert?mode=append",
            data=payload([4]),
            headers={
                "Authorization": token(credential),
                "x-crab-request-id": str(uuid.uuid4()),
                "x-crab-expected-version": str(version),
            },
            timeout=30,
        ).status_code

    rights(["select", "insert"])
    assert insert(1, reader) == 403
    key = str(uuid.uuid4())
    append = ns.InsertIntoTableRequest(id=table)
    client(1, key, writer).insert_into_table(append, payload([3]))
    client(1, key, writer).insert_into_table(append, payload([3]))
    assert insert(1, writer) == 409
    assert [r["id"] for r in rows(2)] == [1, 2, 3]
    count = ns.CountTableRowsRequest(id=table)
    assert client(2, credential=reader).count_table_rows(count) == 3
    describe = ns.DescribeTableRequest(id=table)
    described = client(2, credential=reader).describe_table(describe)
    assert described.version == 2 and described.properties["crab.segments"] == "2"
    denied = requests.post(
        path + "/delete",
        headers={
            "Authorization": token(writer),
            "x-crab-request-id": str(uuid.uuid4()),
            "x-crab-expected-version": "2",
        },
        json={"predicate": "id = 2"},
        timeout=30,
    )
    assert denied.status_code == 403
    rights(["select", "update", "delete"])
    change = ns.UpdateTableRequest(
        id=table, predicate="id = 2", updates=[["label", "'updated'"]]
    )
    result = client(2, credential=writer).update_table(change)
    assert result.updated_rows == 1 and result.version == 3
    delete = ns.DeleteFromTableRequest(id=table, predicate="id = 1")
    assert client(3, credential=writer).delete_from_table(delete).version == 4
    assert rows(4) == [
        {"id": 2, "label": "updated", "vector": [2, 1]},
        {"id": 3, "label": "initial", "vector": [3, 1]},
    ]
    assert rows(1)[1]["label"] == "initial"
    delete = ns.DeleteFromTableRequest(id=table, predicate="id > 0")
    assert client(4, credential=writer).delete_from_table(delete).version == 5
    assert rows(5) == []
    assert client(5, credential=reader).count_table_rows(count) == 0
    assert client(5).describe_table(describe).properties["crab.segments"] == "1"
    retention = grants.removesuffix("grants") + "retention"
    dry = browser.post(retention, json={"keep": 1}, timeout=15).json()
    assert dry["head"] == 5 and dry["bytes"] == 0 and not dry["files"]
    assert (
        browser.post(
            retention, json={"keep": 1, "confirm": dry}, timeout=15
        ).status_code
        == 409
    )
    rights(["select", "insert"])
    for version in range(5, 14):
        assert insert(version, writer) == 200
    assert len(rows(14)) == 9
    assert int(client(14).describe_table(describe).properties["crab.segments"]) < 8
    assert rows(5) == []
    rights([])
    denied = requests.get(
        path + "/rows", headers={"Authorization": token(reader)}, timeout=15
    )
    assert denied.status_code == 403
    assert insert(5, writer) == 403
