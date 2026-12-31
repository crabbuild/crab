import json
import subprocess
import sys
import tempfile
import unittest
import uuid
from pathlib import Path

import lance
import pyarrow as pa
from lance_inventory import inspect


class InventoryTest(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name) / "input.lance"
        self.keys = [9007199254740992, 9007199254740993, 4]
        self.data = pa.table({"id": self.keys})
        self.table = lance.write_dataset(
            self.data, self.root, enable_v2_manifest_paths=False
        )
        self.repository = str(uuid.uuid4())

    def inventory(self, version, *options, status):
        result = subprocess.run(
            [
                sys.executable,
                "-B",
                Path(__file__).with_name("lance_inventory.py"),
                self.root,
                "--repository",
                self.repository,
                "--version",
                str(version),
                "--key",
                "id",
                "--writer",
                "ingest",
                *options,
            ],
            check=False,
            text=True,
            capture_output=True,
            timeout=20,
        )
        self.assertEqual(result.returncode, status, result.stderr)
        return json.loads(result.stdout) if result.stdout else None

    def test_resume_rechecks_the_original_repository_and_verified_objects(self):
        lance.write_dataset(pa.table({"id": [5]}), self.root, mode="append")
        files = sorted((self.root / "data").glob("*.lance"))
        held = files[1].rename(self.root.parent / "held")
        partial = self.inventory(2, status=1)
        self.assertEqual(partial["status"], "incomplete")
        self.assertEqual(len(partial["objects"]), 1)
        checkpoint = self.root.parent / "partial.json"
        checkpoint.write_text(json.dumps(partial))
        held.rename(files[1])
        resumed = self.inventory(2, "--resume", checkpoint, status=0)
        self.assertEqual(resumed["sample_keys"], [*self.keys, 5])
        for options in [["--reader", "other"], ["--repository", str(uuid.uuid4())]]:
            with self.subTest(options=options):
                invalid = self.inventory(2, "--resume", checkpoint, *options, status=1)
                self.assertEqual(invalid["status"], "unsupported")
        # A stale checkpoint cannot override the independently measured bytes.
        partial["objects"][next(iter(partial["objects"]))]["sha256"] = "0" * 64
        checkpoint.write_text(json.dumps(partial))
        changed = self.inventory(2, "--resume", checkpoint, status=1)
        self.assertIn("dependency changed", changed["reason"])

    def test_multiple_writers_are_ambiguous(self):
        self.inventory(1, "--writer", "other", status=2)

    def test_wrong_pin_is_rejected_before_opening_the_dataset(self):
        manifest = self.root / "_versions" / "1.manifest"
        manifest.write_bytes(b"wrong table")
        refused = self.inventory(1, "--expect-manifest", "0" * 64, status=1)
        self.assertEqual(refused["reason"], "pin changed")

    def test_versions_keep_wide_ids_and_no_writes(self):
        self.table.delete("id = 4")

        def snapshot():
            return {p: p.stat().st_mtime_ns for p in self.root.rglob("*")}

        before = snapshot()
        for version in [1, 2]:
            report = inspect(self.root, version, "id")
            actual = (
                lance.dataset(self.root, version=version).to_table()["id"].to_pylist()
            )
            self.assertEqual(
                (report["sample_keys"], report["rows"], report["deletions"]),
                (actual, len(actual), version - 1),
            )
        self.assertEqual(snapshot(), before)

    def test_missing_part_recovers_at_the_same_pin(self):
        first = inspect(self.root, 1, "id")
        original = self.root / next(iter(first["objects"]))
        hidden = original.rename(self.root / "held")
        report = inspect(self.root, 1, "id")
        self.assertEqual(report["status"], "incomplete")
        hidden.rename(original)
        self.assertEqual(inspect(self.root, 1, "id"), first)

    def test_refuses_latest_and_ambiguous_manifests(self):
        for version in [0, 2]:
            with self.assertRaises(ValueError):
                inspect(self.root, version, "id")
        folder = self.root / "_versions"
        (folder / f"{2**64 - 2:020}.manifest").write_bytes(
            (folder / "1.manifest").read_bytes()
        )
        with self.assertRaises(ValueError):
            inspect(self.root, 1, "id")

    def test_rewrite_required_for_stable_ids(self):
        dest = self.root.parent / "stable.lance"
        lance.write_dataset(self.data, dest, enable_stable_row_ids=True)
        self.assertEqual(inspect(dest, 1, "id")["status"], "rewrite_required")

    def test_refuses_linked_files(self):
        original = next((self.root / "data").glob("*.lance"))
        target = original.rename(self.root.parent / "file")
        original.symlink_to(target)
        with self.assertRaises(ValueError):
            inspect(self.root, 1, "id")
