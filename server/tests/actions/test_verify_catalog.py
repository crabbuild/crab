"""The outer signature authenticates the media, the local catalog pins its inputs."""

import hashlib
import io
from pathlib import Path
import tarfile
import tempfile
import unittest

from verify_catalog import verify


class CatalogTest(unittest.TestCase):
    def test_only_the_planned_archives_are_accepted(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            catalog = root / "inputs.sha256"
            name = "node-v22.24.0-linux-arm64.tar.gz"
            data = b"pinned"
            digest = hashlib.sha256(data).hexdigest()
            catalog.write_text(f"{digest}  {name}\n{digest}  node-v22.24.0-linux-x64.tar.gz\n")
            members = [
                (name, data),
                ("archives.sha256", f"{digest}  {name}\n".encode()),
                ("engine.test", b"engine"),
                ("workflow-native.yml", b"workflow"),
            ]
            for file in ("Runsc.Dockerfile", "install_inputs.sh"):
                members.append((file, Path(__file__).with_name(file).read_bytes()))

            def check(entries, arch="arm64"):
                path = root / "probe.tar"
                with tarfile.open(path, "w") as archive:
                    for filename, content in entries:
                        member = tarfile.TarInfo(filename)
                        member.size = len(content)
                        archive.addfile(member, io.BytesIO(content))
                verify(path, catalog, arch)

            check(members)
            with self.assertRaises(ValueError):
                check(members, "amd64")
            cases = {
                "missing": members[1:],
                "duplicate": members + members[:1],
                "archive": [(name, b"changed")] + members[1:],
                "extra": members + [("extra.tar.gz", b"extra")],
                "installer": members[:-1] + [("install_inputs.sh", b"changed")],
                "manifest": members[:1] + [("archives.sha256", b"changed")] + members[2:],
            }
            for case, invalid in cases.items():
                with self.subTest(case=case), self.assertRaises(ValueError):
                    check(invalid)
