"""Drives the real Hugging Face Hub clients against Crab's Hub listener.

`hub_clients.rs` runs each phase in its own process, as separate client runs
would, with HF_ENDPOINT, HF_TOKEN and HF_HOME set. A phase exits non-zero on
the first difference between what the clients see and what they wrote.
"""

import hashlib
import io
import os
import random
import subprocess
import sys
from pathlib import Path

import hf_xet  # noqa: F401  Uploads and downloads must take the Xet path.
from huggingface_hub import (
    CommitOperationAdd,
    CommitOperationCopy,
    CommitOperationDelete,
    HfApi,
    HfFileSystem,
    hf_hub_download,
    snapshot_download,
)
from huggingface_hub.errors import (
    EntryNotFoundError,
    RepositoryNotFoundError,
    RevisionNotFoundError,
)

REPO = "alice/model"
MIB = 1024 * 1024


def content(seed: int, size: int) -> bytes:
    return random.Random(seed).randbytes(size)


SMALL = b'{"hidden_size": 8}\n'
WEIGHTS = content(1, 3 * MIB)
SHARD = content(2, 2 * MIB + 7)
BIG = content(3, 9 * MIB + 123)
CLI_BLOB = content(4, 1536 * 1024)
# Small, but bound for a path that holds a Git LFS file.
LFS_NEW = content(5, 600 * 1024 + 9)

# What the branch holds after the upload phase.
UPLOADED = {
    "config.json": SMALL,
    "weights/model.bin": WEIGHTS,
    "README.md": b"# Model\n",
    "data/a.bin": SHARD,
    "data/b.bin": WEIGHTS,
    "big.bin": BIG,
    "cli/notes.txt": b"from the CLI\n",
    "cli/blob.bin": CLI_BLOB,
}
# The reupload phase adds known content at a new path, and the lfs phase
# replaces the Git LFS file the test pushed with Git.
FINAL = {**UPLOADED, "copies/model.bin": WEIGHTS, "lfs/model.bin": LFS_NEW}


def files(paths) -> list:
    """The paths that are not the attribute files Crab uploads maintain."""
    return sorted(path for path in paths if not path.rsplit("/", 1)[-1] == ".gitattributes")


def write(path: Path, data: bytes) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return path


def check(actual, expected, what: str) -> None:
    if actual != expected:
        shown = lambda value: f"{len(value)} bytes" if isinstance(value, bytes) else repr(value)
        sys.exit(f"{what}: expected {shown(expected)}, got {shown(actual)}")


