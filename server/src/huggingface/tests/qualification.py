"""Exercise unchanged Hub clients through the HTTPS process test."""

import hashlib
import io
import json
import os
import random
import subprocess
import sys
import time
from importlib.metadata import version
from pathlib import Path

from huggingface_hub import CommitOperationAdd, CommitOperationCopy, HfApi, hf_hub_download


def digest(path):
    with Path(path).open("rb") as body:
        return hashlib.file_digest(body, "sha256").digest()


def download(repo, name, kind="model"):
    return Path(hf_hub_download(repo, name, repo_type=kind, force_download=True))


def legacy(api, owner, work):
    assert version("huggingface_hub") == "1.19.0"
    repo = f"{owner}/legacy"
    source = work / "legacy.bin"
    source.write_bytes(random.Random(7).randbytes(2 * 1024 * 1024))
    api.create_repo(repo, private=True)
    api.upload_file(repo_id=repo, path_in_repo=source.name, path_or_fileobj=source)
    [entry] = api.get_paths_info(repo, [source.name])
    assert entry.xet_hash, "1.19 negotiated Xet through Git LFS batch"
    assert digest(download(repo, source.name)) == digest(source)
    [branch] = api.list_repo_refs(repo).branches
    assert api.list_repo_commits(repo)[0].commit_id == branch.target_commit


def proactive_refresh(repo, filename, work):
    from hf_xet import XetFileInfo, XetSession
    from huggingface_hub import get_hf_file_metadata, hf_hub_url
    from huggingface_hub.utils import build_hf_headers
    from huggingface_hub.utils._xet import refresh_xet_connection_info

    metadata = get_hf_file_metadata(hf_hub_url(repo, filename))
    file = metadata.xet_file_data
    assert file and metadata.size
    headers = build_hf_headers()
    connection = refresh_xet_connection_info(file_data=file, headers=headers)
    target = work / "refreshed-xet-download"
    # The starting grant cannot authorize a CAS request. A complete download
    # requires hf_xet to use the Hub refresh endpoint before reconstruction.
    session = XetSession()
    with session.new_file_download_group(
        endpoint=connection.endpoint,
        token="refresh-required",
        token_expiry_unix_secs=int(time.time()) + 10,
        token_refresh_url=file.refresh_route,
        token_refresh_headers=headers,
    ) as group:
        group.start_download_file(XetFileInfo(file.file_hash, metadata.size), str(target))
    assert digest(target) == digest(download(repo, filename))
    target.unlink()
    print("Xet proactive grant refresh passed", flush=True)


def applications(api, owner, work):
    from datasets import Dataset, load_dataset
    import torch
    from transformers import AutoModel, BertConfig, BertModel

    assert version("huggingface_hub") == "2.6.0"
    assert version("datasets") == "5.2.0"
    assert version("transformers") == "5.27.0"
    assert version("torch").split("+", 1)[0] == "2.15.0"
    torch.set_num_threads(1)
    torch.manual_seed(17)
    model = BertModel(BertConfig(vocab_size=4096, hidden_size=128,
        num_hidden_layers=2, num_attention_heads=4, intermediate_size=256)).eval()
    repo = f"{owner}/checkpoint"
    model.push_to_hub(repo, private=True, max_shard_size="1MB")
    weight = next(entry for entry in api.list_repo_tree(repo) if getattr(entry, "xet_hash", None))
    proactive_refresh(repo, weight.path, work)
    loaded = AutoModel.from_pretrained(repo).eval()
    tokens = torch.tensor([[1, 3, 5, 7]])
    with torch.inference_mode():
        assert torch.equal(model(tokens).last_hidden_state, loaded(tokens).last_hidden_state)

    name = f"{owner}/parquet"
    Dataset.from_dict({"id": [11, 22]}).push_to_hub(name, private=True)
    assert list(load_dataset(name, split="train")["id"]) == [11, 22]
    assert [row["id"] for row in load_dataset(name, split="train", streaming=True)] == [11, 22]
    assert any(getattr(entry, "xet_hash", None) for entry in api.list_repo_tree(name, repo_type="dataset", recursive=True))

    data = random.Random(18).randbytes(2 * 1024 * 1024)
    api.upload_file(repo_id=repo, path_in_repo="buffer.bin", path_or_fileobj=io.BytesIO(data))
    [entry] = api.get_paths_info(repo, ["buffer.bin"])
    assert entry.lfs.sha256 == hashlib.sha256(data).hexdigest()
    assert download(repo, "buffer.bin").read_bytes() == data
    api.upload_file(repo_id=repo, path_in_repo="buffer.bin", path_or_fileobj=io.BytesIO(data))

    head = api.repo_info(repo).sha
    tag = "qualify/https"
    api.create_tag(repo, tag=tag, tag_message="Qualified checkpoint")
    [tag_ref] = api.list_repo_refs(repo).tags
    assert tag_ref.name == tag and tag_ref.target_commit == head
    assert api.list_repo_commits(repo, revision=tag, formatted=True)[0].commit_id == head
    api.delete_tag(repo, tag=tag)
    assert not api.list_repo_refs(repo).tags

    api.create_commit(repo, [CommitOperationCopy("buffer.bin", "copied.bin")],
                      commit_message="Copy verified LFS object")
    assert download(repo, "copied.bin").read_bytes() == data
    target = f"{owner}/legacy"
    api.create_commit(target, [CommitOperationCopy("config.json", "copied.json",
                                                  src_repo_id=repo, src_repo_type="model")],
                      commit_message="Copy regular file across repositories")
    assert digest(download(target, "copied.json")) == digest(download(repo, "config.json"))
    print("Pinned Hub refs, history, tag lifecycle and copies passed", flush=True)


