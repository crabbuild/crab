"""Exercise coordinated LanceDB writes against private Git, HTTP and S3."""

import base64
import json
import os
import random
import subprocess
import sys
import uuid
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import lance
import lance_namespace as namespace
import lancedb
import pyarrow as pa
import requests
from lancedb.index import BTree, IvfFlat
from playwright.sync_api import sync_playwright

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from lance_commit import publish, stage


def run(config):
    origin = config["origin"]
    api = origin + "/api/repos/team/private"
    remote = origin + "/git/team/private.git"
    browser = requests.Session()
    browser.headers["Cookie"] = config["cookie"]
    csrf = browser.get(origin + "/api/session").json()["csrf"]
    browser.headers.update({"Origin": origin, "x-csrf-token": csrf})
    auth = browser.post(
        origin + "/api/git-token",
        json={"owner": "team", "repository": "private", "access": "write"},
    )
    auth.raise_for_status()
    token = auth.json()["token"]
    basic = "Basic " + base64.b64encode(("crab:" + token).encode()).decode()
    checkout = Path("checkout")
    checkout.mkdir()

    def git(*args):
        env = dict(
            os.environ,
            GIT_CONFIG_COUNT="1",
            GIT_CONFIG_KEY_0="http.extraHeader",
            GIT_CONFIG_VALUE_0="Authorization: " + basic,
            GIT_CONFIG_GLOBAL=os.devnull,
            GIT_CONFIG_NOSYSTEM="1",
            GIT_TERMINAL_PROMPT="0",
        )
        return (
            subprocess.check_output(
                [
                    "git",
                    "-c",
                    "user.email=writer@example.org",
                    "-c",
                    "user.name=Writer",
                    *args,
                ],
                cwd=checkout,
                env=env,
                timeout=60,
            )
            .decode()
            .strip()
        )

    git("init", "-q", "-b", "survey")
    db = lancedb.connect(checkout)
    db.create_table("survey", data=pa.table({"id": [1, 2, 3]}))
    splits = [
        {"name": name, "format": "lance", "path": "survey.lance", "table_version": "1"}
        for name in ["train", "frozen"]
    ]
    vectors = db.create_table(
        "vectors",
        data=pa.table(
            {
                "id": list(range(512)),
                "vector": pa.array(
                    [[float(i), 1] for i in range(512)], type=pa.list_(pa.float32(), 2)
                ),
                "description": ["original"] * 512,
            }
        ),
    )
    vectors.create_index("id", config=BTree())
    vectors.create_index("vector", config=IvfFlat(num_partitions=2))
    splits.append(
        {
            "name": "indexed",
            "format": "lance",
            "path": "vectors.lance",
            "table_version": str(vectors.version),
        }
    )
    declaration = {
        "version": 3,
        "configurations": [{"name": "default", "splits": splits}],
    }
    (checkout / "crab-datasets.json").write_text(json.dumps(declaration))
    git("add", ".")
    git("commit", "-qm", "Initial table")
    git("push", "-q", remote, "survey")
    initial = git("rev-parse", "HEAD")
    expected = [initial]

    def check_history():
        history = browser.get(api + "/commits", params={"rev": "survey", "limit": 100})
        history.raise_for_status()
        assert [item["oid"] for item in history.json()["items"]] == expected

    def open_table(commit, split):
        key = config["read"]
        url = f"{api}/datasets/lance/{config['repository']}/{commit}"
        catalog = namespace.connect("rest", {"uri": url, "header.Authorization": basic})
        table = lance.dataset(
            namespace_client=catalog,
            table_id=["default", split],
            storage_options={
                "aws_access_key_id": key[0],
                "aws_secret_access_key": key[1],
                "aws_region": "us-east-1",
                "aws_endpoint": config["endpoint"],
                "aws_allow_http": "true",
                "aws_virtual_hosted_style_request": "false",
            },
        )
        return table

    def check_table(commit, split, version, ids):
        table = open_table(commit, split)
        assert table.version == version
        assert sorted(table.to_table()["id"].to_pylist()) == ids

    def check_publication(commit, request, ids):
        git("fetch", "-q", remote, "survey")
        assert git("rev-parse", "FETCH_HEAD") == commit
        assert git("rev-list", "--parents", "-n1", commit).split() == [
            commit,
            expected[0],
        ]
        files = json.loads(request.read_bytes())["files"]
        changes = git("diff", "--name-only", expected[0], commit).splitlines()
        assert set(changes) == {"crab-datasets.json"} | {
            "survey.lance/" + name for name in files
        }
        size = sum(len(base64.b64decode(data)) for data in files.values())
        print(
            f"Version {len(expected) + 1}: {len(files)} staged files, {size} decoded bytes"
        )
        expected.insert(0, commit)
        check_history()
        splits[0]["table_version"] = str(len(expected))
        assert json.loads(git("show", commit + ":crab-datasets.json")) == declaration
        check_table(commit, "train", len(expected), ids)
        check_table(commit, "frozen", 1, [1, 2, 3])

    def prepare(edit):
        request = Path(str(uuid.uuid4()) + ".json")
        stage(
            api,
            token,
            "survey",
            expected[0],
            "default",
            "train",
            edit,
            request,
            checkout=checkout,
        )
        assert request.stat().st_mode & 0o077 == 0 and token not in request.read_text()
        return request

    def submit(request):
        try:
            return publish(api, token, request)
        except requests.HTTPError as error:
            return error.response.status_code

    check_history()
    first = prepare(lambda table: table.add([{"id": 4}]))
    second = prepare(lambda table: table.add([{"id": 5}]))
    for case in [
        "missing",
        "corrupt",
        "truncated",
        "scope",
        "transfer",
        "stale",
        "path",
        "extra",
    ]:
        body = json.loads(first.read_bytes())
        body["request_id"] = str(uuid.uuid4())
        files = body["files"]
        if case == "missing":
            del files[next(path for path in files if path.startswith("data/"))]
        elif case == "corrupt":
            files[next(path for path in files if path.endswith(".txn"))] = "AAAA"
        elif case == "truncated":
            files[next(path for path in files if path.startswith("data/"))] = "AAAA"
        elif case == "transfer":
            body["scope"]["ownership_epoch"] += 1
        elif case == "scope":
            body["scope"]["repository"] = str(uuid.uuid4())
        elif case == "stale":
            body["table_version"] = "2"
        elif case == "path":
            files["../README.md"] = "AAAA"
        else:
            files["data/unreferenced.lance"] = "AAAA"
        result = requests.post(
            api + "/datasets/lance/commit", auth=("crab", token), json=body, timeout=60
        )
        assert result.status_code in (400, 409, 422), (case, result.status_code)
    check_history()

    with ThreadPoolExecutor(2) as pool:
        results = list(pool.map(submit, [first, second]))
    assert sum(isinstance(result, str) for result in results) == 1, results
    winner = next(i for i, result in enumerate(results) if isinstance(result, str))
    success, stale = (first, second) if winner == 0 else (second, first)
    accepted = results[winner]
    assert results[1 - winner] in (409, 503), results
    assert submit(stale) in (409, 503)
    appended = 4 + winner
    check_publication(accepted, success, [1, 2, 3, appended])
    changed = json.loads(stale.read_bytes())
    for request_id in [
        str(uuid.uuid4()),
        json.loads(success.read_bytes())["request_id"],
    ]:
        changed["request_id"] = request_id
        conflict = requests.post(
            api + "/datasets/lance/commit",
            auth=("crab", token),
            json=changed,
            timeout=60,
        )
        assert conflict.status_code == 409, conflict.status_code

    update = prepare(lambda table: table.update(where="id = 2", values={"id": 9}))
    # Drop the acknowledgement body. Only the saved request can recover its commit.
    with requests.post(
        api + "/datasets/lance/commit",
        auth=("crab", token),
        json=json.loads(update.read_bytes()),
        stream=True,
        timeout=60,
    ) as result:
        assert result.status_code == 201, result.status_code
    check_publication(publish(api, token, update), update, [1, 3, appended, 9])
    deletion = prepare(lambda table: table.delete("id = 1"))
    check_publication(publish(api, token, deletion), deletion, [3, appended, 9])
    assert publish(api, token, success) == accepted
    check_table(initial, "train", 1, [1, 2, 3])
    check_history()

    # The first two physical rows were removed by earlier commits. Data Studio
    # refers to the surviving rows by their live positions in this parent.
    headers = {"x-crab-repository-id": config["repository"]}
    parent = {"rev": expected[0], "config": "default", "split": "train"}

    def preview(changes):
        return browser.post(
            api + "/datasets/lance/preview",
            headers=headers,
            json={
                "parent": parent,
                "branch": "refs/heads/survey",
                "table_version": str(len(expected)),
                "changes": changes,
            },
            timeout=35,
        )

    mixed = [
        {"op": "update", "row_idx": 0, "values": '{"id":9007199254740993}'},
        {"op": "delete", "row_idx": 1},
        {"op": "append", "values": '{"id":12}'},
    ]
    for bad in [
        [],
        [mixed[0], {"op": "delete", "row_idx": 0}],
        [{"op": "delete", "row_idx": 3}],
        [{"op": "append", "values": '{"unknown":1}'}],
        [{"op": "update", "row_idx": 0, "values": '{"id":3}'}],
    ]:
        response = preview(bad)
        assert response.status_code in (400, 422), response.status_code
    response = preview(mixed)
    response.raise_for_status()
    assert "no-store" in response.headers["Cache-Control"]
    result = response.json()
    assert result["diff"] == [
        {"row_idx": 0, "before": '{"id":3}', "after": mixed[0]["values"]},
        {"row_idx": 1, "before": json.dumps({"id": appended}, separators=(",", ":"))},
        {"after": mixed[2]["values"]},
    ]
    check_history()
    native = Path("native.json")
    native.write_text(json.dumps(result["proposal"]))
    for _ in range(2):
        receipt = browser.post(
            api + "/datasets/lance/commit",
            headers=headers,
            json=result["proposal"],
            timeout=60,
        )
        receipt.raise_for_status()
        assert receipt.json()["request_id"] == result["proposal"]["request_id"]
    check_publication(receipt.json()["commit"], native, [9, 12, 9007199254740993])
    check_table(parent["rev"], "train", len(expected) - 1, [3, appended, 9])

    def indexed_commit(proposal):
        request = Path(proposal["request_id"] + ".json")
        request.write_text(json.dumps(proposal))
        commit = publish(api, token, request)
        assert publish(api, token, request) == commit
        git("fetch", "-q", remote, "survey")
        assert git("rev-list", "--parents", "-n1", "FETCH_HEAD").split() == [
            commit,
            expected[0],
        ]
        assert not git(
            "diff", "--name-only", expected[0], commit, "--", "vectors.lance/_indices"
        )
        expected.insert(0, commit)
        check_history()
        table = open_table(commit, "indexed")
        assert table.version == int(proposal["table_version"]) + 1
        assert {i["name"] for i in table.list_indices()} == {"id_idx", "vector_idx"}
        assert table.to_table(filter="id=0 OR id=1").num_rows == 0
        assert table.to_table(filter="id=1000").num_rows == 1
        nearest = table.to_table(
            nearest={"column": "vector", "q": [-9.0, 1.0], "k": 1, "nprobes": 2}
        )
        assert nearest["id"][0].as_py() == 1000
        return table

    selected = {"rev": expected[0], "config": "default", "split": "indexed"}
    response = browser.post(
        api + "/datasets/lance/preview",
        headers=headers,
        json={
            "parent": selected,
            "branch": "refs/heads/survey",
            "table_version": str(vectors.version),
            "changes": [
                {"op": "update", "row_idx": 0, "values": '{"id":1000,"vector":[-9,1]}'},
                {"op": "delete", "row_idx": 1},
                {
                    "op": "append",
                    "values": '{"id":2000,"vector":[-20,1],"description":"new"}',
                },
            ],
        },
        timeout=35,
    )
    response.raise_for_status()
    check_history()
    proposal = response.json()["proposal"]
    # A staged index segment must never replace metadata from the pinned parent.
    extra = {
        **proposal,
        "files": {**proposal["files"], "_indices/unknown/index.idx": "AAAA"},
    }
    assert browser.post(
        api + "/datasets/lance/commit", headers=headers, json=extra
    ).status_code in (400, 422)
    indexed = indexed_commit(proposal)
    assert indexed.count_rows() == 512
    assert open_table(selected["rev"], "indexed").to_table(filter="id=0").num_rows == 1

    nearest = api + "/datasets/lance/nearest"
    target = {**selected, "rev": expected[0]}
    query = {
        "target": target,
        "field": "vector",
        "key": "id",
        "vector": [-9, 1],
        "k": 2,
    }
    ranked = browser.post(nearest, headers=headers, json=query, timeout=35)
    ranked.raise_for_status()
    assert "no-store" in ranked.headers["Cache-Control"]
    result = ranked.json()
    assert result["base"] is None
    assert result["head"]["commit"] == target["rev"]
    ranking = result["head"]["ranking"]
    assert ranking["metric"] == "l2"
    assert ranking["indexed_fragments"] < ranking["fragments"]
    assert ranking["hits"][0] == {"key": "1000", "distance": 0, "row_idx": None}
    for invalid in [
        {"vector": [1]},
        {"base": "survey"},
        {"base": selected["rev"], "key": "description"},
    ]:
        response = browser.post(nearest, headers=headers, json={**query, **invalid})
        assert response.status_code == 400, response.status_code

    git("push", "-q", remote, selected["rev"] + ":refs/heads/baseline")
    pull = browser.post(
        api + "/pulls",
        headers=headers,
        json={
            "request_id": str(uuid.uuid4()),
            "title": "Review indexed retrieval",
            "body": "",
            "base_ref": "refs/heads/baseline",
            "head_ref": "refs/heads/survey",
        },
    )
    pull.raise_for_status()
    with sync_playwright() as playwright:
        client = playwright.chromium.launch()
        context = client.new_context()
        name, value = config["cookie"].split("=", 1)
        context.add_cookies([{"name": name, "value": value, "url": origin}])
        page = context.new_page()
        page.goto(origin + "/team/private/pull/" + str(pull.json()["number"]))
        page.get_by_text("Dataset changes", exact=True).click()
        page.get_by_role("combobox", name="Compare dataset split").click()
        page.get_by_role("option", name="default / indexed").click()
        page.get_by_text("Compare retrieval", exact=True).click()
        page.get_by_label("Base row number").fill("1")
        page.get_by_label("Top results").fill("2")
        page.get_by_label("Required result").fill("0")
        with page.expect_response(lambda r: r.url.rstrip("?") == nearest) as response:
            page.get_by_role("button", name="Compare rankings").click()
        assert response.value.status == 200, response.value.status
        report = response.value.json()
        assert report["base"]["commit"] == selected["rev"]
        assert report["head"]["commit"] == target["rev"]
        assert [h["key"] for h in report["base"]["ranking"]["hits"]] == ["0", "1"]
        assert [h["key"] for h in report["head"]["ranking"]["hits"]] == ["2", "3"]
        page.get_by_text("Required result dropped out · 0").wait_for()
        page.get_by_role("link", name="Open 2 at rank 1").click()
        page.get_by_label("Row 1", exact=True).wait_for()
        assert target["rev"] in page.url
        client.close()
    check_history()

    def append_indexed(value, description):
        request = Path(str(uuid.uuid4()) + ".json")
        stage(
            api,
            token,
            "survey",
            expected[0],
            "default",
            "indexed",
            lambda t: t.add(
                [{"id": value, "vector": [-50.0, 1.0], "description": description}]
            ),
            request,
            checkout=checkout,
        )
        check_history()
        return json.loads(request.read_bytes())

    # Incompressible input forces a fragment larger than the entire inline budget.
    content = base64.b64encode(random.Random(17).randbytes(6 << 20)).decode()
    large = append_indexed(3000, content)
    path, ref = next((k, v) for k, v in large["files"].items() if isinstance(v, dict))
    assert ref["size"] > 4 << 20
    for bad in [
        {"sha256": "0" * 64, "size": ref["size"]},
        {**ref, "size": ref["size"] + 1},
        {**ref, "size": (1 << 30) + 1},
    ]:
        invalid = {**large, "files": {**large["files"], path: bad}}
        response = browser.post(
            api + "/datasets/lance/commit", headers=headers, json=invalid
        )
        assert response.status_code in (400, 422, 503), response.status_code
    check_history()
    published = indexed_commit(large)
    pointer = git("show", expected[0] + ":vectors.lance/" + path)
    assert "oid sha256:" + ref["sha256"] in pointer
    assert path.split("/")[-1] in git(
        "show", expected[0] + ":vectors.lance/data/.gitattributes"
    )
    assert published.to_table(filter="id=3000")["description"][0].as_py() == content
    # Reopening a fetched parent must hydrate the LFS content before another edit.
    assert indexed_commit(append_indexed(4000, "later")).count_rows() == 514
    print(
        "Verified indexed edits, staged LFS, replay and parent hydration", ref["size"]
    )
    blocked = prepare(lambda table: table.add([{"id": 6}]))
    browser.put(
        api + "/settings/branch-protections",
        headers={"x-crab-repository-id": config["repository"]},
        json={
            "expected_version": 0,
            "rules": [{"branch": "survey", "required_approvals": 1}],
        },
    ).raise_for_status()
    assert submit(blocked) in (403, 422)
    browser.delete(origin + "/api/git-token").raise_for_status()
    assert submit(success) == 401
    check_history()
    print(
        "Verified atomic append/update/delete, concurrent publication, replay and policy"
    )


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("The qualification requires Python assertions")
    run(json.load(sys.stdin))
