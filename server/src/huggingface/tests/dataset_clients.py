import base64
import gzip
import hashlib
import io
import json
import os
import subprocess
import sys
import time
from pathlib import Path
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import Request, urlopen

import pyarrow.parquet as pq
from datasets import Dataset, DatasetDict, load_dataset
from huggingface_hub import CommitOperationAdd, HfApi

api = HfApi()
endpoint = os.environ["HF_ENDPOINT"].rstrip("/")
headers = {"Authorization": "Bearer " + os.environ["HF_TOKEN"]}
name = "alice/reviews"
commit = Path(sys.argv[2]) / "revision"
if sys.argv[1] == "push":
    result = DatasetDict({
        "train": Dataset.from_dict({"id": [1, 2]}),
        "test": Dataset.from_dict({"id": [3, 4]}),
    }).push_to_hub(name, private=True)
    commit.write_text(result.oid)
    api.create_repo("alice/published", repo_type="dataset", private=True)
    api.upload_file(
        repo_id="alice/published", repo_type="dataset", path_in_repo="README.md",
        path_or_fileobj=b"# Original documentation\n",
    )
    api.create_repo("alice/typed", repo_type="dataset", private=True)
    card = b"""---
language: [en, fr]
license: mit
task_categories: [text-classification]
size_categories: [n<1K]
configs:
- config_name: default
  data_files:
  - split: train
    path: [first.csv.gz, last.csv.gz]
  sep: ';'
  features:
  - name: id
    dtype: int32
  - name: text
    dtype: string
  - name: label
    dtype:
      class_label:
        names:
          '0': neg
          '1': pos
---
"""
    files = {
        "README.md": card,
        "first.csv.gz": gzip.compress(b"id;text;label\n8;red apple;pos\n"),
        "last.csv.gz": gzip.compress(b"id;text;label\n21;green pear;neg\n"),
        "default/train/0000.parquet": b"source file at the conversion path",
    }
    typed = api.create_commit(
        repo_id="alice/typed",
        repo_type="dataset",
        operations=[
            CommitOperationAdd(path_in_repo=path, path_or_fileobj=body)
            for path, body in files.items()
        ],
        commit_message="Add typed shards",
    )
    (commit.parent / "typed").write_text(typed.oid)
    # Keep the same counts and range while reversing each ID's meaning.
    api.create_branch("alice/typed", repo_type="dataset", branch="other-labels")
    api.upload_file(
        repo_id="alice/typed", repo_type="dataset", revision="other-labels",
        path_in_repo="README.md",
        path_or_fileobj=card.replace(b"'0': neg", b"'0': pos").replace(b"'1': pos", b"'1': neg"),
    )
    api.create_repo("alice/edits", repo_type="dataset", private=True)
    row = (b'{"label":"before","id":9007199254740993,"photo":"img.png",'
           b'"messages":[{"role":"user","content":"Describe the image"}]}\n')
    image = base64.b64decode(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
    )
    api.create_commit(
        repo_id="alice/edits",
        repo_type="dataset",
        operations=[
            CommitOperationAdd(path_in_repo="train.jsonl", path_or_fileobj=row),
            CommitOperationAdd(path_in_repo="img.png", path_or_fileobj=image),
        ],
        commit_message="Add review example and its image",
    )
