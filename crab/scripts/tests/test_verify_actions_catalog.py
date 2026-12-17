"""Exercise signature and OCI verification without a daemon or network."""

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


def sha(data):
    return hashlib.sha256(data).hexdigest()


class ReleaseCatalog(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        self.media = root / "media"
        self.media.mkdir()
        self.key = root / "key.pem"
        self.public = root / "trusted.pem"
        subprocess.run(["openssl", "genpkey", "-algorithm", "EC", "-pkeyopt",
                        "ec_paramgen_curve:P-256", "-out", self.key], check=True)
        subprocess.run(["openssl", "pkey", "-in", self.key, "-pubout",
                        "-out", self.public], check=True)
        self.inventory = root / "inputs.sha256"
        self.inventory.write_text(f"{sha(b'action')}  action.tar.gz\n")
        (self.media / "action.tar.gz").write_bytes(b"action")
        self.source = "c" * 40
        self.record = dict(schema="crab.actions.v1", source=self.source,
                           platform="linux/arm64", expires=4102444800,
                           labels=["ubuntu-24.04", "ubuntu-latest"],
                           inventory_sha256=sha(self.inventory.read_bytes()))
        self.image()

    def image(self, corrupt=False):
        path = self.media / "runner.tar"
        with tarfile.open(path, "w") as archive:
            def add(kind, data):
                blob = sha(data)
                member = tarfile.TarInfo("blobs/sha256/" + blob)
                member.size = len(data)
                archive.addfile(member, io.BytesIO(b"other" if corrupt and kind == verifier.LAYER else data))
                return dict(mediaType=kind, digest="sha256:" + blob, size=len(data))

            layer = add(verifier.LAYER, b"layer")
            config = add(verifier.CONFIG, json.dumps(dict(
                os="linux", architecture="arm64", rootfs={"diff_ids": [layer["digest"]]})).encode())
            self.config = config["digest"]
            manifest = add(verifier.MANIFEST, json.dumps(dict(
                schemaVersion=2, mediaType=verifier.MANIFEST, config=config, layers=[layer])).encode())
            self.record["manifest"] = dict(digest=manifest["digest"], size=manifest["size"])
        self.record["image_sha256"] = sha(path.read_bytes())

    def sign(self, **updates):
        raw = json.dumps({**self.record, **updates}).encode()
        (self.media / "catalog.json").write_bytes(raw)
        subprocess.run(["openssl", "dgst", "-sha256", "-sign", self.key,
                        "-out", self.media / "catalog.sig"], input=raw, check=True)

    def verify(self):
        with patch.object(verifier, "PINS", self.inventory):
            return verifier.verify(self.media, self.public, self.source, "linux/arm64")

    def test_verified_config_and_manifest_bound_to_release(self):
        self.sign()
        receipt = self.verify()
        self.assertEqual(receipt["config"], self.config)
        self.assertEqual(receipt["manifest"], self.record["manifest"]["digest"])

    def test_changed_signed_bytes_are_refused(self):
        self.sign()
        with (self.media / "catalog.json").open("ab") as file:
            file.write(b" ")
        with self.assertRaises(subprocess.CalledProcessError):
            self.verify()

    def test_valid_signature_cannot_replace_release_requirements(self):
        for fields in [dict(expires=0), dict(source="0" * 40), dict(platform="linux/amd64"),
                       dict(inventory_sha256="0" * 64), dict(image_sha256="0" * 64),
                       dict(labels=["ubuntu-latest"])]:
            with self.subTest(fields=fields), self.assertRaises(ValueError):
                self.sign(**fields)
                self.verify()

    def test_changed_archive_is_refused(self):
        self.sign()
        (self.media / "action.tar.gz").write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "archive mismatch"):
            self.verify()

    def test_changed_layer_in_signed_media_is_refused(self):
        self.image(corrupt=True)
        self.sign()
        with self.assertRaisesRegex(ValueError, "OCI content mismatch"):
            self.verify()
