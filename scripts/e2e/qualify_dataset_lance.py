"""Compare a small versioned Lance fixture with Parquet and the Data Studio import."""

import argparse
import base64
import json
import os
import platform
import secrets
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from importlib.metadata import version
from pathlib import Path
from runpy import run_path
from threading import Thread
from urllib.parse import parse_qs, urlsplit

import pyarrow as pa
import pyarrow.compute as pc
import pyarrow.parquet as pq
import requests

TEMPLATES = (
    Path(__file__).resolve().parents[2] / "packages/ui/src/features/repository/datasets"
)
INVENTORY = str(TEMPLATES / "python-source.py")
IMPORT = str(TEMPLATES / "python-lancedb.py")
REVISION = "a" * 40
SELECTION = {"rev": REVISION, "config": "survey", "split": "train"}
REPOSITORY = {"owner": "team", "name": "survey"}


def fixture():
    ids = [8, 2, 5, 1, 4, 7]
    return pa.table(
        {
            "id": ids,
            "label": ["east", None, "north", "west", "south", "west"],
            "vector": pa.array([[i, 1.0] for i in ids], type=pa.list_(pa.float32(), 2)),
        }
    )


def parquet_bytes(rows):
    output = pa.BufferOutputStream()
    pq.write_table(rows, output, row_group_size=2)
    return output.getvalue().to_pybytes()


@contextmanager
def source(shards, failure=None):
    """Require a full revision on every page and authorized byte-range reads."""
    token = secrets.token_hex(16)
    authorization = "Basic " + base64.b64encode(f"crab:{token}".encode()).decode()
    trace = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def respond(self, status, data, content_range=None):
            trace.append(
                {
                    "method": self.command,
                    "path": urlsplit(self.path).path,
                    "status": status,
                    "range": self.headers.get("Range"),
                    "bytes": 0 if self.command == "HEAD" else len(data),
                }
            )
            self.send_response(status)
            self.send_header("Content-Length", str(len(data)))
            if content_range:
                self.send_header("Content-Range", content_range)
            self.end_headers()
            if self.command != "HEAD":
                self.wfile.write(data)

        def do_GET(self):
            url = urlsplit(self.path)
            if self.headers.get("Authorization") != authorization:
                return self.respond(401, b"")
            if url.path == "/source":
                params = parse_qs(url.query)
                if any(params.get(k) != [v] for k, v in SELECTION.items()):
                    return self.respond(400, b"")
                page = int(params.get("page", ["0"])[0])
                if failure == "pending":
                    return self.respond(409, b"dataset_parquet_pending")
                if page and failure == "revoked":
                    return self.respond(401, b"")
                rev = "b" * 40 if page and failure == "moved" else REVISION
                body = {
                    "commit": rev,
                    "files": [f"{rev}/git/{page:02x}.parquet"],
                    "next": {"page": page + 1, "offset": 0}
                    if page + 1 < len(shards)
                    else None,
                }
                return self.respond(200, json.dumps(body).encode())
            for page, data in enumerate(shards):
                if url.path != f"/content/{REVISION}/git/{page:02x}.parquet":
                    continue
                requested = self.headers.get("Range")
                if not requested:
                    return self.respond(200, data)
                start, end = requested.removeprefix("bytes=").split("-")
                start, end = int(start), min(int(end), len(data) - 1)
                return self.respond(
                    206, data[start : end + 1], f"bytes {start}-{end}/{len(data)}"
                )
            return self.respond(404, b"")

        do_HEAD = do_GET

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:
            yield (
                {
                    "endpoint": f"http://127.0.0.1:{server.server_port}",
                    "params": SELECTION.copy(),
                    "repository": REPOSITORY,
                    "auth": ("crab", token),
                    "headers": {"Authorization": authorization},
                },
                trace,
            )
        finally:
            server.shutdown()
            thread.join()


def check_failures(shards):
    for failure, status in [("pending", 409), ("revoked", 401), ("moved", None)]:
        with source(shards, failure) as (scope, trace):
            try:
                run_path(INVENTORY, init_globals=scope)
            except requests.HTTPError as error:
                if error.response.status_code != status:
                    raise
            except RuntimeError as error:
                if failure != "moved" or "different dataset revision" not in str(error):
                    raise
            else:
                raise AssertionError(f"Accepted invalid inventory: {failure}")
            if any(item["path"] != "/source" for item in trace):
                raise AssertionError("Read content after failed inventory")


