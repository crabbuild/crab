"""Exercise signature and OCI verification without a daemon or network."""

import gzip
import hashlib
import io
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch

from crab.scripts.release import verify_actions_catalog as verifier
from crab.scripts.release.actions_image import DOCKER_GZIP, LAYER


def sha(data):
    return hashlib.sha256(data).hexdigest()


def tree(entries):
    stream = io.BytesIO()
    with tarfile.open(fileobj=stream, mode="w") as archive:
        for name, value in entries.items():
            member = tarfile.TarInfo(name)
            if isinstance(value, str):
                member.type = tarfile.SYMTYPE
                member.linkname = value
                archive.addfile(member)
            elif value is None:
                member.type = tarfile.DIRTYPE
                member.mode = 0o755
                archive.addfile(member)
            else:
                member.size = len(value)
                if name.endswith("/bin/node"):
                    member.mode = 0o755
                archive.addfile(member, io.BytesIO(value))
    return stream.getvalue()


class ReleaseCatalog(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        self.media = root / "media"
        self.media.mkdir()
        self.key = root / "key.pem"
        self.public = root / "trusted.pem"
        subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", self.key], check=True)
        subprocess.run(["openssl", "pkey", "-in", self.key, "-pubout",
                        "-out", self.public], check=True)
        self.inventory = root / "inputs.sha256"
        self.action = "checkout-" + "a" * 40 + ".tar.gz"
        archives = {
            self.action: {"src/dist/index.js": b"action"},
            "node-v20.20.2-linux-arm64.tar.gz": {"runtime/bin/node": b"20", "runtime/README": b"unused"},
            "node-v22.24.0-linux-arm64.tar.gz": {
                "tool/bin/node": b"22", "tool/bin/npm": "../npm.js", "tool/npm.js": b"npm",
            },
        }
        with self.inventory.open("w") as inventory:
            for name, entries in archives.items():
                data = gzip.compress(tree(entries))
                (self.media / name).write_bytes(data)
                inventory.write(f"{sha(data)}  {name}\n")
        self.cache = "probe/cache/tool_cache/node/22.24.0/arm64"
        self.files = {
            "probe/checkout/dist/index.js": b"action", "probe/runtime/bin/node": b"20",
            self.cache + ".complete": b"", self.cache + "/bin/node": b"22",
            self.cache + "/bin/npm": "../npm.js", self.cache + "/npm.js": b"npm",
        }
        self.source = "c" * 40
        self.runner = self.image("runner")
        self.fence = self.image("fence")
        with patch.object(verifier, "PINS", self.inventory):
            self.record = verifier.prepare(self.media, self.source, "linux/arm64", 4102444800,
                                           self.runner, self.fence, self.config, self.fence)

    def image(self, name, corrupt=False, overlay=None, wrong_diff=False, **settings):
        path = self.media / f"{name}.tar"
        with tarfile.open(path, "w") as archive:
            def add(kind, data):
                blob = sha(data)
                member = tarfile.TarInfo("blobs/sha256/" + blob)
                member.size = len(data)
                archive.addfile(member, io.BytesIO(b"_" * len(data) if corrupt and kind == LAYER else data))
                return dict(mediaType=kind, digest="sha256:" + blob, size=len(data))

            raw = tree(self.files if name == "runner" else {"bin/fence": b"fence"})
            layers = [add(DOCKER_GZIP, gzip.compress(raw)) if name == "runner" else add(LAYER, raw)]
            diffs = ["sha256:" + sha(b"other" if wrong_diff else raw)]
            if overlay:
                raw = tree(overlay)
                layers.append(add(LAYER, raw))
                diffs.append("sha256:" + sha(raw))
            settings.setdefault("User", "65534:65534")
            config = add(verifier.CONFIG, json.dumps(dict(
                os="linux", architecture="arm64", config=settings,
                rootfs={"type": "layers", "diff_ids": diffs})).encode())
            if name == "runner":
                self.config = config["digest"]
            manifest = add(verifier.MANIFEST, json.dumps(dict(
                schemaVersion=2, mediaType=verifier.MANIFEST, config=config, layers=layers)).encode())
            tags = b'[{"RepoTags":["other:latest"]}]'
            member = tarfile.TarInfo("manifest.json")
            member.size = len(tags)
            archive.addfile(member, io.BytesIO(tags))
            add("unrelated", b"other image")
            return manifest["digest"]

    def sign(self, **updates):
        raw = json.dumps({**self.record, **updates}).encode()
        (self.media / "catalog.json").write_bytes(raw)
        subprocess.run(["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", self.key,
                        "-in", self.media / "catalog.json", "-out", self.media / "catalog.sig"], check=True)

    def verify(self, socket=None):
        with patch.object(verifier, "PINS", self.inventory):
            return verifier.verify(self.media, self.public, self.source, "linux/arm64", socket)

    def test_verified_config_and_manifest_bound_to_release(self):
        self.sign()
        receipt = self.verify()
        self.assertEqual(receipt["image"], self.config)
        self.assertEqual(receipt["manifest"], self.record["manifest"]["digest"])
        self.assertEqual(receipt["fence_image"], self.record["fence_image"])
        self.assertEqual(len(receipt["release_key"]), 64)

    def test_runtime_can_pin_the_selected_manifest(self):
        self.sign(image=self.runner)
        self.assertEqual(self.verify()["image"], self.runner)

    def test_other_signer_is_refused(self):
        subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", self.key], check=True)
        self.sign()
        with self.assertRaises(subprocess.CalledProcessError):
            self.verify()

    def test_changed_signed_bytes_are_refused(self):
        self.sign()
        with (self.media / "catalog.json").open("ab") as file:
            file.write(b" ")
        with self.assertRaises(subprocess.CalledProcessError):
            self.verify()

    def test_valid_signature_cannot_replace_release_requirements(self):
        for fields in [dict(expires=0), dict(source="0" * 40), dict(platform="linux/amd64"),
                       dict(inventory_sha256="0" * 64), dict(image_sha256="0" * 64),
                       dict(image="sha256:" + "1" * 64), dict(fence_sha256="0" * 64), dict(fence_image=self.config),
                       dict(manifest=dict(self.record["manifest"], size=1)), dict(labels=["ubuntu-latest"])]:
            with self.subTest(fields=fields), self.assertRaises(ValueError):
                self.sign(**fields)
                self.verify()

    def test_changed_archive_is_refused(self):
        self.sign()
        (self.media / self.action).write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "archive mismatch"):
            self.verify()

    def test_changed_layer_in_signed_media_is_refused(self):
        self.image("fence", corrupt=True)
        self.sign()
        with patch.object(verifier, "install") as install:
            with self.assertRaisesRegex(ValueError, "OCI content mismatch"):
                self.verify(Path("/unused"))
            install.assert_not_called()

    def prepare_runner(self, **options):
        runner = self.image("runner", **options)
        with patch.object(verifier, "PINS", self.inventory):
            verifier.prepare(self.media, self.source, "linux/arm64", 4102444800,
                             runner, self.fence, self.config, self.fence)

    def test_mismatched_or_missing_install_cannot_be_prepared_for_signing(self):
        for target in self.files:
            with self.subTest(target=target), patch.dict(self.files, {target: b"changed"}):
                with self.assertRaisesRegex(ValueError, "changed runner file"):
                    self.prepare_runner()
        self.files.pop(self.cache + ".complete")
        with self.assertRaisesRegex(ValueError, "missing runner file"):
            self.prepare_runner()

    def test_later_layers_cannot_hide_or_replace_an_installed_file(self):
        for overlay in [{".wh.probe": b""}, {"probe/.wh..wh..opq": b""},
                        {"probe/cache": "somewhere"}, {"probe/runtime/bin/node": None},
                        {"probe/checkout/unexpected.js": b"extra"},
                        {"probe/checkout/dist/index.js": b"replacement"}]:
            with self.subTest(overlay=overlay), self.assertRaises(ValueError):
                self.prepare_runner(overlay=overlay)

    def test_runner_requires_unprivileged_user_no_volumes_and_matching_diff_ids(self):
        for options in [dict(User="0:0"), dict(Volumes={"/probe": {}}), dict(wrong_diff=True)]:
            with self.subTest(options=options), self.assertRaises(ValueError):
                self.prepare_runner(**options)

    def test_only_verified_untagged_images_reach_installer(self):
        def inspect(socket, stages, catalog):
            self.assertEqual(socket, Path("/requested"))
            for filename, key in (("runner.tar", "manifest"), ("fence.tar", "fence_manifest")):
                with tarfile.open(fileobj=stages[filename]) as archive:
                    refs = json.load(archive.extractfile("index.json"))["manifests"]
                    self.assertEqual(refs, [dict(catalog[key], mediaType=verifier.MANIFEST)])
                    self.assertEqual(json.load(archive.extractfile("manifest.json"))[0]["RepoTags"], [])
                    self.assertNotIn("blobs/sha256/" + sha(b"other image"), archive.getnames())

        self.sign()
        with patch.object(verifier, "install", side_effect=inspect) as install:
            self.verify(Path("/requested"))
            install.assert_called_once()

    def test_install_checks_daemon_platform_and_each_loaded_identity(self):
        stages = {"runner.tar": io.BytesIO(), "fence.tar": io.BytesIO()}
        runsc = '{"runsc":{"runtimeArgs":["--overlay2=root:self,size=134217728"]}}'
        minimum = 6400 << 20
        ready = f"2 {minimum} {runsc}"
        for results, loads in [
            (["linux/amd64"], 0),
            (["linux/arm64", f"1 {minimum} {runsc}"], 0),
            (["linux/arm64", f"2 {4 << 30} {runsc}"], 0),
            (["linux/arm64", f"2 {minimum - 1} {runsc}"], 0),
            (["linux/arm64", f"2 {minimum} {{}}"], 0),
            (["linux/arm64", ready, "wrong"], 1),
            (["linux/arm64", ready, self.fence, "wrong"], 2),
        ]:
            with (
                self.subTest(results=results),
                patch.object(Path, "is_socket", return_value=True),
                patch.object(subprocess, "check_output", side_effect=results),
                patch.object(subprocess, "run") as load,
            ):
                with self.assertRaises(ValueError):
                    verifier.install(Path("/requested"), stages, self.record)
                self.assertEqual(load.call_count, loads)

    def test_signed_catalog_mismatch_cannot_start_import(self):
        self.sign(fence_image="sha256:" + "1" * 64)
        with patch.object(verifier, "install") as install:
            with self.assertRaisesRegex(ValueError, "unverified image ID"):
                self.verify(Path("/requested"))
            install.assert_not_called()
