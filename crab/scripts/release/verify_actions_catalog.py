#!/usr/bin/env python3
"""Check offline Actions release media against an independently supplied key and source."""

import argparse
from contextlib import ExitStack
import hashlib
import io
import json
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile
import time

if __package__:
    from .actions_image import InstalledTools, check_layer, digest, require
else:
    from actions_image import InstalledTools, check_layer, digest, require


PINS = Path(__file__).resolve().parents[3] / "crates/crab-server/tests/actions/inputs.sha256"
MANIFEST = "application/vnd.oci.image.manifest.v1+json"
CONFIG = "application/vnd.oci.image.config.v1+json"


def unique(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), "duplicate JSON key")
    return obj


def stage_image(stage, archive, files, descriptor, image):
    # A Docker save may include other manifests and mutable repository tags.
    # Synthesize both indexes from just the selected graph, with no tags.
    def name(ref):
        return "blobs/sha256/" + ref["digest"][7:]

    with tarfile.open(fileobj=stage, mode="w") as output:
        def metadata(filename, value):
            raw = json.dumps(value).encode()
            entry = tarfile.TarInfo(filename)
            entry.size = len(raw)
            output.addfile(entry, io.BytesIO(raw))

        metadata("oci-layout", {"imageLayoutVersion": "1.0.0"})
        metadata("index.json", {"schemaVersion": 2, "manifests": [dict(descriptor, mediaType=MANIFEST)]})
        metadata("manifest.json", [{"Config": name(image["config"]), "RepoTags": [],
                                    "Layers": [name(layer) for layer in image["layers"]]}])
        selected = {name(ref) for ref in [descriptor, image["config"], *image["layers"]]}
        for filename in sorted(selected):
            item = files[filename]
            entry = tarfile.TarInfo(filename)
            entry.size = item.size
            with archive.extractfile(item) as data:
                output.addfile(entry, data)
    # Recheck bytes in the private file actually passed to Docker. Media
    # may have changed between verification and copying a large layer.
    stage.seek(0)
    with tarfile.open(fileobj=stage, mode="r:") as staged:
        for entry in staged:
            if entry.name in selected:
                with staged.extractfile(entry) as data:
                    require(digest(data) == entry.name.rsplit("/", 1)[1], "staged OCI content mismatch")
    stage.seek(0)


def verify_image(stream, manifest, platform, tools=None, stage=None):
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
            require("urls" not in descriptor and "data" not in descriptor, "expected local OCI blob")
            require(re.fullmatch(r"sha256:[a-f0-9]{64}", sha), "invalid OCI digest")
            entry = files["blobs/sha256/" + sha[7:]]
            require(entry.isfile() and type(descriptor["size"]) is int
                    and entry.size == descriptor["size"], "invalid OCI size")
            with archive.extractfile(entry) as data:
                require(digest(data) == sha[7:], "OCI content mismatch")
                if metadata:
                    require(entry.size <= 1024 * 1024, "excessive OCI metadata")
                    data.seek(0)
                    return json.load(data, object_pairs_hook=unique)
            return entry

        require(re.fullmatch(r"sha256:[a-f0-9]{64}", manifest), "invalid manifest digest")
        entry = files["blobs/sha256/" + manifest[7:]]
        descriptor = {"digest": manifest, "size": entry.size}
        image = blob(descriptor, True)
        require(image["schemaVersion"] == 2 and image["mediaType"] == MANIFEST, "invalid OCI manifest")
        require(image["config"]["mediaType"] == CONFIG, "invalid OCI configuration")
        config = blob(image["config"], True)
        require(f'{config["os"]}/{config["architecture"]}' == platform, "wrong runner platform")
        if tools is not None:
            settings = config["config"]
            require(not settings.get("Volumes"), "unexpected runner volumes")
            require(re.fullmatch(r"[1-9][0-9]*(?::[1-9][0-9]*)?", settings.get("User", "")),
                    "expected a numeric unprivileged runner user")
        layers = image["layers"]
        rootfs = config["rootfs"]
        require(rootfs["type"] == "layers" and 0 < len(layers) <= 128
                and len(layers) == len(rootfs["diff_ids"]),
                "unexpected runner layer count")
        remaining = 4 * 1024**3
        for layer, diff_id in zip(layers, rootfs["diff_ids"]):
            with archive.extractfile(blob(layer)) as data:
                remaining = check_layer(data, layer["mediaType"], diff_id, remaining, tools)
        if tools is not None:
            tools.finish()
        if stage is not None:
            stage_image(stage, archive, files, descriptor, image)
        return descriptor, image["config"]["digest"]