def qualify():
    import lance
    import lancedb

    initial = fixture()
    dataset = lance.write_dataset(initial, "reference.lance")
    original = dataset.version
    dataset.delete("id = 5")
    dataset.add_columns({"twice": "id * 2"})
    current = dataset.version
    live = initial.filter(pc.not_equal(initial["id"], 5))
    live = live.append_column("twice", pc.multiply(live["id"], 2))
    reference = {}
    for revision, expected in [(original, initial), (current, live)]:
        snapshot = lance.dataset("reference.lance", version=revision)
        path = Path(f"v{revision}.parquet")
        path.write_bytes(parquet_bytes(expected))
        actual = snapshot.to_table()
        if not actual.equals(pq.read_table(path)):
            raise AssertionError(f"Lance version {revision} differs from Parquet")
        reference[str(revision)] = actual.to_pylist()

    snapshot = lance.dataset("reference.lance", version=current)
    ops, size = lance.iops_counter(), lance.bytes_read_counter()
    sample = snapshot.take([0, 2, 4], columns=["id"])["id"].to_pylist()
    projection = {
        "ids": sample,
        "operations": lance.iops_counter() - ops,
        "bytes": lance.bytes_read_counter() - size,
    }
    if sample != [8, 1, 7]:
        raise AssertionError("Live row positions changed after deletion")

    shards = [parquet_bytes(live.slice(0, 2)), parquet_bytes(live.slice(2))]
    check_failures(shards)
    with source(shards) as (scope, trace):
        inventory = run_path(INVENTORY, init_globals=scope)
        imported = run_path(IMPORT, init_globals=inventory)
        try:
            run_path(IMPORT, init_globals=inventory)
        except FileExistsError:
            pass
        else:
            raise AssertionError("Reused an existing destination")

    content = [item for item in trace if item["path"] != "/source"]
    if len(content) > 2 * len(shards) or sum(item["bytes"] for item in content) > sum(
        map(len, shards)
    ):
        raise AssertionError("Repeated Parquet reads on the small import")

    destination = Path("crab-lancedb")
    provenance = json.loads((destination / "source.json").read_text())
    if provenance != {"repository": REPOSITORY, **SELECTION}:
        raise AssertionError("Incorrect selection or credentials in provenance")
    reopened = lancedb.connect(destination).open_table("data")
    if not reopened.to_arrow().equals(live):
        raise AssertionError("Imported schema, values or source order changed")
    query = [4.25, 1.0]
    neighbors = imported["similar"]("vector", query)["id"].to_pylist()[:3]
    if neighbors != [4, 2, 7]:
        raise AssertionError("Unexpected exact neighbors")
    return {
        "host": [platform.system(), platform.machine(), platform.python_version()],
        "packages": {
            name: version(name) for name in ("lancedb", "pylance", "pyarrow", "fsspec")
        },
        "storage_version": dataset.data_storage_version,
        "local_projection": projection,
        "reference": reference,
        "query": query,
        "neighbors": neighbors,
        "client_http": trace,
        "file_bytes": {
            str(p): p.stat().st_size for p in Path(".").rglob("*") if p.is_file()
        },
    }


def scale(rows):
    """Write matched physical shards without materializing the full split in RAM."""
    import lance
    import numpy as np

    random = np.random.default_rng(42)
    schema = pa.schema(
        [
            ("id", pa.int64()),
            ("group_id", pa.int64()),
            ("twice", pa.int64()),
            ("vector", pa.list_(pa.float32(), 768)),
        ]
    )
    root = Path("scale")
    root.mkdir()

    def batches():
        for start in range(0, rows, 10_000):
            ids = np.arange(start, start + 10_000, dtype=np.int64)
            values = pa.array(random.random(10_000 * 768, dtype=np.float32))
            vectors = pa.FixedSizeListArray.from_arrays(values, 768)
            batch = pa.record_batch([ids, ids % 100, ids * 2, vectors], schema=schema)
            pq.write_table(
                pa.Table.from_batches([batch]),
                root / f"{start:08}.parquet",
                compression="NONE",
                use_dictionary=False,
            )
            yield batch

    dataset = lance.write_dataset(
        pa.RecordBatchReader.from_batches(schema, batches()),
        root / "table.lance",
        max_rows_per_file=10_000,
        max_rows_per_group=10_000,
        data_storage_version="2.1",
    )
    if dataset.count_rows() != rows or len(dataset.get_fragments()) != rows // 10_000:
        raise AssertionError("Unexpected Lance layout")
    return {
        "rows": rows,
        "parquet_bytes": sum(p.stat().st_size for p in root.glob("*.parquet")),
        "lance_bytes": sum(
            p.stat().st_size for p in (root / "table.lance").rglob("*") if p.is_file()
        ),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "output", type=Path, help="New directory for fixtures and evidence"
    )
    parser.add_argument(
        "--rows",
        type=int,
        choices=[100_000, 10_000_000],
        help="Also write physical scale fixtures (about 62 GB at 10M rows)",
    )
    args = parser.parse_args()
    output = args.output.resolve()
    output.mkdir(mode=0o700)
    os.chdir(output)
    report = qualify()
    if args.rows:
        report["scale"] = scale(args.rows)
    Path("report.json").write_text(json.dumps(report, indent=2) + "\n")
    print(output / "report.json")


if __name__ == "__main__":
    main()
