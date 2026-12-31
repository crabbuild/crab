"""Exercise signature and OCI verification without a daemon or network."""

import gzip
import hashlib
import io
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

from crab.scripts.release import verify_actions_catalog as verifier
from crab.scripts.release.actions_image import DOCKER_GZIP, LAYER
from crab.scripts.release.package_actions import package
from crab.scripts.release.sign_actions import release as sign_release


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

    def package(self, output):
        with patch.object(verifier, "PINS", self.inventory):
            return package(self.media, output, self.public, self.source, "linux/arm64")

    def test_offline_signer_requires_reviewed_bytes_and_independent_keys(self):
        root = self.media.parent
        output = root / "dist"
        installer = root / "installer.pem"
        subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", installer], check=True)
        raw = (json.dumps(self.record, sort_keys=True) + "\n").encode()
        (self.media / "catalog.json").write_bytes(raw)
        args = dict(media=self.media, output=output, source=self.source, platform="linux/arm64",
                    sha256=sha(raw), release_key=self.key, installer_key=installer)
        with patch.object(verifier, "PINS", self.inventory):
            for change in [dict(sha256="0" * 64), dict(source="a" * 40), dict(installer_key=self.key)]:
                with self.subTest(field=next(iter(change))), self.assertRaises(ValueError):
                    sign_release(**(args | change))
                self.assertFalse(output.exists())
            self.assertEqual(sign_release(**args)["catalog_sha256"], sha(raw))
        public = root / "installer.pub"
        subprocess.run(["openssl", "pkey", "-in", installer, "-pubout", "-out", public], check=True)
        subprocess.run(["openssl", "pkeyutl", "-verify", "-pubin", "-inkey", public, "-rawin",
                        "-in", output / "crab-actions.pyz", "-sigfile", output / "installer.sig"],
                       capture_output=True, check=True)

    def test_standalone_release_is_repeatable_and_installs_without_source_or_build_inputs(self):
        # Other platforms contribute to the inventory digest but require no
        # distribution files on this builder or the target host.
        with self.inventory.open("a") as pins:
            pins.write("a" * 64 + "  node-v22.24.0-linux-x64.tar.gz\n")
        self.sign(inventory_sha256=sha(self.inventory.read_bytes()))
        root = self.media.parent
        (self.media / "unrelated").write_text("private build data")
        release = root / "release"
        receipt = self.package(release)
        self.assertEqual(self.package(root / "repeat"), receipt)
        for name in ("crab-actions.pyz", "media.tar"):
            self.assertEqual(sha((release / name).read_bytes()), receipt.pop(name))
        self.assertEqual(receipt, self.verify())
        self.inventory.unlink()
        self.media.rename(root / "removed")
        host = root / "host"
        host.mkdir()
        (host / "actions_image.py").write_text("raise RuntimeError('unexpected local import')")
        installed = subprocess.check_output([
            sys.executable, "-I", release / "crab-actions.pyz", release / "media.tar",
            "--key", self.public, "--source", self.source, "--platform", "linux/arm64",
            "--unpack-to", "verified",
        ], cwd=host)
        self.assertEqual(json.loads(installed), receipt)
        files = {p.name for p in (host / "verified").iterdir()}
        self.assertEqual(files, {p.name for p in (root / "removed").iterdir()} - {"unrelated"})

    def test_incomplete_or_untrusted_distribution_never_publishes_or_imports(self):
        self.sign()
        root = self.media.parent
        release = root / "release"
        self.package(release)
        archive = (release / "media.tar").read_bytes()
        with tarfile.open(fileobj=io.BytesIO(archive)) as bundle:
            runner = bundle.getmember("runner.tar")
            signature = bundle.getmember("catalog.sig")
        changed = bytearray(archive)
        changed[signature.offset_data] ^= 1
        corrupted = bytearray(archive)
        corrupted[runner.offset_data + runner.size - 1] ^= 1
        link = tarfile.TarInfo("catalog.json")
        link.type = tarfile.SYMTYPE
        link.linkname = "../file"
        for case, data in {
            "untrusted": changed, "changed image": corrupted, "link": link.tobuf() + archive[512:],
            "truncated": archive[:runner.offset_data + 1], "missing trailer": archive[:-1],
            "trailing data": archive + b"extra",
            "duplicate": archive[:runner.offset] + archive,
        }.items():
            path = root / "broken.tar"
            path.write_bytes(data)
            with (self.subTest(case=case), patch.object(verifier, "PINS", self.inventory),
                  patch.object(verifier, "install") as install):
                with self.assertRaises((ValueError, subprocess.CalledProcessError, tarfile.TarError)):
                    verifier.unpack(path, root / "verified", self.public, self.source, "linux/arm64", Path("/unused"))
                install.assert_not_called()
                self.assertFalse((root / "verified").exists())

    def test_distribution_requires_matching_platform_and_successful_import_before_publication(self):
        self.sign()
        release = self.media.parent / "release"
        self.package(release)
        destination = self.media.parent / "verified"
        args = (release / "media.tar", destination, self.public, self.source)
        with (patch.object(verifier, "PINS", self.inventory),
              patch.object(verifier, "install", side_effect=OSError("Docker unavailable")) as install):
            with self.assertRaisesRegex(ValueError, "requested release"):
                verifier.unpack(*args, "linux/amd64", Path("/unused"))
            install.assert_not_called()
            with self.assertRaisesRegex(OSError, "Docker unavailable"):
                verifier.unpack(*args, "linux/arm64", Path("/unused"))
            self.assertFalse(destination.exists())
            destination.mkdir()
            with self.assertRaisesRegex(ValueError, "already exists"):
                verifier.unpack(*args, "linux/arm64", Path("/unused"))
            install.assert_called_once()

    def test_package_rejects_bad_signature_before_publishing_release(self):
        self.sign()
        (self.media / "catalog.sig").write_bytes(bytes(64))
        release = self.media.parent / "release"
        with self.assertRaises(subprocess.CalledProcessError):
            self.package(release)
        self.assertFalse(release.exists())

    def test_package_refuses_a_link_or_existing_destination(self):
        self.sign()
        release = self.media.parent / "release"
        release.mkdir()
        with self.assertRaisesRegex(ValueError, "already exists"):
            self.package(release)
        release.rmdir()
        (self.media / self.action).unlink()
        (self.media / self.action).symlink_to(self.key)
        with self.assertRaisesRegex(ValueError, "expected regular file"):
            self.package(release)
        self.assertFalse(release.exists())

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

    def test_changed_runner_bytes_never_reach_oci_parser(self):
        self.sign()
        (self.media / "runner.tar").write_bytes(b"changed")
        with patch.object(verifier, "verify_image") as parse:
            with self.assertRaisesRegex(ValueError, "archive mismatch for runner.tar"):
                self.verify()
            parse.assert_not_called()

    def test_expiry_during_import_prevents_publication(self):
        self.sign()
        release = self.media.parent / "release"
        self.package(release)
        destination = self.media.parent / "verified"
        with (patch.object(verifier, "PINS", self.inventory),
              patch.object(verifier.time, "time", return_value=1) as clock,
              patch.object(verifier, "install",
                           side_effect=lambda *_: setattr(clock, "return_value", self.record["expires"]))):
            with self.assertRaisesRegex(ValueError, "release expired"):
                verifier.unpack(release / "media.tar", destination, self.public,
                                self.source, "linux/arm64", Path("/unused"))
        self.assertFalse(destination.exists())

    def test_changed_layer_in_signed_media_is_refused(self):
        self.image("fence", corrupt=True)
        self.sign(fence_sha256=sha((self.media / "fence.tar").read_bytes()))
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

    def test_runner_requires_unprivileged_user_and_no_volumes_or_entrypoint(self):
        for options in [dict(User="0:0"), dict(Volumes={"/probe": {}}),
                        dict(Entrypoint=["/bin/sleep", "300"]), dict(wrong_diff=True)]:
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
        runsc = '{"runsc":{"runtimeArgs":["--overlay2=root:self,size=68719476736"]}}'
        minimum = 26880 << 20
        ready = f"4 {minimum} {runsc}"
        for results, loads in [
            (["linux/amd64"], 0),
            (["linux/arm64", f"3 {minimum} {runsc}"], 0),
            (["linux/arm64", f"4 {4 << 30} {runsc}"], 0),
            (["linux/arm64", f"4 {minimum - 1} {runsc}"], 0),
            (["linux/arm64", f"4 {minimum} {{}}"], 0),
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

    def test_install_accepts_one_bounded_root_overlay_at_or_above_server_minimum(self):
        stages = {"runner.tar": io.BytesIO(), "fence.tar": io.BytesIO()}
        for sizes, accepted in [
            ([128 << 30], True), ([64 << 30], True), ([(64 << 30) - 1], False),
            ([1 << 64], False), (["64GiB"], False), ([128 << 30, 64 << 30], False),
        ]:
            args = [f"--overlay2=root:self,size={size}" for size in sizes]
            runtime = json.dumps({"runsc": {"runtimeArgs": args}})
            results = ["linux/arm64", f"4 {26880 << 20} {runtime}", self.fence, self.config]
            with (
                self.subTest(sizes=sizes),
                patch.object(Path, "is_socket", return_value=True),
                patch.object(subprocess, "check_output", side_effect=results),
                patch.object(subprocess, "run") as load,
            ):
                if accepted:
                    verifier.install(Path("/requested"), stages, self.record)
                else:
                    with self.assertRaisesRegex(ValueError, "root overlay"):
                        verifier.install(Path("/requested"), stages, self.record)
                self.assertEqual(load.call_count, 2 if accepted else 0)

    def test_signed_catalog_mismatch_cannot_start_import(self):
        self.sign(fence_image="sha256:" + "1" * 64)
        with patch.object(verifier, "install") as install:
            with self.assertRaisesRegex(ValueError, "unverified image ID"):
                self.verify(Path("/requested"))
            install.assert_not_called()
