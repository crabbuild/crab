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


def selected(items, name, key="name"):
    matches = [item for item in items if item[key] == name]
    require(len(matches) == 1, "Missing or ambiguous dataset configuration or split")
    return matches[0]


def class_names(dtype):
    names = dtype["class_label"]["names"]
    if isinstance(names, dict):
        ordered = [None] * len(names)
        for key, name in names.items():
            require(type(key) in (int, str) and str(key).isascii()
                    and str(key).removeprefix("+").isdigit(), "Invalid class ID")
            index = int(key)
            require(index < len(names) and ordered[index] is None
                    and isinstance(name, str), "Invalid class mapping")
            ordered[index] = name
        names = ordered
    require(isinstance(names, list) and all(isinstance(n, str) for n in names),
            "Invalid class names")
    return names


def labels(features):
    return {f["name"]: class_names(f["dtype"]) for f in features
            if isinstance(f.get("dtype"), dict) and "class_label" in f["dtype"]}


def encoder(feature):
    # Mirror the prepared Arrow rows: keep undeclared keys visible to the
    # schema check, materialize sparse struct fields and resolve label names.
    if isinstance(feature, str):
        return lambda v: v
    if isinstance(feature, list):
        children = {f["name"]: encoder(f) for f in feature}
        def struct(value):
            if value is None:
                return None
            require(isinstance(value, dict), "Invalid struct")
            return {**value, **{k: convert(value.get(k)) for k, convert in children.items()}}
        return struct
    if "dtype" in feature or "struct" in feature:
        return encoder(feature.get("dtype", feature.get("struct")))
    if "class_label" in feature:
        names = class_names(feature)
        ids = {name: i for i, name in enumerate(names)}
        def label(v):
            if v is None:
                return None
            if isinstance(v, str):
                v = ids.get(v, ids.get(v.strip(), v.strip()))
                if isinstance(v, str) and v.isascii() and v.lstrip("+-").isdigit():
                    v = int(v)
            require(type(v) is int and -1 <= v < len(names), "Invalid class ID")
            return v
        return label
    item = feature.get("list", feature.get("sequence"))
    if item is not None:
        if "sequence" in feature and isinstance(item, list) and not all(
                "list" in f or "sequence" in f for f in item):
            return encoder([{"name": f["name"], "list": f} for f in item])
        convert = encoder(item)
        def array(v):
            if v is None:
                return None
            require(isinstance(v, list), "Invalid list")
            return [convert(child) for child in v]
        return array
    return lambda v: v


def candidate(policy):
    # Resolve only local paths. Candidate code and remote data must never run
    # inside a trusted check. Reject links before expanding a glob.
    for root, dirs, files in os.walk(".", onerror=lambda _: require(False, "Unreadable checkout")):
        if root == "." and ".git" in dirs:
            dirs.remove(".git")
        require(not any((Path(root) / entry).is_symlink() for entry in dirs + files),
                "Linked checkout entry")
    manifest = Path("crab-datasets.json")
    require(manifest.exists() == (policy["definition"] == "manifest"),
            "Dataset definition changed")
    if manifest.exists():
        data = json.loads(manifest.read_text("utf8"), object_pairs_hook=object_fields)
        require(data["version"] == 1, "Unsupported dataset inventory")
        config = selected(data["configurations"], policy["config"])
        require(not config.get("options"), "Unsupported manifest options")
        return selected(config["splits"], policy["split"])["files"], None

    from datasets.data_files import DataFilesList, get_data_patterns, sanitize_patterns
    from datasets.packaged_modules import _ALL_ALLOWED_EXTENSIONS
    from huggingface_hub import DatasetCard

    card = DatasetCard.load(Path("README.md")).data.to_dict() if Path("README.md").is_file() else {}
    configs = card.get("configs")
    require(bool(configs) == (policy["definition"] == "readme"), "Dataset configuration changed")
    config = selected(configs, policy["config"], "config_name") if configs else {}
    require(not set(config) - {"config_name", "default", "data_dir", "data_files", "features"},
            "Unsupported dataset builder options")
    info = card.get("dataset_info", {})
    if isinstance(info, list):
        info = selected(info, policy["config"], "config_name")
    for source in (config, info):
        if "features" in source:
            require(labels(source["features"]) == policy["labels"], "Declared class labels changed")
    directory = config.get("data_dir", ".")
    def local(value):
        require(not Path(value).is_absolute() and not set(Path(value).parts) & {"..", ".git"}
                and not value.startswith("~") and ":" not in value and "\\" not in value,
                "Expected a local dataset path")
    local(directory)
    base = str(Path(directory).resolve())
    patterns = (sanitize_patterns(config["data_files"]) if "data_files" in config
                else get_data_patterns(base))[policy["split"]]
    for pattern in patterns:
        local(pattern)
    paths = DataFilesList.from_patterns(patterns, base_path=base,
                                        allowed_extensions=_ALL_ALLOWED_EXTENSIONS)
    features = config.get("features", info.get("features"))
    return [str(Path(path).relative_to(Path.cwd())) for path in paths], features


