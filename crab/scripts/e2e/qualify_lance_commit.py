"""Exercise coordinated LanceDB writes against private Git, HTTP and S3."""

import base64
import json
import os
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

    def check_table(commit, split, version, ids):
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