def dedup_source():
    # Rust uses the same 512 KiB prefix to probe a known chunk across replicas.
    prefix = b"".join(hashlib.sha256(index.to_bytes(4, "little")).digest() for index in range(16384))
    return prefix + random.Random(972).randbytes(16 * 1024**2 - len(prefix))


def dedup_seed(api, owner, work):
    repo = f"{owner}/chunk-dedup"
    source = work / "dedup-seed.bin"
    source.write_bytes(dedup_source())
    api.upload_file(repo_id=repo, path_in_repo="seed.bin", path_or_fileobj=source)
    [entry] = api.get_paths_info(repo, ["seed.bin"])
    assert entry.xet_hash, "seed must publish Crab Xet content"


def dedup_reuse(api, owner, work):
    repo = f"{owner}/chunk-dedup"
    source = work / "dedup-revised.bin"
    source.write_bytes(dedup_source() + random.Random(973).randbytes(1024**2))
    api.upload_file(repo_id=repo, path_in_repo="revised.bin", path_or_fileobj=source)
    assert digest(download(repo, "revised.bin")) == digest(source)


def folder_resume(api, owner, work, seed, fresh_cache):
    name = "folder-fresh" if fresh_cache else "folder-original"
    repo = f"{owner}/{name}"
    folder = work / name
    folder.mkdir()
    rng = random.Random(seed)
    metadata = folder / "metadata"
    metadata.mkdir()
    for index in range(256):
        (metadata / f"{index:03d}.json").write_bytes(
            json.dumps({"index": index}).encode()
        )
    payload = folder / "weights.bin"
    payload.write_bytes(rng.randbytes(8 * 1024**2))
    api.create_repo(repo, private=True)
    api.upload_folder(repo_id=repo, folder_path=folder, allow_patterns="metadata/0*.json")
    # Preupload without publishing a ref leaves the same durable Xet state
    # as a client interrupted between upload and commit.
    api.preupload_lfs_files(repo, [CommitOperationAdd(payload.name, payload)])
    assert payload.name not in api.list_repo_files(repo)
    environment = os.environ.copy()
    if fresh_cache:
        environment["HF_HOME"] = str(work / f"{name}-cache")
        environment["HF_XET_CACHE"] = str(work / f"{name}-xet")
    command = [sys.executable, "-I", "-m", "huggingface_hub.cli.hf",
               "upload", repo, str(folder)]
    subprocess.run(command, check=True, stdout=subprocess.DEVNULL, env=environment, timeout=180)
    expected = {f"metadata/{index:03d}.json" for index in range(256)} | {payload.name}
    assert expected <= set(api.list_repo_files(repo))
    assert digest(download(repo, payload.name)) == digest(payload)
    head = api.repo_info(repo).sha
    subprocess.run(command, check=True, stdout=subprocess.DEVNULL, env=environment, timeout=180)
    assert api.repo_info(repo).sha == head
    print(f"Hub folder resume {name} verified 256 files and skipped a repeated commit", flush=True)


