#!/usr/bin/env python3
"""Check offline Actions release media against an independently supplied key and source."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import time


PINS = Path(__file__).resolve().parents[3] / "crates/crab-server/tests/actions/inputs.sha256"
MANIFEST = "application/vnd.oci.image.manifest.v1+json"
CONFIG = "application/vnd.oci.image.config.v1+json"
LAYER = "application/vnd.oci.image.layer.v1.tar"


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def unique(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), "duplicate JSON key")
    return obj


def digest(stream):
    sha = hashlib.sha256()
    for block in iter(lambda: stream.read(1024 * 1024), b""):
        sha.update(block)
    return sha.hexdigest()


def verify_image(stream, manifest, platform):
    # Follow only the signed manifest. A Docker tag or another entry in a
    # multi-platform index must never select the actual execution image.
    with tarfile.open(fileobj=stream, mode="r:") as archive:
        files = {}
        for member in archive:
            require(member.name not in files and len(files) < 4096, "duplicate or excessive OCI members")
            require(member.isfile() or member.isdir(), "unexpected OCI member type")
            files[member.name] = member

        def blob(descriptor, metadata=False):
            sha = descriptor["digest"]
            require(re.fullmatch(r"sha256:[a-f0-9]{64}", sha), "invalid OCI digest")
            entry = files["blobs/sha256/" + sha[7:]]
            require(entry.isfile() and entry.size == descriptor["size"], "invalid OCI size")
            with archive.extractfile(entry) as data:
                require(digest(data) == sha[7:], "OCI content mismatch")
                if metadata:
                    require(entry.size <= 1024 * 1024, "excessive OCI metadata")
                    data.seek(0)
                    return json.load(data, object_pairs_hook=unique)

        image = blob(manifest, True)
        require(image["schemaVersion"] == 2 and image["mediaType"] == MANIFEST, "invalid OCI manifest")
        require(image["config"]["mediaType"] == CONFIG, "invalid OCI configuration")
        config = blob(image["config"], True)
        require(f'{config["os"]}/{config["architecture"]}' == platform, "wrong runner platform")
        layers = image["layers"]
        require(0 < len(layers) <= 128 and len(layers) == len(config["rootfs"]["diff_ids"]),
                "unexpected runner layer count")
        for layer in layers:
            require(layer["mediaType"] in (LAYER, LAYER + "+gzip", LAYER + "+zstd"), "invalid OCI layer")
            blob(layer)
        return image["config"]["digest"]


def verify(media, key, source, platform):
    with (media / "catalog.json").open("rb") as file:
        raw = file.read(16385)
    require(len(raw) <= 16384, "excessive catalog")
    subprocess.run(["openssl", "dgst", "-sha256", "-verify", key,
                    "-signature", media / "catalog.sig"], input=raw, capture_output=True, check=True)
    catalog = json.loads(raw, object_pairs_hook=unique)
    require(set(catalog) == {"schema", "source", "expires", "platform", "inventory_sha256",
                             "image_sha256", "manifest", "labels"}, "invalid catalog fields")
    require(catalog["schema"] == "crab.actions.v1", "unknown catalog version")
    require(re.fullmatch("[a-f0-9]{40}", source) and catalog["source"] == source, "wrong server source")
    require(type(catalog["expires"]) is int and catalog["expires"] > time.time(), "expired catalog")
    require(catalog["platform"] == platform and platform in ("linux/arm64", "linux/amd64"), "wrong platform")
    require(catalog["labels"] == ["ubuntu-24.04", "ubuntu-latest"], "unexpected runner labels")
    inventory = PINS.read_bytes()
    require(hashlib.sha256(inventory).hexdigest() == catalog["inventory_sha256"], "wrong action inventory")
    arch = "x64" if platform == "linux/amd64" else "arm64"
    for line in inventory.decode("ascii").splitlines():
        checksum, name = line.split("  ")
        if name.startswith("node-") and not name.endswith(f"-linux-{arch}.tar.gz"):
            continue
        with (media / name).open("rb") as archive:
            require(digest(archive) == checksum, f"archive mismatch for {name}")
    with (media / "runner.tar").open("rb") as stream:
        require(digest(stream) == catalog["image_sha256"], "runner media mismatch")
        stream.seek(0)
        config = verify_image(stream, catalog["manifest"], platform)
    return {"catalog_sha256": hashlib.sha256(raw).hexdigest(),
            "manifest": catalog["manifest"]["digest"], "config": config, "platform": platform}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("media", type=Path)
    parser.add_argument("--key", type=Path, required=True)
    parser.add_argument("--source", required=True)
    parser.add_argument("--platform", choices=["linux/arm64", "linux/amd64"], required=True)
    try:
        print(json.dumps(verify(**vars(parser.parse_args())), sort_keys=True))
    except (OSError, KeyError, ValueError, TypeError, RecursionError, subprocess.CalledProcessError,
            tarfile.TarError) as error:
        sys.exit(f"Actions release verification failed: {error}")
