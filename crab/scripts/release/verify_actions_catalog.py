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
import tempfile
import time


PINS = Path(__file__).resolve().parents[3] / "crates/crab-server/tests/actions/inputs.sha256"
MANIFEST = "application/vnd.oci.image.manifest.v1+json"
CONFIG = "application/vnd.oci.image.config.v1+json"
LAYER = "application/vnd.oci.image.layer.v1.tar"
DOCKER_GZIP = "application/vnd.docker.image.rootfs.diff.tar.gzip"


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

        require(re.fullmatch(r"sha256:[a-f0-9]{64}", manifest), "invalid manifest digest")
        entry = files["blobs/sha256/" + manifest[7:]]
        descriptor = {"digest": manifest, "size": entry.size}
        image = blob(descriptor, True)
        require(image["schemaVersion"] == 2 and image["mediaType"] == MANIFEST, "invalid OCI manifest")
        require(image["config"]["mediaType"] == CONFIG, "invalid OCI configuration")
        config = blob(image["config"], True)
        require(f'{config["os"]}/{config["architecture"]}' == platform, "wrong runner platform")
        layers = image["layers"]
        require(0 < len(layers) <= 128 and len(layers) == len(config["rootfs"]["diff_ids"]),
                "unexpected runner layer count")
        for layer in layers:
            require(layer["mediaType"] in (LAYER, LAYER + "+gzip", LAYER + "+zstd", DOCKER_GZIP),
                    "invalid OCI layer")
            blob(layer)
        return descriptor, image["config"]["digest"]


def prepare(media, source, platform, expires, runner_manifest, fence_manifest, image, fence_image):
    require(re.fullmatch("[a-f0-9]{40}", source), "invalid server source")
    require(platform in ("linux/arm64", "linux/amd64"), "invalid platform")
    require(type(expires) is int and time.time() < expires <= (2**63 - 1) // 1000, "invalid expiry")
    inventory = PINS.read_bytes()
    arch = "x64" if platform == "linux/amd64" else "arm64"
    for line in inventory.decode("ascii").splitlines():
        checksum, name = line.split("  ")
        if name.startswith("node-") and not name.endswith(f"-linux-{arch}.tar.gz"):
            continue
        with (media / name).open("rb") as archive:
            require(digest(archive) == checksum, f"archive mismatch for {name}")

    def inspect(name, manifest, identity):
        with (media / name).open("rb") as stream:
            checksum = digest(stream)
            stream.seek(0)
            descriptor, config = verify_image(stream, manifest, platform)
        # Docker's containerd store can address the manifest directly.
        # The classic store addresses its config. Pin exactly one per host fleet.
        require(identity in (manifest, config), f"unverified image ID for {name}")
        return checksum, descriptor, config

    runner, manifest, config = inspect("runner.tar", runner_manifest, image)
    fence, descriptor, fence_config = inspect("fence.tar", fence_manifest, fence_image)
    require(image != fence_image and config != fence_config, "fence must use a distinct image")
    return dict(schema="crab.actions.v2", source=source, platform=platform, expires=expires,
                labels=["ubuntu-24.04", "ubuntu-latest"], inventory_sha256=hashlib.sha256(inventory).hexdigest(),
                image_sha256=runner, manifest=manifest, image=image,
                fence_sha256=fence, fence_manifest=descriptor, fence_image=fence_image)


def verify(media, key, source, platform):
    with (media / "catalog.json").open("rb") as file:
        raw = file.read(16385)
    require(len(raw) <= 16384, "excessive catalog")
    public = subprocess.run(["openssl", "pkey", "-pubin", "-in", key, "-outform", "DER"],
                            capture_output=True, check=True).stdout
    require(len(public) == 44 and public.startswith(bytes.fromhex("302a300506032b6570032100")),
            "expected Ed25519 public key")
    # OpenSSL needs seekable input for Ed25519. Verify exactly the bytes we parse.
    with tempfile.NamedTemporaryFile() as data:
        data.write(raw)
        data.flush()
        subprocess.run(["openssl", "pkeyutl", "-verify", "-pubin", "-inkey", key, "-rawin",
                        "-in", data.name, "-sigfile", media / "catalog.sig"], capture_output=True, check=True)
    catalog = json.loads(raw.decode("utf-8"), object_pairs_hook=unique)
    expected = prepare(media, source, platform, catalog["expires"],
                       catalog["manifest"]["digest"], catalog["fence_manifest"]["digest"],
                       catalog["image"], catalog["fence_image"])
    require(catalog == expected and all(type(catalog[k]["size"]) is int for k in ("manifest", "fence_manifest")),
            "catalog does not match release media")
    return {"catalog_sha256": hashlib.sha256(raw).hexdigest(), "release_key": public[-32:].hex(),
            "manifest": catalog["manifest"]["digest"], "fence_manifest": catalog["fence_manifest"]["digest"],
            "image": catalog["image"], "fence_image": catalog["fence_image"], "platform": platform}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("media", type=Path)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--key", type=Path)
    mode.add_argument("--prepare", action="store_true")
    parser.add_argument("--expires", type=int)
    parser.add_argument("--runner-manifest")
    parser.add_argument("--fence-manifest")
    parser.add_argument("--image")
    parser.add_argument("--fence-image")
    parser.add_argument("--source", required=True)
    parser.add_argument("--platform", choices=["linux/arm64", "linux/amd64"], required=True)
    try:
        args = parser.parse_args()
        fields = (args.expires, args.runner_manifest, args.fence_manifest, args.image, args.fence_image)
        if args.prepare:
            if None in fields:
                parser.error("--prepare requires --expires, --runner-manifest, --fence-manifest, --image and --fence-image")
            result = prepare(args.media, args.source, args.platform, *fields)
        else:
            if any(field is not None for field in fields):
                parser.error("image, manifest and expiration options require --prepare")
            result = verify(args.media, args.key, args.source, args.platform)
        print(json.dumps(result, sort_keys=True))
    except (OSError, KeyError, ValueError, TypeError, RecursionError, subprocess.CalledProcessError,
            tarfile.TarError) as error:
        sys.exit(f"Actions release verification failed: {error}")