def large(api, owner, work):
    from concurrent.futures import ThreadPoolExecutor
    from threading import Barrier

    import httpx2
    import pyarrow as pa
    import pyarrow.parquet as pq
    from huggingface_hub.errors import HfHubHTTPError
    from safetensors import safe_open

    size = 2 * 1024**3 + 65536
    block = 8 * 1024**2
    ready = Barrier(2, timeout=180)

    def transfer(name, kind, filename, seed):
        source = work / Path(filename).name
        rng = random.Random(seed)
        if kind == "dataset":
            schema = pa.schema([("payload", pa.binary())])
            with pq.ParquetWriter(source, schema, compression=None) as writer:
                for start in range(0, size, block):
                    payload = rng.randbytes(min(block, size - start))
                    writer.write_table(pa.table({"payload": [payload]}, schema=schema))
        else:
            header = json.dumps({
                "payload": {"dtype": "U8", "shape": [size], "data_offsets": [0, size]},
            }).encode()
            header = header.ljust((len(header) + 7) // 8 * 8, b" ")
            with source.open("wb") as out:
                out.write(len(header).to_bytes(8, "little"))
                out.write(header)
                for start in range(0, size, block):
                    out.write(rng.randbytes(min(block, size - start)))
        repo = f"{owner}/{name}"
        ready.wait()
        for attempt in range(4):
            try:
                addition = CommitOperationAdd(path_in_repo=filename, path_or_fileobj=source)
                print(f"Hub load {kind} upload", flush=True)
                api.preupload_lfs_files(repo, [addition], repo_type=kind)
                print(f"Hub load {kind} rebuild", flush=True)
                api.create_commit(repo, operations=[addition], repo_type=kind,
                                  commit_message=f"Upload {filename}")
                break
            except (ConnectionError, httpx2.TransportError, HfHubHTTPError, RuntimeError) as error:
                if isinstance(error, HfHubHTTPError) and error.response.status_code not in (408, 429, 500, 502, 503, 504):
                    raise
                if isinstance(error, RuntimeError) and not any(
                    status in str(error).lower() for status in ("connection", "timed out", "502", "503", "504")
                ):
                    raise
                if attempt == 3:
                    raise
                print(f"{kind}: retrying interrupted upload ({type(error).__name__})", flush=True)
                time.sleep(2 ** attempt)
        [entry] = api.get_paths_info(repo, [filename], repo_type=kind)
        assert entry.size > 2 * 1024**3 and entry.xet_hash
        print(f"Hub load {kind} download", flush=True)
        downloaded = download(repo, filename, kind)
        print(f"Hub load {kind} verify", flush=True)
        expected = digest(source)
        assert digest(downloaded) == expected
        if kind == "dataset":
            assert pq.ParquetFile(downloaded).metadata.num_rows == (size + block - 1) // block
        else:
            with safe_open(downloaded, framework="pt") as checkpoint:
                assert checkpoint.get_slice("payload").get_shape() == [size]
        print(f"{kind}: verified {entry.size} bytes through Xet (SHA-256 {expected.hex()})", flush=True)
        source.unlink()
        downloaded.resolve().unlink()

    with ThreadPoolExecutor(max_workers=4) as workers:
        model = workers.submit(transfer, "large-checkpoint", "model", "checkpoint.safetensors", 831)
        dataset = workers.submit(transfer, "large-parquet", "dataset", "data/train.parquet", 832)
        original = workers.submit(folder_resume, HfApi(), owner, work, 833, False)
        fresh = workers.submit(folder_resume, HfApi(), owner, work, 834, True)
        model.result()
        dataset.result()
        original.result()
        fresh.result()


if __name__ == "__main__":
    phase, owner, work = sys.argv[1:]
    assert version("hf_xet") == "1.8.2"
    assert os.environ["HF_ENDPOINT"].startswith("https://localhost:")
    phases = {"legacy": legacy, "applications": applications, "large": large,
              "dedup-seed": dedup_seed, "dedup-reuse": dedup_reuse}
    phases[phase](HfApi(), owner, Path(work))
