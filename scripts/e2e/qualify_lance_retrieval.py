"""Measure the sandboxed native search against exhaustive L2 on held-out queries."""

import json
import tempfile
from pathlib import Path

import lancedb
import numpy as np
import pyarrow as pa
from lance_ranges import scan
from lancedb.index import IvfFlat


def measure(clustered):
    rng = np.random.default_rng(19)
    vectors = rng.random((32768, 128), dtype=np.float32)
    queries = rng.random((32, 128), dtype=np.float32)
    if clustered:
        centers = rng.random((32, 128), dtype=np.float32)
        vectors = centers[np.arange(len(vectors)) % len(centers)] + vectors * 0.1
        queries = centers + queries * 0.1

    with tempfile.TemporaryDirectory() as tmp:
        data = pa.table(
            {
                "id": np.arange(len(vectors)),
                "vector": pa.FixedSizeListArray.from_arrays(vectors.flatten(), 128),
            }
        )
        table = lancedb.connect(tmp).create_table("test", data=data)
        table.create_index("vector", config=IvfFlat(num_partitions=32))
        root = Path(tmp) / "test.lance"
        files = {
            "table/" + str(p.relative_to(root)): p.read_bytes()
            for p in root.rglob("*")
            if p.is_file()
        }
        sizes = {k: len(v) for k, v in files.items()}
        overlap = fixed_overlap = 0
        probes = []
        ranges = []
        sizes_read = []
        for query in queries:
            distances = ((vectors.astype(np.float64) - query) ** 2).sum(axis=1)
            exact = np.argsort(distances)[:10]
            fixed = table.search(query).nprobes(4).limit(10).to_arrow()["id"]
            fixed_overlap += len(set(fixed.to_pylist()).intersection(exact))
            result, trace = scan(
                sizes,
                lambda key, start, end: files[key][start:end],
                table.version,
                nearest={
                    "field": "vector",
                    "key": "id",
                    "vector": query.tolist(),
                    "k": 10,
                    "review": False,
                },
            )
            hits = {int(row["key"]) for row in result["hits"]}
            overlap += len(hits.intersection(exact))
            probes.append(result["probes"])
            ranges.append(len(trace))
            sizes_read.append(sum(end - start for _, start, end in trace))
        return {
            "queries": len(queries),
            "four_probe_recall_at_10": fixed_overlap / (len(queries) * 10),
            "probe_range": [min(probes), max(probes)],
            "recall_at_10": overlap / (len(queries) * 10),
            "max_worker_ranges": max(ranges),
            "max_worker_bytes": max(sizes_read),
        }


if __name__ == "__main__":
    print(json.dumps({"uniform": measure(False), "clustered": measure(True)}, indent=2))
