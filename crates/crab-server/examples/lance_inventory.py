"""Read one trusted, quiesced local Lance version. Emit a private JSON report."""

import argparse
import hashlib
import json
import re
import sys
import uuid
from pathlib import Path

import lance


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def local(root, name):
    path = root / name
    if (
        path.parent.is_symlink()
        or path.is_symlink()
        or path.resolve().parent.parent != root
    ):
        raise ValueError("dependency outside local root")
    return path


def inspect(root, version, key, expected=None):
    if not 0 < version < 2**63 or not root.is_dir() or root.is_symlink():
        raise ValueError("expected a local directory and an exact positive version")
    root = root.resolve()
    names = (str(version), f"{2**64 - 1 - version:020}")
    manifests = [local(root, f"_versions/{name}.manifest") for name in names]
    matches = [path for path in manifests if path.is_file()]
    if len(matches) != 1 or matches[0].stat().st_size > 1 << 20:
        raise ValueError("missing, ambiguous or oversized manifest")
    manifest = matches[0]
    fingerprint = digest(manifest)
    if expected is not None and fingerprint != expected:
        raise ValueError("pin changed")
    table = lance.dataset(root, version=version)
    if table.version != version:
        raise ValueError("wrong version")
    report = {
        "version": version,
        "manifest_sha256": fingerprint,
        "schema_sha256": hashlib.sha256(table.schema.serialize()).hexdigest(),
        "format": table.data_storage_version,
        "stable_row_ids": table.has_stable_row_ids,
        "external_bases": len(table._ds.base_paths()),
        "indexed": table.has_index,
        "blobs": any(
            b"blob" in k.lower() or b"blob" in v.lower()
            for f in table.schema
            for k, v in (f.metadata or {}).items()
        ),
        "deletions": 0,
        "objects": {},
    }
    if report["external_bases"]:
        return dict(report, status="unsupported", reason="external base")
    if report["blobs"] or report["stable_row_ids"] or report["indexed"]:
        return dict(
            report, status="rewrite_required", reason="blob, stable row IDs or index"
        )
    fragments = table.get_fragments()
    if len(fragments) > 1000 or not 1 <= len(table.schema) <= 64:
        return dict(
            report, status="rewrite_required", reason="fragment or column limit"
        )
    dependencies = set()
    for fragment in fragments:
        meta = fragment.metadata.to_json()
        if meta["overlays"]:
            return dict(report, status="unsupported", reason="overlay")
        for file in meta["files"]:
            if file.get("base_id") is not None or not re.fullmatch(
                r"[A-Za-z0-9._-]{1,230}\.lance", file["path"]
            ):
                return dict(report, status="unsupported", reason="nonlocal data file")
            dependencies.add("data/" + file["path"])
        if deleted := meta["deletion_file"]:
            extension = {"array": "arrow", "bitmap": "bin"}.get(deleted["file_type"])
            if (
                deleted.get("base_id") is not None
                or not extension
                or deleted["num_deleted_rows"] is None
            ):
                return dict(
                    report, status="unsupported", reason="unknown deletion mode"
                )
            report["deletions"] += deleted["num_deleted_rows"]
            dependencies.add(
                f"_deletions/{meta['id']}-{deleted['read_version']}-{deleted['id']}.{extension}"
            )
    if len(dependencies) > 1024:
        return dict(report, status="rewrite_required", reason="dependency limit")
    remaining = 1 << 30
    for name in sorted(dependencies):
        path = local(root, name)
        if not path.is_file():
            return dict(report, status="incomplete", missing=name)
        size = path.stat().st_size
        remaining -= size
        if remaining < 0:
            return dict(
                report, status="rewrite_required", reason="1 GiB inventory limit"
            )
        report["objects"][name] = {"bytes": size, "sha256": digest(path)}
    if key not in table.schema.names:
        raise ValueError("missing key column")
    report["rows"] = table.count_rows()
    sample = table.head(8, columns=[key]).column(key).to_pylist()
    if not all(
        (type(value) is int and -(2**63) <= value < 2**63)
        or (type(value) is str and 0 < len(value) <= 256)
        for value in sample
    ):
        raise ValueError("expected integer or bounded text sample keys")
    if digest(manifest) != fingerprint:
        raise ValueError("manifest changed during inventory")
    return dict(report, status="attachable", sample_keys=sample)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--repository", type=uuid.UUID, required=True)
    parser.add_argument("--version", type=int, required=True)
    parser.add_argument("--key", required=True)
    parser.add_argument("--writer", action="append", required=True)
    parser.add_argument("--reader", action="append", default=[])
    pin = parser.add_mutually_exclusive_group()
    pin.add_argument("--expect-manifest")
    pin.add_argument("--resume", type=Path, help="Recheck a private incomplete report")
    args = parser.parse_args()
    if (
        not args.repository.int
        or len(args.writer) != 1
        or len(args.reader) > 8
        or len(set(args.reader)) != len(args.reader)
        or not all(
            name == name.strip() and name.isprintable() and 0 < len(name) <= 128
            for name in [*args.writer, *args.reader, args.key]
        )
    ):
        parser.error(
            "expected a repository UUID, one writer and at most eight named readers"
        )
    binding = {
        "repository": str(args.repository),
        "writer": args.writer[0],
        "readers": sorted(args.reader),
        "version": args.version,
        "key": args.key,
    }
    try:
        expected = args.expect_manifest
        if args.resume:
            with args.resume.open("rb") as stream:
                data = stream.read((1 << 20) + 1)
            if len(data) > 1 << 20:
                raise ValueError("oversized inventory checkpoint")
            prior = json.loads(data)
            if (
                not isinstance(prior, dict)
                or prior.get("status") != "incomplete"
                or any(prior.get(k) != v for k, v in binding.items())
                or not isinstance(prior.get("objects"), dict)
                or not isinstance(prior.get("manifest_sha256"), str)
            ):
                raise ValueError("inventory checkpoint does not match this selection")
            expected = prior["manifest_sha256"]
        report = inspect(args.root, args.version, args.key, expected)
        # A restored directory can contain different bytes under an old name.
        # Rehash the bounded prefix before accepting a repaired inventory.
        if args.resume and any(
            report["objects"].get(name) != meta
            for name, meta in prior["objects"].items()
        ):
            raise ValueError("dependency changed since the incomplete inventory")
    except (ValueError, OSError, KeyError, RuntimeError) as error:
        report = {"status": "unsupported", "reason": str(error)[:240]}
    report.update(binding)
    print(json.dumps(report, sort_keys=True))
    return 0 if report["status"] == "attachable" else 1


if __name__ == "__main__":
    sys.exit(main())
