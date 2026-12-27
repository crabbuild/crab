"""Exercise the offline installer with ephemeral signatures and synthetic files."""

import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import patch

from crab.scripts.release import agent_worker as worker


class BuildInputs(unittest.TestCase):
    def test_release_uses_the_named_commit_instead_of_local_changes(self):
        with tempfile.TemporaryDirectory() as temp:
            repo = Path(temp)
            git = ["git", "-C", repo]
            subprocess.run([*git, "init", "-q"], check=True)
            for name, relative in worker.INPUTS.items():
                path = repo / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(name)
            subprocess.run([*git, "add", "-f", "--", *worker.INPUTS.values()], check=True)
            tree = subprocess.check_output([*git, "write-tree"], text=True).strip()
            source = subprocess.check_output(
                [*git, "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                 "commit-tree", tree, "-m", "Test inputs"], text=True).strip()
            (repo / worker.INPUTS["worker.ts"]).write_text("local changes")
            dest = repo / "staged"
            dest.mkdir()
            worker.stage_inputs(repo, source, dest)
            self.assertEqual({p.name: p.read_text() for p in dest.iterdir()},
                             {name: name for name in worker.INPUTS})
            with self.assertRaisesRegex(ValueError, "Git commit"):
                worker.stage_inputs(repo, tree, dest)


class AgentMedia(unittest.TestCase):
    source = "a" * 40

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        self.tree = root / "input"
        self.media = root / "media"
        self.output = root / "installed"
        self.key, self.public = root / "private", root / "public"
        self.media.mkdir()
        for name in (*worker.INPUTS, "node", worker.CORE):
            path = self.tree / name
            path.parent.mkdir(exist_ok=True, parents=True)
            path.write_text(name)
        worker.pack(self.tree, self.media, self.source)
        subprocess.run(["openssl", "genpkey", "-algorithm", "ed25519", "-out", self.key], check=True)
        subprocess.run(["openssl", "pkey", "-in", self.key, "-pubout", "-out", self.public], check=True)
        self.sign()

    def sign(self):
        subprocess.run(["openssl", "pkeyutl", "-sign", "-inkey", self.key, "-rawin",
                        "-in", self.media / "worker.json", "-out", self.media / "worker.sig"], check=True)

    def install(self, source=None):
        with patch.object(worker.sys, "platform", "linux"), patch.object(worker.platform, "machine", return_value="aarch64"):
            worker.install(self.media, self.output, source or self.source, self.public)

    def test_verified_media_installs_once_with_only_node_executable(self):
        self.install()
        self.assertEqual((self.output / "node").stat().st_mode & 0o777, 0o555)
        self.assertEqual((self.output / worker.CORE).stat().st_mode & 0o777, 0o444)
        with self.assertRaises(ValueError):
            self.install()

    def test_other_release_is_refused(self):
        with self.assertRaises(ValueError):
            self.install("b" * 40)
        self.assertFalse(self.output.exists())

    def test_bad_signature_cannot_install(self):
        (self.media / "worker.sig").write_bytes(bytes(64))
        with self.assertRaises(subprocess.CalledProcessError):
            self.install()
        self.assertFalse(self.output.exists())

    def test_service_check_authenticates_the_entire_install_before_starting_pi(self):
        self.install()
        root = self.output.resolve()
        # Model the operator-owned read-only mount independently of the test runner's UID.
        with patch.object(worker.sys, "platform", "linux"), \
             patch.object(worker.platform, "machine", return_value="aarch64"), \
             patch.object(os, "geteuid", return_value=1234567), \
             patch.object(os, "access", side_effect=lambda path, mode: mode == os.X_OK), \
             patch.object(worker, "probe") as launch, patch("builtins.print"):
            worker.check(self.media, root, self.source, self.public)
            launch.assert_called_once_with(root)
            launch.reset_mock()
            (root / "extra").write_text("unexpected")
            with self.assertRaisesRegex(ValueError, "installed worker digest"):
                worker.check(self.media, root, self.source, self.public)
            (root / "extra").unlink()
            extra = root / "node_modules" / "empty"
            extra.mkdir()
            with self.assertRaisesRegex(ValueError, "empty directory"):
                worker.check(self.media, root, self.source, self.public)
            extra.rmdir()
            (root / "worker.ts").chmod(0o644)
            (root / "worker.ts").write_text("changed")
            with self.assertRaisesRegex(ValueError, "installed worker digest"):
                worker.check(self.media, root, self.source, self.public)
            launch.assert_not_called()

    def test_service_check_rejects_mutable_installation(self):
        self.install()
        root = self.output.resolve()
        manifest = worker.verify(self.media, self.public, self.source)
        for writable in (root.parent, root, root / "node_modules", root / "worker.ts"):
            with self.subTest(path=writable), patch.object(os, "geteuid", return_value=1234567), patch.object(
                os, "access", side_effect=lambda path, mode: path == writable or mode == os.X_OK
            ), self.assertRaises(ValueError) as raised:
                worker.check_tree(root, manifest)
            self.assertEqual(str(raised.exception), f"service account owns or can modify {writable}")

    def test_service_owned_files_cannot_pass_as_read_only(self):
        self.install()
        node = self.output / "node"
        with patch.object(os, "access", return_value=False), self.assertRaisesRegex(
            ValueError, "service account owns"
        ):
            worker.require_protected(node)

    def test_probe_does_not_retry_outside_bubblewrap(self):
        self.install()
        with patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 1)) as run:
            with self.assertRaisesRegex(ValueError, "isolated Pi failed"):
                worker.probe(self.output)
        run.assert_called_once()
        self.assertEqual(run.call_args.args[0][:2], ["/usr/bin/bwrap", "--unshare-all"])
        self.assertEqual(run.call_args.kwargs["env"], {})

    def test_changed_files_are_rejected_before_unpack(self):
        with (self.media / "worker.tar").open("ab") as stream:
            stream.write(b"changed")
        with self.assertRaisesRegex(ValueError, "digest mismatch"):
            self.install()
        self.assertFalse(self.output.exists())

    def test_signed_archive_cannot_supply_links_or_escape_the_install_directory(self):
        for name in ("node_modules/../../outside", "node_modules/link"):
            with self.subTest(name=name):
                bundle = self.media / "worker.tar"
                with tarfile.open(bundle, "w") as archive:
                    entry = tarfile.TarInfo(name)
                    if name.endswith("link"):
                        entry.type = tarfile.SYMTYPE
                        entry.linkname = "/outside"
                    archive.addfile(entry)
                path = self.media / "worker.json"
                manifest = json.loads(path.read_bytes())
                manifest["worker_sha256"] = worker.sha(bundle)
                path.write_text(json.dumps(manifest))
                self.sign()
                with self.assertRaisesRegex(ValueError, "invalid worker member"):
                    self.install()
                self.assertFalse(self.output.exists())