def records(filename, expected, encode):
    path = Path(filename)
    require(not path.is_absolute() and ".." not in path.parts and
            path.resolve() == Path.cwd() / path and path.is_file(),
            "Missing or linked dataset file")
    if filename.endswith(".parquet"):
        import pyarrow.parquet as pq
        parquet = pq.ParquetFile(path)
        metadata = parquet.schema_arrow.metadata or {}
        features = json.loads(metadata.get(b"huggingface", b"{}")).get("info", {}).get("features", {})
        actual = {name: field["names"] for name, field in features.items()
                  if isinstance(field, dict) and field.get("_type") == "ClassLabel"}
        require(actual == expected, "Parquet class labels changed")
        for batch in parquet.iter_batches(batch_size=1024):
            yield from batch.to_pylist()
        return
    require(filename.endswith(".jsonl"), "Unsupported dataset file")
    with path.open(encoding="utf8") as lines:
        for line in lines:
            if line.strip():
                yield encode(json.loads(line, object_pairs_hook=object_fields))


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


def inspect(value, path, expected, seen, types):
    if len(path) > 1:
        kind = "null" if value is None else types.get(type(value))
        signature = (*path, kind)
        require(signature in expected, "Unapproved nested field or type")
        seen.add(signature)
        if isinstance(value, float):
            require(math.isfinite(value), "Non-finite nested number")
    if isinstance(value, list):
        for item in value:
            inspect(item, (*path, None), expected, seen, types)
    if isinstance(value, dict):
        for key, item in value.items():
            inspect(item, (*path, key), expected, seen, types)


def main():
    policy = json.loads(base64.b64decode(sys.argv[1], validate=True))
    types = {str: "text", bool: "boolean", int: "number", float: "number",
             list: "array", dict: "object"}
    files, features = candidate(policy)
    encode = encoder(features or [])
    require(files == policy["files"], "Split membership or order changed. Review and reapprove.")
    evidence = policy.get("evidence", {})
    expected_shapes = {tuple(entry) for entry in evidence.get("shapes", [])}
    shapes = set()
    counts = {k: [0] * len(v) for k, v in evidence.get("counts", {}).items()}
    fields = policy["fields"]
    seen = set()
    observed = {key: set() for key in fields}
    populated = dict.fromkeys(fields, 0)
    rows = duplicates = 0
    # A temporary database keeps the key set off the Python heap.
    db = sqlite3.connect("")
    db.execute("CREATE TABLE keys (value TEXT PRIMARY KEY) WITHOUT ROWID")
    for path in files:
        for row in records(path, policy["labels"], encode):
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
                    if evidence:
                        inspect(value, (name,), expected_shapes, shapes, types)
                    if name in counts:
                        require(type(value) is int and 0 <= value < len(counts[name]),
                                "Invalid class ID")
                        counts[name][value] += 1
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
    if shapes != expected_shapes:
        drift.append(["nested", "missing field or type"])
    for name, current in counts.items():
        for index, count in enumerate(current):
            before = evidence["counts"][name][index]
            if 100 * abs(count * policy["rows"] - before * rows) > (
                    evidence["shift"] * rows * policy["rows"]):
                drift.append([name, "class share", index])
    if rows * 100 < policy["rows"] * (100 - policy["shrink"]):
        drift.append(["rows", "decrease", rows])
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