def upload(api: HfApi, work: Path) -> None:
    check(api.whoami()["name"], "alice", "whoami")
    url = api.create_repo(REPO)
    check(str(url), f"{os.environ['HF_ENDPOINT']}/{REPO}", "repository URL")
    check(str(api.create_repo(REPO, exist_ok=True)), str(url), "existing repository URL")

    api.upload_file(
        path_or_fileobj=SMALL,
        path_in_repo="config.json",
        repo_id=REPO,
        commit_message="Add config",
    )
    api.upload_file(
        path_or_fileobj=str(write(work / "weights.bin", WEIGHTS)),
        path_in_repo="weights/model.bin",
        repo_id=REPO,
        commit_message="Add weights",
    )
    folder = work / "folder"
    for path, data in {
        "README.md": b"# Model\n",
        "data/a.bin": SHARD,
        "data/b.bin": WEIGHTS,
        "data/nested/c.txt": b"c\n",
    }.items():
        write(folder / path, data)
    api.upload_folder(folder_path=folder, repo_id=REPO, commit_message="Add folder")
    # One commit can delete a folder and add a file read over Xet.
    api.create_commit(
        REPO,
        operations=[
            CommitOperationAdd("big.bin", str(write(work / "big.bin", BIG))),
            CommitOperationDelete("data/nested/"),
        ],
        commit_message="Add big, drop nested",
    )
    cli = work / "cli"
    write(cli / "notes.txt", b"from the CLI\n")
    write(cli / "blob.bin", CLI_BLOB)
    subprocess.run(
        [sys.executable, "-I", "-m", "huggingface_hub.cli.hf", "upload", REPO, str(cli), "cli",
         "--commit-message", "CLI upload"],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    check(files(api.list_repo_files(REPO)), sorted(UPLOADED), "files after upload")


def reupload(api: HfApi, work: Path) -> None:
    info = api.upload_file(
        path_or_fileobj=str(write(work / "copy.bin", WEIGHTS)),
        path_in_repo="copies/model.bin",
        repo_id=REPO,
        commit_message="Copy weights",
    )
    check(api.repo_info(REPO).sha, info.oid, "head after reupload")
    # An unchanged file makes no commit.
    unchanged = api.upload_file(
        path_or_fileobj=SMALL,
        path_in_repo="config.json",
        repo_id=REPO,
        commit_message="Nothing new",
    )
    check(unchanged.oid, info.oid, "head after an unchanged upload")
    same_weights = api.upload_file(
        path_or_fileobj=str(work / "copy.bin"),
        path_in_repo="weights/model.bin",
        repo_id=REPO,
        commit_message="Same Crab content",
    )
    check(same_weights.oid, info.oid, "head after an unchanged Crab upload")


def lfs(api: HfApi, work: Path) -> None:
    api.upload_file(
        path_or_fileobj=str(write(work / "lfs.bin", LFS_NEW)),
        path_in_repo="lfs/model.bin",
        repo_id=REPO,
        commit_message="Replace LFS weights",
    )
    [info] = api.get_paths_info(REPO, ["lfs/model.bin"])
    check(info.lfs and info.lfs.sha256, hashlib.sha256(LFS_NEW).hexdigest(), "LFS file SHA-256")
    check(info.xet_hash, None, "an LFS file's Xet hash")


def download(api: HfApi, work: Path) -> None:
    for path, data in FINAL.items():
        local = hf_hub_download(REPO, path, cache_dir=work / "cache")
        check(Path(local).read_bytes(), data, f"hf_hub_download {path}")
    snapshot = Path(snapshot_download(REPO, local_dir=work / "snapshot"))
    for path, data in FINAL.items():
        check((snapshot / path).read_bytes(), data, f"snapshot_download {path}")

    fs = HfFileSystem()
    check(fs.cat_file(f"{REPO}/config.json"), SMALL, "HfFileSystem cat_file")
    with fs.open(f"{REPO}/big.bin", "rb", block_size=MIB) as file:
        file.seek(4 * MIB + 3)
        check(file.read(MIB + 11), BIG[4 * MIB + 3 : 5 * MIB + 14], "HfFileSystem Crab range")
    with fs.open(f"{REPO}/lfs/model.bin", "rb", block_size=64 * 1024) as file:
        file.seek(70_000)
        check(file.read(100_000), LFS_NEW[70_000:170_000], "HfFileSystem LFS range")
    check(
        files(path.removeprefix(f"{REPO}/") for path in fs.find(REPO)),
        sorted(FINAL),
        "HfFileSystem find",
    )
    check(fs.info(f"{REPO}/data/a.bin")["size"], len(SHARD), "HfFileSystem info size")

    info = api.repo_info(REPO, files_metadata=True)
    siblings = {sibling.rfilename: sibling for sibling in info.siblings}
    sizes = {path: siblings[path].size for path in files(siblings)}
    check(sizes, {path: len(data) for path, data in FINAL.items()}, "repo_info sizes")
    lfs = siblings["lfs/model.bin"].lfs
    check(lfs and lfs.sha256, hashlib.sha256(LFS_NEW).hexdigest(), "repo_info LFS SHA-256")
    paths = api.get_paths_info(REPO, ["config.json", "weights", "missing"])
    check(sorted(path.path for path in paths), ["config.json", "weights"], "get_paths_info")
    check(api.file_exists(REPO, "missing.txt"), False, "file_exists")
    check(api.repo_exists("alice/missing"), False, "repo_exists")

    for call, error in [
        (lambda: hf_hub_download(REPO, "missing.txt", cache_dir=work / "cache"), EntryNotFoundError),
        (lambda: hf_hub_download(REPO, "config.json", revision="nope", cache_dir=work / "cache"),
         RevisionNotFoundError),
        (lambda: api.repo_info("alice/missing"), RepositoryNotFoundError),
    ]:
        try:
            call()
        except error:
            continue
        sys.exit(f"expected {error.__name__}")

    api.create_branch(REPO, branch="dev")
    api.upload_file(
        path_or_fileobj=b"dev only\n",
        path_in_repo="dev.txt",
        repo_id=REPO,
        revision="dev",
        commit_message="Dev file",
    )
    local = hf_hub_download(REPO, "dev.txt", revision="dev", cache_dir=work / "cache")
    check(Path(local).read_bytes(), b"dev only\n", "branch download")
    check(api.file_exists(REPO, "dev.txt"), False, "main after a dev commit")

    refs = api.list_repo_refs(REPO, include_pull_requests=True)
    branch = next(ref for ref in refs.branches if ref.name == "dev")
    check(branch.ref, "refs/heads/dev", "branch ref")
    history = api.list_repo_commits(REPO, revision="dev", formatted=True)
    check(history[0].commit_id, branch.target_commit, "history head")
    check(history[0].title, "Dev file", "history title")
    check(history[0].formatted_title, "Dev file", "formatted history title")

    api.create_tag(REPO, tag="lightweight", revision="dev")
    check(api.list_repo_refs(REPO, include_pull_requests=True).pull_requests, [], "pull request refs")
    lightweight = next(tag for tag in api.list_repo_refs(REPO).tags if tag.name == "lightweight")
    check(lightweight.target_commit, branch.target_commit, "lightweight tag")
    api.delete_tag(REPO, tag="lightweight")

    api.create_tag(REPO, tag="release/v1", revision="dev", tag_message="An annotated release")
    api.create_tag(REPO, tag="release/v1", revision="dev", exist_ok=True)
    tagged = next(tag for tag in api.list_repo_refs(REPO).tags if tag.name == "release/v1")
    check(tagged.target_commit, branch.target_commit, "peeled annotated tag")
    check(api.repo_info(REPO, revision="release/v1").sha, branch.target_commit, "tag resolves")
    api.delete_tag(REPO, tag="release/v1")
    check(api.list_repo_refs(REPO).tags, [], "tag was deleted")

    api.create_commit(
        REPO,
        operations=[
            CommitOperationCopy("dev.txt", "copied.txt", src_revision="dev"),
            CommitOperationCopy("lfs/model.bin", "copied-lfs.bin"),
            CommitOperationCopy("data/a.bin", "copied-xet.bin"),
        ],
        commit_message="Copy files",
    )
    check(Path(hf_hub_download(REPO, "copied.txt")).read_bytes(), b"dev only\n", "Git copy")
    [copied_lfs] = api.get_paths_info(REPO, ["copied-lfs.bin"])
    check(copied_lfs.lfs.sha256, hashlib.sha256(LFS_NEW).hexdigest(), "LFS copy identity")
    check(Path(hf_hub_download(REPO, "copied-lfs.bin")).read_bytes(), LFS_NEW, "LFS copy download")
    check(Path(hf_hub_download(REPO, "copied-xet.bin")).read_bytes(), SHARD, "inline Xet copy")

    buffered_repo = "alice/buffered"
    api.create_repo(buffered_repo, private=True)
    api.upload_file(
        path_or_fileobj=io.BytesIO(CLI_BLOB),
        path_in_repo="large.bin",
        repo_id=buffered_repo,
    )
    [entry] = api.get_paths_info(buffered_repo, ["large.bin"])
    check(entry.lfs and entry.lfs.sha256, hashlib.sha256(CLI_BLOB).hexdigest(), "basic upload LFS identity")
    local = hf_hub_download(buffered_repo, "large.bin", cache_dir=work / "cache")
    check(Path(local).read_bytes(), CLI_BLOB, "buffered LFS download")

    api.create_commit(
        buffered_repo,
        operations=[CommitOperationCopy("config.json", "imported.json", src_repo_id=REPO, src_repo_type="model")],
        commit_message="Copy a regular file across repositories",
    )
    check(Path(hf_hub_download(buffered_repo, "imported.json")).read_bytes(), SMALL, "cross-repo Git copy")
    try:
        api.create_commit(
            buffered_repo,
            operations=[CommitOperationCopy("lfs/model.bin", "unavailable.bin", src_repo_id=REPO, src_repo_type="model")],
            commit_message="Copy an LFS payload missing from the destination",
        )
    except ValueError as error:
        check("has no xet hash" in str(error), True, "cross-repo LFS client requires Xet metadata")
    else:
        raise AssertionError("expected the pinned client to reject a cross-repo classic LFS copy")


if __name__ == "__main__":
    phase, work = sys.argv[1], Path(sys.argv[2])
    phases = {"upload": upload, "reupload": reupload, "lfs": lfs, "download": download}
    phases[phase](HfApi(), work)
