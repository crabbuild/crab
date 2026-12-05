# /// script
# requires-python = ">=3.11"
# dependencies = ["huggingface_hub==1.19.0"]
# ///
"""Prepare a Crab Data Studio snapshot of a Hugging Face Parquet export."""

import argparse
import json
import re
import shutil
from collections import defaultdict
from glob import escape
from pathlib import Path
from tempfile import TemporaryDirectory

from huggingface_hub import HfApi, hf_hub_download, snapshot_download
from huggingface_hub.errors import EntryNotFoundError, HfHubHTTPError
from huggingface_hub.hf_api import RepoFile
from huggingface_hub.utils import HFValidationError

PARQUET_REF = "refs/convert/parquet"
MAX_SPLIT_FILES = 128


def prepare(args):
    if args.destination.exists() or args.destination.is_symlink():
        raise ValueError("Choose a new destination directory.")
    api = HfApi()
    if args.revision:
        parquet_commit = args.revision
    else:
        refs = api.list_repo_refs(args.dataset, repo_type="dataset")
        parquet_commit = next(
            (ref.target_commit for ref in refs.converts if ref.ref == PARQUET_REF),
            None,
        )
    if not parquet_commit or not re.fullmatch("[a-f0-9]{40}", parquet_commit):
        raise ValueError(
            "No Parquet export commit found. Supply an exported commit SHA."
        )

    groups = defaultdict(lambda: defaultdict(list))
    sizes = {}
    for entry in api.list_repo_tree(
        args.dataset, repo_type="dataset", revision=parquet_commit, recursive=True
    ):
        if not isinstance(entry, RepoFile) or not entry.path.endswith(".parquet"):
            continue
        parts = entry.path.split("/")
        if len(parts) != 3:
            raise ValueError(f"Unexpected Parquet export path: {entry.path}")
        config, split, _ = parts
        if (args.config and config != args.config) or (
            args.split and split != args.split
        ):
            continue
        if (
            any(
                part.lower() in {"", ".", "..", ".git", ".cache"}
                or "\\" in part
                or re.search(r"[\x00-\x1f\x7f]", part)
                for part in parts
            )
            or len(entry.path.encode()) > 4096
        ):
            raise ValueError("The export contains an unsupported repository path.")
        if any(len(name) > 100 or name != name.strip() for name in (config, split)):
            raise ValueError(
                "The export contains an unsupported configuration or split name."
            )
        if split.startswith("partial-") and not args.allow_partial:
            raise ValueError(
                f"{config}/{split} is a partial Hugging Face export. "
                "Select a complete split or pass --allow-partial to preserve its partial label."
            )
        groups[config][split].append(entry.path)
        sizes[entry.path] = entry.size
    if not sizes:
        raise ValueError("No Parquet files match the selected configuration and split.")

    configurations = []
    for config, splits in sorted(groups.items()):
        entries = []
        for split, files in sorted(splits.items()):
            if len(files) > MAX_SPLIT_FILES:
                raise ValueError(
                    f"{config}/{split} exceeds the {MAX_SPLIT_FILES}-shard Data Studio limit."
                )
            entries.append({"name": split, "files": sorted(files)})
        configurations.append({"name": config, "splits": entries})

    print(
        f"{parquet_commit} · {len(sizes)} Parquet files · {sum(sizes.values()):,} bytes",
        flush=True,
    )
    if args.dry_run:
        print(json.dumps(configurations, indent=2, ensure_ascii=False))
        return

    # The export and the upstream card live on separate Git refs. Record each
    # commit independently so a card revision never implies data provenance.
    card_commit = api.dataset_info(args.dataset, revision=args.card_revision).sha
    if not card_commit or not re.fullmatch("[a-f0-9]{40}", card_commit):
        raise ValueError("Could not resolve the dataset card commit.")
    with TemporaryDirectory(prefix=".crab-hf-", dir=args.destination.parent) as staging:
        root = Path(staging) / "snapshot"
        snapshot_download(
            args.dataset,
            repo_type="dataset",
            revision=parquet_commit,
            local_dir=root,
            allow_patterns=[escape(path) for path in sizes],
        )
        for path, size in sizes.items():
            downloaded = root / path
            if downloaded.stat().st_size != size:
                raise ValueError(f"Downloaded file has an unexpected size: {path}")
            with downloaded.open("rb") as file:
                if file.read(4) != b"PAR1":
                    raise ValueError(f"Downloaded file is not Parquet: {path}")
        manifest = {"version": 1, "configurations": configurations}
        card = None
        try:
            hf_hub_download(
                args.dataset,
                "README.md",
                repo_type="dataset",
                revision=card_commit,
                local_dir=root,
            )
            card = "README.md"
            manifest["card"] = card
        except EntryNotFoundError:
            pass
        cache = root / ".cache" / "huggingface"
        if cache.exists():
            shutil.rmtree(cache)
        if (root / ".cache").is_dir() and not any((root / ".cache").iterdir()):
            (root / ".cache").rmdir()
        (root / "crab-datasets.json").write_text(
            json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
        )
        (root / "huggingface-source.json").write_text(
            json.dumps(
                {
                    "dataset": args.dataset,
                    "parquet_commit": parquet_commit,
                    "card_commit": card_commit if card else None,
                },
                indent=2,
            )
            + "\n",
            encoding="utf-8",
        )
        if args.destination.exists() or args.destination.is_symlink():
            raise ValueError(
                "The destination now exists. Choose a new destination directory."
            )
        root.rename(args.destination)
    print(f"Prepared {args.destination}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dataset", help="Hugging Face owner/dataset ID")
    parser.add_argument(
        "destination", type=Path, help="New directory under an existing parent"
    )
    parser.add_argument("--revision", help="Exact commit SHA of the Parquet export")
    parser.add_argument(
        "--card-revision", default="main", help="Upstream dataset card ref or commit"
    )
    parser.add_argument("--config", help="Import only this dataset configuration")
    parser.add_argument("--split", help="Import only this export split")
    parser.add_argument(
        "--allow-partial",
        action="store_true",
        help="Import named partial exports as partial splits",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print pinned source, transfer size, and splits",
    )
    args = parser.parse_args()
    try:
        prepare(args)
    except HfHubHTTPError as error:
        # Signed redirect URLs or authentication details must not enter logs.
        parser.exit(
            1,
            f"Hugging Face request failed (HTTP {error.response.status_code}). Check the dataset, revision, and access.\n",
        )
    except (ValueError, HFValidationError, OSError) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
