"""Loopback only. Cross-check a private, pinned multi-shard split with stock clients."""
import base64
import io
import json
import os
import sys
import wave
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from datasets import Dataset, load_dataset
from huggingface_hub import CommitOperationAdd, HfApi

api = HfApi()
repo = "alice/multimodal"
count = 100_003
start = 9_007_199_254_740_992
revision = Path(sys.argv[2]) / "revision"
image = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
)
sound = io.BytesIO()
with wave.open(sound, "wb") as wav:
    wav.setparams((1, 2, 8000, 0, "NONE", "not compressed"))
    wav.writeframes(bytes(16000))

if sys.argv[1] == "push":
    split = Dataset.from_dict({
        "id": list(range(start, start + count)),
        "photo": ["pixel.png"] * count,
        "audio": ["sample.wav"] * count,
    })
    split.push_to_hub(repo, private=True, split="train", num_shards=4)
    result = api.create_commit(
        repo_id=repo,
        repo_type="dataset",
        operations=[
            CommitOperationAdd(path_in_repo="pixel.png", path_or_fileobj=image),
            CommitOperationAdd(path_in_repo="sample.wav", path_or_fileobj=sound.getvalue()),
        ],
        commit_message="Attach image and audio fixtures",
    )
    revision.write_text(result.oid)
    # Publish a second view of the same shards with a logical field rename.
    paths = api.list_repo_files(repo, repo_type="dataset", revision=result.oid)
    shards = [{"path": p} for p in sorted(paths) if p.endswith(".parquet")]
    inventory = {
        "crab-datasets.json": {"version": 2, "configurations": [{"name": "default", "splits": [
            {"name": "train", "format": "parquet", "schema": "schema.json", "inventory": "inventory.json"}
        ]}]},
        "schema.json": {"version": 1, "fields": [
            {"id": 1, "name": "record_id", "type": "int64", "nullable": True, "source": ["id"]},
            {"id": 2, "name": "image", "type": "utf8", "nullable": True, "source": ["photo"]},
        ]},
        "inventory.json": {"version": 1, "pages": ["page.json"]},
        "page.json": {"version": 1, "shards": shards},
    }
    api.create_branch(repo, repo_type="dataset", branch="inventory")
    view = api.create_commit(repo_id=repo, repo_type="dataset", revision="inventory",
                             commit_message="Expose a logical projection",
                             operations=[CommitOperationAdd(path_in_repo=p, path_or_fileobj=json.dumps(v).encode())
                                         for p, v in inventory.items()])
    (revision.parent / "inventory").write_text(view.oid)
elif sys.argv[1] == "stream":
    pinned = revision.read_text()
    paths = api.list_repo_files(repo, repo_type="dataset", revision=pinned)
    shards = sorted(path for path in paths if path.endswith(".parquet"))
    assert len(shards) == 4
    # Moving the branch must not change the pinned stream or media.
    change = api.upload_file(
        repo_id=repo, repo_type="dataset", path_in_repo="sample.wav",
        path_or_fileobj=b"replaced on main",
    )
    assert change.oid != pinned
    view = (revision.parent / "inventory").read_text()
    url = (os.environ["HF_ENDPOINT"].rstrip("/") + "/rows?dataset=" + repo +
           f"&config=default&split=train&offset={count-1}&length=1&revision={view}")
    with urlopen(Request(url, headers={"Authorization": "Bearer " + os.environ["HF_TOKEN"]}), timeout=30) as response:
        assert response.headers["X-Crab-Commit"] == view
        page = json.load(response)
        assert page["num_rows_total"] == count
        assert page["rows"][0]["row"] == {"record_id": start + count - 1, "image": "pixel.png"}
    for operation, parameters, expected in [
        ("search", f"query=PIXEL&offset={count-1}", count),
        ("filter", f"where=record_id%20%3E%20{start+count-2}", 1),
    ]:
        url = (os.environ["HF_ENDPOINT"].rstrip("/") + "/" + operation + "?dataset=" + repo +
               f"&config=default&split=train&length=1&revision={view}&" + parameters)
        with urlopen(Request(url, headers={"Authorization": "Bearer " + os.environ["HF_TOKEN"]}), timeout=30) as response:
            page = json.load(response)
            assert page["num_rows_total"] == expected
            assert page["rows"][0]["row_idx"] == count - 1
    url = (os.environ["HF_ENDPOINT"].rstrip("/") + "/filter?dataset=" + repo +
           f"&config=default&split=train&orderby=record_id%20DESC&length=1&revision={view}")
    try:
        urlopen(Request(url, headers={"Authorization": "Bearer " + os.environ["HF_TOKEN"]}), timeout=30)
    except HTTPError as error:
        assert error.code == 422 and error.headers["X-Error-Code"] == "TooBigContentError"
    else:
        raise AssertionError("Oversized sort returned a partial result")
    base = os.environ["HF_ENDPOINT"].rstrip("/") + "/datasets/" + repo + "/resolve/" + pinned + "/"
    for path, prefix in [(s, b"PAR1") for s in shards] + [
        ("pixel.png", image[:8]), ("sample.wav", sound.getvalue()[:44])
    ]:
        url = base + path
        headers = {"Range": "bytes=0-" + str(len(prefix)-1)}
        try:
            urlopen(Request(url, headers=headers), timeout=30)
        except HTTPError as error:
            assert error.code in (401, 404)
        else:
            raise AssertionError("Private media or shard accessible without sign-in")
        headers["Authorization"] = "Bearer " + os.environ["HF_TOKEN"]
        with urlopen(Request(url, headers=headers), timeout=30) as response:
            assert response.status == 206
            assert response.headers["X-Repo-Commit"] == pinned
            assert response.read() == prefix
    data = load_dataset(repo, name="default", revision=pinned, split="train", streaming=True)
    received = 0
    for row in data:
        assert row == {"id": start + received, "photo": "pixel.png", "audio": "sample.wav"}
        received += 1
    assert received == count
else:
    raise ValueError("Unsupported scale phase")
