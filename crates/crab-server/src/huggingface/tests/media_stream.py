"""Loopback only. Cross-check a private, pinned multi-shard split with stock clients."""
import base64
import io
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
