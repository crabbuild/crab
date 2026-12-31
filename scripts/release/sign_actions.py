#!/usr/bin/env python3
"""Approve a reviewed Actions build on an offline release host."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

if __package__:
    from . import verify_actions_catalog as catalog
    from .package_actions import package
else:
    import verify_actions_catalog as catalog
    from package_actions import package


def public_key(key):
    der = subprocess.check_output(["openssl", "pkey", "-in", key, "-pubout", "-outform", "DER"])
    catalog.require(len(der) == 44 and der.startswith(bytes.fromhex("302a300506032b6570032100")),
                    "expected an Ed25519 signing key")
    return der


def sign(key, path, signature):
    subprocess.run(["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", key,
                    "-in", path, "-out", signature], check=True)


def release(media, output, source, platform, sha256, release_key, installer_key):
    catalog.require(not output.exists(), "distribution directory already exists")
    with (media / "catalog.json").open("rb") as file:
        raw = file.read(16385)
    catalog.require(len(raw) <= 16384 and hashlib.sha256(raw).hexdigest() == sha256,
                    "expected the reviewed catalog SHA-256")
    record = json.loads(raw, object_pairs_hook=catalog.unique)
    catalog.require(record["source"] == source and record["platform"] == platform,
                    "wrong release source or platform")
    with tempfile.TemporaryDirectory(dir=output.parent) as temp:
        stage = Path(temp)
        for name in catalog.payloads(platform):
            path = media / name
            catalog.require(path.is_file() and not path.is_symlink(), f"expected regular file: {name}")
            catalog.bundle_entry(name, path.stat().st_size)
            shutil.copyfile(path, stage / name)
        # Verify the pinned archive digests before parsing image layers or using either key.
        expected = catalog.prepare(stage, source, platform, record["expires"],
                                   record["manifest"]["digest"], record["fence_manifest"]["digest"],
                                   record["image"], record["fence_image"], catalog=record)
        catalog.require(raw == (json.dumps(expected, sort_keys=True) + "\n").encode(),
                        "candidate differs from the rebuilt catalog")
        catalog.require(public_key(release_key) != public_key(installer_key),
                        "use independent catalog and installer keys")
        (stage / "catalog.json").write_bytes(raw)
        sign(release_key, stage / "catalog.json", stage / "catalog.sig")
        public = stage / "release.pub"
        subprocess.run(["openssl", "pkey", "-in", release_key, "-pubout", "-out", public], check=True)
        dist = stage / "dist"
        receipt = package(stage, dist, public, source, platform)
        sign(installer_key, dist / "crab-actions.pyz", dist / "installer.sig")
        dist.rename(output)
        return receipt


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("media", type=Path)
    parser.add_argument("--source", required=True)
    parser.add_argument("--platform", choices=["linux/arm64", "linux/amd64"], required=True)
    parser.add_argument("--sha256", required=True, help="reviewed catalog SHA-256")
    for flag in ("--output", "--release-key", "--installer-key"):
        parser.add_argument(flag, type=Path, required=True)
    try:
        print(json.dumps(release(**vars(parser.parse_args())), sort_keys=True))
    except (KeyError, TypeError, ValueError, OSError, subprocess.CalledProcessError) as error:
        sys.exit(f"Actions signing failed: {error}")
