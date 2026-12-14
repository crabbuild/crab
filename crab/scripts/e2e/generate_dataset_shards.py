"""Generate distinct uncompressed Parquet shards for the local dataset HTTP test."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="New directory on the mounted workspace")
    parser.add_argument("--gib", type=int, choices=(1, 100, 1024), required=True)
    args = parser.parse_args()
    root = args.output.resolve()
    mounted = (Path.home() / "Workspace").resolve(strict=True)
    if not mounted.is_mount() or not root.is_relative_to(mounted):
        parser.error("output must be on the mounted workspace")
    if not shutil.which("duckdb"):
        parser.error("DuckDB CLI required")
    count = 2 * args.gib
    reserve = 16 << 30
    if shutil.disk_usage(root.parent).free < count * (530 << 20) + reserve:
        parser.error("not enough space for the selected tier and 16 GiB of free space")
    root.mkdir()
    with (root / "inputs.jsonl").open("x") as manifest:
        for i in range(count):
            if shutil.disk_usage(root).free < reserve + (530 << 20):
                raise RuntimeError("mounted workspace is low on space")
            path = root / f"part-{i:04d}.parquet"
            first = i * 131_072
            query = f"""
                SET threads=1;
                SET memory_limit='384MiB';
                SET temp_directory='.';
                COPY (SELECT i AS id, repeat(md5(i::VARCHAR),128) AS label
                      FROM range({first}, {first + 131_072}) t(i))
                TO '{path.name}' (FORMAT PARQUET, COMPRESSION UNCOMPRESSED, ROW_GROUP_SIZE 4096);
            """
            subprocess.run(["duckdb", "-no-init", ":memory:", "-c", query], cwd=root, check=True)
            with path.open("rb") as data:
                digest = hashlib.file_digest(data, "sha256").hexdigest()
            print(json.dumps([path.name, digest, path.stat().st_size]), file=manifest, flush=True)


if __name__ == "__main__":
    main()