elif sys.argv[1] == "viewer":
    revision = (commit.parent / "typed").read_text()
    results = list(api.list_datasets(language="fr", filter="license:mit",
                                     task_categories="text-classification", limit=1))
    assert [(item.id, item.sha) for item in results] == [("alice/typed", revision)]
    assert "language:fr" in results[0].tags
    assert not list(api.list_datasets(language="fr", filter="license:apache-2.0"))
    assert not list(api.list_datasets(language="fr", token=False))

    def viewer(route, **params):
        query = urlencode(dict(dataset="alice/typed", revision=revision, **params))
        request = Request(endpoint + "/" + route + "?" + query, headers=headers)
        with urlopen(request, timeout=30) as response:
            assert response.headers["X-Crab-Commit"] == revision
            return json.load(response)

    split = dict(config="default", split="train")
    deadline = time.monotonic() + 60
    while True:
        listing = viewer("parquet")
        assert not listing["failed"], listing
        if not listing["pending"]:
            break
        assert time.monotonic() < deadline, listing
        time.sleep(0.25)
    refs = api.list_repo_refs("alice/typed", repo_type="dataset")
    [conversion] = refs.converts
    assert conversion.ref == "refs/convert/parquet" and conversion.target_commit == revision
    [file] = listing["parquet_files"]
    assert file["url"].startswith(endpoint + "/datasets/alice/typed/resolve/")
    paths = api.list_repo_files("alice/typed", repo_type="dataset", revision=conversion.ref)
    assert paths == ["default/train/0000.parquet"]
    hub = endpoint + "/api/datasets/alice/typed/parquet/default/train?revision=main"
    with urlopen(Request(hub, headers=headers), timeout=30) as response:
        assert json.load(response) == [file["url"]]
    with urlopen(Request(file["url"], headers=headers), timeout=30) as response:
        assert response.headers["X-Repo-Commit"] == revision
        content = response.read()
        assert len(content) == file["size"]
        assert response.headers["ETag"] == '"' + hashlib.sha256(content).hexdigest() + '"'
    table = pq.read_table(io.BytesIO(content))
    (commit.parent / "pinned-url").write_text(file["url"])
    expected = [
        {"id": 8, "text": "red apple", "label": 1},
        {"id": 21, "text": "green pear", "label": 0},
    ]
    original = load_dataset("alice/typed", name="default", split="train",
                            revision=revision, streaming=True)
    assert list(original) == table.to_pylist() == expected
    assert original.features["id"].dtype == str(table.schema.field("id").type) == "int32"
    assert viewer("is-valid", **split)["filter"]
    assert viewer("splits")["splits"][0]["split"] == "train"
    info = viewer("info", config="default")["dataset_info"]
    assert info["features"]["id"]["dtype"] == "int32"
    assert info["features"]["label"] == {"names": ["neg", "pos"], "_type": "ClassLabel"}
    assert viewer("size")["size"]["dataset"]["num_rows"] == 2
    assert viewer("croissant")["recordSet"]
    assert [item["row"] for item in viewer("first-rows", **split)["rows"]] == expected
    assert viewer("rows", offset=1, length=1, **split)["rows"][0]["row"] == expected[1]
    assert viewer("search", query="pear", **split)["num_rows_total"] == 1
    filtered = viewer("filter", where="id > 8", orderby="id DESC", **split)
    assert [item["row"] for item in filtered["rows"]] == expected[1:]
    assert viewer("statistics", **split)["num_examples"] == 2
    try:
        urlopen(file["url"], timeout=30)
    except HTTPError as error:
        assert error.code in (401, 404)
    else:
        raise AssertionError("private conversion was readable anonymously")
elif sys.argv[1] == "stream":
    # Run the browser download in a materialized checkout without Hub credentials.
    yaml = (commit.parent / "dataset-quality.yml").read_text()
    script = "\n".join(line[10:] for line in yaml.split("run: |\n")[1].splitlines())
    checkout = commit.parent / "checkout"
    checkout.mkdir()
    for path in api.list_repo_files(name, repo_type="dataset", revision=commit.read_text()):
        if path == "README.md" or path.endswith(".parquet"):
            source = api.hf_hub_download(name, path, repo_type="dataset", revision=commit.read_text())
            (checkout / path).parent.mkdir(parents=True, exist_ok=True)
            (checkout / path).write_bytes(Path(source).read_bytes())

    def check():
        return subprocess.run(["sh", "-e", "-c", script], cwd=checkout,
                              env={"PATH": os.environ["PATH"], "GITHUB_SHA": commit.read_text(),
                                   "HOME": os.environ["HOME"], "HF_HUB_OFFLINE": "1"},
                              capture_output=True, text=True)

    passed = check()
    assert passed.returncode == 0, passed.stderr
    assert json.loads(passed.stdout)["rows"] == 2
    shard = next(checkout.glob("data/test*.parquet"))
    extra = shard.with_name("test-extra.parquet")
    extra.write_bytes(shard.read_bytes())
    failed = check()
    assert failed.returncode and "Split membership" in failed.stderr, failed.stderr
    extra.unlink()
    from datasets import ClassLabel, Features
    Dataset.from_dict({"id": [3, 4]}, features=Features({"id": ClassLabel(num_classes=5)})).to_parquet(shard)
    failed = check()
    assert failed.returncode and "class labels changed" in failed.stderr, failed.stderr
    # Advance the branch after the browser has used the original conversion.
    old = (commit.parent / "typed").read_text()
    updated = api.upload_file(
        repo_id="alice/typed", repo_type="dataset", path_in_repo="last.csv.gz",
        path_or_fileobj=gzip.compress(b"id;text;label\n22;orange;neg\n"),
    )
    assert updated.oid != old
    url = (commit.parent / "pinned-url").read_text()
    with urlopen(Request(url, headers={**headers, "Range": "bytes=0-3"}), timeout=30) as response:
        assert response.status == 206 and response.read() == b"PAR1"
        assert response.headers["X-Repo-Commit"] == old
    data = load_dataset(name, name="default", split="test", revision=commit.read_text(), streaming=True)
    assert list(data) == [{"id": 3}, {"id": 4}]
    published = api.dataset_info("alice/published")
    assert published.private and published.sha
    for split in ("train", "test"):
        rows = load_dataset(
            "alice/published", name="default", split=split,
            revision=published.sha, streaming=True,
        )
        assert list(rows) == [{"text": "wizard " + split}]
else:
    raise ValueError(f"Unknown dataset qualification phase {sys.argv[1]}")
