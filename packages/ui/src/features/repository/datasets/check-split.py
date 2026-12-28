"""Runs inside the approved workflow with a base64-encoded split contract."""
import base64
import json
import math
import os
import sqlite3
import sys
from pathlib import Path


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def object_fields(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), "Repeated JSON field")
    return obj


def records(filename):
    path = Path(filename)
    require(not path.is_absolute() and ".." not in path.parts and
            path.resolve() == Path.cwd() / path and path.is_file(),
            "Missing or linked dataset file")
    if filename.endswith(".parquet"):
        import pyarrow.parquet as pq
        for batch in pq.ParquetFile(path).iter_batches(batch_size=1024):
            yield from batch.to_pylist()
        return
    require(filename.endswith(".jsonl"), "Unsupported dataset file")
    with path.open(encoding="utf8") as lines:
        for line in lines:
            if line.strip():
                yield json.loads(line, object_pairs_hook=object_fields)


def normalize(value):
    if isinstance(value, float):
        require(math.isfinite(value), "Invalid numeric value")
        if value.is_integer():
            require(abs(value) <= 9007199254740991, "Inexact floating-point ID")
            return int(value)
    if isinstance(value, dict):
        return {key: normalize(item) for key, item in value.items()}
    if isinstance(value, list):
        return [normalize(item) for item in value]
    return value


def main():
    policy = json.loads(base64.b64decode(sys.argv[1], validate=True))
    types = {str: "text", bool: "boolean", int: "number", float: "number",
             list: "array", dict: "object"}
    fields = policy["fields"]
    seen = set()
    observed = {key: set() for key in fields}
    populated = dict.fromkeys(fields, 0)
    rows = duplicates = 0
    # A temporary database keeps the key set off the Python heap.
    db = sqlite3.connect("")
    db.execute("CREATE TABLE keys (value TEXT PRIMARY KEY) WITHOUT ROWID")
    for path in policy["files"]:
        for row in records(path):
            require(isinstance(row, dict), "Expected JSON object")
            rows += 1
            for name, value in row.items():
                require(name in fields, "Unapproved field added")
                seen.add(name)
                if value is not None:
                    require(type(value) in types, "Unsupported field type")
                    if isinstance(value, float):
                        require(math.isfinite(value), "Non-finite value")
                    observed[name].add(types[type(value)])
                    populated[name] += 1
            if "unique" in policy:
                field = policy["unique"]
                value = row if field is None else row.get(field)
                if field is not None:
                    require(type(value) in (int, str, float, bool), "Invalid primary key")
                key = json.dumps(normalize(value), sort_keys=True, allow_nan=False)
                if not db.execute("INSERT OR IGNORE INTO keys VALUES (?)", (key,)).rowcount:
                    duplicates += 1
    db.close()
    require(rows > 0, "Empty split")
    drift = []
    for name, (expected, missing) in fields.items():
        if name not in seen or sorted(observed[name]) != expected:
            drift.append([name, "schema"])
        if 100 * ((rows - populated[name]) * policy["rows"] - missing * rows) > (
                policy["tolerance"] * rows * policy["rows"]):
            drift.append([name, "missing", rows - populated[name]])
    print(json.dumps({"baseline": policy["commit"], "commit": os.environ["GITHUB_SHA"],
                      "split": policy["split"], "config": policy["config"],
                      "rows": rows, "duplicates": duplicates, "drift": drift}))
    sys.exit(1 if duplicates or drift else 0)


if __name__ == "__main__":
    main()