def prepare(media, source, platform, expires, runner_manifest, fence_manifest, image, fence_image, stages=None):
    require(re.fullmatch("[a-f0-9]{40}", source), "invalid server source")
    require(platform in ("linux/arm64", "linux/amd64"), "invalid platform")
    require(type(expires) is int and time.time() < expires <= (2**63 - 1) // 1000, "invalid expiry")
    inventory = PINS.read_bytes()
    tools = InstalledTools()
    arch = "x64" if platform == "linux/amd64" else "arm64"
    for line in inventory.decode("ascii").splitlines():
        checksum, name = line.split("  ")
        if name.startswith("node-") and not name.endswith(f"-linux-{arch}.tar.gz"):
            continue
        with (media / name).open("rb") as archive:
            require(digest(archive) == checksum, f"archive mismatch for {name}")
            archive.seek(0)
            tools.add(archive, name, arch)

    def inspect(name, manifest, identity, installed=None):
        with (media / name).open("rb") as stream:
            checksum = digest(stream)
            stream.seek(0)
            stage = stages[name] if stages else None
            descriptor, config = verify_image(stream, manifest, platform, installed, stage)
        # Docker's containerd store can address the manifest directly.
        # The classic store addresses its config. Pin exactly one per host fleet.
        require(identity in (manifest, config), f"unverified image ID for {name}")
        return checksum, descriptor, config

    runner, manifest, config = inspect("runner.tar", runner_manifest, image, tools)
    fence, descriptor, fence_config = inspect("fence.tar", fence_manifest, fence_image)
    require(image != fence_image and config != fence_config, "fence must use a distinct image")
    return dict(schema="crab.actions.v2", source=source, platform=platform, expires=expires,
                labels=["ubuntu-24.04", "ubuntu-latest"], inventory_sha256=hashlib.sha256(inventory).hexdigest(),
                image_sha256=runner, manifest=manifest, image=image,
                fence_sha256=fence, fence_manifest=descriptor, fence_image=fence_image)


def install(socket, stages, catalog):
    require(socket.is_absolute() and socket.is_socket(), "expected an absolute Docker socket path")
    docker = ["docker", "--host", f"unix://{socket}"]
    platform = subprocess.check_output([*docker, "version", "--format", "{{.Server.Os}}/{{.Server.Arch}}"],
                                       text=True)
    require(platform.strip() == catalog["platform"], "wrong Docker platform")
    fields = "{{.NCPU}} {{.MemTotal}} {{json .Runtimes}}"
    cpus, memory, runtimes = subprocess.check_output([*docker, "info", "--format", fields],
                                                    text=True).split(maxsplit=2)
    # Cellar 0.2.4 adds the compute-2 reservation when comparing the
    # working set with its high watermark. Match server admission here.
    require(int(cpus) >= 2 and int(memory) // 5 * 4 >= 4608 * 1024**2,
            "insufficient Docker capacity for compute-2 plus server headroom")
    args = json.loads(runtimes).get("runsc", {}).get("runtimeArgs") or []
    require([arg for arg in args if arg.startswith("--overlay")] == ["--overlay2=root:self,size=134217728"],
            "expected runsc with the 128 MiB root overlay")
    # Importing is not enrollment. Leave any partial installation for a
    # retry, since another runner may already refer to the same immutable ID.
    for filename, field in (("fence.tar", "fence_image"), ("runner.tar", "image")):
        require(time.time() < catalog["expires"], "release expired before import")
        subprocess.run([*docker, "image", "load", "--quiet"], stdin=stages[filename],
                       stdout=sys.stderr, check=True)
        result = subprocess.check_output([*docker, "image", "inspect", "--format", "{{.Id}}", catalog[field]],
                                         text=True)
        require(result.strip() == catalog[field], f"installed ID mismatch for {filename}")


def verify(media, key, source, platform, install_socket=None):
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
    with ExitStack() as stack:
        stages = {}
        if install_socket is not None:
            for name in ("runner.tar", "fence.tar"):
                stages[name] = stack.enter_context(tempfile.TemporaryFile())
        expected = prepare(media, source, platform, catalog["expires"],
                           catalog["manifest"]["digest"], catalog["fence_manifest"]["digest"],
                           catalog["image"], catalog["fence_image"], stages)
        require(catalog == expected and all(type(catalog[k]["size"]) is int for k in ("manifest", "fence_manifest")),
                "catalog does not match release media")
        if install_socket is not None:
            install(install_socket, stages, catalog)
    return {"catalog_sha256": hashlib.sha256(raw).hexdigest(), "release_key": public[-32:].hex(),
            "manifest": catalog["manifest"]["digest"], "fence_manifest": catalog["fence_manifest"]["digest"],
            "image": catalog["image"], "fence_image": catalog["fence_image"], "platform": platform}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("media", type=Path)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--key", type=Path)
    mode.add_argument("--prepare", action="store_true")
    parser.add_argument("--install-socket", type=Path, help="load verified images on this local Docker socket")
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
            if args.install_socket:
                parser.error("--install-socket requires --key")
            if None in fields:
                parser.error("--prepare requires --expires, --runner-manifest, --fence-manifest, --image and --fence-image")
            result = prepare(args.media, args.source, args.platform, *fields)
        else:
            if any(field is not None for field in fields):
                parser.error("image, manifest and expiration options require --prepare")
            result = verify(args.media, args.key, args.source, args.platform, args.install_socket)
        print(json.dumps(result, sort_keys=True))
    except (OSError, KeyError, ValueError, TypeError, RecursionError, subprocess.CalledProcessError,
            EOFError, tarfile.TarError) as error:
        sys.exit(f"Actions release verification failed: {error}")
